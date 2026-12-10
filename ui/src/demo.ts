// Demo mode: replays a recorded swarm (a real run, captured by e2e/record.mjs)
// on a virtual clock, and answers API calls from the replayed state. No binary,
// no model, no network. Used for the Marketplace demo, screenshots and anyone
// who wants to see throng before installing it.

import type { AgentRow, AgentState, CheckBrief, EnvInfo, HistoryItem, KnowledgeView, Metrics, Push, SnapshotReply, SwarmEvent, ToolRequest } from "./types";
import { STATE_BY_CODE } from "./types";

interface Recording {
  version: number;
  recorded: string;
  model: string;
  pattern: string;
  env: EnvInfo;
  start_args: Record<string, unknown>;
  frames: [number, Push][];
  final: {
    snapshot: SnapshotReply;
    agents: Record<string, HistoryItem[]>;
    knowledge: KnowledgeView | null;
    tool_requests: ToolRequest[];
  };
}

type Listener = (p: Push) => void;

const CODE: Record<AgentState, number> = Object.fromEntries(STATE_BY_CODE.map((s, i) => [s, i])) as Record<AgentState, number>;

export class DemoTransport {
  readonly kind = "demo" as const;
  private rec: Recording | null = null;
  private loading: Promise<void>;
  private listeners: Listener[] = [];
  private i = 0;
  private wall0 = performance.now();
  private virt0 = Date.now();
  private elapsed = 0;
  private speed = 1;
  private boost = 1;
  private loop = 0;
  private swarmId = "";
  private started = false;
  private finished = false;
  private ended = false;
  private rows: AgentRow[] = [];
  private status = "preparing";
  private activity = new Map<string, number>();
  private lastMetrics: Metrics | null = null;
  private timer = 0;
  private fieldTimer = 0;
  private startedAt = 0;

  constructor(private url: string, private wantSpeed?: number, private looping = false) {
    this.loading = this.load();
  }

  private async load() {
    const r = await fetch(this.url);
    if (!r.ok) throw new Error(`demo recording not found (${r.status})`);
    let text: string;
    if (this.url.endsWith(".gz") && typeof DecompressionStream !== "undefined") {
      const ds = r.body!.pipeThrough(new DecompressionStream("gzip"));
      text = await new Response(ds).text();
    } else text = await r.text();
    this.rec = JSON.parse(text) as Recording;
    const last = this.rec.frames.length ? this.rec.frames[this.rec.frames.length - 1][0] : 1;
    // About two and a half minutes per replay unless asked otherwise.
    this.speed = this.wantSpeed ?? Math.max(1, last / 150_000);
    this.restart();
  }

  now(): number {
    return this.virt0 + this.elapsed;
  }

  private restart() {
    clearInterval(this.timer);
    clearInterval(this.fieldTimer);
    this.i = 0;
    this.loop++;
    this.wall0 = performance.now();
    this.virt0 = Date.now();
    this.elapsed = 0;
    this.boost = 1;
    this.started = false;
    this.finished = false;
    this.ended = false;
    this.rows = [];
    this.status = "preparing";
    this.activity.clear();
    this.timer = window.setInterval(() => this.tick(), 40);
    this.fieldTimer = window.setInterval(() => this.field(), 100);
  }

  private tick() {
    const rec = this.rec;
    if (!rec) return;
    const nowWall = performance.now();
    this.elapsed += (nowWall - this.wall0) * this.speed * this.boost;
    this.wall0 = nowWall;
    while (this.i < rec.frames.length && rec.frames[this.i][0] <= this.elapsed) {
      const p = this.rewrite(rec.frames[this.i][1]);
      this.i++;
      this.emit(p);
    }
    if (this.i >= rec.frames.length && !this.ended) {
      this.ended = true;
      this.finished = true;
      this.status = rec.final.snapshot?.swarm?.status ?? "done";
      if (this.looping) window.setTimeout(() => this.restart(), 20_000);
    }
  }

  /** Swarm ids get a per-loop suffix so the UI treats each replay as a new run. */
  private rewrite(p: Push): Push {
    const sid = (s: string) => {
      const id = `${s}-${this.loop}`;
      this.swarmId = id;
      return id;
    };
    if (p.t === "batch") {
      const events = p.events.map((e) => ({ ...e, swarm: sid(e.swarm) })) as SwarmEvent[];
      for (const e of events) this.reduce(e);
      for (const t of p.tokens) this.activity.set(t.agent, (this.activity.get(t.agent) ?? 0) + t.text.length);
      return { ...p, events, tokens: p.tokens.map((t) => ({ ...t, swarm: `${t.swarm}-${this.loop}` })) };
    }
    if (p.t === "metrics") {
      const m: Metrics = { ...p, swarm: p.swarm ? { ...p.swarm, id: `${p.swarm.id}-${this.loop}` } : null };
      this.lastMetrics = m;
      return m;
    }
    return p;
  }

  private reduce(e: SwarmEvent) {
    const row = (id: string) => this.rows.find((r) => r.id === id);
    switch (e.type) {
      case "swarm_started":
        this.started = true;
        this.status = "running";
        this.startedAt = this.now();
        this.rows = [];
        break;
      case "agent_spawned":
        this.rows.push({ id: e.agent, idx: e.idx, role: e.role, state: "queued", task: e.task.slice(0, 300), steps: 0, tokens: 0, last_tool: "", detail: "", summary: "", files: 0, added: 0, removed: 0, checks: 0, check_ok: null, blocked: 0 });
        break;
      case "agent_state": {
        const r = row(e.agent);
        if (r) {
          r.state = e.state;
          r.detail = e.detail;
          if (e.state === "thinking") r.steps++;
        }
        break;
      }
      case "tool_call": {
        const r = row(e.agent);
        if (r) r.last_tool = e.name;
        break;
      }
      case "check": {
        const r = row(e.agent);
        if (r) {
          r.checks++;
          r.check_ok = e.check.ok;
        }
        break;
      }
      case "agent_done": {
        const r = row(e.agent);
        if (r) Object.assign(r, { state: e.state, summary: e.summary, files: e.files_changed, added: e.added, removed: e.removed, tokens: e.tokens });
        break;
      }
      case "swarm_done":
        this.status = e.status;
        this.finished = true;
        break;
      default:
        break;
    }
  }

  private field() {
    if (!this.started || !this.rows.length) return;
    const states = this.rows.map((r) => String.fromCharCode(48 + (CODE[r.state] ?? 0))).join("");
    const activity = this.rows.map((r) => String.fromCharCode(48 + Math.min(9, Math.round((this.activity.get(r.id) ?? 0) / 24)))).join("");
    this.activity.clear();
    this.emit({ t: "field", swarm: this.swarmId, ids: this.rows.map((r) => r.id), states, activity });
  }

  private emit(p: Push) {
    for (const l of this.listeners) l(p);
  }

  listen(fn: Listener) {
    this.listeners.push(fn);
  }

  async call<T>(cmd: string, args?: unknown): Promise<T> {
    await this.loading;
    const rec = this.rec!;
    const a = (args ?? {}) as Record<string, unknown>;
    const out = (v: unknown) => v as T;
    const snap = rec.final.snapshot;
    switch (cmd) {
      case "env":
        return out(rec.env);
      case "runs":
        return out(this.started ? [{ id: this.swarmId, goal: snap.swarm.goal, status: this.status, agents: this.rows.length, started_ms: this.startedAt }] : []);
      case "history":
        return out([{ id: this.swarmId, goal: snap.swarm.goal, repo: snap.spec?.repo ?? null, pattern: snap.spec?.pattern ?? null, agents: snap.swarm.agents.length, model: `${rec.env ? "ollama" : ""}/${rec.model}`, status: this.status, modified_ms: Date.now(), verified_agents: snap.result?.verified_agents ?? 0 }]);
      case "snapshot":
        if (!this.started) return out(null);
        return out({
          swarm: { ...snap.swarm, id: this.swarmId, status: this.status, agents: this.rows, started_ms: this.startedAt },
          result: this.finished && snap.result ? { ...snap.result, id: this.swarmId } : null,
          patch_text: this.finished ? snap.patch_text : null,
          spec: snap.spec,
        } satisfies SnapshotReply);
      case "agent": {
        const id = String(a.agent ?? "");
        return out({ row: this.rows.find((r) => r.id === id) ?? null, items: this.finished ? (rec.final.agents[id] ?? []) : [] });
      }
      case "metrics":
        return out(this.lastMetrics);
      case "knowledge":
        return out(rec.final.knowledge);
      case "tool_requests":
        return out(rec.final.tool_requests ?? []);
      case "tool_request":
      case "set_key":
      case "forget":
        return out(true);
      case "models":
        return out([rec.model]);
      case "engine_check":
        return out(snap.result?.verified as CheckBrief);
      case "start":
        this.restart();
        return out({ id: "demo" });
      case "stop":
        this.boost = 12;
        return out(true);
      case "apply":
        throw new Error("Demo mode replays a recorded swarm, so there is nothing to apply. Install throng to run one on your code.");
      default:
        if (cmd.startsWith("host:")) return out(null);
        throw new Error(`Demo mode cannot run '${cmd}'.`);
    }
  }
}
