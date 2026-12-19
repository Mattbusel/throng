# Research and experiments

throng is the open-source coding agent that hands back only the changes your tests verified. That is the product, and the [README](../README.md) covers it.

This page lists the research built around it. Everything here is **Experimental**: the commands run, the numbers below link to their runs, and any of it can change or go away in a release without notice. `throng --help` does not list these commands; `throng help experimental` does.

`throng worker`, `throng remote` and `throng economy` are only in the node build from 0.6.0: `throng-node-<target>.tar.gz` on Linux releases (with the `throng-economy` binary), or `cargo install throng --locked --no-default-features --features node`. The release CLI and desktop builds print which build has them and exit 2.

| Experiment | Command | Status | Docs | Measured results |
| --- | --- | --- | --- | --- |
| Verified evolutionary search (AlphaEvolve-style problems with a machine-checkable score) | `throng evolve` | Experimental | [evolve.md](evolve.md) | [Evolve benchmarks](benchmarks.md#evolve), [circle packing baselines](../bench/evolve/circle_packing/BASELINES.md) |
| Capability evaluation: strategies over benchmark suites under matched budgets | `throng eval` | Experimental | [eval.md](eval.md) | [False-Done Challenge](../bench/challenge/README.md), [cost ladder vs Claude Code](benchmarks.md#verified-cost-ladder-vs-claude-code-livecodebench-v6-atcoder-dec-14-2026) |
| Objective optimisation: a spec, a scoreboard and measure cycles | `throng objective` | Experimental | [objective.md](objective.md) | none published |
| Decisions from measured evidence, and the gate that enforces them | `throng decide`, `throng gate` | Experimental | [decide.md](decide.md) | none published |
| Next-experiment scheduling by value per hour and per dollar | `throng discover` | Experimental | [discover.md](discover.md) | none published |
| Open-source component discovery, screening and integration plans | `throng scout` | Experimental | [scout.md](scout.md) | none published |
| Adversarial co-evolution: red scenarios against throng, blue patches, a deterministic referee | `throng arena` (built with `--features arena`; never in release builds) | Experimental | [arena.md](arena.md) | none published |
| Swarm coordinator on an OpenWrt router, with workers on machines you own | `throng-router`, `throng worker`, `throng remote` | Experimental (measured on emulated hardware) | [openwrt.md](openwrt.md) | [OpenWrt benchmarks](openwrt.md#benchmarks) |
| Household electrical wiring as the link between nodes | `throng-powerline` | Experimental | [powerline.md](powerline.md) | none published |
| Economic node: a realized-earnings ledger and a hard policy engine | `throng economy` | Experimental | [economy.md](economy.md) | none published |
| Tool forging: a swarm builds a CLI until its acceptance tests pass | `throng forge`, `throng forged` | Experimental | `throng forge --help` | none published |
| Training data from verified work | `throng export-traces` | Experimental | `throng export-traces --help` | none published |
| Model throughput and harness overhead | `throng bench-llm`, `throng bench-runtime` | Experimental | `throng bench-llm --help` | none published |
| Converger | none in any release (branch `converger` only) | Experimental, not shipped | none | none published |

## How to read the numbers

- [Benchmarks](benchmarks.md) holds every run with its scripts, task ids and grading logs, including the runs throng lost.
- The [False-Done Challenge](../bench/challenge/README.md) is the public board for how often an agent says "done" while the hidden tests disagree. We publish the runs we lose.
- A row that says "none published" has no public measurement yet. Treat it as a working prototype, not a result.
