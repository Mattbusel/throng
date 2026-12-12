# throng objective

Core data model, storage, measurement and status (no LLM yet). Design: DESIGN-objective.md.

Everything lives under `.throng/objectives/<slug>/`:

- `objective.toml`: the spec (objective, deadline RFC3339, sources, workspace, models, typed constraints `forbid`, `budget_usd`, `max_parallel`, `max_hours`, `custom`).
- `victory.json`: the versioned VictoryModel. `validate()` enforces I3 (each metric has a `measure` and a `target`), I4 (a metric with `kind: "risk"` needs a `pair` whose kind is `coverage`) and that pair ids exist.
- `scoreboard.jsonl`: append-only `{ts, metric, value, commit, ok, error}`; failed measurements are recorded with `ok=false`, never dropped (I9).

A metric's `measure` is a shell command run in the workspace (timeout `timeout_secs`, default 120) whose last stdout line is `{"value": number}`.

## CLI

    throng objective init "<text>" [--deadline TS] [--source S]... [--constraint k=v]... [--workspace P]
    throng objective measure [--slug S]
    throng objective status [--slug S] [--json]

`--slug` may be omitted when there is one objective. Status prints target / current / ceiling / met / near-ceiling; failed metrics are printed in red. `near_ceiling` is current >= 0.9 x ceiling for maximize metrics, current <= ceiling + 10% for minimize.
