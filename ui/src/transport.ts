// One command and one event stream. Inside the desktop app they ride Tauri IPC;
// in a browser tab (`throng serve`) they ride HTTP + WebSocket with a token.

import type { Push } from "./types";

type Listener = (p: Push) => void;

interface Transport {
  call<T = unknown>(cmd: string, args?: unknown): Promise<T>;
  listen(fn: Listener): void;
  pickFolder(): Promise<string | null>;
  readonly desktop: boolean;
}

const isTauri = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function tauriTransport(): Transport {
  const listeners: Listener[] = [];
  let hooked = false;
  return {
    desktop: true,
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
    async pickFolder() {
      const { open } = await import("@tauri-apps/plugin-dialog");
      const r = await open({ directory: true, multiple: false, title: "Pick a repository" });
      return typeof r === "string" ? r : null;
    },
  };
}

function bridgeTransport(): Transport {
  const token = new URLSearchParams(location.search).get("token") ?? "";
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
    desktop: false,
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
    async pickFolder() {
      return null;
    },
  };
}

export const transport: Transport = isTauri ? tauriTransport() : bridgeTransport();
