# Throng · 21,534 edits across 1,567 files

[![Watch the 47-second Throng demo on the Rust compiler source tree](https://throng.tensorust.com/swarm/halo.jpg)](https://throng.tensorust.com/#watch)

**[▶ Watch the demo · 0:47](https://throng.tensorust.com/#watch)** · [Reproduce the run](https://github.com/Mattbusel/throng/tree/e9fefe6d4afebddc5bd15e58733e67d122e14b00/bench/change) · [Swarm gallery](https://throng.tensorust.com/#gallery)

Throng changed 16 names across the Rust 1.90.0 source tree in **152.4 ms** at the median. All four workflows produced the same patch. Throng led the 16-name batch, ripgrep with sed led at four, and fastmod led at one.

The timing covers local whole-word search and writes on a warm Linux checkout. [Build the preview CLI](https://github.com/Mattbusel/throng/tree/e9fefe6d4afebddc5bd15e58733e67d122e14b00/bench/change) for `throng change`. The extension ships the stable CLI for agent workflows and PR review.

## Multi-agent code review for Claude Code and Codex


**Your agents write the patch. Throng checks it before you merge.**

Run two independent reviews and your test command in parallel against the same committed change. Get one JSON report with the commit SHA, findings grouped by added line, and a verdict you can use in CI.

[![Open VSX downloads](https://img.shields.io/open-vsx/dt/tensorust/throng?label=Open%20VSX&color=4ee0a0)](https://open-vsx.org/extension/tensorust/throng) [![CLI release](https://img.shields.io/badge/CLI-releases-8fb4ff)](https://github.com/Mattbusel/throng/releases/latest) [![License: MIT](https://img.shields.io/badge/license-MIT-ebe9e4)](LICENSE)

[Restore a vault](docs/vault.md#restore-a-vault-after-an-update) · [Review a pull request](docs/pr-review.md) · [Download for VS Code](https://github.com/Mattbusel/throng/releases/tag/v0.5.20) · [Install from Open VSX](https://open-vsx.org/extension/tensorust/throng) · [Automate verification](examples/pr-verification.yml)

## Review directly in Claude Code or Codex

[Install the review plugin](plugins/throng-review) to run the demo, verify a branch or check a saved JSON report offline. It catches stale commits, inconsistent finding counts and a passing verdict contradicted by the test record. No provider account is needed for the offline check.

[Use pre-commit, prek or reviewdog](integrations/reviewdog) to catch a stale review after a rebase and annotate changed lines offline. A failing test blocks even when neither reviewer flags a line.

## Try it in your editor

Install **Throng 0.5.20** from [Open VSX](https://open-vsx.org/extension/tensorust/throng) or use **Extensions → Install from VSIX** with a [verified platform package](https://github.com/Mattbusel/throng/releases/tag/v0.5.20). Open a trusted Git repository with Node 20+ on PATH. Run **Throng: Run PR Verification Demo** in the Command Palette. No provider sign-in is needed for the demo.

For your own branch, sign in to Claude Code or Codex, commit your changes, then run **Throng: Review Pull Request**. Pick the base branch and reviewers. The selected providers receive your diff.

## Watch a passing review fail a real test

With Git and Node 20+ installed, run this from a clone of Throng.

```sh
node review.mjs --demo
```

| Patch | Both fixture reviewers | Test at n = 10 | Result |
| --- | --- | --- | --- |
| `n < 10` | No findings | Fails | **BLOCK** |
| `n <= 10` | No findings | Passes | **PASS** |

The demo creates two temporary Git revisions and runs a real assertion. The reviewers are simulated. No API keys or model calls. [Inspect the Linux, Windows and macOS runs](https://github.com/Mattbusel/throng/actions/workflows/review-proof.yml) or [read the test cases](review.test.mjs).

## Review the branch you just built

From a trusted, clean feature branch with both CLIs signed in, point to the script in your Throng clone. Substitute your test executable after `--`.

```sh
node ../throng/review.mjs --base origin/main -- cargo test
```

Use `--agent claude` or `--agent codex` before `--` to run both specialist reviews with one CLI. The committed diff goes to your chosen providers. Review charges may apply. Missing reviewers, malformed output and a changed working tree prevent a pass.

## Choose your workflow

| Goal | Start here |
| --- | --- |
| Review generated code before push | [Run the local review](docs/pr-review.md) |
| Require a successful check on every PR | [GitHub Actions example](examples/pr-verification.yml) |
| Split a fix across parallel coding agents | [Install Throng](#install) and run `throng run` |
| Explore research, local models and self-improvement | [Experiments and benchmarks](docs/benchmarks.md) |

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex
```

Or `brew install mattbusel/tap/throng`, `scoop bucket add mattbusel https://github.com/Mattbusel/scoop-bucket && scoop install throng`, or `cargo install throng --locked --no-default-features`.

Cursor, Windsurf, VSCodium: install **throng** from [Open VSX](https://open-vsx.org/extension/tensorust/throng). VS Code: download the `.vsix` for your platform from the [editor release](https://github.com/Mattbusel/throng/releases/tag/v0.5.20) and run `code --install-extension <file>.vsix`.

Claude Code: `/plugin install throng --marketplace Mattbusel/throng` adds `/verify`, `/swarm`, `/improve` and the throng tools (needs the throng binary above).

GitHub: add [throng agent swarm](https://github.com/marketplace/actions/throng-agent-swarm) to a workflow, or install the [throng-agent](https://github.com/apps/throng-agent) app. From 0.6.0, `throng ci` sends a run summary to throng cloud only when you set a run key, and never sends your GitHub token there ([what is sent](docs/DETAILS.md#run-history-from-throng-ci-opt-in)).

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
- [Compare PR review workflows for Claude Code, Codex, Copilot and Bugbot](docs/compare.md)
- [Benchmarks](docs/benchmarks.md)
- [False-Done Challenge](bench/challenge/README.md)
- [VS Code extension](editors/vscode)
- [GitHub Action](https://github.com/Mattbusel/throng-action)
- [Pricing and the GitHub App](https://throng.tensorust.com)

MIT. Built by [Tensorust](https://tensorust.com).
