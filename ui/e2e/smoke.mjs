// Quick headless check of the built UI in demo mode: node e2e/smoke.mjs dist <outdir> [waitMs] [speed] [views]
import { chromium } from "playwright-core";
import { createServer } from "node:http";
import { readFileSync, existsSync, statSync } from "node:fs";
import { extname, join } from "node:path";
const dist = process.argv[2], out = process.argv[3];
const MIME = { ".html": "text/html", ".js": "text/javascript", ".css": "text/css", ".woff2": "font/woff2", ".gz": "application/gzip" };
const srv = createServer((req, res) => { const p = decodeURIComponent(new URL(req.url, "http://x").pathname); let f = join(dist, p === "/" ? "index.html" : p); if (!existsSync(f) || statSync(f).isDirectory()) f = join(dist, "index.html"); res.writeHead(200, { "content-type": MIME[extname(f)] ?? "application/octet-stream" }); res.end(readFileSync(f)); }).listen(0, "127.0.0.1");
await new Promise((r) => srv.once("listening", r));
const b = await chromium.launch({ channel: "msedge", headless: true });
const p = await b.newPage({ viewport: { width: 1600, height: 960 } });
const errs = []; p.on("pageerror", (e) => errs.push(String(e))); p.on("console", (m) => m.type() === "error" && errs.push(m.text()));
await p.goto(`http://127.0.0.1:${srv.address().port}/?demo&speed=${process.argv[5] ?? 10}`);
await p.waitForTimeout(Number(process.argv[4] ?? 15000));
for (const v of (process.argv[6] ?? "field").split(",")) { await p.evaluate((v) => window.throng.setView(v), v); await p.waitForTimeout(500); await p.screenshot({ path: `${out}/smoke-${v}.png` }); }
console.log(JSON.stringify(await p.evaluate(() => ({ agents: window.throng.store.agents.size, stream: window.throng.store.stream.length, run: window.throng.store.run?.status }))));
console.log(errs.join("\n") || "no errors");
await b.close(); srv.close();
