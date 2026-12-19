# throng

**throng is the open-source coding agent that proves a change before it says done.**

Be a throng of one.

[![Open VSX downloads](https://img.shields.io/open-vsx/dt/tensorust/throng?label=Open%20VSX&color=4ee0a0)](https://open-vsx.org/extension/tensorust/throng) [![CLI release](https://img.shields.io/badge/CLI-releases-8fb4ff)](https://github.com/Mattbusel/throng/releases/latest) [![License: MIT](https://img.shields.io/badge/license-MIT-ebe9e4)](LICENSE)

## Quick start with your Claude plan

Sign in to [Claude Code](https://code.claude.com/docs/en/setup) once. throng uses that sign-in, so you need no API key. Install throng:

```sh
curl -fsSL https://raw.githubusercontent.com/Mattbusel/throng/main/install.sh | sh
```

```powershell
irm https://raw.githubusercontent.com/Mattbusel/throng/main/install.ps1 | iex
```

Then, in a repository with tests:

```sh
throng doctor                              # which model throng will use, and the fix for any gap
throng -p "make the failing tests pass"
```

throng edits the code, runs your tests through its engine, and says done (exit 0) only for a change they pass. When your repository has no test command throng can run, it re-runs your agent's own test commands instead and says so ("verified by replaying your agent's test run"). When the change is not verified, throng still writes its best attempt to your files, like other coding agents leave their edits, and the verdict says `applied: yes (not verified)` and why. It never writes an empty change or one that makes a test fail that passes without it. `--apply verified` (or `[session] apply = "verified"`) writes only verified changes. The exit code tells your script or CI what happened:

| Exit | Meaning |
| --- | --- |
| 0 | Verified: the change passed your tests (or your agent's test run, replayed) and was applied |
| 3 | Not verified, no change, or nothing was checked. The verdict's `applied` says whether the best attempt is in your files (the default) or pending (`--apply verified`, or no attempt to write); a pending change can still be applied with `throng --resume <id>`, then `/apply` |
| 1 | Error |
| 2 | Usage error |

Add `--json` for one event per line and a final result line. Run `throng` with no arguments for an interactive session. No Claude plan? `throng doctor` also finds Codex signed in on your ChatGPT plan (Experimental, see [docs/models.md](docs/models.md)), `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GEMINI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY` or a running Ollama.

## Where it runs

| Surface | How |
| --- | --- |
| Terminal | `throng` for a session, `throng -p "<goal>"` for scripts and CI |
| VS Code, Cursor, Windsurf, VSCodium | [Open VSX](https://open-vsx.org/extension/tensorust/throng), or a VSIX from the [release](https://github.com/Mattbusel/throng/releases/tag/v0.6.0) with `code --install-extension <file>.vsix` |
| Zed and JetBrains | ACP agent: `throng acp` (Experimental, new in 0.6.0) |
| Claude Code and Codex | Stop hooks that send the agent back when your tests fail, up to 3 times per session (new in 0.6.0; Claude Code: Demonstrated in one session, Codex: Experimental; [details](docs/hooks.md)). The Claude Code plugin adds `/verify`, `/swarm` and the throng tools: `/plugin install throng --marketplace Mattbusel/throng` |
| GitHub | The [throng Action](https://github.com/marketplace/actions/throng-agent-swarm) and the [throng-agent App](https://github.com/apps/throng-agent) |
| Pull request verification | `review.mjs`: parallel Claude Code and Codex reviews plus your test command, one verdict per commit ([how](docs/pr-review.md)) |

## The False-Done Challenge

An agent that says "done" while your tests disagree costs you a review and a revert. The [False-Done Challenge](bench/challenge/README.md) is a public board where an independent verifier rescores every entry, ours included. We publish the runs we lose.

## Install

The one-line installers above and the [GitHub release](https://github.com/Mattbusel/throng/releases/latest) always carry the latest version. Homebrew (`brew install mattbusel/tap/throng`), Scoop (`scoop bucket add mattbusel https://github.com/Mattbusel/scoop-bucket && scoop install throng`) and crates.io (`cargo install throng --locked --no-default-features`) can lag behind it; `throng --version` shows what you have.

Cursor, Windsurf, VSCodium: install **throng** from [Open VSX](https://open-vsx.org/extension/tensorust/throng). VS Code: download the `.vsix` for your platform from the [editor release](https://github.com/Mattbusel/throng/releases/tag/v0.6.0) and run `code --install-extension <file>.vsix`.

Claude Code: `/plugin install throng --marketplace Mattbusel/throng` adds `/verify`, `/swarm`, `/improve` and the throng tools (needs the throng binary above).

GitHub: add [throng agent swarm](https://github.com/marketplace/actions/throng-agent-swarm) to a workflow, or install the [throng-agent](https://github.com/apps/throng-agent) app. From 0.6.0, `throng ci` sends a run summary to throng cloud only when you set a run key, and never sends your GitHub token there ([what is sent, and older versions](docs/DETAILS.md#run-history-from-throng-ci-opt-in)).

## Use

```sh
cd your-repo
throng
> the date parser drops the last field, fix it
```

In scripts and CI:

```sh
throng -p "make the failing tests pass" --json   # exit 0 verified, 3 not verified, 1 error, 2 usage
```

`throng --help` lists the core commands. `throng help experimental` lists the rest, including the research commands in [docs/research.md](docs/research.md).

## Pull request verification

**Your agents write the patch. throng checks it before you merge.** Run two independent reviews and your test command in parallel against the same committed change. Get one JSON report with the commit SHA, findings grouped by added line, and a verdict you can use in CI.

With Git and Node 20+ installed, run the demo from a clone of throng:

```sh
node review.mjs --demo
```

| Patch | Both fixture reviewers | Test at n = 10 | Result |
| --- | --- | --- | --- |
| `n < 10` | No findings | Fails | **BLOCK** |
| `n <= 10` | No findings | Passes | **PASS** |

The demo creates two temporary Git revisions and runs a real assertion. The reviewers are simulated. No API keys or model calls. [Inspect the Linux, Windows and macOS runs](https://github.com/Mattbusel/throng/actions/workflows/review-proof.yml) or [read the test cases](review.test.mjs).

To review the branch you just built, from a trusted, clean feature branch with both CLIs signed in, point to the script in your throng clone and put your test command after `--`:

```sh
node ../throng/review.mjs --base origin/main -- cargo test
```

Use `--agent claude` or `--agent codex` before `--` to run both specialist reviews with one CLI. The committed diff goes to your chosen providers. Review charges may apply. Missing reviewers, malformed output and a changed working tree prevent a pass.

In your editor, run **Throng: Run PR Verification Demo**, then **Throng: Review Pull Request** on your own branch. In Claude Code or Codex, [install the review plugin](plugins/throng-review) to verify a branch or check a saved JSON report offline. [Use pre-commit, prek or reviewdog](integrations/reviewdog) to catch a stale review after a rebase. [Require a passing check on every PR](examples/pr-verification.yml) with GitHub Actions.

## Links

- [Details: the engine, swarm patterns, safety](docs/DETAILS.md)
- [Benchmarks](docs/benchmarks.md) and the [False-Done Challenge](bench/challenge/README.md)
- [Research and experiments (Experimental)](docs/research.md)
- [Compare PR review workflows for Claude Code, Codex, Copilot and Bugbot](docs/compare.md)
- [Restore a vault after an update](docs/vault.md#restore-a-vault-after-an-update)
- [VS Code extension](editors/vscode)
- [GitHub Action](https://github.com/Mattbusel/throng-action)
- [Pricing and the GitHub App](https://throng.tensorust.com)

MIT. Built by [Tensorust](https://tensorust.com).
