# Changelog

Release notes come from this file: the release job publishes the section whose heading matches the tag (`## 0.2.0` for `v0.2.0`).

## Unreleased

## 0.4.0 (2026-12-11)

- Search any problem you can score with `throng evolve`. The engine checks every candidate.
- Use Claude on your Claude Code subscription for every model call. No API key needed.
- Pick models by proof with `throng models`. New models from any lab get tested before throng uses them.
- Connect your Obsidian vault. throng reads your notes, measures which ones help, and writes what it learns back.
- Explore once per swarm. One explorer briefs every worker, so workers stop re-reading the same code.
- Solve small tasks with one agent. It writes the failing test and the fix; the engine proves both.
- Fix: a result branch could undo work you committed while a run was going.
- Fix: a repo's config could turn the sandbox off. Repos can now only tighten it.
- Fix: a corrupted cache entry could fake a pass. Entries are checked and decisive results re-run.

Details:

- Fix a data-loss bug in result branches: `commit_branch` now forks the branch at the commit the run's snapshot was taken from (recorded with the snapshot, with whether the tree was dirty), so merging it is a real 3-way merge and commits made mid-run survive. When that commit is unknown it forks at HEAD and 3-way merges every file HEAD changed since the snapshot, refusing (and naming the conflicting paths) instead of overwriting. `apply_to_worktree` and the target ledger commit are base-checked like `apply_checked`. Also fix git worktrees (`.git` file is skipped everywhere, the temporary worktree and any empty branch are removed on failure) and keep CRLF line endings so `result.patch` applies with plain `git apply`.
- The `claude-code` provider now answers single model calls (evolve mutations, planners, reflectors, explorers, compaction summaries, calibration) through a headless `claude -p` on your own Claude Code login, with tools off and your CLAUDE.md, memory, plugins and MCP servers left out; usage is priced at API list rates so runs stay comparable. Before, only full Claude Code workers could use it.
- Add Obsidian vault support: point `[vault] paths` (user config only, or `THRONG_VAULT`) at a folder of Markdown notes and agents learn from it. Notes are BM25-indexed (title, aliases, tags, headings, body, wikilinks and backlinks, cached incrementally), the best section of each relevant note is injected after the shared prompt prefix under "From your notes" (redacted, token-budgeted), agents get read-only `vault_search` and `vault_read` tools (also on the MCP server), every note goes through the same shown/withheld mirror as lessons so notes that hurt stop being injected, and with `write = true` verified or mirror-helpful lessons are written back as linked notes under `<vault>/throng/`. New `throng vault status|search|read` and `throng knowledge`. See docs/vault.md.
- Add `throng evolve`: verified evolutionary search for any problem with a machine-checkable score. Seed files plus an evaluator command (JSON score on the last stdout line, run sandboxed through the engine, cached by content) feed island MAP-Elites archives; each child is one LLM call that returns SEARCH/REPLACE edits, with its model chosen per child by a Thompson-sampling bandit on score gain per dollar. Resumable ledger, `--max-samples/--max-usd/--generations`, `throng evolve status`. See docs/evolve.md.
- Add a model registry: `throng models sync` builds `~/.throng/models.json` (`THRONG_HOME` respected) from the public OpenRouter catalog, the llm_prices table, local Ollama and your configured providers and lists new ids; `throng models calibrate` runs a fixed 12-task verified suite on a model and records outcomes; routing (cost ladder start rung, worker default) picks the lowest expected cost per verified pass, and a new model enters routing only after calibration beats an existing rung. See docs/models.md.
- Run every agent command, check and warm-up build inside an OS sandbox. Linux: Landlock (writes only in the job's slot and temp, your secret files unreadable, no signals or /proc reads outside the job) and a loopback-only network namespace. macOS: Seatbelt. Windows: low integrity level plus no-read-up labels on secret files. Secret environment variables never reach a job.
- Add `sandbox = "off" | "standard" | "strict"` (`.throng/config.toml`, user config or `THRONG_SANDBOX`). Strict limits reads to the repo, toolchains and system folders and adds a seccomp filter on Linux. Check results end with the active sandbox.
- Add `throng sandbox`: shows the level and what enforces it; `--reset-labels` removes every Windows label throng set.
- Keep the cargo home read-only for builds: warm-up runs `cargo fetch` first, so build scripts cannot change crate sources other projects use.
- Add `throng arena` (build with `--features arena`): red proposes scenarios (a fixture repo, a task, typed faults, a seed), blue runs throng's own swarm to patch throng, and a deterministic referee checks 8 invariants on every run. Scenarios that break one go into a permanent archive and replay from their seed. A patch is kept on `arena/gen-N` only if resilience rises, no archived scenario regresses, the test suite passes and benchmark wall time drops no more than 3%. `throng arena pin` hashes the protected set (referee, catalog, archive format, sandbox, guard, redactor, CI, the `arena` feature flags); a changed hash aborts the generation.
- Add fault hooks to the engine and harness behind the `arena` cargo feature (off by default, never in release builds): process spawn and exit, build slots, cache reads and writes, model calls, tool output.
- Add an Arena view to the UI: resilience, recovery, containment and benchmark curves per generation, the archived scenarios and the kept patches.

## 0.3.0 (2026-12-10)

- Add the `solve` pattern: agents write a reproduction test that must fail on the original code, others write candidate fixes, every fix runs against every test through the engine, the best one wins. A candidate x test grid shows why.
- Add a mutation gate: throng plants small bugs in the changed lines and checks that your tests catch them (`mutation_gate = 0.6` in `.throng/config.toml`). Results read "mutation 9/12 killed" with surviving mutants listed.
- Make a swarm cost close to one agent on input tokens: every agent sends a byte-identical, cached prompt prefix; the per-agent task comes after it. `prefix_cache_hit_ratio` is reported.
- Get cheaper over time: `route = "auto"` starts workers on the cheapest model that has passed this kind of task on this repo (local models first) and climbs only after a failed check. `throng stats` shows cost per verified change, first 10 vs last 10.
- Add `--batch`: background runs use the Anthropic and OpenAI batch APIs at half price.
- Add a Claude Code plugin: `/plugin install throng --marketplace Mattbusel/throng` gives `/verify`, `/swarm`, `/improve` and the throng tools.
- Test multi-crate workspaces end to end.

## 0.2.1 (2026-12-10)

- Fix checks in Rust workspaces with more than one library crate: the engine passed `--lib` once per crate and cargo refused the command. One `--lib` now covers every member.
- Keep loopback reachable in offline mode (`NO_PROXY` covers localhost and 127.0.0.1), so test suites with local mock servers pass under throng.
- Publish whatever platforms built when a CI runner never arrives; reruns add the rest.

## 0.2.0 (2026-12-10)

- Talk to throng in a terminal: a lead agent reads, edits, runs your checks and hands back a change only when it passes. Modes: ask, verified, plan. `throng -p "goal" --json` for scripts and CI (exit 0 verified, 3 not verified).
- Judge "verified" against the starting test results: pre-existing failures do not block a change that breaks nothing new (`strict_verify = true` restores the strict rule).
- Verify Node, Python, Go, Java, .NET and Ruby projects with no config, next to native Rust.
- Add providers: Gemini, OpenRouter, Groq, DeepSeek, xAI, Mistral, Together, Fireworks, Cerebras, Moonshot, Z.ai, Qwen, LM Studio, vLLM. Price every call with llm-prices; Anthropic prompt caching with cache-aware cost.
- Give agents a ranked repo map (tree-sitter, 8 languages), context compaction, per-role models, MCP servers as tools, and secret redaction in transcripts and logs.
- Run throng from GitHub: `throng ci` answers `/throng` comments and labeled issues with a verified pull request.
- Run on Linux and macOS. Each engine job leads its own session; stop and timeout kill the whole process tree.
- Keep Unix jobs off the screen: no DISPLAY or Wayland, no session bus, no-op `xdg-open`, `open` and `$BROWSER`.
- Read CPU topology and free memory on Linux (sysfs, /proc, cgroup limits) and macOS (sysctl, Mach).
- Build a lean CLI with `cargo install throng --no-default-features`: no Tauri, no webview libraries. `throng serve` still serves the web UI.
- Ship 6 binaries on every `v*` tag: Linux x86_64 and aarch64 (static musl), Linux desktop x86_64, macOS Apple Silicon, Windows x64 and ARM64. Intel Macs: `cargo install throng`.
- Install in one line with `install.sh` or `install.ps1`. Both check the sha256.
- Test every push on Linux, Windows and macOS.
- Chat first in every UI (desktop app, browser, VS Code): talk to the lead, review verified change sets, apply or discard. The swarm views stay one click away.
- Add `session.files` to the bridge for `@file` completion.
- Select a scripted model in end-to-end tests with `THRONG_TEST_SCRIPT=<json>` on `throng serve`.
- Test the VS Code extension in a real editor on every push (activation, commands, webviews, a chat turn).
- Ship the VS Code extension per platform with the binary inside (win32, linux and darwin, x64 and arm64), plus a universal VSIX.
- Fix checks that reported another state's test results. With the build-dir layout of newer cargo (seen on 1.100), new build slots hard-linked the workspace's own test binaries from slot 0, so a build in one slot rewrote the binary another slot ran. Slots now share only external dependency artifacts, slot folders made by older versions are rebuilt, and cached results from older versions are dropped.
- Refuse to build a workspace state whose files changed on disk since it was taken, instead of testing the new content under the old state's name.

## 0.1.0

- Baseline: verification engine, agent harness, desktop app, MCP server, local bridge.
