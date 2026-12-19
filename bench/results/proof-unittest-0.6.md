# The proof gate on unittest-style runners: 6 SWE-bench Verified development tasks (throng 0.6.0)

Measured Dec 18-19 2026 on Windows, natively (no Docker). Raw rows: [proof-unittest-0.6.jsonl](proof-unittest-0.6.jsonl). Saved examiner replies and per-task results: [proof-unittest-0.6-raw/](proof-unittest-0.6-raw/). Driver: [`bench/proof-unittest/run_dev.py`](../proof-unittest/run_dev.py) around [`crates/harness/examples/proof_bench.rs`](../../crates/harness/examples/proof_bench.rs). How the gate works: [docs/DETAILS.md, "The proof gate"](../../docs/DETAILS.md#the-proof-gate).

## What was measured

Six SWE-bench Verified tasks, prepared and validated natively: 3 Django, 2 sympy, 1 Sphinx. On each, every official FAIL_TO_PASS test fails on the starting commit and passes with the reference fix. They are development tasks: none is one of the 24 tasks pre-registered for the 0.6.0 benchmark, and the driver refuses those ids. They were picked by a seeded shuffle of the Django, sympy and Sphinx/pylint rows rated "<15 min fix" or "15 min - 1 hour".

The proof runner comes from the check command, as in a session:

| Repository | Check command | Runner | Proof files |
| --- | --- | --- | --- |
| Django | `<venv python> tests/runtests.py` | Django's runner | `tests/<app>/test_throng_proof_<n>.py`, run as `tests/runtests.py --parallel 1 -v 2 <app>.test_throng_proof_<n>` |
| sympy | `<venv python> bin/test` | sympy's runner | `sympy/<package>/tests/test_throng_proof_<n>.py`, run as `bin/test -v <file>` |
| Sphinx | `<venv python> -m pytest` | pytest (the existing template, as a control) | `tests/test_throng_proof_<n>.py` |

For each task:

1. **Examiner.** One call to `claude-code/haiku` (billed to a Claude plan), with the issue text as the goal, k = 2 test files.
2. **Keep rule** on the starting commit.
3. **Reference fix.** Every kept test ran against the gold patch. A kept test that fails there would block a correct change (a false reject).
4. **Base.** Every kept test ran again against the untouched starting commit. It should fail there.

## Results

| | Django + sympy (5 tasks, unittest-style runners) | Sphinx (1 task, pytest) |
| --- | --- | --- |
| Tasks with at least 1 kept test | **3 / 5** | 1 / 1 |
| Tests written / kept | 10 / 6 | 2 / 2 |
| Kept tests that pass on the reference fix | **6 / 6** (target: at least 90%) | run 1: 0 / 2; run 2: **2 / 2** |
| Kept tests that fail on the starting commit | 6 / 6 | 2 / 2 |
| Tasks where the gate blocks the reference fix | **0 / 5** | run 1: 1 / 1; run 2: 0 / 1 |

Per task (final build):

| Task | Runner | Kept | Reference fix | Starting commit | Proof folder = official test folder |
| --- | --- | --- | --- | --- | --- |
| django__django-14434 | Django | 0 of 2 | (no proof) | | no (`bulk_create`; official: `schema`) |
| django__django-15467 | Django | 2 of 2 | passes 2/2 | fails 2/2 | no (`modeladmin`; official: `admin_widgets`) |
| django__django-16116 | Django | 0 of 2 | (no proof) | | yes (`migrations`) |
| sympy__sympy-22456 | sympy | 2 of 2 | passes 2/2 | fails 2/2 | yes (`sympy/codegen/tests`) |
| sympy__sympy-24562 | sympy | 2 of 2 | passes 2/2 | fails 2/2 | yes (`sympy/core/tests`) |
| sphinx-doc__sphinx-9320 | pytest | 2 of 2 | passes 2/2 | fails 2/2 | yes (`tests`) |

Discarded tests, with the keep rule's reasons:

- django__django-14434: both tests pass on the starting commit, so they do not reach the bug.
- django__django-16116: both tests call `makemigrations --check` without the migrations test app's setup and fail with `InconsistentMigrationHistory`. That is an ERROR, not an assertion, so both are discarded.

## Changes made while measuring

These tasks were used to develop the gate, so the numbers above are not held-out numbers. Two generic changes came from them:

1. **sympy's report.** sympy's runner centres a long `path:test_name` traceback header with a single underscore on each side, and names passing tests only on its `-v` lines. The shared `classify()` in `crates/harness/src/runner.rs` misses both. On the first build, both sympy tasks read "the test runner reported no result" and kept nothing, although both tests had failed by `AssertionError`. The proof gate now also reads sympy's `-v` lines and single-underscore headers itself. Replaying the same saved examiner replies (no new model call) gave 2 + 2 kept tests, all passing on the reference fix.
2. **Commands that exit.** On run 1 of the Sphinx task, both kept tests failed on the reference fix, which ends `sphinx-quickstart` with `SystemExit`; the tests did not expect it. The Python templates now say: when the goal says a command should stop or exit, expect `SystemExit` (`pytest.raises`, `assertRaises`, sympy's `raises`). Run 2, one new examiner call: 2 kept, both pass on the reference fix, both fail on the starting commit. This is one task: the rule's effect is not established beyond it.

The five Django and sympy replies were written before change 2. The final rows grade them with the final build.

## Cost

7 examiner calls (the limit for this measurement was 12): one per task, plus Sphinx run 2. The 6 calls with a cost record total $0.0231 list-price equivalent, billed to the Claude plan ($0.0020 to $0.0055 per call, 6.4 to 36.0 s). The cost record of Sphinx run 2 was overwritten when its reply was replayed.

## Caveats

- n = 6, from one shuffle of SWE-bench Verified, all on Windows with Python 3.8 to 3.9 environments.
- On 2 of 5 unittest-style tasks nothing was kept, so those changes would be checked by the existing tests only (`proof: none kept`).
- No known-wrong fixes were run on these tasks, so this measures false rejects and the keep rule, not how many wrong changes the gate catches.
- The proof folder heuristic matched the official test folder on 4 of 6 tasks. On django__django-15467 the tests in the other app folder still passed on the reference fix.
