# Throng Fix

A GitHub App service (Rust, axum) built on `throng-engine` and `throng-harness`.
When a check fails on a pull request, it clones the PR head, reads the failing
job logs, runs **3 parallel Throng fix attempts** gated on the repository's own
test command, and pushes a commit **only when the full suite passes**. When no
attempt passes, it posts a free "could not fix" diagnosis instead. Passing fixes
are counted per installation; Stripe metering is a config-gated stub.

Status: internal, not deployed, not listed. `publish = false`.

## Flow

1. `POST /webhook` verifies `X-Hub-Signature-256` (HMAC-SHA256, constant time).
   `check_run` `completed` with conclusion `failure`/`timed_out` on a PR becomes
   a job; check runs made by this App are ignored. Answers 202 at once.
2. The job gets an installation token, re-reads the PR (skips closed PRs and
   heads that moved on), and clones the head into `data_dir/work/job-*`. The
   token reaches git through `GIT_CONFIG_*` env vars, never argv, a URL or
   `.git/config`.
3. Skips: a head commit carrying `Throng-Fix-Attempt:` (never retry our own
   fix), `.github/throng-fix.toml` with `enabled = false`, or the per-PR
   attempt cap.
4. Test command: `.github/throng-fix.toml` `test = "..."`, else `throng.toml`
   `[check.test]`, else detected (cargo, npm/pnpm/yarn, pytest, go, maven,
   gradle, dotnet, rspec, make), else `fix.default_test_command`.
5. Baseline run. If the suite already passes in the sandbox, the failure is
   environmental: diagnosis, no attempts.
6. `ThrongFixer`: a throng fan-out swarm, `attempts` workers started at once,
   told the failing-log excerpt. The engine gate (`test` + `secrets`) verifies;
   `test_edits = add-only` stops attempts weakening existing tests. Only a
   verified result is written to the clone.
7. The full test command runs again on exactly the tree to be committed. Pass:
   commit as `throng-fix[bot]` with the trailer, fast-forward push (never
   force), count the fix, call the meter, comment. Fail: diagnosis with the
   best candidate patch. Fork heads get the verified patch in a comment
   (an installation token cannot push to a fork).

Diagnoses and comments go through throng's redactor. Test commands run with
every `*KEY*`/`*TOKEN*`/`*SECRET*`/`*PASSWORD*`/`*CREDENTIAL*` env var removed.

## Run

```sh
cargo build -p throng-fix --release
export THRONG_FIX_WEBHOOK_SECRET=...      # same value as in the App settings
export ANTHROPIC_API_KEY=...              # or the provider named in [model]
throng-fix check-config --config crates/fix/deploy/throng-fix.example.toml
throng-fix serve --config crates/fix/deploy/throng-fix.example.toml
throng-fix replay --config ... --event check_run --payload delivery.json
```

`dry_run = true` (the default) logs the commit and comment it would make and
writes nothing to GitHub.

## GitHub App settings (to create; not created yet)

- Webhook: `https://<host>/webhook`, secret = `THRONG_FIX_WEBHOOK_SECRET`.
- Events: **Check run**.
- Repository permissions: Contents **read & write** (clone, push the fix),
  Pull requests **read & write** (read PR, comment), Issues **write**
  (PR comments use the issues API), Checks **read**, Actions **read** (job logs),
  Metadata read.

## Usage and billing

`data_dir/usage.json` holds, per installation: passing fixes pushed (the
billable unit, with each commit sha), diagnoses (free) and attempts per PR.
`GET /usage` returns it with `Authorization: Bearer <token>` when
`admin_token_env` is set; otherwise 404.

`[billing] mode`: `off` (default), `log`, or `stripe`. Stripe mode is a
**stub**: it checks the key variable is set, builds the Billing Meter Event
request (`event_name`, `payload[stripe_customer_id]`, `payload[value]=1`,
idempotency key per installation + commit) and logs that it was not sent. No
key, product, price or meter exists in code.

## Tests

```sh
cargo test -p throng-fix
```

- unit: config defaults/validation, signatures, event parsing, log excerpts,
  test-command resolution and env scrubbing, usage persistence and caps,
  meter modes, token masking.
- `tests/pipeline.rs`: the service against a local bare repo standing in for
  the PR's head repository: pushes only a passing fix (one commit, trailer,
  generated `throng.toml` excluded), refuses a fix that fails the full suite,
  diagnoses with the best patch, environmental failures, own-commit / stale /
  cap / disabled skips, dry run.
- `tests/server.rs`: signature enforcement, ping, queueing, `/usage` auth.
- `tests/throng_e2e.rs`: the real `ThrongFixer` (engine + harness, 3 workers
  at once) with a scripted model on a Rust crate whose test fails: the right
  edit is verified, re-tested with `cargo test --workspace` and pushed; a
  wrong edit is never pushed.

## Limits (v1)

- Same-repo PRs only get pushes: GitHub omits fork PRs from
  `check_run.pull_requests`, and fork heads get a patch comment instead.
- github.com only (the auth header is scoped to `https://github.com/`).
- In-process queue: jobs in flight are lost on restart (GitHub re-delivery or
  a re-run recovers them).
- Attempts run in throng's sandbox on the host; run the service in its own
  container/VM with no other credentials mounted.
