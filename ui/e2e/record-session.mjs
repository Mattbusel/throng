// Record a chat with the lead agent for the chat demo (demo/session.json.gz).
// Runs `throng serve` on a tiny Rust crate with real bugs, sends the turns,
// answers the lead's questions, and keeps every `session` push with its time.
// Headless: no window, no browser.
//
//   node e2e/record-session.mjs --exe <throng> --model ollama/qwen3.5:9b      a local model
//   node e2e/record-session.mjs --exe <throng> --script e2e/session-script.json
//
// --script serves scripted replies from a local OpenAI-compatible endpoint, so
// the session, tools, diffs, engine checks and swarm are real and only the
// model's words are canned (for machines where a local model cannot run).
// Long idle gaps (cold builds) are shortened to --max-gap ms. Paths are
// rewritten to ~/code/tally.

import { spawn, execFileSync } from "node:child_process";
import { createServer } from "node:http";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { gzipSync } from "node:zlib";

const arg = (k, d) => {
  const i = process.argv.indexOf(`--${k}`);
  return i > 0 ? process.argv[i + 1] : d;
};
const here = resolve(import.meta.dirname, "..");
const exe = arg("exe");
if (!exe) throw new Error("--exe <path to throng> is required");
const scriptPath = arg("script", "");
const script = scriptPath ? JSON.parse(readFileSync(scriptPath, "utf8")) : null;
const MODEL = arg("model", script ? "openai/scripted-demo" : "ollama/qwen3.5:9b");
const MODE = arg("mode", "ask");
const OUT = resolve(arg("out", join(here, "public", "demo", "session.json.gz")));
const MAX_GAP = Number(arg("max-gap", "2500"));
const TURNS = script?.turns ?? ["The stats tests fail. Fix the bugs in src/ without touching the tests.", "Add percentile(xs, p) with linear interpolation and tests. Use a swarm of 3 agents and keep the version the tests pass."];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// ---------- the crate ----------

const root = mkdtempSync(join(tmpdir(), "throng-rec-"));
const repo = join(root, "tally");
const files = {
  "Cargo.toml": '[package]\nname = "tally"\nversion = "0.1.0"\nedition = "2021"\n\n[dependencies]\n',
  ".gitignore": "/target\n",
  "src/lib.rs": `//! Small statistics helpers for the tally CLI.

/// Arithmetic mean. None for an empty slice.
pub fn mean(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    Some(xs.iter().sum::<f64>() / (xs.len() - 1) as f64)
}

/// Median: the middle value, or the mean of the two middle values.
pub fn median(xs: &[f64]) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let v = xs.to_vec();
    let n = v.len();
    Some(if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 })
}

/// Split one CSV line into trimmed fields.
pub fn parse_line(line: &str) -> Vec<String> {
    let fields: Vec<&str> = line.split(',').collect();
    fields[..fields.len().saturating_sub(1)].iter().map(|f| f.trim().to_string()).collect()
}
`,
  "src/main.rs": `use std::io::Read;

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let xs: Vec<f64> = input.lines().flat_map(tally::parse_line).filter_map(|f| f.parse().ok()).collect();
    println!("mean {:?} median {:?}", tally::mean(&xs), tally::median(&xs));
}
`,
  "tests/stats.rs": `use tally::{mean, median, parse_line};

#[test]
fn mean_of_four() {
    assert_eq!(mean(&[1.0, 2.0, 3.0, 4.0]), Some(2.5));
}

#[test]
fn mean_of_nothing() {
    assert_eq!(mean(&[]), None);
}

#[test]
fn median_sorts_first() {
    assert_eq!(median(&[3.0, 1.0, 2.0]), Some(2.0));
}

#[test]
fn median_of_even_count() {
    assert_eq!(median(&[4.0, 1.0, 3.0, 2.0]), Some(2.5));
}

#[test]
fn parse_keeps_every_field() {
    assert_eq!(parse_line("a, b ,c"), vec!["a", "b", "c"]);
}
`,
  "README.md": "# tally\n\nMean and median of numbers on stdin.\n",
};
for (const [p, c] of Object.entries(files)) {
  mkdirSync(dirname(join(repo, p)), { recursive: true });
  writeFileSync(join(repo, p), c);
}
try {
  const git = (...a) => execFileSync("git", a, { cwd: repo, stdio: "ignore" });
  git("init", "-q");
  git("-c", "user.email=demo@example.com", "-c", "user.name=demo", "add", "-A");
  git("-c", "user.email=demo@example.com", "-c", "user.name=demo", "commit", "-qm", "tally");
} catch {
  /* git is optional */
}

// ---------- scripted replies over an OpenAI-compatible endpoint ----------

let fake = null;
if (script) {
  const queues = script.scripts.map((s) => ({ match: s.match, replies: [...s.replies] }));
  let seq = 0;
  fake = createServer((req, res) => {
    let body = "";
    req.on("data", (d) => (body += d));
    req.on("end", async () => {
      if (!req.url.endsWith("/chat/completions")) {
        res.writeHead(200, { "content-type": "application/json" });
        return res.end(JSON.stringify({ data: [{ id: "scripted-demo" }] }));
      }
      const j = JSON.parse(body);
      const system = j.messages?.[0]?.content ?? "";
      const q = queues.find((x) => x.replies.length && (!x.match || system.includes(x.match)));
      const r = q ? q.replies.shift() : { text: "(script exhausted)" };
      const prompt = Math.round(JSON.stringify(j.messages).length / 4);
      res.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
      const send = (o) => res.write(`data: ${JSON.stringify(o)}\n\n`);
      const worker = !system.includes("You are throng");
      await sleep(worker ? 250 + Math.random() * 500 : 450 + Math.random() * 400);
      const text = r.text ?? "";
      for (let i = 0; i < text.length; i += 5) {
        send({ choices: [{ index: 0, delta: { content: text.slice(i, i + 5) } }] });
        await sleep(14);
      }
      (r.calls ?? []).forEach((c, i) => {
        send({ choices: [{ index: 0, delta: { tool_calls: [{ index: i, id: `call_${++seq}`, type: "function", function: { name: c.name, arguments: JSON.stringify(c.args ?? {}) } }] } }] });
      });
      send({ choices: [{ index: 0, delta: {}, finish_reason: r.calls?.length ? "tool_calls" : "stop" }] });
      send({ choices: [], usage: { prompt_tokens: prompt, completion_tokens: Math.round((text.length + JSON.stringify(r.calls ?? []).length) / 4) } });
      res.write("data: [DONE]\n\n");
      res.end();
    });
  }).listen(0, "127.0.0.1");
  await new Promise((r) => fake.once("listening", r));
}

const cfgPath = join(root, "config.toml");
writeFileSync(
  cfgPath,
  script
    ? `[models]\nlead = "${MODEL}"\nworker = "${MODEL}"\n\n[providers.openai]\nbase_url = "http://127.0.0.1:${fake.address().port}/v1"\nnative_tools = true\n\n[session]\nswarm_agents = 3\n`
    : `[models]\nlead = "${MODEL}"\nworker = "${MODEL}"\n\n[providers.ollama]\nnum_ctx = 8192\n\n[session]\nswarm_agents = 3\n`,
);

// ---------- throng serve ----------

const token = `rec${Date.now()}`;
const dataDir = join(root, "data");
const env = { ...process.env, THRONG_CONFIG: cfgPath, THRONG_CLIENT: "recorder" };
delete env.ANTHROPIC_API_KEY;
delete env.OPENAI_API_KEY;
// Builds before --exit-with-stdin get a fixed free port and a kill at the end.
const modern = /exit-with-stdin/.test(execFileSync(exe, ["serve", "--help"], { encoding: "utf8" }));
const fixed = modern ? 0 : await new Promise((r) => {
  const s = createServer().listen(0, "127.0.0.1", () => {
    const p = s.address().port;
    s.close(() => r(p));
  });
});
const proc = spawn(exe, ["serve", "--port", String(fixed), "--token", token, ...(modern ? ["--exit-with-stdin"] : []), "--data-dir", dataDir], { cwd: repo, env, stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
proc.stderr.on("data", (d) => process.stderr.write(`[throng] ${d}`));
const port = await new Promise((ok, fail) => {
  let buf = "";
  const scan = () => {
    for (const l of buf.split("\n")) {
      if (!modern && /throng bridge: http/.test(l)) ok(fixed);
      try {
        const j = JSON.parse(l);
        if (j.event === "listening") ok(j.port);
      } catch {
        /* not json */
      }
    }
  };
  proc.stdout.on("data", (d) => {
    buf += d;
    scan();
  });
  proc.stderr.on("data", (d) => {
    buf += d;
    scan();
  });
  proc.on("exit", (c) => fail(new Error(`throng exited ${c}`)));
  setTimeout(() => fail(new Error("no port in 30 s")), 30_000);
});
const base = `http://127.0.0.1:${port}`;
const call = async (cmd, args) => {
  const r = await fetch(`${base}/api/${cmd}`, { method: "POST", headers: { "content-type": "application/json", "x-throng-token": token }, body: JSON.stringify(args ?? null) });
  const j = await r.json();
  if (j.error !== undefined) throw new Error(`${cmd}: ${j.error}`);
  return j.ok;
};

const frames = [];
let t0 = 0;
let lastMetrics = 0;
let turnEnds = 0;
let endAt = -1;
let id = "";
const ws = new WebSocket(`${base.replace("http", "ws")}/ws?token=${token}`);
await new Promise((r) => ws.addEventListener("open", r, { once: true }));
ws.addEventListener("message", (m) => {
  const p = JSON.parse(String(m.data));
  const now = Date.now();
  if (p.t === "session") {
    if (!t0) t0 = now;
    frames.push([now - t0, p]);
    const e = p.event;
    if (e.type === "session.turn" && e.phase === "end") {
      turnEnds++;
      endAt = frames.length - 1;
    }
    if (e.type === "session.question") setTimeout(() => void call("session.answer", { id, answer_id: e.id, text: e.options?.[0] ?? "yes" }), 1800);
    if (e.type === "session.permission") setTimeout(() => void call("session.answer", { id, answer_id: e.id, text: "y" }), 1500);
    if (e.type === "session.tool" && e.phase === "start") process.stdout.write(`  ${e.label}\n`);
    if (e.type === "session.message" && e.phase === "final") process.stdout.write(`  lead: ${e.text.slice(0, 100).replace(/\n/g, " ")}\n`);
  } else if (p.t === "metrics" && t0 && now - lastMetrics > 1000) {
    lastMetrics = now;
    frames.push([now - t0, p]);
  }
});

const env0 = await call("env");
const opened = await call("session.open", { repo, mode: MODE, model: MODEL });
id = opened.id;
console.log(`session ${id} on ${MODEL}`);
for (const [i, text] of TURNS.entries()) {
  console.log(`> ${text}`);
  const before = turnEnds;
  await call("session.send", { id, text });
  const deadline = Date.now() + 20 * 60_000;
  while (turnEnds === before && Date.now() < deadline) await sleep(300);
  if (turnEnds === before) throw new Error(`turn ${i + 1} did not end in 20 min`);
  // The unapplied diff as it stood at this turn's end, for the demo's session.diff.
  const d = (await call("session.diff", { id })).diff;
  frames.splice(endAt, 0, [frames[endAt][0], { t: "demo-diff", diff: d }]);
  await sleep(1500);
}
const list = await call("session.list", { repo });
const fileList = await call("session.files", { id, query: "", limit: 200 }).catch(() => Object.keys(files));
const diff = (await call("session.diff", { id })).diff;
const state = await call("session.state", { id });
ws.close();
proc.stdin.end();
if (!modern) setTimeout(() => proc.kill(), 300);
fake?.close();

if (!script && MODEL.startsWith("ollama/")) {
  await fetch("http://127.0.0.1:11434/api/generate", { method: "POST", body: JSON.stringify({ model: MODEL.slice(7), keep_alive: 0 }) }).catch(() => {});
  console.log("unloaded the model (keep_alive 0)");
}

// Shorten idle gaps, keep order.
let shift = 0;
for (let i = 1; i < frames.length; i++) {
  const gap = frames[i][0] + shift - frames[i - 1][0];
  if (gap > MAX_GAP) shift -= gap - MAX_GAP;
  frames[i][0] += shift;
}

const rec = {
  version: 1,
  recorded: new Date().toISOString().slice(0, 10),
  model: MODEL,
  scripted: !!script,
  session: id,
  repo: "~/code/tally",
  env: { ...env0, data_dir: "~/.throng", ollama: { ...env0.ollama, models: script ? [] : env0.ollama.models } },
  frames,
  final: { list, files: fileList, diff, status: state.status },
};
// Strip local paths (they hold the user name).
let text = JSON.stringify(rec);
const variants = (p) => [p, p.replace(/\\/g, "/"), JSON.stringify(p).slice(1, -1)];
const reEsc = (s) => s.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
for (const p of [repo, dataDir, root]) for (const v of variants(p)) text = text.replace(new RegExp(reEsc(v), "gi"), p === repo ? "~/code/tally" : "~/.throng");
mkdirSync(dirname(OUT), { recursive: true });
writeFileSync(OUT, gzipSync(text));
console.log(`wrote ${OUT}: ${frames.length} frames, ${(frames.at(-1)?.[0] / 1000).toFixed(1)} s, ${(gzipSync(text).length / 1024).toFixed(0)} KB`);
await sleep(500);
try {
  rmSync(root, { recursive: true, force: true });
} catch {
  /* the server may still hold a file for a moment */
}
process.exit(0);
