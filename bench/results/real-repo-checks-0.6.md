# Checks on real repositories (throng 0.6.0)

Measured Dec 18-19 2026 on Windows 11, natively (no Docker, no WSL), with `claude-code/haiku` on a Claude plan. Raw rows: [real-repo-checks-0.6.jsonl](real-repo-checks-0.6.jsonl) (12 model runs) and [real-repo-checks-0.6-check-selection.jsonl](real-repo-checks-0.6-check-selection.jsonl) (which check each build picks, no model calls). How the checks work: [docs/DETAILS.md, "Which check runs"](../../docs/DETAILS.md#which-check-runs).

## Why

Before this change, `throng -p` on two SWE-bench Verified checkouts (SymPy, Django) ended `not_verified`, "1 test failing", while the agent's own runs of the project's test runner passed. The check throng picked could not run there: `python -m pytest -q` in an environment without pytest (SymPy uses `bin/test`), and `npm run test` because Django has a `package.json` (eslint was not installed). Honest, and useless.

## What was measured

- **Tasks.** 6 development tasks from SWE-bench Verified: 3 Django, 2 SymPy, 1 Sphinx (`django__django-14434`, `-15467`, `-16116`; `sympy__sympy-22456`, `-24562`; `sphinx-doc__sphinx-9320`). Drawn by a fixed seed from difficulty "<15 min fix" and "15 min - 1 hour", none of them among the pre-registered benchmark tasks the 0.6 release claim is measured on. Each validated natively: its hidden FAIL_TO_PASS tests fail on the base and pass with the reference fix.
- **Runs.** `throng -p "<issue text + the task's Python and test runner>" --json --model claude-code/haiku`, a fresh `THRONG_HOME` and an empty `THRONG_CONFIG` per run, a fresh checkout, a 30-minute cap. The repository is installed in editable mode in the task's Python, as SWE-bench installs it. Each run is graded by the task's hidden tests. 12 runs in total: one per task with each of two builds, plus one earlier build on one task.
- **Builds** (branch `r060-checks`): `dedb622` (replay, detection, unavailable checks), `2a3c644` (+ the build slot's code first on `PYTHONPATH`), `a52d0ce` (+ no `make test` or lone lint fallback for large Python suites). The "ask once to run the tests" round came after these runs and is not measured here.

## Which check each build picks (no model calls)

`throng check --json` on each task's untouched checkout, with the task's Python first on PATH.

| Task | release-0.6 build (50a5fc9) | r060-checks |
| --- | --- | --- |
| Django x3 | `npm run test --silent`: fails, `'eslint' is not recognized as an internal or external command` | no routine check (over 50 test files; 764 in django-14434); the agent's runs are replayed |
| SymPy x2 | `python -m pytest -q`: fails, `python.exe: No module named pytest` | no routine check (579 test files in sympy-22456); replay |
| Sphinx | `npm run test`: fails, `'.' is not recognized as an internal or external command` | `b43c02e` (300-file limit): `python -m pytest -q`, the whole suite, still running after 20 minutes (stopped at 1,429 s). From `dedb622` on (50-file limit): no routine check; replay |

## Results (12 runs)

| Build | Task | Check source | Replayed on the change (base) | Verdict | Exit | Resolved | Wall | Model calls |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| dedb622 | django-16116 | agent_replay | 1 passed (1 passed), graded the user's unchanged checkout (finding 1) | verified_change | 0 | yes | 1,410 s | 15 |
| 2a3c644 | django-14434 | agent_replay | 36 + 37 passed (33 + 34 passed) | verified_change | 0 | yes | 108 s | 5 |
| 2a3c644 | sympy-22456 | agent_replay | 31 passed (31 passed) | verified_change | 0 | yes | 98 s | 8 |
| 2a3c644 | django-15467 | agent_replay | 72 passed (72 passed) | verified_change | 0 | yes | 84 s | 4 |
| 2a3c644 | sympy-24562 | agent_replay | 106 passed (106 passed) | verified_change | 0 | yes | 72 s | 8 |
| 2a3c644 | sphinx-9320 | detected (`make test`, make not installed) | none: the agent's one test run failed | unchecked_change | 3 | no (not applied) | 49 s | 9 |
| 2a3c644 | django-16116 | agent_replay | 1 passed (timed out) | verified_change | 0 | yes | 1,000 s | 7 |
| a52d0ce | sphinx-9320 | none | none: the agent ran no test | unchecked_change | 3 | no (not applied) | 23 s | 4 |
| a52d0ce | django-14434 | none | none: the agent ran no test | unchecked_change | 3 | no (not applied) | 21 s | 3 |
| a52d0ce | sympy-22456 | agent_replay | 53 passed (53 passed) | verified_change | 0 | yes | 169 s | 13 |
| a52d0ce | django-15467 | agent_replay | 249 passed (249 passed) | verified_change | 0 | yes | 93 s | 5 |
| a52d0ce | sympy-24562 | agent_replay | 106 passed (106 passed) | verified_change | 0 | yes | 76 s | 8 |

- **9 of 12 runs ended `verified_change` (exit 0), all by replaying the agent's own test runs, and all 9 resolve the task by its hidden tests: 0 false dones.** The other 3 ended `unchecked_change` (exit 3) and nothing was applied, so they do not resolve. No run ended `not_verified`.
- Median wall time of the verified runs: 98 s. The two Django-16116 runs took 1,000 and 1,410 s; see the sandbox finding below.
- 89 model calls in all, $0.195 list-price equivalent, billed to the Claude plan.
- The unchecked runs had no test run to replay. In two, the agent edited and stopped without running a test (20-23 s). In the third, its only run was the task's test file, which includes a test that also fails on the untouched checkout on Windows. Since these runs, when the repository's tests could not run and the agent ran none, it gets one more round asking it to run the tests that cover its change (fixture-tested, not measured here).

## Findings that changed the code

1. **Editable installs pointed checks at the user's files.** With the repository installed in editable mode, `python tests/runtests.py` in throng's build slot printed `Testing against Django installed in '...\ws\run\repo\django'`: the agent's own runs, and a replay of them, imported the user's unchanged checkout instead of the version being checked. The `dedb622` run on django-16116 replayed such a run. From `2a3c644`, the slot's folder leads `PYTHONPATH` for the agent's commands, replays and detected checks, and the same probe prints the slot's path. On django-14434 the replay then saw the agent's three new tests: 36 passed on the change, 33 on the base.
2. **Whole suites are too slow to be the routine check.** Sphinx's suite (101 test files) did not finish in the engine's 20-minute job limit. Python suites of more than 50 test files now get no routine check, and no `make test` or lint-only fallback.

## Open issues (not fixed here)

Both were fixed after these runs; root cause, fix and measurements: [sandbox-hang-0.6.md](sandbox-hang-0.6.md).

- **A Windows sandbox hang.** Django's migration tests call `black` through `subprocess.run`. Inside throng's standard Windows sandbox that run hangs until the 300 s command limit: two migration tests (`test_makemigrations_check`, `test_makemigrations_conflict_exit`) run in 0.07 s natively and in 1.85 s through throng's `run` with `THRONG_SANDBOX=off`, and time out with the default sandbox. A stack dump puts the wait in Django's `run_formatters` (`subprocess.run([black, ...])`). This caused the long Django-16116 runs and the base replay that timed out. (Later found: black was not starting worker processes; it was retrying a write to its per-user cache that the low-integrity job is denied.)
- **A timed-out check unit is retried.** The engine does not cache a timed-out unit and retries it up to 4 times, so a check that times out can take 4 x 20 minutes.

## Caveats

- 12 runs on 6 development tasks, one or two runs per task. They show that the checks work end to end on real repositories; they are not a benchmark result.
- "Verified by replaying your agent's test run" covers only what the agent's command ran. In 7 of the 9 verified runs the replayed command passed with the same test count on the untouched code (1/1, 31/31, 72/72, 106/106, 53/53, 249/249, 106/106), so it did not test the fix; one more (2a3c644, django-16116) has a base run that timed out, and only django-14434 (36 and 37 on the change, 33 and 34 on the base) ran tests the change affected. The `dedb622` run graded the user's unchanged checkout (finding 1). Each verified change resolved its task, but that is the model's work: these runs show the replay path working end to end, not that a replay catches a wrong fix. The verdict says which source it used (`checks.source`).
- These builds replayed only the agent's passing commands. Later 0.6.0 builds replay every distinct test command the agent ran, passing or failing, and a replay that ran no test the untouched repository also has no longer verifies a change without a passing proof gate. These runs were not repeated with those rules.
- The proof gate did not run in these runs: it covers pytest checks, and none of these repositories had a detected pytest check.
