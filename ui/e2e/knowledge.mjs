// Screenshot the Knowledge tab for a repo throng has worked on (headless).
//   node e2e/knowledge.mjs <repo>
import { chromium } from "playwright-core";
import { spawn } from "node:child_process";
import { join, resolve } from "node:path";
import { homedir } from "node:os";

const repo = process.argv[2];
if (!repo) throw new Error("usage: node e2e/knowledge.mjs <repo>");
const exe = join(homedir(), ".cargo", "cargo-target", "release", "throng.exe");
const PORT = 7898;
const TOKEN = "k-token";
const shots = join(resolve(import.meta.dirname, "..", ".."), "docs", "shots");
const srv = spawn(exe, ["serve", "--port", String(PORT), "--token", TOKEN], { stdio: "ignore" });
const base = `http://127.0.0.1:${PORT}`;
for (let i = 0; i < 100; i++) {
  try {
    await fetch(base);
    break;
  } catch {
    await new Promise((r) => setTimeout(r, 100));
  }
}
const browser = await chromium.launch({ channel: "msedge", headless: true });
const page = await browser.newPage({ viewport: { width: 1600, height: 960 } });
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
try {
  await page.goto(`${base}/?token=${TOKEN}`);
  await page.waitForTimeout(1200);
  await page.evaluate((r) => window.throng.showKnowledge(r), repo);
  await page.waitForTimeout(1500);
  await page.screenshot({ path: join(shots, "06-knowledge.png") });
  console.log("shot 06-knowledge.png");
} finally {
  await browser.close();
  srv.kill();
}
console.log(errors.length ? `UI errors:\n${errors.join("\n")}` : "UI errors: none");
