# The proof gate on replayed checks: 5 SWE-bench Verified development tasks (throng 0.6.0)

Measured Dec 19 2026 on Windows 11, natively (no Docker, no WSL), with `claude-code/haiku` on a Claude plan as both the lead and the examiner. Raw rows: [proof-replay-0.6.jsonl](proof-replay-0.6.jsonl) (6 model runs). How it works: [docs/DETAILS.md, "Which check runs"](../../docs/DETAILS.md#which-check-runs) and ["The proof gate"](../../docs/DETAILS.md#the-proof-gate).

## Why

Django (764 test files) and SymPy (579) have suites too large to be the routine check, so throng's hand-back check on them is the agent's own test run, replayed. Until this change, the proof gate took its runner only from the project's check profiles. A replay is not a profile, so the gate never ran on these repositories, which are the ones its unittest, Django and sympy templates were built for. The earlier real-repository runs said so: "The proof gate did not run in these runs" ([real-repo-checks-0.6.md](real-repo-checks-0.6.md)).

## What changed

- When the hand-back check is a replay, the proof runner comes from the first replayed command the gate has a template for (pytest, unittest, Django's `tests/runtests.py`, sympy's `bin/test`). It keeps the command's Python, runner script and Django `--settings`, and drops its test labels, `-k` and patterns. Proof tests run one proof file at a time with the runner's own narrowest selection.
- The verdict's evidence is `proof` only when kept proof tests passed on the change. `checks.source` stays `agent_replay`, and the verdict line says `verified by replaying your agent's test run: <command>, and N independent proof tests passed`.
- A replayed command with no template (`npm test`, `go test`, `manage.py test`) leaves the proof gate `not_run`, with the reason, and the evidence `existing_tests`.
- Fixture tests through the real binary: [`crates/app/tests/proof_replay.rs`](../../crates/app/tests/proof_replay.rs).

## What was measured

- **Tasks.** The 5 Django and SymPy development tasks of the native SWE-bench Verified set: `django__django-14434`, `-15467`, `-16116`, `sympy__sympy-22456`, `-24562`. None is among the 24 tasks pre-registered for the 0.6 release claim. On each, the hidden FAIL_TO_PASS tests fail on the starting commit and pass with the reference fix.
- **Runs.** `throng -p "<issue text + the task's Python and test runner>" --json --model claude-code/haiku`, with a fresh `THRONG_HOME`, an empty `THRONG_CONFIG`, a fresh checkout and a 30-minute cap. The repository is installed in editable mode in the task's Python, as SWE-bench installs it. Each run is graded by the task's hidden tests. One run per task, plus a second run on `django__django-15467` (6 of the 8 runs allowed).
- **Build.** release-0.6 at `12452a6` plus this change, a debug build (`--no-default-features`). Driver: the development-task runner (not published), unchanged, through a wrapper that gives this lane its own checkout and results folders.

## Results (6 runs)

| Task | Replayed command (change / base) | Proof runner | Kept / written | Proof gate | Verdict | Exit | Evidence | Resolved (F2P, P2P) | Wall | Model calls |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| sympy-22456 | `bin/test sympy/codegen/tests/test_ast.py` (31 / 31 passed) | sympy `bin/test` | 2 / 2 | pass | verified_change | 0 | proof | yes (1/1, 29/29) | 139 s | 10 |
| sympy-24562 | `bin/test sympy/core/tests/test_numbers.py` (106 / 106 passed) | sympy `bin/test` | 2 / 2 | pass | verified_change | 0 | proof | yes (1/1, 105/105) | 97 s | 8 |
| django-15467, run 2 | `runtests.py admin_widgets` (72 / 72 passed) | Django `runtests.py` | 2 / 2 | pass | verified_change | 0 | proof | yes (1/1, 62/62) | 113 s | 7 |
| django-15467, run 1 | `runtests.py admin_widgets` (72 / 72 passed) | Django `runtests.py` | 0 / 2 | none_kept | verified_change | 0 | existing_tests | yes (1/1, 62/62) | 124 s | 5 |
| django-14434 | `runtests.py backends schema` (307 / 307 passed) | Django `runtests.py` | 0 / 2 | none_kept | verified_change | 0 | existing_tests | yes (1/1, 133/133) | 136 s | 8 |
| django-16116 | `runtests.py` 2 `MakeMigrationsTests` tests (2 passed / timed out) | Django `runtests.py` | 0 / 2 | none_kept | verified_change | 0 | existing_tests | yes (1/1, 137/137) | 747 s | 9 |

Every replayed command ran under the task's Python (`<task-venv>/python.exe tests/runtests.py --settings=test_sqlite --parallel 1 ...`, `<task-venv>/python.exe bin/test ...`). The proof runner kept that Python, the runner script and, for Django, `--settings=test_sqlite`, and none of the labels (`proof_runner_command` in the rows).

- **The proof gate ran on 6 of 6 replayed checks**, under the runner of the agent's own command: Django's `tests/runtests.py` on 4 runs, sympy's `bin/test` on 2. Before this change it ran on none of them.
- **It kept tests on 3 of 6 runs** (both SymPy tasks, and the second Django-15467 run), 6 tests in all. On those 3 runs all 6 kept tests passed on the change, the verdict carried evidence `proof`, and each change resolves its task by the hidden tests.
- **No kept test blocked a change that resolves its task** (0 false rejects in 3 runs with kept tests).
- **On the other 3 runs nothing was kept**, so they rest on the replayed run alone (`proof: none kept, 2 discarded`). The keep rule's reasons: on django-15467 run 1 both tests failed on the base with a `TypeError` (an error in the test, not an assertion); on django-14434 both passed on the base; on django-16116 both failed on the base with `InconsistentMigrationHistory` (the same reason the earlier offline measurement saw on this task, [proof-unittest-0.6.md](proof-unittest-0.6.md)).
- All 6 runs ended `verified_change` (exit 0) and all 6 resolve their task: 0 false dones.
- 47 model calls in all (examiner calls included), $0.098 list-price equivalent, billed to the Claude plan.

## Findings

1. **The Django proof folder follows words in the prompt.** On django-15467 run 2, the kept tests went to `tests/test_runner/`, not the official `tests/admin_widgets/`. The bench prompt says "Django's own test runner: `python tests/runtests.py ...`", and the folder heuristic scores the `test_runner` app on the words "test" and "runner". The tests still exercised the admin code and passed on the change. Not changed here: the heuristic reads the whole goal, and this prompt names the runner on purpose.
2. **The base replay of a migration test timed out.** On django-16116 the replay of `test_makemigrations_check` passed on the change and hit the 300 s limit on the untouched repository: the Windows sandbox hang already recorded in [real-repo-checks-0.6.md](real-repo-checks-0.6.md) (Django's `black` call). The base run is recorded, never required, so the verdict did not depend on it. It made this run 747 s long.

## Caveats

- 6 runs on 5 development tasks. These tasks were used to build the checks and the proof templates before, so these are not held-out numbers.
- No known-wrong fixes were run on these tasks. Here the gate shows that it runs on replayed checks, keeps tests and does not block correct changes. That it catches a wrong fix the replayed run accepts is shown on fixtures only (`crates/app/tests/proof_replay.rs`).
- On Django, tests were kept on 1 of 4 runs. Where nothing is kept the verdict says so and claims no proof.
