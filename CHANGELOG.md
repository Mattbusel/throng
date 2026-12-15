# Changelog

Release notes come from this file: the release job publishes the section whose heading matches the tag (`## 0.2.0` for `v0.2.0`).

## 0.5.6 (2026-12-15)

The Economic Node can now act outward through tools it carries itself, run the services its strategies build, take x402 payments at its gateway, and recover from transient failures on its own. Everything outward still happens only after the policy gate cleared the exact action at the moment of execution, and is written to the actions log.

**Built-in effectors.** `executor.effectors` takes `builtin:` tools:

- `send_message:email` = `builtin:email`: one plain-text email through Resend (`RESEND_API_KEY` in the node's env file) from the configured sender, whose domain must be on `executor.email.from_domains` and whose name must be the identity the message was cleared as. The body keeps the policy's opt-out line and postal address; the tool adds a one-click opt-out link (and `List-Unsubscribe` headers) served by the router's gateway at `/_optout`, signed with a key the gateway and the node share, so nobody can opt out someone else. Opt-outs from the link are applied at the next tick, permanently. The tool refuses an opted-out recipient, more than one recipient, or a sender off the allowed domains, and sends with an idempotency key, so a repeated job cannot send twice. Per-recipient-once, the daily cap and opt-outs are still the policy's.
- `publish_listing:x402` = `builtin:x402-listing`: sets the cleared price (never zero) and listing text on the routes the listing's strategy exposed, then registers the gateway's origin with x402scan: an unauthenticated registration gets a Sign-In-With-X challenge, which a dedicated listing key signs (EIP-191). The key is generated in the node's home on first use (`throng economy listing-key` shows its address), holds no funds and is never the payout wallet's key. A directory that asks for payment instead of a sign-in is never paid.
- `set_price:x402` = `builtin:x402-price`: the cleared price on one of the strategy's own routes.
- `create_account`, `accept_terms`, `deliver`, `spend`, `move_money` and `submit_work` have no built-in tool: they keep failing with `missing_capability:effector:...` unless a tool is configured. (x402 delivery happens in the gateway: a paid request is served.)

**x402 on the service gateway** (throng-router, UCI `x402_pay_to`, `x402_network`, `x402_facilitator`, `cdp_key_id`/`cdp_key_secret`, `public_url`). With a pay-to address set, every call to a route must be paid at the route's price, in USDC (`exact` scheme, x402 version 2): an unpaid call gets `402` with the terms (in the body and `PAYMENT-REQUIRED`; `payTo` the configured owner wallet). A `PAYMENT-SIGNATURE` for exactly those terms is verified by the facilitator (Coinbase's, authenticated with a CDP Ed25519 key, or x402.org's on Base Sepolia), the request is forwarded, and the service's answer is released only after the payment settled, with the receipt in `PAYMENT-RESPONSE`. A failed call is never settled; a route with no price, or a zero price, is not served at all. The gateway serves `/.well-known/x402` and `/openapi.json` (with `x-payment-info`) for the priced routes. Each settlement is appended to `<state_dir>/settlements.jsonl` (tx hash, route, strategy, amount).

**x402 income counts for the strategy that earned it.** With `x402.settlements_file` set, an on-chain USDC transfer to the wallet whose tx hash and amount match a gateway settlement is tagged with that route's strategy, so it is the node's own earnings (0.5.5 left all wallet income untagged). Income still comes only from the chain; the settlements file can only attribute it.

**The service runner** (`[executor.runner] enabled = true`). When a strategy's workspace has a committed `serve.sh` (only engine-verified patches are committed there) and the strategy has a gateway route, each tick: the policy judges `expose_service` for it again; the commit is exported and its check (`checks.sh`) runs as the service's own user; a passing revision runs under procd as `throng-svc-<route>`, as an unprivileged per-service user (`svc-<route>`, no shell), with `PORT`/`HOST=127.0.0.1` for its route's loopback port, in a cgroup with memory, CPU and process limits, restarted on a crash, its output in the system log. A service found listening anywhere but `127.0.0.1:<its port>` is stopped. The emergency stop stops every service. `throng economy services` lists them; starts, updates and stops are in the actions log (`stage: service`).

**Retrying transient failures.**

- throng-router: a model call that fails transiently (network unreachable, DNS, connection refused, 429, 5xx, a local model server still loading) is retried with capped exponential backoff (`model_call_tries`, default 4); a job whose planning or research still failed that way goes back to the queue with a not-before time (`job_retries` 4, `retry_base_s` 60 doubling to `retry_max_s` 1800). The gateway that serves workers' model calls retries the same errors.
- The executor queues a failed job again when its failure was transient (`router_failed` with a transient reason, `router_lost_job`; `effector_failed` only for listings and prices), with a backoff (`[executor.retry]`: `max_attempts` 4, `base_minutes` 15 doubling to `max_minutes` 240, failures newer than `window_hours` 72). Each retry is an event in `jobs.jsonl` and the attempt count is in the job's outcome. Policy refusals, missing capabilities, rejected or mismatched effects, verification failures, spends, transfers and messages whose sending tool ran are never retried; nothing is retried under the emergency stop or for a killed strategy, and every retried job is judged by the policy again before it goes out.

Limits: x402scan is the only directory the listing tool registers with (other indexes such as x402 List import from it; Coinbase's Bazaar lists a resource after its first settlement through the CDP facilitator). The runner needs cgroup v2 and refuses to start a service without it; on the router the service can use only what the router has (busybox, and whatever packages the owner installed). Email opt-outs come back through the gateway's link only; replies are not read.

## 0.5.5 (2026-12-15)

The Economic Node's jobs now run. Until 0.5.4 an action the node's policy allowed was only written to `jobs.jsonl` and nothing carried it out.

**The executor.** With `[executor]` in `economy.toml` (router URL and token file), every tick sends cleared jobs to throng-router's control API on the same router and records what came back in `jobs.jsonl`: queued, then running on the router, then done (with the router's report, the verified patch and its log under `artifacts/<job>/`) or failed with a machine-readable reason. Each strategy step carries its job's outcome, so the node's next tick sees real results. `throng economy jobs` lists them.

- `local_work` becomes a router job whose goal is the action plus the node's standing constraints (the limits it was cleared under, the configured rules files, no outward action, no spending). As a `code` job, the router's workers change the strategy's workspace repository and a change is accepted only when throng's engine verified it; the patch is then committed to the workspace. As a `research` job, the router writes a report.
- Outward actions (expose a service, publish a listing, set a price, submit work, send a message, create an account, accept terms, deliver, spend, move money) are prepared by a router agent that has no credentials and no tool with outward effects. The side effect happens only through the policy gate: it checks that the effect is the action that was cleared (same kind, platform, recipients, identity, destination and price; amounts can only go down), judges it against the policy as things stand at that moment (emergency stop, spendable balance, daily caps, opt-outs, payout destinations), writes the decision to the hash-chained actions log, and only then runs the tool configured for it (`executor.effectors`).
- Limits: the executor performs no outward action unless a tool is configured for that action. A job the node has no tool or capability for fails at once with `missing_capability:...`; `expose_service` on a node behind the owner's NAT fails with `missing_capability:public_inbound_endpoint`, and the executor never opens ports or builds tunnels. A spend is booked when queued and released if it does not happen. With the emergency stop set, nothing is sent and running router jobs are cancelled.

**What the node earned.** The ledger reads whole accounts, so it also held money the company already had: a node could see that as its own and spend it. The node's realized net and its spendable balance now count only entries after its `epoch` (experiment start, top-level in `economy.toml`; default: its first 0.5.5 tick) that its own strategies earned or spent, plus its own model calls and spending, plus owner seed capital. Company income and costs are still read and shown, as "company totals (context only)", and never become spendable. `throng economy status` shows "earned by throng since <epoch>" separately.

- An opportunity inbox: the router's objective job (a schedule with `propose 1`) can end its report with proposed opportunities, and `throng economy propose` adds one by hand. The node judges each one by its own rules before it can become a strategy, exactly like the ones its connectors find: an x402 proposal naming an existing seller is validated against real on-chain payments; one it cannot validate stays listed with the reason and is never acted on. The node's objective text (`objective_files`) is given verbatim to every model that works for it.
- A public endpoint without opening ports: throng-router has an optional service gateway (`service_port`, loopback only) that forwards `/<service>/...` to loopback services; an outbound tunnel on the router (Tailscale Funnel or Cloudflare Tunnel) publishes that one port. With `public_base_url` set, `expose_service` registers the route after the policy gate and returns the public URL as the job's outcome. The control API, SSH and LuCI are never behind the tunnel.
- A new strategy workspace comes with a check (`checks.sh` runs every `tests/*.sh`), so throng's engine has something to verify on a router whose workers have no language toolchain.
- throng-router: the planner can be any OpenAI-compatible chat completions server (`planner_model openai/<model>` with `openai_base_url`), for local models.
- throng-router: research on an Anthropic-compatible server that is not Anthropic's API (llama.cpp) no longer offers Anthropic's server-side web search, which such servers turned into empty `fetch_url` calls; a model asking for a tool that does not exist gets an error answer. Job goals may be up to 32,000 bytes (was 8,000), room for a task plus its constraints.
- OpenWrt: the init script passes `anthropic_base_url`, `openai_base_url` and `gemini_base_url` from `/etc/config/throng` to the coordinator (they were dropped), so an upgrade keeps a local-model setup.
- Releases: the OpenWrt packages (`.apk` and `.ipk` for every architecture) and `SHA256SUMS-openwrt` are attached to the GitHub Release of each tag, and the release job checks that every file it built, including the Linux musl CLIs, is on the release.

## 0.5.4 (2026-12-15)

- Fix: `throng vault search` with a query made only of common words or punctuation ("to do", "- [ ]") returned nothing. Such queries now match as a phrase, also with spaces and punctuation ignored, so "to do" finds "todo" and "To-Do".
- `throng vault status` shows where each vault path comes from (`[vault] paths` in the user config, or `THRONG_VAULT`) and, when both are set, that `THRONG_VAULT` adds a vault rather than replacing one, with the config file to edit.

## 0.5.3 (2026-12-14)

This release adds two things: throng running as a swarm coordinator on an OpenWrt Wi-Fi router, and the Economic Node, an always-on node scored only by money actually earned.

**Throng on a router.** `throng-router` is a ~2 MB static coordinator for OpenWrt 25.12 (`.apk`) and 24.10 (`.ipk`) on aarch64, armv7, mipsel (MT7621-class) and x86_64. The router itself plans jobs with a model, keeps a persistent job queue and a scheduler, finds and ranks workers, runs the cost ladder, and accepts only results that a worker signed and the engine verified. PCs and servers join as `throng worker`. Nodes talk over encrypted, mutually authenticated links; workers and other routers dial out, so they work behind NAT, and routers can lend each other workers across networks. Measured under QEMU emulation (not real hardware): at most 2.4 MB of router memory and 0.75% of one core during a job; bulk TCP forwarding through the router was unchanged with the coordinator running. Not yet shown: a complete multi-subtask job passing end to end (the emulated runs used a free-tier model that hit its limits; one subtask was fully verified and accepted). Install, security model and benchmarks: docs/openwrt.md.

**Economic Node.** `throng economy` (router binary `throng-economy`) is scored only by realized net earnings from a tamper-evident ledger (Stripe, x402 USDC on Base; Apify costs). It finds existing paid demand, validates that real payments happen before working on it, and scales a strategy only after the ledger shows it earning. It acts on its own within hard limits: it spends only money it has earned (plus any seed capital the owner sets, default $0) and a small model-call allowance; payouts go only to the owner's configured accounts; outreach is honest, one-to-one and capped, with permanent opt-outs; trading, betting, prediction markets, speculative crypto, impersonation and fake engagement are refused. Every action is logged, and an emergency stop can only be lifted by a person at a terminal. Details: docs/economy.md.

- Run a throng swarm from a Wi-Fi router. `throng-router` is a coordinator for OpenWrt (25.12 `.apk`, 24.10 `.ipk`; aarch64, armv7, mipsel, x86_64): it plans jobs with a model, keeps a persistent job queue and a cron scheduler, ranks workers by free slots, toolchains, load, round-trip time, loss and Wi-Fi signal, sends them signed tasks, and accepts a change only when the engine's check passed on it and again, with every patch applied, on a second worker. A static binary of 1.7-2.4 MB; in QEMU it used 1.6-2.4 MB RSS and 0.75% of one emulated core across a job run. See docs/openwrt.md.
- `throng worker` joins a coordinator with a single-use invite and runs its tasks as verified `throng -p` sessions and engine checks. Workers hold no API key: their model calls go over the encrypted link to the coordinator, which checks the task, the model (ladder rungs only), the job, daily and per-node budgets, retries provider rate limits, and pays. Anthropic, Gemini (native API) and OpenAI-compatible providers.
- `throng remote` submits jobs and reads results from anywhere with an invite that grants the submit role.
- Swarm links are Noise XX (X25519, ChaCha20-Poly1305, BLAKE2s) with a key pair per node; enrollment, tasks and results are Ed25519-signed; roles (run, submit, federate, relay, admin), revocation, rate limits and per-node spend quotas. Members dial out, so workers and peer coordinators behind NAT need no open port; a reachable coordinator can relay for one that is not. Coordinators federate: one lends its workers to another, results come back signed by both.
- Research jobs run on the router itself: a model tool loop with web search (Anthropic) and `fetch_url`, which goes through an SSRF guard that refuses loopback, private, link-local and CGNAT addresses and the router's own addresses unless allowed.
- Fix: the Gemini provider replays the model's own parts, so Gemini 3 function calls keep their thought signatures (before, the second turn of a tool-using session failed with HTTP 400). Thinking tokens are counted as output. Prices for claude-haiku-5-5, claude-sonnet-5-5, claude-fable-5-2 and gemini-3.5-flash-lite.
- `throng economy` (and the router binary `throng-economy`, crate `throng-economy`): an always-on Economic Node scored only by realized net earnings. A hash-chained ledger reads Stripe balance transactions, x402 USDC receipts on Base (EIP-3009 settlements to the payout wallet), Apify usage costs, fixed costs and model spend, read-only. Discovery reads the x402 Bazaar, the Apify Store and funded GitHub bounties, validates buyers and payments on-chain before any work, and ranks by expected net per dollar and per hour. Nothing waits on a person: a policy engine in code allows accounts and platform terms as the configured company, listings, prices, exposed services, outreach (one recipient, once unless they reply, permanent opt-outs, daily cap, CAN-SPAM footer), paid deliveries and payouts to listed accounts. It allows cash spending only from the spendable balance (realized net plus owner seed capital, which is never counted as earnings). It forbids trading, betting, prediction markets, speculative crypto, fake engagement, impersonation, spam, payouts to unlisted destinations, delivery before payment, zero prices and outbound text that offers concessions or discloses sources. Every action, taken or refused, goes into a hash-chained actions log, and `throng economy stop` freezes everything but reads until a person resumes it at a terminal. Strategies scale only after realized net > 0 and a `throng decide` adopt record, and are killed when their budget runs out with net <= 0. `crates/economy/openwrt/install.sh` installs it on OpenWrt (crond tick, boot tick, LAN status at `/cgi-bin/economy`). See docs/economy.md.

## 0.5.2 (2026-12-14)

- The VS Code extension's changelog now covers every release since 0.2.0. No other changes from 0.5.1.

## 0.5.1 (2026-12-14)

- Fix: with the Claude plan (`claude-code`) provider, tool calls the model wrote in Claude's own `<invoke>`/`<parameter>` markup were printed as text instead of run. They now run like any other text-protocol call; unknown tool names are still ignored.
- The verified cost ladder is the default. When you don't pin a model, Claude plan runs start each task on haiku and move to sonnet only when throng's check rejects haiku's change. In `throng eval` on LiveCodeBench v6 (30 AtCoder medium and hard problems), the ladder passed 28/30 at $0.011 per pass; Claude Code on sonnet alone passed 24/30 at $0.040 (docs/benchmarks.md). Pin `--model` (or `model` in `.github/throng.toml`) to turn it off.
- Every run result shows its false "done" count: how many workers handed in a change as done that throng's check then rejected. It appears in `throng run` output, the Action's outputs and every pull request.
- Rust repositories get the mutation gate by default: a change is verified only if its tests catch small bugs injected into the changed lines. A gate set in `.throng/config.toml` replaces this default.
- Every pull request the throng Action opens carries a verification receipt (tests passed, gate, workers, false "done"s caught, models, cost, run log) and a "verified by throng" badge.
- `throng badge` checks a repository and writes a README badge, "verified by throng: N/N tests" (SVG, or shields.io endpoint JSON with `--format shields`), and prints the markdown to embed it.
- `throng eval`: `ladder` and `ladder-stress` arms, `answered` and false "done" columns, and `throng eval compare` for head-to-head tables across runs.
- Fix: `throng check` on a binary-only crate with a path-dependency library no longer fails on a doc step. Node projects get their `node_modules` in the check. vitest's colored summary is now counted. Bare `tests/test_*.py` projects are detected.
- Fix: Windows jobs under a data dir outside the user profile (e.g. `C:\work`) can now write their temp dir. Before, every Python check there failed before its tests ran.
- Fix: `throng run` workers on Rust repositories no longer hit the 8 GB job memory cap while building.

## 0.5.0 (2026-12-14)

- Start with no setup. A bare `throng` finds a model by itself: an API key, then your Claude plan through a signed-in Claude Code, then a running Ollama. No `--model` flag and no API key needed.
- Run `throng doctor` to see what is installed, which model throng will use and why, and the one command that fixes each gap.
- Choose a model once, on first run. If nothing is found, throng asks (Claude plan, API key or Ollama) and saves the choice.
- Install with a double-click. Releases now include a Windows setup.exe (no admin) and .msi, and a macOS .dmg of the desktop app.
- See the Claude plan in the desktop app. It starts on the model this machine has and lists "Claude plan" as a provider, with no key box.
- The install scripts finish by running `throng doctor`.
- Optimize any measurable objective with `throng objective`: a spec, a scoreboard with anti-gaming checks, and a planner, executor and verifier loop.
- Decide from evidence with `throng decide` and `throng gate`: arms, paired with-vs-without comparisons, replayable decision records.
- Benchmark strategies with `throng eval`: arms (`sc`, `refute`, `claims`, `collective`), matched budgets, held-out suites, scaling sweeps, and a per-call reasoning effort setting.
- Pick the next experiment with `throng discover`, and screen open-source components with `throng scout`.
- Fix: scripts that model sessions write and run during `throng eval` and `throng run` are now contained.

Details:

- Model detection (`session::config::detect`): provider keys first (an explicit choice), then a signed-in Claude Code (`CLAUDE_CODE_OAUTH_TOKEN`, `~/.claude/.credentials.json` or an `oauthAccount` in `~/.claude.json`, and the `claude` binary present), then Ollama answering on `OLLAMA_HOST` within 300 ms. A configured `[models] lead` or `--model` still wins. `throng -p` outside a terminal with nothing found exits 1 with the three fixes instead of failing on a missing Ollama. `THRONG_NO_SETUP=1` skips the first-run question.
- First-run setup writes `[models] lead` into the user config and keeps the rest of the file. Keys are still never written to files: the API key option prints the `setx`/`export` line to run.
- `throng doctor` checks Claude Code (installed, signed in), API keys (names only), Ollama (running, installed), the model and its source, git, the git repository and the sandbox. Exit 0 when a model is usable, 1 when not.
- The desktop app's `env` reply carries `detected` (provider, model, reason); the composer seeds its defaults from it when the user has not chosen a provider.
- Release workflow: a Tauri bundle step builds `throng-<version>-windows-x64-setup.exe` (NSIS, per-user), `throng-<version>-windows-x64.msi` and `throng-<version>-macos-arm64.dmg` (ad-hoc signed; first open: right-click, Open) with sha256 files. The app's version now comes from Cargo.toml.
- `throng objective init|measure|status|run|reproduce`: spec, model-versioned VictoryModel with anti-gaming pairs, Strategist and Critic, a planner/executor/verifier loop whose research actions use a real model lane (`--model`, else the spec's first model), MCP tools `throng_objective_status` and `throng_objective_run`, and a worked example in `examples/objective` (docs/objective.md).
- `throng decide`: an expression parser with point and sound interval evaluation, arm names that may contain `:` (eval arms like `sc:4`), composition and novelty generation for architecture search, paired with-vs-without decisions, and a fix to the paired P(lift) (docs/decide.md).
- `throng eval`: suites and arms with agent sessions, answer clustering and executed evidence; `refute:<k>`, `claims:<k>` and `collective:<k>` (reliability-weighted consensus) arms; held-out suites and scaling sweeps; terminal failures counted instead of dropped; reasoning effort recorded for every Claude Code call (`claude-code/opus@high`, `--effort`); the `fsamp-eg` arm dedupes answers semantically with equality saturation (`egg`, MIT), an integration still being measured (docs/eval.md).
- `throng discover init|next|report|replay`: next experiment actions by value per hour and per dollar, paired allocation, anytime-valid early rejection and a simulator for tuning its own policy (docs/discover.md). Integration slugs whose goal is not built yet no longer break it.
- `throng scout discover|import|probe|plan|status`, with three measurement fixes in `probe` and license checks (docs/scout.md).
- `throng evolve`: a GPU kernel benchmark (KernelBench, MIT) and an AlphaEvolve problem suite with corrected per-problem statuses; circle packing n=26 reached 2.635743 in 150 samples for $1.12 (docs/benchmarks.md).
- Verification sees the tests of Rust workspace members, not only the root package.
- Sandbox: builds on aarch64 musl; sandboxed processes are marked (`THRONG_IN_SANDBOX`) so sandbox self-tests and git push/clone tests skip when nested, and throng verifies its own repo (466/466). Model-written scripts in eval and run sessions go through the new `contain` module.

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
