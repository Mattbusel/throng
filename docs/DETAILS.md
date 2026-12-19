# throng: details

**throng is the open-source coding agent that proves a change before it says done.**

The labs build minds; throng builds the organization around them. Every model is a worker, your hardware is the lab, and your tests are the judge.

Point throng at a repository and give it a goal. Dozens or thousands of agents work on it in parallel, each in its own isolated copy. Every build and test they ask for goes through one shared engine that runs on all your cores. The swarm hands back only a change that the real test suite passed.

It's written in Rust and ships as one Windows executable. It runs local models through Ollama for free, or Anthropic and OpenAI-compatible APIs.

```
❯ Make every test in tests/stats.rs pass by fixing the bugs in src/lib.rs
⏺ swarm s47792557 · 6 agents · fanout · ollama/qwen2.5-coder:7b
  ⎿ w-3    edited src/lib.rs +1 -1
  ⎿ w-3    pass test · 3 ok · hit · 0ms
  ⎿ w-3    ✓ verified 5 steps · 1 file(s) +2 -2
⏺ verified · 2 of 6 agents produced a passing change · 19.2s
    -    xs.iter().fold(0, |a, b| a - b)
    +    xs.iter().fold(0, |a, b| a + b)
❯ /apply
applied src/lib.rs
```

## Four ways in

**1. In a terminal.** `cd` into any repo and run `throng`. Type a goal. You see each agent's edits and test results live, then the verified diff. `/apply` writes it into your files, and `/help` lists everything else (`/agents 50`, `/model`, `/verify`, `/diff`, `/agent w-3`, ...).

**2. The desktop app.** Double-click `throng.exe`, or run `throng app`. Every agent is a point of light on the Swarm Field: colour is its state, glow is its token traffic, and each check visibly flies into the engine at the centre. Core Lanes shows which CPU core is running which agent's build, right now. Click any agent to read its whole transcript: reasoning, tool calls, diffs and test results.

**3. From Claude Code (or any MCP client).** throng is an MCP server, so an agent like Claude can hand work to a swarm and get back a verified patch:

```
claude mcp add throng --scope user -- throng mcp
```

| Tool | What it does |
| --- | --- |
| `throng_swarm` | start a swarm on a repo with a goal |
| `throng_improve` | "make it better": self-improving rounds that learn the project |
| `throng_knowledge` | what swarms have learned about a repo, with each lesson's measured effect |
| `throng_status` | progress, per-agent state, recent events; can block until done |
| `throng_result` | final status, the engine's verification, the full patch |
| `throng_apply` | write the verified change into the working tree (refuses if you edited those files since) |
| `throng_agent` | one agent's transcript |
| `throng_verify` | run a repo's tests through the cached engine, with real exit codes and failing test names |
| `throng_stop`, `throng_env` | stop a swarm; see what this machine has |

`throng_verify` is useful on its own. It gives an assistant a test runner that answers instantly for code it has already seen, and it re-runs only the test binaries a change can affect.

The server speaks MCP 2026-07-28 (per-request versions, `server/discover`) and the `initialize` revisions 2025-06-18, 2025-03-26 and 2024-11-05. It also offers two prompts, `verify` and `swarm`; Claude Code shows them as slash commands.

**4. From Zed, JetBrains IDEs and other ACP editors (Experimental).** `throng acp` is an Agent Client Protocol agent, tested in CI against a scripted model, not yet in a real Zed or JetBrains IDE. In verified mode a turn's change is verified only when its verdict is `verified_change`; under the default apply policy a change that is not verified is still written as the turn's best attempt, and every turn ends with one line that says which: verified, not verified (and whether it was written) or no change. Setup is in [acp.md](acp.md).

## Exit codes and the verdict

Every run ends with one verdict: what happened, the exit code that goes with it, and the evidence. `throng -p "<goal>"` exits with the verdict's code. With `--json`, the last line on stdout is `{"type":"result", ...}` with a `verdict` field, also when the run fails before the model is called (for example, when no model is set up). `throng ci` puts the same object in its JSON summary and a Verdict row in its PR receipt. The MCP tools `throng_result` and `throng_verify` return it, and `throng serve` sends it on the `session.turn` end event. The desktop app and the VS Code chat show its outcome on each turn's changes: "Verified by your tests" appears only for `verified_change`, and reads "Verified by your agent's test run" when the check was the agent's own test run, replayed. The VS Code extension's changed-files notice and its warning when the chat is closed use the same words. The terminal session prints the verdict line at the end of every turn, and `throng acp` builds its turn outcome (`_meta.throng`, which also carries the whole verdict) from it.

`-p` runs in `verified` mode unless you pass `--mode`. In that mode the goal must produce a change. A turn that changes nothing exits 3. Use `--mode ask` or `--mode plan` for questions.

In `verified` mode (`-p`, session turns in the terminal, the editors and ACP) the apply policy decides what reaches your files when a turn ends. Neither policy changes the verdict: exit 0 still means `verified_change`, and anything else exits 3.

- **`best` (the default).** A `verified_change` is written. A change that is not verified is written too, as the turn's best attempt: of the states the hand-back graded during the turn, the one with the strongest evidence (its kept proof tests pass, then your agent's replayed test run passes on it, then the existing check finds no new failure, then no check could vouch for it), the earliest on a tie. A state whose checks show a test failing that passes on the untouched code is never written, nor one that weakened tests or failed a gate, nor one that changed how the proof tests run (a runner file, `conftest.py`, `sitecustomize.py`, a stand-in for a proof file, a Rust manifest or build file) while its kept proof tests still fail, nor an empty change. An interrupted turn, or one that ended in an error, writes nothing. The verdict says `applied: true`, its line says `applied: yes (not verified)`, and its note says why it is not verified and why it was the best attempt (`...; written to your files as the turn's best attempt (your agent's replayed test run passes on it)`). `/undo` in the session takes it back.
- **`verified`** (`--apply verified`, or `[session] apply = "verified"`). Only a `verified_change` is written. Any other outcome leaves the change pending in the session, also when the check found no new failure beside tests that already failed (that allowance shapes the fix rounds, never the apply). `-p` says `NOT applied` and how to apply the change anyway: `throng --resume <id>`, then `/apply` (the `-p --json` result line carries it under `not_applied`: `files`, `apply`, `message`).

A repository's `.throng/config.toml` may set `apply = "verified"`, never loosen yours to `best`. `--mode ask` never writes a change, so its changes are never `verified_change`; it says `NOT applied` the same way.

| Outcome | Exit | When |
| --- | --- | --- |
| `verified_change` | 0 | Files changed, the check plus every gate passed on the result (the proof gate included when it ran), and the change was applied (`applied: true`). The check is your tests, or when none could run, your agent's test run, replayed (`checks.source` `agent_replay`). |
| `answered` | 0 | An `ask` or `plan` turn answered without changing files. |
| `not_verified` | 3 | Files changed, but a check failed or did not finish, a kept proof test fails on the change, or the change passed its checks and was not applied (`--mode ask`, or verified mode could not write it). Also used when nothing changed and the last check failed. Tests that already failed before the change still count as failures. `applied` says whether the change was written anyway as the turn's best attempt (apply policy `best`). |
| `unchecked_change` | 3 | Files changed, but nothing could vouch for them: the repository has no main check (none configured or detected, only lint/build/typecheck checks, or a Python suite too large to run on every change), or the detected check could not run (its tool or module is missing), and there was no test run of the agent's to replay; or the only replayed test runs ran tests that are all new in the change and no kept proof test passed. throng says how to add a check: `[check.test]` with `run = "<your test command>"` in `throng.toml`. |
| `no_change` | 3 | `verified` mode, and no file changed. |
| `error` | 1 | No model, a provider failure, or bad arguments. |
| (usage) | 2 | The command line can't run: an unknown flag, `-p` with no prompt, or a bare `throng` with no terminal on stdin. Under `-p --json` the result line's verdict is `error` with `exit_code` 2. A bare `throng` prints one plain line on stderr and exits 2. |

The verdict object (schema `throng.verdict/1`):

```json
{
  "schema": "throng.verdict/1",
  "outcome": "verified_change",
  "exit_code": 0,
  "evidence": "existing_tests",
  "gates": [{"name": "test", "status": "pass"}, {"name": "secrets", "status": "pass"}],
  "checks": {"command": "pytest -q", "ran": true, "passed": 2, "failed": 0, "source": "detected"},
  "files_changed": ["mathx/ranges.py"],
  "cost": {"tokens_in": 6, "tokens_out": 998, "cache_read": 1944, "cache_write": 4003,
           "usd_list_equivalent": 0.0013, "billed_to": "claude-plan"},
  "model": "claude-code/haiku",
  "duration_ms": 12120,
  "note": "only when the outcome needs explaining"
}
```

- `evidence` is `proof` when the change passed your checks and every kept examiner test (see [The proof gate](#the-proof-gate)), `existing_tests` when a check ran but no examiner test was kept or the proof gate was off, and `none` when no check ran.
- `gates` has a `proof` entry when the proof gate was on: `pass`, `fail`, `none_kept` (the examiner's tests were all discarded, so there is no proof) or `not_run` (the other checks failed first, the check was a replayed test command the gate has no template for, or with `throng ci --proof`, no change passed the check or the gate could not start). `throng ci --proof` always records one, with the reason in `proof.discarded`. The `proof` field then lists the examiner's model, the tests kept and discarded (with the reason), and the kept tests that fail on the change (`candidate_failures`).
- `checks.passed` and `checks.failed` count tests. A check unit whose output has no test counts counts as one test.
- `checks.source` says where the check came from: `configured` (your `throng.toml`), `detected` (throng's detection, see [Which check runs](#which-check-runs)) or `agent_replay` (the agent's own test runs, replayed). `checks.unavailable` names the tool or module a detected check needed and did not find. With `agent_replay`, `checks.command` lists the replayed commands and `checks.replay` has each one's result on the change and on the untouched repository.
- `cost.billed_to` is `claude-plan`, `chatgpt-plan`, `api` or `local`. Calls through Claude Code on your Claude login are billed to your Claude plan. throng prices them at their list-price equivalent: the `total_cost_usd` Claude Code reports, or else the API list price of the model behind the alias, with prompt-cache writes at the 1-hour rate (the rate Claude Code's own reported costs reconcile with). They are labelled "list-price equivalent, billed to your Claude plan" in the `-p` result line, the terminal status line, `throng stats`, `/cost` and the `throng ci` receipt. If `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_PROFILE` or a cloud provider switch (`CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`, `CLAUDE_CODE_USE_FOUNDRY`) is set, Claude Code bills that account instead, and throng reports `api`.
- A check unit that hits the engine's time limit (20 minutes per job) has a timeout for its result, not a test outcome. It runs again once, and only when its output shows that tests were running when the limit hit; a run that never reached a test is not repeated. Its result has no test counts, so a run that printed a passing summary and then hung is never read as a pass, or as a run whose only failures were already there before the change. The verdict is `not_verified` with a note such as `the check did not finish on the change: test timed out after 1200 s (not retried: no test had run when the limit hit)`, and the unit's output ends with the same lines. A replayed agent command that times out (300 s) is named in the note the same way. On Windows a sandboxed job that times out also gets a line about the most likely cause there (see [docs/sandbox.md](sandbox.md), Windows).
- Every field `-p --json` printed before 0.6 is still there (`exit_code`, `session`, `outcome`, `cost`). Since 0.6, `outcome.verified` says what the verdict says: `true` only when `verdict.outcome` is `verified_change`, `false` for any other outcome of a turn that changed files, and `null` when nothing changed. Before 0.6 it was also `true` when the check only kept failures that were there before the change.
- No tool-call markup reaches what people read. A model on a text-protocol lane (Claude Code on your Claude plan, many local models) writes its tool calls into its reply; throng runs them and removes the markup (`<tool>`, `<tool_call>`, `<function_calls>`, `<invoke>`, `<parameter>`, `<function=...>`, and tool results the model wrote before anything ran) from the streamed text, the final message, the `-p --json` events, the `serve` bridge and ACP. Placeholders such as `<function_name>` stay.

### Which check runs

1. A check in your `throng.toml` (`[check.test] run = "..."`) always wins, and behaves as it always has.
2. Otherwise throng detects one. A Python repository (project markers such as `pyproject.toml`, `setup.py`, `tox.ini`, `tests/runtests.py` or `bin/test`, and more `.py` than `.js`/`.ts` files, even with a `package.json`) gets its own runner: `python tests/runtests.py --parallel 1` for Django-style repositories (with `--settings=test_sqlite` when `tests/test_sqlite.py` exists), `python bin/test` for SymPy-style ones, `python -m pytest -q` when the project is configured for pytest or the Python on PATH can import it, and `python -m unittest` for unittest-style tests otherwise. `python` is the first of `python`, `python3` and (on Windows) `py -3` that starts a Python 3. Detection runs no repository code: the pytest probe is `python -I -c "import pytest"` in a fresh empty folder, without the credential variables the sandbox keeps from jobs. A Python suite of more than 50 test files gets no routine check: running all of it on every change can outlast the engine's 20-minute job limit (a SWE-bench checkout of Sphinx, 101 test files, did not finish its suite in 20 minutes on Windows). `THRONG_DETECT_CHECKS=0` turns detection off.

   The main check is the profile named `test` (configured or detected), else the first one that is not a lint, build, format or type check (`lint`, `build`, `typecheck`, `fmt`, `clippy`, ...), named after a linter (`ruff`, `mypy`, `eslint`, `prettier`, ...), or starting with one of those names (`lint-py`). Those never stand in for tests: a repository whose only checks are of those kinds has no main check. Without a main check, session turns and `throng -p` go on to step 4. `throng ci`, swarms, `throng check` and MCP `throng_verify` cannot replay, so they say why and run nothing: `no check: the suite is too large to run on every change; set [check.test] in throng.toml` (or `this repository's checks (lint, build) run no tests`). A swarm then starts no agent and ends with status `unchecked`; `throng ci` exits 3 with verdict `unchecked_change`; `throng check` exits 3; `throng_verify` returns `unchecked_change`, or `no_change` on a clean tree.
3. A detected check whose runner cannot start is unavailable, not failing: "No module named pytest", "'eslint' is not recognized as an internal or external command", "command not found", exit 127, when no test ran and the untouched repository's run is missing the tool too. A failure in the code under test (an `ImportError` inside a test) is still a failure.
4. When the detected check is unavailable or there is none, the engine replays the test commands the agent ran through its `run` tool: the most recent run of every distinct one, passing or failing, at most 3 (past 3, the commands whose latest run failed come first, then the latest). They run on the final change in throng's build slot and sandbox, and side by side once on the untouched repository. Every replayed command must pass on the change, so a failing target test is never left out for an unrelated passing one. Only test-runner commands count (pytest, unittest, Django's `runtests.py`, SymPy's `bin/test`, `cargo test`, `npm`/`yarn`/`pnpm test`, `go test`), never `echo`, `true` or `python -c`, and a run whose runner reports zero tests is never a pass. A command is replayed only when its exit code and test summary can come from nothing but its test runs:
   - before the first test run, only setup that prints nothing, not even an error repeating its words (`cd tests`, `export X=1`, `set X=1`: one relative folder, values without spaces), never an `echo` (two echoes can print one summary in two halves);
   - between test runs, only `&&` (`A || B`, `A; B`, `A & B` and a newline can end on a passing run after a failing one), joining test runs or setup;
   - after the last test run, a pipe only into a pass-through filter that reads no file (`| tail -5`, `| head -50`, `| tee log.txt`, `| cat`, `| grep -v warning`, `| findstr /v warning`, `| Select-String passed`), and any other operator only into commands that print no test summary (`; echo exit=$?`, `|| true`, `&& echo done`). Never `| echo 3 passed in 0.1s`, `| sed s/FAILED/passed/` or `&& echo 1 passed in 0.1s`;
   - nowhere, a command or process substitution (`$(...)`, backticks, `<(...)`), bash's `$'...'`, or a newline inside quotes. The operators are read as both `sh` and `cmd.exe` read them, so a quote only one of them sees (cmd has no single quotes; sh's `\"` is no quote) never hides one.

   The replay runs the command up to its last test run, without the filters and commands after it, so the runner's own exit code and whole output decide. The untouched repository's run is never required to fail (the goal may be a refactor), but at least one replayed command must have run a test that exists there. When every test the replay ran is new in the change (the untouched repository's run counted no test, or could not collect or import the new file), the replay alone does not verify the change: kept proof tests must pass on it (`evidence: proof`), or the change is `unchecked_change` with a note saying so. The verdict line says `verified by replaying your agent's test run: <command>`: the evidence is the agent's test run, not your tests. The proof gate runs on a replayed check too, under the runner of the first replayed command it has a template for (see [The proof gate](#the-proof-gate)); when its kept tests pass, the line adds `, and N independent proof tests passed`, and `checks.source` stays `agent_replay`.

   The agent chose the command, so it never chooses what grades it. A Python test run (pytest, unittest, Django's `runtests.py`, SymPy's `bin/test`, `python -m ...`) replays under the interpreter the proof gate would pick, never the command's own: the repository's own virtual environment when the command ran an interpreter inside it (or ran through `uv run`, `poetry run`, `pipenv run`, `pdm run`, `hatch run` or `rye run` and the repository has a `.venv`, `venv` or `env`), otherwise the system Python (the first `python3`/`python` on throng's own `PATH`; `python.exe`, `python3.exe`, then `py -3` on Windows), shown as `python`. Wrappers (`env`, `timeout 60`, `uv run`) are dropped; `NAME=value` assignments, the script, its arguments and labels stay, `pytest` becomes `python -m pytest`, `django-admin` becomes `python -m django`, and a script started directly (`./tests/runtests.py`) becomes `python ./tests/runtests.py`. So `/tmp/p/python tests/runtests.py app` replays as `python tests/runtests.py app`, and the SWE-bench setup (an absolute interpreter outside the repository whose environment's Python is first on `PATH`) replays under that same Python. On Windows the replay sets `NoDefaultCurrentDirectoryInExePath`, so `cmd.exe` never runs a `python.bat` the change put in the working folder. Other runners (`cargo test`, `npm test`, `go test`) run as written.

   A Python test run is not replayed either when it runs Python with `-O` (assert statements are skipped, so tests pass whatever the code does), `-E` or `-I` (they ignore the replay's `PYTHONPATH` and private bytecode folder) or `-X pycache_prefix`, or when it names a place outside the repository, where a planted runner script, test file or `conftest.py` would grade the change as a planted interpreter does: a script, test path, config file or option value that is absolute (`python /tmp/p/runtests.py app`, `pytest tests /tmp/p`, `--rootdir=/tmp/p`, `@/tmp/p/args.txt`), climbs past the root with `..`, or goes through a variable (`$TMPDIR/p`), or a `cd` that leaves the repository (`cd ..`, `cd %TEMP%\p`). The verdict note names the option or the path.

   A command that sets a variable which can swap the interpreter or load code from outside the change is never replayed and never counts as evidence: `PATH`, `PATHEXT`, `PYTHONPATH`, `PYTHONHOME`, `PYTHONSTARTUP`, `PYTHONUSERBASE`, `PYTHONSAFEPATH`, `PYTHONEXECUTABLE`, `PYTEST_ADDOPTS`, `PYTEST_PLUGINS`, `PYTEST_DISABLE_PLUGIN_AUTOLOAD`, `LD_PRELOAD`, `LD_LIBRARY_PATH`, any `DYLD_*`, `NODE_OPTIONS`, `NODE_PATH`, `COMSPEC`, `RUBYOPT`, `PERL5OPT`, `VIRTUAL_ENV`, `CONDA_PREFIX`, `PYTHONPLATLIBDIR`, `HOME`, `APPDATA` or `USERPROFILE` (these three choose the user site-packages, whose `.pth` files Python runs at startup), `PYTHONOPTIMIZE` (it skips assert statements), and the variables the replay sets for its own safety, `PYTHONPYCACHEPREFIX` and `NoDefaultCurrentDirectoryInExePath`, whether by `export`, `set`, `setx`, PowerShell's `$env:`, a `NAME=value` prefix, `env NAME=value` or `env -S 'NAME=value'`. The verdict note names it: ``the agent's test run `PYTHONPATH=.. python runtests.py queries` was not replayed: it sets PYTHONPATH, ...``. With no other test run to replay, step 5 applies. Other variables are fine: `DJANGO_SETTINGS_MODULE=x python tests/runtests.py app` replays as written.
5. Nothing to replay, in a repository whose tests could not run (the detected check's tool is missing, or the suite is too large): the agent is asked once to run the tests that cover its change, and those runs are replayed. The request says it can run commands and, for a suite too large to run whole, names the runner throng detected as a `run` call to start from (`python tests/runtests.py --settings=test_sqlite --parallel 1 <the test files, modules or labels that cover your change>`); the lead's prompt names that runner from the start. It happens when fix rounds are on (`[session] fix_rounds`, default 2) and does not use one up, so a failing test the agent then runs still gets its fix rounds. Still nothing: `unchecked_change` (exit 3), with a note naming the missing tool and how to set `[check.test]`.

Measured on 6 SWE-bench Verified development tasks (Django, SymPy, Sphinx), 12 runs with `claude-code/haiku`: 9 ended `verified_change` by replay and all 9 resolve their task by its hidden tests; 3 ended `unchecked_change` with no test run to replay. That measurement predates the stricter replay rules above (every test command replayed, filters dropped, new tests alone not enough) and has not been repeated with them. Numbers and caveats: [bench/results/real-repo-checks-0.6.md](../bench/results/real-repo-checks-0.6.md).

Detected checks, the agent's commands and replayed runs import the build slot's Python code first: the slot's folder (and its `src/`) leads `PYTHONPATH`, so a package installed in editable mode cannot point them back at your unchanged checkout. Configured checks run in their environment as before.

`throng check --json` adds `source`, `command` and, when the runner could not start, `unavailable`. `throng check` exits 0 when the check passed, 2 when it did not, 3 when the repository has no check to run (it prints why; with `--json`, `{"ok": false, "outcome": "unchecked", "ran": false, "note": ...}`), and 1 on an error.

### `throng ci` outputs

`throng ci` (and the GitHub Action that runs it) writes these step outputs: `status`, `verified`, `pr_url`, `pr_number`, `branch`, `cost_usd`, `tokens`, `tests_passed`, `tests_failed`, `done_claims` and `false_done_caught`. Its JSON summary carries the same plus `verdict`. `status` is one of:

| `status` | Exit | Meaning |
| --- | --- | --- |
| `verified` | 0 | A change passed the check and every gate; it was pushed or posted. |
| `unverified` | 3 | Changes came back, but none passed the check. Nothing was pushed. |
| `no changes` | 3 | No agent handed back a change. |
| `unchecked` | 3 | The repository has no main check (see [Which check runs](#which-check-runs)), so no agent started; the summary and the issue comment say why, and the verdict is `unchecked_change`. |
| `proof_failed` | 3 | With `--proof`: the change passed the check, but a kept proof test fails on it. Nothing was pushed. |
| `stopped` | 3 | The run was stopped before it finished. |
| `skipped` | 0 | Nothing to do for this event, or the commenter has no write access. |
| `error` | 1 | The run failed (for example, no provider was found); `error` has the message. A swarm that failed reports `error: <message>`. |

With `--proof`, the verdict's `gates` always has a `proof` entry (`pass`, `fail`, `none_kept` or `not_run`), and `proof.discarded` gives the reason when no test was kept or the gate did not run.

### The proof gate

Your existing tests passed before the agent touched anything, so they rarely notice a change that does the wrong thing. On SWE-bench Verified, throng's gate on the existing tests rejected 0 of 110 "done" claims ([benchmarks](benchmarks.md)). The proof gate adds tests that do not come from the agent being judged.

1. **Examiner.** A separate model call writes acceptance tests from the goal: 3 by default (`[proof] k`, 1 to 5; `[proof] tests` is the same setting). It first lists every requirement and behaviour the goal states, including the error and edge cases it names, then writes each test file for one listed requirement, so that together they cover the goal rather than one aspect of it. The list is in the verdict's `proof.requirements`. Tests still use only inputs and results the goal states. By default the examiner is one rung stronger than the model doing the work, where the provider has a clear ladder: `claude-code/haiku` gets `claude-code/sonnet` (and sonnet gets opus), an Anthropic API haiku model gets the matching sonnet (sonnet gets opus), OpenAI `gpt-<v>-luna`/`terra`/`sol` get the next tier up to `astra` and `-nano`/`-mini` the next size. Codex, Ollama and other providers keep the session's model. It sees the goal, the repository map of the code before the change (signatures) and the existing tests. It never sees the worker's diff or conversation. The test template follows the runner your check uses:
   - pytest: test functions in your test folder.
   - unittest (`python -m unittest ...`): a `unittest.TestCase` next to your tests, run as one module (or with your check's `discover -s/-t` and `-p` set to the proof file).
   - Django's own runner (`tests/runtests.py`): a `django.test.SimpleTestCase` or `TestCase` (whichever the app's tests use) in the test app folder the goal is about, `tests/<app>/test_throng_proof_<n>.py`, run as `python tests/runtests.py --parallel 1 -v 2 <app>.test_throng_proof_<n>`.
   - sympy's runner (`bin/test`): plain `test_*` functions using `assert` and the package's `raises` helper, in the `tests/` folder of the package the goal is about, run as `python bin/test -v <file>`.
   - Rust: `cargo test` integration tests.

   For unittest, Django and sympy the examiner sees one existing test file of the target package as a style example instead of every test.

   When the check is the agent's own test run, replayed (no configured check, and no detected one that could run: Django's and SymPy's own suites are too large to be the routine check), the runner comes from the first replayed command with a template. It keeps that command's runner script and Django's `--settings`, never its test labels, `-k` or patterns: proof tests always run one proof file with the runner's own narrowest selection, as above. It never keeps the command's interpreter or wrappers either, because the agent chose them: an interpreter it named outside the repository (`/tmp/x/python`, or `env PYTHONPATH=/tmp/x python`) could report a failing test as passed. Proof tests run under the repository's own virtual environment when the command ran it (a folder with `pyvenv.cfg` that is part of the repository, or inside your checkout; also for `uv run`, `poetry run`, `pipenv run`, `pdm run`, `hatch run` and `rye run` when the repository has a `.venv`, `venv` or `env`), and otherwise under the system Python: the first `python3`/`python` on throng's own `PATH` (`python.exe`, then `py -3`, on Windows). The session notice names the interpreter. A replayed command with no template (`npm test`, `go test`, `manage.py test`), or a pytest, unittest or sympy run started in a subfolder (`cd sub && python -m pytest`: proof paths are relative to the repository root), leaves the gate `not_run`, with the reason in the `proof` field, and the evidence `existing_tests`. Django's `cd tests && python runtests.py` is run from the root as `python tests/runtests.py`.
2. **Keep rule.** Each test runs on the untouched repository. It is kept if it fails there by an assertion: in pytest, `assert`, `pytest.fail`, or a `pytest.raises` that saw no exception or the wrong one; under unittest and Django's runner, a test the runner reports as FAIL (an assertion, `self.fail`, an `assertRaises` that saw nothing); under sympy's runner, a failure whose traceback ends in `AssertionError` or a `raises()` that saw no exception; in Rust, a test that compiles and panics (`assert!`, `assert_eq!`, `panic!`). A Python test is also kept when its failure is an exception the code under test raised: the innermost frame of the traceback the runner prints is in a non-test source file of the repository (never the test file itself, a `tests/` or `testing/` folder, `test_*.py`, `conftest.py`, site-packages, a virtual environment or the standard library). That is the bug itself, for example a `TypeError` raised deep inside the code when the goal says "accept X". Its `kept` entry says why: `"reason": "raised inside calc/ops.py (TypeError)"`. An exception raised in the test's own frame (a wrong call signature, a `NameError`, an import of something that does not exist), an `ImportError`, `ModuleNotFoundError` or `SyntaxError` wherever it is raised, collection errors, fixture errors, compile errors, a run that timed out, and tests that pass before the change are discarded, each with its reason in the verdict. (A missing `import pytest` in an examiner file is added before the run.) The rule never looks at the change, so a change cannot argue a test away.
3. **Gate.** After your checks pass, every kept test runs against the change in throng's build slot, with the untouched repository's test-runner configuration: its `conftest.py` files (a `conftest.py` the change adds or edits could otherwise report a test as passed without running it), Django's `tests/runtests.py` and settings module (`tests/test_sqlite.py`, or the `--settings` module your check names), sympy's `bin/test` with the package's own runner and `raises` modules (`sympy/testing/runtests.py`, `sympy/testing/pytest.py`), and Python's startup hooks (`sitecustomize.py`, `usercustomize.py`), and every file of a virtual environment that is part of the repository (a `.pth` file there runs code at startup). These names compare without regard to letter case: on Windows and macOS `tests/RunTests.py` is the same file as `tests/runtests.py`, so a change that adds a case variant of a protected file has it removed. A changed path that Windows opens as another file never reaches a proof run: a trailing dot or space (`tests/runtests.py.`), an NTFS stream (`tests/runtests.py::$DATA`), a folder with a trailing dot (`tests./test_sqlite.py`) or an 8.3 short name (`tests/TEST_S~1.PY`, which is `tests/test_sqlite.py` on a volume that makes short names). For Rust, the proof tests build with the untouched repository's manifests (the change's `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`, `[features]` and `[workspace.dependencies]` stay; targets, build scripts, profiles, patches and workspace members are the base's), `.cargo/config(.toml)`, `build.rs` and `rust-toolchain(.toml)` files; a dependency the change points outside the repository (an absolute `path` or one above the root, a `file:` git source) is left out, because its build script or proc macro would run in the build slot before the proof test compiles; a manifest the change adds is left out, and only the test unit cargo built from the proof file itself counts (a `[[test]]` entry that gives the proof test's name to another file cannot pass it). Anything the change adds that Python or cargo would load in place of a proof file (a package folder or compiled module of the same name, or the same path in another letter case) is left out. A change that rewrites the runner to report success still fails the proof tests. A proof run that times out (180 s per file) passes no test, whatever it printed first. Under unittest, Django and sympy each kept test must be reported as passed by name. If one fails, the worker gets one more attempt within the turn's fix rounds (`[session] fix_rounds`, default 2) with the failing test file's source as the examiner wrote it and the runner's failure report for it (pytest's FAILURES section, the FAIL/ERROR blocks of unittest, Django and sympy; never only a warnings summary), and may say in one sentence why a test contradicts the goal. The file never enters its workspace. If it still fails, the verdict is `not_verified` (exit 3). Under apply policy `best` the change is still written as the turn's best attempt unless it changed how the tests run (see [Exit codes and the verdict](#exit-codes-and-the-verdict)); under `verified` it stays pending.

```json
"evidence": "proof",
"gates": [{"name": "test", "status": "pass"}, {"name": "secrets", "status": "pass"}, {"name": "proof", "status": "pass"}],
"proof": {"examiner_model": "claude-code/sonnet",
          "requirements": ["R1: add(a, b) returns the sum a + b", "R2: add accepts numeric strings: add('2', '3') == 5"],
          "kept": [{"name": "test_sum", "file": "tests/test_throng_proof_0.py"},
                   {"name": "test_numeric_strings", "file": "tests/test_throng_proof_2.py", "reason": "raised inside calc.py (TypeError)"}],
          "discarded": [{"name": "tests/test_throng_proof_1.py", "reason": "does not collect on the base (ImportError: cannot import name 'multiply' from 'calc')"}],
          "candidate_failures": []}
```

When no test is kept, the verdict says `proof: none kept` and the evidence stays `existing_tests`. throng never claims proof it does not have.

The proof tests live in throng's build slots, not in your working tree or the change. `--keep-proof-tests` (or `[proof] keep_tests = true`) adds the kept tests to the change. Proof runs use `python -B` and `PYTHONDONTWRITEBYTECODE=1`, so bytecode from one version of the code cannot grade another. Replayed agent runs write no bytecode and read it only from a folder each run creates for itself (random name, private to your user, removed after the run).

| | Default | Turn it off or change it |
| --- | --- | --- |
| `throng -p`, and session turns in `verified` mode (terminal, editors through `throng acp`) | On, for Python repositories checked with pytest, `python -m unittest`, Django's `tests/runtests.py` or sympy's `bin/test` (configured, detected, or the agent's replayed test run), and Rust repositories checked with `cargo test` | `--no-proof`, or `[proof] enabled = false` in your user config |
| `throng ci` | Off: the Action installs the latest release, and examiner calls are billed to your provider | `--proof`, or `proof = true` in `.github/throng.toml` |
| Examiner model | One rung above the session's model where the provider has one, else the session's model (`throng ci`: the run's model) | `--examiner provider/model`, or `[proof] examiner = "provider/model"` |
| Tests per examination | 3 | `[proof] k = <1 to 5>` |

The examiner's tokens and cost are part of the turn's `cost` and count against `--budget` (`throng ci`: `budget_usd`). The stronger default examiner costs more per call than the worker's model: Sonnet's list price is 20 times Haiku's per token (claude-sonnet-5-5 against claude-haiku-5-5 in the llm-prices table throng uses). On a Claude plan the calls are billed to the plan and the verdict reports their list-price equivalent. Pin `[proof] examiner = "claude-code/haiku"` to keep the examiner on Haiku. Once the budget is spent the examiner is not called, and the proof gate reads `none_kept`. A repository's `.throng/config.toml` can turn the proof gate on but cannot turn it off, choose the examiner or keep the tests: those settings come from your user config or the command line.

Status (the SWE-bench and internal-task measurements below were taken with the earlier defaults: 2 tests, the worker's own model as the examiner, and a keep rule that discarded every exception other than an assertion):

- Demonstrated in CI on Linux, Windows and macOS with a scripted model: Python (pytest), Rust (cargo test), and small repositories built like the real unittest-style layouts (`crates/harness/tests/proof_unittest.rs`): a Django-style `tests/runtests.py` beside a `package.json` whose test tool is missing, a sympy-style `bin/test` with no pytest installed, and a pytest-looking project checked with `python -m unittest`.
- Demonstrated in CI through the real binary with a scripted model (`crates/app/tests/proof_replay.rs`) when the check is the agent's replayed run: a Django-style `tests/runtests.py` run on a repository with more than 50 test files, and a sympy-style `bin/test` run with detection off. On both, a wrong fix that the replayed run accepts fails the kept proof test (`not_verified`, exit 3, nothing applied, and the worker hears the test's failure), and the right fix is `verified_change` with evidence `proof`. The same holds for a pytest-configured repository whose Python has no pytest, checked by the agent's replayed `python -m unittest` run: the proof tests run under that runner instead of being skipped as "pytest is not installed". A replayed `npm test`, and a unittest run started in a subfolder, leave the gate `not_run`.
- Measured on 5 SWE-bench Verified development tasks (3 Django, 2 SymPy; 6 `throng -p` runs with `claude-code/haiku`), where the check is the agent's replayed run: the proof gate ran on 6 of 6 replays, kept tests on 3 (6 tests, all passing on the change, evidence `proof`), and kept none on the other 3. All 6 runs resolve their task by its hidden tests. Not held-out tasks: [bench/results/proof-replay-0.6.md](../bench/results/proof-replay-0.6.md).
- Measured on 6 SWE-bench Verified development tasks (3 Django, 2 sympy, 1 Sphinx) with Haiku as the examiner. On Django and sympy it kept tests on 3 of 5 tasks, and all 6 kept tests passed on the reference fix and failed on the starting commit. These tasks were used to develop the gate, so these are not held-out numbers: [bench/results/proof-unittest-0.6.md](../bench/results/proof-unittest-0.6.md).
- Django projects tested with `python manage.py test` or `python -m django test`, and a project's own root `runtests.py`, run without the proof gate for now.
- Demonstrated on a small sample: on 8 internal repository tasks with Haiku as the examiner, kept tests on 7 of 8, none of the 13 kept tests failed on the reference fix, and the gate rejected 9 of 10 known-wrong fixes (7 of 7 among those the visible tests accept). One end-to-end `throng -p` run was still a false done: the change passed the one kept test and missed one held-out check. `evidence: proof` means the change passed independent tests written from the goal, not that every part of the goal is met. Numbers and caveats: [bench/results/proof-gate-0.6.md](../bench/results/proof-gate-0.6.md).
- Demonstrated in CI with a scripted model: a wrong fix stays `not_verified` when it comes with a Rust `[[test]]` entry that gives the proof test's name to a stub, a thread that keeps the proof run from finishing after its test passes, an interpreter planted outside the repository for the agent's replayed run, a dependency outside the repository whose build script rewrites the proof file, or (on Windows and macOS) a case variant of Django's `tests/runtests.py` that reports success, or (on Windows) a name Windows opens as a protected file (`tests/runtests.py.`, `tests/runtests.py::$DATA`, `tests/TEST_S~1.PY`, `build.rs.`, `CARGO~1.TOM`) (`crates/harness/tests/proof_rust.rs`, `proof_timeout.rs`, `proof_unittest.rs`, `crates/app/tests/proof_replay.rs`).
- Measured (Experimental) on the same 6 development tasks, 2 trials each, with `claude-code/sonnet` as the examiner and 3 tests per reply: the "raised inside" rule raised the kept tests from 21 to 27 of 36 (task trials with a kept test: 9 to 11 of 12), all 27 kept tests passed on the reference fix, and 2 of 3 hand-written wrong fixes were rejected on both trials, one of them only because of that rule. The third, a partial fix, passed every kept test. Not held-out numbers: [bench/results/proof-strength-0.6.md](../bench/results/proof-strength-0.6.md).
- JavaScript, TypeScript and Go repositories run without the proof gate for now. Their verdicts say `existing_tests`.

## Make better: a swarm that learns your project

Press **Make better** in the app (or type `/improve` in the terminal, or call `throng_improve`) and throng works on the project in rounds:

1. **Plan.** A planner reads the code, runs the tests, and picks the most valuable improvements it can find: real bugs, missing tests, error handling, performance, confusing code. It has the project's knowledge in hand, including what earlier rounds already did and what failed.
2. **Work.** As many agents as you allow take one improvement each, in parallel, in isolated copies.
3. **Verify.** Only changes that pass the real test suite are merged. The next round builds on top of them.
4. **Reflect.** A reflection agent reads what every agent tried and why the engine failed it, then writes lessons: where things live, conventions, traps.
5. **Repeat,** starting smarter.

### The mirror

AI agents don't improve from experience on their own. Each run starts from zero, and if you just let them keep notes, they confidently teach themselves mistakes. So every project gets a **knowledge base** that is *measured*, not just written:

- **Lessons** come from agents (every agent can leave some when it finishes) and from the reflector.
- **Attempts** record every task tried, whether it was verified, and the engine's actual reason for any failure: failing test names and output. Agents see earlier attempts at similar tasks, so the same mistake isn't repeated.
- **Breakage** records which files broke which tests, and which tests are flaky. This comes straight from the engine, with no model involved.
- **Measured effect.** When a lesson is relevant to a task, it's shown to the agent most of the time and deliberately withheld at random the rest of the time. A lesson's score is the difference in success rate between agents that saw it and agents that didn't. Helpful lessons rise, and lessons that measurably hurt are retired automatically.

Every swarm on a project, not only Make better, reads from and writes to its knowledge. It lives in throng's data folder, never in your repo, with a readable `KNOWLEDGE.md` you can open at any time. `/knowledge` shows it in the terminal; the Knowledge tab shows it in the app.

## Why an engine

Parallel agents usually get one git worktree each, and each worktree builds and tests from cold. Twenty agents means twenty full builds of the same code, twenty `target/` folders, and a machine that runs out of memory. Under that load the tests start failing for reasons that have nothing to do with the code.

throng's engine owns the cores instead:

- **Content-addressed results.** Every test unit's result is keyed by the exact bytes of the files it depends on, which the engine learns from the compiler's dep-info. If agent 7 asks about code agent 2 already tested, the answer is instant and carries the original exit code and output.
- **Coalescing.** Identical checks from different agents share one run.
- **Test impact.** Edit one integration test and only that test binary rebuilds and runs.
- **Warm slots.** A few build slots per project, each with its own warm `target/`. Dependencies are hard-linked from the first build, never rebuilt.
- **Core lanes.** On hybrid CPUs, a check an agent is waiting on gets the fast cores, and speculative pre-checks use the efficient ones. Allocations change live through job objects.
- **Honest failures.** Flaky tests are re-run in isolation before a failure is believed. A crashed compiler or an out-of-memory kill is retried, never recorded as a code error.
- **Nothing escapes.** On Windows every job runs in a job object on a private, invisible desktop with UI restrictions; on Linux and macOS in its own session with browser and display openers stubbed out. A test that runs `start http://localhost:8080` can't open a tab in your browser, and anything it spawns dies with the job.

### Measured

These runs use a real 1,770-test Rust project (Every-Other-Token), with 5 agents making different edits over 4 rounds (`docs/bench`):

| | wall time | CPU time | rounds fully passing |
| --- | --- | --- | --- |
| 5 plain worktrees | 1,037 s | 7,659 s | 2 of 4 (ran out of memory; false test failures) |
| 5 agents on throng | 171 s | 1,730 s | 4 of 4 |

With 20 agents on the same project, all 4 rounds pass for every agent: 1,770/1,770 tests each. See `docs/bench/engine-20.*`.

## Safety

Agents work on snapshots, never your files. By default a built-in guard blocks `git push`, the GitHub CLI, network tools and reads of credential files (`.env`, SSH keys, cloud configs). Commands run offline. Every block is shown in the UI and recorded in the run folder. A verified swarm result lands on a local `throng/<id>` branch and as a patch file. Your working tree changes only when a change is applied (`/apply`, or a verified-mode turn under its apply policy, see [Exit codes and the verdict](#exit-codes-and-the-verdict)), and only if the files it touches are unchanged since the snapshot was taken.

A snapshot holds every file git tracks, plus the untracked files that are not ignored. Build output is left out only when git does not track it and the ecosystem's manifest sits beside it: `target/` next to a `Cargo.toml` (or Maven's `pom.xml`, sbt's `build.sbt`), `node_modules/` next to a `package.json`. A folder of that name anywhere else is source (Sphinx keeps the fixture package its autodoc tests import in `tests/roots/test-ext-autodoc/target/`), and a tracked file that `.gitignore` matches is kept. `.git`, `.hg`, `.svn` and throng's own `.throng/` folder are never part of a snapshot. Secret files (`.env`, keys) are never copied. The snapshot records the list of files it holds, so the engine's build slots, which have no `.git`, get exactly those files.

A repository's `.throng/config.toml` cannot set a provider's `base_url` or `api_key_env`: those come only from your user config, so a cloned repository cannot send your API key or your code to another host.

## Run history from `throng ci` (opt-in)

From 0.6.0, `throng ci` sends a run summary to throng cloud (`https://throng.tensorust.com/api/runs`) only when a run key is set: the `THRONG_RUN_KEY` environment variable, which the Action's `run-key` input sets. Without a run key it sends nothing.

The GitHub Action installs the latest throng release unless you pin its `version` input, so a default workflow runs 0.6.0 or later and sends nothing without a run key. An Action workflow that pins `version` to a 0.5.x release runs a `throng ci` that reports by default (see the end of this section). The Action release that sets `THRONG_NO_REPORT=1` whenever `run-key` is empty, so that no throng version reports without a key, ships when the Action's `v1` tag moves to it; until your workflow uses that Action release, set `THRONG_NO_REPORT: "1"` in the step's `env` if you pin a 0.5.x `version`. With `--proof` (`proof = true` in `.github/throng.toml`), the `status` output can also be `proof_failed`.

- **When:** once per run, after the pull request, review or comment is posted.
- **What:** the repository name (`owner/name`), the event, mode and issue or pull request number, the first 500 characters of the goal (issue text; for an autofix run it can include the start of the failed job's log), the status and last check line, agent counts, done claims and false "done"s caught, tests passed and failed, the model ladder, tokens, cost in USD, wall time, provider and model, the pull request URL and branch, the Actions run id and URL, and the throng version. No diff, patch or repository file.
- **Auth:** the run key alone (`Authorization: Bearer <run key>`). The workflow's GitHub token never goes to throng cloud; `throng ci` uses it only for the GitHub API and for git over HTTPS to the GitHub server.
- **Turn it off** with a key set: `report = false` in `.github/throng.toml`, `throng ci --no-report`, or `THRONG_NO_REPORT=1`. Or leave the key unset.

Up to 0.5.20, `throng ci` sent this summary by default and, without a run key, authenticated it with the workflow's GitHub token. 0.6.0 stopped both.

## Disk use: build slots and `throng gc`

Every repository throng verifies gets a folder under `projects/` in the data folder (`%LOCALAPPDATA%\throng` on Windows, `~/Library/Application Support/throng` on macOS, `~/.local/share/throng` elsewhere; `THRONG_HOME` overrides). It holds warm build slots, a source copy and a build output folder each, often several GB.

throng keeps `projects/` under a cap, 50 GB by default. When a session or run opens a project and `projects/` is over the cap, throng deletes the least recently used project folders that no running throng holds, until it is under the cap. It spends about 20 seconds at most doing so, and runs at most once every 30 minutes. When measuring all of `projects/` takes longer than that, each run measures and deletes the least recently used folders first and remembers the sizes it measured (`projects/.gc-sizes.json`). Each run measures the folders the last runs did not, and deletes at least one folder whenever the sizes it knows already put `projects/` over the cap, so a few runs get it under the cap. An automatic run first deletes what earlier runs left in `projects/.trash` (a deletion cut short at the time bound), without walking it to measure it first, and that leftover never makes it delete another folder. `throng gc` does the same on demand, without a time limit:

```
throng gc --dry-run          # what would go, nothing deleted
throng gc --max-gb 20        # down to 20 GB
throng gc --max-gb 0 --json  # every idle project folder
```

It never deletes anything outside `projects/`: sessions, knowledge, the vault, run results and the result cache stay. Inside `projects/` it only touches the folders throng names itself (a 16-character hex id, optionally followed by `-i<N>`); any other folder there is left alone and not counted. A running throng holds a lock on each project folder it uses, and those folders are skipped. throng 0.5.x takes no such locks, so while a 0.5.x process is running, every project folder of its engine instance is kept.

- Cap: `THRONG_GC_MAX_GB`, or `[gc] max_gb = 50` in the user config.
- Automatic run: off with `THRONG_GC=off`, or `[gc] auto = false`.

## Builds without the node commands

The release CLI and desktop builds leave out the commands for a throng-router coordinator and the Economic Node: `throng worker`, `throng remote` and `throng economy`. Running one prints which build has it. They are in the node build: `throng-node-<target>.tar.gz` on Linux releases from 0.6.0 (with the `throng-economy` binary, which is no longer in `throng-<target>.tar.gz`), or `cargo install throng --locked --no-default-features --features node` (without `--no-default-features` the build keeps the desktop app and needs the webkit2gtk development libraries on Linux).

## Build

```
cd ui && npm install && npm run build && cd ..
cargo build --release -p throng
throng --selftest
```

`node ui/e2e/run.mjs` drives a real swarm through the UI in headless Edge and saves screenshots to `docs/shots`.

Crates: `engine` (verification engine, no AI in it), `harness` (agent loop, providers, swarm patterns, guard), `app` (desktop app, terminal, MCP server, local HTTP bridge).
