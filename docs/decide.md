# `throng decide` and `throng gate`

`decide` selects, rejects or experiments between arms from measured evidence.
`gate` lets an action run only when a replayable, unrevoked decision record
authorizes its tag.

## Commands

```
throng decide init <slug> --objective <text> --utility <expr> --incumbent <arm> \
    --metric name:bernoulli|continuous ... [--constraint <expr>]...
throng decide arm <slug> <arm> --origin llm|human|throng --description <text> [--tag <t>]...
throng decide import <slug> --results <file.jsonl>
throng decide run <slug>
throng decide replay <slug> <id>          # exit 3 if it does not replay
throng decide show <slug> [<id>]
throng decide compose <slug> [--out DIR]
throng decide novel <slug> [--model claude-code/sonnet] [--k 3] [--out DIR]
throng gate --slug <slug> --decision <id> --tag <tag> [--rescore <k>] [--json]
```

All take `--root <dir>` (default `.`). The MCP tools are `throng_decide_run`
and `throng_gate`; the Rust entry points are
`throng_harness::decide::{run, gate::check, evidence::append}`.

## Files

`<root>/.throng/decide/<slug>/`

| file | content |
|---|---|
| `spec.toml` | objective, utility, incumbent, metrics, constraints (must be <= 0), `[params]` |
| `candidates.jsonl` | arm, description, origin, tags, added_at |
| `evidence.jsonl` | append-only hash chain: seq, ts, arm, task, kind, metrics, source, prev |
| `decisions/<id>.json` | one record per distinct set of inputs |

`[params]` (change them by editing `spec.toml`): `adopt_prob` 0.95,
`reject_prob` 0.01, `min_trials` 20, `mc_samples` 20000, `seed` 1, `batch` 10,
`top_two_beta` 0.5, `pairing` ("paired", the default when tasks overlap, or
"unpaired").

## Evidence

No command writes a measurement from typed-in numbers. Throng producers call
`evidence::append`, or `decide import` reads a `throng eval` results file, one
JSON object per line:

```
{"run_id","suite","task","arm","trial","models":[..],"metrics":{name:number},
 "output_file","output_blake3","rescore_command" (optional),"commit"}
```

`output_file` is relative to the results file or the root. The whole file is
refused if any row is malformed, lacks a spec metric, has a bernoulli value
other than 0 or 1, names a missing or changed output, or repeats a
(run_id, suite, arm, task, trial) already present. `hypothesis` rows are
counted in the record and change no statistic.

## The decision

* bernoulli metric: Beta(1 + successes, 1 + failures). Continuous metric:
  Bayesian bootstrap of the mean.
* **Paired lift (engine `decide-3`).** Evidence rows carry task ids. The lift
  of an arm over the incumbent is computed on the tasks both measured, so task
  difficulty cannot leak into it (a task measured several times is averaged first, and counts only when
  both arms have the same number of rows for it). Per task the difference d = utility(arm) - utility(incumbent)
  of the task's mean metrics. b = tasks with d > 0
  and c = tasks with d < 0. When the utility is exactly one bernoulli metric (or
  an affine increasing function of one), other metrics (cost, latency) only
  matter as constraints; ties carry no information and
  P(lift) = P(theta > 0.5) under Beta(1 + b, 1 + c), computed exactly
  (b=3, c=0 gives 0.9375). For any other utility (continuous or compound), P(lift) is P(mean d > 0)
  under a Bayesian bootstrap of the per-task differences with a weak symmetric
  prior: two pseudo-observations at +max|d| and -max|d| (+-1 when all d are 0),
  weight 1 each. The bootstrap only supports observed values, so without the
  prior all-non-negative differences would give P = 1 at any n. `min_trials` counts
  paired tasks. For P(best) a paired arm's utility is the incumbent's draw plus
  the bootstrap mean of d, so arms are compared through the tasks they share
  with the incumbent. Each arm's stats say which path was used (`lift_path`:
  paired, unpaired, incumbent, none) with `n_paired`, `b`, `c`, `mean_diff` and
  `paired_tasks`. An arm with no task in common with the incumbent, an
  unmeasured incumbent, or `pairing = "unpaired"` keeps the unpaired path
  (Beta/bootstrap of each arm's own rows, compared draw by draw).
* `mc_samples` seeded draws (xoshiro256**) give, per arm: P(best among
  feasible arms), P(utility > incumbent's), P(feasible), mean utility and
  5%/95% quantiles.
* **reject** arms with `n >= min_trials` and P(best) < `reject_prob`. Their
  tags are listed in `revokes`, and `reject:<arm>` is authorized. This applies
  to the incumbent too, though it stays in later experiments as the baseline.
* **adopt** a non-incumbent arm with `n >= min_trials`, P(lift) and
  P(feasible) >= `adopt_prob`, and the highest P(best). Its tags are authorized.
* otherwise, if a non-incumbent arm is not rejected, **experiment**: every
  unmeasured arm gets one trial and the rest of `batch` goes by top-two
  Thompson sampling (Russo 2016); `experiment:<arm>` is authorized. With more
  unmeasured arms than `batch`, the allocations exceed `batch`.
* otherwise the action is **reject**.

Floats in records are rounded to 1e-6 (12 significant digits from 1e6 up).
`id` is `d-` plus 16 hex digits of blake3 over the canonical JSON (sorted keys,
no whitespace) without `id` and `created_at`.

## The gate

`gate` prints `ok` and exits 0, or prints one line naming the failed check and
exits 3:

| check | fails when |
|---|---|
| `record` | the record is missing or does not hash to its id |
| `evidence` | the evidence prefix is shorter, edited or unchained |
| `replay` | recomputing from the stored spec, candidates and params differs, or the engine version changed |

Engine change and old records: `ENGINE_VERSION` is `decide-3`. A record made by
`decide-1` or `decide-2` is not recomputed: `replay` and the gate fail with `record was made
by engine decide-1, this is decide-3` (check `replay`). The record stays
readable and hash-valid. Running `decide run` again on the same slug writes a
new record under the new engine (its id differs because the engine version and
the new per-arm fields are part of the content), and the gate then checks that
one. discover records name the decide engine too and report the same way.
| `tag` | the tag is not in `authorized_tags` |
| `revoked` | a later record (more evidence, or written later on the same evidence) revokes the tag |
| `revocation` | some record of the slug is altered, so revocations cannot be trusted |
| `rescore` | a sampled row's `rescore_command` fails or disagrees |

`--rescore k` picks `k` rows deterministically among those with a rescore
command and runs it in the root. The command's last output line must be a JSON
object of metrics. Rows without one are skipped and counted. These commands come
from the imported results file, so only rescore evidence you trust to execute.

## Composition and novelty (architecture search)

Both read the latest decision record (run `throng decide run` first); library
entry points are `decide::search::{compose, novel, novel_trigger, jaccard}`.
Neither changes a statistic: they register candidates, write goal files and
append `hypothesis` rows.

### `decide compose`

Parents are non-incumbent arms with P(lift) >= 0.5 in the latest record that
are not in its `rejected` list (so a rejected arm is never composed) and that
are not themselves compositions (tag `parent:`). A parent declares how it
composes with a `composable:<kind>` tag:

| kind | pairs | composed arm |
|---|---|---|
| `stage` + `generator` | an eval arm that checks another's answer (e.g. `refute:3`) with a generator arm (e.g. `sc:5`) | `then:refute:3+sc:5`, built by the `then:<stage>+<generator>` eval arm: the generator answers, then the stage runs on the same task with that answer shown as an earlier attempt, one budget for both |
| `feature` + `feature` | two integrations behind independent cargo features, each with a `feature:<name>` tag | `compose:<a>+<b>` and a goal file `compose-<a>+<b>.sonnet.txt` in `--out` (default `.throng/decide/<slug>/goals/`) that enables both features and names the `throng eval` measurement |

The composed arm has origin `throng`, a description naming both parents and the
rule, and tags `parent:<a> parent:<b>` only (it authorizes nothing until
adopted on its own measurements). Stage/generator names must be valid eval arms;
others are skipped and reported. Existing arms are not re-registered.

### `decide novel`

Triggers on the latest record when either holds, else prints "not triggered"
and spends nothing:

* a family (tag `family:<x>`) whose every non-incumbent arm has `n >= min_trials`
  and P(best) < 0.05;
* the best non-incumbent P(lift) is below `novel_min_lift` after at least
  `novel_budget` trials of non-incumbent arms.

The model gets the objective, utility, per-arm evidence (n, mean utility,
P(best), P(lift), mean of metrics whose name contains `cost`) and every tried or
pending arm's description, and is asked for `--k` architectures that differ in
information flow, verification signal, search procedure or division of labor,
each with name, description, mechanism, measurable test and why it should
succeed where the tried arms failed (a JSON array).

Novelty check: the description and the mechanism are each compared, and their
concatenation too, by token-set Jaccard (lowercase alphanumeric words) with
the description of every candidate of the slug and every proposal accepted
before. The proposal is rejected if any similarity is >= `novelty_jaccard`
(default **0.35**). Accepted proposals become `<out>/novel-<name>.sonnet.txt`
(default `.throng/decide/<slug>/novel/`) and a `hypothesis` row on the incumbent
with task `novel:<arm>` (so no unmeasured arm is created). Every accepted and
rejected proposal, with its nearest neighbour and similarity, is appended to
`.throng/decide/<slug>/novel.jsonl`.

Optional `[params]` (omitted from records unless set): `novelty_jaccard` 0.35,
`novel_budget` 100, `novel_min_lift` 0.2.

## What this does not protect against

The chain and ids detect edits to existing evidence and records. They are not
signatures: anyone who can write the project folder can rewrite the whole
chain, delete a later (revoking) record, write a results file by hand that
passes the format checks, or loosen `spec.toml` before running `decide`. The
spec used is stored in each record, so a loosened threshold is visible there.
Keep `.throng/decide/` in version control, or somewhere agents cannot write,
when that matters.
