// The right-hand panel. With no agent selected it is the run: progress dial,
// spend, who is doing what right now, and the result with Apply. With an agent
// selected it follows that agent: its numbers, its state strip, and everything
// it has said and done, streaming.

import { esc, fmtClock, fmtInt, fmtUsd, plural } from "./fmt";
import { isActive, prose, store, toolKind, toolPath, type AgentModel } from "./store";
import { theme } from "./theme";
import { host } from "./transport";
import type { HistoryItem } from "./types";
import { checkLine, diffStat, ICONS, miniDiff, unitTable } from "./views/common";
import { verdict } from "./views/changes";

export class Inspector {
  readonly el: HTMLElement;
  private body: HTMLElement;
  private last = 0;
  private timer = 0;
  private open = new Set<string>();
  private stick = true;
  private renderedFor: string | null | undefined = undefined;
  onReview: () => void = () => {};
  onAgentEdits: (id: string) => void = () => {};
  onApply: () => void = () => {};

  constructor() {
    this.el = document.createElement("aside");
    this.el.className = "inspector";
    this.el.innerHTML = `<div class="in-body scroll"></div>`;
    this.body = this.el.querySelector(".in-body")!;
    this.body.addEventListener("scroll", () => (this.stick = this.body.scrollTop + this.body.clientHeight >= this.body.scrollHeight - 30));
    this.body.addEventListener("click", (e) => {
      const t = e.target as HTMLElement;
      const ag = t.closest("[data-agent]") as HTMLElement | null;
      if (ag) return store.select(ag.dataset.agent!);
      const act = t.closest("[data-act]") as HTMLElement | null;
      if (act) {
        const a = act.dataset.act;
        if (a === "back") store.select(null);
        else if (a === "review") this.onReview();
        else if (a === "apply") this.onApply();
        else if (a === "edits" && store.selected) this.onAgentEdits(store.selected);
        else if (a === "native") host.openDiff(store.result?.id ?? null);
        else if (a === "prev" || a === "next") step(a === "next" ? 1 : -1);
        return;
      }
      const fold = t.closest(".fold") as HTMLElement | null;
      if (fold && !t.closest("pre")) {
        fold.classList.toggle("open");
        const k = fold.dataset.k;
        // `open` holds the folds the user flipped from their default
        if (k) {
          if (this.open.has(k)) this.open.delete(k);
          else this.open.add(k);
        }
      }
    });
    store.on(["agents", "select", "run", "result", "metrics"], () => this.schedule());
  }

  private schedule() {
    const now = performance.now();
    const wait = store.selected ? 180 : 400;
    if (now - this.last >= wait) {
      this.last = now;
      this.render();
    } else if (!this.timer) {
      this.timer = window.setTimeout(() => {
        this.timer = 0;
        this.last = performance.now();
        this.render();
      }, wait - (now - this.last));
    }
  }

  render() {
    if (this.el.hidden) return;
    const sel = store.selected ? store.agents.get(store.selected) : undefined;
    const switched = this.renderedFor !== (sel?.id ?? null);
    if (switched) {
      this.open.clear();
      this.stick = true;
    }
    const top = this.body.scrollTop;
    this.body.innerHTML = sel ? this.agent(sel) : this.run();
    if (switched) this.body.firstElementChild?.classList.add("enter");
    this.renderedFor = sel?.id ?? null;
    if (sel && this.stick) this.body.scrollTop = this.body.scrollHeight;
    else if (!switched) this.body.scrollTop = top;
    this.el.classList.toggle("agent-mode", !!sel);
  }

  private run(): string {
    const run = store.run;
    if (!run) {
      return `<div class="in-empty"><div class="ie-k">No swarm yet</div><p>Type a goal below and press Enter. Fix attacks a bug with many agents at once; Build splits a feature into parts; Review hunts for real bugs and proves each with a failing test.</p><p class="dim">Nothing changes in your files until you apply a verified change.</p></div>`;
    }
    const c = store.counts();
    const total = Math.max(c.total, run.planned, 1);
    const sp = store.spend();
    const priced = sp.usd > 0;
    const elapsed = (run.t1 ?? store.clock()) - run.t0;
    const ring = dial([
      { v: c.verified, c: theme.stateCss("verified") },
      { v: c.failed, c: theme.stateCss("failed") },
      { v: c.alive, c: theme.stateCss("thinking") },
      { v: Math.max(0, total - c.verified - c.failed - c.alive), c: theme.stateCss("queued", 0.6) },
    ]);
    const live = store
      .list()
      .filter((a) => isActive(a.state))
      .sort((a, b) => (b.segs[b.segs.length - 1]?.t0 ?? 0) - (a.segs[a.segs.length - 1]?.t0 ?? 0))
      .slice(0, 6);
    const now = live
      .map((a) => {
        const say = prose(a.tail).split("\n").filter(Boolean).pop() ?? "";
        const doing = a.state === "tool" || a.state === "checking" ? a.lastTool : say ? say.slice(-120) : a.lastTool ? `thinking after ${a.lastTool}` : "thinking";
        return `<div class="nowrow" data-agent="${esc(a.id)}"><span class="aid" style="--c:${theme.stateCss(a.state)}">${esc(a.id)}</span><span class="nw">${esc(doing || a.state)}</span></div>`;
      })
      .join("");
    const r = store.result;
    const patch = store.patchText ?? "";
    const ds = patch ? diffStat(patch) : null;
    const result = r
      ? `<div class="in-sec">Result</div>${verdict(r.verified, r)}
        ${ds ? `<div class="dstat">${plural(ds.files, "file")} <i class="add">+${ds.add}</i> <i class="del">−${ds.del}</i>${r.branch ? ` · branch <code>${esc(r.branch)}</code>` : ""}</div>` : `<div class="dstat dim">No change was kept.</div>`}
        <p class="sum">${esc(r.summary).slice(0, 600)}</p>
        <div class="btns">${patch ? `<button class="ghost" data-act="review">Review changes</button>` : ""}${host.kind === "vscode" && patch ? `<button class="ghost" data-act="native">Open diff</button>` : ""}${r.verified?.ok && patch && !r.applied ? `<button class="primary" data-act="apply">Apply to workspace</button>` : r.applied ? `<span class="applied">${ICONS.check} Applied</span>` : ""}</div>`
      : "";
    return `<div class="in-run">
      <div class="ir-head"><span class="pill ${esc(run.status)}">${esc(run.status)}</span><span class="dim">${esc(run.pattern)} · ${esc(run.provider)}/${esc(run.model)}</span></div>
      <h3 class="ir-goal">${esc(run.goal.split("\n")[0]).slice(0, 280) || "(no goal)"}</h3>
      <div class="ir-dial">${ring}<div class="ir-dc"><b>${c.verified}</b><span>of ${total} verified</span></div>
        <div class="ir-legend"><span><i style="background:${theme.stateCss("thinking")}"></i>${c.alive} working</span><span><i style="background:${theme.stateCss("verified")}"></i>${c.verified} verified</span><span><i style="background:${theme.stateCss("failed")}"></i>${c.failed} failed</span><span><i style="background:${theme.stateCss("queued")}"></i>${c.queued} queued</span><span class="dim">${fmtClock(elapsed)} elapsed</span><span class="dim">${priced ? fmtUsd(sp.usd) : `${fmtInt(sp.tokens)} tokens`}${sp.budgetUsd ? ` of ${fmtUsd(sp.budgetUsd)}` : ""}</span></div></div>
      ${result}
      ${now ? `<div class="in-sec">Working now</div><div class="nowlist">${now}</div>` : ""}
      ${run.repo ? `<div class="in-foot dim">${esc(run.repo)}</div>` : ""}
    </div>`;
  }

  private agent(a: AgentModel): string {
    const now = store.clock();
    const dur = (a.t1 ?? now) - a.t0;
    const ok = a.checks.filter((c) => c.ok).length;
    const strip = stateStrip(a, now);
    const items = a.items.slice(-160).map((it, i) => this.item(it, i, a)).join("");
    return `<div class="in-agent" style="--c:${theme.stateCss(a.state)}">
      <div class="ia-nav"><button class="ghost small" data-act="back">← Run</button><span class="grow"></span><button class="ghost small icon" data-act="prev" title="Previous agent (K)">↑</button><button class="ghost small icon" data-act="next" title="Next agent (J)">↓</button></div>
      <div class="ia-head"><span class="ia-id">${esc(a.id)}</span><span class="chip">${esc(a.state)}</span><span class="dim">${esc(a.role)}${a.round ? ` · round ${a.round}` : ""}</span></div>
      <div class="ia-task">${esc(a.task.split("\n")[0]).slice(0, 400)}</div>
      <div class="ia-nums"><span><b>${a.steps}</b> steps</span><span><b>${fmtClock(dur)}</b></span><span><b>${store.tokens(a).exact ? "" : "≈"}${fmtInt(store.tokens(a).n)}</b> tokens</span><span><b>${ok}/${a.checks.length}</b> checks</span>${a.checks.some((c) => c.brief.outcome === "hit" || c.brief.outcome === "coalesced") ? `<span><b>${a.checks.filter((c) => c.brief.outcome === "hit" || c.brief.outcome === "coalesced").length}</b> from cache</span>` : ""}${a.files ? `<span><b>${a.files}</b> files <i class="add">+${a.added}</i> <i class="del">−${a.removed}</i></span>` : ""}</div>
      ${strip}
      ${a.edits.length ? `<div class="btns"><button class="ghost small" data-act="edits">See its ${plural(a.edits.length, "edit")} in Changes</button></div>` : ""}
      <div class="ia-items">${items || `<div class="quiet">${a.seenSpawn || a.backfilled ? "Nothing yet." : "Loading its history…"}</div>`}${isActive(a.state) ? `<div class="it typing"><i></i><i></i><i></i></div>` : ""}</div>
    </div>`;
  }

  private item(it: HistoryItem, i: number, a: AgentModel): string {
    switch (it.kind) {
      case "task":
        return "";
      case "text": {
        const p = prose(it.text);
        return p ? `<div class="it say">${esc(p)}</div>` : "";
      }
      case "tool": {
        const st = it.ok === undefined ? "run" : it.ok ? "ok" : "bad";
        const k = `t:${it.call_id}`;
        const open = !!it.diff !== this.open.has(k);
        return `<div class="it call fold ${st}${open ? " open" : ""}" data-k="${k}"><span class="tk tk-${toolKind(it.name)}">${esc(it.name)}</span><code class="arg">${esc(toolPath(it.args, it.diff))}</code><span class="st ${st}">${st === "run" ? `<i class="spin"></i>` : st === "ok" ? "ok" : "failed"}</span>
          <div class="more">${it.diff ? `<pre class="diff">${miniDiff(it.diff)}</pre>` : it.result ? `<pre>${esc(it.result.slice(0, 3000))}</pre>` : ""}</div></div>`;
      }
      case "check": {
        const k = `c:${i}`;
        const open = !it.check.ok !== this.open.has(k);
        return `<div class="it ckline ${it.check.ok ? "ok" : "bad"} fold${open ? " open" : ""}" data-k="${k}"><span class="badge ${it.check.ok ? "ok" : "bad"}">${it.check.ok ? ICONS.check : ICONS.x}</span><span>${checkLine(it.check)}</span><div class="more">${unitTable(it.check)}</div></div>`;
      }
      case "state":
        return `<div class="it ev" style="--c:${theme.stateCss(it.state)}"><span class="chip">${esc(it.state)}</span> ${esc(it.detail)}</div>`;
      case "guard":
        return `<div class="it ev warn"><b>guard ${it.event.blocked ? "stopped" : "allowed"}</b> ${esc(it.event.rule)} <code>${esc(it.event.detail).slice(0, 200)}</code></div>`;
      case "done":
        return `<div class="it done" style="--c:${theme.stateCss(it.state)}"><div class="k">finished · ${esc(it.state)}</div><div>${esc(it.summary)}</div></div>`;
      case "learned":
        return `<div class="it ev learn"><b>learned ${it.added} new</b><ul>${it.lessons.map((l) => `<li>${esc(l)}</li>`).join("")}</ul></div>`;
    }
    void a;
    return "";
  }
}

function step(d: number) {
  const list = store.list();
  if (!list.length) return;
  const i = list.findIndex((a) => a.id === store.selected);
  const next = i < 0 ? (d > 0 ? 0 : list.length - 1) : (i + d + list.length) % list.length;
  store.select(list[next].id);
}
export const stepAgent = step;

/** A donut of parts, as SVG. */
function dial(parts: { v: number; c: string }[]): string {
  const total = parts.reduce((s, p) => s + p.v, 0) || 1;
  const R = 44;
  const C = 2 * Math.PI * R;
  let off = 0;
  const arcs = parts
    .filter((p) => p.v > 0)
    .map((p) => {
      const len = (p.v / total) * C;
      const s = `<circle r="${R}" cx="56" cy="56" fill="none" stroke="${p.c}" stroke-width="9" stroke-dasharray="${Math.max(0, len - 2).toFixed(2)} ${(C - len + 2).toFixed(2)}" stroke-dashoffset="${(-off).toFixed(2)}" transform="rotate(-90 56 56)"/>`;
      off += len;
      return s;
    })
    .join("");
  return `<svg class="dial" viewBox="0 0 112 112" width="112" height="112"><circle r="${R}" cx="56" cy="56" fill="none" class="track" stroke-width="9"/>${arcs}</svg>`;
}

/** The agent's states as one horizontal strip. */
function stateStrip(a: AgentModel, now: number): string {
  const end = a.t1 ?? now;
  const span = Math.max(1, end - a.t0);
  const segs = a.segs
    .map((s, i) => {
      const t1 = i + 1 < a.segs.length ? a.segs[i + 1].t0 : end;
      const x = ((s.t0 - a.t0) / span) * 100;
      const w = Math.max(0.3, ((t1 - s.t0) / span) * 100);
      return `<i style="left:${x.toFixed(2)}%;width:${w.toFixed(2)}%;background:${theme.stateCss(s.state, s.state === "thinking" ? 0.55 : 0.9)}" title="${s.state}"></i>`;
    })
    .join("");
  const checks = a.checks.map((c) => `<b class="${c.ok ? "ok" : "bad"}" style="left:${(((c.t - a.t0) / span) * 100).toFixed(2)}%"></b>`).join("");
  return `<div class="sstrip">${segs}${checks}</div>`;
}
