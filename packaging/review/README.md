# Throng review

Run two independent reviews and your project check against the same commit. Requires Node 20+ and Git.

```sh
npm install --save-dev https://github.com/Mattbusel/throng/releases/download/review-npm-v0.1.0/mattbusel-throng-review-0.1.0.tgz
npx --no-install throng-review --demo
npx --no-install throng-review --base origin/main -- node --test
```

The demo uses simulated reviewers and a real assertion. Live review uses authenticated Claude Code and Codex CLIs. Choose one with `--agent claude` or `--agent codex` to run both passes through that CLI. Use a trusted clean checkout, inspect the committed diff for sensitive data before sending it, and supply your real check after `--`. Provider charges may apply.

The JSON verdict is PASS (exit 0), BLOCK (3), or INCOMPLETE (2). Text diffs with added lines up to 80,000 bytes are supported. See the [review guide](https://github.com/Mattbusel/throng/blob/main/docs/pr-review.md).

## Throng Cloud

Keep the local runner free. For the GitHub App on additional private repositories and cloud run history, [upgrade to Pro](https://throng.tensorust.com/account?plan=pro&interval=month) or [compare plans](https://throng.tensorust.com/pricing). The runner never uploads reports to Throng Cloud.
