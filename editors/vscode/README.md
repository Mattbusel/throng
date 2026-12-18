# Throng · 21,534 edits across 1,567 files

<video controls playsinline preload="metadata" width="100%" crossorigin="anonymous" poster="https://throng.tensorust.com/swarm/halo.jpg" src="https://throng.tensorust.com/swarm/throng.mp4" aria-label="Throng edits the Rust compiler source tree in parallel">
  <track kind="captions" srclang="en" label="English" src="https://throng.tensorust.com/swarm/throng.vtt">
  <a href="https://throng.tensorust.com/swarm/throng.mp4">Watch the 47-second Rust demo</a>
</video>

**[Watch on the website · 0:47](https://throng.tensorust.com/#watch)** · [Reproduce the run](https://github.com/Mattbusel/throng/tree/e9fefe6d4afebddc5bd15e58733e67d122e14b00/bench/change) · [Swarm gallery](https://throng.tensorust.com/#gallery)

Throng changed 16 names across the Rust 1.90.0 source tree in **152.4 ms** at the median. All four workflows produced the same patch. Throng led the 16-name batch, ripgrep with sed led at four, and fastmod led at one.

The timing covers local whole-word search and writes on a warm Linux checkout. [Build the preview CLI](https://github.com/Mattbusel/throng/tree/e9fefe6d4afebddc5bd15e58733e67d122e14b00/bench/change) for `throng change`. The extension ships the stable CLI for agent workflows and PR review.

## Multi-agent code review for Claude Code and Codex


Check a pull request before you merge. Two reviewers inspect the same Git diff while Throng runs your repository checks. See each reviewer's reasoning alongside the test result, grouped by changed line.

## Try it in the Command Palette

Open a trusted local repo with Git and Node 20+ on PATH. Run **Throng: Run PR Verification Demo**. Two simulated reviewers miss the same boundary bug. A real test catches it.

| Change | Input | Expected | Gate |
| --- | --- | --- | --- |
| `n < 10` | 10 | true | BLOCK |
| `n <= 10` | 10 | true | PASS |

## Recheck a passing report after a push

Run **Throng: Verify Saved PR Report**. Choose the JSON from a trusted Throng review outside the working tree, then confirm the base branch. The checker compares the commit, merge base, changed lines, reviewer counts and test result with the saved verdict. It makes no model calls, runs no repository tests and only prints an aggregate result.

- **PASS** means the evidence is consistent with the clean checkout.
- **BLOCK** means the recorded test failed or a reviewer found a P1.
- **INCOMPLETE** means evidence is missing, inconsistent or stale.

Use reports from a trusted source. This check cannot authenticate who made a file. [Get the Claude Code and Codex plugin or the standalone scripts](https://throng.tensorust.com/review-plugin).

## Review your branch

1. Sign in to Claude Code, Codex CLI or both. Commit your changes, fetch your base branch and start with a clean working tree.
2. Choose **Throng: Review Pull Request** or the pull request icon in the Throng sidebar. Select your reviewers and base ref.
3. Confirm sending the diff to the selected providers and running repository tests. Inspect the JSON report in the task terminal. A P1 or failing check blocks the change. P2 findings remain visible. An incomplete run never passes.

The review uses your installed CLIs and their billing. Platform builds bundle Throng. Universal builds require the [CLI](https://throng.tensorust.com/install) on PATH or in `throng.path`. [CI setup and limits](https://github.com/Mattbusel/throng/blob/main/docs/pr-review.md)

## Fix a finding with parallel coding agents

1. Install this extension. The platform builds include the throng binary.
2. Open a folder. Click the throng icon in the Activity Bar.

No model yet? Run **throng: Watch a demo chat**. It replays a recorded chat: the checks, diffs and swarm are real, the model's words are scripted.

## Example

Open a repo with failing tests. Type `The tests fail. Fix the bugs in src/ without touching the tests.` The lead runs the tests, edits, runs them again and shows the diff marked "Verified by your tests". Click Apply.

![The sidebar chat with a verified change set](https://raw.githubusercontent.com/Mattbusel/throng/main/docs/shots/vscode/sidebar-chat-dark.png)

## Links

- Website: https://throng.tensorust.com
- Source and issues: https://github.com/Mattbusel/throng
- Swarm views (Field, Graph, Timeline, Changes): **throng: Open swarm views**
- Settings: `throng.provider`, `throng.model`, `throng.baseUrl`, `throng.agents`, `throng.budgetUsd`, `throng.path`
- Cursor, Windsurf and VSCodium: install from Open VSX.

## Restore a vault after an update

With Throng CLI 0.5.20 or later on PATH, point Throng at the existing folder containing your Markdown notes. In PowerShell, replace the example path with your own.

```powershell
throng vault set "C:\Notes\My Vault"
throng vault status
```

This saves the folder in your user config across restarts and updates. Pass all folders in one command to keep multiple vaults. If write-back is enabled, it targets the first folder. Restart running Throng sessions or reload the editor window. Check the path and note count before continuing.

For a temporary additional folder in PowerShell, use `$env:THRONG_VAULT = 'C:\Notes\My Vault'`. The Command Prompt syntax `set "NAME=value"` does not export an environment variable in PowerShell.
