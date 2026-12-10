# throng: product build plan (Tensorust LLC)

Started Dec 10 2026. Lead: Claude. Owner: Matthew Busel.
Source request: build and launch a Rust AI coding tool under Tensorust that competes with Claude Code, Codex, Cline, Cursor and Kilo Code, published on GitHub, the VS Code Marketplace and GitHub Marketplace, with free and paid tiers.

## Decision: build the product on throng

The audit (Dec 10) found the product already half exists in `~/swarm` (throng 0.1.0, 14k lines of Rust, zero commits before today):

| Already built | Where |
| --- | --- |
| Verification engine: content-addressed check cache, coalescing of identical runs, core-pinned priority scheduling, warm build slots, hidden-desktop job sandbox | `crates/engine` |
| Agent runtime: providers (Ollama, OpenAI-compatible, Anthropic, Claude Code lanes), scheduler with rate limits and budgets, tools (read, search, edit, write, check, run, notes, agent messaging), guard (no push, no credential reads), overlay workspaces | `crates/harness` |
| Swarm patterns: fan-out, map, pipeline, continuous, improve (plan, work, reflect, measured lessons), target (drive a failing suite green, with a git ledger) | `crates/harness/src/swarm.rs`, `target.rs` |
| Persistent per-repo knowledge with holdout-measured lessons | `crates/harness/src/knowledge.rs` |
| Terminal session (Claude Code-like REPL), Tauri desktop app (Swarm Field, Core Lanes, Wall, Timeline, command bar), MCP server, HTTP/WS bridge, forge (swarm builds missing tools) | `crates/app`, `ui/` |

Other Tensorust code to fold in (all Mattbusel repos): llm-prices (dated price table, cost accounting), llm-budget (hard dollar caps), tokio-prompt-orchestrator (proxy: dedup, circuit breakers, caching), HelixRouter (adaptive compute routing), llm-sync (CRDT shared agent state), mem-graph and tokio-agent-memory (knowledge graph and causal memory), corescout (machine-level memory of what actually happened), swegraph-lite (bug localization), treeproof and qstate (signed receipts), the Tensorust spend router (per-request model routing).

## Position (takes a side)

An agent that says "done" without a passing build is guessing. throng runs a swarm in parallel and only hands you a change your real build and tests passed. One shared engine means 20 agents do not cost 20 cold builds. Your keys or your local models, at cost, no token markup.

Who will disagree: people who want one hosted subscription with bundled tokens and no tests in the loop. throng is not for them.

## Tiers

| Tier | Price | What |
| --- | --- | --- |
| Open source (MIT) | free | CLI, terminal UI, desktop app, VS Code extension, MCP server, GitHub Action; unlimited agents; BYOK and local models |
| Pro | $19 / month | throng GitHub App on private repos (issue to PR, CI auto-fix, PR review), run history and cost analytics across machines, knowledge sync |
| Team | $39 / seat / month | shared team knowledge, org budgets and model policy, audit receipts, priority support |

Billing: Stripe Checkout and customer portal (Tensorust Stripe account), webhook issues a signed license; `throng login`. GitHub Marketplace plans mirror these once the app passes 100 installs and tensorust-ai is a verified publisher (GitHub rule). Prices get checked against the competitive research before launch.

## Lanes

| Lane | Scope | Runs as |
| --- | --- | --- |
| A. Research | competitors, top complaints, pricing, marketplace rules, search terms, benchmark logistics | background agent (read-only) |
| B. Portability and release | Linux and macOS builds (engine sandbox per OS), GitHub Actions CI on 3 OSes, release binaries, crates.io, install scripts | background agent |
| C. Core agent | more providers (Gemini, OpenRouter, Groq, DeepSeek, LM Studio, any OpenAI-compatible), model routing per role, llm-prices costing, context compaction, repo map and search, git and PR tools, non-Rust verification (npm, pytest, go) | throng swarms on throng (claude-code lanes), lead integrates |
| D. VS Code extension and UI | extension that runs `throng serve` and shows chat, swarm field, task graph, diffs, timeline, costs; redesign for a premium look | background agent |
| E. GitHub | GitHub Action (headless `throng run` to a PR), GitHub App (comment triggers, CI auto-fix, review), Marketplace listings | after B |
| F. Billing and site | Stripe products, license service, landing page and docs | after A |
| G. Benchmarks | engine benchmark (have it), SWE-bench Verified subset then full, throng vs plain Claude Code on the same model; reproducible scripts and published results | after B and C |

Machine limits (his rules): at most 2 Rust builds at once locally, keep 8 GB RAM free, heavy builds in GitHub Actions, no browser tabs opened by tests, about 3 agent teams at once.

## Ship order

1. v0.2 public: Mattbusel/throng on GitHub, release binaries for Windows, Linux and macOS, `cargo install throng`, docs.
2. VS Code Marketplace and Open VSX (Cursor, Windsurf and VSCodium install from Open VSX).
3. GitHub Action on GitHub Marketplace.
4. GitHub App with free plan; Stripe Pro and Team.
5. Benchmarks published with scripts.

## Status log

- Dec 10 2026 05:40 ET: baseline committed locally (566bf19). Plan written. Lanes A, B, D starting.
