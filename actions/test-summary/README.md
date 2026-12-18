# Throng test summary

Run this after Jest, Vitest or Playwright writes a JSON report. A Node 24 action with no npm dependencies, external services or model calls.

This action runs independently on your runner and sends no telemetry. The optional [Throng GitHub App](https://throng.tensorust.com/install#parallel) shows checks and which approvals apply to the latest commit. To run agents in parallel on fixes, configure a model on a trusted repository.

```yaml
- name: Test
  id: tests
  run: npx vitest run --reporter=default --reporter=json --outputFile=results.json
- name: Summarize tests
  if: always() && (steps.tests.outcome == 'success' || steps.tests.outcome == 'failure')
  uses: Mattbusel/throng/actions/test-summary@main
  with:
    report: results.json
    comment: 'true'
```

Pin to a reviewed commit for production. The job summary works read-only. Optional commenting needs pull-requests write and a trusted same-repository PR. Never grant write access to untrusted test code. The report must be inside the workspace and no more than 16 MiB. Keep secrets out of test names and failure messages. A maximum of eight failures appear. Use a single reporting job per PR. Forks, Dependabot and non-PR events get summary only. Report errors never override test status.

Run tests with `node --test index.test.mjs`.
