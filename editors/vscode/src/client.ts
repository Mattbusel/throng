// Talk to a running `throng serve`: commands over HTTP, the event stream over
// one WebSocket. Pushes fan out to every webview through `onPush`.

import WebSocket from "ws";

export class ThrongClient {
  private ws: WebSocket | null = null;
  private closed = false;
  private retry = 400;
  onPush: (raw: string) => void = () => {};
  onState: (connected: boolean) => void = () => {};

  constructor(
    private base: string,
    private token: string,
  ) {}

  async call<T = unknown>(cmd: string, args?: unknown): Promise<T> {
    const r = await fetch(`${this.base}/api/${encodeURIComponent(cmd)}`, {
      method: "POST",
      headers: { "content-type": "application/json", "x-throng-token": this.token },
      body: JSON.stringify(args ?? null),
    });
    const j = (await r.json().catch(() => ({ error: `HTTP ${r.status}` }))) as { ok?: T; error?: string };
    if (!r.ok || j.error !== undefined) throw new Error(j.error ?? `HTTP ${r.status}`);
    return j.ok as T;
  }

  connect() {
    if (this.closed) return;
    const ws = new WebSocket(`${this.base.replace(/^http/, "ws")}/ws?token=${encodeURIComponent(this.token)}`);
    this.ws = ws;
    ws.on("open", () => {
      this.retry = 400;
      this.onState(true);
    });
    ws.on("message", (d) => this.onPush(d.toString()));
    ws.on("close", () => {
      this.onState(false);
      if (this.closed) return;
      setTimeout(() => this.connect(), this.retry);
      this.retry = Math.min(5000, this.retry * 2);
    });
    ws.on("error", () => {
      /* close follows and reconnects */
    });
  }

  close() {
    this.closed = true;
    this.ws?.close();
  }
}
