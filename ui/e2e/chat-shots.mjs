// Screenshots of the chat from the recorded chat demo (public/demo/session.json.gz),
// sidebar and full layout, dark and light. Headless Edge; nothing opens on the desktop.
//
//   npm run build && node e2e/chat-shots.mjs [outdir]

import { chromium } from "playwright-core";
import { createServer } from "node:http";
import { readFileSync, mkdirSync, existsSync, statSync } from "node:fs";
import { extname, join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const out = resolve(process.argv[2] ?? join(root, "..", "docs", "shots", "chat"));
mkdirSync(out, { recursive: true });
const dist = join(root, "dist");
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".woff": "font/woff", ".png": "image/png", ".gz": "application/gzip", ".svg": "image/svg+xml", ".json": "application/json" };
const srv = createServer((req, res) => {
  const p = decodeURIComponent(new URL(req.url, "http://x").pathname);
  let f = join(dist, p === "/" ? "index.html" : p);
  if (!f.startsWith(dist) || !existsSync(f) || statSync(f).isDirectory()) f = join(dist, "index.html");
  res.writeHead(200, { "content-type": MIME[extname(f)] ?? "application/octet-stream" });
  res.end(readFileSync(f));
}).listen(0, "127.0.0.1");
await new Promise((r) => srv.once("listening", r));
const base = `http://127.0.0.1:${srv.address().port}/`;

const browser = await chromium.launch({ channel: "msedge", headless: true });
const errors = [];
async function page(url, w, h, scheme = "dark") {
  const ctx = await browser.newContext({ viewport: { width: w, height: h }, deviceScaleFactor: 1, colorScheme: scheme });
  const p = await ctx.newPage();
  p.on("pageerror", (e) => errors.push(String(e)));
  p.on("console", (m) => m.type() === "error" && errors.push(m.text()));
  await p.goto(url);
  await p.evaluate(() => localStorage.clear());
  return p;
}
const shot = async (p, name) => {
  await p.waitForTimeout(350);
  await p.screenshot({ path: join(out, `${name}.png`) });
  console.log(`shot ${name}`);
};
/** Wait until the chat holds an item matching `pred` (run in the page). */
const until = (p, pred, timeout = 90_000) => p.waitForFunction(pred, null, { timeout, polling: 100 });
const has = (k, extra = "true") => `(() => { const s = window.throng?.session; return !!s && s.items.some((i) => i.k === "${k}" && (${extra})); })()`;

async function run(prefix, url, w, h, scheme) {
  const p = await page(url, w, h, scheme);
  await until(p, `(() => window.throng?.session?.items.filter((i) => i.k === "tool" && i.diff).length >= 2)()`);
  await shot(p, `${prefix}-working`);
  await until(p, has("changes"));
  await p.waitForTimeout(600);
  await shot(p, `${prefix}-verified`);
  await until(p, has("ask"));
  await shot(p, `${prefix}-question`);
  await until(p, has("swarm"));
  await p.waitForTimeout(2600);
  await shot(p, `${prefix}-swarm`);
  await until(p, `(() => window.throng.session.items.filter((i) => i.k === "end").length >= 2)()`);
  await p.waitForTimeout(900);
  await shot(p, `${prefix}-done`);
  return p;
}

try {
  let p = await run("sidebar", `${base}?demo&mode=compact&speed=1.4`, 400, 900, "dark");
  await p.context().close();
  p = await run("chat", `${base}?demo=session&speed=1.4`, 1600, 960, "dark");
  // The swarm views after the lead's swarm: the same Field, Graph and Changes as any swarm.
  for (const v of ["field", "graph", "changes"]) {
    await p.evaluate((v) => window.throng.setView(v), v);
    await shot(p, `chat-swarm-${v}`);
  }
  await p.evaluate(() => window.throng.setView("chat"));
  // Slash commands and the session list.
  await p.click(".chat textarea");
  await p.keyboard.type("/");
  await shot(p, "chat-slash");
  await p.keyboard.press("Escape");
  await p.fill(".chat textarea", "");
  await p.context().close();
  p = await run("light", `${base}?demo=session&speed=2`, 1600, 960, "light");
  await p.context().close();
} finally {
  await browser.close();
  srv.close();
}
console.log(errors.length ? `errors:\n${[...new Set(errors)].join("\n")}` : "errors: none");
if (errors.length) process.exitCode = 1;
