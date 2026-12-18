# Pull request verification

Run `node review.mjs --demo` with Node 20+ and Git. It creates a temporary Git repo, commits a regression, runs a failing test, then commits the fix and reruns the test. No provider is contacted.

## Add Throng as a development dependency

Install the versioned GitHub release with Node 20+ and commit the resulting package manifest and lockfile. The package contains the review runner and no install scripts or transitive dependencies.

```sh
npm install --save-dev https://github.com/Mattbusel/throng/releases/download/review-npm-v0.1.0/mattbusel-throng-review-0.1.0.tgz
npx --no-install throng-review --demo
npx --no-install throng-review --base origin/main -- node --test
```

Replace `node --test` with your check. Live reviews require authenticated providers. Run `npx --no-install throng-review --upgrade` for [Throng Cloud plans](https://throng.tensorust.com/pricing). Local review stays free and does not send reports to the cloud dashboard.

To rebuild the release from source run `node packaging/review/pack.mjs`. The tarball is written to `dist/`.

## Local review

Use a trusted checkout. Install and authenticate Claude Code and/or Codex CLI. Fetch the target branch first. From the root of a clean feature branch, run one of these commands with the runner installed outside your checkout.

```sh
node ../throng/review.mjs --base origin/main -- cargo test --locked
node ../throng/review.mjs --agent claude --base origin/main -- node --test
node ../throng/review.mjs --agent codex --base origin/main -- python -m pytest
```

With no executable after `--`, the runner uses `throng check`. Supply an executable and separate arguments, without shell operators. The exit status is authoritative, so choose checks that fail when tests are missing. On Windows use an executable rather than a .cmd shim.

Claude Code checks logic and boundary conditions. Codex looks for regressions and missed validation. Single-provider mode makes two independent calls with different instructions. Each receives the committed merge-base diff with context, including any secrets present in that diff. Review it before sending. Local tests execute project code with your account privileges. Use a trusted environment and review your CLI configuration. The temporary reviewer directories are not a security sandbox.

| Exit | Result | Meaning |
| --- | --- | --- |
| 0 | PASS | Both reviews completed, no P1, test command succeeded and checkout stayed clean. Read P2 findings. |
| 3 | BLOCK | A P1 finding or a failed test command requires investigation. |
| 2 | INCOMPLETE | Missing tooling, invalid response, unsupported input, changed checkout or another review error. |

The report groups findings at the same location without assuming they describe the same bug. A report is evidence for one head SHA. Rerun on each push. No automated merge, code edits or posted comments. Review is diff-only. Binary patches, quoted paths, submodule changes, deletion-only changes and patches over 80,000 bytes need manual review. Findings must reference an added line. Ignored files and external services can affect local tests.

## Recheck after a push or rebase

The old verdict can still say PASS after the patch changes. Use the [Throng manual hook for pre-commit and prek](../integrations/reviewdog#manual-hook-for-pre-commit-and-prek) to detect stale evidence. For a new review of a trusted Node project, run this from a clean checkout with Throng installed in a sibling directory. This first command runs your local test suite and uses the configured provider CLIs, which can incur charges.

```sh
node ../throng/review.mjs --base origin/main -- node --test > "$(git rev-parse --git-path throng-review.json)"
```

After fetching the latest base, run the installed hook independently. This step stays offline. A failing test blocks a clean-looking review, even with zero line findings. A stale commit or changed merge base requires a fresh report.

```sh
pre-commit run --hook-stage manual throng-review
# With prek instead
prek run --hook-stage manual throng-review
```

## See findings on the lines that changed

Use the [reviewdog action](../actions/reviewdog) to annotate a completed report without granting a bot write access. It preserves failing test verdicts even when no reviewer reports a defect.

## Automate on GitHub

1. Copy [review.mjs](../review.mjs) to `.github/throng/review.mjs` on your base branch. Copy [the workflow](../examples/pr-verification.yml) to `.github/workflows/throng.yml`. Replace the Rust test command. Pin both CLI packages to your approved versions.
2. Use the example only for trusted same-repository authors. Protect the `throng-review` environment with required reviewers, store ANTHROPIC_API_KEY and OPENAI_API_KEY there, and inspect workflow edits before approval. Never run untrusted PR code with provider credentials. Forks run only unprivileged tests and cannot pass this review job.
3. Require the tests and review jobs in branch protection. The tests job runs the PR head. A separate job loads the base branch runner and checks the tests job result instead of executing project tests with keys. It uploads the JSON report as a seven-day artifact. No test logs are forwarded to either model.
4. Download the artifact in Actions. Reproduce failures locally and push a fix. A new push cancels the prior run. This checks the branch head, not the synthetic merge commit.

For parallel fixes see [Throng's coding workflow](../README.md#use).
