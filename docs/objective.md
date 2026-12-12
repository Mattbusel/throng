# throng objective

`throng objective` is a general objective-optimization loop. You give it a terminal objective in plain language plus its sources (rules, rubrics, deadlines, repos). It works backward to measurable intermediate objectives, finds the constraints, estimates a ceiling for each metric, plans and executes work through throng's machinery, re-measures every outcome itself, and revises its strategy each cycle. Full design: DESIGN-objective.md.

Status of this implementation: the Spec, VictoryModel, Scoreboard (measure and status), CLI and MCP tools are in place. The Strategist, Planner, Executor, Verifier and Critic are LLM-driven stages that build on this data model; the loop exposed over MCP currently runs measure cycles and stops when every target is met.

Everything lives under `.throng/objectives/<slug>/`:

- `objective.toml`: the Spec (objective, deadline RFC3339, sources, workspace, models, typed constraints).
- `victory.json`: the versioned VictoryModel.
- `scoreboard.jsonl`: append-only `{ts, metric, value, commit, ok, error}`.
- `journal.md`: human-readable log of decisions and failures.

## The loop

```
init (spec) -> strategize (VictoryModel v1) -> measure (baseline)
repeat until deadline or all targets met:
    plan -> execute -> verify (re-measure, prediction error) -> critique (I1-I12) -> VictoryModel v(n+1)
final: reproduce (clean clone) -> report
```

## Interventions I1-I12 and how each is enforced

| # | Intervention | Enforcement |
|---|---|---|
| I1 | Read the actual rules | `requirements[]` quote each requirement verbatim with a source and an owning metric/deliverable; one with no owner is a gap the Critic flags. |
| I2 | Enter every category you qualify for | `categories[]` carry fit and value; the Planner covers those whose expected value beats cost. |
| I3 | Measurable targets only | `VictoryModel::problems()` rejects any metric without a `measure` command or a `target`. Text-only objectives never validate. |
| I4 | Zero errors by abstaining is not winning | `problems()` rejects a `kind: "risk"` metric without a `pair`, and requires the pair to be a `coverage` metric that exists. |
| I5 | Find the ceiling, then change the method | Each metric has `ceiling {value, method}`. `StatusRow.near_ceiling` is true at current >= 0.9 x ceiling (maximize) or <= ceiling + 10% (minimize); the Critic then must propose ceiling-raising changes. |
| I6 | "None found" is not "none exist" | Claims backed only by search are labelled `searched`; the Critic proposes exhaustive or formal checks. |
| I7 | Reproduce independently | The Scoreboard re-runs every `measure` command itself (shell, timeout `timeout_secs`, default 120) and records the git commit; agent self-reports are never evidence. |
| I8 | Benchmark the strongest competitor | `competitors[]` list approaches with expected metric values and how to benchmark them as baselines. |
| I9 | Honest failures stay in the record | The scoreboard is append-only; failed measurements are written with `ok=false` and shown (`failed`) in every status. |
| I10 | Prioritize by expected contribution | `gaps[]` carry `expected_delta`, `hours`, `p_success`; priority = value x P(success) / hours. |
| I11 | Constraints are hard | Constraints are typed (`forbid`, `budget_usd`, `max_parallel`, `max_hours`, `custom`) and parsed strictly (unknown kinds are errors); they filter actions, they are not weights. |
| I12 | Validate the fix | Each action declares the metric deltas it should produce (`gaps[].expected_delta`); the Verifier compares them with the re-measured values. |

## VictoryModel schema (`victory.json`)

| Field | Content |
|---|---|
| `version` | schema version |
| `success` | one paragraph: what winning concretely looks like |
| `requirements[]` | `quote`, `source`, deliverable or metric id |
| `categories[]` | prize categories with `fit` and `value` |
| `metrics[]` | `id`, `definition`, `kind` (`risk`/`coverage`/`other`), `direction` (`maximize`/`minimize`), `unit`, `target`, `ceiling {value, method}`, `measure`, `timeout_secs`, `pair`, `weight` |
| `competitors[]` | `approach`, `expected` (metric -> value), `benchmark` |
| `constraints[]` | text constraints |
| `assumptions[]` | `text`, `falsified_by` |
| `gaps[]` | `metric`, `current`, `target`, `ceiling`, `hypothesis`, `action`, `expected_delta`, `hours`, `p_success` |

A metric's `measure` is a shell command run in the workspace; its last stdout line must be JSON `{"value": number}`.

## CLI

    throng objective init "<text>" [--deadline TS] [--source S]... [--constraint k=v]... [--workspace P]
    throng objective measure [--slug S]
    throng objective status [--slug S] [--json]

`--slug` may be omitted when there is one objective. Status prints target / current / ceiling / met / near-ceiling; failed metrics are printed in red. `near_ceiling` is current >= 0.9 x ceiling for maximize metrics, current <= ceiling + 10% for minimize.


## MCP

Register once with `claude mcp add throng --scope user -- throng mcp`. Two tools:

- `throng_objective_status {repo?, slug?, id?}`: returns JSON `{objective, all_met, metrics: [{metric, direction, target, current, ceiling, met, near_ceiling, failed, error}]}`. With `id` it adds `run: {state, cycle, cycles, ...}` for a background run.
- `throng_objective_run {repo?, slug?, cycles}`: starts the loop in the background (like `throng_swarm`) and returns `{id, slug, cycles}` immediately. Each cycle measures every metric and appends to the scoreboard; it stops early once every target is met. Poll with `throng_objective_status` and the id; `state` is `running`, `finished` or `failed`.

`repo` defaults to the server's current directory.

## Worked example: make `bench/sort.py` at least 2x faster

Runnable files are in `examples/objective/`: `objective.toml`, `victory.json`, `bench/sort.py` (slow insertion sort), `bench/reference.py` (frozen original, the oracle) and `bench/measure.py`.

    objective = "Make bench/sort.py at least 2x faster without changing its output"
    workspace = "."
    constraints = [{ forbid = "edit bench/reference.py" }, { max_parallel = 2 }]

A Strategist would produce these metrics:

| id | direction | target | ceiling (method) | measure | pair |
|---|---|---|---|---|---|
| `speedup` | maximize | 2.0 | 50 (time of `list.sort()` on the same inputs, measured once) | `python bench/measure.py speedup` | `correct` |
| `correct` | maximize | 1.0 | 1.0 (boolean) | `python bench/measure.py correct` | none |

`speedup` alone can be gamed (return the input unsorted is "fast"), so it is paired with `correct`, which compares output with the reference on every benchmark input (I4). The ceiling comes from the best plausible competitor, the built-in sort (I5, I8). To try it:

    cd examples/objective
    mkdir -p .throng/objectives/sort && cp objective.toml victory.json .throng/objectives/sort/
    throng objective measure
    throng objective status

At baseline `speedup` is about 1.0 (not met) and `correct` is 1.0 (met). Replacing the body of `sort()` with `sorted(xs)` takes `speedup` far past 2.0 while `correct` stays 1.0.

## Strategist and Critic

    throng objective plan [--slug S] [--model provider:model]
    throng objective critique [--slug S] [--model provider:model]

The model lane is `--model`, else the spec's first `models` entry, else `claude-code`.

`plan` runs the Strategist. It reads every source: files are read, URLs are fetched through the models `Fetch` facility. A source that cannot be read becomes a requirement with `covers: "unfetched"`. The prompt asks for strict JSON and encodes the method: work backward from success, quote every requirement verbatim (I1), enumerate categories (I2), give every goal a metric with a measure command, target and ceiling method (I3, I5), pair every risk metric with a coverage metric (I4), name competitors and how to benchmark them (I8), list hard constraints (I11), assumptions with falsifiers, and gaps ranked by value x p_success / hours (I10). The reply goes through `VictoryModel::validate()`. On failure the errors go back to the model, up to 2 retries. The result is saved as `model.v<N>.json`, `model.json` and `victory.json`, so `measure` and `status` keep working.

`critique` runs one Critic pass. Code checks run first:

- prediction error above 50% per action in `actions.jsonl` (`{id, metric, predicted_delta, measured_delta}`) (I12);
- a metric near its ceiling with the target beyond it requires ceiling-raising changes (I5);
- evidence marked `searched` calls for an exhaustive or formal check (I6);
- a requirement with no `covers` is a gap (I1);
- a risk metric improving while its coverage pair falls is a gaming warning (I4);
- a metric with no measured value allows no claim (I7).

The model then revises the VictoryModel given those findings and the question "what would make us lose?". The new version carries a `changes` list (`what`, `reason`) and is written as `model.v<N+1>.json`. A human-readable entry is appended to `journal.md`. One-line lessons go to a sink if one is configured (`critique(.., lessons_sink)`); the CLI does not configure one yet.
## Planner, Executor, Verifier and the loop

    throng objective run [--slug S] [--cycles N] [--until RFC3339]
    throng objective reproduce [--slug S]

`status` also prints the next planned actions and the actions dropped by a constraint.

**Planner** (`planner.rs`). Each gap's `action` text becomes a typed action. Prefixes: `swarm: <goal>`, `evolve: <problem> | <evaluator> | <seed,seed>`, `command: <cmd>`, `research: <brief>`, `formal: <cmd>`; no prefix means a swarm goal. Every action carries `predicted_deltas` and `est_hours`. Order is value x p_success / hours (I10), where value = metric weight x |expected delta|. Actions for met metrics are skipped. I11 drops an action that matches a `forbid` pattern (regex, case-insensitive, else substring; matched against the action text), exceeds `budget_usd` (model actions are estimated at $1), exceeds `max_hours`, would end after the deadline, or has stalled twice. `max_parallel` (default 1) bounds each cycle's batch.

**Executor** (`executor.rs`). Runs a batch with at most `max_parallel` threads. Swarm and evolve go through a `Backend` (default `ProcessBackend`: `throng run` / `throng evolve`, which integrate only verified results). Commands and formal checks run in the workspace shell. Research goes through a `ModelLane` and fails unless the answer cites a source (URL, `[n]` or `file:line`); the CLI has no model lane yet, so research actions fail. The forbid check runs again before execution. Start/end, output tail and cost are recorded.

**Verifier** (`verifier.rs`). After an action it measures the action's metrics itself in a fresh `git worktree` at the workspace's HEAD (never the agent's report; I7). An action that changes the workspace must commit, or the verifier will not see the change. It appends the measurements to `scoreboard.jsonl`, the prediction error (actual delta minus predicted, I12) to `predictions.jsonl`, and evidence rows `{claim, metric, value, file, commit}` to `evidence.jsonl`. `reproduce` clones the workspace to a temp dir (a detached worktree where cloning is unavailable), runs every measure command, diffs against the latest scoreboard values and writes `reproduce.json`.

**Loop** (`run.rs`). measure -> plan -> execute -> verify -> critique, until all targets are met, the deadline (spec or `--until`, whichever is earlier) passes, no feasible action remains, or `--cycles` (default 5) is used up. The critic is code-only for now: prediction errors, failed actions, and I5 near-ceiling warnings go to `journal.md`. The run ends with a reproduction and `report.md`: scoreboard table, failed targets (kept, I9), prediction errors, evidence ledger, reproduction and journal summary. Exit code 0 means all targets met.
