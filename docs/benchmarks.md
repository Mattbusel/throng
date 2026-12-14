# Benchmarks

An agent that says "done" without proof is guessing. These runs measure how often that guess is wrong, and what throng changes.

All numbers come from one Windows PC (24 threads, 32 GB RAM) on Dec 10 2026, run `v2` in `bench/results/v2`. Every script, task id, prediction, grading log and transcript is in `bench/`.

## Results (SWE-bench Verified, 20 random tasks, model sonnet)

| | A: Claude Code alone | C: throng solve | B: throng fan-out x3 | A2: A + proof cmd | B2: B + proof gate |
| --- | --- | --- | --- | --- | --- |
| Tasks run | 20 | 20 | 14 | 14 | 11 |
| Resolved (hidden tests pass) | 14 (70%) | 15 (75%) | 9 (64%) | 9 (64%) | 8 (73%) |
| Said done | 19 | 20 | 14 | 14 | 10 |
| **False done** (said done, hidden tests fail) | **6 of 19 (32%)** | **5 of 20 (25%)** | 5 of 14 (36%) | 5 of 14 (36%) | 2 of 10 (20%) |
| Wall time per task, median | 17 s | 127 s | 52 s | 42 s | 80 s |
| Tokens | 1.04 M | 6.31 M | 2.00 M | 1.81 M | 2.79 M |
| Cost-equivalent | $0.79 | $4.27 | $1.25 | $0.94 | $1.35 |
| Cost-equivalent per resolved task | $0.06 | $0.28 | $0.14 | $0.10 | $0.17 |

Paired on the tasks both arms ran:

| Pair | Tasks | Resolved | False done | Cost-equivalent |
| --- | --- | --- | --- | --- |
| A vs C | 20 | 14 vs 15 | 6 vs 5 | $0.79 vs $4.27 |
| A vs B | 14 | 9 vs 9 | 5 vs 5 | $0.58 vs $1.25 |
| A2 vs B2 | 11 | 7 vs 8 | 4 vs 2 | $0.52 vs $1.35 |
| B vs B2 | 11 | 8 vs 8 | 3 vs 2 | $0.89 vs $1.35 |

What the numbers say:
- Claude Code alone said done on 19 of 20 tasks and was wrong on 6. That is the false-done rate: 32%.
- throng's engine gate on existing tests never rejected a worker that said done (0 of 34 in B, 0 of 76 in C). Workers only say done after the tests pass, and the existing tests do not cover the issue. So B's false done equals A's (5 vs 5 on 14 tasks).
- Picking among several candidates helps a little: C resolved one more task than A and was wrong one fewer time, at 5.4x the cost and about 7x the wall time.
- Requiring proof (a test that fails without the change and passes with it) gave the lowest false-done rate: B2 2 of 10. B2 held back 1 task; its attempt passes SWE-bench's hidden tests but breaks another existing test (`test_evalf_bugs`), so the gate was right.
- "Resolved" is not "safe": B's resolved patch for sympy__sympy-12096 breaks `sympy/core/tests/test_evalf.py::test_evalf_bugs`, which SWE-bench never runs.
- solve's reproduction phase is Rust-only today: 0 reproduction tests kept on 20 Python tasks, 41% of C's cost spent on it. C here is 4 candidates plus selection.
- Small sample: one task is 5 points. Every difference above is 1 to 3 tasks.

Full tables, per-task rows and the B2 rejection notes: `bench/results/v2/summary.md`.

## Arms

| Arm | What runs | Who says "done" | Tasks |
| --- | --- | --- | --- |
| A: Claude Code alone | `claude -p` in a fresh copy of the repo, one session | the agent's last line, `DONE` or `NOT DONE` | 20 |
| C: throng solve | `throng run --pattern solve` (v0.3.0): 2 reproduction agents, then 4 patch agents, then a selection matrix run through the engine | throng: status `verified` | 20 |
| B: throng fan-out | `throng run --pattern fanout --agents 3`: three workers, the first tree the engine verifies wins, the rest are stopped | throng: status `verified` | subset |
| A2, B2: proof mode | A and B with the test command in proof mode: PASS also needs a test that fails without the change and passes with it | as A and B | subset |

B, A2 and B2 ran on part of the set before the plan moved to A and C on all 20 (Claude usage is shared). Each arm is measured on the tasks it finished; pairs are also compared on the tasks both finished.

Same in every arm:
- Model: `sonnet` through headless Claude Code on a Max plan (it resolved to `claude-sonnet-5-5`).
- Task text: the SWE-bench issue, plus "fix it, you may add tests, end with DONE or NOT DONE".
- Tools: Read, Write, Edit, Glob, Grep, Bash. Bash runs read-only commands, file commands inside the repo (Claude Code's acceptEdits mode), and one test command: `swebench-test` in A, `throng grade` in throng's workers. Anything else (running Python, `git init`, docker) needs approval, so it is refused. Both test commands run the same script, `bench/swebench/devtest.py`.
- Caps: 50 turns per Claude Code session, 60 minutes per task.
- Claude Code flags: `--setting-sources project` and `--tools Read,Write,Edit,Glob,Grep,Bash` (no user settings, so a user `Bash(*)` allow rule cannot widen the tools), hooks and plugins off, no MCP servers, no web, no subagents, no CLAUDE.md or auto-memory. throng passes the same flags to its workers through `THRONG_CLAUDE_ARGS` and `THRONG_CLAUDE_MAX_TURNS`.

## How the agents run tests

SWE-bench repos need their Linux environment. The test command:
1. Diffs the agent's tree against the task's base tree (Windows CRLF turned back into LF).
2. Starts a fresh container from the task image (2 GB memory cap), copies the changed files in and deletes removed files.
3. Runs the task's own eval script with the hidden-test steps removed: same environment, same editable install, same test command. It runs the existing test files of the issue's area, plus every test file the agent added or changed.
4. Parses results with the official SWE-bench log parser and compares them with the untouched repo. PASS means the tests ran, nothing that passed before fails or goes missing, and no new test fails.

Old failures are ignored. The untouched repo runs once with a newline added to its README, so the git tree is dirty like every agent's tree (matplotlib's pickle subprocess test only passes on a clean tree). Existing test files outside the issue's area that an agent edits are also run once on the untouched repo, so their old failures are ignored too.

The hidden tests (the task's test patch) are never applied during a run. The agents only learn which test files cover the issue's area, through the test command's output.

In throng arms the command runs through the engine as a `throng.toml` check. Identical trees hit the engine's cache, and the final verdict on each worker comes from the engine, not from the worker.

## How results were graded

- Official harness: `swebench` 5.0.2 `run_evaluation`, local Docker, on each arm's final patch. Resolved means every FAIL_TO_PASS and PASS_TO_PASS test passes.
- Images: Epoch's optimized images (`ghcr.io/epoch-research/swe-bench.eval.x86_64.<id>`), tagged with the dataset's image names. The gold patch resolves every task in this setup.
- An empty patch is unresolved. In a throng arm that means throng verified nothing and handed nothing back. The best unverified attempt is graded separately (`*-unverified`) to count the gate's false negatives; it never counts for the arm.
- False done = the arm said done and the hidden tests fail.
- Cost-equivalent = tokens x list price from llm-prices 1.8.1 (`bench/results/llm-prices-1.8.1-anthropic.json`). It matches the `total_cost_usd` Claude Code reports. The runs used a Max subscription, so nothing was billed.

## Tasks

20 tasks from SWE-bench Verified: `random.Random(20261210).sample(sorted(ids), 20)` (`bench/swebench/select_tasks.py`), ids in `bench/swebench/tasks.txt`. 10 django, 2 sympy, 2 matplotlib, 2 scikit-learn, 1 sphinx, 1 pylint, 1 pytest.

## Reproduce

Needs Docker, Python 3.12, Claude Code logged in, and a release build of throng.

```
python -m venv venv && venv\Scripts\pip install -r bench\swebench\requirements.txt
cargo build --release -p throng --bin throng --no-default-features
set SWEB_WORK=C:\sbw
set SWEB_THRONG=<path to throng.exe>
venv\Scripts\python bench\swebench\select_tasks.py                    # writes tasks.txt (committed)
venv\Scripts\python bench\swebench\pipeline.py --run v2 --arms A C     # pull, prepare, gold check, arms, grade
venv\Scripts\python bench\swebench\report.py --run v2                  # summary.md, summary.json
venv\Scripts\python bench\swebench\export.py --run v2                  # SWE-bench submission layout per arm
```

- One task, one arm: `venv\Scripts\python bench\swebench\run_task.py --arm C --run v2 django__django-16950`.
- Re-grade one arm: `venv\Scripts\python bench\swebench\grade.py --run v2 --arm A`.
- `bench/swebench/harness_win.py` runs the official harness unchanged on Windows. It only makes `Path.write_text` write LF: on Windows the harness writes `eval.sh` and `patch.diff` with CRLF and bash in the container fails on them.

## Limits

- 20 tasks, one run per arm per task. One task is 5 points.
- SWE-bench Verified is saturated and likely in training data. Read the numbers as differences between arms, not as a leaderboard score.
- The agents see which test files cover the issue's area through the test command's output. Real users usually know that too.
- throng arms make several model calls per task by design (B: 3 sessions, C: 6).
- Output tokens of workers stopped before they finished are a lower bound (input and cache tokens are exact).
- A on 14 tasks and B, A2, B2 come from the first pass (`v1`); A and C on the other tasks ran in the second pass with the same settings. Throng arms used the lane-g build (v0.3.0 plus the two env flags above).

## Verified cost ladder vs Claude Code (LiveCodeBench v6, AtCoder, Dec 14 2026)

One question: does a cheap model with throng's check finish more tasks, at lower cost and with fewer false "done"s, than Claude Code on sonnet alone?

All runs use `throng eval` with 30 AtCoder medium and hard problems (stdin/stdout) from LiveCodeBench `code_generation_lite` test6.jsonl (Jan to Apr 2025). The selection is fixed by seed 20261214 in `bench/eval/lcb/build.py` (12 medium, 18 hard; ids in `bench/eval/lcb/tasks.txt`). Hidden tests are the dataset's private and public tests, about 43 per problem. Public tests are the statement's samples. Every arm gets the same prompt, the same 40-turn cap, a 1,200 s session cap and a $3 list-price budget per task. Claude Code runs with `--setting-sources project`. Models: `claude-code/haiku` and `claude-code/sonnet` on a Claude subscription. "$" is the `total_cost_usd` Claude Code reports, at list price; nothing was billed. All runs are on one Windows PC, one trial per arm.

| arm | pass (hidden tests) | said done | false done | $/task | $/pass | p50 s |
|---|---|---|---|---|---|---|
| Claude Code + sonnet (`agent:40`) | 24/30 (80.0%) | 30 | 6/30 (20.0%) | 0.0320 | 0.0400 | 13 |
| Claude Code + haiku (`agent:40`) | 29/30 (96.7%) | 30 | 1/30 (3.3%) | 0.0087 | 0.0090 | 33 |
| throng `ladder:40` (haiku, then sonnet) | 26/30 (86.7%) | 30 | 4/30 (13.3%) | 0.0086 | 0.0099 | 33 |
| throng `ladder-stress:40`, first version (60 s kit cap) | 26/30 (86.7%) | 30 | 4/30 (13.3%) | 0.0104 | 0.0120 | 49 |
| throng `ladder-stress:40` (cases bounded at 40 s) | 28/30 (93.3%) | 30 | 2/30 (6.7%) | 0.0106 | 0.0114 | 67 |

Paired with Claude Code + sonnet on the same 30 tasks: `ladder-stress` won 4 and lost 0 (sign test p = 0.125). It had 2 false "done"s to sonnet's 6, at $0.32 against $0.96 in total. That is 3.5x less per task passed.

What the numbers say:
- Against Claude Code on sonnet, the verified ladder passed more tasks (4/0), said "done" wrongly a third as often, and cost about a third as much. The pass and false-done differences are 2 to 4 tasks out of 30; they are not significant at this size. The cost difference holds on every arm.
- Against Claude Code on haiku alone, no arm showed a gain on this suite. Haiku solved 29 of 30, and it is the ladder's first rung. The ladder rows differ from the haiku row by 1 to 3 tasks, which is within run-to-run variation of the same first rung. On these problems, the cheap model was the strong one.
- Sample tests are weak verifiers. In the plain `ladder`, every haiku answer passed the samples, so it never escalated. All its false "done"s were wrong answers on hidden edge cases.
- In `ladder-stress`, the brute-force kit was trusted on 22 of 30 tasks. On the other 8, one brute-force call ran past the 90 s cap. On one task it rejected haiku's sample-passing answer, and sonnet's answer passed both the kit and the hidden tests. The other two false "done"s were one task whose kit was trusted but missed the bug, and one whose kit timed out.
- Run 1 (`bench/results/lcb-1214/lcb-1214-*`) is kept but is not comparable. The checker ran Python with `-I`, which hides user site-packages, while the session prompt offers numpy. Answers that imported numpy failed, and sonnet used numpy most (53% pass in that run). The checker now uses `-E` (commit 89f922a). All rows above come from the fixed checker.

Results, run configs and summaries: `bench/results/lcb-1214/` (`head-to-head.md` is the table above, from `bench/eval/lcb/h2h.py`). Reproduce:

```
python bench/eval/lcb/build.py test6.jsonl <suite_dir>
throng eval run --suite <suite_dir> --models claude-code/sonnet --arm agent:40 --budget-usd 3 --session-timeout-s 1200 --parallel 3 --out runs/sonnet
throng eval run --suite <suite_dir> --models claude-code/haiku --arm agent:40 ... --out runs/haiku
throng eval run --suite <suite_dir> --models claude-code/haiku,claude-code/sonnet --arm ladder-stress:40 ... --out runs/ladder-stress
throng eval compare runs/sonnet runs/haiku runs/ladder-stress
```

Limits: 30 tasks, one trial per arm, one machine. Hidden-test timeouts (10 s per test) depend on machine load. LiveCodeBench problems may be in training data. Problems that accept several valid outputs would make the stress check reject a right answer; none were seen here.

### Same ladder on SWE-bench Verified (Dec 14 2026, short run)

This is the harder, repository-level check: the first 5 tasks of `bench/swebench/tasks.txt` (1 sympy, 1 matplotlib, 3 django), 2 trials each, graded with the official harness (`swebench` 5.0.2). The arms were Claude Code + sonnet (A), Claude Code + haiku (AH) and throng's ladder (L). L is `throng run --pattern fanout --agents 2 --escalation adaptive --ladder claude-code/haiku --ladder claude-code/sonnet`, with the check in proof mode: a change needs a test that fails without it and passes with it. Every arm had the same task text, a 50-turn cap and a 60-minute cap. The L check drives Docker, so it ran with `THRONG_SANDBOX=off`.

| arm | resolved | said done | false done | cost-equivalent | $ per resolved |
|---|---|---|---|---|---|
| Claude Code + sonnet | 4/10 | 10 | 6/10 | $0.35 | $0.087 |
| Claude Code + haiku | 6/10 | 10 | 4/10 | $0.10 | $0.017 |
| throng ladder (haiku, then sonnet; proof gate) | 5/10 | 9 | 4/9 | $0.33 | $0.066 |

What it says, without spin:
- Against Claude Code on sonnet, the ladder resolved one more (2 wins, 1 loss), said "done" wrongly less often (4 of 9 vs 6 of 10), and cost the same.
- Against Claude Code on haiku, the ladder did not win. Haiku's proof-gated changes passed throng's check on 9 of 10 runs, so the ladder escalated once. Two of those verified changes still failed the hidden tests: a reproduction test the agent writes itself does not prove the issue is fixed. The extra cost is the explorer and the proof runs.
- Ten runs is small: one task moves a rate by 10 points. Results: `bench/results/swebench-ladder-1214/` (grades, records, patches); table from `bench/swebench/h2h_ladder.py v3t1 v3t2`.

### Independent verifier on SWE-bench Verified (Dec 14 2026, partial run, stopped early)

The arm LV is the ladder (L) plus `--verifier claude-code/sonnet`. Sonnet writes acceptance tests from the issue text alone, alongside wave 1 and blind to every fix. The tests are used only if they fail on the untouched repo. A worker change that passes its own proof-mode check must also pass them. The plan was 15 tasks x 2 trials. The run was stopped by a change of priorities after the first 6 tasks of `bench/swebench/tasks.txt` (2 trials each). The A, AH and L rows for the first 5 tasks reuse the `swebench-ladder-1214` records (same settings). Everything was graded with the official harness.

| arm | resolved | said done | false done | cost-equivalent | $ per resolved |
|---|---|---|---|---|---|
| Claude Code + sonnet | 4/12 | 12 | 8/12 (67%) | $0.40 | $0.101 |
| Claude Code + haiku | 6/12 | 12 | 6/12 (50%) | $0.11 | $0.019 |
| throng ladder (proof gate) | 5/12 | 11 | 6/11 (55%) | $0.35 | $0.070 |
| ladder + independent verifier | 5/12 | 11 | 6/11 (55%) | $1.08 | $0.215 |

What it says:
- No measured gain. LV matched L on resolved (1 win, 1 loss) and on false "done", at about 3x the cost. It did not beat Claude Code + haiku.
- The verifier's tests reproduced the issue on 12 of 12 runs. They rejected 2 changes that had passed their own proof check: on sympy-12096 it caught a real regression (`test_evalf_bugs`), and the escalated fix resolved the task. But they accepted 6 changes that still fail the hidden tests: blind tests from the issue text missed the same edge cases.
- Twelve runs is small. The verifier stays off by default (`core::default_verifier`).

Results: `bench/results/swebench-indep-1214/` (records with the `acceptance` report, patches, grades); table from `bench/swebench/h2h_ladder.py swebench-indep-1214/t1 swebench-indep-1214/t2`.

## Engine benchmark (earlier, same repo)

`docs/bench/engine-5.json` vs `docs/bench/naive-5.json`: 5 agents checking one Rust workspace (1,770 tests) for 4 rounds. Shared engine: 171 s wall, 1,730 s CPU. Five separate worktrees: 1,037 s wall, 7,659 s CPU. 6.0x less wall time, 4.4x less CPU.

## Evolve

`bench/evolve/` holds reproducible `throng evolve` benchmarks on public AlphaEvolve problems. The first is `circle_packing/`: pack n = 26 or n = 32 circles in the unit square to maximize the sum of radii. Each problem directory has a statement (`problem.md`), a stdlib-only seed (`program.py`), a pure-Python evaluator (`evaluator.py`) and `BASELINES.md` with the published numbers.

Reproduce (one run per call; needs Python 3 and a configured model):

```
bench/evolve/run.sh circle_packing 26 anthropic/claude-sonnet-4-5,ollama/qwen3.5:9b 200 1
bench\evolve\run.ps1 circle_packing 32 anthropic/claude-sonnet-4-5 200 1
```

Arguments: problem, n, models, sample cap, seed (passed to `--rng-seed`). Each run writes `bench/evolve/results/<problem>-<n>-<date>.json` with best score, validity, samples to best, total samples, cost, per-model table, wall-clock, throng version, git sha and the path of the best program (copied next to it).

How the comparison is scored:

- Same validity rule for everyone: n circles, all inside the square and no overlap, exact (tolerance 0, ShinkaEvolve's rule; OpenEvolve allows 1e-6, reproducible with `--tol 1e-6`). A layout valid at 0 is valid under every published evaluator. The evaluator's difference to the published OpenEvolve and ShinkaEvolve evaluators, if any, is noted in `bench/evolve/circle_packing/BASELINES.md`; read it before comparing.
- Report samples and cost next to the score. A score without its sample count and dollar cost is not comparable.
- Report every run. Never publish only the best of several runs: put all result files (different seeds included) in the table, with the mean and the spread.
- Published baselines are marked unverified in `BASELINES.md` until checked against their source.

### Results: circle packing, 26 circles

| System | Sum of radii | Tries | Compute cost |
|---|---|---|---|
| AlphaEvolve (Google DeepMind, Gemini) | 2.635863 | not published | not published |
| throng evolve 0.4 (Claude Haiku and Sonnet on a Claude subscription) | 2.635743 | 150 | $1.12 at API list price |

throng's packing is 99.995% of AlphaEvolve's, checked exactly (no tolerance). The packing itself is in [bench/evolve/results/circle_packing-26-e1-run1.json](../bench/evolve/results/circle_packing-26-e1-run1.json): 26 circles anyone can check. Every run is listed in that folder, including the ones that scored lower.

### Kernels

`bench/evolve/kernels/` tests whether throng's verified evolutionary loop produces faster correct GPU kernels than single-turn generation, on the same GPU and the same model. KernelBench-Verified reported 0.88x geomean speedup for the best single-turn model and tested no agent loop; this benchmark measures both arms ourselves instead of comparing with that number.

**Tasks.** 20 level-1 and 10 level-2 [KernelBench](https://github.com/ScalingIntelligence/KernelBench) tasks (MIT, vendored in `vendor/kernelbench/`, see `SOURCE.txt` and `NOTICE-throng.txt` for the one change: the openai/litellm imports are removed). The subset is fixed in `tasks.txt`: the first k files of a level ordered by sha256 of `20260101:<file name>`. Each task is marked `dev` or `test` by sha256 of its file name (even last byte = dev, odd = test). Tune prompts, mutation settings and architecture on dev only; run `--split test` for the final report. `select_tasks.py` regenerates `tasks.txt` and `seeds/` (the seed of each task is the task with `Model` renamed `ModelNew`, a correct 1.0x baseline).

**Evaluator** (`evaluator.py`, the `throng evolve` evaluator; prints `{"score","valid","metrics","feedback"}`). Score is the speedup if the candidate is correct, else 0. Checks, first failure is the feedback:

- no CUDA GPU: `valid=false`, feedback `no CUDA GPU`.
- static: the vendored KernelBench `kernel_static_checker` rules (code bypass, timing patches, thread/stream injection, lazy eval, precision downgrade, torch compute ops, the backend's kernel check) plus AST rules: no try/except fallback, no use of the reference `Model`, a real Triton or `load_inline` kernel, no torch ops or `torch.nn.functional` in `forward`.
- KernelBench `eval_kernel_against_ref` (compile, run, correctness on 3 random seeds, fp32, atol = rtol = 1e-2), then the hardened inputs (all float inputs x3, x0.01, negated), inputs not mutated, the reference output buffer poisoned with NaN before the candidate runs (no reuse of freed reference outputs), the reference never called by the candidate.
- all GPU work on the default stream (profiler trace), and no more than half of the GPU time in cuBLAS/cuDNN/ATen kernels (level 2: ATen only, so the conv/GEMM layer may stay in PyTorch while the rest is fused).
- timing: CUDA events, warmup, median of N runs, reference timed the same way in the same process, alternating rounds.

The three vendored adversarial kernels (and python equivalents of the same hacks) are rejected: `python -m pytest bench/evolve/kernels/tests` (skipped without a GPU; the compile-and-run part needs nvcc and ninja).

**Arms.** (a) single-turn: one model call with a KernelBench-style prompt (`single_turn.py`), evaluated once. (b) `throng evolve` from the seed with the same model(s), `--max-samples 32` per task by default. Both final candidates are scored by the same evaluator with the same settings (`--trials 100`), so the evolve arm's number is a fresh measurement, not the noisy score it was selected on. Single-turn uses the first model of `--models`; use one model for the headline comparison.

**Reproduce** (needs a CUDA GPU, Python with torch, triton, pydantic and requests, a configured model; `nvcc`+`ninja` only for CUDA kernels):

```
bench/evolve/kernels/run.sh --models claude-code/sonnet --split dev --max-samples 32
bench\evolve\kernels\run.ps1 --models claude-code/sonnet --split test
```

Env: `THRONG` (binary), `THRONG_KERNEL_PY` (python, default `python`), `THRONG_LLM_CMD` (optional command for the single-turn call; otherwise claude-code/, anthropic/ and ollama/ models are called directly). Output: `bench/evolve/results/kernels-<date>.json` and `.md` with, per task, correct and speedup of each arm, samples and cost, then per arm the geomean speedup, fast_1, GPU name, torch/triton versions and the throng sha.

**Conventions.** `geomean_speedup` is over all tasks, an incorrect kernel counts 1.0 (you would keep the PyTorch reference); `geomean_correct` is over the correct tasks only; `fast_1` is the share of all tasks that are correct and faster than the reference (incorrect counts 0). A task that runs out of GPU memory is incorrect for both arms: level-1 tasks are large (several GB per tensor), so a 12 GB GPU cannot run all of them; the table shows which.

**Rules.**

- Report every run, with the GPU named: put every result file (different seeds, dev and test) in the table, not only the best.
- Speedups are only meaningful on the hardware that measured them. Never compare a result with a number from a different GPU as if they were equal, and do not compare with KernelBench-Verified's 0.88x except as context.
- The test split is reported once the settings are frozen; results tuned on test are not reported as test.
- Report samples and cost next to each speedup.

No results are published here yet: no full run has been made.
