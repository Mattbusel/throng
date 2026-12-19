# Changelog

See the [CLI release notes](https://github.com/Mattbusel/throng/blob/main/CHANGELOG.md) for the engine history.

## 0.6.0 (2026-12-19)

- Every turn now ends with one verdict from the CLI: verified, not verified, unchecked or no change. Chat notices show it, and the extension says "Verified by your tests" only when the change passed them.
- With CLI 0.6.0, in verified mode, an independent examiner writes proof tests on Python and Rust repositories. When one is kept and passes, the verdict says `evidence: proof`; otherwise it rests on your existing tests. The chat starts in Ask mode, where no examiner runs: switch to Verified with Shift+Tab or the Ask / Verified / Plan buttons in the chat. See the [CLI release notes](https://github.com/Mattbusel/throng/blob/main/CHANGELOG.md).
- Platform VSIX packages bundle CLI 0.6.0. Update your standalone CLI for terminal commands and the universal extension.

## 0.5.20 (2026-12-18)

- Model setup now preserves vault settings on read errors and saves configuration atomically. Write-back skips missing vault roots.
- Use `throng vault set "<folder>"` to save the correct vault across updates. `throng vault status` flags inaccessible folders and shows PowerShell guidance on Windows.
- Platform VSIX packages bundle CLI 0.5.20. Update your standalone CLI for terminal commands and the universal extension.

## 0.5.19 (2026-12-18)

- Play the 47-second Rust demo directly in the Open VSX overview with native controls and optional English captions. The website link remains available for editors that hide embedded media.

## 0.5.18 (2026-12-18)

- Open the Rust benchmark film and reproduction steps from the listing. The new chat welcome screen uses the same artwork, bundled locally.
- Platform builds still bundle CLI v0.5.15. The cross-file benchmark uses a separate preview build.

## 0.5.17 (2026-12-18)

- Verify a saved PR report against the working tree without another provider request. Run **Throng: Verify Saved PR Report** with Git and Node 20+.
- Platform builds bundle CLI v0.5.15. The universal package can run the saved report check and demo without the Rust CLI.

## 0.5.16 (2026-12-18)

- Run a pull request review with Claude Code, Codex or both. Try the verification demo from the Command Palette.

## 0.5.15 (2026-12-16)

- Be a throng of one: new listing title, description and opening. Same binary behavior as 0.5.14.

## 0.5.14 (2026-12-16)

- Own the swarm: new listing title, description, homepage and keywords, and what throng has already done at the top of this page. Same binary behavior as 0.5.13.

## 0.5.13 (2026-12-16)

- Router swarms finish more work: a coding session no longer gives up when the shared model is slow or busy, no build waits for hours while other jobs hold every worker, a task whose worker lost it is sent out again at once, and later parts of a build start from the parts already accepted. `throng-router metrics` shows the output per hour.

## 0.5.12 (2026-12-16)

- Restarting a router coordinator no longer loses the work its workers were doing: running tasks carry on and their results are accepted when they arrive.

## 0.5.11 (2026-12-15)

- Router swarms no longer stop long tasks after a fixed time: work that waits on a slow, shared local model can now take as long as it needs. If a worker loses its connection for a while, the task it was running carries on and picks up where it was when the worker reconnects, instead of starting again from the beginning.

## 0.5.10 (2026-12-15)

- The Economic Node now ranks markets by how many buyers are paying in them right now and how much they spend, read from real payments, and builds for the busiest markets first. A crowded market no longer counts against an idea: many sellers with paying customers shows the demand is real. Ideas that name a market but not a seller to check can now be checked against real payments too. Earnings are still measured only by money actually received.

## 0.5.9 (2026-12-15)

- The Economic Node gets its own USDC wallet, funded by a share of the payments its services receive, with anything above a small buffer swept to the owner automatically. It can pay for x402-priced APIs and send USDC within strict per-payment and per-day limits, only from money it earned, and needs no ETH for gas.

## 0.5.8 (2026-12-15, hotfix)

- Router coordinators no longer fail a job when a busy worker turns its tasks away (for example right after the coordinator restarts); the tasks wait a minute and go to a worker with a free slot.
- The Economic Node no longer uses up a job's retries on problems with its own machines (a worker that could not reach the code, no free worker); only failures of the work itself count.

## 0.5.7 (2026-12-15)

- The Economic Node on a router gets a full toolbox in containers (Python, Node.js, Rust, databases, a headless browser) for its workers, its services and its tools, and can install more inside them; its services can be written in any of these languages.
- The node can build the tools it is missing, test them, check their dependencies for known vulnerabilities and license problems, keep them in a versioned library its workers share, measure how well each version works, and roll back a version that does worse.
- Steps only a person can take (a CAPTCHA, a phone or ID check, a signature, a payment card) go into an owner-actions queue instead of failing silently.
- A credential broker lets the node use GitHub, Vercel and Gmail without ever seeing the keys, refuses destructive changes it did not make itself, and logs every call; the emergency stop turns it off.
- Router research agents can open pages in a headless browser.

## 0.5.6 (2026-12-15)

- The Economic Node can send its cleared emails (Resend, plain text, with a one-click opt-out link), list its x402 services (price on its gateway routes, x402scan registration signed by a key that holds no funds) and set prices, each only after the policy gate cleared that exact action.
- throng-router's service gateway can require x402 payment (USDC) at each route's price before it forwards a request, settles only calls that succeeded, and records each settlement so the node counts that income for the strategy that earned it.
- The Economic Node can run a strategy's verified service behind its gateway route as its own unprivileged user with memory and CPU limits, restarted on a crash.
- Jobs that fail for transient reasons (network down, DNS, a model server waking up, rate limits) are retried with backoff, on the router and in the Economic Node; refusals and verification failures are not.

## 0.5.5 (2026-12-15)

- The Economic Node (`throng economy`) now runs the jobs its policy allows on a throng router and records each job's outcome; outward actions happen only through tools you configure, after a second policy check at the moment of execution.
- The Economic Node counts as its own only what its strategies earned and spent after its start date; money the company already had is shown for context and never spendable.
- Router coordinators can plan with any OpenAI-compatible local model server, and OpenWrt upgrades keep custom model API addresses.

## 0.5.4 (2026-12-15)

- Fixed vault searches made only of common words or punctuation ("to do", "- [ ]") returning nothing; they now match as a phrase.
- `throng vault status` shows where each vault path comes from and which config file to edit to replace a vault.

## 0.5.3 (2026-12-14)

- Throng now runs as a swarm coordinator on OpenWrt Wi-Fi routers (`throng-router`, aarch64, armv7, mipsel and x86_64): the router plans jobs, schedules them, sends them to your PCs and servers running `throng worker`, and accepts only engine-verified, signed results. Links are encrypted and authenticated and work across NAT. See docs/openwrt.md.
- Added the Economic Node (`throng economy`): an always-on node scored only by money actually earned, with a tamper-evident ledger, hard spending and outreach limits and an emergency stop. See docs/economy.md.
- The binary inside this extension includes `throng worker` and `throng remote` for joining a router coordinator.

## 0.5.2 (2026-12-14)

- Brought this changelog up to date with every release since 0.2.0. Same throng binary behaviour as 0.5.1.

## 0.5.1 (2026-12-14)

- Fixed the Claude plan (`claude-code`) provider printing tool calls as text instead of running them. The lead now runs them like any other tool call.
- Made the verified cost ladder the default: with no model pinned, Claude plan runs start each task on haiku and move to sonnet only when throng's check rejects haiku's change.
- Showed each run's false "done" count: how many workers handed in a change as done that throng's check then rejected.
- Turned on the mutation gate by default for Rust repositories: a change is verified only if its tests catch small bugs planted in the changed lines.
- Added `throng badge`, a "verified by throng: N/N tests" badge for a repository.
- Fixed `throng check` on binary-only crates with a path-dependency library, `node_modules` in Node checks, vitest's colored summary and bare `tests/test_*.py` projects.
- Fixed Windows jobs under a data folder outside the user profile, and the 8 GB memory cap Rust workers hit while building.

## 0.5.0 (2026-12-14)

- Started with no setup: throng finds a model by itself (an API key, then your Claude plan through a signed-in Claude Code, then a running Ollama), and asks once on first run if nothing is found.
- Added `throng doctor`: what is installed, which model throng will use and why, and the fix for each gap.
- Added `throng objective`, `throng decide`, `throng gate`, `throng eval`, `throng discover` and `throng scout`.
- Contained the scripts model sessions write and run during `throng eval` and `throng run`.

## 0.4.0 (2026-12-11)

- Added `throng evolve`: verified evolutionary search for any problem you can score.
- Used Claude on your Claude Code subscription for every model call, with no API key.
- Added `throng models`: new models from any lab are tested before throng routes work to them.
- Connected Obsidian vaults: throng reads your notes, measures which ones help, and writes what it learns back.
- Ran every agent command, check and build inside an OS sandbox (Landlock on Linux, Seatbelt on macOS, integrity labels on Windows); repos can only tighten it.
- Fixed a result branch undoing work committed while a run was going, and a corrupted cache entry faking a pass.

## 0.3.0 (2026-12-10)

- Added the `solve` pattern: a failing reproduction test plus candidate fixes, every fix run against every test, the best one wins.
- Added the mutation gate (`mutation_gate` in `.throng/config.toml`).
- Shared one cached prompt prefix across a swarm, so a swarm costs close to one agent on input tokens.
- Added `route = "auto"` (cheapest model that has passed this kind of task first), `--batch` at half price, and the Claude Code plugin.

## 0.2.1 (2026-12-10)

- Fixed checks in Rust workspaces with more than one library crate, and kept localhost reachable in offline mode.

## 0.2.0

- Made the sidebar a chat with the lead agent: streamed answers, tool rows that expand, per-edit diffs, and one change set per turn with the engine's verdict, Apply and Discard.
- Added apply modes (ask, verified, plan) on Shift+Tab, the lead's todo list, its questions as buttons, `@file` mentions, slash commands, Esc to interrupt, a context meter and the chat's spend.
- Showed swarms the lead starts inside the chat with a live field; Field, Graph, Timeline and Changes open from the message.
- Opened a chat's unapplied edits in the native diff editor, with Apply and Discard in the editor title.
- Showed the chat's mode, context used and spend in the status bar.
- Added commands: New chat, Resume a chat, Open the chat (Ctrl+Alt+C), Switch apply mode, Interrupt the lead, Watch a demo chat.
- Kept the swarm views in the panel (Open swarm views).
- Shipped one VSIX per platform with the throng binary inside, plus a universal one.
- Added the swarm panel: Swarm Field, live stream, task graph, changes, timeline, resources, cost, agent performance, knowledge.
- Added commands: Start swarm, Make it better, Verify workspace, Apply verified change, Show diff, Stop, Open swarm panel, Set API key, Watch a demo swarm.
- Opened proposed changes in the native diff editor with Apply and Discard.
- Stored API keys in VS Code secret storage; throng gets them only through its environment.
- Showed swarm state, agents working and spend in the status bar.
- Followed the editor's light, dark and high contrast themes.
- Ran `throng serve` per window on a free port with a random token; it exits when VS Code does.
