# agentguard

A static security scanner for repositories that use AI coding agents (Claude
Code, Codex, Gemini CLI, Cursor, Aider, opencode and friends). It does not use
an LLM: every check is a deterministic rule you can read, test and suppress.

agentguard looks for the ways agent setups actually go wrong:

- **GitHub workflows** that let untrusted issues, comments or pull requests
  steer an agent that holds secrets, a write token or unrestricted shell access.
- **Secrets** in agent and MCP configuration, in committed local settings, and
  in git history.
- **Dependencies** an assistant added that do not exist on their registry, or
  were published days ago (package hallucination / slopsquatting).
- **MCP servers** started from unpinned packages or `curl | sh`, reached over
  plain HTTP, carrying hard-coded tokens, or auto-approved wholesale.

Output is human-readable text, JSON, or SARIF 2.1.0 for GitHub code scanning.

## Install (from source)

agentguard is not published to any package registry. Build it with Rust 1.85
or newer:

```sh
git clone https://github.com/OWNER/agentguard
cd agentguard
cargo install --locked --path .
```

or run it without installing: `cargo run --release -- scan /path/to/repo`.

## Usage

```text
agentguard scan [PATH] [--format text|json|sarif] [--output FILE]
                [--no-network] [--fail-on error|warning|note|none]
                [--history-depth N] [--base REF] [--min-age-days DAYS]
agentguard rules
agentguard explain RULE_ID
```

| Option | Default | Meaning |
| --- | --- | --- |
| `PATH` | `.` | Directory to scan. `.gitignore` is honoured; `.git`, `node_modules` and `target` are skipped. |
| `--format` | `text` | `text`, `json` or `sarif`. |
| `--output FILE` | stdout | Write the report to a file. |
| `--no-network` | off | Skip registry lookups (AG301/AG302). A note is printed on stderr. |
| `--fail-on` | `error` | Exit 1 if any finding is at or above this level; `none` never fails. |
| `--history-depth N` | `500` | Commits searched for historical secrets (AG203). `0` disables. |
| `--base REF` | (none) | Dependencies count as "added" relative to `git merge-base HEAD REF` instead of `HEAD~1`. |
| `--min-age-days` | `30` | AG302 warns about packages first published more recently than this. |

Exit codes: `0` no findings at or above `--fail-on`, `1` findings at or above
`--fail-on`, `2` usage or internal error.

Examples:

```sh
agentguard scan                                   # text report for the current directory
agentguard scan . --format sarif --output agentguard.sarif
agentguard scan . --base origin/main --fail-on warning
agentguard explain AG102                          # what the rule means and how to fix it
```

Secrets are always redacted in every output format: only the first four
characters are shown, followed by `…`.

## Rules

| ID | Level | What it finds |
| --- | --- | --- |
| [AG101](docs/rules/AG101.md) | error | `pull_request_target` / `workflow_run` workflow checks out PR code (worse when an agent runs on it) |
| [AG102](docs/rules/AG102.md) | error/warning | Agent step with unscoped `Bash`, `*`, `--dangerously-skip-permissions`, `--yolo`, `--full-auto`, ... |
| [AG103](docs/rules/AG103.md) | error | Secrets plus write permissions reach an agent run triggered by untrusted events; `permissions: write-all` |
| [AG104](docs/rules/AG104.md) | error | Issue/PR/comment text interpolated into an agent prompt or agent-launching script |
| [AG105](docs/rules/AG105.md) | warning | Untrusted event text interpolated into any `run:` script (script injection) |
| [AG201](docs/rules/AG201.md) | error | Hard-coded secret in `.claude/`, `.mcp.json`, `.cursor/`, `.codex/`, `.gemini/`, `.vscode/mcp.json` |
| [AG202](docs/rules/AG202.md) | warning | `.claude/settings.local.json` (or other local-only agent file) is tracked by git |
| [AG203](docs/rules/AG203.md) | error | Secret committed to agent config or `.env*` in git history |
| [AG301](docs/rules/AG301.md) | error | Newly added npm/PyPI/crates.io dependency does not exist |
| [AG302](docs/rules/AG302.md) | warning | Newly added dependency first published less than 30 days ago |
| [AG401](docs/rules/AG401.md) | warning | MCP server launched via `npx`/`uvx`/`bunx`/`pipx run` without an exact version |
| [AG402](docs/rules/AG402.md) | error | MCP server command pipes a download into a shell |
| [AG403](docs/rules/AG403.md) | error | Remote MCP server over plain `http://`, or with a hard-coded auth header/URL token |
| [AG404](docs/rules/AG404.md) | error | Secret hard-coded in an MCP server's `env` |
| [AG405](docs/rules/AG405.md) | warning | Auto-approve everything: `enableAllProjectMcpServers`, `Bash`/`mcp__*` allow rules, `bypassPermissions`, wildcard `autoApprove`, Codex `approval_policy = "never"` |

Each rule's page explains what it detects, why it is risky, a vulnerable
example, the fix, and how to suppress it. The same text is compiled into the
binary (`agentguard explain`) and into the SARIF report, so they cannot drift.

AI agent steps are recognised by `uses:` (a single table in
`src/rules/workflows.rs` covering `anthropics/claude-code-action`,
`anthropics/claude-code-base-action`, `openai/codex-action`,
`google-github-actions/run-gemini-cli`, Cursor, Aider, opencode, ...) or by a
`run:` script that invokes `claude`, `codex`, `gemini`, `aider`,
`cursor-agent` or `opencode`. Runs limited to trusted actors (a job `if:` that
checks `author_association`, `github.actor`, ...; or
`anthropics/claude-code-action` without `allowed_non_write_users`, since that
action refuses users without write access) have AG102/AG103/AG104 lowered to
warnings. AG101 is never lowered.

## Suppressing findings

Inline: put `agentguard:ignore` in a comment on the flagged line or the line
directly above it. Name rules to limit the suppression:

```yaml
      # agentguard:ignore AG105
      - run: echo "${{ github.event.issue.title }}"
      - run: ./triage.sh # agentguard:ignore AG102, AG104
```

Project-wide: create `.agentguard.toml` in the scan root.

```toml
[ignore]
rules = ["AG302"]
paths = ["tests/fixtures/**", "examples/legacy-mcp.json"]
```

JSON files cannot carry comments, so use `.agentguard.toml` for them (JSONC
files such as `.vscode/mcp.json` accept `// agentguard:ignore`).

## SARIF and GitHub code scanning

`--format sarif` writes a SARIF 2.1.0 log with one run. `tool.driver.rules`
lists every rule with `shortDescription`, `fullDescription`, `help.text`,
`help.markdown` (the full rule page), `helpUri`, `defaultConfiguration.level`,
tags and a `security-severity` score. Results carry `ruleId`, `ruleIndex`,
`level`, a location relative to the scan root (`uriBaseId: %SRCROOT%`) and a
`partialFingerprints` entry that is stable across unrelated line shifts.

The `informationUri`/`helpUri` values point at `https://github.com/OWNER/agentguard`;
change `PROJECT_URL` in `src/lib.rs` once the repository has its home.

## GitHub Action

The repository root contains a composite action that builds agentguard from
the action's own checkout (`cargo install --path ${{ github.action_path }}`,
cached between runs), scans, and uploads SARIF with
`github/codeql-action/upload-sarif@v3`. Uploading requires the
`security-events: write` permission.

```yaml
name: agentguard
on:
  push:
    branches: [main]
  pull_request:
permissions:
  contents: read
  security-events: write   # needed for SARIF upload
jobs:
  agentguard:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4
        with:
          persist-credentials: false
          fetch-depth: 0       # history for AG203 and dependency diffs
      - uses: OWNER/agentguard@v0.1.0
        with:
          fail-on: error
```

Inputs: `path` (default `.`), `fail-on` (`error`), `no-network` (`false`),
`history-depth` (`500`), `base` (empty), `upload-sarif` (`true`), `sarif-file`
(`agentguard.sarif`), `cache` (`true`). Outputs: `sarif-file`, `exit-code`.
The step fails after the upload when findings reach `fail-on`. See
[`examples/workflow.yml`](examples/workflow.yml) for a complete workflow.

Third-party actions are referenced by tag in these docs for readability. For
production use, pin every action (including this one) to a full commit SHA
with the tag in a comment, e.g. `uses: actions/checkout@<sha> # v4`.

With a shallow checkout (`fetch-depth: 1`, the default) `HEAD~1` is not
available, so every dependency is treated as newly added and AG203 sees only
one commit. Use `fetch-depth: 0` (or at least `2`).

## How "added" dependencies are determined

AG301/AG302 only look at dependencies that are new: present in the working
tree but absent from the baseline manifest. The baseline is
`git merge-base HEAD <REF>` when `--base REF` is given, otherwise `HEAD~1`.
Outside a git repository (or without a parent commit) every dependency counts
as added. Registry access uses HTTPS with a `agentguard/<version>` User-Agent,
timeouts, four concurrent requests and a per-run cache.

## Known limitations

- Line numbers for YAML/JSON findings are located by searching for the
  offending key or value near the parsed element; unusual formatting can shift
  a location by a few lines.
- Workflow analysis is per file: reusable workflows (`workflow_call`) are not
  followed into callers, and data passed through `env:` indirection into an
  agent prompt is not tracked (AG104 only sees direct interpolation).
- Agent detection in `run:` scripts is keyword-based.
- The generic secret detector relies on key names plus an entropy threshold;
  it can miss low-entropy passwords and occasionally flag random identifiers.
- AG301/AG302 need network access to npm, PyPI and crates.io; lookup failures
  are reported as notes, not findings. Private registries are not supported.

## Development

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Tests never touch the network (registry access goes through a `Registry`
trait with a mock). Fake secrets in tests are assembled at runtime so the
repository itself contains no secret-looking literals.

## License

MIT. See [LICENSE](LICENSE).
