// The verdict rules of the chat UI (src/verdict.ts), run in the "web UI" CI
// job: `npm test`. "Verified by your tests" only for a verified_change.

import { test } from "node:test";
import assert from "node:assert/strict";
import { build } from "esbuild";
import { createRequire } from "node:module";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const out = join(mkdtempSync(join(tmpdir(), "throng-ui-")), "verdict.cjs");
await build({ entryPoints: [join(import.meta.dirname, "..", "src", "verdict.ts")], bundle: true, platform: "node", format: "cjs", outfile: out, logLevel: "silent" });
const m = createRequire(import.meta.url)(out);

const unit = (ok) => ({ unit: "u", ok, exit_code: ok ? 0 : 1, passed: ok ? 1 : 0, failed: ok ? 0 : 1, cached: false, ran_for: "", ran_at_ms: 0, failing: [], flaky: [], output_tail: "" });
// A check the engine accepted because its failures were there before the change.
const preexisting = { profile: "test", ok: true, outcome: "ran", summary: "", wait_ms: 0, state_id: "", units: [unit(true), unit(false)] };
const green = { ...preexisting, units: [unit(true)] };
const verdict = (outcome) => ({ schema: "throng.verdict/1", outcome, exit_code: outcome === "verified_change" ? 0 : 3 });

test("a README-only edit beside failing tests is not 'Verified by your tests'", () => {
  // The legacy flag of an older throng said true; the verdict says not_verified.
  const v = m.turnVerified(verdict("not_verified"), { verified: true, check: preexisting });
  assert.equal(v, false);
  const b = m.changesBadge(v, "not_verified", preexisting, false);
  assert.notEqual(b.text, "Verified by your tests");
  assert.equal(b.cls, "bad");
  assert.equal(b.text, "Tests fail");
});

test("only verified_change is verified", () => {
  for (const o of ["not_verified", "unchecked_change", "no_change", "answered", "error", "some_future_outcome"]) {
    const v = m.turnVerified(verdict(o), { verified: true, check: green });
    assert.equal(v, false, o);
    assert.notEqual(m.changesBadge(v, o, green, false).text, "Verified by your tests", o);
  }
  assert.equal(m.turnVerified(verdict("verified_change"), null), true);
  assert.deepEqual(m.changesBadge(true, "verified_change", green, false), { cls: "ok", text: "Verified by your tests" });
  assert.equal(m.changesBadge(false, "unchecked_change", null, false).text, "No check ran");
});

test("a change verified by replaying the agent's own test run never says 'your tests'", () => {
  const b = m.changesBadge(true, "verified_change", green, false, "agent_replay");
  assert.deepEqual(b, { cls: "ok", text: "Verified by your agent's test run" });
  assert.equal(m.changesBadge(true, "verified_change", green, false, "configured").text, "Verified by your tests");
  assert.equal(m.changesBadge(false, "unchecked_change", green, false, "agent_replay").text, "No check ran");
});

test("without a verdict (an older throng) only a check that passed outright counts", () => {
  assert.equal(m.turnVerified(null, { verified: true, check: preexisting }), false);
  assert.equal(m.turnVerified(null, { verified: true, check: green }), true);
  assert.equal(m.turnVerified(null, { verified: null, check: null }), null);
  assert.equal(m.changesBadge(null, null, null, true).text, "Editing");
  assert.equal(m.changesBadge(null, null, null, false).text, "Not verified");
});
