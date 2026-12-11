# Handoff: Throng Fix and AgentGuard

Branch: `claude/ecstatic-goodall-hwqmx3` on `mattbusel/throng`. Pushing a branch
runs `ci.yml` only; `release.yml` runs on `v*` tags only, so nothing on this
branch deploys or releases. Neither product is published, listed or registered
anywhere. There are no keys or secrets in any file: every secret is named by an
environment variable or a mounted file path.

| Product | Location | Status |
|---|---|---|
| Throng Fix | `crates/fix` (throng workspace member, `publish = false`) | 31 tests pass; dry run by default; never run against a real model or a real App |
| AgentGuard | `agentguard/` (standalone, excluded from the throng workspace, `publish = false`) | 57 tests pass; fmt and clippy clean |

---

## 1. Throng Fix

### What it does
A GitHub App service (Rust, axum) built on `throng-engine` and `throng-harness`.
When a check fails on a pull request it:

1. verifies the webhook (`X-Hub-Signature-256`, HMAC-SHA256) and replies 202 at once;
2. re-reads the PR (skipping closed PRs and stale heads), then clones the PR head;
3. reads the failing GitHub Actions job logs and keeps the parts that show the failure;
4. resolves the repo's own test command (`.github/throng-fix.toml` `test = "..."`, then
   `throng.toml` `[check.test]`, then detection: cargo/npm/pytest/go/maven/gradle/dotnet/rspec/make,
   then the service default);
5. runs the suite once; if it already passes, posts an "environmental failure" diagnosis;
6. runs **3 parallel Throng attempts** (fan-out, all at once), gated on the tests plus Throng's secrets scan;
   attempts may add tests but not weaken existing ones (`test_edits = "add-only"`);
7. reruns the **full** test command on the exact files to be committed, and **pushes one
   commit only if it passes** (fast-forward, never force). Otherwise it posts a free
   "could not fix" diagnosis with the log excerpt and the best candidate patch.

Loop and safety guards:
- it never retries its own fix commits (`Throng-Fix-Attempt:` trailer) and ignores its own check runs;
- per-PR attempt cap, plus dedupe of jobs already running;
- the installation token reaches git through `GIT_CONFIG_*` env vars, never a URL, argv or `.git/config`;
- test commands run with every `*KEY*`/`*TOKEN*`/`*SECRET*`/`*PASSWORD*`/`*CREDENTIAL*` env var removed;
- comments go through Throng's redactor.

Fork PRs get the verified patch as a comment instead of a push.

### Build and test
```sh
cargo build -p throng-fix --release        # binary: target/release/throng-fix
cargo test -p throng-fix                   # 31 tests, no network, no model key
cargo clippy -p throng-fix --all-targets   # no findings in crates/fix
```
Note: `cargo clippy --workspace -- -D warnings` already fails in `throng-engine` on
toolchain 1.97 (existing lints, not from this crate).

Commands:
```sh
throng-fix check-config --config FILE      # validates config, env vars and private key
throng-fix serve --config FILE             # webhook server
throng-fix replay --config FILE --event check_run --payload delivery.json   # rerun one saved delivery
```
Sample config: `crates/fix/deploy/throng-fix.example.toml`. More detail: `crates/fix/README.md`.

### Environment variables (names only)
| Name | Purpose | Required |
|---|---|---|
| `THRONG_FIX_WEBHOOK_SECRET` | webhook secret (name set by `github.webhook_secret_env`) | yes |
| `ANTHROPIC_API_KEY` | model key (name set by `model.api_key_env`; use whatever provider `model.kind` names) | yes |
| `THRONG_FIX_ADMIN_TOKEN` | bearer token for `GET /usage` (name set by `admin_token_env`) | optional |
| `STRIPE_SECRET_KEY` | only if `billing.mode = "stripe"` (name set by `billing.stripe_key_env`) | optional |
| `RUST_LOG` | log filter, default `info` | optional |

File: the App private key PEM at `github.private_key_path` (mount it as a secret file).

### GitHub App settings to register
- Webhook URL: `https://<host>/webhook`; webhook secret: same value as `THRONG_FIX_WEBHOOK_SECRET`.
- Subscribe to events: **Check run**.
- Repository permissions:
  - Contents: read & write (clone, push the fix)
  - Pull requests: read & write
  - Issues: write (PR comments go through the issues API)
  - Checks: read
  - Actions: read (job logs)
  - Metadata: read
- Put the App ID in `github.app_id`, and download the private key to the path in `github.private_key_path`.
- Start with "Only on this account" and install it on one test repo.

### Hosting steps
1. Use a dedicated VM or container with git, a Rust toolchain and the toolchains of the
   repos it will fix (attempts build and test their code). Mount no other credentials.
2. Copy and edit the example config: set `app_id`, `private_key_path` and `data_dir`
   (persistent volume: clones, engine cache, `usage.json`). Keep `dry_run = true`.
3. Set the env vars above, then run `throng-fix check-config --config ...` until it prints `config ok`.
4. Run `throng-fix serve` behind a TLS reverse proxy. It binds `127.0.0.1:8787` by default.
   `GET /healthz` returns `ok`.
5. Trigger a failing check on the test repo and read the logs: dry run logs the commit and
   comment it would make.
6. Set `dry_run = false` and restart.

Known limits: the job queue is in-process (jobs in flight are lost on restart; re-run
the check to recover), github.com only, and attempts are bounded by `fix.time_limit_secs`
and `fix.test_timeout_secs`.

### Billing
What exists:
- **Billable unit:** one passing fix pushed. Diagnoses are free and never metered.
- **Counter:** `data_dir/usage.json` holds, per installation id, the fixes count with each
  commit sha and PR, the diagnoses count, and attempts per PR. `GET /usage` returns it.
- **Meter hook:** the `billing::Meter` trait (`report_fix(installation_id, fix_sha)`), called
  once per pushed fix, after the push. It has an idempotency key per installation + commit.
  Implementations in `crates/fix/src/billing.rs`:
  - `off` (default): count only;
  - `log`: log each billable fix;
  - `stripe`: a **stub** that builds a Stripe Billing Meter Event request and never sends it.

**Ecosystem credits platform: not wired.** This session had no spec, API or SDK for the
credits platform, so nothing here talks to it. To bill through it:
1. Add a `BillingMode::Credits` variant and a struct implementing `Meter` in
   `crates/fix/src/billing.rs` that debits one fix from the account mapped to the
   installation. Use the same idempotency key so a retry is not charged twice.
2. Add an installation-id → credits-account map in `[billing]`, like `customers`.
3. Name the platform's API key by an env var (for example `billing.credits_key_env`), never inline.
4. If the platform needs a pre-check (enough credits before running attempts), call it in
   `Service::handle` before `fixer.attempt`, and skip with a diagnosis when the balance is empty.
5. Wire it in `build()` in `crates/fix/src/main.rs`.

---

## 2. AgentGuard

### What it does
A no-LLM static scanner for repos that use AI coding agents:
- `agentguard scan [PATH] [--format sarif|text|json] [--output FILE] [--no-network] [--fail-on error|warning|note|none] [--base REF] [--min-age-days N] [--history-depth N]`
- `agentguard rules` and `agentguard explain AGxxx`

Exit codes: 0 when clean, 1 when findings reach `--fail-on`, 2 on errors.

| Rules | Area |
|---|---|
| AG101–AG105 | risky AI-agent workflows: `pull_request_target`/`workflow_run` + PR-head checkout, broad `allowed_tools`/yolo flags, secrets + write permissions on untrusted triggers, PR/issue/comment text in prompts, script injection |
| AG201–AG203 | secrets in `.claude/`, `.cursor/`, `.codex/`, `.gemini/`, `.mcp.json`, etc.; committed local settings; secrets in git history |
| AG301–AG302 | newly added dependencies that don't exist on npm/PyPI/crates.io, or were first published under 30 days ago |
| AG401–AG405 | unsafe MCP configs: unpinned `npx`/`uvx`, curl-pipe-shell, plain-http or hard-coded auth, inline env secrets, auto-approve-all |

Every rule has a doc with its fix in `agentguard/docs/rules/`; the docs are built into the binary.
Suppress with an inline `agentguard:ignore AGxxx` comment, or with `.agentguard.toml`.
The SARIF output is 2.1.0 and validates against the official schema.

### Build and test
```sh
cd agentguard
cargo build --release          # binary: target/release/agentguard
cargo test                     # 57 tests, no network (mock registry; fake secrets built at runtime)
cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings
```

Move it to its own repo, keeping its history:
```sh
git subtree split --prefix agentguard -b agentguard-main
git push <new-remote> agentguard-main:main
```
Then set `PROJECT_URL` in `agentguard/src/lib.rs`. The SARIF `helpUri` links use it, and it is a placeholder now.

### Environment variables
None required. The registry checks (AG301/AG302) call `registry.npmjs.org`, `pypi.org`
and `crates.io` with no keys; `--no-network` skips them.

### GitHub Action
`agentguard/action.yml` is a composite action. It builds agentguard from the action's
checkout, runs `agentguard scan --format sarif`, and uploads the result with
`github/codeql-action/upload-sarif@v3`.
- Inputs: `path`, `fail-on`, `no-network`, `upload-sarif`, `sarif-file`.
- The calling job needs `permissions: security-events: write` and `contents: read`.
- Use `actions/checkout` with `fetch-depth: 0` so new dependencies and history can be found.
- Example: `agentguard/examples/workflow.yml`. Pin the action by full commit SHA once published.

The first run compiles agentguard (a few minutes); later runs use the cache. A prebuilt
release binary would remove that cost.

### GitHub App / hosting / billing
None in v1. AgentGuard is a CLI plus an Action and needs no App or server. If it becomes a
paid hosted product later, that is a new design: nothing in it meters or bills.

### Known limits
- Reusable workflows are not followed, and AG104 misses untrusted text passed through `env:`.
- Agent detection in `run:` scripts is keyword-based.
- YAML/JSON line numbers can be a few lines off.
- Private registries are not supported.
