# throng evolve

Verified evolutionary search for any problem with a machine-checkable score
(AlphaEvolve / OpenEvolve style), not only code with tests. It runs on
throng's shared engine and can use every configured model, local Ollama
included.

```
throng evolve --evaluator "python eval.py" --seed cand.py \
  --problem problem.md --models ollama/qwen3.5:9b,anthropic/claude-sonnet-4-5 \
  --max-samples 200 --max-usd 5
throng evolve --resume <run> --max-samples 400
throng evolve status <run> [--json]
```

## Evaluator contract

The candidate is the set of `--seed` files. The evaluator command runs in the
candidate's workspace through the engine (sandboxed, on the job queue, so slot
and RAM limits apply) and must print one JSON object on its **last stdout line**:

```json
{"score": 12.5, "valid": true, "metrics": {"latency": 3.1}, "feedback": "short text"}
```

`valid` defaults to true. Invalid or unparseable output, a non-zero exit or a
timeout (`--eval-timeout`, default 60 s) make an invalid candidate; its
feedback is the tail of the output. Files named in the command (such as
`eval.py`) and `--support` files are copied into the workspace.

Results are cached by content: key = hash of the candidate files + the
evaluator command + the evaluator files. The cache lives in
`.throng/evolve/cache`, shared by runs, so a program that was scored before is
never run again (the ledger line has `cached: true`; timeouts are not cached).

The same settings can live in `throng.toml`:

```toml
[evolve]
evaluator = "python eval.py"
seeds = ["cand.py"]
direction = "max"   # or "min"
```

## Archive

`--islands N` (default 3) islands, each a MAP-Elites grid over two descriptors
that keeps the best candidate per cell. `--features a,b` names evaluator
metrics (default: code length and score; `length` and `score` are built in).
A global top-K is kept too. Programs are deduplicated by a normalized-content
hash (whitespace and comments stripped), so an identical program is rejected
before it is evaluated. Every `--migrate-every` generations (default 5) each
island's best moves to the next island. A generation is `--parallel` children.

## Mutation

Each child is one LLM call, not an agent loop. The prompt holds the parent, two
inspirations (a top program and one from a different cell), the parent's
evaluator feedback, the problem statement (`--problem <file>`) and lessons from
throng's knowledge base. The model answers with SEARCH/REPLACE blocks
(`FILE: path` first when there are several files), or the whole file in a
fenced block when the file has under 200 lines. A reply that is malformed,
whose SEARCH text is missing or ambiguous, or that changes nothing is rejected
without evaluation. The system prompt and the problem statement are
byte-identical in every call (the problem message carries the cache
breakpoint); per-child text goes last, so provider prompt caches hit.

## Models

`--models a,b,c` (any providers). Every child picks its model by Thompson
sampling on reward = score improvement over the parent (clipped at 0) per
dollar, with at least 10% uniform exploration. Cost has a floor of
`--local-epsilon` dollars (default 1e-6) so local models are not free-infinite.
Per model, the run records children, valid rate, improvements and cost
(also in the knowledge base's per-kind model stats, kind `evolve`).

## Runs

`.throng/evolve/<run>/` holds `run.json` (settings), `ledger.jsonl` (one line
per child: id, parent, island, model, tokens, cost, score, valid, cell,
status `ok|invalid|malformed|duplicate|llm_error|seed`, feedback), `cands/`
and `best/` (the best candidate's files). `--resume <run>` rebuilds the
archive, bandit and dedupe set from the ledger and continues without
repeating samples. `--max-samples`, `--max-usd` and `--generations` stop
cleanly: children in flight finish first. Candidate text is normalized to LF.

The summary prints the best score, how many samples it took to reach it, the
cost and a per-model table; `throng evolve status <run>` prints it again.

## Models on a Claude subscription

`--models claude-code/haiku,claude-code/sonnet` runs mutations through your own Claude Code login (one headless `claude -p` call per child, tools off). Costs are reported at API list prices so runs are comparable; on a subscription no extra money is charged per call. Local models (`ollama/qwen3.5:9b`) mix with them in the same run, and the bandit learns which one improves the score per dollar.
