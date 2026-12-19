# Throng review

Run two independent reviews and your project check against the same commit. Requires Node 20+ and Git.

```sh
npm install --save-dev https://github.com/Mattbusel/throng/releases/download/review-npm-v0.2.0/mattbusel-throng-review-0.2.0.tgz
npx --no-install throng-review --demo
npx --no-install throng-review --base origin/main -- node --test
```

The demo uses simulated reviewers and a real assertion. Live review uses authenticated Claude Code and Codex CLIs. Choose one with `--agent claude` or `--agent codex` to run both passes through that CLI. Use a trusted clean checkout, inspect the committed diff for sensitive data before sending it, and supply your real check after `--`. Provider charges may apply.

The JSON verdict is PASS (exit 0), BLOCK (3), or INCOMPLETE (2). Text diffs with added lines up to 80,000 bytes are supported. See the [review guide](https://github.com/Mattbusel/throng/blob/main/docs/pr-review.md).

## Throng Cloud

Keep the local runner free. For the GitHub App on additional private repositories and cloud run history, [upgrade to Pro](https://throng.tensorust.com/account?plan=pro&interval=month) or [compare plans](https://throng.tensorust.com/pricing). The runner never uploads reports to Throng Cloud.

## Read per-file review coordinates

Import the browser-safe subpath when placing comments on an individual GitHub
or GitLab file patch. The iterator has no Node imports or network access.

```js
import { patchCoordinates } from '@mattbusel/throng-review/coordinates'

for (const row of patchCoordinates(file.patch)) {
  // GitHub uses LEFT for removals and RIGHT for additions and context.
  const side = row.type === 'removed' ? 'LEFT' : 'RIGHT'
  const line = row.newLine ?? row.oldLine
  console.log(side, line)
}
```

Line numbers are one-based. Context records include both line numbers. Added
records have a null old line and removed records have a null new line. Hunk
headers, metadata and the no-newline marker yield no records. An incomplete
hunk yields only the rows present. Use the host's file metadata to detect
truncation before treating this as a complete index.
