# Throng findings in reviewdog

Turn [Throng PR verification](../../docs/pr-review.md) into GitHub Actions annotations without a bot token or pull request write access. Each changed line gets one annotation. P1 findings are errors and P2 findings are warnings. A failed test still blocks the job with zero findings.

## Try the converter

From a checkout with Node 20+ and Git, run the sample below. The sample has one warning and uses a placeholder SHA. The tests also create a real Git diff and run a failing boundary assertion with fixture reviewers.

```sh
node --test actions/reviewdog/convert.test.mjs
node actions/reviewdog/convert.mjs actions/reviewdog/sample.json 0000000000000000000000000000000000000000
```

## Annotate a pull request

Add these steps after the review step in [the workflow](../../examples/pr-verification.yml). Use an Ubuntu x64 runner. Keep the original step's exit code. The report stays outside the checkout until review finishes so the clean tree check still works.

```yaml
- name: Stage completed review
  if: ${{ !cancelled() }}
  run: |
    dir=$(mktemp -d "$GITHUB_WORKSPACE/.throng-report.XXXXXXXX")
    cp "$RUNNER_TEMP/report.json" "$dir/result.json"
    echo "report=$dir/result.json" >> "$GITHUB_OUTPUT"
  id: stage
- uses: Mattbusel/throng/actions/reviewdog@main
  if: ${{ !cancelled() && steps.stage.outcome == 'success' }}
  with:
    report: ${{ steps.stage.outputs.report }}
    head: ${{ github.event.pull_request.head.sha }}
```

Pin the action to a reviewed commit for production. It runs reviewdog v0.21.3 with `-filter-mode=nofilter` because Throng already checked added lines. Pass the SHA from the event, never from the report. Only use trusted reports. The SHA check catches stale artifacts and does not authenticate the producer.

The converter rejects unstable, incomplete and inconsistent results, paths outside the workspace, and report files above 4 MiB. Annotation paths accept ASCII letters, digits, spaces, dots, underscores, plus, at signs, hyphens and forward slashes. Findings become visible in Actions. Keep sensitive content out of review messages. The adapter sends neither test logs nor model prompts to reviewdog.
