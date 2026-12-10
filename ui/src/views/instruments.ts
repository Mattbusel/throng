// Three instrument views over the same live data:
//   Resources  CPU lanes, memory, cache hit rate, builds and compute saved
//   Cost       spend against the budget, burn rate, by model, by agent
//   Agents     success rate, steps, time and tokens per verified change
// Readouts are rows on a panel with sparklines, not a grid of tiles.

import { sparkline, stackBar } from "../charts";
import { esc, fmtBytes, fmtClock, fmtInt, fmtMs, fmtPct, fmtUsd, median, plural } from "../fmt";
import type { Lanes } from "../lanes";
import { isActive, isTerminal, store, type AgentModel, type MetricPoint } from "../store";
import { theme } from "../theme";
import { ICONS, View } from "./common";

function ro(label: string, value: string, sub: string, spark = "", cls = ""): string {
  return `<div class="ro ${cls}"><div class="rl">${label}</div><div class="rv">${value}</div><div class="rs">${sub}</div><div class="rk">${spark}</div></div>`;
}

const col = (k: keyof MetricPoint) => store.series.map((p) => p[k] as number);

// ---------- resources ----------

export class ResourcesView extends View {
  readonly id = "resources";
  readonly title = "Resources";
  readonly icon = ICONS.resources;

  constructor(private lanes: Lanes, lanesEl: HTMLElement) {
    super("resources-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Resources</span><span class="hint" id="rtopo"></span><span class="grow"></span><span class="hint">blocking <i class="sw warm"></i> speculative <i class="sw cool"></i> cache hit <i class="sw hit"></i> joined <i class="sw join"></i></span></div>
      <div class="res-body"><div class="res-lanes"><div class="cap">Core lanes <span>each row is a logical CPU, fastest first; every engine job paints the lanes it holds</span></div><div class="lanes-host"></div></div><div class="readouts scroll" id="rro"></div></div>`;
    this.el.querySelector(".lanes-host")!.appendChild(lanesEl);
    store.on(["metrics", "run"], () => this.mark());
  }

  protected onShow(on: boolean) {
    this.lanes.show(on);
  }

  render() {
    const env = store.env;
    if (env) {
      const n = env.topology.lanes.length;
      const p = env.topology.lanes.filter((l) => l.perf).length;
      this.el.querySelector("#rtopo")!.textContent = `${n} lanes · ${p} fast, ${n - p} efficient${env.memory ? ` · ${fmtBytes(env.memory.total)} RAM` : ""}`;
    }
    const m = store.metrics;
    const box = this.el.querySelector("#rro")!;
    if (!m) {
      box.innerHTML = `<div class="quiet">Waiting for the engine's first report.</div>`;
      return;
    }
    const e = m.engine;
    const served = e.hits + e.coalesced;
    const hitRate = e.requests ? served / e.requests : 0;
    const hitSeries = store.series.map((p) => (p.requests ? (p.hits + p.coalesced) / p.requests : 0));
    const W = 132;
    const H = 30;
    box.innerHTML = [
      ro("CPU lanes busy", fmtPct(this.lanes.busy), `${Math.round(this.lanes.busy * this.lanes.laneCount)} of ${this.lanes.laneCount} lanes hold a job`, sparkline(col("busy"), W, H, { area: true, min: 0, max: 1, cls: "warm" })),
      ro("Engine jobs", `${m.jobs_running}`, `${m.jobs_queued} queued · ${fmtInt(m.cache_entries)} results cached`, sparkline(col("jobsRunning"), W, H, { area: true, min: 0, cls: "violet" })),
      ro("Cache hit rate", fmtPct(hitRate), `${e.hits} hits · ${e.coalesced} joined a running build · ${e.ran} ran`, sparkline(hitSeries, W, H, { min: 0, max: 1, cls: "ok", dot: true }), "big"),
      ro("Builds saved", fmtInt(served), `checks answered without running the suite again`, ""),
      ro("Compute saved", fmtMs(e.saved_ms), `${fmtMs(e.cpu_ms)} CPU spent on checks · ${e.units_cached} test units from cache`, stackBar([{ v: e.saved_ms, cls: "ok", title: "saved" }, { v: e.cpu_ms, cls: "warm", title: "spent" }], e.saved_ms + e.cpu_ms)),
      m.mem ? ro("System memory", `${fmtBytes(m.mem.total - m.mem.avail)}`, `of ${fmtBytes(m.mem.total)} in use · ${fmtBytes(m.mem.avail)} free`, sparkline(col("memUsed"), W, H, { area: true, min: 0, max: m.mem.total, cls: "cool" })) : "",
      m.process_mem ? ro("throng process", fmtBytes(m.process_mem.working_set), `${fmtBytes(m.process_mem.private)} private`, sparkline(col("procWs"), W, H, { area: true, min: 0, cls: "violet" })) : "",
      ro("Model calls", `${m.llm.inflight}`, `in flight · ${m.llm.waiting} waiting · ${fmtInt(m.llm.requests)} total · ${m.llm.retries} retries${m.llm.dedup_hits ? ` · ${m.llm.dedup_hits} deduplicated` : ""}`, sparkline(col("inflight"), W, H, { area: true, min: 0, cls: "cool" })),
      m.llm.errors || m.llm.breaker_trips ? ro("Model errors", `${m.llm.errors}`, `${m.llm.breaker_trips} circuit breaker trips`, "", "bad") : "",
    ].join("");
  }
}

// ---------- cost ----------

/** Dated list prices (USD per million tokens) used only for "same tokens on" comparisons. */
const COMPARE: [string, number, number][] = [
  ["Claude Haiku 4.5", 1, 5],
  ["Claude Sonnet 5", 2, 10],
  ["Claude Opus 5.5", 4, 20],
];

export class CostView extends View {
  readonly id = "cost";
  readonly title = "Cost";
  readonly icon = ICONS.cost;

  constructor() {
    super("cost-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Cost and tokens</span><span class="hint" id="cmodel"></span></div><div class="cost-body scroll" id="cb"></div>`;
    store.on(["metrics", "agents", "run", "result"], () => this.mark());
  }

  render() {
    const box = this.el.querySelector("#cb")!;
    const run = store.run;
    const sp = store.spend();
    const m = store.metrics;
    this.el.querySelector("#cmodel")!.textContent = run ? `${run.provider}/${run.model}` : "";
    if (!run) {
      box.innerHTML = `<div class="quiet">Start a swarm to see spend against your budget, per model and per agent. Local models cost nothing; throng never adds a markup to your provider's price.</div>`;
      return;
    }
    const priced = sp.usd > 0 || run.provider === "anthropic" || run.provider === "openai";
    const elapsed = Math.max(1, (run.t1 ?? store.clock()) - run.t0);
    const perMin = ((priced ? sp.usd : sp.tokens) / elapsed) * 60_000;
    const budget = priced ? sp.budgetUsd : sp.budgetTokens;
    const used = priced ? sp.usd : sp.tokens;
    const c = store.counts();
    const done = c.total ? (c.total - c.alive - c.queued) / c.total : 0;
    const projected = store.running && done > 0.05 ? used / done : used;
    const fmtV = (v: number) => (priced ? fmtUsd(v) : `${fmtInt(v)} tok`);
    const pct = budget ? Math.min(1, used / budget) : 0;
    const projPct = budget ? Math.min(1, projected / budget) : 0;
    const track = budget
      ? `<div class="btrack"><i class="proj" style="width:${(projPct * 100).toFixed(1)}%"></i><i class="used ${pct > 0.9 ? "hot" : ""}" style="width:${(pct * 100).toFixed(1)}%"></i><span class="cap" style="left:100%"></span></div><div class="bscale"><span>0</span><span>${fmtV(budget / 2)}</span><span>${fmtV(budget)} budget</span></div>`
      : `<div class="btrack nobudget"><i class="used" style="width:100%"></i></div><div class="bscale"><span>No budget set. Set one in the composer options${store.env ? "" : ""}; throng stops the swarm when it is reached.</span></div>`;
    const inTok = m?.llm.input_tokens ?? 0;
    const outTok = m?.llm.output_tokens ?? 0;
    const series = priced ? col("cost") : col("tokens");
    const verified = store.list().filter((a) => a.state === "verified").length;
    const perVerified = verified ? used / verified : 0;
    const agents = store.list().filter((a) => a.role !== "planner" || a.tokens);
    const tokOf = (a: AgentModel) => a.tokens || Math.round(a.streamed / 4);
    const totalTok = agents.reduce((s, a) => s + tokOf(a), 0) || 1;
    const maxTok = Math.max(1, ...agents.map(tokOf));
    const rows = agents
      .slice()
      .sort((a, b) => tokOf(b) - tokOf(a))
      .slice(0, 60)
      .map((a) => {
        const t = tokOf(a);
        const share = t / totalTok;
        return `<div class="arow" data-agent="${esc(a.id)}"><span class="aid" style="--c:${theme.stateCss(a.state)}">${esc(a.id)}</span><span class="abar"><i style="width:${((100 * t) / maxTok).toFixed(1)}%;background:${theme.stateCss(a.state, 0.8)}"></i></span><span class="anum">${a.tokens ? "" : "≈"}${fmtInt(t)}</span><span class="anum dim">${priced ? fmtUsd(share * sp.usd) : fmtPct(share)}</span></div>`;
      })
      .join("");
    const compare = COMPARE.map(([name, pi, po]) => {
      const v = (inTok * pi + outTok * po) / 1e6;
      return `<tr class="cmp"><td>${name}</td><td class="n">${fmtInt(inTok)}</td><td class="n">${fmtInt(outTok)}</td><td class="n">${fmtUsd(v)}</td><td class="n dim">same tokens, list price</td></tr>`;
    }).join("");
    box.innerHTML = `
      <div class="spend">
        <div class="sp-main"><div class="rl">Spent so far</div><div class="sp-v">${priced ? fmtUsd(sp.usd) : fmtInt(sp.tokens)}<small>${priced ? "" : " tokens"}</small></div>
          <div class="rs">${priced ? `${fmtInt(sp.tokens)} tokens · ` : `${run.provider === "ollama" ? "local model: $0 · " : "not priced · "}`}${fmtV(perMin)}/min · ${store.running ? `projected ${fmtV(projected)} at finish` : `finished in ${fmtClock(elapsed)}`}</div></div>
        <div class="sp-side">${ro("Per verified change", verified ? fmtV(perVerified) : "–", verified ? `${plural(verified, "agent")} verified` : "no verified change yet")}${ro("Tokens", fmtInt(inTok + outTok), `${fmtInt(inTok)} in · ${fmtInt(outTok)} out`)}</div>
      </div>
      ${track}
      <div class="chart-block"><div class="cap">${priced ? "Spend" : "Tokens"} over time${budget ? " against the budget" : ""}</div>${sparkline(series, 900, 120, { area: true, min: 0, ref: budget ?? undefined, cls: "cool wide" })}</div>
      <div class="two-col">
        <div><div class="cap">By model</div><table class="tbl"><thead><tr><th>Model</th><th class="n">Input</th><th class="n">Output</th><th class="n">Cost</th><th></th></tr></thead><tbody>
          <tr class="cur"><td><b>${esc(run.provider)}/${esc(run.model)}</b></td><td class="n">${fmtInt(inTok)}</td><td class="n">${fmtInt(outTok)}</td><td class="n">${priced ? fmtUsd(sp.usd) : "$0"}</td><td class="n dim">${priced ? "your key, no markup" : run.provider === "ollama" ? "runs on this machine" : "price not set"}</td></tr>
          ${compare}</tbody></table></div>
        <div><div class="cap">By agent <span>${agents.some((a) => !a.tokens) ? "≈ counts streamed text until the agent reports" : "exact, as reported"}</span></div><div class="arows">${rows}</div></div>
      </div>`;
    box.querySelectorAll<HTMLElement>("[data-agent]").forEach((r) => (r.onclick = () => store.select(r.dataset.agent!)));
  }
}

// ---------- agents (performance) ----------

type SortKey = "id" | "state" | "steps" | "time" | "tokens" | "checks" | "hits" | "files";

/** Checks the engine answered without running the suite (cache hit or joined a running build). */
const served = (a: AgentModel) => a.checks.filter((c) => c.brief.outcome === "hit" || c.brief.outcome === "coalesced").length;

export class AgentsView extends View {
  readonly id = "agents";
  readonly title = "Agents";
  readonly icon = ICONS.agents;
  private sort: SortKey = "state";
  private dir = 1;

  constructor() {
    super("agents-view");
    this.el.innerHTML = `<div class="vhead"><span class="vtitle">Agent performance</span><span class="hint" id="asum"></span></div><div class="perf-body scroll" id="pb"></div>`;
    this.el.addEventListener("click", (e) => {
      const th = (e.target as HTMLElement).closest("[data-sort]") as HTMLElement | null;
      if (th) {
        const k = th.dataset.sort as SortKey;
        this.dir = this.sort === k ? -this.dir : 1;
        this.sort = k;
        this.mark();
        return;
      }
      const r = (e.target as HTMLElement).closest("[data-agent]") as HTMLElement | null;
      if (r) store.select(r.dataset.agent!);
    });
    store.on(["agents", "run", "select"], () => this.mark());
  }

  render() {
    const box = this.el.querySelector("#pb")!;
    const now = store.clock();
    const all = store.list();
    const workers = all.filter((a) => a.role !== "planner" && a.role !== "reflector");
    if (!all.length) {
      box.innerHTML = `<div class="quiet">Per-agent numbers appear as agents finish: success rate, steps, time and tokens per verified change.</div>`;
      return;
    }
    const fin = workers.filter((a) => isTerminal(a.state));
    const ver = workers.filter((a) => a.state === "verified");
    const dur = (a: AgentModel) => (a.t1 ?? now) - a.t0;
    // Time to verify: when the agent's first check passed (it may keep polishing after).
    const toGreen = (a: AgentModel) => (a.checks.find((c) => c.ok)?.t ?? a.t1 ?? now) - a.t0;
    const tok = (a: AgentModel) => a.tokens || Math.round(a.streamed / 4);
    const checks = workers.reduce((s, a) => s + a.checks.length, 0);
    const hits = workers.reduce((s, a) => s + served(a), 0);
    const firstV = ver.length ? Math.min(...ver.map((a) => a.t0 + toGreen(a))) - (store.run?.t0 ?? now) : 0;
    const strip = [
      ro("Success rate", fin.length ? fmtPct(ver.length / fin.length) : "–", `${ver.length} verified of ${fin.length} finished`, "", "big"),
      ro("Steps to verify", ver.length ? `${Math.round(median(ver.map((a) => a.steps)))}` : "–", "median, verified agents"),
      ro("Time to first green check", ver.length ? fmtClock(median(ver.map(toGreen))) : "–", ver.length ? `median of verified agents · first at ${fmtClock(firstV)}` : "no verified agent yet"),
      ro("Tokens per verified change", ver.length ? fmtInt(workers.reduce((s, a) => s + tok(a), 0) / ver.length) : "–", "all agents' tokens / verified"),
      ro("Checks", fmtInt(checks), `${hits} answered from cache or a running build · ${checks ? fmtPct(hits / checks) : "0%"}`),
    ].join("");
    this.el.querySelector("#asum")!.textContent = `${plural(all.length, "agent")} · ${store.counts().alive} working`;
    // scatter: time vs tokens
    const pts = workers.filter((a) => a.steps > 0);
    const W = 520;
    const H = 200;
    const xOf = (a: AgentModel) => (a.state === "verified" ? toGreen(a) : dur(a));
    const maxT = Math.max(1000, ...pts.map(xOf));
    const maxK = Math.max(1, ...pts.map(tok));
    const dots = pts
      .map((a) => {
        const x = 34 + (xOf(a) / maxT) * (W - 50);
        const y = H - 24 - (tok(a) / maxK) * (H - 40);
        return `<circle data-agent="${esc(a.id)}" class="${a.id === store.selected ? "sel" : ""}${isActive(a.state) ? " live" : ""}" cx="${x.toFixed(1)}" cy="${y.toFixed(1)}" r="${a.state === "verified" ? 6 : 4.5}" fill="${theme.stateCss(a.state, a.state === "verified" ? 0.95 : 0.7)}"><title>${esc(a.id)} · ${a.state} · ${fmtClock(dur(a))} · ${fmtInt(tok(a))} tokens</title></circle>`;
      })
      .join("");
    const scatter = `<svg class="scatter" viewBox="0 0 ${W} ${H}" width="100%" height="${H}"><line class="ax" x1="34" y1="${H - 24}" x2="${W - 10}" y2="${H - 24}"/><line class="ax" x1="34" y1="10" x2="34" y2="${H - 24}"/><text x="${W - 12}" y="${H - 8}" text-anchor="end">time ${fmtClock(maxT)}</text><text x="38" y="18">${fmtInt(maxK)} tokens</text>${dots}</svg>`;
    const val: Record<SortKey, (a: AgentModel) => number | string> = {
      id: (a) => a.idx,
      state: (a) => ["verified", "checking", "tool", "thinking", "blocked", "queued", "done", "stopped", "failed"].indexOf(a.state),
      steps: (a) => a.steps,
      time: dur,
      tokens: tok,
      checks: (a) => a.checks.length,
      hits: served,
      files: (a) => a.added + a.removed,
    };
    const f = val[this.sort];
    const rows = all
      .slice()
      .sort((a, b) => {
        const x = f(a);
        const y = f(b);
        return (x < y ? -1 : x > y ? 1 : a.idx - b.idx) * this.dir;
      })
      .map((a) => {
        const ok = a.checks.filter((c) => c.ok).length;
        const bad = a.checks.length - ok;
        return `<tr data-agent="${esc(a.id)}" class="${a.id === store.selected ? "sel" : ""}"><td><span class="aid" style="--c:${theme.stateCss(a.state)}">${esc(a.id)}</span> <span class="dim">${esc(a.role)}</span></td><td><span class="chip" style="--c:${theme.stateCss(a.state)}">${esc(a.state)}</span></td><td class="n">${a.steps}</td><td class="n">${fmtClock(dur(a))}</td><td class="n">${a.tokens ? "" : "≈"}${fmtInt(tok(a))}</td><td class="n">${ok ? `<i class="add">${ok}✓</i>` : ""} ${bad ? `<i class="del">${bad}✗</i>` : ""}</td><td class="n">${served(a) || ""}</td><td class="n">${a.files ? `${a.files} <i class="add">+${a.added}</i> <i class="del">−${a.removed}</i>` : ""}</td><td class="task">${esc(a.summary || a.task).slice(0, 140)}</td></tr>`;
      })
      .join("");
    const th = (k: SortKey, label: string, n = false) => `<th data-sort="${k}" class="${n ? "n" : ""} ${this.sort === k ? "on" : ""}">${label}${this.sort === k ? (this.dir > 0 ? " ↑" : " ↓") : ""}</th>`;
    box.innerHTML = `<div class="strip">${strip}</div>
      <div class="perf-mid"><div class="chart-block"><div class="cap">Time against tokens <span>each dot is an agent; verified agents sit at their first green check</span></div>${scatter}</div></div>
      <table class="tbl lb"><thead><tr>${th("id", "Agent")}${th("state", "Outcome")}${th("steps", "Steps", true)}${th("time", "Time", true)}${th("tokens", "Tokens", true)}${th("checks", "Checks", true)}${th("hits", "Cache", true)}${th("files", "Files", true)}<th>Summary</th></tr></thead><tbody>${rows}</tbody></table>`;
  }
}

export const _fmtMs = fmtMs;
