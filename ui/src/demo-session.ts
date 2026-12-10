// Demo of the chat: replays a recorded session (ui/e2e/record-session.mjs
// captures `throng serve` pushes with their times) on a virtual clock and
// answers session.* calls from the recording. Swarms the lead started play
// into the swarm views like a live run. No binary, no model, no network.

import type { EnvInfo, Push } from "./types";

interface SessionRecording {
  version: number;
  recorded: string;
  model: string;
  session: string;
  repo: string;
  env: EnvInfo;
  /** [ms since start, push] */
  frames: [number, Push][];
  final: {
    list: unknown[];
    files: string[];
    diff: string;
    status: Record<string, unknown> | null;
  };
}

type Listener = (p: Push) => void;

export class SessionDemoTransport {
  readonly kind = "demo" as const;
  sessionId = "";
  private rec: SessionRecording | null = null;
  private loading: Promise<void>;
  private listeners: Listener[] = [];
  private i = 0;
  private wall0 = performance.now();
  private virt0 = Date.now();
  private elapsed = 0;
  private boost = 1;
  private timer = 0;
  private status: Record<string, unknown> | null = null;
  private mode = "";
  /** The unapplied diff as of the replayed moment. */
  private diff = "";

  constructor(
    private url: string,
    private speed = 1,
    private delayMs = 700,
  ) {
    this.loading = this.load();
  }

  private async load() {
    const r = await fetch(this.url);
    if (!r.ok) throw new Error(`demo recording not found (${r.status})`);
    let text: string;
    if (this.url.endsWith(".gz") && typeof DecompressionStream !== "undefined") {
      text = await new Response(r.body!.pipeThrough(new DecompressionStream("gzip"))).text();
    } else text = await r.text();
    this.rec = JSON.parse(text) as SessionRecording;
    this.sessionId = this.rec.session;
    window.setTimeout(() => this.restart(), this.delayMs);
  }

  ready(): Promise<void> {
    return this.loading;
  }

  now(): number {
    return this.virt0 + this.elapsed;
  }

  restart() {
    clearInterval(this.timer);
    this.i = 0;
    this.boost = 1;
    this.wall0 = performance.now();
    this.virt0 = Date.now();
    this.elapsed = 0;
    this.timer = window.setInterval(() => this.tick(), 40);
  }

  private tick() {
    const rec = this.rec;
    if (!rec) return;
    const now = performance.now();
    this.elapsed += (now - this.wall0) * this.speed * this.boost;
    this.wall0 = now;
    while (this.i < rec.frames.length && rec.frames[this.i][0] <= this.elapsed) {
      const p = rec.frames[this.i++][1];
      const raw = p as unknown as { t: string; diff?: string; event?: { type: string; status?: Record<string, unknown> } };
      if (raw.t === "demo-diff") {
        this.diff = raw.diff ?? "";
        continue;
      }
      const ev = raw.event;
      if (ev?.type === "session.status" && ev.status) this.status = ev.status;
      for (const l of this.listeners) l(p);
    }
    if (this.i >= rec.frames.length) clearInterval(this.timer);
  }

  listen(fn: Listener) {
    this.listeners.push(fn);
  }

  private emitStatus() {
    if (!this.status) return;
    const p = { t: "session", session: this.sessionId, event: { type: "session.status", status: { ...this.status, mode: this.mode || this.status.mode } } } as unknown as Push;
    for (const l of this.listeners) l(p);
  }

  async call<T>(cmd: string, args?: unknown): Promise<T> {
    await this.loading;
    const rec = this.rec!;
    const a = (args ?? {}) as Record<string, unknown>;
    const out = (v: unknown) => v as T;
    const no = "Demo mode replays a recorded chat. Install throng to chat with your own code.";
    switch (cmd) {
      case "env":
        return out(rec.env);
      case "runs":
      case "history":
      case "tool_requests":
        return out([]);
      case "snapshot":
      case "metrics":
      case "knowledge":
        return out(null);
      case "models":
        return out([rec.model]);
      case "session.open":
        return out({ id: rec.session, status: this.status ?? rec.final.status });
      case "session.list":
        return out(rec.final.list);
      case "session.files": {
        const q = String(a.query ?? "").toLowerCase();
        return out(rec.final.files.filter((f) => f.toLowerCase().includes(q)).slice(0, Number(a.limit ?? 40)));
      }
      case "session.diff":
        return out({ diff: this.diff });
      case "session.mode":
        this.mode = String(a.mode ?? "");
        this.emitStatus();
        return out(this.status);
      case "session.interrupt":
        this.boost = 20;
        return out(true);
      case "session.state":
        return out({ id: rec.session, repo: rec.repo, messages: [], todos: [], mode: this.mode || "ask", status: this.status, pending: [] });
      case "session.close":
        return out(true);
      default:
        if (cmd.startsWith("host:")) return out(null);
        throw new Error(no);
    }
  }
}
