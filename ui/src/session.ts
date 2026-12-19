// The conversation with the lead agent, built from `session.*` calls and the
// `{"t":"session"}` events of `throng serve` (crates/app/src/session_api.rs).
// One model per page; the chat views render from it. Swarms the lead starts
// are forwarded to the swarm store, so Field, Graph, Timeline and Changes show
// them like any other swarm.

import { store } from "./store";
import { diag, host, transport } from "./transport";
import type { CheckBrief, Push, SwarmEvent } from "./types";
import { checkPasses, turnVerified, type Verdict } from "./verdict";

export type ChatMode = "ask" | "verified" | "plan";
export const CHAT_MODES: { id: ChatMode; label: string; hint: string }[] = [
  { id: "ask", label: "Ask", hint: "edits wait for your Apply; risky commands ask first" },
  { id: "verified", label: "Verified", hint: "edits apply once your build and tests pass" },
  { id: "plan", label: "Plan", hint: "read-only: the lead plans, nothing changes" },
];
export const nextMode = (m: ChatMode): ChatMode => (m === "ask" ? "verified" : m === "verified" ? "plan" : "ask");

export interface StatusInfo {
  session: string;
  model: string;
  mode: string;
  context_tokens: number;
  context_window: number;
  context_pct: number;
  cost_usd: number;
  budget_usd: number | null;
  agents_running: number;
  cache_hit_pct: number;
  pending_files: number;
  turn_running: boolean;
}

export interface SessionMeta {
  id: string;
  repo: string;
  created_ms: number;
  modified_ms: number;
  title: string;
  messages: number;
  model: string;
}

export interface Todo {
  text: string;
  status: "pending" | "in_progress" | "done" | string;
}

export interface FileChange {
  path: string;
  diff: string;
  added: number;
  removed: number;
}

export interface TurnOutcome {
  text: string;
  changed: string[];
  pending: string[];
  applied: string[];
  verified: boolean | null;
  check: CheckBrief | null;
  stopped: string | null;
  steps: number;
  cost_usd: number;
}

export type Item =
  | { k: "user"; id: number; text: string }
  | { k: "assistant"; id: number; text: string; open: boolean }
  | { k: "tool"; id: number; call: string; name: string; label: string; ok: boolean | null; output: string; ms: number; diff?: string; added?: number; removed?: number }
  /** The edits of one turn, shown when it ends: the turn's verdict and Apply / Discard.
   *  `verified`: the verdict's outcome is verified_change (null until the turn ends).
   *  `outcome` and `note`: the verdict's. `carried`: still unapplied, and included in a later change set. */
  | {
      k: "changes";
      id: number;
      set: number;
      source: string;
      files: FileChange[];
      check: CheckBrief | null;
      state: "editing" | "pending" | "applied" | "discarded" | "carried";
      verified: boolean | null;
      outcome: string | null;
      note: string | null;
      /** The verdict's `checks.source`: agent_replay when the evidence was the agent's own test run. */
      checkSource?: string | null;
    }
  | { k: "check"; id: number; check: CheckBrief; source: string }
  | { k: "ask"; id: number; ask: string; question: string; options: string[]; permission: string | null; answer: string | null }
  | { k: "swarm"; id: number; swarm: string; goal: string; pattern: string; agents: number; status: string; summary: string; t0: number; t1: number | null }
  | { k: "notice"; id: number; level: string; text: string }
  | { k: "end"; id: number; outcome: TurnOutcome | null };

type NoId<T> = T extends unknown ? Omit<T, "id"> : never;

type Topic = "items" | "status" | "todos" | "running" | "session" | "list";

interface StateReply {
  id: string;
  repo: string;
  messages: { role: string; text: string; tools: { id: string; name: string; label: string }[]; tool_call_id: string | null }[];
  todos: Todo[];
  mode: ChatMode;
  status: StatusInfo;
  pending: string[];
}

class SessionModel {
  id: string | null = null;
  repo = "";
  title = "";
  mode: ChatMode = "ask";
  model = "";
  items: Item[] = [];
  todos: Todo[] = [];
  status: StatusInfo | null = null;
  running = false;
  sessions: SessionMeta[] = [];
  /** Bumped per item change, so views redraw only what moved. */
  rev = 0;
  private nextId = 1;
  private set = 0;
  private fns = new Map<Topic, Set<() => void>>();
  private opening: Promise<string> | null = null;
  private started = false;
  private swarmOf = new Map<string, number>();
  private turnSet: Extract<Item, { k: "changes" }> | null = null;

  constructor() {
    try {
      const m = localStorage.getItem("throng.chatmode") as ChatMode | null;
      if (m && CHAT_MODES.some((x) => x.id === m)) this.mode = m;
    } catch {
      /* private mode */
    }
  }

  on(t: Topic | Topic[], fn: () => void) {
    for (const x of Array.isArray(t) ? t : [t]) {
      if (!this.fns.has(x)) this.fns.set(x, new Set());
      this.fns.get(x)!.add(fn);
    }
  }
  private bump(t: Topic) {
    if (t === "items") this.rev++;
    for (const f of this.fns.get(t) ?? []) f();
  }

  /** Listen to the event stream (once). */
  start() {
    if (this.started) return;
    this.started = true;
    transport.listen((p: Push) => {
      const s = p as unknown as { t: string; session?: string; event?: SessionEventMsg };
      if (s.t !== "session" || !s.event) return;
      if (this.id && s.session !== this.id) return;
      if (!this.id) return;
      this.onEvent(s.event);
    });
    host.onMessage((m) => {
      if (m.action === "defaults" && m.defaults.session && m.defaults.session !== this.id && !this.running) void this.attach(m.defaults.session);
    });
    // The chat demo replays one recorded session: show it as this page's chat.
    const demo = transport as unknown as { sessionId?: string; ready?: () => Promise<void> };
    if (transport.kind === "demo" && typeof demo.ready === "function") {
      void demo.ready().then(() => {
        if (!demo.sessionId || this.id) return;
        this.id = demo.sessionId;
        store.sessionId = demo.sessionId;
        this.bump("session");
      });
    }
  }

  private push<K extends Item["k"]>(it: NoId<Extract<Item, { k: K }>>): Extract<Item, { k: K }> {
    const item = { ...it, id: this.nextId++ } as unknown as Extract<Item, { k: K }>;
    this.items.push(item);
    return item;
  }

  private last<K extends Item["k"]>(k: K): Extract<Item, { k: K }> | undefined {
    for (let i = this.items.length - 1; i >= 0; i--) if (this.items[i].k === k) return this.items[i] as Extract<Item, { k: K }>;
    return undefined;
  }

  private openAssistant(): Extract<Item, { k: "assistant" }> | undefined {
    const a = this.items[this.items.length - 1];
    return a && a.k === "assistant" && a.open ? a : undefined;
  }

  private closeAssistant() {
    const a = this.openAssistant();
    if (a) a.open = false;
  }

  /** This turn's change set; it joins the log when the turn ends. */
  private currentSet(source: string): Extract<Item, { k: "changes" }> {
    if (!this.turnSet) this.turnSet = { k: "changes", id: this.nextId++, set: ++this.set, source, files: [], check: null, state: "editing", verified: null, outcome: null, note: null };
    if (source === "swarm") this.turnSet.source = "swarm";
    return this.turnSet;
  }

  /** The newest tool row since the user's message that has no diff yet. */
  private editRow(path: string): Extract<Item, { k: "tool" }> | undefined {
    for (let i = this.items.length - 1; i >= 0; i--) {
      const it = this.items[i];
      if (it.k === "user") break;
      if (it.k === "tool" && /edit|write|run/.test(it.name) && (it.label.includes(path) || it.name === "run") && it.diff === undefined) return it;
    }
    return undefined;
  }

  // ---------- events ----------

  private onEvent(e: SessionEventMsg) {
    switch (e.type) {
      case "session.started":
        this.model = e.model;
        this.mode = e.mode;
        this.bump("session");
        break;
      case "session.turn":
        if (e.phase === "start") {
          this.running = true;
          const u = this.last("user");
          const lastIsUser = this.items[this.items.length - 1]?.k === "user";
          if (!(lastIsUser && u && u.text === e.text)) this.push({ k: "user", text: e.text });
          if (!this.title) this.title = e.text.split("\n")[0].slice(0, 80);
          this.bump("running");
        } else {
          this.running = false;
          this.closeAssistant();
          this.finishTurn(e.outcome ?? null, e.verdict ?? null);
          this.bump("running");
        }
        this.bump("items");
        break;
      case "session.message": {
        if (e.role !== "assistant") break;
        const a = this.openAssistant();
        if (e.phase === "delta") {
          if (a) a.text += e.text;
          else this.push({ k: "assistant", text: e.text, open: true });
        } else if (a) {
          a.text = e.text;
          a.open = false;
        } else {
          const prev = this.items[this.items.length - 1];
          if (!(prev && prev.k === "assistant" && prev.text.trim() === e.text.trim())) this.push({ k: "assistant", text: e.text, open: false });
        }
        this.bump("items");
        break;
      }
      case "session.tool": {
        this.closeAssistant();
        if (e.phase === "start") this.push({ k: "tool", call: e.call_id, name: e.name, label: e.label, ok: null, output: "", ms: 0 });
        else {
          let t: Extract<Item, { k: "tool" }> | undefined;
          for (let i = this.items.length - 1; i >= 0 && !t; i--) {
            const it = this.items[i];
            if (it.k === "tool" && it.call === e.call_id) t = it;
          }
          if (!t) t = this.push({ k: "tool", call: e.call_id, name: e.name, label: e.label, ok: null, output: "", ms: 0 });
          t.ok = e.ok ?? true;
          t.output = e.output;
          t.ms = e.ms;
          t.label = e.label || t.label;
          // A question or permission answered elsewhere (another view, the terminal): close its card.
          const open = [...this.items].reverse().find((x) => x.k === "ask" && x.answer === null) as Extract<Item, { k: "ask" }> | undefined;
          if (open && e.name === "ask_user" && !open.permission) open.answer = (e.output.match(/answered: ([\s\S]*)/)?.[1] ?? "no answer").trim();
          else if (open && open.permission && e.name !== "ask_user") open.answer = /declined/.test(e.output) ? "n" : "y";
        }
        this.bump("items");
        break;
      }
      case "session.diff": {
        this.closeAssistant();
        const sw = e.source.startsWith("swarm ") ? e.source.slice(6) : null;
        const set = this.currentSet(sw ? "swarm" : "lead");
        set.files.push({ path: e.path, diff: e.diff, added: e.added, removed: e.removed });
        if (sw) store.sessionSwarmDiff(sw, e.diff);
        else {
          const row = this.editRow(e.path);
          if (row) {
            row.diff = e.diff;
            row.added = e.added;
            row.removed = e.removed;
          }
        }
        this.bump("items");
        break;
      }
      case "session.check":
        if (e.source === "final" && this.turnSet) {
          // A failing check settles it; a passing one waits for the turn's verdict.
          this.turnSet.check = e.check;
          if (!checkPasses(e.check)) this.turnSet.verified = false;
        } else this.push({ k: "check", check: e.check, source: e.source });
        this.bump("items");
        break;
      case "session.todo":
        this.todos = e.items;
        this.bump("todos");
        break;
      case "session.cost":
        if (this.status) {
          this.status.cost_usd = e.usd;
          this.status.budget_usd = e.budget_usd;
        }
        this.bump("status");
        break;
      case "session.status":
        this.status = e.status;
        if (e.status.mode && CHAT_MODES.some((m) => m.id === e.status.mode)) this.mode = e.status.mode as ChatMode;
        this.model = e.status.model || this.model;
        this.running = e.status.turn_running || this.running;
        this.bump("status");
        break;
      case "session.permission":
        this.closeAssistant();
        this.push({ k: "ask", ask: e.id, question: e.detail, options: [], permission: e.kind, answer: null });
        this.bump("items");
        break;
      case "session.question":
        this.closeAssistant();
        this.push({ k: "ask", ask: e.id, question: e.question, options: e.options ?? [], permission: null, answer: null });
        this.bump("items");
        break;
      case "session.swarm":
        this.onSwarm(e.swarm, e.event);
        break;
      case "session.applied": {
        for (const it of this.items) if (it.k === "changes" && (it.state === "pending" || it.state === "carried")) it.state = "applied";
        if (this.turnSet) this.turnSet.state = "applied";
        this.bump("items");
        if (e.files.length) this.push({ k: "notice", level: "ok", text: `Applied to ${e.files.length} file${e.files.length === 1 ? "" : "s"}: ${e.files.slice(0, 6).join(", ")}${e.files.length > 6 ? ", …" : ""}` });
        this.bump("items");
        break;
      }
      case "session.notice":
        this.push({ k: "notice", level: e.level, text: e.text });
        this.bump("items");
        break;
      default:
        break;
    }
  }

  private onSwarm(swarm: string, ev: Record<string, unknown> & { type: string }) {
    const e = { ...ev, swarm } as unknown as SwarmEvent;
    store.sessionSwarm(this.id ?? "", e);
    let idx = this.swarmOf.get(swarm);
    if (e.type === "swarm_started") {
      this.closeAssistant();
      const it = this.push<"swarm">({ k: "swarm", swarm, goal: e.goal, pattern: e.pattern, agents: e.agents, status: "running", summary: "", t0: transport.now(), t1: null });
      idx = it.id;
      this.swarmOf.set(swarm, idx);
      this.bump("items");
    } else if (e.type === "swarm_done") {
      const it = this.items.find((x) => x.id === idx) as Extract<Item, { k: "swarm" }> | undefined;
      if (it) {
        it.status = e.status;
        it.summary = e.summary;
        it.t1 = transport.now();
      }
      this.bump("items");
    }
  }

  private finishTurn(o: TurnOutcome | null, v: Verdict | null) {
    const set = this.turnSet;
    this.turnSet = null;
    if (set && set.files.length) {
      const applied = set.state === "applied" || !!o?.applied.length;
      if (applied) set.state = "applied";
      else if (!o || o.pending.length) set.state = "pending";
      else set.state = "discarded";
      if (o?.check && !set.check) set.check = o.check;
      // The verdict decides: "Verified by your tests" only for a verified_change.
      const verified = turnVerified(v, o ? { verified: o.verified, check: o.check ?? set.check } : null);
      if (verified !== null) set.verified = verified;
      set.outcome = v?.outcome ?? null;
      set.note = v?.note ?? null;
      set.checkSource = v?.checks?.source ?? null;
      if (set.state === "pending") {
        for (const it of this.items) if (it.k === "changes" && it.state === "pending") it.state = "carried";
        void this.refreshPending(set);
      }
      this.items.push(set);
    }
    if (o?.stopped && o.stopped !== "interrupted") this.push({ k: "notice", level: "warn", text: `Stopped: ${o.stopped}.` });
    else if (o?.stopped === "interrupted") this.push({ k: "notice", level: "info", text: "Interrupted." });
    this.push({ k: "end", outcome: o });
    const said = [...this.items].reverse().find((x) => x.k === "assistant") as Extract<Item, { k: "assistant" }> | undefined;
    const tools = this.items.filter((x) => x.k === "tool").length;
    diag("turn", JSON.stringify({ session: this.id, assistant: said?.text.slice(0, 400) ?? "", tools, changes: set?.files.length ?? 0, verified: set?.verified ?? null, outcome: v?.outcome ?? null, stopped: o?.stopped ?? null }));
  }

  /** Replace a set's per-edit diffs with the cumulative unapplied diff. */
  private async refreshPending(set: Extract<Item, { k: "changes" }>) {
    if (!this.id) return;
    try {
      const r = await transport.call<{ diff: string }>("session.diff", { id: this.id });
      const files = splitDiff(r.diff);
      if (files.length) {
        set.files = files;
        this.bump("items");
      }
    } catch {
      /* keep the per-edit diffs */
    }
  }

  // ---------- calls ----------

  private savedMode(m: ChatMode) {
    try {
      localStorage.setItem("throng.chatmode", m);
    } catch {
      /* private mode */
    }
  }

  /** The session id, opening one on first use. */
  async ensure(): Promise<string> {
    if (this.id) return this.id;
    if (this.opening) return this.opening;
    this.opening = (async () => {
      let d = host.defaults();
      // Desktop app: ask for the folder the first time.
      if (!d.repo && host.kind === "tauri") {
        const picked = await host.pickFolder();
        if (picked) setRepo(picked);
        d = host.defaults();
      }
      const repo = d.repo;
      if (!repo) throw new Error(host.kind === "vscode" ? "Open a folder first: throng works on the folder's repository." : "Which repository? Type /repo and its path, for example /repo C:\\code\\app");
      const r = await transport.call<{ id: string; status: StatusInfo }>("session.open", { repo, mode: this.mode, model: sessionModel(d) || undefined, budget: d.budget_usd || undefined });
      this.adopt(r.id, repo, r.status);
      return r.id;
    })();
    try {
      return await this.opening;
    } finally {
      this.opening = null;
    }
  }

  private adopt(id: string, repo: string, status: StatusInfo | null) {
    this.id = id;
    this.repo = repo;
    this.status = status;
    if (status?.model) this.model = status.model;
    store.sessionId = id;
    host.setSession(id, repo);
    this.bump("session");
    this.bump("status");
  }

  async send(text: string) {
    const t = text.trim();
    if (!t) return;
    const id = await this.ensure();
    this.push({ k: "user", text: t });
    if (!this.title) this.title = t.split("\n")[0].slice(0, 80);
    this.running = true;
    this.bump("items");
    this.bump("running");
    try {
      await transport.call("session.send", { id, text: t });
    } catch (e) {
      this.running = false;
      this.push({ k: "notice", level: "error", text: e instanceof Error ? e.message : String(e) });
      this.bump("items");
      this.bump("running");
      throw e;
    }
  }

  async interrupt() {
    if (!this.id) return;
    await transport.call("session.interrupt", { id: this.id });
  }

  async answer(ask: string, text: string) {
    if (!this.id) return;
    const it = this.items.find((x) => x.k === "ask" && x.ask === ask) as Extract<Item, { k: "ask" }> | undefined;
    if (it) it.answer = text;
    this.bump("items");
    await transport.call("session.answer", { id: this.id, answer_id: ask, text });
  }

  async setMode(m: ChatMode) {
    this.mode = m;
    this.savedMode(m);
    if (this.status) this.status.mode = m;
    this.bump("status");
    if (this.id) await transport.call("session.mode", { id: this.id, mode: m });
  }

  async apply(): Promise<string[]> {
    const id = await this.ensure();
    const r = await transport.call<{ files: string[] }>("session.apply", { id });
    for (const it of this.items) if (it.k === "changes" && (it.state === "pending" || it.state === "carried")) it.state = "applied";
    this.bump("items");
    return r.files;
  }

  async discard(): Promise<string[]> {
    const id = await this.ensure();
    const r = await transport.call<{ files: string[] }>("session.discard", { id });
    for (const it of this.items) if (it.k === "changes" && (it.state === "pending" || it.state === "carried")) it.state = "discarded";
    if (r.files.length) this.push({ k: "notice", level: "info", text: `Discarded edits to ${r.files.join(", ")}.` });
    this.bump("items");
    return r.files;
  }

  async undo(): Promise<string[]> {
    const id = await this.ensure();
    const r = await transport.call<{ files: string[] }>("session.undo", { id });
    this.push({ k: "notice", level: "info", text: `Undid the last apply: ${r.files.join(", ")}.` });
    this.bump("items");
    return r.files;
  }

  async verify(): Promise<CheckBrief> {
    const id = await this.ensure();
    return transport.call<CheckBrief>("session.verify", { id });
  }

  async swarm(goal: string, pattern?: string, agents?: number) {
    const id = await this.ensure();
    this.running = true;
    this.bump("running");
    await transport.call("session.swarm", { id, goal, pattern, agents });
  }

  async compact(focus?: string) {
    const id = await this.ensure();
    return transport.call<{ before: number; after: number }>("session.compact", { id, focus });
  }

  async setModel(model: string) {
    const id = await this.ensure();
    return transport.call<string>("session.model", { id, model });
  }

  async setBudget(usd: number | null) {
    const id = await this.ensure();
    return transport.call("session.budget", { id, usd });
  }

  async clear() {
    if (this.id) await transport.call("session.clear", { id: this.id });
    this.items = [];
    this.turnSet = null;
    this.todos = [];
    this.bump("items");
    this.bump("todos");
  }

  async files(query: string): Promise<string[]> {
    const id = await this.ensure().catch(() => null);
    if (!id) return [];
    return transport.call<string[]>("session.files", { id, query, limit: 40 }).catch(() => []);
  }

  async pendingDiff(): Promise<string> {
    if (!this.id) return "";
    return (await transport.call<{ diff: string }>("session.diff", { id: this.id })).diff;
  }

  /** Start over in a fresh session; the old one stays on disk for /resume. */
  async fresh() {
    const old = this.id;
    if (old && !this.running) void transport.call("session.close", { id: old }).catch(() => {});
    this.id = null;
    this.title = "";
    this.items = [];
    this.turnSet = null;
    this.todos = [];
    this.status = null;
    this.running = false;
    store.sessionId = null;
    host.setSession(null, "");
    this.bump("items");
    this.bump("todos");
    this.bump("status");
    this.bump("session");
    this.bump("running");
  }

  async list(): Promise<SessionMeta[]> {
    const repo = host.defaults().repo;
    this.sessions = await transport.call<SessionMeta[]>("session.list", { repo: repo || undefined }).catch(() => []);
    this.bump("list");
    return this.sessions;
  }

  /** Reopen a past session (from disk) and show its conversation. */
  async resume(id: string) {
    if (id === this.id) return;
    const repo = this.sessions.find((s) => s.id === id)?.repo || host.defaults().repo || "";
    if (this.id && !this.running) void transport.call("session.close", { id: this.id }).catch(() => {});
    const r = await transport.call<{ id: string; status: StatusInfo }>("session.open", { repo, resume: id });
    this.items = [];
    this.turnSet = null;
    this.adopt(r.id, repo, r.status);
    await this.hydrate();
  }

  /** Show a session that is already open on the server (another view opened it). */
  async attach(id: string) {
    if (id === this.id) return;
    this.items = [];
    this.turnSet = null;
    this.id = id;
    store.sessionId = id;
    await this.hydrate();
    this.bump("session");
  }

  private async hydrate() {
    if (!this.id) return;
    const st = await transport.call<StateReply>("session.state", { id: this.id });
    this.repo = st.repo;
    this.mode = st.mode;
    this.status = st.status;
    this.model = st.status?.model ?? this.model;
    this.todos = st.todos;
    this.running = !!st.status?.turn_running;
    this.items = [];
    this.turnSet = null;
    const tools = new Map<string, Extract<Item, { k: "tool" }>>();
    for (const m of st.messages) {
      if (m.role === "user") {
        if (m.text.startsWith("[throng") || m.text.startsWith("[tool result") || m.text.startsWith("[compaction")) continue;
        this.push({ k: "user", text: m.text });
        if (!this.title) this.title = m.text.split("\n")[0].slice(0, 80);
      } else if (m.role === "assistant") {
        if (m.text.trim()) this.push({ k: "assistant", text: m.text, open: false });
        for (const t of m.tools) tools.set(t.id, this.push({ k: "tool", call: t.id, name: t.name, label: t.label, ok: true, output: "", ms: 0 }));
      } else if (m.role === "tool" && m.tool_call_id) {
        const t = tools.get(m.tool_call_id);
        if (t) t.output = m.text.slice(0, 2000);
      }
    }
    if (st.pending.length) {
      const set = this.push<"changes">({ k: "changes", set: ++this.set, source: "lead", files: [], check: null, state: "pending", verified: null, outcome: null, note: null });
      await this.refreshPending(set);
    }
    this.bump("items");
    this.bump("todos");
    this.bump("status");
    this.bump("running");
  }
}

interface SessionEventBase {
  type: string;
}
type SessionEventMsg = SessionEventBase &
  (
    | { type: "session.started"; session: string; repo: string; model: string; mode: ChatMode; resumed: boolean; messages: number }
    | { type: "session.turn"; phase: string; text: string; outcome: TurnOutcome | null; verdict?: Verdict | null }
    | { type: "session.message"; phase: string; role: string; text: string }
    | { type: "session.tool"; phase: string; call_id: string; name: string; label: string; ok: boolean | null; output: string; ms: number }
    | { type: "session.diff"; path: string; diff: string; added: number; removed: number; source: string }
    | { type: "session.check"; check: CheckBrief; source: string }
    | { type: "session.todo"; items: Todo[] }
    | { type: "session.cost"; usd: number; budget_usd: number | null; tokens: number; last_call_usd: number; model: string }
    | { type: "session.permission"; id: string; kind: string; detail: string }
    | { type: "session.question"; id: string; question: string; options: string[] }
    | { type: "session.status"; status: StatusInfo }
    | { type: "session.swarm"; swarm: string; event: Record<string, unknown> & { type: string } }
    | { type: "session.applied"; files: string[] }
    | { type: "session.notice"; level: string; text: string }
  );

/** Split a multi-file unified diff into per-file changes. */
export function splitDiff(d: string): FileChange[] {
  const out: FileChange[] = [];
  let cur: FileChange | null = null;
  const lines = d.replace(/\r\n/g, "\n").split("\n");
  for (let i = 0; i < lines.length; i++) {
    const l = lines[i];
    if (l.startsWith("--- ") && lines[i + 1]?.startsWith("+++ ")) {
      cur = { path: lines[i + 1].slice(4).replace(/^b\//, "").trim(), diff: `${l}\n${lines[i + 1]}`, added: 0, removed: 0 };
      out.push(cur);
      i++;
      continue;
    }
    if (!cur) continue;
    cur.diff += `\n${l}`;
    if (l.startsWith("+")) cur.added++;
    else if (l.startsWith("-")) cur.removed++;
  }
  for (const f of out) {
    if (!f.path || f.path === "/dev/null") f.path = (f.diff.match(/^--- (?:a\/)?(.+)$/m)?.[1] ?? "").trim();
    f.diff = f.diff.replace(/\n+$/, "");
  }
  return out.filter((f) => f.path);
}

/** Remember the repository for chats and swarms (browser tab and desktop app; VS Code uses the open folder). */
export function setRepo(path: string) {
  try {
    const cur = JSON.parse(localStorage.getItem("throng.compose") ?? "{}") as Record<string, unknown>;
    localStorage.setItem("throng.compose", JSON.stringify({ ...cur, repo: path }));
  } catch {
    /* private mode */
  }
}

/** "provider/model" for session.open from the host's defaults. */
export function sessionModel(d: { provider?: string; model?: string; sessionModel?: string }): string {
  // VS Code: the extension decides from the settings; nothing set means the server's default
  // (the repo's .throng/config.toml, then a key in the environment, then Ollama).
  if (host.kind === "vscode" && d.sessionModel !== "ollama") return d.sessionModel ?? "";
  if (d.sessionModel && d.sessionModel !== "ollama") return d.sessionModel;
  const p = d.provider || "";
  if (!p) return d.model ? d.model : "";
  if (d.model) return `${p}/${d.model}`;
  if (p === "ollama") {
    // Always explicit: a stored cloud key would otherwise make the server pick that provider.
    const models = store.env?.ollama.models ?? [];
    return `ollama/${models.length && !models.includes("qwen3.5:9b") ? models[0] : "qwen3.5:9b"}`;
  }
  return p;
}

export const session = new SessionModel();
