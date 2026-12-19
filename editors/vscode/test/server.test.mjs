// Headless checks of the extension's non-UI parts against a real throng binary:
// find it, start `throng serve --port 0`, read its port, call the API, receive
// pushes over the WebSocket, apply a patch the way the diff view does, stop.
//
//   THRONG_EXE=<path to throng> node test/server.test.mjs

import assert from "node:assert/strict";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { load } from "./bundle.mjs";

const m = await load();
let failures = 0;
const test = async (name, fn) => {
  try {
    await fn();
    console.log(`ok   ${name}`);
  } catch (e) {
    failures++;
    console.log(`FAIL ${name}\n     ${e?.stack ?? e}`);
  }
};

await test("findThrong honours the setting and reports a missing path", () => {
  assert.equal(m.findThrong(join(tmpdir(), "nope", "throng.exe"), tmpdir()), null);
  if (process.env.THRONG_EXE) assert.equal(m.findThrong(process.env.THRONG_EXE, tmpdir())?.source, "setting");
});

await test("startArgs: Fix with a goal is a fan-out, Fix without one is Make better", () => {
  const a = m.startArgs({ mode: "fix", goal: "parser panics on empty input" }, { repo: "/r", provider: "ollama", agents: 4 });
  assert.equal(a.pattern, "fanout");
  assert.equal(a.agents, 4);
  assert.match(a.goal, /parser panics/);
  const b = m.startArgs({ mode: "fix", goal: "" }, { repo: "/r" });
  assert.equal(b.pattern, "improve");
  assert.equal(b.ambition, "fix");
  const c = m.startArgs({ mode: "build", goal: "a --json flag" }, { repo: "/r" });
  assert.equal(c.ambition, "grow");
  assert.throws(() => m.startArgs({ mode: "review", goal: "" }, {}), /repository/);
});

await test("parsePatch + applyFile reproduce the proposed file", () => {
  const base = "a\nb\nc\nd\n";
  const patch = "--- a/x.txt\n+++ b/x.txt\n@@ -1,4 +1,4 @@\n a\n-b\n+B\n c\n d\n";
  const [f] = m.parsePatch(patch);
  assert.equal(f.path, "x.txt");
  assert.equal(f.add, 1);
  assert.equal(m.applyFile(base, f), "a\nB\nc\nd\n");
  // drifted by two lines still applies
  assert.equal(m.applyFile("z\nz\n" + base, f), "z\nz\na\nB\nc\nd\n");
});

await test("buildHtml adds a nonce CSP and rewrites assets", () => {
  const html = m.buildHtml('<!doctype html><html><head><link rel="icon" href="./icon.png"><script type="module" crossorigin src="./assets/index-x.js"></script></head><body></body></html>', "https://w/base", "https://w", "N0NCE", { host: "vscode", mode: "compact", demo: false, demoUrl: "", defaults: {} });
  assert.match(html, /Content-Security-Policy/);
  assert.match(html, /script-src 'nonce-N0NCE'/);
  assert.match(html, /src="https:\/\/w\/base\/assets\/index-x.js"/);
  assert.doesNotMatch(html, /crossorigin|rel="icon"/);
  assert.match(html, /window.__THRONG__ = \{"host":"vscode","mode":"compact"/);
});

await test("turn-end notices say 'verified by your tests' only for a verified_change", () => {
  const pending = { pending: ["README.md"], verified: true, applied: [] };
  // A README-only edit beside failing tests: an older CLI's legacy flag said true, the verdict says not_verified.
  const nv = { outcome: "not_verified", exit_code: 3, note: "the check fails on the change: 1 test failing", files_changed: ["README.md"] };
  const n = m.turnEndNotice(pending, nv);
  assert.equal(n.level, "info");
  assert.doesNotMatch(n.text, /verified by your tests/);
  assert.match(n.text, /NOT verified: the check fails on the change: 1 test failing/);
  assert.equal(m.turnVerified(nv), false);
  // No verdict (an older CLI): the legacy flag alone is never "verified".
  assert.doesNotMatch(m.turnEndNotice(pending, undefined).text, /verified/);
  const ok = { outcome: "verified_change", exit_code: 0, files_changed: ["a.py"] };
  assert.match(m.turnEndNotice(pending, ok).text, /verified by your tests/);
  assert.equal(m.turnVerified(ok), true);
  assert.equal(m.turnEndNotice({ pending: [], verified: null, applied: [] }, nv).level, "warning");
  assert.equal(m.turnEndNotice({ pending: [], verified: true, applied: ["a.py"] }, ok), null);
  // The Review diff's tag: "tests fail" only when a check judged the change.
  assert.equal(m.reviewVerified(ok), true);
  assert.equal(m.reviewVerified(nv), false);
  assert.equal(m.reviewVerified({ outcome: "unchecked_change", exit_code: 3, files_changed: ["a.py"] }), null);
  assert.equal(m.reviewVerified(undefined), null);
});

const exe = process.env.THRONG_EXE ?? m.findThrong(undefined, tmpdir())?.path;
if (!exe) {
  console.log("skip live tests: no throng binary (set THRONG_EXE)");
} else {
  const s = new m.ThrongServer({ exe, cwd: tmpdir(), env: process.env, dataDir: mkdtempSync(join(tmpdir(), "throng-data-")), log: () => {} });
  await test(`serve on a free port (${exe})`, async () => {
    const info = await s.start();
    assert.ok(info.port > 0, "port");
    assert.ok(s.running);
  });
  if (s.running) {
    const c = new m.ThrongClient(s.base, s.token);
    await test("API: env answers with the version", async () => {
      const env = await c.call("env");
      assert.match(env.version, /^\d+\.\d+\.\d+/);
    });
    await test("API: a wrong token is refused", async () => {
      const bad = new m.ThrongClient(s.base, "wrong");
      await assert.rejects(bad.call("env"), /token/);
    });
    await test("event stream: metrics arrive over the WebSocket", async () => {
      const got = await new Promise((ok) => {
        const t = setTimeout(() => ok(null), 4000);
        c.onPush = (raw) => {
          const p = JSON.parse(raw);
          if (p.t === "metrics") {
            clearTimeout(t);
            ok(p);
          }
        };
        c.connect();
      });
      assert.ok(got, "no metrics push within 4 s");
      assert.equal(typeof got.engine.requests, "number");
    });
    c.close();
    await test("stop ends the process", async () => {
      const exited = new Promise((ok) => (s.onExit = ok));
      s.stop();
      await Promise.race([exited, new Promise((_, no) => setTimeout(() => no(new Error("still running after 5 s")), 5000))]);
      assert.equal(s.running, false);
    });
  }
}
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
