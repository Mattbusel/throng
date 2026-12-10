import "@fontsource-variable/hanken-grotesk";
import "@fontsource-variable/martian-mono";
import "@fontsource/instrument-serif/400.css";
import "@fontsource/instrument-serif/400-italic.css";
import "./style.css";

import { Field, STATE_RGB } from "./field";
import { Lanes } from "./lanes";
import { transport } from "./transport";
import { Palette, type Command } from "./palette";
import { Timeline, Tracker, Wall } from "./views";
import type { AgentRow, AgentState, Batch, CheckBrief, EnvInfo, FieldFrame, HistoryItem, KnowledgeView, Metrics, SwarmEvent, SwarmResult, SwarmSnapshot, ToolRequest } from "./types";

// ---------- tiny DOM helpers ----------

const $ = <T extends HTMLElement = HTMLElement>(sel: string, root: ParentNode = document) => root.querySelector(sel) as T;
const esc = (s: unknown) => String(s ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]!);
const fmtInt = (n: number) => (n >= 1e6 ? `${(n / 1e6).toFixed(n >= 1e7 ? 0 : 1)}M` : n >= 1e4 ? `${(n / 1e3).toFixed(0)}k` : n >= 1e3 ? `${(n / 1e3).toFixed(1)}k` : `${Math.round(n)}`);
const fmtMs = (ms: number) => (ms < 1000 ? `${Math.round(ms)} ms` : ms < 60_000 ? `${(ms / 1000).toFixed(1)} s` : ms < 3_600_000 ? `${Math.floor(ms / 60_000)}m ${Math.round((ms % 60_000) / 1000)}s` : `${(ms / 3_600_000).toFixed(1)} h`);
const fmtBytes = (b: number) => (b >= 1 << 30 ? `${(b / (1 << 30)).toFixed(1)} GB` : `${Math.round(b / (1 << 20))} MB`);
const rgb = (s: AgentState) => `rgb(${STATE_RGB[s].map((v) => Math.round(v * 255)).join(",")})`;

// ---------- layout ----------

document.querySelector("#app")!.innerHTML = `
<header class="top">
  <div class="brand"><span class="mark"></span><span class="word">throng</span></div>
  <div class="run">
    <span class="pill" id="status">idle</span>
    <span class="goal" id="goal">No swarm running</span>
  </div>
  <div class="actions">
    <button class="ghost cmdk" id="cmdk" title="Command bar"><span>Commands</span><kbd>Ctrl</kbd><kbd>K</kbd></button>
    <button class="ghost" id="stop" hidden>Stop</button>
    <button class="ghost" id="new">New swarm</button>
    <button class="better" id="better"><span class="spark"></span>Make better</button>
  </div>
</header>
<main class="grid">
  <section class="field-wrap panel">
    <canvas id="field"></canvas><canvas id="field-ui"></canvas>
    <div class="wall" id="wall" hidden></div>
    <div class="timeline" id="timeline" hidden><canvas id="tl"></canvas></div>
    <div class="views seg" id="views" hidden><button data-v="field" class="on">Field <kbd>1</kbd></button><button data-v="wall">Wall <kbd>2</kbd></button><button data-v="timeline">Timeline <kbd>3</kbd></button></div>
    <div class="counters" id="counters"></div>
    <div class="legend" id="legend"></div>
    <div class="empty" id="empty">
      <h1>A swarm of agents,<br><em>one engine underneath.</em></h1>
      <p>Point throng at a repository and give it a goal. Hundreds of agents work in parallel, each in its own overlay of the repo, and every build and test they ask for goes through one shared engine that caches results by content, merges identical runs and pins urgent work to your fastest cores.</p>
      <div class="cta"><button class="better big" id="empty-better"><span class="spark"></span>Make a project better</button><button class="ghost big" id="empty-new">Give it a goal</button></div>
      <p class="small">Make better runs in rounds. A planner picks the most valuable improvements, agents work them in parallel, and only changes the real test suite passes are kept. Then the swarm writes down what it learned, so every round and every future run starts smarter.</p>
    </div>
    <div class="result" id="result" hidden></div>
  </section>
  <aside class="side panel">
    <div class="side-head"><div class="tabs" id="tabs"><button data-tab="activity" class="on">Activity</button><button data-tab="knowledge">Knowledge <i id="kcount"></i></button><button data-tab="tools">Tools <i id="tcount" class="warm"></i></button></div><span id="side-title" hidden></span><button class="ghost small" id="side-close" hidden>Back</button></div>
    <div class="side-body" id="side"></div>
    <section class="stats" id="stats"></section>
  </aside>
  <section class="lanes-wrap panel">
    <div class="panel-head"><span>Core lanes</span><span class="hint">blocking <i class="sw warm"></i> speculative <i class="sw cool"></i> hit <i class="sw hit"></i> joined <i class="sw join"></i></span></div>
    <div class="lanes-canvas"><canvas id="lanes"></canvas></div>
  </section>
</main>
<div class="scrim" id="launch" hidden></div>
<div class="toast" id="toast" hidden></div>
`;

const field = new Field($<HTMLCanvasElement>("#field"), $<HTMLCanvasElement>("#field-ui"));
const lanes = new Lanes($<HTMLCanvasElement>("#lanes"));
const tracker = new Tracker();
const wall = new Wall($("#wall"), tracker);
const timeline = new Timeline($<HTMLCanvasElement>("#tl"), tracker);

const STATES: AgentState[] = ["queued", "thinking", "tool", "checking", "verified", "failed", "blocked", "done", "stopped"];
$("#legend").innerHTML = STATES.map((s) => `<span><i style="background:${rgb(s)}"></i>${s}</span>`).join("");

function toast(msg: string, bad = false) {
  const t = $("#toast");
  t.textContent = msg;
  t.className = `toast${bad ? " bad" : ""}`;
  t.hidden = false;
  clearTimeout((t as unknown as { _h: number })._h);
  (t as unknown as { _h: number })._h = window.setTimeout(() => (t.hidden = true), 5000);
}

// ---------- state ----------

let env: EnvInfo | null = null;
let swarmId: string | null = null;
let snap: SwarmSnapshot | null = null;
let rows = new Map<string, AgentRow>();
let selected: string | null = null;
let result: SwarmResult | null = null;
let patchText: string | null = null;
const currentPatch = () => patchText;
let metrics: Metrics | null = null;
const feed: { t: number; html: string; cls: string }[] = [];
let agentItems: HistoryItem[] = [];
let agentRefresh = 0;
type Tab = "activity" | "knowledge" | "tools";
let tab: Tab = "activity";
let toolReqs: ToolRequest[] = [];
let knowledge: KnowledgeView | null = null;
let repoPath: string | null = null;
let kTimer = 0;

// ---------- events ----------

transport.listen((p) => {
  if (p.t === "batch") onBatch(p);
  else if (p.t === "field") onField(p);
  else if (p.t === "metrics") onMetrics(p);
});

function onField(f: FieldFrame) {
  if (f.swarm !== swarmId) {
    swarmId = f.swarm;
    void refreshSnapshot();
  }
  field.setAgents(f.ids);
  field.setStates(f.states);
  field.setActivity(f.activity);
  setIdle(f.ids.length === 0);
}

function pushFeed(html: string, cls = "") {
  feed.push({ t: Date.now(), html, cls });
  if (feed.length > 400) feed.splice(0, feed.length - 400);
  if (!selected) scheduleSide();
}

function checkLine(c: CheckBrief): string {
  const passed = c.units.reduce((a, u) => a + u.passed, 0);
  const failed = c.units.reduce((a, u) => a + u.failed, 0);
  return `${c.ok ? "passed" : "failed"} ${esc(c.profile)} · ${passed} ok${failed ? `, ${failed} failing` : ""} · ${esc(c.outcome)} · ${fmtMs(c.wait_ms)}`;
}

function onBatch(b: Batch) {
  for (const e of b.engine) {
    lanes.onEvent(e);
    if (e.type === "cache_hit") field.fly(e.agent, "hit");
    else if (e.type === "coalesced") field.fly(e.agent, "coalesced");
    else if (e.type === "job_queued" && e.agent !== "engine") field.fly(e.agent, "check");
    else if (e.type === "project_ready") pushFeed(`engine ready for <b>${esc(e.project)}</b>: ${e.units} test units learned in ${fmtMs(e.ms)}`, "sys");
  }
  let touchSelected = false;
  for (const e of b.events) {
    if (swarmId && e.swarm !== swarmId && e.type !== "swarm_started") continue;
    onEvent(e);
    if ("agent" in e && e.agent === selected) touchSelected = true;
  }
  for (const t of b.tokens) if (!swarmId || t.swarm === swarmId) tracker.text(t.agent, t.text);
  if (selected) {
    for (const t of b.tokens) {
      if (t.agent !== selected) continue;
      const last = agentItems[agentItems.length - 1];
      if (last && last.kind === "text") last.text += t.text;
      else agentItems.push({ kind: "text", text: t.text });
      touchSelected = true;
    }
  }
  if (touchSelected) scheduleAgent();
}

function onEvent(e: SwarmEvent) {
  switch (e.type) {
    case "swarm_started":
      swarmId = e.swarm;
      result = null;
      tracker.reset();
      $("#result").hidden = true;
      setIdle(false);
      setStatus("running", e.goal);
      pushFeed(`swarm started: <b>${e.agents}</b> agents · ${esc(e.pattern)} · ${esc(e.provider)}/${esc(e.model)}`, "sys");
      break;
    case "agent_spawned":
      tracker.spawned(e.agent, e.idx, e.role, e.task);
      break;
    case "tool_call":
      tracker.toolCall(e.agent, e.name, e.args);
      break;
    case "agent_state":
      field.setState(e.agent, e.state);
      tracker.state(e.agent, e.state);
      if (e.state === "blocked") pushFeed(`<a data-agent="${esc(e.agent)}">${esc(e.agent)}</a> blocked: ${esc(e.detail)}`, "warn");
      break;
    case "check":
      field.fly(e.agent, e.check.ok ? "pass" : "fail");
      tracker.check(e.agent, e.check.ok);
      pushFeed(`<a data-agent="${esc(e.agent)}">${esc(e.agent)}</a> ${checkLine(e.check)}`, e.check.ok ? "ok" : "bad");
      break;
    case "guard":
      if (e.event.blocked) pushFeed(`guard stopped <a data-agent="${esc(e.event.agent)}">${esc(e.event.agent)}</a>: ${esc(e.event.rule)} · <code>${esc(e.event.detail).slice(0, 140)}</code>`, "warn");
      break;
    case "bus":
      pushFeed(`<a data-agent="${esc(e.message.from)}">${esc(e.message.from)}</a> → ${esc(e.message.to)}: ${esc(e.message.text).slice(0, 200)}`, "bus");
      break;
    case "agent_done":
      tracker.done(e.agent, e.state, e.steps, e.tokens);
      pushFeed(`<a data-agent="${esc(e.agent)}">${esc(e.agent)}</a> ${esc(e.state)} · ${e.files_changed} files +${e.added} −${e.removed} · ${e.steps} steps`, e.state === "verified" ? "ok" : e.state === "failed" ? "bad" : "");
      break;
    case "learned":
      field.fly(e.agent, "learn");
      pushFeed(`<a data-agent="${esc(e.agent)}">${esc(e.agent)}</a> <span class="learn">learned</span> ${esc(e.lessons[0] ?? "").slice(0, 180)}${e.lessons.length > 1 ? ` <i>+${e.lessons.length - 1} more</i>` : ""}`, "learn");
      scheduleKnowledge();
      break;
    case "tool_requested":
      pushFeed(`<a data-agent="${esc(e.agent)}">${esc(e.agent)}</a> <span class="wanttool">wants</span> <b>${esc(e.name)}</b> ${esc(e.why).slice(0, 140)} <i>(${e.votes} vote${e.votes === 1 ? "" : "s"})</i>`, "tool");
      void loadTools();
      break;
    case "merge":
      pushFeed(`merge of ${e.agents.length} agents ${e.ok ? "succeeded" : "failed"}: ${esc(e.detail)}`, e.ok ? "ok" : "bad");
      break;
    case "log":
      pushFeed(esc(e.text), e.level === "error" ? "bad" : e.level === "warn" ? "warn" : "sys");
      break;
    case "swarm_done":
      tracker.finish();
      setStatus(e.status, snap?.goal ?? "");
      pushFeed(`swarm ${esc(e.status)} in ${fmtMs(e.wall_ms)}: ${esc(e.summary)}`, e.status === "verified" || e.status === "done" ? "ok" : "warn");
      void refreshSnapshot().then(() => showResult());
      break;
    default:
      break;
  }
}

function setStatus(status: string, goal: string) {
  const s = $("#status");
  s.textContent = status;
  s.className = `pill ${status}`;
  $("#goal").textContent = goal || "No swarm running";
  const live = status === "running" || status === "preparing";
  const stop = $<HTMLButtonElement>("#stop");
  stop.hidden = !live;
  if (!live) {
    stop.disabled = false;
    stop.textContent = "Stop";
  }
}

/** Idle: welcome text, no legend or counters, and the field core moved aside. */
function setIdle(idle: boolean) {
  $("#empty").hidden = !idle;
  $("#legend").hidden = idle || view !== "field";
  $("#counters").hidden = idle;
  $("#views").hidden = idle;
  field.setIdle(idle);
}

async function refreshSnapshot() {
  try {
    const r = await transport.call<{ swarm: SwarmSnapshot; result: SwarmResult | null; patch_text: string | null; spec?: { repo: string } } | null>("snapshot", { id: swarmId });
    if (!r) return;
    if (r.spec?.repo && r.spec.repo !== repoPath) {
      repoPath = r.spec.repo;
      scheduleKnowledge();
    }
    if (snap && snap.id !== r.swarm.id) tracker.reset(r.swarm.started_ms || Date.now());
    snap = r.swarm;
    swarmId = snap.id;
    rows = new Map(snap.agents.map((a) => [a.id, a]));
    tracker.seed(snap.agents, snap.started_ms);
    if (result && !tracker.end) tracker.finish(snap.started_ms && result.wall_ms ? snap.started_ms + result.wall_ms : Date.now());
    result = r.result;
    patchText = r.patch_text;
    setStatus(snap.status, snap.goal);
    if (snap.agents.length) setIdle(false);
  } catch {
    /* backend busy; next tick retries */
  }
}
setInterval(() => {
  if (swarmId) void refreshSnapshot();
}, 1500);

// ---------- metrics ----------

function stat(label: string, value: string, sub = "", cls = "") {
  return `<div class="stat ${cls}"><div class="v">${value}</div><div class="l">${label}</div>${sub ? `<div class="s">${sub}</div>` : ""}</div>`;
}

function onMetrics(m: Metrics) {
  metrics = m;
  const sw = m.swarm;
  $("#counters").innerHTML = sw
    ? `<div><b>${fmtInt(sw.alive)}</b><span>working</span></div><div class="ok"><b>${fmtInt(sw.verified)}</b><span>verified</span></div><div class="bad"><b>${fmtInt(sw.failed)}</b><span>failed</span></div><div class="dim"><b>${fmtMs(sw.elapsed_ms)}</b><span>elapsed</span></div>`
    : "";
  const e = m.engine;
  const served = e.hits + e.coalesced;
  const reuse = e.requests ? Math.round((100 * (served + e.partial * 0.5)) / e.requests) : 0;
  const budget = sw && (sw.budget_tokens || sw.budget_usd) ? `of ${sw.budget_tokens ? fmtInt(sw.budget_tokens) : `$${sw.budget_usd}`}` : "";
  $("#stats").innerHTML = `
    <div class="panel-head"><span>Throughput</span><span class="hint">${m.mem ? `${fmtBytes(m.mem.total - m.mem.avail)} / ${fmtBytes(m.mem.total)} RAM` : ""}</span></div>
    <div class="stat-grid">
      ${stat("tokens / s", fmtInt(m.llm.tokens_per_sec), `${m.llm.inflight} in flight · ${m.llm.waiting} waiting`)}
      ${stat("tokens used", fmtInt(sw?.tokens ?? m.llm.input_tokens + m.llm.output_tokens + (m.llm.cache_read_tokens ?? 0) + (m.llm.cache_write_tokens ?? 0)), sw && sw.cost > 0 ? `$${sw.cost.toFixed(3)} ${budget}` : budget)}
      ${stat("checks", fmtInt(e.requests), `${e.ran} ran · ${e.partial} partial`)}
      ${stat("served without running", `${reuse}%`, `${e.hits} hits · ${e.coalesced} joined`, "ok")}
      ${stat("compute saved", fmtMs(e.saved_ms), `${fmtMs(e.cpu_ms)} CPU spent`)}
      ${stat("engine jobs", `${m.jobs_running}`, `${m.jobs_queued} queued · ${m.cache_entries} cached`)}
    </div>
    ${m.llm.errors || m.llm.breaker_trips ? `<div class="warnline">${m.llm.errors} model errors · ${m.llm.retries} retries · ${m.llm.breaker_trips} breaker trips</div>` : ""}
    ${sw?.stop_reason ? `<div class="warnline">stopped: ${esc(sw.stop_reason)}</div>` : ""}`;
}

// ---------- side panel: activity feed or agent inspector ----------

let sidePending = false;
function scheduleSide() {
  if (sidePending) return;
  sidePending = true;
  requestAnimationFrame(() => {
    sidePending = false;
    renderSide();
  });
}

function scheduleAgent() {
  const now = performance.now();
  if (now - agentRefresh > 900) {
    agentRefresh = now;
    void loadAgent();
  } else scheduleSide();
}

async function loadAgent() {
  if (!selected) return;
  try {
    const r = await transport.call<{ row: AgentRow | null; items: HistoryItem[] }>("agent", { id: swarmId, agent: selected });
    if (r.row) rows.set(r.row.id, r.row);
    agentItems = r.items;
  } catch (e) {
    toast(String(e), true);
  }
  scheduleSide();
}

function select(id: string | null) {
  selected = id;
  field.select(id);
  wall.selected = timeline.selected = id;
  tracker.version++;
  agentItems = [];
  $("#side-title").textContent = id ?? "";
  $("#side-title").hidden = !id;
  $("#tabs").hidden = !!id;
  $("#side-close").hidden = !id;
  if (id) void loadAgent();
  renderSide();
}
field.onSelect = select;
wall.onSelect = timeline.onSelect = (id) => select(id);

type View = "field" | "wall" | "timeline";
let view: View = "field";
function setView(v: View) {
  view = v;
  document.querySelectorAll<HTMLButtonElement>("#views button").forEach((b) => b.classList.toggle("on", b.dataset.v === v));
  wall.show(v === "wall");
  timeline.show(v === "timeline");
  $("#field-ui").style.pointerEvents = v === "field" ? "" : "none";
  $(".field-wrap").classList.toggle("dimmed", v !== "field");
  $("#legend").hidden = v !== "field" || !$("#empty").hidden;
  try {
    localStorage.setItem("throng.view", v);
  } catch {
    /* private mode */
  }
}
document.querySelectorAll<HTMLButtonElement>("#views button").forEach((b) => (b.onclick = () => setView(b.dataset.v as View)));
$("#side-close").onclick = () => select(null);
$("#side").addEventListener("click", (ev) => {
  const a = (ev.target as HTMLElement).closest("[data-agent]") as HTMLElement | null;
  if (a) select(a.dataset.agent!);
  const t = (ev.target as HTMLElement).closest(".fold") as HTMLElement | null;
  if (t) t.classList.toggle("open");
});

function unitTable(c: CheckBrief): string {
  return `<table class="units">${c.units
    .map(
      (u) =>
        `<tr class="${u.ok ? "ok" : "bad"}"><td>${u.ok ? "✓" : "✗"}</td><td>${esc(u.unit)}</td><td>${u.passed}${u.failed ? `/<b>${u.failed}</b>` : ""}</td><td>${u.cached ? `cached${u.ran_for ? ` from ${esc(u.ran_for)}` : ""}` : "ran"}</td></tr>${
          !u.ok && u.output_tail ? `<tr class="tail"><td colspan="4"><pre>${esc(u.output_tail)}</pre></td></tr>` : ""
        }${u.flaky.length ? `<tr class="flaky"><td colspan="4">flaky, passed on re-run: ${esc(u.flaky.join(", "))}</td></tr>` : ""}`,
    )
    .join("")}</table>`;
}

function diffHtml(d: string): string {
  return d
    .split("\n")
    .slice(0, 400)
    .map((l) => `<span class="${l.startsWith("+") && !l.startsWith("+++") ? "add" : l.startsWith("-") && !l.startsWith("---") ? "del" : l.startsWith("@@") ? "hunk" : ""}">${esc(l)}</span>`)
    .join("\n");
}

function renderItem(it: HistoryItem): string {
  switch (it.kind) {
    case "task":
      return `<div class="it task"><div class="k">${esc(it.role)} · task</div><div>${esc(it.task)}</div></div>`;
    case "text":
      return it.text.trim() ? `<div class="it text">${esc(it.text.trim())}</div>` : "";
    case "tool": {
      const state = it.ok === undefined ? "run" : it.ok ? "ok" : "bad";
      return `<div class="it tool ${state} fold"><div class="k"><span class="dot"></span>${esc(it.name)} <span class="args">${esc(it.args).slice(0, 110)}</span></div>
        <div class="more">${it.result ? `<pre>${esc(it.result)}</pre>` : ""}${it.diff ? `<pre class="diff">${diffHtml(it.diff)}</pre>` : ""}</div></div>`;
    }
    case "check":
      return `<div class="it check ${it.check.ok ? "ok" : "bad"}"><div class="k">${checkLine(it.check)}</div>${unitTable(it.check)}</div>`;
    case "state":
      return `<div class="it state" style="--c:${rgb(it.state)}"><span class="chip">${esc(it.state)}</span> ${esc(it.detail)}</div>`;
    case "guard":
      return `<div class="it guard ${it.event.blocked ? "bad" : ""}"><div class="k">guard · ${esc(it.event.rule)} · ${it.event.blocked ? "blocked" : "allowed"}</div><code>${esc(it.event.detail)}</code></div>`;
    case "done":
      return `<div class="it done" style="--c:${rgb(it.state)}"><div class="k">finished · ${esc(it.state)}</div><div>${esc(it.summary)}</div></div>`;
    case "learned":
      return `<div class="it learned"><div class="k">learned · ${it.added} new</div><ul>${it.lessons.map((l) => `<li>${esc(l)}</li>`).join("")}</ul></div>`;
  }
}

function renderKnowledge(): string {
  if (!repoPath) return `<div class="quiet">Start a swarm or Make better on a project, and what the agents learn about it appears here.</div>`;
  const k = knowledge;
  if (!k) return `<div class="quiet">Loading…</div>`;
  const live = k.lessons.filter((l) => !l.retired);
  const rate = k.agents ? Math.round((100 * k.verified) / k.agents) : 0;
  const lesson = (l: KnowledgeView["lessons"][number]) => {
    const n = l.shown + l.held;
    const measured = n >= 4;
    const pct = Math.round(l.effect * 100);
    const w = Math.min(50, Math.abs(pct) / 2);
    const bar = measured
      ? `<span class="eff ${pct >= 0 ? "pos" : "neg"}"><i style="${pct >= 0 ? `left:50%;width:${w}%` : `right:50%;width:${w}%`}"></i></span><b class="${pct > 4 ? "pos" : pct < -4 ? "neg" : ""}">${pct > 0 ? "+" : ""}${pct}%</b>`
      : `<span class="new">new</span>`;
    return `<div class="lesson ${l.retired ? "retired" : ""}"><div class="lt">${esc(l.text)}</div><div class="lm">${bar}<span>${measured ? `shown ${l.shown_ok}/${l.shown} ok · withheld ${l.held_ok}/${l.held} ok` : `n=${n}`}</span><span>· ${esc(l.source)}${l.echoes ? ` · echoed ${l.echoes}x` : ""}</span></div></div>`;
  };
  const breaks = Object.entries(k.breaks ?? {}).slice(0, 10);
  return `<div class="kn">
    <div class="khead"><div><b>${k.agents}</b><span>agents worked here</span></div><div><b>${rate}%</b><span>verified</span></div><div><b>${live.length}</b><span>lessons</span></div><div><b>${k.cycles}</b><span>rounds</span></div></div>
    <p class="kexp">Each lesson is shown to some agents and withheld from others at random. The bar is the measured change in their success rate. Lessons that hurt are retired automatically.</p>
    ${live.map(lesson).join("") || `<div class="quiet">No lessons yet. Agents write them as they finish; Make better adds more after every round.</div>`}
    ${breaks.length ? `<div class="ksec">Fragile files</div>${breaks.map(([f, t]) => `<div class="frag"><code>${esc(f)}</code> broke ${Object.keys(t).slice(0, 4).map(esc).join(", ")}</div>`).join("")}` : ""}
    ${k.lessons.some((l) => l.retired) ? `<div class="ksec">Retired</div>${k.lessons.filter((l) => l.retired).map(lesson).join("")}` : ""}
    ${k.attempts.length ? `<div class="ksec">Recent attempts</div>${k.attempts.slice(0, 25).map((a) => `<div class="att ${a.outcome === "verified" ? "ok" : a.outcome === "failed" ? "bad" : ""}"><span>${esc(a.outcome)}</span> ${esc(a.task).slice(0, 140)}${a.outcome !== "verified" && a.reason ? `<em>${esc(a.reason).slice(0, 200)}</em>` : ""}</div>`).join("")}` : ""}
    <div class="kfoot"><code>${esc(k.dir)}\\KNOWLEDGE.md</code><button class="ghost small" id="kforget">Forget this project</button></div>
  </div>`;
}

function scheduleKnowledge() {
  clearTimeout(kTimer);
  kTimer = window.setTimeout(() => void loadKnowledge(), 400);
}

async function loadKnowledge() {
  if (!repoPath) return;
  try {
    knowledge = await transport.call<KnowledgeView>("knowledge", { repo: repoPath });
    const live = knowledge.lessons.filter((l) => !l.retired).length;
    $("#kcount").textContent = live ? String(live) : "";
    field.setMemory(live);
    if (tab === "knowledge" && !selected) renderSide();
  } catch {
    /* repo gone or busy */
  }
}

function setTab(t: Tab) {
  tab = t;
  document.querySelectorAll<HTMLButtonElement>("#tabs button").forEach((b) => b.classList.toggle("on", b.dataset.tab === t));
  if (t === "knowledge") void loadKnowledge();
  if (t === "tools") void loadTools();
  renderSide();
}

async function loadTools() {
  try {
    toolReqs = await transport.call<ToolRequest[]>("tool_requests");
    const open = toolReqs.filter((r) => r.status === "open").length;
    $("#tcount").textContent = open ? String(open) : "";
    if (tab === "tools" && !selected) renderSide();
  } catch {
    /* busy */
  }
}

function renderTools(): string {
  if (!toolReqs.length)
    return `<div class="quiet">When an agent knows an open-source tool that would make its task easier, it asks for it here. throng never installs anything itself: you decide, and it notices when the tool shows up on your PATH.</div>`;
  const row = (r: ToolRequest) => `<div class="treq ${r.status}">
      <div class="tr1"><b>${esc(r.name)}</b><span class="tst">${r.status === "open" ? "wanted" : r.status}</span><span class="votes">${r.asked_by.length} vote${r.asked_by.length === 1 ? "" : "s"}</span></div>
      ${r.reasons.slice(0, 3).map((w) => `<div class="why">${esc(w)}</div>`).join("")}
      ${r.install && r.status === "open" ? `<div class="inst"><code>${esc(r.install)}</code><button class="ghost small" data-copy="${esc(r.install)}">Copy</button></div>` : ""}
      ${r.status === "open" ? `<div class="tbtns"><button class="ghost small" data-tstatus="installed" data-tid="${esc(r.id)}">I installed it</button><button class="ghost small" data-tstatus="dismissed" data-tid="${esc(r.id)}">Dismiss</button></div>` : ""}
    </div>`;
  return `<div class="kn"><p class="kexp">Tools agents asked for, most wanted first. Install the ones you want; agents are told when they become available.</p>${toolReqs.map(row).join("")}</div>`;
}
setInterval(() => void loadTools(), 15000);
void loadTools();
document.querySelectorAll<HTMLButtonElement>("#tabs button").forEach((b) => (b.onclick = () => {
  if (selected) select(null);
  setTab(b.dataset.tab as Tab);
}));

function renderSide() {
  const side = $("#side");
  const stick = side.scrollTop + side.clientHeight >= side.scrollHeight - 30;
  if (!selected && tab === "tools") {
    side.innerHTML = renderTools();
    side.querySelectorAll<HTMLButtonElement>("[data-copy]").forEach((b) => (b.onclick = () => {
      void navigator.clipboard?.writeText(b.dataset.copy ?? "");
      b.textContent = "Copied";
    }));
    side.querySelectorAll<HTMLButtonElement>("[data-tstatus]").forEach((b) => (b.onclick = async () => {
      await transport.call("tool_request", { id: b.dataset.tid, status: b.dataset.tstatus });
      void loadTools();
    }));
    return;
  }
  if (!selected && tab === "knowledge") {
    side.innerHTML = renderKnowledge();
    const f = document.getElementById("kforget");
    if (f)
      f.onclick = async () => {
        if (!repoPath || !confirm("Forget everything throng has learned about this project?")) return;
        await transport.call("forget", { repo: repoPath });
        void loadKnowledge();
      };
    return;
  }
  if (!selected) {
    side.innerHTML = feed.length
      ? `<div class="feed">${feed
          .slice(-160)
          .map((f) => `<div class="ev ${f.cls}"><time>${new Date(f.t).toLocaleTimeString([], { hour12: false })}</time><span>${f.html}</span></div>`)
          .join("")}</div>`
      : `<div class="quiet">Events from the swarm appear here: checks, cache hits, guard stops, messages between agents. Click any agent in the field to follow it.</div>`;
  } else {
    const r = rows.get(selected);
    const head = r
      ? `<div class="agent-head" style="--c:${rgb(r.state)}">
          <div class="row1"><span class="chip">${esc(r.state)}</span><span class="role">${esc(r.role)}</span></div>
          <div class="task">${esc(r.task)}</div>
          <div class="nums"><span><b>${r.steps}</b> steps</span><span><b>${fmtInt(r.tokens)}</b> tokens</span><span><b>${r.files}</b> files <i class="add">+${r.added}</i> <i class="del">−${r.removed}</i></span><span><b>${r.checks}</b> checks${r.check_ok === null ? "" : r.check_ok ? " ✓" : " ✗"}</span></div>
        </div>`
      : "";
    side.innerHTML = head + `<div class="items">${agentItems.map(renderItem).join("")}</div>`;
  }
  if (stick) side.scrollTop = side.scrollHeight;
}
renderSide();

// ---------- result card ----------

function showResult(past?: { result: SwarmResult; patch_text: string | null }) {
  const r = past?.result ?? result;
  if (!r) return;
  const patchText = past ? past.patch_text : currentPatch();
  const el = $("#result");
  const canApply = !past && !r.applied && !!r.verified?.ok && !!patchText;
  el.hidden = false;
  el.innerHTML = `<div class="card">
    <div class="k">${past ? "past run · " : ""}swarm ${esc(r.status)}</div>
    <h2>${r.verified_agents} of ${r.agents} agents produced a verified change</h2>
    <p class="sum">${esc(r.summary)}</p>
    <div class="facts">
      <span><b>${fmtMs(r.wall_ms)}</b> wall</span><span><b>${fmtInt(r.tokens)}</b> tokens</span>${r.cost_usd > 0 ? `<span><b>$${r.cost_usd.toFixed(3)}</b></span>` : ""}
      ${r.winner ? `<span>winner ${past ? `<b>${esc(r.winner)}</b>` : `<a data-agent="${esc(r.winner)}">${esc(r.winner)}</a>`}</span>` : ""}
    </div>
    ${r.verified ? `<div class="verified ${r.verified.ok ? "" : "bad"}">${checkLine(r.verified)}</div>` : ""}
    ${r.branch ? `<div class="line">branch <code>${esc(r.branch)}</code></div>` : ""}
    ${r.applied ? `<div class="line applied">✓ applied to your repo</div>` : ""}
    <div class="line">run folder <code>${esc(r.run_dir)}</code></div>
    ${patchText ? `<details open><summary>the change <span class="dstat">${diffStat(patchText)}</span></summary><pre class="diff">${diffHtml(patchText)}</pre></details>` : `<div class="line quiet">No change was kept.</div>`}
    ${r.patch ? `<div class="line">patch file <code>${esc(r.patch)}</code></div>` : ""}
    <div class="btns"><span class="err" id="res-err"></span>
      ${patchText ? `<button class="ghost" id="res-copy">Copy patch</button>` : ""}
      <button class="ghost" id="res-close">Close</button>
      ${canApply ? `<button class="primary" id="res-apply">Apply to my repo</button>` : `<button class="primary" id="res-new">New swarm</button>`}
    </div>
  </div>`;
  $("#res-close").onclick = () => (el.hidden = true);
  const nw = document.getElementById("res-new");
  if (nw) nw.onclick = () => openLaunch();
  const cp = document.getElementById("res-copy");
  if (cp)
    cp.onclick = () => {
      void navigator.clipboard?.writeText(patchText ?? "");
      cp.textContent = "Copied";
    };
  const ap = document.getElementById("res-apply") as HTMLButtonElement | null;
  if (ap) ap.onclick = () => void applyResult(ap);
  el.querySelectorAll<HTMLElement>("[data-agent]").forEach((a) => (a.onclick = () => select(a.dataset.agent!)));
}

function diffStat(d: string): string {
  let add = 0;
  let del = 0;
  const files = new Set<string>();
  for (const l of d.split("\n")) {
    if (l.startsWith("+++ ")) files.add(l.slice(4).replace(/^b\//, ""));
    else if (l.startsWith("+")) add++;
    else if (l.startsWith("-") && !l.startsWith("---")) del++;
  }
  return `${files.size} file${files.size === 1 ? "" : "s"} <i class="add">+${add}</i> <i class="del">−${del}</i>`;
}

async function applyResult(btn: HTMLButtonElement) {
  btn.disabled = true;
  btn.textContent = "Applying…";
  try {
    const r = await transport.call<{ applied: string[] }>("apply", { id: swarmId });
    toast(`Applied to ${r.applied.length} file${r.applied.length === 1 ? "" : "s"} in your repo.`);
    if (result) result.applied = true;
    showResult();
  } catch (e) {
    $("#res-err").textContent = String(e instanceof Error ? e.message : e);
    btn.disabled = false;
    btn.textContent = "Apply to my repo";
  }
}

interface PastRun {
  id: string;
  goal: string | null;
  repo: string | null;
  pattern: string | null;
  agents: number | null;
  model: string;
  status: string;
  modified_ms: number;
  verified_agents: number | null;
}

async function pastRuns(limit = 30): Promise<PastRun[]> {
  return transport.call<PastRun[]>("history", { limit });
}

async function openPastRun(id: string) {
  if (id === swarmId && result) return showResult();
  select(null);
  try {
    const r = await transport.call<{ result: SwarmResult; patch_text: string | null }>("run_result", { id });
    showResult(r);
  } catch (e) {
    const msg = String(e instanceof Error ? e.message : e);
    toast(/no result/.test(msg) ? "That run stopped before it finished, so there is no result to show." : msg, true);
  }
}

// ---------- launch panel ----------

const PATTERNS: [string, string, string][] = [
  ["fanout", "Fan-out", "Every agent attacks the same goal its own way. The engine verifies each attempt and the best verified one wins."],
  ["map", "Map", "Split the work into items (files, modules, tickets). One agent per item, results merged."],
  ["pipeline", "Pipeline", "Planner, then implementers, then reviewers. Each stage hands its output to the next."],
  ["continuous", "Autonomous", "A coordinator keeps spawning agents for the next most useful task until the budget runs out."],
  ["improve", "Make better", "Rounds of: plan the most valuable improvements, work them in parallel, keep what the tests pass, write down what was learned. Each round starts smarter than the last."],
];

const prefs = (() => {
  try {
    return JSON.parse(localStorage.getItem("throng.launch") ?? "{}") as Record<string, unknown>;
  } catch {
    return {};
  }
})();

function openLaunch(mode: "goal" | "improve" = "goal") {
  const L = $("#launch");
  const improving = mode === "improve";
  const provider = (prefs.provider as string) ?? (env?.ollama.reachable ? "ollama" : env?.keys.anthropic ? "anthropic" : "ollama");
  L.hidden = false;
  L.innerHTML = `<form class="launch" id="lf" autocomplete="off">
    <div class="lhead"><h2>${improving ? "Make it better" : "New swarm"}</h2><button type="button" class="ghost small" id="lx">Close</button></div>
    ${improving ? `<p class="lede">Pick a project. The swarm works in rounds. It plans what to build or fix next, sends as many agents as you allow, keeps only what the real tests pass, and writes down what it learned before the next round. Nothing changes in your files until you apply the result.</p>` : ""}
    <label class="f">Repository
      <div class="row"><input name="repo" required list="repos" placeholder="C:\\path\\to\\repo" value="${esc(prefs.repo ?? "")}"><datalist id="repos"></datalist>${transport.desktop ? `<button type="button" class="ghost" id="pick">Browse</button>` : ""}</div>
      <small>throng snapshots it and works on overlays. Your files are only changed if you tick "apply" below.</small>
    </label>
    <label class="f">${improving ? "Focus (optional)" : "Goal"}
      <textarea name="goal" ${improving ? "" : "required"} rows="${improving ? 2 : 3}" placeholder="${improving ? "Leave empty and the swarm decides, or e.g. a JSON export command, or error handling in the parser" : "Make every test pass on Windows, then remove the unused dependencies"}">${improving ? "" : esc(prefs.goal ?? "")}</textarea>
    </label>
    <div class="f" id="aim-f" ${improving ? "" : "hidden"}>Aim for
      <div class="seg" id="aim"><button type="button" data-v="grow">Grow new things</button><button type="button" data-v="both">Both</button><button type="button" data-v="fix">Fix what exists</button></div>
      <small id="aim-d"></small>
    </div>
    <label class="f" id="rounds-f">Rounds <b id="rounds-v"></b>
      <input type="range" id="rounds" min="1" max="20" step="1" value="${esc(prefs.rounds ?? 3)}">
      <small>Each round: plan, work in parallel, verify, merge, learn. You can stop at any time and keep what was verified.</small>
    </label>
    <div class="f" id="pat-f" ${improving ? "hidden" : ""}>Pattern
      <div class="seg" id="pat">${PATTERNS.map(([k, n]) => `<button type="button" data-v="${k}" class="${(prefs.pattern ?? "fanout") === k ? "on" : ""}">${n}</button>`).join("")}</div>
      <small id="pat-d"></small>
    </div>
    <label class="f" id="items-f" hidden>Items, one per line (leave empty to let the planner split the repo)
      <textarea name="items" rows="3">${esc(prefs.items ?? "")}</textarea>
    </label>
    <div class="f">Agents <b id="ag-v"></b>
      <input type="range" id="ag" min="0" max="1000" step="1">
      <div class="ticks"><span>1</span><span>10</span><span>100</span><span>1000</span><span>5000</span></div>
    </div>
    <div class="f">Model provider
      <div class="seg" id="prov">
        <button type="button" data-v="ollama">Ollama (local)</button><button type="button" data-v="anthropic">Anthropic</button><button type="button" data-v="openai">OpenAI-compatible</button><button type="button" data-v="claude-code">Claude Code</button>
      </div>
      <small id="prov-d"></small>
    </div>
    <div class="two">
      <label class="f">Model <input name="model" list="models" placeholder=""><datalist id="models"></datalist></label>
      <label class="f" id="key-f">API key <input name="api_key" type="password" placeholder="kept in memory for this session"></label>
    </div>
    <label class="f" id="url-f" hidden>Base URL <input name="base_url" placeholder="http://127.0.0.1:8000/v1" value="${esc(prefs.base_url ?? "")}"></label>
    <details class="adv"><summary>Limits and safety</summary>
      <div class="two">
        <label class="f">Token budget <input name="budget_tokens" type="number" min="0" placeholder="no limit" value="${esc(prefs.budget_tokens ?? "")}"></label>
        <label class="f">Spend limit (USD) <input name="budget_usd" type="number" min="0" step="0.5" placeholder="no limit" value="${esc(prefs.budget_usd ?? "")}"></label>
        <label class="f">Steps per agent <input name="max_steps" type="number" min="2" max="200" placeholder="default" value="${esc(prefs.max_steps ?? "")}"></label>
        <label class="f">Model concurrency <input name="concurrency" type="number" min="1" placeholder="auto" value="${esc(prefs.concurrency ?? "")}"></label>
      </div>
      <div class="checks">
        <label><input type="checkbox" name="apply"> Apply the winning change to my repo</label>
        <label><input type="checkbox" name="allow_network"> Let agent commands use the network</label>
        <label><input type="checkbox" name="allow_git_push"> Let agents push to git remotes <em>(off is safer)</em></label>
        <label><input type="checkbox" name="allow_secrets"> Let agents read credential files <em>(off is safer)</em></label>
      </div>
    </details>
    <div class="lfoot"><span class="err" id="lerr"></span><span class="kh"><kbd>Ctrl</kbd><kbd>Enter</kbd></span><button class="${improving ? "better" : "primary"} big" type="submit" id="go">${improving ? "Make it better" : "Launch"}</button></div>
  </form>`;
  const form = $<HTMLFormElement>("#lf");
  void pastRuns(60)
    .then((runs) => {
      const repos = [...new Set(runs.map((r) => r.repo).filter((x): x is string => !!x))];
      $("#repos").innerHTML = repos.map((r) => `<option value="${esc(r)}">`).join("");
    })
    .catch(() => {});
  form.addEventListener("keydown", (e) => {
    if (e.key === "Enter" && (e.ctrlKey || e.metaKey)) {
      e.preventDefault();
      form.requestSubmit();
    }
  });
  (form.elements.namedItem(prefs.repo && !improving ? "goal" : "repo") as HTMLElement).focus();
  let pattern = improving ? "improve" : ((prefs.pattern as string) ?? "fanout") === "improve" ? "fanout" : ((prefs.pattern as string) ?? "fanout");
  const AIMS: Record<string, string> = {
    grow: "Every item adds something: new features, commands, tools and integrations that fit what the project is for, each shipped with tests that exercise it.",
    both: "About half the items add new features and tools, half fix and harden what exists. Everything kept is backed by passing tests.",
    fix: "Real bugs, missing tests, panics on bad input, error handling, performance and clarity in the code that exists.",
  };
  let ambition = typeof prefs.ambition === "string" && prefs.ambition in AIMS ? (prefs.ambition as string) : "both";
  const setAim = (v: string) => {
    ambition = v;
    form.querySelectorAll<HTMLButtonElement>("#aim button").forEach((b) => b.classList.toggle("on", b.dataset.v === v));
    $("#aim-d").textContent = AIMS[v];
  };
  form.querySelectorAll<HTMLButtonElement>("#aim button").forEach((b) => (b.onclick = () => setAim(b.dataset.v!)));
  setAim(ambition);
  const roundsEl = $<HTMLInputElement>("#rounds");
  const showRounds = () => ($("#rounds-v").textContent = roundsEl.value);
  roundsEl.oninput = showRounds;
  showRounds();
  let prov = provider;
  const agSlider = $<HTMLInputElement>("#ag");
  const toAgents = (v: number) => Math.max(1, Math.round(Math.pow(5000, v / 1000)));
  const fromAgents = (n: number) => Math.round((Math.log(Math.max(1, n)) / Math.log(5000)) * 1000);
  agSlider.value = String(fromAgents(Number(prefs.agents ?? 8)));
  const showAgents = () => ($("#ag-v").textContent = String(toAgents(Number(agSlider.value))));
  agSlider.oninput = showAgents;
  showAgents();

  const setPattern = (p: string) => {
    pattern = p;
    form.querySelectorAll<HTMLButtonElement>("#pat button").forEach((b) => b.classList.toggle("on", b.dataset.v === p));
    $("#pat-d").textContent = PATTERNS.find((x) => x[0] === p)?.[2] ?? "";
    $("#items-f").hidden = p !== "map";
    $("#rounds-f").hidden = p !== "improve" && p !== "continuous";
    $("#aim-f").hidden = p !== "improve";
  };
  const setProv = async (p: string) => {
    prov = p;
    form.querySelectorAll<HTMLButtonElement>("#prov button").forEach((b) => b.classList.toggle("on", b.dataset.v === p));
    $("#url-f").hidden = p !== "openai";
    const hasKey = p === "anthropic" ? env?.keys.anthropic : p === "openai" ? env?.keys.openai : true;
    $("#key-f").hidden = p === "ollama" || p === "claude-code";
    const d = $("#prov-d");
    if (p === "claude-code") d.textContent = "Each agent is a Claude Code session on your own Claude login, in its own copy of the repo. throng grades and merges their work.";
    else if (p === "ollama") d.textContent = env?.ollama.reachable ? `Ollama is running at ${env.ollama.url} with ${env.ollama.models.length} model(s). Free, and nothing leaves this machine.` : "Ollama is not running. Start it (ollama serve) or pick a hosted provider.";
    else d.textContent = hasKey ? "A key is already available (environment or this session)." : "Paste a key. It stays in memory for this session only.";
    const modelInput = form.elements.namedItem("model") as HTMLInputElement;
    modelInput.placeholder = env?.default_models[p] ?? "";
    if (prefs.provider === p && prefs.model) modelInput.value = String(prefs.model);
    else modelInput.value = "";
    let models: string[] = p === "ollama" ? (env?.ollama.models ?? []) : [];
    if (p !== "ollama" || !models.length) {
      try {
        models = await transport.call<string[]>("models", { kind: p, base_url: (form.elements.namedItem("base_url") as HTMLInputElement).value });
      } catch {
        /* listing is optional */
      }
    }
    $("#models").innerHTML = models.map((m) => `<option value="${esc(m)}">`).join("");
  };
  form.querySelectorAll<HTMLButtonElement>("#pat button").forEach((b) => (b.onclick = () => setPattern(b.dataset.v!)));
  form.querySelectorAll<HTMLButtonElement>("#prov button").forEach((b) => (b.onclick = () => void setProv(b.dataset.v!)));
  setPattern(pattern);
  void setProv(prov);
  for (const k of ["apply", "allow_network", "allow_git_push", "allow_secrets"]) (form.elements.namedItem(k) as HTMLInputElement).checked = prefs[k] === true;

  $("#lx").onclick = () => (L.hidden = true);
  L.onclick = (e) => {
    if (e.target === L) L.hidden = true;
  };
  const pick = document.getElementById("pick");
  if (pick)
    pick.onclick = async () => {
      const p = await transport.pickFolder();
      if (p) (form.elements.namedItem("repo") as HTMLInputElement).value = p;
    };
  form.onsubmit = async (ev) => {
    ev.preventDefault();
    const fd = new FormData(form);
    const num = (k: string) => {
      const v = String(fd.get(k) ?? "").trim();
      return v ? Number(v) : undefined;
    };
    const args = {
      repo: String(fd.get("repo")).trim(),
      goal: String(fd.get("goal")).trim(),
      pattern,
      rounds: pattern === "improve" || pattern === "continuous" ? Number(roundsEl.value) : undefined,
      ambition: pattern === "improve" ? ambition : undefined,
      agents: toAgents(Number(agSlider.value)),
      provider: prov,
      model: String(fd.get("model") ?? "").trim() || undefined,
      api_key: String(fd.get("api_key") ?? "").trim() || undefined,
      base_url: String(fd.get("base_url") ?? "").trim() || undefined,
      items: pattern === "map" ? String(fd.get("items") ?? "").trim() || undefined : undefined,
      budget_tokens: num("budget_tokens"),
      budget_usd: num("budget_usd"),
      max_steps: num("max_steps"),
      concurrency: num("concurrency"),
      apply: fd.get("apply") === "on",
      allow_network: fd.get("allow_network") === "on",
      allow_git_push: fd.get("allow_git_push") === "on",
      allow_secrets: fd.get("allow_secrets") === "on",
    };
    try {
      localStorage.setItem("throng.launch", JSON.stringify({ ...args, api_key: undefined, goal: improving ? prefs.goal : args.goal }));
      Object.assign(prefs, args);
    } catch {
      /* private mode */
    }
    const go = $<HTMLButtonElement>("#go");
    go.disabled = true;
    go.textContent = improving ? "Starting round 1…" : "Preparing…";
    $("#lerr").textContent = "";
    try {
      const r = await transport.call<{ id: string }>("start", args);
      swarmId = r.id;
      repoPath = args.repo;
      scheduleKnowledge();
      feed.length = 0;
      select(null);
      L.hidden = true;
      setStatus("running", args.goal);
      $("#empty").hidden = true;
      $("#result").hidden = true;
      void refreshSnapshot();
    } catch (e) {
      $("#lerr").textContent = String(e instanceof Error ? e.message : e);
      go.disabled = false;
      go.textContent = improving ? "Make it better" : "Launch";
    }
  };
}

$("#new").onclick = () => openLaunch();
$("#empty-new").onclick = () => openLaunch();
$("#better").onclick = () => openLaunch("improve");
$("#empty-better").onclick = () => openLaunch("improve");
async function stopSwarm() {
  const b = $<HTMLButtonElement>("#stop");
  if (b.hidden || b.disabled) return;
  b.disabled = true;
  b.textContent = "Stopping…";
  try {
    await transport.call("stop", { id: swarmId });
    toast("Stopping: agents finish their current step, then stop.");
  } catch (e) {
    b.disabled = false;
    b.textContent = "Stop";
    toast(String(e), true);
  }
}
$("#stop").onclick = () => void stopSwarm();
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape" && !palette.open) {
    if (!$("#launch").hidden) $("#launch").hidden = true;
    else if (!$("#result").hidden) $("#result").hidden = true;
    else if (selected) select(null);
  }
});

// ---------- command bar and shortcuts ----------

const running = () => !$("#stop").hidden;
const agentOrder = () => [...rows.values()].sort((a, b) => a.idx - b.idx);

function stepAgent(d: number) {
  const list = agentOrder();
  if (!list.length) return;
  const i = list.findIndex((a) => a.id === selected);
  const next = i < 0 ? (d > 0 ? 0 : list.length - 1) : (i + d + list.length) % list.length;
  select(list[next].id);
}

function followBusiest() {
  const live = tracker.list().filter((a) => a.state === "thinking" || a.state === "tool" || a.state === "checking");
  const pick = live.sort((a, b) => b.touched - a.touched)[0];
  if (pick) select(pick.id);
  else toast("No agent is working right now.");
}

const commands = (): Command[] => [
  { id: "new", group: "Swarm", title: "New swarm", hint: "give it a goal", keys: "N", run: () => openLaunch() },
  { id: "better", group: "Swarm", title: "Make a project better", hint: "rounds of verified improvements", keys: "B", run: () => openLaunch("improve") },
  { id: "stop", group: "Swarm", title: "Stop the swarm", hint: "agents finish their step; verified work is kept", when: running, run: stopSwarm },
  { id: "result", group: "Swarm", title: "Show the result", keys: "R", when: () => !!result, run: () => showResult() },
  { id: "view-field", group: "View", title: "Field", hint: "every agent around the engine", keys: "1", run: () => setView("field") },
  { id: "view-wall", group: "View", title: "Wall", hint: "one live card per agent", keys: "2", run: () => setView("wall") },
  { id: "view-timeline", group: "View", title: "Timeline", hint: "each agent's states over time", keys: "3", run: () => setView("timeline") },
  { id: "follow", group: "Agents", title: "Follow the busiest agent", keys: "F", when: () => rows.size > 0, run: followBusiest },
  { id: "next", group: "Agents", title: "Next agent", keys: "J", when: () => rows.size > 0, run: () => stepAgent(1) },
  { id: "prev", group: "Agents", title: "Previous agent", keys: "K", when: () => rows.size > 0, run: () => stepAgent(-1) },
  { id: "activity", group: "Panel", title: "Activity", keys: "A", run: () => (select(null), setTab("activity")) },
  { id: "knowledge", group: "Panel", title: "Knowledge", hint: "what swarms learned about this project", keys: "L", run: () => (select(null), setTab("knowledge")) },
  { id: "tools", group: "Panel", title: "Tool requests", keys: "T", run: () => (select(null), setTab("tools")) },
  { id: "help", group: "Help", title: "Keyboard shortcuts", keys: "?", run: () => palette.help() },
];

const palette = new Palette(commands);
palette.addSource(() =>
  agentOrder().map((a) => ({ id: `agent:${a.id}`, group: "Agents in this swarm", title: a.id, hint: `${a.state} · ${a.task.slice(0, 80)}`, run: () => select(a.id) })),
);
palette.addSource(async () =>
  (await pastRuns(30)).map((r) => ({
    id: `run:${r.id}`,
    group: "Past runs",
    title: (r.goal ?? r.id).slice(0, 90),
    hint: `${r.status} · ${r.agents ?? "?"} agents · ${new Date(r.modified_ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" })}`,
    run: () => openPastRun(r.id),
  })),
);
for (const c of commands()) {
  if (!c.keys || c.keys === "?") continue;
  palette.bind(c.keys.toLowerCase(), () => {
    if (!c.when || c.when()) void c.run();
  });
}
$("#cmdk").onclick = () => void palette.show();
try {
  const v = localStorage.getItem("throng.view");
  if (v === "wall" || v === "timeline") setView(v);
} catch {
  /* private mode */
}

// ---------- boot ----------

setIdle(true);

async function boot() {
  try {
    env = await transport.call<EnvInfo>("env");
    lanes.setTopology(env.topology);
    const lanesN = env.topology.lanes.length;
    const p = env.topology.lanes.filter((l) => l.perf).length;
    pushFeed(`throng ${esc(env.version)} · ${lanesN} lanes (${p} fast, ${lanesN - p} efficient) · ${env.memory ? fmtBytes(env.memory.total) : "?"} RAM · Ollama ${env.ollama.reachable ? `ready (${env.ollama.models.length} models)` : "not running"}`, "sys");
    const last = await transport.call<SwarmSnapshot | null>("runs").catch(() => null);
    if (Array.isArray(last) && last.length) {
      swarmId = (last[0] as { id: string }).id;
      await refreshSnapshot();
      if (snap) field.setAgents(snap.agents.map((a) => a.id));
    }
  } catch (e) {
    toast(`Could not reach the throng core: ${e}`, true);
  }
  if (!field.supported) toast("WebGL2 is unavailable, so the swarm field is off. Everything else works.", true);
  void metrics;
}
void boot();

// expose for the e2e script and for poking around in devtools
function showKnowledge(repo: string) {
  repoPath = repo;
  setTab("knowledge");
}

(window as unknown as { throng: unknown }).throng = { select, openLaunch, setTab, showKnowledge, state: () => ({ swarmId, snap, selected, feed: feed.length, knowledge }) };
