# throng eval

Runs strategies ("arms") over benchmark suites under matched budgets and writes
results that can be re-checked.

```
throng eval run --suite <dir> --arm single --arm sc:5 --models ollama/qwen3.5:9b,claude-code/haiku \
    [--trials N] [--budget-calls K] [--budget-tokens T] [--limit N] [--tasks id,..] \
    [--budget-usd X] [--cluster-model M] [--session-timeout-s S] \
    [--parallel P] [--out <dir>] [--seed S] [--max-output-tokens M]
    [--decision <id> --decide-slug <slug>] [--root <dir>] [--resume]
throng eval sweep --suite <dir> --arm-template sc-agent:{k} --k 1,2,4,8,16 --models <m,..> \
    [--budget-usd-per-session X] [other run flags]
throng eval rescore --suite <dir> --task <id> --output <output_file>
throng eval report <out>
```

## Suites

A folder with `suite.toml` and `tasks.jsonl`.

```toml
name = "aime-mini"
version = "1"
checker = "exact-int"   # exact-int | exact-str | choice | python-io | python-func | command
split = "dev"           # dev | val | test (held out); missing means dev
prompt_template = "Solve:\n{prompt}"
answer_format = "End with a line: ANSWER: <n>"
timeout_s = 30
license = "..."
source_url = "..."
source_blake3 = "..."
# command = "python check.py"   # checker = "command" only
```

Each line of `tasks.jsonl`: `{"id", "prompt", "answer"?, "tests"?, "public_tests"?, "entry_point"?}`.

| checker | pass when |
|---|---|
| `exact-int` | the last `\boxed{..}` or `ANSWER: <n>` line equals `answer` as an integer |
| `exact-str` | the same final answer (or the whole text) equals `answer` after trimming, lowercasing and collapsing spaces |
| `choice` | the chosen letter (A-J) equals `answer` |
| `python-io` | the last ` ```python ` block prints each test's tokens: `tests = [{"stdin", "stdout"}]`; `score` is the share passed |
| `python-func` | the block followed by the `tests` code exits 0 after running all of it (`check(<entry_point>)` is added when `tests` defines `check` without calling it) |
| `command` | the script, run in the suite folder with the stored output file's path as last argument, prints `{"score": x, "pass": bool}`; the answer is the file's `answer_text` |

`tests` and `answer` are hidden: arms get the task without them. `public_tests`
may be used by arms.

Python runs with `python -E` in a fresh temp folder (environment variables
ignored; user site packages visible, so an answer may import what the session
prompt names, such as numpy), inside a job that kills
the whole process tree on timeout, with proxy and credential variables removed.
This is **not** a network or file system sandbox; run untrusted suites and
models in a container or VM. `THRONG_PYTHON` picks the interpreter.

## Arms

* `single`: one call to the first model.
* `sc:<k>`: k samples, round-robin over the models, majority vote on the
  extracted answer. Ties go to the earliest sample.
* `bon:<k>`: k samples; on code tasks the first that passes all
  `public_tests`, otherwise the majority.

* `agent[:<max_turns>]`: one session of the native-harness baseline (below),
  `max_turns` 60 unless given.
* `sc-agent:<k>`: k `agent` sessions, round-robin over the models; their final
  answers are clustered and the answer is the earliest response of the largest
  cluster. Compare every multi-session arm with this at the same spend.
* `ladder[:<max_turns>]`: a verified cost ladder. The rungs are `--models` in
  order, cheapest first (`claude-code/haiku,claude-code/sonnet`; a model may
  repeat). Each rung is one `agent` session. throng runs the rung's answer on
  the task's `public_tests`; a pass is the answer, a failure moves to the next
  rung with the failed program and the first failing test (input, expected,
  actual) added to the prompt. When no rung passes, the arm hands back no
  answer rather than code it has seen fail. Without public tests the first
  rung's answer is returned unverified (the transcript says so). Passing the
  public tests is not proof: an answer can pass them and fail the hidden ones.
* `ladder-stress[:<max_turns>]`: `ladder` plus a stress check on `python-io`
  tasks. On the first answer that passes the public tests, the cheapest model
  is asked once for a stress kit: `gen(rng)` (one small random input) and
  `brute(inp)` (an obviously correct, slow reference). The kit is trusted only
  if `brute` reproduces every public test; then the answer must also match
  `brute` on up to 30 generated inputs (a slow brute force keeps the cases it
  finished in 40 s, at least 5), or the check fails with the counterexample
  and the ladder moves on. An untrusted or broken kit is skipped and named in
  the transcript. Output with several valid answers ("print any") can make the
  stress check reject a right answer.
* `refute:<k>`, `claims:<k>`, `collective:<k>`: candidate collective
  architectures, each described below. They are hypotheses to benchmark against
  `agent` and `sc-agent:<k>` at matched spend, not established improvements.

* `fsamp:<k>` and `fsamp-eg:<k>`: formula search for symbolic-regression tasks
  (`public_tests = {vars, points}`), k sequential calls each. Candidates are
  parsed, free constants `c0..` fitted (Nelder-Mead) and kept in a MAP-Elites
  grid; the model sees the best elites. `fsamp-eg` also puts every candidate in
  an `egg` e-graph and rejects semantic duplicates before evaluation, naming
  them as already tried; `fsamp` skips only literal repeats. A hypothesis
  (`bench/integrations/combo-egraph-qd-archive.json`), decided by `throng decide`.

New arms implement `eval::Arm` and call `eval::register_arm` in their own file.
They reach models only through `ArmCtx::call`, which counts every call and
token and refuses calls past the budget.

## Agent sessions

A session gets the task prompt plus: "You can run Python 3 with sympy, numpy,
scipy, networkx, mpmath, pandas and z3 in your working folder. There is no
internet access. End your reply with the final answer." throng does not install
those packages; they must be importable by the `python` on PATH.

On `claude-code` models a session is one headless Claude Code run in an empty
temporary folder (`claude -p --output-format json --verbose`), with the tools
`Read`, `Write`, `Edit`, `Glob`, `Grep`, `Bash(python:*)` and
`Bash(python3:*)`; CLAUDE.md files, memory, background tasks, plugins, hooks,
MCP servers and slash commands are off. Permission rules in your own Claude Code
settings still apply and can widen this; set
`THRONG_CLAUDE_ARGS="--setting-sources project"` to leave them out.

On every other provider a session is throng's agent loop with one tool,
`python`, which runs code in the session's temporary folder (files stay between
calls), stops it after 120 s and returns stdout and stderr clipped to 8,000
characters. The first reply without a tool call is the answer.

The `python` tool and Claude Code's Python are **not** network or file system
sandboxes; the "no internet" sentence is an instruction, not enforcement.

`--session-timeout-s` (default 2700) kills a session and its process tree. A
timed-out Claude Code session reports no usage, so its row understates spend;
the output file says so. A session that runs out of turns keeps its spend and
usually has no answer.

### Containing scripts

The scripts a session writes and runs (also those of `throng run` workers)
are contained, the same way for every arm, so arms are compared under the same
limits:

* The session and every process it starts run in one OS job. On Windows that
  is a job object with kill-on-close and a memory cap per process and per job;
  ending or timing out the session, or closing throng, kills every descendant,
  including a real interpreter started through a launcher such as the
  WindowsApps `python3` alias. On Unix the session leads its own process group
  (killed with it) and each process gets an `RLIMIT_DATA` cap (Linux and
  macOS; no cgroup).
* The cap is 8 GB; `THRONG_SCRIPT_MEM_GB` changes it (a positive number). A
  process that tries to commit more is refused the memory, so a runaway script
  fails instead of exhausting the machine; the session continues. The `python`
  tool of non-Claude-Code sessions has the same cap.
* The session's `TEMP`, `TMP` and `TMPDIR` are `.throng/tmp` inside its
  folder, deleted when it ends, not the shared system temp.
* When `THRONG_PYTHON` is set, its directory is first on `PATH`, and
  `python` and `python3` both resolve to it (a launcher is written for a name
  that directory lacks), instead of the system alias.

Cap hits are counted in each results row as `metrics.script_killed_mem` and in
each session record as `script_killed_mem`. Windows reports them; on Unix the
count is always 0 because the kernel gives no notification.

Output files hold the transcript: every model call and tool run, or for Claude
Code the session's messages, with calls (turns), tokens and cost.

## Reasoning effort

Claude Code's `--effort <low|medium|high|xhigh|max>` is a recorded setting, not
a CLI default. A claude-code model spec may carry it as a suffix:
`claude-code/opus@high`, `claude-code/sonnet@max`. `--effort <level>` on
`throng eval run` and `sweep` is the default for every claude-code model in
`--models` without a suffix; `THRONG_CLAUDE_EFFORT` is the default below that.
Every claude-code call (the single-call lane, eval agent sessions, collective
arms, swarm workers) passes `--effort` when a level is set. A level that is not
one of the five, or a suffix on any other provider, is refused.

The effective level is part of the model name, so `run.json`, every results
row's `models` and the summary show `claude-code/opus@high`; rows at different
levels are different evidence and resume refuses to mix them. Each agent
session record also carries `effort`, and the summary has an `output
tokens/task` column so effort differences are visible. Compare against published
baselines (MathArena runs Opus 5.5 at high, Fable 5.2 at max) at the same
level, then measure maximum capability separately through swarm scaling.

## Answer clustering

`eval::cluster::cluster` groups final answers (the boxed or `ANSWER:` value,
else the last line). Equal strings, ignoring spacing and common LaTeX spelling
differences, are grouped first. The remaining groups are compared pair by pair
with one model call each: "Are these two final answers to the same question
mathematically equivalent? Reply EQUIVALENT or DIFFERENT." Unequal integers,
different choices and different programs are not asked about. The judge is
`--cluster-model`, by default the model of `--models` with the lowest list price
(local models count as free). These calls count against the arm's budget and are
in its transcript. The larger cluster wins; a tie goes to the earliest sample.

## Executed evidence

The three collective arms use the same agent sessions and answer clustering as
`agent` and `sc-agent:<k>`. throng executes every script they take from a
reply, with `python -I` in a fresh temporary folder, a 120 s timeout and proxy
and credential variables removed (not a network sandbox, see above). The exit
code and output throng saw are recorded; what a model says its script printed
is never evidence. An evidence item is `{kind: "counterexample" | "check" |
"refutation-failed", claim, script, stdout, exit_code, passed}`. The arms need
`python`. The transcript records each session's role and model, every model
call, every executed script and every decision. Under a budget their sessions
run one at a time and none starts once it is spent; the arm then decides with
what it has.

## Arm `refute:<k>`: adversarial refutation

1. k solver `agent` sessions, round-robin over the models.
2. Their answers are clustered.
3. Each of the largest min(3, clusters) candidates gets one refuter session in a
   fresh context, on a different model from that candidate's solver when more
   than one model is given. It gets the problem, the answer and the argument,
   and must end with a Python script or reply `NO REFUTATION FOUND`.
4. A candidate is refuted only by a script that exits 0 and prints a line
   starting `REFUTED:`. Prose, a failing script or a silent one refute nothing.
   Whether the script really demonstrates the failure is up to its author:
   throng checks that it ran and what it printed, not its logic.
5. The largest unrefuted cluster wins. If every candidate is refuted, one repair
   round runs max(1, k/2) solvers with the verified counterexamples, and the
   answer is picked by (unrefuted, cluster size).

A task whose prompt starts "Try to prove" is a proof task: solvers end with
`VERDICT: PROVED` or `VERDICT: DISPROVED`, and refuters attack the statement
itself. After a verified counterexample the response says the statement as
written is false, with the script, its output and the nearest true statement a
solver proposed, if any; every claimed proof counts as refuted.

The response ends with an "Evidence" section: each executed script's claim, exit
code and last output line.

## Arm `claims:<k>`: executable claim graph

1. k solver sessions end with their answer and a `CLAIMS` block: 2-6 claims (at
   most 6 are read), each with a self-contained Python check that exits 0 iff
   the claim holds.
2. throng runs every check. A solver with failed or crashing checks gets one
   revision: a new session on the same model with its previous reply, the exit
   codes and the output. A revision without claims is ignored.
3. Answers are clustered. A cluster weighs the sum over its members of passed /
   total checks (no claims: 0); ties go to the larger cluster.
4. The response is that of the top cluster's best-checked member, without its
   CLAIMS block, followed by its verified claims.

## Arm `collective:<k>`: reliability-weighted consensus

`refute:<k>` with votes weighted per model. A model's weight is its pass rate
under a Beta(1, 1) prior for the task kind (`eval-answer`, `eval-code` or
`eval-proof`) in throng's outcome table (`outcomes.jsonl` under `THRONG_HOME`,
default `~/.throng`, plus project ladders), so models without a record weigh the
same. A cluster weighs the sum over its members. The transcript gives the
weights used. After each task, every solver whose answer was examined appends
one outcome: passed if its cluster survived refutation. Answers no refuter saw
record nothing.

Reliability carries across tasks and runs, so results depend on task order and
on what the outcome table already held, and resuming a run does not restore it.
Use a fresh `THRONG_HOME` (with your model registry) per benchmark run to start
from uniform weights. "Survived refutation" is not "correct": hidden answers are
never used.

## Matched resources

Every arm gets the same tasks, models, budgets and per-task seed, and the arms
take turns. Concurrency per provider defaults to ollama 1, claude-code 2,
others 4. `latency_s` is the arm's wall time on a task, so it includes waiting
for a slot; use `--parallel 1` to compare latencies.

A token budget is checked before each call, so the last call can overshoot by
its prompt; its output is capped to what was left. Under a token budget samples
are drawn one at a time.

`--budget-usd` is a list-price budget per arm, task and trial. No new call or
session starts once the spend has reached it, so the last one can overshoot.
Under any budget, `sc-agent` and the collective arms run their sessions one at
a time.

`cost_usd` is Claude Code's `total_cost_usd` on the claude-code lane and the
list price (llm-prices) of the reported usage elsewhere; local models cost 0.

## Output

In `--out` (default `.throng/eval/<suite>`):

* `outputs/<arm>/<task>-<trial>.json`: answer, usage and the transcript of
  every call (characters not allowed in file names are replaced, with a hash).
* `results.jsonl`: one row per arm, task and trial: `run_id, suite, task, arm,
  trial, models, metrics {pass, score, calls, tokens_in, tokens_out, cost_usd,
  latency_s, refused, refused_sessions, script_killed_mem, answered}, failure?, output_file, output_blake3, rescore_command, commit`.
  `tokens_in` includes cache reads and writes.
* `run.json`: suite hash, arms, models, budgets, seed, version, commit, start and end.
* `summary.md`: per arm n, pass rate with its 95% Wilson interval, paired
  win/loss against the first arm with an exact two-sided sign test, mean tokens
  and dollars per task, dollars per solved task, p50/p90 latency, calls per task,
  `answered` (rows where the arm handed back an answer the checker can read: for
  code, a python block; the arm said "done") and `false done` (answered rows
  that fail the hidden check, of answered rows).
  A "Matched comparisons" section then gives, for each pair of arms over the
  runs both have, pass rates and mean dollars per task, and marks the pair
  `UNMATCHED` when one spent more than 1.1x the other.
* `errors.jsonl`: runs that failed transiently (network errors, HTTP 429/5xx,
  provider timeouts, process spawn failures). They get no row, so running the
  same command again retries them. Check this count before comparing arms.

## Terminal failures

A failed run is terminal when a retry would fail the same way, and then it is an
outcome with a normal row, so no arm silently loses a task:

* `refusal`: a provider or Claude Code refusal or safeguard block (a message
  containing "safeguards flagged", "violates", "usage policy" or "refus", or a
  provider stop reason of refusal). A refusal is never retried with changed
  wording.
* `context`: a context-length error.
* `budget`: a session that exhausted its budget or turns without an answer.
* `arm`: an arm-level error that repeats, such as a checker crashing on a
  well-formed output.

The row has `metrics.pass` 0, `score` 0, the calls, tokens and cost actually
spent, and `"failure": {"kind", "message"}` (the first 500 characters).
`metrics.refused` is 1 for a refusal and 0 otherwise; every row carries it, so
decide specs can use it. `output_file` holds the transcript and the error.
Resume skips these rows. `throng eval rescore` on such an output file reports
pass 0 without calling the checker.

Inside `sc-agent`, `refute`, `claims` and `collective`, a refused session is
noted in the transcript and the arm continues with the other sessions;
`metrics.refused_sessions` counts them. The task fails with a `refusal` row only
when no session answered and at least one was refused.

`summary.md` has a refusals column per arm: refused rows / refused sessions.
Refused rows count as failed attempts in the pass rate.

Running again with the same `--out` skips finished rows. A different suite,
model list, budget, cluster model, session timeout or seed is refused.

If some calls of a sampling arm fail, the arm answers from the rest and the row
is still written; `call_errors` in its output file says how many failed.

## Held-out suites

Architecture search and tuning use `dev` suites; `val` confirms. A suite with
`split = "test"` is held out, and `run` refuses to start it unless:

* `--decision <id> --decide-slug <slug>` are given, and the gate
  ([decide.md](decide.md)) passes under `--root` (default `.`) for the tag
  `heldout:<suite name>:<arm>` of **every** `--arm`. `<arm>` is the name the
  results use (`agent:60` is `agent`). The refusal names the failed check
  (`decision`, `record`, `evidence`, `replay`, `tag`, `revoked`,
  `revocation`). An adopted candidate authorizes the tags it was added with:
  `throng decide arm <slug> sc-agent:4 ... --tag heldout:<suite>:sc-agent:4`.
* it covers the whole suite. `--tasks` and `--limit` are refused, except with
  `--resume` when `--out` already holds a run of this suite.

`run.json` records `decision` and `decide_slug`; a run under another decision
needs another `--out`. `rescore` and `report` are not restricted.

The lock stops accidental use, not a determined one: it does not count earlier
test runs (running each final configuration once is up to you), and whoever can
edit `suite.toml` or the decision files can get around it.

## Scaling sweep

Matched budgets (above) compare arms at equal spend. `sweep` measures the other
thing: what one arm reaches as it is scaled. It runs `--arm-template` with
`{k}` replaced by each value of `--k` into `<out>/k<k>/` (an ordinary run
folder), over the same tasks and seed. `--out` defaults to
`.throng/eval/<suite>-sweep`.

`--budget-usd-per-session X` gives the run at size k a `--budget-usd` of k*X per
task, so it cannot be combined with `--budget-usd`. Other budgets are the same
at every k. On a held-out suite the gate must pass for every k before any of
them starts.

`<out>/sweep.json` and `sweep.md` give per k: n, runs missing because they
failed, pass rate with its 95% Wilson interval, and mean dollars, tokens and
wall time per task. When the suite folder has `baselines.json`
(`{"models": {name: {"score", "runs", "cost_usd"}}}`), each published single
model is listed in the same table with `cost_usd / runs` as dollars per run.
Those were measured by their publisher on the full problem set, not here.
