# `throng discover`

Architecture discovery as an optimization objective (directive 6): maximize
verified capability gain per hour and per dollar. `discover` decides the next
experiment *actions* across a whole root. It schedules from intermediate
evidence, rejects underperformers early, and never touches the release
standard: it cannot adopt anything and cannot change a `decide` spec.

```
throng discover init   --root R --objective <text> [--queue DIR]... [--runs DIR]
throng discover next   --root R [--hours H] [--budget-usd B]
throng discover report --root R
throng discover replay <id> --root R            # exit 3 if it does not replay
throng gate --slug discover --decision <id> --tag <tag> --root R
```

The MCP tool is `throng_discover_next`; `throng_gate` accepts slug `discover`.
The Rust entry points are `throng_harness::discover::{init, next, replay, check, report}`.
`discover` is a reserved slug: `decide init discover` is refused.

## Actions

| action | tag authorized | meaning |
|---|---|---|
| `measure <slug> <arm> <n>` | `measure:<slug>:<arm>` | run `n` more trials of an arm |
| `build <goal file>` | `build:<goal file name>` | run the integration goal of a queue |
| `drop <slug> <arm>` | `drop:<slug>:<arm>` | stop measuring an arm (early rejection) |
| `hold` | none | nothing is worth its cost within the budget |

`next` prints the chosen actions as JSON and writes
`.throng/discover/records/<id>.json`. `id` is `x-` plus 16 hex digits of blake3
over the canonical JSON without `id` and `created_at` (same rounding and
hashing as decide records). A record names the record before it (`prev`); only
the **latest** record authorizes tags. The gate refuses (exit 3) when the record
is altered (`record`), its evidence prefix is edited (`evidence`), it does not
recompute bit-exact (`replay`), the tag is not in `authorized_tags` (`tag`), or a
later record exists (`revoked`). Running `next` again on unchanged inputs returns
the same record.

Inputs, all hashed into the record: the discover spec; for every slug under
`.throng/decide/` its spec, candidates and evidence prefix (count and head
hash); each queue goal file (`*.sonnet.txt`, blake3); and, per `throng run` log
under `%LOCALAPPDATA%/throng/runs` (or `--runs`), `result.json` (blake3, wall_ms,
tokens, cost_usd, success) with the queue goal its goal text matches. Replay
recomputes the plan from the stored inputs and the evidence prefixes with the
stored seed.

## Value model

Per slug, with decide's own machinery (`decide::engine::build`: Beta(1+s, 1+f)
for bernoulli metrics, Bayesian bootstrap for continuous ones, the spec's
utility `u` and constraints). Let `mu_j` be the utility of arm j's
posterior-mean metrics (infeasible = -1e9) and `V0 = max mu_j` over measured arms.

**Knowledge gradient** of `n` more trials of arm a, by `kg_samples` seeded Monte
Carlo draws (xoshiro256** as in decide): draw theta from a's posterior,
simulate `n` trials from it (metrics independent), fold them in to get `mu_a'`:

    KG(a, n) = E[ max(max_{j != a, measured} mu_j , mu_a') ] - V0

`KG >= 0`. It is the expected improvement of the slug's best posterior-mean
utility. Values are in utility units, so slugs are comparable when their
utilities are (the real slugs use `pass`).

**Reachability.** `P_reach(a, n)` is the fraction of those draws in which, after
the `n` trials, `n_a + n >= min_trials`, P(utility_a > utility_incumbent) >=
`adopt_prob` and P(feasible) >= `adopt_prob` (`lift_samples` inner draws): the
conditions of decide's adopt. For the incumbent, P_reach is 1 while it has fewer
than `min_trials` rows (a baseline is needed for any adoption), else 0.

    value(measure a, n) = KG(a, n) * P_reach(a, n)

Sizes tried: `n = batch * m` for `m` in `size_multiples` (1, 2, 4); the best
score per arm is kept. Arms rejected by decide, dropped by the sequential test,
or waiting for a build are not measured. A slug on which decide would adopt (or
has rejected every challenger) gets no actions; the plan notes
`decide_action` (computed in memory, never written).

**Priors for unmeasured candidates.** An arm without evidence gets a prior from
measured arms (in any slug) that share a tag: `family:<x>`, `kind:<x>`, or the
kind implied by its `merge:int/NN-<kind>-...` tag. Per metric, the prior mean is
the slug's incumbent mean plus the n-weighted mean lift of those arms over their
own incumbents: Beta(1 + w p, 1 + w (1 - p)) with `w = prior_strength` (4) for
bernoulli metrics, the incumbent's samples shifted by the lift for continuous
ones. With no such arm the prior is weak and uniform: Beta(1, 1) per bernoulli
metric and the slug's pooled samples per continuous one. The record says which
(`prior_basis`).

**Cost.** For measuring: per trial hours = latency_s / 3600 and dollars =
cost_usd, each `(n_a * mean_a + k * pool) / (n_a + k)` with `k = prior_n` (5) and
`pool` the slug's mean over all arms, else the root's mean, else
`default_latency_s` / `default_cost_usd`. `cost_basis` says which. For a build:
the mean wall_ms / 3.6e6 hours and cost_usd of past runs of the same goal, else
of all runs, else `default_build_hours` / `default_build_usd`; plus the
measurement the built arm then needs (`max(min_trials - n, 1)` trials).

    value(build g) = KG * P_reach * P_build,   P_build = (1 + successes) / (2 + runs)

(a run succeeds when it has a winner, was applied or verified). A goal is built
when a matching run succeeded; its arm (the candidate tagged
`merge:int/<goal file without .txt>`, else `with` in `scout-<id>`) is measured only after that.

**Integration (scout) slugs.** For `scout-<id>` slugs, an arm is measurable only
when its measurement exists: the goal's build succeeded (a run log of that goal
shows verified/applied, or the tag `int/<goal file without .txt>` exists in the
spec's `repo`, default none) **and** that tree has `bench/integrations/<id>.json`
(the tagged tree; with a successful run, the repo's working tree, or the root's
when no `repo`). Otherwise both arms are unmeasurable and the slug contributes
exactly one candidate, `build <goal file>`: KG of the `with` arm on the slug's
prior x P_reach x P_build, cost = build cost + the `min_trials` measurement of
both arms. These facts are hashed into the record (`inputs.builds`). Benchmark
slugs (no queue goal) are unchanged.

**Family prior.** A measured arm tagged `family:<x>` / `kind:<k>` informs unbuilt
siblings with the same tag even when the sibling has no baseline: its mean level
(n-weighted) becomes the prior, strength `prior_strength`. `prior_basis` says
`family prior pooled ...`, `tag-shared prior ...` or `weak uniform prior`.

**Ties.** Equal scores break by blake3(seed, "tie", goal name), never by file
order; the plan records `tie_seed`.

**Ranking.** Both are stored: `value_per_hour = value / max(hours, 1e-3)`,
`value_per_usd = value / max(usd, 1e-2)`. The objective weight `w =
weight_hours` (default 0.5) combines them after normalizing by the budget
(`H` hours, `B` dollars, defaults 8 h and $20):

    score = w * value_per_hour * H + (1 - w) * value_per_usd * B

Actions are taken greedily by score while `value > min_value`, they fit what is
left of `H` and `B`, and at most `max_actions`. Drops cost nothing and are always
included. `hold` is added when no measure or build was chosen.

## Paired allocation (engine `discover-2`)

`decide` computes lift on the tasks both arms measured, so `discover` allocates
measurements to make both arms of a comparison cover the same tasks. For a
measure action of an arm (spec `pairing` not "unpaired"), the `n` trials are, in
order: the task ids the incumbent has and the arm lacks (sorted, listed in
`pair.tasks`), then `pair.new_tasks` tasks new for both. For the incumbent, the
reference is the tasks of the live challengers. A measure action with
`new_tasks > 0` always comes with the matching action for the other arm
(`pair.with_arm`, same `new_tasks`, `pair.counted_in` naming the action that
carries the cost), so new tasks are never run by one arm only. The cost of the
action includes the other arm's cost for the new tasks. `P_reach` counts
`n_paired + n` against `min_trials`, as decide does. Actions of a slug with
`pairing = "unpaired"` carry no `pair`. Old discover records report an engine
change when replayed (`discover-1` / `decide-1`); `discover next` writes a new
record.

## Early rejection (anytime-valid)

Per non-incumbent arm, the per-row utility is clipped to a fixed range
(`params.ranges.<slug>`, default [0, 1]) and scaled to [0, 1]; the test is about
that clipped mean (exact for a bernoulli utility). Each of the arm's and the
incumbent's rows, in evidence order, feeds a **betting confidence sequence**
(Waudby-Smith & Ramdas, "Estimating means of bounded random variables by
betting", JRSS-B 2024; Ville's inequality; Howard et al. 2021 for the time-uniform
view). With predictable bets `lambda_i` in [0, 0.8], computed only from earlier rows,

    K+_t(m) = prod (1 + lambda_i (x_i - m)),   K-_t(m) = prod (1 - lambda_i (x_i - m))

are nonnegative martingales at the true mean, so with probability >= 1 - delta
neither ever reaches 2/delta, at any time, under any stopping or look schedule.
The interval of means not yet excluded is found by bisection. Both sequences get
`delta = alpha / 2` (`alpha` = 0.01, and the spec refuses a larger one), are
intersected over looks, and the arm is **dropped** when its upper bound is below
the incumbent's lower bound. If the arm's mean is at least the incumbent's, a wrong drop
needs one sequence to miss its mean once, which has probability <= alpha over
any number of looks. The test is recomputed over the whole prefix every time, so a
drop is sticky. `tests/discover.rs` simulates optional stopping (2,000 seeded
null runs, looks every 4 rows) and requires at most 20 wrong drops.

## Statistical validity of final claims

Trials allocated by `discover` are chosen from earlier results, so they are
**exploration evidence only**. Adoption for a release still requires `decide`'s
own adopt on its own terms plus a pre-registered fixed-n held-out evaluation
(`throng eval` on a `split = "test"` suite, gated by `heldout:<suite>:<arm>`,
docs/eval.md). `discover` never writes a decide record, evidence row or spec,
never authorizes `adopt:*` or `heldout:*`, and the early-rejection level can only
get stricter.

## Report

`throng discover report` prints, per slug and in total: the latest decide
record's adoption (only when it replays) with its measured lift (mean utility of
the adopted arm minus the incumbent's), measurement hours and dollars from the
evidence rows (`latency_s`, `cost_usd`), build hours and dollars from the run
logs of queue goals, `verified_gain` (sum of lifts), `gain_per_hour` and
`gain_per_usd`. "Verified" here means decide-adopted and replaying; a release
still needs the held-out evaluation above.

## Files and parameters

`<root>/.throng/discover/spec.toml`: `objective`, `queues`, `runs_dir`, `repo`, and
`[params]`: `weight_hours` 0.5, `alpha` 0.01, `seed` 1, `kg_samples` 200,
`lift_samples` 100, `prior_n` 5, `prior_strength` 4, `size_multiples` [1,2,4],
`min_value` 1e-6, `max_actions` 8, `min_looks` 3, `default_hours` 8,
`default_budget_usd` 20, `default_latency_s` 60, `default_cost_usd` 0.10,
`default_build_hours` 1, `default_build_usd` 2, `ranges`.

## Optimizing the optimizer (`discover simulate`)

```
throng discover simulate --root R --policies <list> [--seeds N] [--hours H] [--out DIR] [--no-import]
```

Replays every decide slug's logged rows (each row costs its own `latency_s` and
`cost_usd`) as a simulator. Per policy and seed, the policy picks the next arm
from the rows the simulated run has drawn so far (the real planner runs on
those rows only; `Step.rows_visible` records what it saw). The outcome comes
from the arm's logged rows (seeded shuffle, without replacement), then from the
posterior (Beta for bernoulli metrics, a resampled logged row for the rest). The
draws of an arm are the same for every policy of a seed. A slug ends when decide
(mc capped at 1000 samples) adopts or rejects, or early rejection drops every
challenger. A run stops when every slug ended or after `--hours` (default: half
the hours the logged rows cost). Slugs without logged rows for the incumbent and
a challenger are skipped.

Policies: `fifo` (queue order), `uniform` (fewest trials first), `thompson`
(decide's top-two allocation), `kg-per-cost[:ps<prior strength>][:b<batch>]`
(this document's value per hour/dollar; early rejection stays at 0.01), `grid`
(ps 1,4,16 x batch 5,10,20) and `all`. Only kg-per-cost runs early rejection.

Output: `results.jsonl` in the `throng eval` results format (suite
`discover-sim`, arm = policy, task = seed; metrics `verified_gain_per_hour`,
`verified_gain_per_dollar`, `wrong_drops`, `wrong_adopts`, `hours`, `usd`).
Scoring uses the full-data answer (the feasible arm with the best mean utility,
the incumbent on ties): gain is the full-data lift of each adopted arm, a wrong
adopt is an adoption of any other arm, a wrong drop is a drop or rejection of
the answer arm.

The rows are imported into the decide slug `discover-policy` (utility
`verified_gain_per_hour`, constraint `wrong_adopts <= 0`, incumbent
`kg-per-cost`; created on first use, one arm per policy). `discover next` uses
the policy that slug currently adopts (its latest replaying adoption, unless
since rejected), kg-per-cost until then, and states it in `inputs.policy`
(`name`, `source`). `discover report` adds the policy, its mean simulated
gain per hour and dollar over its seeds, and `calibration_per_hour`: realized
over simulated gain per hour. The `discover-policy` slug is not itself planned.
