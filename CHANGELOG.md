# Changelog

Release notes come from this file: the release job publishes the section whose heading matches the tag (`## 0.2.0` for `v0.2.0`).

## 0.6.0 (unreleased)

Done means verified. throng is the open-source coding agent that hands back only the changes your tests verified. Be a throng of one.

Draft: other 0.6.0 work adds its lines here before the tag.

### Added

- `throng help experimental` (also `throng experimental`) lists every command `throng --help` no longer shows, with the research commands marked Experimental.
- `docs/research.md`: the experiments (evolve, eval, objective, decide, discover, gate, scout, arena, the OpenWrt router and workers, powerline, economy, forge, the Converger branch), each labelled Experimental with its docs and published results.
- **Your ChatGPT plan through Codex (Experimental).** `--model codex/<model>` (or `--model codex` for Codex's own default model) runs throng on the Codex CLI's ChatGPT login, with no API key. Each call is one `codex exec` in an empty temporary folder, read-only, with no approvals and no web search, and throng runs the tools. When nothing is configured, throng picks it after API keys and the Claude plan and before Ollama. `throng doctor` reports the Codex login and the model it would use. Calls are billed to your ChatGPT plan; the verdict reports `billed_to: "chatgpt-plan"` and their OpenAI list-price equivalent. throng also finds the CLI inside the Codex app on Windows; it looks inside a macOS Codex.app too (not yet tested on a Mac). See docs/models.md.
- `scripts/identity-check.mjs`, run in CI: the product sentence on every listing surface and on the first line of `throng --help`, no superseded identity on those surfaces, and no README link to a commit outside the branch's history.
- `bench/smoke/`: the Claude-plan lane fixtures (5 pilot repos, 10 acceptance repos with hidden checks) and `run_lane.py`, which runs `throng -p` on them and scores each run with the fixture's own tests. Results: `bench/results/lane-pilot-0.6.md`, `bench/results/lane-accept-0.6.md`.
- **The proof gate.** In `verified` mode (`throng -p`, and session turns in the terminal and in editors) on Python (pytest) and Rust (cargo test) repositories, a separate examiner model call writes 2 acceptance tests from the goal. It sees the goal, the code's signatures and the existing tests, never the worker's diff. A test is kept only if it fails on the untouched code by an assertion; import, collection, compile and fixture errors are discarded with their reason. After your checks pass, the kept tests must pass on the change, or the worker gets the failing output as one more fix round and the verdict is `not_verified` (exit 3). The verdict gains a `proof` gate entry, a `proof` field (examiner model, kept, discarded, candidate failures) and evidence `proof`. When no test is kept it says `proof: none kept` and stays on `existing_tests`. Flags: `--no-proof`, `--examiner provider/model`, `--keep-proof-tests`; config `[proof] enabled / examiner / tests / keep_tests`. The proof tests stay in the build slots, out of your working tree and diff. JavaScript, TypeScript and Go are not covered yet. See docs/DETAILS.md, "The proof gate".
- `throng ci --proof` (or `proof = true` in `.github/throng.toml`) runs the proof gate on the swarm's verified change. Off by default.

### Changed

- One product sentence everywhere: the README, `throng --help`, every crate description, the VS Code / Open VSX description and README, the Claude Code plugins and marketplace, and the desktop app's description.
- The README opens with a Claude-plan quick start (`throng -p "make the failing tests pass"` with its exit codes), the surfaces table and the False-Done Challenge.
- `throng --help` lists the core commands only, most used first, and its usage line says `throng` (not `throng.exe`) on Windows.
- **The Claude-plan lane works on every model.** The claude-code lane is now a text-protocol lane: the session and swarm agents give it the tool list and the call format in the prompt, and throng runs the calls in its sandbox. Claude Code itself still gets an empty tool allowlist (`--tools ""`), so it can run no tool of its own, including tools later Claude Code releases add. A `native_tools = true` setting no longer applies to the lane (it cannot carry native calls), and a swarm role on the lane gets the tool list even when another role's model uses native calls. Demonstrated on 10 frozen fixtures with hidden checks: 30 of 30 runs (default, `claude-code/sonnet`, `claude-code/haiku`) edited, verified, exited 0 and passed the hidden check; none exited 0 with a failing hidden check (`bench/results/lane-accept-0.6.md`).
- **On a Claude plan the default model is `claude-code/haiku`** (was `claude-code/sonnet`). On the 0.6 lane pilot haiku alone verified 5 of 5 fixes, the same as the haiku-then-sonnet ladder, for the lowest list-price equivalent (`bench/results/lane-pilot-0.6.md`). Pin `--model claude-code/sonnet` to use Sonnet.
- One default-model table for every surface (session, `-p`, the editors, ACP, `throng run`, `throng ci`, `throng doctor`). Provider default ids are current, priced rows of the llm-prices registry: openai `gpt-6.2-sol`, gemini `gemini-3.1-pro-preview` (gemini-2.5-pro is retired), openrouter `anthropic/claude-sonnet-5.5`, deepseek `deepseek-flash`, xai `grok-4.7`, mistral `mistral-large-4`, together `Qwen/Qwen3.7-Max`, fireworks `qwen3p8-max`.
- `throng run` without `--provider` picks the provider the way a bare `throng` does: an API key, then your Claude plan through Claude Code, then Ollama.
- Claude Code's model aliases (`sonnet`, `haiku`, `opus`, `fable`) get a 200,000-token context window (was 128,000), which decides when the session compacts.
- When no model is found, the fix points at Claude Code's native installer (`irm https://claude.ai/install.ps1 | iex` on Windows, `curl -fsSL https://claude.ai/install.sh | bash` elsewhere) and `throng doctor`, instead of npm. throng also finds `claude.exe` where the native Windows installer puts it.
- Claude-plan calls without a reported `total_cost_usd` are priced with 1-hour cache-write rates, the rate Claude Code's own reported costs reconcile with.

### Fixed

- The README and the Open VSX page no longer headline `throng change`, which is not in any release, or link its unmerged commit.
- Tool-call markup (`<tool>`, `<tool_call>`, `<function_calls>`, `<invoke>`, `<parameter>`, `<function=...>`, and tool results a model wrote before anything ran) no longer reaches the terminal, `-p --json` events, the final message, the `serve` bridge or ACP. One shared filter does it at the session; ACP uses the same one. Placeholders such as `<function_name>` stay.
- The desktop app and the VS Code chat said "Verified by your tests" for a README-only edit while the tests failed. They now render the turn's verdict: "Verified by your tests" only for `verified_change`. The VS Code notices use the same rule, and the terminal prints the verdict line at the end of every turn. ACP builds its turn outcome from the shared verdict and adds it to `_meta.throng.verdict`; when verified mode applies a change beside test failures that were there before, its line says the files were applied because the check found no new failure (not "as you chose"). The VS Code Review diff of a change no check ran on is tagged "not checked yet", not "tests fail".

### Breaking changes

- **Exit codes.** Outcomes that are not verified now exit 3: not verified, no change, and nothing checked. Scripts that treated exit 0 from `throng -p` as "nothing to do" must accept 3.
- **Experimental commands are hidden from `--help`.** They still run under the same names and flags; `throng help experimental` lists them.
- **economy and swarmnet are off in release builds.** Build with their cargo features to get `throng economy` and the swarm network.
- **`throng ci` run reporting is opt-in.** Runs are reported to the run history only when a run key is set.
- **`outcome.verified` follows the verdict.** In the `-p --json` result, the `session.turn` event and every front end, `outcome.verified` is `true` only when `verdict.outcome` is `verified_change`; `false` for any other outcome of a turn that changed files; `null` when nothing changed. Before, it was also `true` when the check only kept failures that were there before the change. ACP's `_meta.throng.outcome` is `verified` on the same rule.
- **Default models.** With no model pinned, Claude-plan sessions, `-p`, ACP, the editors and `throng ci`'s non-worker roles use `claude-code/haiku` (was sonnet); swarm planners and reviewers on claude-code use haiku (was opus); swarm OpenAI runs use `gpt-6.2-sol` (was gpt-4o-mini; sessions used gpt-5) and Ollama swarms `qwen3.5:9b` (was qwen3.8:27b). Swarm workers on claude-code keep the haiku-then-sonnet ladder.
- **`throng run` provider.** Without `--provider` it auto-detects instead of using Ollama. Pass `--provider ollama` to keep the old behavior.
- **Preset and provider default model ids** changed (see Changed). Configs that name a model are not affected.
- **The proof gate is on by default for `throng -p` and verified-mode session turns on Python and Rust repositories.** A change that passes your existing tests now exits 3 when it fails a kept examiner test, and each such turn makes one more model call (the examiner), which shows in the verdict's `cost` and counts against `--budget`. `--no-proof` or `[proof] enabled = false` restores the 0.5 behaviour. `throng ci` is unchanged unless you pass `--proof`.
- **The verdict's `gates` list can hold a `proof` entry** with the statuses `pass`, `fail`, `none_kept` and `not_run`, and `evidence` can be `proof`. Consumers that match the whole `gates` array must allow the new entry.
- **`--model codex` selects the Codex lane.** It used to be read as an OpenAI API model named `codex`. Bare model names such as `codex-mini-latest` still go to the OpenAI API. The first-run model menu now has four choices: the ChatGPT plan is 2, an API key moved to 3 and Ollama to 4.

## 0.5.20 (2026-12-18)

- Model setup now preserves vault settings on read errors and saves configuration atomically. Write-back skips missing vault roots.
- Use `throng vault set "<folder>"` to save the correct vault across updates. `throng vault status` flags inaccessible folders and shows PowerShell guidance on Windows.
- Platform VSIX packages bundle CLI 0.5.20. Update your standalone CLI for terminal commands and the universal extension.

## 0.5.15 (2026-12-16)

Be a throng of one. A listing release: the crate descriptions and the VS Code / Open VSX listing now say what owning a swarm makes you capable of. No change to the binary's behavior.

## 0.5.14 (2026-12-16)

Don't rent intelligence. Own the swarm. A listing release: no change to the binary's behavior.

- **New public identity** across the Open VSX listing, the README and the crate pages: title, description, the website as the homepage, the Machine Learning category, sharper search keywords (agentic coding, autonomous agents, swarm intelligence), and what throng has already done at the top of each page.
- **crates.io is current again.** Release tags now publish every workspace crate (throng, engine, harness, arena, swarmnet, economy, router); crates.io had stopped at 0.4.0.

## 0.5.13 (2026-12-16)

Router swarms now spend their model time on finished, tested code instead of on calls that were thrown away, and no build can be starved of workers.

Measured on a live router node (one RTX 4070 and 32 GB RAM shared with the desktop, a 35B local model with 2 parallel slots) over the 24 hours before this release: 4 subtasks accepted (0.17 an hour), 58 rejected, 47 lost to restarts. Most rejections were infrastructure, not the work: 13 sessions stopped because one model call failed, 12 were cut off by the old one-hour task limit, 20 were refused for a full worker.

- **A model call never ends a worker's session for an infrastructure reason.** A coding session on a router worker had a fixed 15-minute limit per model call and gave up after 5 failed tries. A shared local model often takes longer than that for one answer, so the session abandoned the call, asked again, and the model kept generating the abandoned answer in a slot nobody was waiting for, which slowed every other task. Worker sessions now wait as long as the model needs and retry transient failures (busy or sleeping model server, dropped link, 5xx) for as long as the task runs; the coordinator's gateway does the same instead of giving up after 4 retries and answering 502. Only a refusal or a bad request reaches the session. Outside router workers the 15-minute and 5-try defaults stay; `THRONG_MODEL_TIMEOUT_S` and `THRONG_MODEL_RETRIES` (0 = no limit) change them.
- **No step cap for router tasks.** A worker session no longer stops after 60 steps (or 2 fix rounds); it works until its change passes or it gives up.
- **No job is starved of workers.** Free worker slots used to go to the highest-priority, then oldest, job every time, so two jobs that kept retrying their own subtasks held every slot while other builds waited for hours. Now each job's next subtask ranks by how many tasks that job already has running (every job's first task before any job's second); priority, then age, decide among equals.
- **Dead tasks are found by liveness, never by time.** Workers already report the tasks they run in every heartbeat (every 15 s). A task its connected worker stops listing for 3 heartbeats in a row (its session process is gone) goes back to the queue at once; a task the worker lists keeps running for as long as it takes. Lost tasks are infrastructure: they are sent out again immediately, never count as an attempt, never fail a job, and do not mark the worker as one to avoid. The 3-strikes rule for lost integration checks is gone.
- **Progress evidence for every running task.** The coordinator records each task's model calls, output tokens, file edits, commands and checks (read from its session's requests), and the tokens generated since its last edit or check, which shows a session that burns inference without producing anything. `throng-router tasks` lists them; `throng-router metrics [HOURS]` (and `GET /api/metrics/HOURS`) reports productive output: accepted subtasks, lines changed in accepted diffs, tests passed, builds done, tokens, rejections by reason, per hour.
- **Later subtasks build on accepted ones.** A subtask's worker now applies the job's already-accepted subtasks first (in the order they were accepted) and is told so, so it extends finished work instead of redoing it, and its diff holds only its own change; the integration check applies the patches in that same order. Accepted work stays in the job record across restarts.
- **Building goes first on a shared model.** With the new `model_slots` option (UCI `model_slots`, the model server's parallel slots; 0, the default, is off) the coordinator's own research waits while worker sessions fill every model slot, and a research schedule skips its run while a build has subtasks waiting for workers. Planning a build never waits.

## 0.5.12 (2026-12-16)

A router restart no longer throws away work running on its workers.

- throng-router keeps subtasks that were running on workers when it stopped: after a restart they wait for their worker to reconnect and resume there (0.5.11 workers report what they still run), instead of being marked lost and started over. Records written by older versions are kept too.
- A worker's late result for a task the router assigned before a restart, or gave up after a lost link, is accepted for judging when it is signed by that worker, matches the task on record (task body hash where one was recorded), and the job is still running and the subtask not yet accepted. A result for an attempt that was already judged still changes nothing. When a late result is accepted while another attempt at the same subtask is running, that attempt is cancelled.

## 0.5.11 (2026-12-15)

Long-running work is no longer cut off by time limits or restarted from scratch when a worker's connection drops.

- **No time limits by default.** throng-router: `task_timeout_s` (how long one subtask attempt may run on a worker) now defaults to 0, no limit (was 1800 s); a new `model_timeout_s` (one model call through the coordinator, was a fixed 600 s) defaults to 0, no limit. Workers no longer cap a task at 6 hours and no longer give up on a model call after 15 minutes: many subtasks sharing one slow local model can wait as long as it takes. Economic Node: `executor.job_timeout_hours` defaults to 0, no limit (was 24). All three still accept a number of seconds (hours) where an owner wants one. Coordinators send "no limit" to workers as ten years, so older workers keep their own 6-hour cap.
- **Running subtasks resume after a reconnect.** When a worker's link drops, its tasks keep running there and wait for it (`reconnect_grace_s`, default 3600 s, 0 waits forever) instead of being marked lost and started over on another worker. A 0.5.11 worker reports the tasks it is still running when it reconnects: those resume, and any it no longer has (it restarted) go back to the queue at once. A result finished while the link was down is kept and delivered after reconnecting, and a model call cut by the drop is sent again once the link is back.
- OpenWrt: UCI options `task_timeout_s` (default 0), `model_timeout_s` (0) and `reconnect_grace_s` (3600). Values already set in `/etc/config/throng` are kept.

## 0.5.10 (2026-12-15)

The Economic Node now goes after the most competitive markets with the most buyers spending money right now, as the owner's ranking policy.

- **Market heat.** Every opportunity carries a demand score from measured evidence only: distinct buyers and USD volume paid on Base to the market's top 5 payees over the last 7 days (read from the chain, newest blocks first), momentum (the newer half of that window against the older half), the Bazaar's 30-day buyers and volume (recency weighted: resources not paid in the last 7 days count at a quarter) and the number of sellers paid in the last 7 days. More sellers never lowers the score: sellers with paying buyers are proof of a hot market.
- **Demand-first ranking** (`[discovery.ranking] mode = "demand"`, the default; weights configurable). Heat is the primary sort key, expected net the secondary one; `mode = "expected_net"` keeps the 0.5.9 order. Validation is still required before a strategy opens, and the node validates in heat order, so the hottest validated markets are built first. A validated market opens a strategy when it has measured demand, even when the old expected-net estimate (which divided by the seller count) was negative.
- **Rewards for hot markets.** Among strategies with comparable realized results (same sign of realized net in the ledger), the hotter market's jobs go out first, and the router gets a job priority (`priority` in the job spec; higher first claims planning and free worker slots; scheduled jobs stay at 0). When the ledger shows realized net > 0 and the scale gate passes, the budget grows x2 for the coldest open market up to x4 for the hottest (`scale_bonus`). Heat sizes rewards; the ledger stays the only measure of success and heat never counts as earnings.
- **Proposals that name a market but no payee can be validated.** Each discovery pass keeps the paid Bazaar resources in `market.json`; an x402 proposal without a checkable payee takes its incumbent from there (same host first, else its category and shared words) and is validated on-chain like any other.
- `throng economy opportunities` shows heat, buyers and volume over 7 and 30 days, momentum, sellers (paid in 7 days / all), validation and expected net; `status.json` has them under `opportunities_top[].heat`.

## 0.5.9 (2026-12-15)

The Economic Node can now pay for things with money it earned, without anyone funding it and without access to the owner's wallet.

- **Its own operations wallet, funded by its own income.** throng-router's gateway names the node's operations wallet as the payee on a configured share of its x402 payment requests (UCI `x402_ops_pay_to`, `x402_ops_share`; 0.2 is every fifth request) and accepts payments to either wallet. The node reads that wallet's income like the owner's and attributes it to the strategy whose route was paid; transfers between the two wallets are never income. Each tick, everything above `buffer_usd` (default $25) is swept to the owner's payout wallet, which must be one of the policy's payout destinations.
- **No gas needed.** Transfers, sweeps and payments are EIP-3009 authorizations signed on the node and settled by an x402 facilitator, which pays the gas: the wallet holds only USDC. The router's control API settles the node's own authorizations (`POST /api/x402/settle`, and `/api/x402/verify` to check one without settling).
- **Paying x402 APIs.** `builtin:usdc-base` pays an x402-priced API (the plan's `x402_url`, x402 versions 1 and 2) or sends USDC to an address (`to`), only after the policy gate cleared the `spend` against the spendable balance, and within the wallet's own caps (default $5 per transaction, $20 per day).
- `throng economy ops-wallet` shows the address, balance and every movement (transfers, sweeps, x402 payments); `--verify-signing` has the facilitator verify a signed authorization without settling it.

## 0.5.8 (2026-12-15, hotfix)

Fixes for jobs that failed because of the node's own infrastructure rather than their work.

- throng-router: a worker that turns a task away because it has no free slot (for example while it is still finishing tasks from before a coordinator restart) no longer uses up the subtask's attempts; the subtask waits 60 seconds and is sent again. The coordinator now also counts the slots a worker reports as busy, not only the tasks it sent itself, so it does not send work to a worker that is still busy. (0.5.7 failed such jobs within a second with "lost 5 times".)
- Economic Node: a retry after an infrastructure failure (a worker could not clone or write the workspace, "dubious ownership", permission denied, no free slot, a coordinator restart, a missing toolchain) no longer counts against the job's attempt budget (`executor.retry.max_attempts`); such retries have their own cap of 12. Jobs that already spent attempts on infrastructure failures get them back, because the count is now taken from the recorded failure reasons.
- Releases: the Linux musl archives also contain `throng-economy`, the Economic Node binary routers run.

## 0.5.7 (2026-12-15)

The Economic Node gets a full execution environment, a credential broker, a way to build the capabilities it is missing, and a queue for the few steps only a person can take. What it does with them is still its own choice; what it may never touch (the policy, the ledger, the logs, money limits, the stop) stays outside its reach.

**The toolbox** (`[executor.toolbox]`, installer `crates/economy/openwrt/toolbox/install.sh`). A Debian userland in podman containers on the router: Python 3 (pip, uv), Node.js (npm), Rust (cargo), git, C/C++ build tools, SQLite, PostgreSQL, Redis, headless Chromium with Playwright (Python and Node), OSV vulnerability scanner. Inside, the unprivileged user may install more at runtime (`sudo apt-get`, pip, npm, cargo), changing only that container. Every container runs in one fixed user namespace (container root is an unprivileged host id range), on its own network whose firewall zone reaches only the internet (private, loopback, link-local, CGNAT and the router's own addresses are refused, except the swarm port and the broker), with memory, CPU and process limits (swap allowed, so a build slows down instead of being killed; `CARGO_BUILD_JOBS` 2) and only the mounts it is given. The installer adds a swapfile (and zram when available).

- **Services in any language.** `[executor.runner] container = true` runs a strategy's verified `serve.sh` (and its `checks.sh`) in the toolbox, published only on `127.0.0.1:<port>` behind the gateway, so a service can be Python, Node, Rust or anything installable. The revision is mounted read-only; `/data` is the service's writable volume.
- **A toolbox worker.** `throng worker` runs in the toolbox as a second worker joined to the router (`throng-toolbox-worker`), reporting git, cargo, python3, node and gcc, with the strategy workspaces and the capability library mounted read-only.
- **A browser for research agents.** throng-router's research jobs get a `browse` tool (UCI `browser_url`, the toolbox's headless Chromium on `127.0.0.1:7791`) for pages that need JavaScript or interaction; targets pass the same SSRF rules as `fetch_url`, again inside the browser, and again at the container firewall. `throng-browse` is also a tool inside the toolbox.

**The capability library and development loop** (`[executor.library]`). A git repository on the node holds the tools, effector plugins, adapters and skills the node builds, each with a manifest (`capability.toml`: purpose, interface, entrypoint, tests, what it provides, dependencies pinned to exact versions with their licenses, lockfiles, sources). A new action, `develop_capability`, becomes a code job in the capability's own workspace, worked in the toolbox (research, build, install dependencies there) and accepted only when throng's engine verified it; the node then verifies it again in a fresh container (install from the lockfiles, the tests, a known-vulnerability scan, the license rules: anything unknown or in conflict with commercial use, such as AGPL, SSPL or non-commercial licenses, is refused) and only then promotes it as a new version (a commit and a tag; old versions stay). A job that fails with `missing_capability:effector:...` opens a `develop_capability` job for it on its own (deduplicated, capped per day). Every job goal lists the relevant capabilities with their pinned versions; workers see the library read-only. An active capability that provides `effector:<kind>[:<platform>]` performs that kind of outward action, only after the policy gate cleared the action. Each use is recorded with its job, strategy and outcome; `throng economy capabilities` shows uses, failure rate and the ledger net of the strategies that used each version, a version that fails clearly more often than the one before is rolled back automatically, and `capability-rollback` re-points by hand. Spending and payout instruments cannot be provided by a capability.

**The owner-actions queue.** When a step needs a person (a CAPTCHA, phone or ID verification, a signature, a payment card, an authorization reserved to the owner, such as a spending instrument), the node files one structured, deduplicated request instead of failing silently: `throng economy owner-actions`, closed by the owner with `owner-done` or `owner-decline`. Effectors and capabilities signal it with `needs_owner` in their output.

**The credential broker** (`throng economy broker serve`, root, procd `throng-broker`). The node's agents, workers and self-built tools use the owner's GitHub, Vercel and Gmail access without reading a secret: the broker makes the call with the secret injected (GitHub REST and GraphQL, git clone/fetch/push over smart HTTP, Vercel REST, Gmail send/search/read/labels) and keeps the node's own account credentials in a vault encrypted at rest. Clients authenticate with tokens of limited scope (Gmail sending only for the executor, after the policy gate); every call, allowed or refused, goes into a hash-chained log (`broker log`); the emergency stop refuses every call. Whatever the client asks, it refuses deleting or transferring repositories and projects it did not create, removing domains, DNS records under a subdomain, and deleting a default branch, and reverts a non-fast-forward push to a default branch at once; production deploys are logged with the previous production deployment so `POST /v1/vercel/rollback` is one call.

**New built-in effectors.** `builtin:gmail` (send_message by email from the Gmail mailbox through the broker, with the same rules as `builtin:email`: one recipient, the cleared identity, opt-outs, a one-click opt-out link); `builtin:browser-signup` (create_account: a headless browser follows the preparing agent's `plan` with the company's honest details, confirms the account from the verification email read through the broker, keeps the credentials in the broker vault, and stops with an owner request at a CAPTCHA, phone or ID check or a payment card); `builtin:usdc-base` (spend on Base from an operations wallet whose key is only on the node, within per-transaction and per-day caps and the spendable balance; off until the owner enables it). Outward router agents can attach a `plan` block of tool parameters; the gate still judges the action alone.

- Retries: a job whose subtasks failed because of the node's own infrastructure (a worker could not clone or write the workspace, "dubious ownership", permission denied, a missing toolchain, no eligible worker) is retried like a network failure instead of counting as rejected work. throng-router no longer counts a worker's "no free slot" refusal (a worker still busy when the coordinator restarts) as a rejected attempt; the subtask is sent again. The toolbox worker trusts the workspace repositories (`safe.directory`), which are owned by the host worker's user.
- Policy: a `"*"` platform rule applies to platforms not listed by name (a listed platform keeps its own rule, so one can still be refused by name).
- Limits: remote workers do not receive the capability library yet (the toolbox worker on the router mounts it); `builtin:browser-signup` needs a sign-up flow a browser can complete without a person; `builtin:usdc-base` is built and tested offline but has not sent a mainnet transaction.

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
