// Frames of the chat demo (the recorded chat, replayed) for the Marketplace GIF.
// Headless Edge.
//   node e2e/chat-gif.mjs <framesDir> [speed=1.6] [width=1280] [height=760] [layout=full|compact]
// Then assemble with: python e2e/gif.py <framesDir> <out.gif> <width> <fps>

import { chromium } from "playwright-core";
import { createServer } from "node:http";
import { readFileSync, existsSync, statSync, mkdirSync } from "node:fs";
import { extname, join, resolve } from "node:path";

const out = resolve(process.argv[2] ?? "frames");
const speed = Number(process.argv[3] ?? 1.6);
const W = Number(process.argv[4] ?? 1280);
const H = Number(process.argv[5] ?? 760);
const layout = process.argv[6] ?? "full";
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
const ctx = await b.newContext({ viewport: { width: W, height: H }, deviceScaleFactor: 1, colorScheme: "dark" });
const p = await ctx.newPage();
const q = layout === "compact" ? `?demo&mode=compact&speed=${speed}` : `?demo=session&speed=${speed}`;
await p.goto(`http://127.0.0.1:${srv.address().port}/${q}`);
await p.evaluate(() => localStorage.clear());
await p.waitForFunction(() => window.throng?.session?.items.length > 0, null, { timeout: 30_000, polling: 50 });
let i = 0;
const done = () => p.evaluate(() => window.throng.session.items.filter((x) => x.k === "end").length >= 2);
let tail = 0;
while (i < 400) {
  await p.screenshot({ path: join(out, `f${String(i++).padStart(3, "0")}.png`) });
  await p.waitForTimeout(90);
  if (await done()) tail++;
  if (tail > 14) break;
}
await b.close();
srv.close();
console.log(`${i} frames in ${out}`);
