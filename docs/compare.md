# throng vs Claude Code, Codex, Copilot, Cursor, Cline and Kilo

Checked Dec 10 2026. Prices and features from each vendor's own page; install counts from the VS Code Marketplace and Open VSX APIs. Sources at the bottom. If something here is out of date, open an issue and we fix it the same day.

## The short version

- Every tool here can run your tests. None of them refuses to hand you a change until your tests pass. throng does.
- Parallel agents elsewhere mean parallel cold builds. throng runs every agent's build and test through one shared engine: 5 agents finished in 171 s where 5 plain git worktrees took 1,037 s and failed 2 of 4 rounds on memory.
- Use any model, or a local one, at the provider's price. No credits, no markup, no lock-in.
- Open source (MIT), one Rust binary, Windows, macOS and Linux.

## Side by side

| | throng | Claude Code | OpenAI Codex | GitHub Copilot | Cursor | Cline | Kilo Code |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Hands back a change only after your build and tests pass | Yes, by default | No | No | No | No | No | No |
| Parallel agents | Yes: fan-out, map, pipeline, improve, target | Subagents | Cloud tasks | Cloud coding agent | Background agents | No | Orchestrator, cloud agents |
| Shared build and test engine across agents (cache, coalescing) | Yes | No | No | No | No | No | No |
| Models | 17 providers, any OpenAI-compatible endpoint | Claude | OpenAI, custom providers via config | Copilot models | Credits for third-party models | Any (BYOK) | Any (BYOK) |
| Local models (Ollama, LM Studio) | Yes | No | Via config | No | No | Yes | Yes |
| Token markup | None | Bundled in plan | Bundled in plan | Credits ($0.01 each) | Prepaid credits | None | None (5% fee on gateway credits) |
| Terminal | Yes | Yes | Yes | Yes (CLI) | No | CLI | CLI |
| VS Code (and Cursor, Windsurf via VSIX) | Yes | Yes | Yes | Yes | Own editor | Yes | Yes |
| Open source | MIT | No | Apache-2.0 | No | No | Apache-2.0 | MIT |
| Written in | Rust | TypeScript | Rust | n/a | n/a | TypeScript | TypeScript |
| Paid plan | Free; Pro $15/mo; Team $29/seat | $20 to $200/mo | $8 to $500/mo | $10 to $100/mo plus credits | up to $200/mo | Free (pay your provider) | Free; Teams $15/user |

"Hands back only after tests pass" means the tool will not present the change as done while the check is red. Other tools can be told to run tests; the agent still decides when it is done, and the most-reacted complaint about AI coding agents is that they say "done" on broken code (anthropics/claude-code issue #42796, 3,286 reactions).

## Only in throng

- A GitHub App and Action: comment `/throng` on an issue and get a pull request only if your build and tests pass, running in your own Actions minutes.
- Claude Code workers: run a verified swarm of `claude -p` agents on your own Claude plan.
- A desktop app and VS Code panel that show every agent live: the swarm field, task graph, timeline, diffs, cost per agent.
- An MCP server, so Claude Code or any MCP client can hand work to a throng swarm and get back a verified patch.
- Lessons that are measured: throng withholds each learned lesson from some agents and keeps it only if it raises the success rate.

## What throng does not have yet

- Its own model. With Claude you get Claude plus a verification gate and a swarm; with a small local model you get that model's skill.
- A JetBrains plugin, hosted cloud runs (Codex Cloud, Devin, Jules style) and SSO.
- Published SWE-bench numbers. The run is in progress; results and every trajectory will be in [benchmarks.md](benchmarks.md).

## Sources (fetched Dec 10 2026)

- Claude Code plans: https://claude.com/pricing ; issue #42796: https://github.com/anthropics/claude-code/issues/42796
- Codex plans: https://chatgpt.com/pricing ; repo: https://github.com/openai/codex
- Copilot plans and credits: https://github.com/features/copilot/plans
- Cursor (SpaceXAI) plans: Grok docs pricing page; acquisition: https://www.engadget.com/2237655/spacex-officially-acquired-ai-coding-startup-cursor/
- Cline: https://cline.bot/pricing ; Kilo Code: https://kilo.ai/pricing
- throng engine measurement: [DETAILS.md](DETAILS.md#measured) and `docs/bench/`
