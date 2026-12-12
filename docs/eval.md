# throng eval

Runs strategies ("arms") over benchmark suites under matched budgets and writes
results that can be re-checked.

```
throng eval run --suite <dir> --arm single --arm sc:5 --models ollama/qwen3.5:9b,claude-code/haiku \
    [--trials N] [--budget-calls K] [--budget-tokens T] [--limit N] [--tasks id,..] \
    [--parallel P] [--out <dir>] [--seed S] [--max-output-tokens M]
throng eval rescore --suite <dir> --task <id> --output <output_file>
throng eval report <out>
```

## Suites

A folder with `suite.toml` and `tasks.jsonl`.

```toml
name = "aime-mini"
version = "1"
checker = "exact-int"   # exact-int | exact-str | choice | python-io | python-func | command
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

Python runs with `python -I` in a fresh temp folder, inside a job that kills
the whole process tree on timeout, with proxy and credential variables removed.
This is **not** a network or file system sandbox; run untrusted suites and
models in a container or VM. `THRONG_PYTHON` picks the interpreter.

## Arms

* `single`: one call to the first model.
* `sc:<k>`: k samples, round-robin over the models, majority vote on the
  extracted answer. Ties go to the earliest sample.
* `bon:<k>`: k samples; on code tasks the first that passes all
  `public_tests`, otherwise the majority.

New arms implement `eval::Arm` and call `eval::register_arm` in their own file.
They reach models only through `ArmCtx::call`, which counts every call and
token and refuses calls past the budget.

## Matched resources

Every arm gets the same tasks, models, budgets and per-task seed, and the arms
take turns. Concurrency per provider defaults to ollama 1, claude-code 2,
others 4. `latency_s` is the arm's wall time on a task, so it includes waiting
for a slot; use `--parallel 1` to compare latencies.

A token budget is checked before each call, so the last call can overshoot by
its prompt; its output is capped to what was left. Under a token budget samples
are drawn one at a time.

`cost_usd` is Claude Code's `total_cost_usd` on the claude-code lane and the
list price (llm-prices) of the reported usage elsewhere; local models cost 0.

## Output

In `--out` (default `.throng/eval/<suite>`):

* `outputs/<arm>/<task>-<trial>.json`: answer, usage and the transcript of
  every call (characters not allowed in file names are replaced, with a hash).
* `results.jsonl`: one row per arm, task and trial: `run_id, suite, task, arm,
  trial, models, metrics {pass, score, calls, tokens_in, tokens_out, cost_usd,
  latency_s}, output_file, output_blake3, rescore_command, commit`.
  `tokens_in` includes cache reads and writes.
* `run.json`: suite hash, arms, models, budgets, seed, version, commit, start and end.
* `summary.md`: per arm n, pass rate with its 95% Wilson interval, paired
  win/loss against the first arm with an exact two-sided sign test, mean tokens
  and dollars per task, dollars per solved task, p50/p90 latency, calls per task.
* `errors.jsonl`: runs that failed (a model or checker error). They get no row,
  so running the same command again retries them. Check this count before
  comparing arms.

Running again with the same `--out` skips finished rows. A different suite,
model list, budget or seed is refused.

If some calls of a sampling arm fail, the arm answers from the rest and the row
is still written; `call_errors` in its output file says how many failed.
