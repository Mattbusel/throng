// One model of the running swarm, built from the live event stream (and a
// snapshot when we attach mid-run). Every view reads from here; nothing else
// keeps swarm state. Views ask for a redraw through `on()` and read `v.*`
// counters to skip work when their slice has not changed.

import { seedDefaults, sessionSwarms, transport } from "./transport";
import { STATE_BY_CODE } from "./types";
import type { AgentRow, AgentState, Batch, CheckBrief, EngineEvent, EnvInfo, FieldFrame, HistoryItem, KnowledgeView, Metrics, SnapshotReply, SwarmEvent, SwarmResult, ToolRequest } from "./types";

export type EntryKind = "text" | "tool" | "check" | "state" | "sys" | "guard" | "bus" | "learn" | "merge" | "done" | "spawn" | "request";

export interface StreamEntry {
  id: number;
  t: number;
  agent: string | null;
  kind: EntryKind;
  text?: string;
  level?: "ok" | "bad" | "warn" | "info";
  tool?: { call_id: string; name: string; args: string; ok?: boolean; result?: string; diff?: string | null };
  check?: CheckBrief;
  state?: AgentState;
  open?: boolean;
  rev: number;
}

export interface Call {
  t: number;
  call_id: string;
  name: string;
  ok?: boolean;
}

export interface AgentModel {
  id: string;
  idx: number;
  role: string;
  task: string;
  state: AgentState;
  detail: string;
  t0: number;
  t1: number | null;
  segs: { state: AgentState; t0: number }[];
  calls: Call[];
  checks: { t: number; ok: boolean; brief: CheckBrief }[];
  items: HistoryItem[];
  edits: { t: number; path: string; diff: string }[];
  steps: number;
  tokens: number;
  streamed: number;
  files: number;
  added: number;
  removed: number;
  summary: string;
  blocked: number;
  hits: number;
  lastTool: string;
  tail: string;
  round: number;
  seenSpawn: boolean;
  backfilled: boolean;
  openText: number | null;
}

export interface RunModel {
  id: string;
  goal: string;
  pattern: string;
  provider: string;
  model: string;
  repo: string;
  planned: number;
  t0: number;
  t1: number | null;
  status: string;
  budgetUsd: number | null;
  budgetTokens: number | null;
  /** The chat session whose lead started this swarm. */
  session?: string;
}

export interface MetricPoint {
  t: number;
  tps: number;
  inflight: number;
  waiting: number;
  inTok: number;
  outTok: number;
  tokens: number;
  cost: number;
  requests: number;
  hits: number;
  coalesced: number;
  partial: number;
  ran: number;
  savedMs: number;
  cpuMs: number;
  memUsed: number;
  memTotal: number;
  procWs: number;
  jobsRunning: number;
  jobsQueued: number;
  alive: number;
  verified: number;
  failed: number;
  /** Share of CPU lanes holding an engine job. */
  busy: number;
}

const ACTIVE = new Set<AgentState>(["thinking", "tool", "checking"]);
export const isActive = (s: AgentState) => ACTIVE.has(s);
export const isTerminal = (s: AgentState) => s === "verified" || s === "failed" || s === "done" || s === "stopped";

const STREAM_MAX = 1500;
const ITEMS_MAX = 600;
const SERIES_MAX = 7200;

/** What the agent is saying, without the tool-call markup some models write inline. */
export function prose(t: string): string {
  return t
    .replace(/^[^<]*?<\/tool>/, " ")
    .replace(/<tool\b[^>]*>[\s\S]*?(<\/tool>|$)/g, " ")
    .replace(/<think>[\s\S]*?(<\/think>|$)/g, " ")
    .replace(/```(json|tool)?\s*\{[\s\S]*?(```|$)/g, " ")
    .replace(/\{"(name|path|glob|profile|pattern|old|new|summary|command)"[\s\S]*?(\}\s*$|\}(?=\s))/g, " ")
    .replace(/[#*`]+/g, "")
    .replace(/[ \t]+/g, " ")
    .replace(/\n{3,}/g, "\n\n")
    .trim();
}

/** The file a tool touched: the diff's header when there is one (long args get cut short), else its arguments. */
export function toolPath(args: string, diff?: string | null): string {
  const m = diff?.match(/^\+\+\+ b\/(.+)$/m);
  return m ? m[1].trim() : argPath(args);
}

/** First path-like argument of a tool call. */
export function argPath(args: string): string {
  try {
    const a = JSON.parse(args) as Record<string, unknown>;
    for (const k of ["path", "file", "glob", "pattern", "command", "profile", "query"]) if (typeof a[k] === "string") return a[k] as string;
  } catch {
    /* not JSON (or cut short): look for the path by hand */
  }
  const m = args.match(/"(path|file|glob|command|profile)"\s*:\s*"([^"]{1,200})/);
  return m ? m[2] : args.slice(0, 80);
}

export type ToolKind = "read" | "search" | "edit" | "check" | "talk" | "other";
export function toolKind(name: string): ToolKind {
  if (/read|list|tree|view|open|cat/.test(name)) return "read";
  if (/search|grep|find|glob|symbol/.test(name)) return "search";
  if (/edit|write|replace|patch|create|delete|move|rename/.test(name)) return "edit";
  if (/check|test|build|run|cargo|exec|shell|command/.test(name)) return "check";
  if (/note|message|send|ask|finish|learn|request/.test(name)) return "talk";
  return "other";
}

type Topic = "run" | "agents" | "stream" | "metrics" | "result" | "knowledge" | "tools" | "engine" | "select";

class Store {
  clock: () => number = () => transport.now();
  env: EnvInfo | null = null;
  run: RunModel | null = null;
  agents = new Map<string, AgentModel>();
  order: string[] = [];
  stream: StreamEntry[] = [];
  metrics: Metrics | null = null;
  series: MetricPoint[] = [];
  result: SwarmResult | null = null;
  patchText: string | null = null;
  /** A past run opened from the command bar (shown in Changes). */
  past: { result: SwarmResult; patch_text: string | null } | null = null;
  knowledge: KnowledgeView | null = null;
  toolReqs: ToolRequest[] = [];
  round = 0;
  rounds: { n: number; t: number }[] = [];
  merges: { t: number; ok: boolean; agents: string[]; detail: string }[] = [];
  selected: string | null = null;
  /** The chat session shown on this page, if any. */
  sessionId: string | null = null;
  engineLog: EngineEvent[] = [];
  lanesBusy = 0;
  v: Record<Topic, number> = { run: 0, agents: 0, stream: 0, metrics: 0, result: 0, knowledge: 0, tools: 0, engine: 0, select: 0 };
  private nextId = 1;
  private fns = new Map<Topic, Set<() => void>>();
  private engineFns: ((e: EngineEvent) => void)[] = [];
  private fieldFns: ((f: FieldFrame) => void)[] = [];
  private flyFns: ((agent: string, kind: "check" | "hit" | "coalesced" | "fail" | "pass" | "learn") => void)[] = [];
  private snapTimer = 0;
  private kTimer = 0;

  start() {
    transport.listen((p) => {
      if (p.t === "batch") this.onBatch(p);
      else if (p.t === "field") this.onField(p);
      else if (p.t === "metrics") this.onMetrics(p);
    });
    this.snapTimer = window.setInterval(() => {
      const waiting = this.run && !this.result && this.run.t1 !== null && this.clock() - this.run.t1 < 120_000;
      if (this.run && (this.running || waiting)) void this.refreshSnapshot();
    }, 2500);
    window.setInterval(() => void this.loadTools(), 15000);
    // Swarms started from a chat have no field stream of their own: draw it from the model.
    let calls = new Map<string, number>();
    window.setInterval(() => {
      if (!this.run?.session || !this.running || !this.agents.size) return;
      const list = this.list();
      const next = new Map<string, number>();
      const activity = list
        .map((a) => {
          next.set(a.id, a.calls.length);
          return String.fromCharCode(48 + Math.min(9, (a.calls.length - (calls.get(a.id) ?? a.calls.length)) * 4 + (a.state === "thinking" ? 2 : 0)));
        })
        .join("");
      calls = next;
      const states = list.map((a) => String.fromCharCode(48 + Math.max(0, STATE_BY_CODE.indexOf(a.state)))).join("");
      const f: FieldFrame = { t: "field", swarm: this.run.id, ids: list.map((a) => a.id), states, activity };
      for (const fn of this.fieldFns) fn(f);
    }, 150);
  }

  /** A swarm event from a chat session (`session.swarm`): the same model as any swarm. */
  sessionSwarm(session: string, e: SwarmEvent) {
    if (e.type === "swarm_started") sessionSwarms.set(e.swarm, session);
    this.onBatch({ t: "batch", events: [e], tokens: [], engine: [] });
    if (e.type === "swarm_started" && this.run?.id === e.swarm) {
      this.run.session = session;
      this.patchText = null;
    }
    if (e.type === "swarm_done" && this.run?.id === e.swarm) {
      const c = this.counts();
      this.result = { id: e.swarm, status: e.status, winner: e.winner, branch: e.branch, patch: null, applied: false, verified: e.verified, agents: this.agents.size, verified_agents: c.verified, wall_ms: e.wall_ms, tokens: 0, cost_usd: 0, summary: e.summary, run_dir: "" };
      this.bump("result");
    }
  }

  /** The verified change a chat swarm merged into the session (arrives as session.diff). */
  sessionSwarmDiff(swarm: string, diff: string) {
    if (this.run?.id !== swarm) return;
    this.patchText = `${this.patchText ?? ""}${diff.endsWith("\n") ? diff : `${diff}\n`}`;
    this.bump("result");
  }

  // ---------- subscriptions ----------

  on(topic: Topic | Topic[], fn: () => void) {
    for (const t of Array.isArray(topic) ? topic : [topic]) {
      if (!this.fns.has(t)) this.fns.set(t, new Set());
      this.fns.get(t)!.add(fn);
    }
  }

  private bump(t: Topic) {
    this.v[t]++;
    const s = this.fns.get(t);
    if (s) for (const f of s) f();
  }

  onEngine(fn: (e: EngineEvent) => void) {
    this.engineFns.push(fn);
  }
  onFieldFrame(fn: (f: FieldFrame) => void) {
    this.fieldFns.push(fn);
  }
  onFly(fn: (agent: string, kind: "check" | "hit" | "coalesced" | "fail" | "pass" | "learn") => void) {
    this.flyFns.push(fn);
  }
  private fly(agent: string, kind: "check" | "hit" | "coalesced" | "fail" | "pass" | "learn") {
    for (const f of this.flyFns) f(agent, kind);
  }

  // ---------- reads ----------

  list(): AgentModel[] {
    const out: AgentModel[] = [];
    for (const id of this.order) {
      const a = this.agents.get(id);
      if (a) out.push(a);
    }
    return out;
  }

  get running(): boolean {
    return !!this.run && (this.run.status === "running" || this.run.status === "preparing");
  }

  counts() {
    let alive = 0;
    let verified = 0;
    let failed = 0;
    let queued = 0;
    for (const a of this.agents.values()) {
      if (isActive(a.state)) alive++;
      else if (a.state === "verified") verified++;
      else if (a.state === "failed") failed++;
      else if (a.state === "queued") queued++;
    }
    return { alive, verified, failed, queued, total: this.agents.size };
  }

  /** Spend so far: dollars when the provider is priced, else null. */
  spend(): { usd: number; tokens: number; budgetUsd: number | null; budgetTokens: number | null } {
    const sw = this.metrics?.swarm;
    return {
      usd: sw?.cost ?? this.result?.cost_usd ?? 0,
      tokens: sw?.tokens ?? this.result?.tokens ?? 0,
      budgetUsd: sw?.budget_usd ?? this.run?.budgetUsd ?? null,
      budgetTokens: sw?.budget_tokens ?? this.run?.budgetTokens ?? null,
    };
  }

  private tokCache: { key: string; map: Map<string, { n: number; exact: boolean }> } | null = null;

  /** Tokens per agent: exact once the agent reports, else the swarm's unreported
   *  tokens split by steps (every step is one model call carrying the context). */
  tokens(a: AgentModel): { n: number; exact: boolean } {
    const key = `${this.v.agents}|${this.v.metrics}`;
    if (!this.tokCache || this.tokCache.key !== key) {
      const map = new Map<string, { n: number; exact: boolean }>();
      let reported = 0;
      let steps = 0;
      for (const x of this.agents.values()) {
        if (x.tokens) reported += x.tokens;
        else steps += Math.max(1, x.steps);
      }
      const rest = Math.max(0, this.spend().tokens - reported);
      for (const x of this.agents.values()) map.set(x.id, x.tokens ? { n: x.tokens, exact: true } : { n: steps ? Math.round((rest * Math.max(1, x.steps)) / steps) : 0, exact: false });
      this.tokCache = { key, map };
    }
    return this.tokCache.map.get(a.id) ?? { n: a.tokens, exact: !!a.tokens };
  }

  select(id: string | null) {
    if (this.selected === id) return;
    this.selected = id;
    if (id) {
      const a = this.agents.get(id);
      if (a && !a.seenSpawn && !a.backfilled) void this.backfill(id);
    }
    this.bump("select");
  }

  // ---------- writes from the stream ----------

  private agent(id: string): AgentModel {
    let a = this.agents.get(id);
    if (!a) {
      const t = this.clock();
      a = {
        id, idx: this.order.length, role: id.startsWith("p") ? "planner" : id.startsWith("r") ? "reviewer" : "worker", task: "", state: "queued", detail: "",
        t0: t, t1: null, segs: [{ state: "queued", t0: t }], calls: [], checks: [], items: [], edits: [],
        steps: 0, tokens: 0, streamed: 0, files: 0, added: 0, removed: 0, summary: "", blocked: 0, hits: 0,
        lastTool: "", tail: "", round: this.round, seenSpawn: false, backfilled: false, openText: null,
      };
      this.agents.set(id, a);
      this.order.push(id);
    }
    return a;
  }

  private push(e: Omit<StreamEntry, "id" | "rev">): StreamEntry {
    const entry: StreamEntry = { ...e, id: this.nextId++, rev: 0 };
    this.stream.push(entry);
    if (this.stream.length > STREAM_MAX) this.stream.splice(0, this.stream.length - STREAM_MAX);
    return entry;
  }

  private sys(text: string, level: StreamEntry["level"] = "info", agent: string | null = null) {
    this.push({ t: this.clock(), agent, kind: "sys", text, level });
  }

  private setState(a: AgentModel, s: AgentState, t = this.clock()) {
    if (a.state === s) return;
    a.state = s;
    a.segs.push({ state: s, t0: t });
    if (a.segs.length > 600) a.segs.splice(1, a.segs.length - 600);
    if (isTerminal(s)) a.t1 = t;
    else a.t1 = null;
  }

  private pushItem(a: AgentModel, it: HistoryItem) {
    a.items.push(it);
    if (a.items.length > ITEMS_MAX) a.items.splice(0, a.items.length - ITEMS_MAX);
  }

  private onBatch(b: Batch) {
    let agents = false;
    let stream = false;
    for (const e of b.engine) {
      this.engineLog.push(e);
      if (this.engineLog.length > 4000) this.engineLog.splice(0, 1000);
      for (const f of this.engineFns) f(e);
      if (e.type === "cache_hit") {
        const a = this.agents.get(e.agent);
        if (a) a.hits++;
        this.fly(e.agent, "hit");
      } else if (e.type === "coalesced") {
        const a = this.agents.get(e.agent);
        if (a) a.hits++;
        this.fly(e.agent, "coalesced");
      } else if (e.type === "job_queued" && e.agent !== "engine" && e.agent !== "coordinator") this.fly(e.agent, "check");
      else if (e.type === "lanes") this.lanesBusy = e.map.reduce((n, [, l]) => n + l.length, 0);
      else if (e.type === "project_ready") {
        this.sys(`Engine ready for ${e.project}: ${e.units} test units learned in ${(e.ms / 1000).toFixed(1)} s`);
        stream = true;
      }
    }
    if (b.engine.length) this.bump("engine");
    // Tokens first: within one 50 ms batch the text almost always came before the tool call.
    for (const t of b.tokens) {
      if (this.run && t.swarm !== this.run.id) continue;
      const a = this.agent(t.agent);
      this.text(a, t.text);
      agents = stream = true;
    }
    for (const e of b.events) {
      if (this.run && e.swarm !== this.run.id && e.type !== "swarm_started") continue;
      this.onEvent(e);
      agents = stream = true;
    }
    if (agents) this.bump("agents");
    if (stream) this.bump("stream");
  }

  private text(a: AgentModel, text: string) {
    a.streamed += text.length;
    a.tail = (a.tail + text).slice(-1200);
    const last = a.items[a.items.length - 1];
    if (last && last.kind === "text") last.text += text;
    else this.pushItem(a, { kind: "text", text });
    const open = a.openText !== null ? this.stream.find((s) => s.id === a.openText) : undefined;
    if (open) {
      open.text += text;
      open.rev++;
    } else {
      a.openText = this.push({ t: this.clock(), agent: a.id, kind: "text", text, open: true }).id;
    }
  }

  private closeText(a: AgentModel) {
    if (a.openText === null) return;
    const e = this.stream.find((s) => s.id === a.openText);
    if (e) {
      e.open = false;
      e.rev++;
    }
    a.openText = null;
  }

  private onEvent(e: SwarmEvent) {
    const t = this.clock();
    switch (e.type) {
      case "swarm_started": {
        if (!this.run || this.run.id !== e.swarm) this.reset();
        this.run = { id: e.swarm, goal: e.goal, pattern: e.pattern.toLowerCase(), provider: e.provider, model: e.model, repo: e.repo, planned: e.agents, t0: t, t1: null, status: "running", budgetUsd: null, budgetTokens: null };
        this.sys(`Swarm started: ${e.agents} agents · ${e.pattern.toLowerCase()} · ${e.provider}/${e.model}`);
        this.bump("run");
        this.scheduleKnowledge();
        break;
      }
      case "agent_spawned": {
        const a = this.agent(e.agent);
        a.idx = e.idx;
        a.role = e.role;
        a.task = e.task;
        a.round = this.round;
        a.t0 = t;
        a.segs = [{ state: "queued", t0: t }];
        a.seenSpawn = true;
        this.pushItem(a, { kind: "task", task: e.task, role: e.role });
        this.push({ t, agent: a.id, kind: "spawn", text: e.task });
        break;
      }
      case "agent_state": {
        const a = this.agent(e.agent);
        if (e.state === "thinking" && a.state !== "thinking") a.steps++;
        a.detail = e.detail;
        this.setState(a, e.state, t);
        if (e.state === "blocked" || e.state === "failed" || e.state === "verified" || e.state === "stopped") {
          this.pushItem(a, { kind: "state", state: e.state, detail: e.detail });
          if (e.state === "blocked") this.push({ t, agent: a.id, kind: "state", state: e.state, text: e.detail, level: "warn" });
        }
        break;
      }
      case "tool_call": {
        const a = this.agent(e.agent);
        this.closeText(a);
        a.lastTool = `${e.name} ${argPath(e.args)}`;
        a.calls.push({ t, call_id: e.call_id, name: e.name });
        if (a.calls.length > 800) a.calls.splice(0, 200);
        this.pushItem(a, { kind: "tool", call_id: e.call_id, name: e.name, args: e.args });
        this.push({ t, agent: a.id, kind: "tool", tool: { call_id: e.call_id, name: e.name, args: e.args } });
        break;
      }
      case "tool_result": {
        const a = this.agent(e.agent);
        let c: Call | undefined;
        for (let i = a.calls.length - 1; i >= 0 && !c; i--) if (a.calls[i].call_id === e.call_id) c = a.calls[i];
        if (c) c.ok = e.ok;
        for (let i = a.items.length - 1; i >= 0; i--) {
          const it = a.items[i];
          if (it.kind === "tool" && it.call_id === e.call_id) {
            it.ok = e.ok;
            it.result = e.preview;
            it.diff = e.diff;
            break;
          }
        }
        for (let i = this.stream.length - 1; i >= Math.max(0, this.stream.length - 400); i--) {
          const s = this.stream[i];
          if (s.kind === "tool" && s.agent === a.id && s.tool?.call_id === e.call_id) {
            s.tool.ok = e.ok;
            s.tool.result = e.preview;
            s.tool.diff = e.diff;
            s.rev++;
            break;
          }
        }
        if (e.diff) {
          const call = a.items.slice().reverse().find((i) => i.kind === "tool" && i.call_id === e.call_id);
          a.lastTool = `${e.name} ${toolPath(call && call.kind === "tool" ? call.args : "", e.diff)}`;
          a.edits.push({ t, path: toolPath(call && call.kind === "tool" ? call.args : "", e.diff), diff: e.diff });
        }
        break;
      }
      case "check": {
        const a = this.agent(e.agent);
        this.closeText(a);
        a.checks.push({ t, ok: e.check.ok, brief: e.check });
        this.pushItem(a, { kind: "check", check: e.check });
        this.push({ t, agent: a.id, kind: "check", check: e.check, level: e.check.ok ? "ok" : "bad" });
        this.fly(a.id, e.check.ok ? "pass" : "fail");
        break;
      }
      case "guard": {
        const a = this.agent(e.event.agent);
        if (e.event.blocked) a.blocked++;
        this.pushItem(a, { kind: "guard", event: e.event });
        if (e.event.blocked) this.push({ t, agent: a.id, kind: "guard", text: `${e.event.rule}: ${e.event.detail}`, level: "warn" });
        break;
      }
      case "bus":
        this.push({ t, agent: e.message.from, kind: "bus", text: `to ${e.message.to}: ${e.message.text}` });
        break;
      case "agent_done": {
        const a = this.agent(e.agent);
        this.closeText(a);
        this.setState(a, e.state, t);
        a.summary = e.summary;
        a.files = e.files_changed;
        a.added = e.added;
        a.removed = e.removed;
        a.steps = Math.max(a.steps, e.steps);
        a.tokens = e.tokens;
        this.pushItem(a, { kind: "done", state: e.state, summary: e.summary });
        this.push({ t, agent: a.id, kind: "done", state: e.state, text: e.summary, level: e.state === "verified" ? "ok" : e.state === "failed" ? "bad" : "info" });
        break;
      }
      case "learned": {
        const a = this.agent(e.agent);
        this.pushItem(a, { kind: "learned", lessons: e.lessons, added: e.added });
        this.push({ t, agent: a.id, kind: "learn", text: e.lessons.join("\n"), level: "info" });
        this.fly(a.id, "learn");
        this.scheduleKnowledge();
        break;
      }
      case "tool_requested":
        this.push({ t, agent: e.agent, kind: "request", text: `wants ${e.name}: ${e.why}` });
        void this.loadTools();
        break;
      case "merge":
        this.merges.push({ t, ok: e.ok, agents: e.agents, detail: e.detail });
        this.push({ t, agent: null, kind: "merge", text: `Merge of ${e.agents.length} agents ${e.ok ? "succeeded" : "failed"}: ${e.detail}`, level: e.ok ? "ok" : "bad" });
        break;
      case "log": {
        const m = e.text.match(/^round (\d+):/);
        if (m) {
          const n = Number(m[1]);
          if (n !== this.round) {
            this.round = n;
            this.rounds.push({ n, t });
          }
        }
        this.sys(e.text, e.level === "error" ? "bad" : e.level === "warn" ? "warn" : "info");
        break;
      }
      case "swarm_done": {
        for (const a of this.agents.values()) this.closeText(a);
        if (this.run) {
          this.run.status = e.status;
          this.run.t1 = t;
        }
        this.sys(`Swarm ${e.status} in ${(e.wall_ms / 1000).toFixed(1)} s. ${e.summary}`, e.status === "verified" ? "ok" : e.status.startsWith("error") ? "bad" : "info");
        this.bump("run");
        void this.refreshSnapshot();
        this.scheduleKnowledge();
        break;
      }
      default:
        break;
    }
  }

  private onField(f: FieldFrame) {
    if (!this.run || f.swarm !== this.run.id) {
      void this.attach(f.swarm);
    }
    for (const fn of this.fieldFns) fn(f);
  }

  private onMetrics(m: Metrics) {
    this.metrics = m;
    const sw = m.swarm;
    if (sw && this.run && sw.id === this.run.id) {
      this.run.budgetUsd = sw.budget_usd;
      this.run.budgetTokens = sw.budget_tokens;
    }
    const e = m.engine;
    const p: MetricPoint = {
      t: this.clock(), tps: m.llm.tokens_per_sec, inflight: m.llm.inflight, waiting: m.llm.waiting, inTok: m.llm.input_tokens, outTok: m.llm.output_tokens,
      tokens: sw?.tokens ?? 0, cost: sw?.cost ?? 0, requests: e.requests, hits: e.hits, coalesced: e.coalesced, partial: e.partial, ran: e.ran,
      savedMs: e.saved_ms, cpuMs: e.cpu_ms, memUsed: m.mem ? m.mem.total - m.mem.avail : 0, memTotal: m.mem?.total ?? 0, procWs: m.process_mem?.working_set ?? 0,
      jobsRunning: m.jobs_running, jobsQueued: m.jobs_queued, alive: sw?.alive ?? 0, verified: sw?.verified ?? 0, failed: sw?.failed ?? 0,
      busy: this.env ? this.lanesBusy / Math.max(1, this.env.topology.lanes.length) : 0,
    };
    this.series.push(p);
    if (this.series.length > SERIES_MAX) this.series.splice(0, this.series.length - SERIES_MAX);
    this.bump("metrics");
  }

  // ---------- server reads ----------

  reset() {
    this.agents.clear();
    this.order = [];
    this.stream = [];
    this.result = null;
    this.patchText = null;
    this.round = 0;
    this.rounds = [];
    this.merges = [];
    this.selected = null;
    this.series = this.series.slice(-1);
    this.bump("agents");
    this.bump("stream");
    this.bump("result");
    this.bump("select");
  }

  private attaching: string | null = null;
  async attach(id: string) {
    if (this.attaching === id) return;
    this.attaching = id;
    try {
      await this.refreshSnapshot(id);
    } finally {
      this.attaching = null;
    }
  }

  async refreshSnapshot(id?: string) {
    try {
      const r = await transport.call<SnapshotReply | null>("snapshot", { id: id ?? this.run?.id ?? null });
      if (!r) return;
      const sw = r.swarm;
      if (!this.run || this.run.id !== sw.id) {
        this.reset();
        const now = this.clock();
        const t0 = sw.started_ms ? Math.min(now, now - Math.max(0, Date.now() - sw.started_ms)) : now;
        this.run = {
          id: sw.id, goal: sw.goal, pattern: (r.spec?.pattern ?? sw.pattern ?? "").toString().toLowerCase(), provider: r.spec?.provider ?? "", model: r.spec?.model ?? "", repo: r.spec?.repo ?? "",
          planned: r.spec?.agents ?? sw.agents.length, t0, t1: null, status: sw.status, budgetUsd: r.spec?.budget?.max_cost_usd ?? null, budgetTokens: r.spec?.budget?.max_tokens ?? null,
        };
        this.sys(`Attached to swarm ${sw.id}: ${sw.goal}`);
        this.bump("stream");
        this.scheduleKnowledge();
      }
      const run = this.run!;
      if (run.status !== sw.status) {
        run.status = sw.status;
        if (!this.running && !run.t1) run.t1 = this.clock();
      }
      if (r.spec) {
        run.repo = r.spec.repo || run.repo;
        run.provider = r.spec.provider || run.provider;
        run.model = r.spec.model || run.model;
      }
      for (const row of sw.agents) this.reconcile(row);
      const hadResult = !!this.result;
      this.result = r.result;
      this.patchText = r.patch_text;
      if (r.result && !run.t1) run.t1 = run.t0 + r.result.wall_ms;
      this.bump("run");
      this.bump("agents");
      if (!hadResult && r.result) this.bump("result");
      else if (r.result) this.bump("result");
    } catch {
      /* backend busy; the next tick retries */
    }
  }

  private reconcile(row: AgentRow) {
    const a = this.agent(row.id);
    a.idx = row.idx;
    a.role = row.role || a.role;
    if (row.task) a.task = row.task;
    if (a.state !== row.state) this.setState(a, row.state);
    a.steps = Math.max(a.steps, row.steps);
    if (row.tokens) a.tokens = row.tokens;
    if (row.last_tool && !a.lastTool) a.lastTool = row.last_tool;
    a.files = row.files;
    a.added = row.added;
    a.removed = row.removed;
    if (row.summary) a.summary = row.summary;
    a.blocked = row.blocked;
  }

  async backfill(id: string) {
    const a = this.agents.get(id);
    if (!a || !this.run) return;
    try {
      const r = await transport.call<{ row: AgentRow | null; items: HistoryItem[] }>("agent", { id: this.run.id, agent: id });
      if (r.row) this.reconcile(r.row);
      if (r.items.length) a.items = r.items;
      a.backfilled = true;
      this.bump("agents");
      this.bump("select");
    } catch {
      /* agent gone */
    }
  }

  scheduleKnowledge() {
    clearTimeout(this.kTimer);
    this.kTimer = window.setTimeout(() => void this.loadKnowledge(), 500);
  }

  async loadKnowledge(repo?: string) {
    const r = repo ?? this.run?.repo;
    if (!r) return;
    try {
      this.knowledge = await transport.call<KnowledgeView>("knowledge", { repo: r });
      this.bump("knowledge");
    } catch {
      /* repo gone or busy */
    }
  }

  async loadTools() {
    try {
      this.toolReqs = await transport.call<ToolRequest[]>("tool_requests");
      this.bump("tools");
    } catch {
      /* busy */
    }
  }

  async boot() {
    try {
      this.env = await transport.call<EnvInfo>("env");
      // Nothing chosen yet: start on what this machine has (Claude plan, a key, or Ollama).
      if (this.env.detected) seedDefaults({ provider: this.env.detected.provider, model: this.env.detected.model });
      this.bump("run");
    } catch (e) {
      throw e instanceof Error ? e : new Error(String(e));
    }
    const runs = await transport.call<{ id: string }[]>("runs").catch(() => []);
    if (Array.isArray(runs) && runs.length && !this.run) await this.attach(runs[0].id);
    void this.loadTools();
  }

  markApplied() {
    if (this.result) this.result.applied = true;
    this.bump("result");
  }

  showPast(p: { result: SwarmResult; patch_text: string | null } | null) {
    this.past = p;
    this.bump("result");
  }

  dispose() {
    clearInterval(this.snapTimer);
  }
}

export const store = new Store();
