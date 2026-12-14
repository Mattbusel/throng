// One command channel and one event stream, four ways to reach them:
//   desktop app   Tauri IPC
//   browser tab   HTTP + WebSocket to `throng serve`, with the token
//   VS Code       postMessage to the extension, which relays to its `throng serve`
//                 (the webview CSP never needs a network origin)
//   demo          a recorded swarm replayed in the page; no binary, no model
//
// `host` is what the surrounding shell can do beyond the API: open native diffs,
// pick folders, open files, read editor settings.

import type { CheckBrief, Push, StartRequest } from "./types";
import { DemoTransport } from "./demo";
import { SessionDemoTransport } from "./demo-session";
import { startArgs } from "./modes";

type Listener = (p: Push) => void;

export interface Transport {
  call<T = unknown>(cmd: string, args?: unknown): Promise<T>;
  listen(fn: Listener): void;
  /** Wall clock for event times; the demo replays on a virtual clock. */
  now(): number;
  readonly kind: "tauri" | "browser" | "vscode" | "demo";
}

export interface HostDefaults {
  repo?: string;
  provider?: string;
  model?: string;
  agents?: number;
  budget_usd?: number;
  workspaceName?: string;
  /** The chat session the host considers active (VS Code: shared by the sidebar and the panel). */
  session?: string;
  /** `provider/model` for session.open, when the host knows better than provider + model. */
  sessionModel?: string;
}

export type HostMessage =
  | { action: "view"; view: string }
  | { action: "select"; agent: string }
  | { action: "compose"; mode?: string; goal?: string; submit?: boolean }
  | { action: "defaults"; defaults: HostDefaults }
  | { action: "toast"; text: string; bad?: boolean }
  | { action: "chat"; op: "new" | "resume" | "focus" | "send" | "sessions" | "mode" | "interrupt"; text?: string; id?: string; mode?: string };

/** Swarms started by a chat session: swarm id -> session id. Their apply and diff go through the session. */
export const sessionSwarms = new Map<string, string>();

export interface Host {
  readonly kind: Transport["kind"];
  /** Compact sidebar layout (VS Code view) or the full panel. */
  readonly compact: boolean;
  defaults(): HostDefaults;
  start(req: StartRequest): Promise<{ id: string }>;
  apply(id: string | null): Promise<string[]>;
  verify(): Promise<CheckBrief | null>;
  /** Open the change in a native diff editor. False when the shell has none. */
  openDiff(id: string | null): boolean;
  openPanel(view?: string): boolean;
  openFile(path: string, line?: number): boolean;
  openSettings(): boolean;
  pickFolder(): Promise<string | null>;
  onMessage(fn: (m: HostMessage) => void): void;
  copy(text: string): void;
  /** Tell the shell which chat session is active (status bar, commands, the other view). */
  setSession(id: string | null, repo: string): void;
  /** Open a chat session's unapplied edits in the native diff editor. False when the shell has none. */
  openSessionDiff(id: string, verified?: boolean | null): boolean;
}

interface Boot {
  host?: "vscode";
  mode?: "full" | "compact";
  demo?: boolean;
  demoUrl?: string;
  /** Replay the recorded chat instead of the recorded swarm. */
  demoSession?: boolean;
  demoSessionUrl?: string;
  defaults?: HostDefaults;
}

const boot: Boot = ((window as unknown as { __THRONG__?: Boot }).__THRONG__ ?? {}) as Boot;
const params = new URLSearchParams(location.search);
const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
const isVscode = boot.host === "vscode" && typeof (window as unknown as { acquireVsCodeApi?: unknown }).acquireVsCodeApi === "function";
const isDemo = boot.demo === true || params.has("demo");

function tauriTransport(): Transport {
  const listeners: Listener[] = [];
  let hooked = false;
  return {
    kind: "tauri",
    now: () => Date.now(),
    async call<T>(cmd: string, args?: unknown): Promise<T> {
      const { invoke } = await import("@tauri-apps/api/core");
      return invoke<T>("api", { cmd, args: args ?? null });
    },
    listen(fn) {
      listeners.push(fn);
      if (hooked) return;
      hooked = true;
      void import("@tauri-apps/api/event").then(({ listen }) =>
        listen<string>("throng", (e) => {
          const p = JSON.parse(e.payload) as Push;
          for (const l of listeners) l(p);
        }),
      );
    },
  };
}

function bridgeTransport(): Transport {
  const token = params.get("token") ?? "";
  const listeners: Listener[] = [];
  let ws: WebSocket | null = null;
  const connect = () => {
    const proto = location.protocol === "https:" ? "wss" : "ws";
    ws = new WebSocket(`${proto}://${location.host}/ws?token=${encodeURIComponent(token)}`);
    ws.onmessage = (m) => {
      const p = JSON.parse(m.data as string) as Push;
      for (const l of listeners) l(p);
    };
    ws.onclose = () => setTimeout(connect, 800);
  };
  return {
    kind: "browser",
    now: () => Date.now(),
    async call<T>(cmd: string, args?: unknown): Promise<T> {
      const r = await fetch(`/api/${cmd}`, {
        method: "POST",
        headers: { "content-type": "application/json", "x-throng-token": token },
        body: JSON.stringify(args ?? null),
      });
      const j = (await r.json()) as { ok?: T; error?: string };
      if (!r.ok || j.error) throw new Error(j.error ?? `HTTP ${r.status}`);
      return j.ok as T;
    },
    listen(fn) {
      listeners.push(fn);
      if (!ws) connect();
    },
  };
}

interface VsApi {
  postMessage(m: unknown): void;
  getState(): unknown;
  setState(s: unknown): void;
}

let vsApi: VsApi | null = null;
const hostFns: ((m: HostMessage) => void)[] = [];

/** Tell the extension what happened in the page: boot, CSP violations, errors, finished turns.
 *  It logs them (Output > throng) and its CI test reads them. No-op outside VS Code. */
export function diag(kind: string, text: string) {
  vsApi?.postMessage({ type: "diag", kind, text: text.slice(0, 2000) });
}

function vscodeTransport(): Transport {
  vsApi = (window as unknown as { acquireVsCodeApi: () => VsApi }).acquireVsCodeApi();
  document.addEventListener("securitypolicyviolation", (e) => diag("csp", `${e.violatedDirective} blocked ${e.blockedURI || "inline"}`));
  window.addEventListener("error", (e) => diag("error", String(e.message || e.error)));
  window.addEventListener("unhandledrejection", (e) => diag("rejection", String((e.reason as Error)?.message ?? e.reason)));
  const listeners: Listener[] = [];
  const waiting = new Map<number, { ok: (v: unknown) => void; err: (e: Error) => void }>();
  let next = 1;
  window.addEventListener("message", (ev: MessageEvent) => {
    const m = ev.data as { type: string; id?: number; ok?: unknown; error?: string; data?: Push } & Record<string, unknown>;
    if (!m || typeof m !== "object") return;
    if (m.type === "reply" && m.id !== undefined) {
      const w = waiting.get(m.id);
      if (!w) return;
      waiting.delete(m.id);
      if (m.error !== undefined) w.err(new Error(m.error));
      else w.ok(m.ok);
    } else if (m.type === "push" && m.data) {
      for (const l of listeners) l(m.data);
    } else if (m.type === "host") {
      for (const f of hostFns) f(m as unknown as HostMessage);
    }
  });
  return {
    kind: "vscode",
    now: () => Date.now(),
    call<T>(cmd: string, args?: unknown): Promise<T> {
      const id = next++;
      return new Promise<T>((ok, err) => {
        waiting.set(id, { ok: ok as (v: unknown) => void, err });
        vsApi!.postMessage({ type: "call", id, cmd, args: args ?? null });
      });
    },
    listen(fn) {
      listeners.push(fn);
      if (listeners.length === 1) vsApi!.postMessage({ type: "ready" });
    },
  };
}

/** The chat demo: `?demo=session`, or the demo in the compact (sidebar) layout. */
export const sessionDemo = isDemo && (params.get("demo") === "session" || boot.demoSession === true || ((boot.mode === "compact" || params.get("mode") === "compact") && params.get("layout") !== "swarm"));

export const transport: Transport = sessionDemo
  ? new SessionDemoTransport(boot.demoSessionUrl ?? params.get("demo-url") ?? "./demo/session.json.gz", Number(params.get("speed") ?? 0) || 1)
  : isDemo
    ? new DemoTransport(boot.demoUrl ?? params.get("demo-url") ?? "./demo/recording.json.gz", Number(params.get("speed") ?? 0) || undefined, params.has("loop")) : isVscode ? vscodeTransport() : isTauri ? tauriTransport() : bridgeTransport();

/** Ask the VS Code extension to do something and wait for its answer. */
function ask<T>(action: string, payload: Record<string, unknown> = {}): Promise<T> {
  return transport.call<T>(`host:${action}`, payload);
}

const prefsKey = "throng.compose";
function localDefaults(): HostDefaults {
  try {
    return JSON.parse(localStorage.getItem(prefsKey) ?? "{}") as HostDefaults;
  } catch {
    return {};
  }
}

let defaults: HostDefaults = { ...(boot.defaults ?? {}) };

/** Fill the provider and model when neither the host nor the user chose one. */
export function seedDefaults(d: { provider: string; model: string }) {
  if (host.defaults().provider) return;
  defaults = { ...defaults, provider: d.provider, model: d.model };
}
hostFns.push((m) => {
  if (m.action === "defaults") defaults = { ...defaults, ...m.defaults };
});

export const host: Host = {
  kind: transport.kind,
  compact: boot.mode === "compact" || params.get("mode") === "compact",
  defaults: () => (transport.kind === "vscode" ? defaults : { ...localDefaults(), ...defaults }),
  async start(req) {
    if (transport.kind === "vscode") return ask<{ id: string }>("start", req as unknown as Record<string, unknown>);
    if (transport.kind === "demo") return transport.call<{ id: string }>("start", req);
    const d = host.defaults();
    const args = startArgs(req, d);
    try {
      localStorage.setItem(prefsKey, JSON.stringify({ ...d, repo: args.repo, provider: args.provider, model: args.model ?? d.model, agents: args.agents, budget_usd: req.budget_usd ?? d.budget_usd }));
    } catch {
      /* private mode */
    }
    return transport.call<{ id: string }>("start", args);
  },
  async apply(id) {
    const sess = id ? sessionSwarms.get(id) : undefined;
    if (sess) return (await transport.call<{ files: string[] }>("session.apply", { id: sess })).files;
    if (transport.kind === "vscode") return ask<string[]>("apply", { id });
    const r = await transport.call<{ applied: string[] }>("apply", { id });
    return r.applied;
  },
  async verify() {
    if (transport.kind === "vscode") return ask<CheckBrief | null>("verify");
    const repo = host.defaults().repo;
    if (!repo) return null;
    return transport.call<CheckBrief>("engine_check", { repo });
  },
  openDiff(id) {
    if (transport.kind !== "vscode") return false;
    const sess = id ? sessionSwarms.get(id) : undefined;
    if (sess) return host.openSessionDiff(sess, null);
    void ask("diff", { id });
    return true;
  },
  openSessionDiff(id, verified) {
    if (transport.kind !== "vscode") return false;
    void ask("sessionDiff", { id, verified: verified ?? null });
    return true;
  },
  setSession(id, repo) {
    defaults = { ...defaults, session: id ?? undefined };
    if (transport.kind === "vscode") void ask("session", { id, repo }).catch(() => {});
  },
  openPanel(view) {
    if (transport.kind !== "vscode") return false;
    void ask("panel", { view });
    return true;
  },
  openFile(path, line) {
    if (transport.kind !== "vscode") return false;
    void ask("open", { path, line });
    return true;
  },
  openSettings() {
    if (transport.kind !== "vscode") return false;
    void ask("settings");
    return true;
  },
  async pickFolder() {
    if (transport.kind === "tauri") {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const r = await open({ directory: true, multiple: false, title: "Pick a repository" });
      return typeof r === "string" ? r : null;
    }
    return null;
  },
  onMessage(fn) {
    hostFns.push(fn);
  },
  copy(text) {
    void navigator.clipboard?.writeText(text).catch(() => {
      if (transport.kind === "vscode") void ask("copy", { text });
    });
  },
};
