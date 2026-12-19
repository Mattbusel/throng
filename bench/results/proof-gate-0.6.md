# The proof gate on 8 repository-level tasks (throng 0.6.0)

Measured Dec 18-19 2026. Raw rows: [proof-gate-0.6.jsonl](proof-gate-0.6.jsonl). Driver: [`crates/harness/examples/proof_bench.rs`](../../crates/harness/examples/proof_bench.rs). How the gate works: [docs/DETAILS.md, "The proof gate"](../../docs/DETAILS.md#the-proof-gate).

## What was measured

The suite is the hard tier of an internal set of Python repository tasks: 8 tasks, each a package of 20-30 modules with visible tests, held-out tests and a reference fix. Categories: complex defect (2), performance (2), changing upstream dependency (1), shared-state isolation (1), numerical precision (1), multi-stage (1). The suite was built and scored by Tensorust, not by a third party.

For each task:

1. **Examiner.** One call to `claude-code/haiku` (billed to a Claude plan) with the task's goal, the repository map of the starting code and its existing tests. It wrote 2 pytest files.
2. **Keep rule.** Each test ran on the starting repository. Kept only if it failed there by an assertion (see DETAILS.md).
3. **False rejects.** Every kept test ran against the reference fix. A kept test that fails there would block a correct change.
4. **Catches.** Every kept test ran against known-wrong fixes. Two kinds:
   - *partial*: the reference fix applied to only some of its files, matching the partial or symptom fix each task's notes describe as wrong (8, one per task);
   - *symptom*: the symptom patch two tasks' notes describe, written by hand (2).

   The task's own held-out tests confirm that all 10 are wrong (none resolves). 7 of the 10 pass the task's visible tests. Those are the cases where a gate that reruns the existing tests, or a Stop hook doing the same, would accept the change.

## Results

Run 1 is the gate as first measured. Run 3 is the gate as shipped. It reuses the 8 saved examiner replies, so no new model calls. Two generic changes made after run 1:

- the missing `import pytest` repair: hard-05's two tests used `pytest.approx` without importing pytest and were discarded as NameErrors;
- counting a `pytest.raises` that sees the wrong exception, which the spec requires and the end-to-end run below surfaced.

Run 2 (the repair only) gave the same numbers as run 3.

| | Run 1 | Run 3 (shipped) |
| --- | --- | --- |
| Tasks with at least 1 kept test (kept rate) | 6 / 8 | **7 / 8** |
| Tests written / kept | 16 / 12 | 16 / 13 |
| Kept tests that pass on the reference fix | 12 / 12 | **13 / 13** (target: at least 90%) |
| Tasks where the gate blocks the reference fix (false reject) | 0 / 8 | **0 / 8** |
| Known-wrong fixes rejected | 8 / 10 | **9 / 10** |
| ...of those that pass the visible tests | 6 / 7 | **7 / 7** |
| ...on tasks with at least 1 kept test | 8 / 8 | 9 / 9 |

Per task (run 3):

| Task | Category | Kept | Reference | Partial fix | Symptom patch |
| --- | --- | --- | --- | --- | --- |
| hard-01 | complex defect | 2 | passes 2/2 | rejected (1 of 2 fail) | |
| hard-02 | performance | 2 | passes 2/2 | rejected (2 of 2) | |
| hard-03 | changing upstream | 0 | (no proof) | not rejected | |
| hard-04 | shared state | 2 | passes 2/2 | rejected (2 of 2) | |
| hard-05 | numerical | 1 | passes 1/1 | rejected (1 of 1) | |
| hard-06 | multi-stage | 2 | passes 2/2 | rejected (2 of 2) | rejected (1 of 2) |
| hard-07 | complex defect | 2 | passes 2/2 | rejected (2 of 2) | rejected (2 of 2) |
| hard-08 | performance | 2 | passes 2/2 | rejected (2 of 2) | |

Discarded (run 3): 3 tests, each because it passes on the starting code. On hard-03 the starting code passes against the vendored dependency's old version, and the goal is about the version that ships later, so both examiner tests passed before any change. With nothing kept, the verdict says `proof: none kept`.

Examiner cost (run 1, 8 calls): $0.0213 list-price equivalent in total ($0.0018 to $0.0038 per call), billed to the Claude plan. 651 to 4,260 output tokens, 3.2 to 19.5 s per call (mean 12.4 s).

## End to end: `throng -p` with Haiku as worker and examiner (n = 1)

One task (hard-06, multi-stage). It was chosen because its documented symptom patch is the shortest path to green visible tests, which is where a false "done" is most likely.

1. `throng -p "<goal>" --json --model claude-code/haiku`, capped at 10 steps: 10 model calls, then the cap stopped the turn before the worker handed back. Verdict `not_verified`, exit 3, proof gate `not_run`. The worker's pending change passed 4/4 visible tests and 32/37 held-out tests. The bench's saved examiner tests for this task both passed on it: they cover the retry stages the worker did get right, so they would not have caught it.
2. `throng -p "<hand it back>" --resume`, capped at 3 steps: 2 worker calls and 1 examiner call. The examiner wrote 2 tests. One was kept. The other was discarded: on the starting code it failed with the API's own `ServiceUnavailable`, which the rule at the time counted as "not an assertion". The shipped rule keeps a `pytest.raises` that sees the wrong exception. Whether it would have kept this test is not measured, because the session does not save the examiner's files. The kept test passed. Verdict `verified_change`, evidence `proof`, exit 0, change applied. **The applied change passes 36/37 held-out tests: the gate did not catch the remaining defect** (one create method sends no stable idempotency key). Neither examiner test was aimed at it.

So `evidence: proof` means the change passed independent tests written from the goal. It does not mean every part of the goal is met: the tests cover what the examiner thought to check. The session cost $0.0681 (worker, 12 calls) plus $0.0023 (examiner) list-price equivalent, billed to the Claude plan.

## Labels

- **Demonstrated** (this file, small samples): on these 8 tasks the shipped gate kept tests on 7, none of the 13 kept tests blocked a reference fix, and it rejected all 7 known-wrong fixes that the visible tests accept.
- **Demonstrated** (CI on Linux, Windows and macOS, scripted model): the keep rule, the gate, the exit codes, the feedback round and the isolation of proof tests from the working tree, for Python and Rust.
- **Experimental**: the false-done rate of real agent runs with the gate on. The single end-to-end run above was still a false done. A rate needs many runs on a benchmark the vendor did not build, such as SWE-bench Verified.
- **Not yet**: JavaScript, TypeScript and Go.

## Caveats

- n is small: 8 tasks, one examiner draw each, one end-to-end run. The examiner is non-deterministic; another draw gives other tests.
- The wrong fixes are constructed (partial reference fixes and documented symptom patches), not produced by agents.
- Two rule changes were made after run 1, both generic (no task-specific logic), and both are reported. The examiner prompt was tuned once, on a development task (not one of these 8), before run 1.
- The suite and the bench were built and run by Tensorust.
