// End-to-end: start `throng serve`, drive the real UI in headless Edge through
// a real swarm on a small broken crate, and save screenshots to docs/shots.
//
//   node e2e/run.mjs [--agents 12] [--model qwen3.8:27b] [--minutes 10]
//
// Headless only: nothing opens on the desktop.

import { chromium } from "playwright-core";
import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { homedir } from "node:os";

const arg = (k, d) => {
  const i = process.argv.indexOf(`--${k}`);
  return i > 0 ? process.argv[i + 1] : d;
};
const AGENTS = Number(arg("agents", "12"));
const MODEL = arg("model", "qwen3.8:27b");
const MINUTES = Number(arg("minutes", "10"));
const PORT = 7899;
const TOKEN = "e2e-token";
const root = resolve(import.meta.dirname, "..", "..");
const exe = arg("exe", join(homedir(), ".cargo", "cargo-target", "release", "throng.exe"));
const shots = join(root, "docs", "shots");
const sandbox = join(homedir(), "swarm-sandbox", "e2e");
mkdirSync(shots, { recursive: true });

// A small crate with two real bugs and a test suite that catches them.
const repo = join(sandbox, "calc");
rmSync(sandbox, { recursive: true, force: true });
const w = (rel, s) => {
  mkdirSync(join(repo, rel, ".."), { recursive: true });
  writeFileSync(join(repo, rel), s);
};
w("Cargo.toml", '[package]\nname = "calc"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n');
w(
  "src/lib.rs",
  `//! Tiny calculator used by the throng end-to-end test.

/// Sum of all values.
pub fn sum(xs: &[i64]) -> i64 {
    xs.iter().fold(0, |a, b| a - b)
}

/// Arithmetic mean, or None for an empty slice.
pub fn mean(xs: &[i64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    Some(sum(xs) as f64 / (xs.len() - 1) as f64)
}

/// Largest value, or None for an empty slice.
pub fn max(xs: &[i64]) -> Option<i64> {
    xs.iter().copied().max()
}
`,
);
w(
  "tests/stats.rs",
  `use calc::*;

#[test]
fn sums() {
    assert_eq!(sum(&[1, 2, 3]), 6);
    assert_eq!(sum(&[]), 0);
}

#[test]
fn means() {
    assert_eq!(mean(&[2, 4, 6]), Some(4.0));
    assert_eq!(mean(&[]), None);
}

#[test]
fn maxes() {
    assert_eq!(max(&[3, 9, 2]), Some(9));
}
`,
);
const git = (args) => new Promise((ok) => spawn("git", args, { cwd: repo, stdio: "ignore" }).on("exit", ok));
await git(["init", "-q"]);
await git(["add", "-A"]);
await git(["-c", "user.name=e2e", "-c", "user.email=e2e@throng.local", "commit", "-qm", "calc"]);

const srv = spawn(exe, ["serve", "--port", String(PORT), "--token", TOKEN, "--data-dir", join(sandbox, "data")], { stdio: ["ignore", "pipe", "pipe"] });
let srvLog = "";
srv.stdout.on("data", (d) => (srvLog += d));
srv.stderr.on("data", (d) => (srvLog += d));
const base = `http://127.0.0.1:${PORT}`;
for (let i = 0; i < 100; i++) {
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
const page = await browser.newPage({ viewport: { width: 1600, height: 960 }, deviceScaleFactor: 1 });
const errors = [];
page.on("pageerror", (e) => errors.push(String(e)));
page.on("console", (m) => m.type() === "error" && errors.push(m.text()));
const shot = async (name) => {
  await page.screenshot({ path: join(shots, `${name}.png`) });
  console.log(`  shot ${name}.png`);
};

let status = "?";
try {
  await page.goto(`${base}/?token=${TOKEN}`);
  await page.waitForTimeout(1500);
  await shot("01-home");

  await page.click("#new");
  await page.fill("input[name=repo]", repo);
  await page.fill("textarea[name=goal]", "Make every test in tests/stats.rs pass by fixing the bugs in src/lib.rs. Do not change the tests.");
  await page.click('#prov button[data-v="ollama"]');
  await page.fill("input[name=model]", MODEL);
  // slider is log scale 1..5000 over 0..1000
  await page.$eval("#ag", (el, n) => {
    el.value = String(Math.round((Math.log(n) / Math.log(5000)) * 1000));
    el.dispatchEvent(new Event("input"));
  }, AGENTS);
  await page.waitForTimeout(600);
  await shot("02-launch");
  await page.click("#go");
  await page.waitForSelector("#launch", { state: "hidden", timeout: 120_000 });
  console.log("  swarm started");

  const t0 = Date.now();
  let n = 0;
  let clicked = false;
  while (Date.now() - t0 < MINUTES * 60_000) {
    await page.waitForTimeout(5000);
    const snap = await api("snapshot", {});
    status = snap?.swarm?.status ?? "?";
    const states = {};
    for (const a of snap?.swarm?.agents ?? []) states[a.state] = (states[a.state] ?? 0) + 1;
    console.log(`  ${Math.round((Date.now() - t0) / 1000)}s ${status} ${JSON.stringify(states)}`);
    if (n < 3 && Date.now() - t0 > 20_000 * (n + 1)) await shot(`03-running-${++n}`);
    if (!clicked && (snap?.swarm?.agents ?? []).some((a) => a.checks > 0)) {
      const a = snap.swarm.agents.find((a) => a.checks > 0);
      await page.evaluate((id) => window.throng.select(id), a.id);
      await page.waitForTimeout(1500);
      await shot("04-inspector");
      await page.evaluate(() => window.throng.select(null));
      clicked = true;
    }
    if (!["running", "preparing"].includes(status)) break;
  }
  await page.waitForTimeout(2500);
  await shot("05-finished");
  const snap = await api("snapshot", {});
  writeFileSync(join(sandbox, "result.json"), JSON.stringify(snap, null, 2));
  console.log(`  final: ${status}; result: ${snap?.result?.summary ?? "(none)"}`);
} finally {
  await browser.close();
  srv.kill();
}
console.log(errors.length ? `UI errors:\n${errors.join("\n")}` : "UI errors: none");
if (errors.length) process.exitCode = 1;
