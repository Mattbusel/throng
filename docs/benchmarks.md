# Benchmarks

An agent that says "done" without a passing build is guessing. These benchmarks measure how often that guess is wrong, and what throng's verification gate changes.

All numbers here come from runs on one Windows PC (24 threads, 32 GB RAM) on Dec 10 2026. Every script, task id, prediction, grading log and transcript is in `bench/`.

__RESULTS__

## What was compared

| Arm | What runs | Who says "done" |
| --- | --- | --- |
| A: Claude Code alone | `claude -p` in a fresh copy of the repo, one session | the agent's own last line (`DONE` or `NOT DONE`) |
| B: throng fan-out | `throng run --provider claude-code --pattern fanout --agents 3 --apply`: three `claude -p` workers in private copies | throng's engine: it re-runs the tests on each worker's final tree; the first verified tree wins, the rest are stopped; nothing is handed back unless verified |

Same in both arms:
- Model: `sonnet` (Claude Code resolved it to `claude-sonnet-5-5`), Claude Max plan through headless Claude Code.
- Task text: the SWE-bench issue, plus "fix it, you may add tests, end with DONE or NOT DONE".
- Tools: Read, Write, Edit, Glob, Grep, Bash. Bash runs read-only commands, file commands inside the repo (Claude Code's acceptEdits mode), and one test command: `swebench-test` in A, `throng grade` in B. Anything else (running Python, `git init`, docker) needs approval, so it is refused. Both test commands run the same script (`bench/swebench/devtest.py`).
- Caps: 50 turns per Claude Code session, 60 minutes per task.
- Claude Code flags: `--setting-sources project` (no user settings, so no user `Bash(*)` allow rule), hooks and plugins off, no MCP servers, no web, no subagents, no CLAUDE.md or auto-memory.

## How the agents run tests

SWE-bench repos need their Linux environment. The test command:
1. Diffs the agent's tree against the task's base tree.
2. Starts a fresh container from the task's image (2 GB memory cap), copies the changed files in, and deletes removed files.
3. Runs the task's own eval script with the hidden-test steps removed: same environment, same editable install, same test command. It runs the existing test files of the issue's area, plus every test file the agent added or changed.
4. Parses results with the official SWE-bench log parser and compares them with the untouched repo. PASS means the tests ran, nothing that passed before fails or goes missing, and no new test fails. Tests that already failed before any change are ignored.

The hidden tests (the task's test patch) are never applied during the run. The agents only learn which test files cover the issue's area, through the test command's output.

In B the command runs through throng's engine as a `throng.toml` check, so identical trees hit the engine's cache and the final verdict on each worker comes from the engine, not from the worker.

## How results were graded

- Official harness: `swebench` 5.0.2 `run_evaluation`, local Docker, on each arm's final patch. Resolved means every FAIL_TO_PASS and PASS_TO_PASS test passes.
- Images: Epoch's optimized SWE-bench images (`ghcr.io/epoch-research/swe-bench.eval.x86_64.<id>`), tagged with the dataset's image names.
- Environment check: the gold patch was graded on every task first.
- An empty patch counts as unresolved. In B that means throng verified nothing and handed nothing back.
- False done = the arm said done and the hidden tests fail.
- Cost-equivalent = tokens x list price from llm-prices 1.8.1 (`bench/results/llm-prices-1.8.1-anthropic.json`). The runs used a Max subscription, so nothing was billed.

## Tasks

20 tasks from SWE-bench Verified, drawn with `random.Random(20261210).sample(sorted(ids), 20)` (`bench/swebench/select_tasks.py`). The ids are in `bench/swebench/tasks.txt`: 10 django, 2 sympy, 2 matplotlib, 2 scikit-learn, 1 sphinx, 1 pylint, 1 pytest.

## Reproduce

Requirements: Docker, Python 3.12, Claude Code logged in, a release build of throng.

```
python -m venv venv && venv\Scripts\pip install -r bench\swebench\requirements.txt
cargo build --release -p throng --bin throng --no-default-features
set SWEB_WORK=C:\sbw
set SWEB_THRONG=<path to throng.exe>
venv\Scripts\python bench\swebench\select_tasks.py            # writes tasks.txt (already committed)
venv\Scripts\python bench\swebench\pipeline.py --run v1        # pull, prepare, gold check, arm A, arm B, grade
venv\Scripts\python bench\swebench\report.py --run v1          # summary.md and summary.json
venv\Scripts\python bench\swebench\export.py --run v1          # SWE-bench submission layout per arm
```

One task, one arm: `venv\Scripts\python bench\swebench\run_task.py --arm A --run v1 django__django-16950`.
Re-grade one arm: `venv\Scripts\python bench\swebench\grade.py --run v1 --arm B`.

`bench/swebench/harness_win.py` runs the official harness unchanged on Windows: it only makes `Path.write_text` write LF, because the harness writes `eval.sh` and `patch.diff` with CRLF on Windows and bash in the container fails on them.

## Limits

- 20 tasks. One run per arm per task. A one-task difference is 5 points.
- SWE-bench Verified is saturated and likely in training data. Use these numbers for the A vs B difference, not as a leaderboard score.
- Both arms see which test files cover the issue's area through the test command's output. Real users usually know that too.
- B uses about three times the model calls of A by design.
- Token counts of B workers stopped before they finished are a lower bound on output tokens (their input and cache tokens are exact).

## Engine benchmark (earlier, same repo)

`docs/bench/engine-5.json` vs `docs/bench/naive-5.json`: 5 agents checking the same Rust workspace (1,770 tests) for 4 rounds. Shared engine: 171 s wall, 1,730 s CPU. Five separate worktrees: 1,037 s wall, 7,659 s CPU. That is 6.0x less wall time and 4.4x less CPU.
