// Frames of the Swarm Field in demo mode for the Marketplace GIF (headless).
//   node e2e/gif.mjs <framesDir> [frames=60] [speed=6] [view=field]
// Then assemble with e2e/gif.py.

import { chromium } from "playwright-core";
import { createServer } from "node:http";
import { readFileSync, existsSync, statSync, mkdirSync } from "node:fs";
import { extname, join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? "frames");
const N = Number(process.argv[3] ?? 60);
const speed = Number(process.argv[4] ?? 6);
const view = process.argv[5] ?? "field";
mkdirSync(out, { recursive: true });
const dist = resolve(import.meta.dirname, "..", "dist");
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".gz": "application/gzip" };
const srv = createServer((req, res) => {
  const p = decodeURIComponent(new URL(req.url, "http://x").pathname);
  let f = join(dist, p === "/" ? "index.html" : p);
  if (!existsSync(f) || statSync(f).isDirectory()) f = join(dist, "index.html");
  res.writeHead(200, { "content-type": MIME[extname(f)] ?? "application/octet-stream" });
  res.end(readFileSync(f));
}).listen(0, "127.0.0.1");
await new Promise((r) => srv.once("listening", r));
const b = await chromium.launch({ channel: "msedge", headless: true });
const ctx = await b.newContext({ viewport: { width: 1280, height: 760 }, deviceScaleFactor: 1, colorScheme: "dark" });
const p = await ctx.newPage();
await p.goto(`http://127.0.0.1:${srv.address().port}/?demo&speed=${speed}`);
await p.evaluate((v) => {
  window.throng.setView(v);
  window.throng.setInsp(false);
}, view);
await p.waitForTimeout(Number(process.env.WAIT ?? 9000));
for (let i = 0; i < N; i++) {
  await p.screenshot({ path: join(out, `f${String(i).padStart(3, "0")}.png`) });
  await p.waitForTimeout(70);
}
await b.close();
srv.close();
console.log(`${N} frames in ${out}`);
