// End-to-end: start `throng serve`, drive the real UI in headless Edge through
// a real swarm on the tally sandbox crate (four bugs in three files), and save
// screenshots of every view.
//
//   node e2e/run.mjs --exe <throng.exe> [--agents 8] [--model qwen3.5:9b] [--minutes 10] [--out dir]
//
// Headless only: nothing opens on the desktop.

import { chromium } from "playwright-core";
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir } from "node:os";
import { makeTally } from "./sandbox.mjs";

const arg = (k, d) => {
  const i = process.argv.indexOf(`--${k}`);
  return i > 0 ? process.argv[i + 1] : d;
};
const AGENTS = Number(arg("agents", "8"));
const MODEL = arg("model", "qwen3.5:9b");
const MINUTES = Number(arg("minutes", "10"));
const PORT = Number(arg("port", "7899"));
const TOKEN = "e2e-token";
const root = resolve(import.meta.dirname, "..", "..");
const exe = arg("exe", "throng");
const shots = resolve(arg("out", join(root, "docs", "shots", "ui", "live")));
const sandbox = join(homedir(), "swarm-sandbox", "e2e");
mkdirSync(shots, { recursive: true });
const repo = makeTally(join(sandbox, "tally"));

const srv = spawn(exe, ["serve", "--port", String(PORT), "--token", TOKEN, "--data-dir", join(sandbox, "data")], { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
let srvLog = "";
srv.stdout.on("data", (d) => (srvLog += d));
srv.stderr.on("data", (d) => (srvLog += d));
const base = `http://127.0.0.1:${PORT}`;
for (let i = 0; i < 200; i++) {
  try {
    await fetch(base);
    break;
  } catch {
    await new Promise((r) => setTimeout(r, 100));
  }
}
const api = async (cmd, args) => {
  const r = await fetch(`${base}/api/${cmd}`, { method: "POST", headers: { "content-type": "application/json", "x-throng-token": TOKEN }, body: JSON.stringify(args ?? null) });
  const j = await r.json();
  if (j.error) throw new Error(`${cmd}: ${j.error}`);
  return j.ok;
};

const browser = await chromium.launch({ channel: "msedge", headless: true });
const ctx = await browser.newContext({ viewport: { width: 1600, height: 960 }, deviceScaleFactor: 1, colorScheme: "dark" });
const page = await ctx.newPage();
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
page.on("console", (m) => m.type() === "error" && errors.push(m.text()));
const shot = async (name) => {
  await page.waitForTimeout(400);
  await page.screenshot({ path: join(shots, `${name}.png`) });
  console.log(`  shot ${name}.png`);
};
const view = (v) => page.evaluate((v) => window.throng.setView(v), v);

let status = "?";
try {
  // What a returning user has: the repository and model they used last.
  await page.addInitScript(({ repo, model, agents }) => {
    if (!localStorage.getItem("throng.compose")) localStorage.setItem("throng.compose", JSON.stringify({ repo, provider: "ollama", model, agents }));
  }, { repo, model: MODEL, agents: AGENTS });
  await page.goto(`${base}/?token=${TOKEN}`);
  await page.waitForTimeout(1500);
  await shot("01-idle");
  await page.click('.modes button[data-m="fix"]');
  await page.fill(".cm-in textarea", "Make every test in tests/ pass by fixing the bugs in src/. Do not change the tests.");
  await shot("02-goal");
  await page.press(".cm-in textarea", "Enter");
  await page.waitForFunction(() => window.throng.store.agents.size > 0, null, { timeout: 120_000 });
  console.log("  swarm started");

  const t0 = Date.now();
  let n = 0;
  while (Date.now() - t0 < MINUTES * 60_000) {
    await page.waitForTimeout(5000);
    const snap = await api("snapshot", {});
    status = snap?.swarm?.status ?? "?";
    const states = {};
    for (const a of snap?.swarm?.agents ?? []) states[a.state] = (states[a.state] ?? 0) + 1;
    console.log(`  ${Math.round((Date.now() - t0) / 1000)}s ${status} ${JSON.stringify(states)}`);
    if (n === 0 && Date.now() - t0 > 60_000) {
      n++;
      for (const v of ["field", "stream", "graph", "timeline", "resources", "cost", "agents"]) {
        await view(v);
        await shot(`03-running-${v}`);
      }
      await view("field");
    }
    if (!["running", "preparing"].includes(status) && snap?.result) break;
  }
  await page.waitForFunction(() => window.throng.store.result, null, { timeout: 30_000 }).catch(() => {});
  await view("field");
  await shot("04-done-field");
  await view("changes");
  await shot("05-done-changes");
  await view("agents");
  await shot("06-done-agents");
  const snap = await api("snapshot", {});
  writeFileSync(join(sandbox, "result.json"), JSON.stringify(snap, null, 2));
  console.log(`  final: ${status}; result: ${snap?.result?.summary ?? "(none)"}`);
} finally {
  await browser.close();
  srv.kill();
}
console.log(errors.length ? `UI errors:\n${errors.join("\n")}` : "UI errors: none");
if (errors.length) process.exitCode = 1;
