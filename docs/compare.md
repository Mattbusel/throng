# Throng vs. Claude Code, Codex, Copilot and Bugbot for pull request review

What happens when two reviewers find nothing, but the test fails? What happens when a rebase changes the commit after a review passed?

Throng runs two review roles and a test command against one committed change. It records the Git revision, merge base, test outcome and findings in one JSON report. A failed test produces **BLOCK** even when both reviewers return zero findings. The [manual hook](https://github.com/Mattbusel/throng/releases/tag/review-hook-v1.0.0) checks whether saved evidence still matches your checkout.

[Run a local review](pr-review.md) · [Install for Claude Code or Codex](../plugins/throng-review) · [Get the editor extension](https://open-vsx.org/extension/tensorust/throng) · [Plans and GitHub App](https://throng.tensorust.com/)

## Reproduce the difference offline

Use Git and Node 20+ in a trusted clone of Throng. These two commands need no credentials.

```sh
node review.mjs --demo
node --test review-check.test.mjs
```

| Change | What to look for |
| --- | --- |
| Boundary check uses `n < 10` | A real assertion at 10 fails. Two simulated reviewers have no findings. The verdict is BLOCK. |
| Change it to `n <= 10` | The assertion passes and the clean reviews yield PASS. |
| Advance HEAD after saving a passing report | Verification rejects stale evidence. Run a new review before relying on the result. |

See the [demo source](../review.mjs), [hook tests](../review-check.test.mjs) and [pre-commit and prek installation run](https://github.com/Mattbusel/throng/actions/runs/50335889018). The examples test decision logic. They do not measure a model’s ability to spot bugs.

## Pick the right review workflow

| If your team needs… | Where to start | When to add Throng |
| --- | --- | --- |
| Claude reviewing GitHub changes with inline feedback | [Claude Code Review](https://code.claude.com/docs/en/code-review) | Use Claude Code locally in both review roles or pair it with Codex and run your project check. |
| An on-demand review from a GitHub comment | [Codex for GitHub](https://developers.openai.com/codex/integrations/github/) with `@codex review` | Run the Codex CLI locally against a committed branch and capture the test result in the same report. |
| Reviews managed inside GitHub | [Copilot code review](https://docs.github.com/en/copilot/concepts/agents/code-review) | Keep that review and add [a separate CI check](../examples/pr-verification.yml) for test evidence. |
| Automated bug finding on pull requests | [Bugbot](https://cursor.com/docs/bugbot) or [Kilo Code Reviews](https://kilo.ai/docs/automate/code-reviews/overview) | Independently check the patch with a regression test for the behavior that matters. |
| An agent working from your terminal | [Cline CLI](https://docs.cline.bot/cline-cli/overview) | Commit the change, then verify it with your configured reviewers before pushing. |

These workflows can coexist. Throng’s local runner uses Claude Code, Codex or both. It does not import or attest another service’s review comments.

## Time, cost and coverage

- **Use the offline check** to validate a trusted report after a rebase. The [pre-commit, prek and reviewdog integrations](../integrations/reviewdog) make no model calls. A consistency check cannot authenticate a forged report.
- **Use a fresh review** for a different patch or merge base. Selected providers receive the committed diff and can charge for each review. A single CLI can perform both roles. That still invokes it twice.
- **Keep independent CI tests.** Review a clean, trusted branch with an up-to-date target ref. Binary patches, submodules, deletion-only changes and diffs over 80,000 bytes need separate attention. A passing suite only covers the behaviors it exercises.
- **For parallel coding**, see the [shared-build measurements](DETAILS.md#measured) and [SWE-bench study](benchmarks.md). On the same 20 tasks, Claude Code alone solved 14 with a median 17 seconds per task and Throng solve resolved 15 with a median 127 seconds. The sample is small, and the study measured coding tasks separately from PR verification.

Vendor documentation linked above was checked on December 18, 2026. See the [earlier feature and pricing snapshot](https://github.com/Mattbusel/throng/blob/dead1c25e5884f758af84c31f941bd5605cc987b/docs/compare.md) for historical context.
