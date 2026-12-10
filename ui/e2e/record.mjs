// Record a real swarm for the demo/replay mode: start `throng serve`, run a
// swarm on the tally sandbox crate, and save every pushed frame with its time
// plus the final result. The UI's demo transport replays the file without a
// model or a binary (Marketplace demo, screenshots, offline).
//
//   node e2e/record.mjs --exe <throng.exe> [--pattern improve] [--agents 16]
//        [--model qwen3.5:9b] [--minutes 12] [--out public/demo/recording.json.gz]
//
// Headless: nothing opens on the desktop. Paths and the user name are scrubbed.

import { spawn } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { dirname, join, resolve } from "node:path";
import { homedir, userInfo } from "node:os";
import { makeTally } from "./sandbox.mjs";

const arg = (k, d) => {
  const i = process.argv.indexOf(`--${k}`);
  return i > 0 ? process.argv[i + 1] : d;
};
const EXE = arg("exe", "throng");
const PATTERN = arg("pattern", "improve");
const AGENTS = Number(arg("agents", "16"));
const MODEL = arg("model", "qwen3.5:9b");
const MINUTES = Number(arg("minutes", "12"));
const ROUNDS = Number(arg("rounds", "2"));
const OUT = resolve(arg("out", join(import.meta.dirname, "..", "public", "demo", "recording.json.gz")));
const PORT = Number(arg("port", "7911"));
const TOKEN = "rec";

const sandbox = join(homedir(), "swarm-sandbox", "demo");
const repo = makeTally(join(sandbox, "tally"));
const dataDir = join(sandbox, "data");

const srv = spawn(EXE, ["serve", "--port", String(PORT), "--token", TOKEN, "--data-dir", dataDir], { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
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

const frames = [];
const t0 = Date.now();
let lastMetrics = 0;
const ws = new WebSocket(`ws://127.0.0.1:${PORT}/ws?token=${TOKEN}`);
ws.onmessage = (m) => {
  const p = JSON.parse(m.data);
  const t = Date.now() - t0;
  if (p.t === "field") return; // the replay rebuilds field frames from events
  if (p.t === "metrics") {
    if (t - lastMetrics < 950) return;
    lastMetrics = t;
  }
  if (p.t === "batch" && !p.events.length && !p.tokens.length && !p.engine.length) return;
  frames.push([t, p]);
};
await new Promise((ok) => (ws.onopen = ok));

const env = await api("env");
const startArgs = {
  repo,
  goal: PATTERN === "improve" ? "" : "Make every test pass by fixing the bugs in src/. Do not change the tests.",
  pattern: PATTERN,
  rounds: PATTERN === "improve" ? ROUNDS : undefined,
  ambition: PATTERN === "improve" ? "fix" : undefined,
  agents: AGENTS,
  provider: "ollama",
  model: MODEL,
  num_ctx: 8192,
  max_steps: Number(arg("steps", "14")),
  minutes: MINUTES,
};
const { id } = await api("start", startArgs);
console.log(`swarm ${id} started: ${PATTERN}, ${AGENTS} agents, ${MODEL}`);

let snap = null;
const deadline = t0 + (MINUTES + 3) * 60_000;
while (Date.now() < deadline) {
  await new Promise((r) => setTimeout(r, 5000));
  snap = await api("snapshot", { id });
  const states = {};
  for (const a of snap?.swarm?.agents ?? []) states[a.state] = (states[a.state] ?? 0) + 1;
  console.log(`  ${Math.round((Date.now() - t0) / 1000)}s ${snap?.swarm?.status} ${JSON.stringify(states)} frames=${frames.length}`);
  if (snap?.result) break;
}
await new Promise((r) => setTimeout(r, 2500));
snap = await api("snapshot", { id });
const agents = {};
for (const a of snap?.swarm?.agents ?? []) agents[a.id] = (await api("agent", { id, agent: a.id })).items;
const knowledge = await api("knowledge", { repo }).catch(() => null);
const toolRequests = await api("tool_requests").catch(() => []);
const engine = await api("engine").catch(() => null);
ws.close();
srv.kill();

const rec = { version: 1, recorded: new Date().toISOString(), model: MODEL, pattern: PATTERN, env, start_args: startArgs, frames, final: { snapshot: snap, agents, knowledge, tool_requests: toolRequests, engine } };
let text = JSON.stringify(rec);
// Scrub machine paths and the user name before the file can ship anywhere.
const user = userInfo().username;
const slashes = (p) => [p, p.replace(/\\/g, "\\\\"), p.replace(/\\/g, "/")];
for (const p of slashes(repo)) text = text.split(p).join("~/code/tally");
for (const p of slashes(dataDir)) text = text.split(p).join("~/.throng");
for (const p of slashes(homedir())) text = text.split(p).join("~");
text = text.split(user).join("dev");
mkdirSync(dirname(OUT), { recursive: true });
writeFileSync(OUT, gzipSync(text, { level: 9 }));
writeFileSync(join(sandbox, "server.log"), srvLog);
console.log(`saved ${OUT}: ${frames.length} frames, ${(text.length / 1e6).toFixed(2)} MB raw; status ${snap?.swarm?.status}; ${snap?.result?.summary ?? ""}`);
process.exit(0);
