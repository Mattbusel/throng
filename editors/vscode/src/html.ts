// Turn the shared UI build's index.html into a webview page: a strict CSP
// (scripts by nonce or from the extension only, no network), asset URLs
// rewritten to webview URIs, and the boot config the UI reads on start.
// No vscode import, so the headless test harness uses the same code.

export interface BootConfig {
  host: "vscode";
  mode: "full" | "compact";
  demo: boolean;
  demoUrl: string;
  /** Replay the recorded chat (demo/session.json.gz) instead of the recorded swarm. */
  demoSession?: boolean;
  demoSessionUrl?: string;
  defaults: Record<string, unknown>;
}

export function buildHtml(index: string, base: string, cspSource: string, nonce: string, config: BootConfig): string {
  const csp = [
    "default-src 'none'",
    `img-src ${cspSource} data: blob:`,
    `style-src ${cspSource} 'unsafe-inline'`,
    `font-src ${cspSource}`,
    `script-src 'nonce-${nonce}' ${cspSource}`,
    `connect-src ${cspSource}`,
  ].join("; ");
  return index
    .replace(/<link rel="icon"[^>]*>/, "")
    .replace(/ crossorigin/g, "")
    .replace(/(src|href)="\.\/(assets\/[^"]+)"/g, (_m, attr: string, p: string) => `${attr}="${base}/${p}"`)
    .replace(/<script /g, `<script nonce="${nonce}" `)
    .replace(
      "<head>",
      `<head>\n    <meta http-equiv="Content-Security-Policy" content="${csp}">\n    <script nonce="${nonce}">window.__THRONG__ = ${JSON.stringify(config).replace(/</g, "\u003c")};</script>`,
    );
}
