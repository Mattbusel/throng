// Screenshots of every view from the built UI (ui/dist) in demo mode, which
// replays a recorded real swarm. Headless Edge; nothing opens on the desktop.
//
//   npm run build && node e2e/shots.mjs [outdir]
//
// Also usable against a live bridge: URL=http://127.0.0.1:7899/?token=x node e2e/shots.mjs out

import { chromium } from "playwright-core";
import { createServer } from "node:http";
import { readFileSync, mkdirSync, existsSync, statSync } from "node:fs";
import { extname, join, resolve } from "node:path";

const root = resolve(import.meta.dirname, "..");
const out = resolve(process.argv[2] ?? join(root, "..", "docs", "shots", "ui"));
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
async function page(url, w = 1600, h = 960, scheme = "dark") {
  const ctx = await browser.newContext({ viewport: { width: w, height: h }, deviceScaleFactor: 1, colorScheme: scheme });
  const p = await ctx.newPage();
  p.on("pageerror", (e) => errors.push(String(e)));
  p.on("console", (m) => m.type() === "error" && errors.push(m.text()));
  await p.goto(url);
  return p;
}
const shot = async (p, name) => {
  await p.waitForTimeout(450);
  await p.screenshot({ path: join(out, `${name}.png`) });
  console.log(`shot ${name}`);
};
const view = (p, v) => p.evaluate((v) => window.throng.setView(v), v);

try {
  // 1. mid-run, dark: replay at 4x and catch the swarm while agents work
  let p = await page(`${base}?demo&speed=4`);
  await p.evaluate(() => localStorage.clear());
  await p.waitForTimeout(46_000);
  for (const v of ["field", "stream", "graph", "timeline", "resources", "cost", "agents"]) {
    await view(p, v);
    await shot(p, `run-${v}`);
  }
  await view(p, "field");
  const busy = await p.evaluate(() => {
    const s = window.throng.store;
    const a = s.list().find((a) => a.checks.length && ["thinking", "tool", "checking"].includes(a.state)) ?? s.list()[0];
    return a?.id;
  });
  if (busy) {
    await p.evaluate((id) => window.throng.select(id), busy);
    await shot(p, "run-inspector-agent");
    await view(p, "graph");
    await shot(p, "run-graph-focus");
    await p.evaluate(() => window.throng.select(null));
  }
  await p.keyboard.press("Control+K");
  await shot(p, "run-command-bar");
  await p.keyboard.press("Escape");
  await p.context().close();

  // 2. finished, dark: replay fast, then review the change
  p = await page(`${base}?demo&speed=60`);
  await p.waitForFunction(() => window.throng?.store?.result, null, { timeout: 60_000 });
  await p.waitForTimeout(1500);
  await view(p, "field");
  await shot(p, "done-field");
  await view(p, "changes");
  await shot(p, "done-changes-split");
  await p.click('#clay button[data-l="unified"]');
  await shot(p, "done-changes-unified");
  await p.click('#clay button[data-l="split"]');
  for (const v of ["graph", "agents", "cost", "timeline", "knowledge"]) {
    await view(p, v);
    await shot(p, `done-${v}`);
  }
  await p.context().close();

  // 3. light theme
  p = await page(`${base}?demo&speed=5`, 1600, 960, "light");
  await p.waitForTimeout(40_000);
  for (const v of ["field", "stream", "graph", "cost"]) {
    await view(p, v);
    await shot(p, `light-${v}`);
  }
  await p.context().close();
  p = await page(`${base}?demo&speed=60`, 1600, 960, "light");
  await p.waitForFunction(() => window.throng?.store?.result, null, { timeout: 60_000 });
  await p.waitForTimeout(1200);
  await view(p, "changes");
  await shot(p, "light-changes");
  await p.context().close();

  // 4. idle welcome (no demo, no server): the empty state with the composer
  p = await page(`${base}?demo&speed=0.0001`);
  await p.waitForTimeout(1500);
  await view(p, "field");
  await shot(p, "idle-welcome");
  await p.context().close();

  // 5. compact sidebar layout
  p = await page(`${base}?demo&mode=compact&layout=swarm&speed=4`, 380, 900);
  await p.waitForTimeout(40_000);
  await shot(p, "compact-running");
  await p.context().close();
  p = await page(`${base}?demo&mode=compact&layout=swarm&speed=60`, 380, 900);
  await p.waitForFunction(() => window.throng?.store?.result, null, { timeout: 60_000 });
  await p.waitForTimeout(1200);
  await shot(p, "compact-done");
  await p.context().close();
} finally {
  await browser.close();
  srv.close();
}
console.log(errors.length ? `errors:\n${[...new Set(errors)].join("\n")}` : "errors: none");
if (errors.length) process.exitCode = 1;
