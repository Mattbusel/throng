# throng

**Be a throng of one.**

AI gave everyone a genius. throng gives one person an organization: your own research lab, engineering department and venture studio, running on models you choose and hardware you own. Agent swarms that research, build, verify and improve themselves. Don't rent intelligence. Own the swarm.

[![Open VSX downloads](https://img.shields.io/open-vsx/dt/tensorust/throng?label=Open%20VSX&color=4ee0a0)](https://open-vsx.org/extension/tensorust/throng) [![Release](https://img.shields.io/github/v/release/Mattbusel/throng?color=8fb4ff)](https://github.com/Mattbusel/throng/releases/latest) [![License: MIT](https://img.shields.io/badge/license-MIT-ebe9e4)](LICENSE)

**Week one.** In the seven days after its first commit, one person and a throng matched 99.995% of DeepMind's AlphaEvolve result for $1.12, ran an AI-safety study, started choosing their own upgrades from paired evidence, and launched 231 autonomous projects in 27 hours, among them a NASA science proposal, an OS port passing 194 of 194 tests and a deforestation checker that matched Global Forest Watch on 20 of 20 plots. [The full story](https://throng.tensorust.com/#week-one) · [every benchmark, including the ones we lose](docs/benchmarks.md)

**The False-Done Challenge.** Your agent said done. Did the hidden tests agree? Put any model or harness on the public board, rescored by an independent verifier: [enter here](bench/challenge/README.md) · [live board](https://throng.tensorust.com/challenge)

**What comes next** is direction, not a feature list: biologists running a hundred analyses overnight on their own GPU, founders testing ten businesses a week, towns getting the engineering departments they could never hire. The first throngs are forming now. Show the world what yours did: **#throngofone**

- Talk to it in your terminal. It reads, edits, runs your build and tests, and hands back a change only when they pass.
- Split hard work across parallel agents. One shared engine runs every build and test, so 5 agents finished in 171 s where 5 plain worktrees took 1,037 s.
- Use your own keys or local models: Anthropic, OpenAI, Gemini, OpenRouter, DeepSeek, Groq, Mistral, xAI, Ollama, LM Studio. No token markup.
- Run it in the terminal, the desktop app, VS Code, a GitHub Action, or over MCP.
- One Rust binary for Windows, macOS and Linux.

## The asymmetry

For all of history, the capacity to research, build and verify at scale belonged to whoever could hire. A throng moves that capacity from payroll to possession: one person directs parallel engineering that used to take a team, and nothing comes back until a test proves it. Extend the line and the unit of production may shift from the organization to the individual who runs one. Whoever runs a throng first is playing a different game from whoever doesn't.

## vs the others

| | throng | Claude Code | Codex | Copilot | Cursor | Cline |
| --- | --- | --- | --- | --- | --- | --- |
| Only hands back changes your tests passed | Yes | No | No | No | No | No |
| Parallel agents on one shared build engine | Yes | No | No | No | No | No |
| Any model, local models, no markup | Yes | No | Partly | No | No | Yes |
| Open source | MIT | No | Yes | No | No | Yes |
| Paid plan | $15/mo, optional | $20 to $200 | $8 to $500 | $10 to $100 + credits | up to $200 | none |

Full comparison with sources: [docs/compare.md](docs/compare.md).

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex
```

Or `brew install mattbusel/tap/throng`, `scoop bucket add mattbusel https://github.com/Mattbusel/scoop-bucket && scoop install throng`, or `cargo install throng --locked --no-default-features`.

Cursor, Windsurf, VSCodium: install **throng** from [Open VSX](https://open-vsx.org/extension/tensorust/throng). VS Code: download the `.vsix` for your platform from the [latest release](https://github.com/Mattbusel/throng/releases/latest) and run `code --install-extension <file>.vsix`.

Claude Code: `/plugin install throng --marketplace Mattbusel/throng` adds `/verify`, `/swarm`, `/improve` and the throng tools (needs the throng binary above).

GitHub: add [throng agent swarm](https://github.com/marketplace/actions/throng-agent-swarm) to a workflow, or install the [throng-agent](https://github.com/apps/throng-agent) app.

## Use

```sh
cd your-repo
export ANTHROPIC_API_KEY=...   # or any provider key, or run Ollama
throng
> the date parser drops the last field, fix it
```

In scripts and CI:

```sh
throng -p "make the failing tests pass" --json   # exit 0 verified, 3 not verified
```

## Links

- [Details: the engine, swarm patterns, safety](docs/DETAILS.md)
- [Benchmarks](docs/benchmarks.md)
- [False-Done Challenge](bench/challenge/README.md)
- [VS Code extension](editors/vscode)
- [GitHub Action](https://github.com/Mattbusel/throng-action)
- [Pricing and the GitHub App](https://throng.tensorust.com)

MIT. Built by [Tensorust](https://tensorust.com).
