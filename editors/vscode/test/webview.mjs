// Load the extension's webviews the way VS Code does (same HTML builder, same
// CSP, the postMessage relay, VS Code theme variables and body classes) in
// headless Edge, and save screenshots. No VS Code window opens.
//
//   node test/webview.mjs [--out ../../docs/shots/vscode]             demo replay
//   node test/webview.mjs --live <throng exe> [--model qwen3.5:9b]    a real swarm through `throng serve`
//
// Fails on any page error or CSP violation.

import { createServer } from "node:http";
import { createRequire } from "node:module";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, statSync } from "node:fs";
import { tmpdir, homedir } from "node:os";
import { extname, join, resolve } from "node:path";
import { load } from "./bundle.mjs";

const arg = (k, d) => {
  const i = process.argv.indexOf(`--${k}`);
  return i > 0 ? process.argv[i + 1] : d;
};
const here = resolve(import.meta.dirname, "..");
const out = resolve(arg("out", join(here, "..", "..", "docs", "shots", "vscode")));
const live = arg("live", "");
const MODEL = arg("model", "qwen3.5:9b");
const MINUTES = Number(arg("minutes", "12"));
mkdirSync(out, { recursive: true });
const m = await load();
const { chromium } = createRequire(join(here, "..", "..", "ui", "package.json"))("playwright-core");

const web = join(here, "webview");
if (!existsSync(join(web, "index.html"))) throw new Error("run `node esbuild.mjs` first (webview/ is missing)");
const index = readFileSync(join(web, "index.html"), "utf8");
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".woff": "font/woff", ".png": "image/png", ".gz": "application/gzip" };

let port = 0;
const pages = new Map();
const srv = createServer((req, res) => {
  const u = new URL(req.url, "http://x");
  if (u.pathname === "/page.html") {
    const base = `http://127.0.0.1:${port}/webview`;
    const html = m.buildHtml(index, base, `http://127.0.0.1:${port}`, "testnonce", {
      host: "vscode",
      mode: u.searchParams.get("mode") === "compact" ? "compact" : "full",
      demo: u.searchParams.get("demo") === "1",
      demoUrl: `${base}/demo/recording.json.gz`,
      demoSession: u.searchParams.get("demoSession") === "1",
      demoSessionUrl: `${base}/demo/session.json.gz`,
      defaults: JSON.parse(u.searchParams.get("defaults") ?? "{}"),
    });
    res.writeHead(200, { "content-type": "text/html" });
    return res.end(html);
  }
  if (u.pathname === "/favicon.ico") {
    res.writeHead(204);
    return res.end();
  }
  const f = join(here, decodeURIComponent(u.pathname));
  if (!f.startsWith(web) || !existsSync(f) || statSync(f).isDirectory()) {
    res.writeHead(404);
    return res.end();
  }
  res.writeHead(200, { "content-type": MIME[extname(f)] ?? "application/octet-stream" });
  res.end(readFileSync(f));
}).listen(0, "127.0.0.1");
await new Promise((r) => srv.once("listening", r));
port = srv.address().port;

// VS Code's Dark Modern / Light Modern values for the variables the UI reads.
const THEMES = {
  dark: { cls: "vscode-dark", vars: { "--vscode-editor-background": "#1f1f1f", "--vscode-editor-foreground": "#cccccc", "--vscode-sideBar-background": "#181818", "--vscode-descriptionForeground": "#9d9d9d", "--vscode-editorWidget-border": "#313131", "--vscode-panel-border": "#2b2b2b", "--vscode-button-background": "#0078d4", "--vscode-button-foreground": "#ffffff", "--vscode-focusBorder": "#0078d4", "--vscode-font-family": "Segoe WPC, Segoe UI, sans-serif" } },
  light: { cls: "vscode-light", vars: { "--vscode-editor-background": "#ffffff", "--vscode-editor-foreground": "#3b3b3b", "--vscode-sideBar-background": "#f8f8f8", "--vscode-descriptionForeground": "#717171", "--vscode-editorWidget-border": "#e5e5e5", "--vscode-panel-border": "#e5e5e5", "--vscode-button-background": "#005fb8", "--vscode-button-foreground": "#ffffff", "--vscode-focusBorder": "#005fb8", "--vscode-font-family": "Segoe WPC, Segoe UI, sans-serif" } },
};

const errors = [];
const browser = await chromium.launch({ channel: "msedge", headless: true });

// ---------- the relay (what extension.ts does), for --live ----------

let server = null;
let client = null;
let repo = "";
if (live) {
  const { makeTally } = await import(new URL("file:///" + join(here, "..", "..", "ui", "e2e", "sandbox.mjs").replace(/\\/g, "/")).href);
  repo = makeTally(join(homedir(), "swarm-sandbox", "vscode", "tally"));
  server = new m.ThrongServer({ exe: live, cwd: repo, env: process.env, dataDir: mkdtempSync(join(tmpdir(), "throng-vsc-")), log: () => {} });
  const info = await server.start();
  console.log(`throng ${info.version} on port ${info.port}`);
  client = new m.ThrongClient(server.base, server.token);
  client.onPush = (raw) => {
    for (const p of pages.keys()) if (!p.isClosed()) p.evaluate((d) => window.postMessage({ type: "push", data: JSON.parse(d) }, "*"), raw).catch(() => {});
  };
  client.connect();
}

async function hostCall(cmd, a) {
  if (!cmd.startsWith("host:")) return client.call(cmd, a);
  switch (cmd.slice(5)) {
    case "start":
      return client.call("start", { ...m.startArgs({ ...a, repo }, { repo, provider: "ollama", model: MODEL, agents: a.agents ?? 8 }), num_ctx: 8192, max_steps: 14, minutes: MINUTES });
    case "apply":
      return (await client.call("apply", { id: a.id ?? null })).applied;
    case "verify":
      return client.call("engine_check", { repo });
    default:
      return true;
  }
}

async function open({ mode, theme = "dark", demo = false, demoSession = false, w, h, defaults = {}, query = "" }) {
  const ctx = await browser.newContext({ viewport: { width: w, height: h }, deviceScaleFactor: 1 });
  const p = await ctx.newPage();
  pages.set(p, true);
  p.on("pageerror", (e) => errors.push(`${mode}: ${e}`));
  p.on("console", (msg) => {
    if (msg.type() === "error" || /Content Security Policy/i.test(msg.text())) errors.push(`${mode}: ${msg.text()}`);
  });
  const t = THEMES[theme];
  await p.exposeFunction("__vscodePost", async (json) => {
    const msg = JSON.parse(json);
    if (msg.type === "ready") return p.evaluate((d) => window.postMessage({ type: "host", action: "defaults", defaults: d }, "*"), { repo, provider: "ollama", model: MODEL, agents: 8, ...defaults });
    if (msg.type !== "call") return;
    let reply;
    try {
      reply = { type: "reply", id: msg.id, ok: (live ? await hostCall(msg.cmd, msg.args ?? {}) : true) ?? null };
    } catch (e) {
      reply = { type: "reply", id: msg.id, error: String(e?.message ?? e) };
    }
    await p.evaluate((r) => window.postMessage(r, "*"), reply).catch(() => {});
  });
  await p.addInitScript(({ cls, vars }) => {
    window.acquireVsCodeApi = () => ({ postMessage: (msg) => window.__vscodePost(JSON.stringify(msg)), getState: () => null, setState: () => {} });
    // VS Code puts its theme variables on <html> and the theme class on <body> before any script runs.
    const apply = () => {
      if (!document.documentElement || !document.body) return;
      for (const [k, v] of Object.entries(vars)) document.documentElement.style.setProperty(k, v);
      document.body.classList.add(cls);
    };
    document.addEventListener("readystatechange", apply);
    document.addEventListener("DOMContentLoaded", apply);
  }, t);
  await p.goto(`http://127.0.0.1:${port}/page.html?mode=${mode}${demo ? "&demo=1" : ""}${demoSession ? "&demoSession=1" : ""}&defaults=${encodeURIComponent(JSON.stringify(defaults))}${query}`);
  return p;
}
const shot = async (p, name) => {
  await p.waitForTimeout(500);
  await p.screenshot({ path: join(out, `${name}.png`) });
  console.log(`shot ${name}`);
};
const view = (p, v) => p.evaluate((v) => window.throng.setView(v), v);

try {
  if (!live) {
    // The sidebar is the chat: replay the recorded chat in it, both themes.
    // Function predicates only: the webview CSP has no 'unsafe-eval', so string predicates fail.
    const has = (k) => !!window.throng?.session?.items.some((i) => i.k === k);
    for (const theme of ["dark", "light"]) {
      const side = await open({ mode: "compact", theme, demo: true, w: 400, h: 900 });
      await side.waitForFunction(has, "changes", { timeout: 120_000, polling: 100 });
      await shot(side, `sidebar-chat-${theme}`);
      await side.waitForFunction(has, "swarm", { timeout: 120_000, polling: 100 });
      await side.waitForTimeout(2500);
      await shot(side, `sidebar-chat-swarm-${theme}`);
      await side.waitForFunction(() => window.throng.session.items.filter((i) => i.k === "end").length >= 2, null, { timeout: 120_000, polling: 100 });
      await shot(side, `sidebar-chat-done-${theme}`);
      await side.context().close();
    }
    // The panel keeps the swarm views: the recorded swarm, both themes.
    for (const theme of ["dark", "light"]) {
      const full = await open({ mode: "full", theme, demo: true, w: 1440, h: 860 });
      await full.waitForTimeout(48_000);
      for (const v of theme === "dark" ? ["field", "stream", "graph", "timeline", "cost", "agents"] : ["field", "graph"]) {
        await view(full, v);
        await shot(full, `panel-${v}-${theme}`);
      }
      await full.context().close();
    }
    const full = await open({ mode: "full", theme: "dark", demo: true, w: 1440, h: 860 });
    await full.waitForFunction(() => window.throng?.store?.result, null, { timeout: 240_000 });
    await view(full, "changes");
    await shot(full, "panel-changes-dark");
  } else if (process.argv.includes("--no-model")) {
    // The relay against a real server without spending GPU time: boot both
    // layouts, then run "Verify the workspace" from the command bar.
    const side = await open({ mode: "compact", w: 360, h: 860 });
    const full = await open({ mode: "full", w: 1440, h: 860 });
    await full.waitForFunction(() => window.throng?.store?.env, null, { timeout: 30_000 });
    await shot(side, "live-sidebar-idle");
    await shot(full, "live-panel-idle");
    await full.keyboard.press("Control+K");
    await full.keyboard.type("verify");
    await full.keyboard.press("Enter");
    await full.waitForFunction(() => /passed, \d+ failed/.test(document.querySelector("#toast")?.textContent ?? ""), null, { timeout: 180_000 });
    const toast = await full.evaluate(() => document.querySelector("#toast").textContent);
    console.log(`verify through the relay: ${toast}`);
    await shot(full, "live-panel-verify");
    await view(full, "resources");
    await shot(full, "live-panel-resources");
  } else {
    // A real swarm, started from the sidebar's composer like a user would.
    const side = await open({ mode: "compact", w: 360, h: 860 });
    const full = await open({ mode: "full", w: 1440, h: 860 });
    await side.waitForTimeout(2500);
    await shot(side, "live-sidebar-idle");
    await side.click('.modes button[data-m="fix"]');
    await side.fill(".cm-in textarea", "Make every test in tests/ pass by fixing the bugs in src/. Do not change the tests.");
    await side.press(".cm-in textarea", "Enter");
    await side.waitForFunction(() => window.throng.store.agents.size > 0, null, { timeout: 120_000 });
    console.log("swarm started from the sidebar");
    const t0 = Date.now();
    let n = 0;
    while (Date.now() - t0 < (MINUTES + 2) * 60_000) {
      await side.waitForTimeout(5000);
      const st = await full.evaluate(() => ({ status: window.throng.store.run?.status, c: window.throng.store.counts(), result: !!window.throng.store.result }));
      console.log(`  ${Math.round((Date.now() - t0) / 1000)}s ${st.status} ${JSON.stringify(st.c)}`);
      if (n === 0 && Date.now() - t0 > 90_000) {
        n++;
        await shot(side, "live-sidebar-running");
        for (const v of ["field", "stream", "graph"]) {
          await view(full, v);
          await shot(full, `live-panel-${v}`);
        }
      }
      if (st.result) break;
    }
    await side.waitForTimeout(2000);
    await shot(side, "live-sidebar-done");
    await view(full, "changes");
    await shot(full, "live-panel-changes");
    await view(full, "agents");
    await shot(full, "live-panel-agents");
  }
} finally {
  await browser.close();
  client?.close();
  server?.stop();
  srv.close();
}
const uniq = [...new Set(errors)];
console.log(uniq.length ? `errors:\n${uniq.join("\n")}` : "errors: none");
process.exit(uniq.length ? 1 : 0);
