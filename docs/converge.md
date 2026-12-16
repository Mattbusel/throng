# Convergers

AI reasons. Agents execute. Convergers construct and evolve counterfactual
realities toward which agent execution converges.

A language model becomes an agent when it is placed in an execution
environment with tools. It becomes part of a Converger when it is placed in a
counterfactual runtime with causal modeling, reality construction, empirical
feedback and convergence mechanisms. In throng this is an architectural
distinction. The Converger is a separate runtime (`crates/harness/src/converge`)
that holds its beliefs as Rust data, runs its own measurements, and delegates
every change to ordinary throng agents. It is not an agent with extra planning
instructions.

```
throng converge --repo . \
  --objective "Invoice amounts must be exact to the cent everywhere ..." \
  --probe "python -m pytest -q tests"
```

## Primitives

| Primitive | Type | Held by |
|---|---|---|
| Observed reality | `ObservedReality`: workspace fingerprint, terminal probe outcome, every probe reading | Rust, re-measured every iteration |
| Terminal reality | `TerminalReality`: the objective, the terminal probe, and the sealed acceptance clauses (verbatim quotes of the objective, each with a probe) | Rust, fingerprinted, immutable |
| Counterfactual realities | `Counterfactual`: a world where the objective already holds, the variables that make it true there, and a credence | Proposed by the model, scored by Rust |
| Causal variables | `CausalVariable`: a condition plus an executable probe | Proposed by the model, measured by Rust |
| Causal dependencies | `Dependency`: from a variable to another variable or to the terminal, with a strength that evidence updates | Rust |
| Experiments | `Experiment`: a bounded instruction for an agent, with falsifiable predictions | Proposed by the model, run by agents on forks |
| Empirical feedback | `Evidence`: what was predicted against what was observed, and the distance before and after | Rust |
| Convergence | `distance()`: the share of the terminal reality (probe and acceptance clauses) not yet met, plus the leading counterfactual's unmet conditions | Rust |
| Mutation | Refutation, credence updates, new counterfactuals, one audited repair per acceptance probe | Model and Rust rules |

## The loop

1. Construct competing counterfactual realities in which the objective already holds. Seal the acceptance clauses into the terminal reality.
2. Derive causal variables, each with a probe. Before any agent runs, the model predicts whether each probe holds now; those predictions are checked immediately and cost no agent time.
3. Measure the discrepancies between observed reality and each counterfactual.
4. Delegate up to `--parallel` experiments concurrently, each to a throng agent working on its own fork of the world.
5. Measure the forks: the terminal probe, the acceptance clauses and every variable.
6. Compare predictions with observations and record evidence in the ledger.
7. Invalidate unsupported assumptions. When a condition was made true but the predicted effect did not follow, the causal link loses strength and the counterfactual loses credence. Links that collapse are refuted, and refuted hypotheses cannot be proposed again.
8. Reconstruct the counterfactuals from the evidence (the model, with the full ledger in view).
9. Repeat until the terminal reality is empirically met, or until a declared iteration, token, dollar or time limit is reached.

A world is adopted only if it moves toward the terminal reality and breaks
nothing that held before. A second improving fork that touched different files
is folded in. Changes nobody commissioned (environment drift) are detected
from the workspace fingerprint, diffed, and shown to the model as evidence.

## Runtime invariants

- The terminal reality never changes outside the audited seal and repair path, and its fingerprint is checked every iteration.
- Success is declared only from probes the runtime itself executed. A run that completes its tasks without convergence is not counted as a success.
- Probes live outside the workspace, so agents cannot see or edit them. A probe that changes the workspace is void.
- Agents cannot change protected paths (`--protect`, default `tests/`). Edits there are discarded before measurement.
- Every budget is a hard limit: iterations, tokens, dollars and minutes.
- The model holds no state. The ledger (`ledger.jsonl` plus `state.json`) holds everything, and `--resume` continues a run after a crash or a context reset.

## Model

The reasoner and the agents use any throng provider. The default is
`claude-code/haiku` for both. The research hypothesis is that architecture
can raise the effective capability of a fixed model, so the same small model
is used everywhere.

## Ablations

| Flag | Removes |
|---|---|
| `--no-counterfactuals` | Counterfactual construction and causal variables. The model plans tasks directly from the objective, inside the same loop with the same feedback. |
| `--no-mutation` | Mutation. The causal model is built once and never revised. |
| `--no-feedback` | Empirical feedback. No observations reach the model, and results are adopted without being measured. |

## Benchmark

The benchmark compares four configurations, all running Claude Haiku: A
(standalone Haiku), B (one throng agent), C (a throng swarm of 4) and D (the
Converger). The tasks are held-out software objectives, each graded by an
independent verifier with hidden tests that no configuration ever sees.
Results are in `bench/converge/`.
