# Done guard: a Stop hook for Claude Code and Codex

When a turn changed files, the hook sends the agent back to work while the repository's checks fail, up to 3 times per session. The hook runs `throng check` on the working tree. If it fails, the hook returns the agent's block decision with the names of the failing tests and the end of their output, and the agent keeps working. If the checks pass, the stop goes through with one line: `throng: checks passed for this change (4 tests passed, profile test).` When there is no check, or the check cannot run, the stop goes through with a line that says the change was not verified (see [The hook never traps the agent](#what-gets-blocked)).

The check runs through throng's engine. Results are cached by content, so an unchanged tree returns at once, and checks run in throng's sandbox. The hook runs `git` and `throng check` on your machine and makes no network calls of its own. It starts both from the absolute folders on your PATH, never from the repository folder: on Windows a bare program name is otherwise looked up in the working folder first, so a `git.exe` or `throng.exe` committed to a repository would run.

**Status**
- Claude Code: Demonstrated. In one Claude Code session (Haiku) on a small Python fixture, the model's first fix was wrong. The hook blocked the stop and named the failing test, and the session ended with all 4 tests passing.
- Codex: Experimental. It was run with Codex CLI 0.179 on Windows: the hook blocked a wrong first fix, Codex continued, and the final check passed. In that run Codex had been told not to run the tests itself.
- No false-done rate is published for the hook yet.

## Requirements

- The throng CLI on PATH (or set `THRONG_BIN`). With 0.6.0 or later the block message names the failing tests. With 0.5.x the hook goes by the exit code and names the failing check.
- Node.js 18 or later on PATH. The hook is a single dependency-free script.
- A Git repository. The hook compares the tree at the start of the turn with the tree at the stop.
- Checks throng can run. throng detects Rust, Python (pytest), Node, Go, Maven, Gradle, .NET, Ruby and `make test`; anything else can be declared in `throng.toml`:

  ```toml
  [check.test]
  run = "npm test"
  ```

## Install for Claude Code

```text
/plugin marketplace add Mattbusel/throng
/plugin install throng@throng
```

The `throng` plugin ships the hook in `hooks/hooks.json`, next to its `/verify` and `/swarm` commands and the MCP tools. Restart Claude Code after installing or updating.

## Install for Codex

Codex runs hooks by default (tested with Codex CLI 0.179). Download the script once and let it add itself to `~/.codex/hooks.json` (or `$CODEX_HOME/hooks.json`):

```sh
curl -fsSLo throng-stop.mjs https://raw.githubusercontent.com/Mattbusel/throng/main/editors/claude-code/hooks/throng-stop.mjs
node throng-stop.mjs install-codex
```

```powershell
Invoke-WebRequest https://raw.githubusercontent.com/Mattbusel/throng/main/editors/claude-code/hooks/throng-stop.mjs -OutFile throng-stop.mjs
node throng-stop.mjs install-codex
```

The installer copies the script to `~/.codex/hooks/throng-stop.mjs` and adds two entries, `UserPromptSubmit` and `Stop`. It keeps any hooks you already have and is safe to run again. Then open Codex, run `/hooks` and trust both throng hooks. Codex skips a hook until you trust it, and asks again whenever the hook changes.

## What gets blocked

A stop is blocked only when all of these hold:

1. The turn changed files: the Git working tree (HEAD, staged, modified and untracked files that are not ignored) differs from the tree at the start of the turn. Uncommitted work that was already there before the turn does not count. A turn that ended without a stop the hook allowed (an interrupt, an API error) keeps its starting tree, so its edits are checked at the next stop.
2. `throng check` ran and failed.
3. The loop guard has not run out.

**Loop guard:** at most 3 blocked stops per session (`THRONG_HOOK_MAX_BLOCKS`). After that, stops are allowed with a line that names the tests that still fail. The count resets when the checks pass. If the agent stops again without editing anything since the last block, the stop is allowed, because the check would only fail the same way.

**The hook never traps the agent.** These cases allow the stop with a warning line and do not block:

- the throng CLI is missing;
- the repository has no checks, or throng has no routine check for it (a Python suite of more than 50 test files: `no check: suite too large`);
- the check could not run because its tool is not installed (`throng check --json` names it in `unavailable`, for example `No module named pytest` or `'eslint' is not recognized`). The line names the tool and how to set your test command in `throng.toml`. If the turn edited a file that decides how the check runs (`package.json`, `pyproject.toml`, `setup.cfg`, `tox.ini`, `pytest.ini`, `.pytest.ini`, `pytest.toml`, `conftest.py`, a jest, vitest or mocha config, a `Makefile`, `throng.toml` and the like, in any letter case), the stop is blocked as a failure instead;
- the check ran no tests, for example a Python project with no tests yet (pytest exits 5). If the change deleted test files, the stop is blocked as a failure;
- the check runs longer than `THRONG_HOOK_TIMEOUT` (540 s by default; the hook stops the check);
- throng's output cannot be read;
- the hook's input is malformed;
- the hook cannot save its state, so it could not count blocked stops;
- the hook itself fails.

When nothing changed, the hook prints nothing and does not run throng.

## Turn it off

- **For one session or project:** set `THRONG_HOOK_DISABLE=1`. In Claude Code, use the `env` block of `.claude/settings.json` or `~/.claude/settings.json`: `{"env": {"THRONG_HOOK_DISABLE": "1"}}`.
- **Claude Code:** run `/plugin disable throng@throng`. This also turns off the plugin's commands and MCP tools. Setting `"disableAllHooks": true` in settings turns off every hook.
- **Codex:** run `node "$HOME/.codex/hooks/throng-stop.mjs" uninstall-codex` (the same line works in a POSIX shell and in PowerShell; if you set `CODEX_HOME`, use that folder in place of `$HOME/.codex`), or disable the two hooks in `/hooks`.

## Settings

| Variable | Default | Effect |
| --- | --- | --- |
| `THRONG_BIN` | `throng` on PATH | The throng executable (or a `.js`/`.mjs` script run with Node). |
| `THRONG_HOOK_DISABLE` | unset | `1` turns the hook off. |
| `THRONG_HOOK_MAX_BLOCKS` | `3` | Blocked stops per session before stops are allowed again. |
| `THRONG_HOOK_TIMEOUT` | `540` | Seconds before the check is stopped and the stop is allowed. The plugin and the Codex installer give the hook 600 s. |
| `THRONG_HOOK_PROFILE` | the default profile | Check profile to run, for example a faster `check` profile in a large Rust workspace. |
| `THRONG_HOOK_STATE` | the plugin's data folder, else `$XDG_STATE_HOME/throng/stop-hook` (`~/.local/state/throng/stop-hook`), or `%LOCALAPPDATA%\throng\stop-hook` on Windows | Where the per-session state (the turn-start tree and the block count) is kept. The hook uses the folder only if it is yours (on Linux and macOS: owned by you and not a link) and keeps it private; otherwise it blocks no stop and says it could not save its state. |

## Check it yourself

`throng check --json` prints the result the hook reads: one JSON object with `ok`, `profile`, `summary`, `units` (each with `failing` test names and `output_tail`), `source`, `command` and, when the check's runner could not start, `unavailable`. It exits 0 when the check passed, 2 when it failed, and 1 on error. The hook's tests, including one against the real CLI, are in [stop-hook.test.mjs](../stop-hook.test.mjs).
