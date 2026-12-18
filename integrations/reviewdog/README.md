# Check a Throng review after a rebase

A green report for yesterday's commit can survive a force push. This checker compares the report with HEAD and the current merge base, matches every finding to a reviewer and recomputes the verdict. It needs Git and Node 20+. It makes no model calls, has no package dependencies and never runs a command from the report.

## Try it offline

From a checkout of [Throng](https://github.com/Mattbusel/throng), run `node --test review-check.test.mjs`. Tests create temporary revisions and exercise the actual review engine with simulated reviewers and real local checks. No credentials or hosted service are required.

## Check an existing report

Run from the root of the reviewed project. Keep reports outside the working tree because they can contain code and test output. The default path is `git rev-parse --git-path throng-review.json`.

```sh
node ../throng/integrations/reviewdog/check.mjs --report ../review.json --base origin/main
```

## Manual hook for pre-commit and prek

Install [review-hook-v1.0.0](https://github.com/Mattbusel/throng/releases/tag/review-hook-v1.0.0) with the following `.pre-commit-config.yaml` entry. It runs only at the manual stage. No review starts when you commit.

```yaml
repos:
  - repo: https://github.com/Mattbusel/throng
    rev: review-hook-v1.0.0
    hooks:
      - id: throng-review
        args: [--base, origin/main]
```

Run `pre-commit run --hook-stage manual throng-review` or `prek run --hook-stage manual throng-review`. Set `--report` in the hook arguments to use a different file. Avoid storing a report containing test output in version control.

## Produce local reviewdog diagnostics

```sh
status=0
node ../throng/integrations/reviewdog/check.mjs --report ../review.json --rdjsonl > ../review.rdjsonl || status=$?
if [ "$status" -eq 0 ] || [ "$status" -eq 3 ]; then
  reviewdog -f=rdjsonl -reporter=local < ../review.rdjsonl || exit 2
fi
exit "$status"
```

Exit 0 means PASS, 3 means BLOCK and 2 means incomplete. A failed test can block with zero line annotations. A trusted report and up-to-date local target ref are prerequisites. A forged report can pass a consistency check. It does not contact the remote or enforce server-side merge policy.

For creating reports, see the [review guide](https://github.com/Mattbusel/throng/blob/main/docs/pr-review.md). Live reviews can send a diff to the selected provider and incur charges. The checker is fully offline.
