# Throng review

A second check for a passing pull request report. It verifies the recorded head, merge base, reviewer counts, changed lines and decision against your checkout. No Throng account or third-party service is required to inspect a saved report.

## Claude Code

```text
/plugin marketplace add Mattbusel/throng
/plugin install throng-review@throng
```

## Codex

```sh
codex plugin marketplace add Mattbusel/throng
```

Open `/plugins`, select **throng-review** from **throng** and start a new session.

## Try it

Ask the agent to “Run the offline pull request verification demo.” It should show a blocked regression followed by a passing fix. Both reviewer responses are fixtures. The test is real.

For a real review, open a clean trusted repository. Ask “Verify the Throng report at ../review.json for this branch against origin/main, offline.” The plugin rejects stale or contradictory reports. Supply a report from a trusted source. File consistency alone cannot authenticate a report.

[Usage and privacy](skills/verify-pull-request/SKILL.md) · [Test cases](../../review-plugin.test.mjs) · [License](../../LICENSE)
