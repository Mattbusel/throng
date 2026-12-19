# The Windows sandbox hang and the timeout retry policy (throng 0.6.0)

Measured Dec 19 2026 on Windows 11, natively (no Docker, no WSL), on branch `r060-sandbox-hang` (based on release-0.6 `12452a6`). Code: `crates/engine/src/sandbox/mod.rs` (the cache variables), `crates/engine/src/lib.rs` (the retry policy, the timeout and exit-code notes), `crates/harness/src/session/verdict.rs` (the note). Docs: [docs/sandbox.md](../../docs/sandbox.md) (Windows) and [docs/DETAILS.md](../../docs/DETAILS.md#exit-codes-and-the-verdict).

## The symptom

From the [real-repo checks](real-repo-checks-0.6.md): Django's migration tests `test_makemigrations_check` and `test_makemigrations_conflict_exit` run black through `django/core/management/utils.py` `run_formatters` (`subprocess.run([black, "--fast", "--", ...], capture_output=True)`). Natively the 2 tests take 0.07 s, and through throng's `run` with `THRONG_SANDBOX=off` 1.85 s. Under the standard Windows sandbox (low integrity, secrets no-read-up, job object, hidden job desktop) the command hit the 300 s limit. Two `throng -p` runs on django__django-16116 took 1,000 s and 1,410 s because of it.

## Root cause

A sandboxed job runs at low integrity. Windows denies a low-integrity process write access to any medium-integrity folder, which includes every folder the user owns. black writes its cache to `%LOCALAPPDATA%\black\black\Cache\<version>`, a folder an earlier unsandboxed run had already created. CPython's `tempfile` (`_mkstemp_inner`, unchanged in Python 3.9.25 and 3.12.10 here) handles `PermissionError` on Windows like this:

```python
except PermissionError:
    # This exception is thrown when a directory with the chosen name
    # already exists on windows.
    if (_os.name == 'nt' and _os.path.isdir(dir) and
        _os.access(dir, _os.W_OK)):
        continue
```

`os.access(dir, W_OK)` on Windows checks only the read-only attribute and ignores it for folders, so it is always true for a folder. `tempfile` takes every Access denied for a name clash and tries the next name, up to `os.TMP_MAX` times: 2,147,483,647 on Windows (both Pythons above). At the measured 80 µs per attempt, that is about 48 hours. black calls `tempfile.NamedTemporaryFile(dir=<cache folder>)` when it writes its cache after formatting, so it spins there.

### Probes

Each probe ran one command in an engine job with the standard sandbox (a fixture home, a test-only hidden desktop, a 15-20 s limit). It used a temporary ignored test that was not committed. Python was the task's uv venv (3.9.25), whose `python.exe` and `black.exe` are uv trampolines that start the real interpreter as a child.

| Probe | Sandbox | Result |
| --- | --- | --- |
| `python -c print(1)` (trampoline, then the interpreter as its child) | standard | exit 0, 127 ms |
| a Python child running `subprocess.run([sys.executable, "-c", "print(2)"], capture_output=True)` | standard | exit 0, 132 ms (the grandchild took 0.05 s) |
| `black --version` | standard | exit 0, 700 ms |
| `black --fast -- a.py` | off | exit 0, 245 ms, file reformatted |
| `black --fast -- a.py` | standard | **timed out** at 20 s, printed nothing |
| `python -m black -v --fast -- a.py` | standard | **timed out** at 15 s, after "Found input source" |
| `black --fast -- a.py` with `BLACK_CACHE_DIR` set to a low-labelled folder | standard | exit 0, 261 ms |
| `black --fast -- a.py` with `BLACK_CACHE_DIR` set to a folder that does not exist under `%LOCALAPPDATA%` | standard | exit 0, 248 ms (black cannot create the folder and skips its cache) |
| `tempfile.NamedTemporaryFile(dir=%LOCALAPPDATA%\black)`, with `os.open` counted | standard | 2,001 attempts in 0.16 s, no file and no exception (the probe stopped it) |
| pip's `adjacent_tmp_file` in `%LOCALAPPDATA%\pip\cache` (how pip writes its cache) | standard | 2,001 attempts in 0.16 s, the same loop |
| a `python.exe` copied away from its DLL | off and standard | exit `0xC0000135` in 49-51 ms, printed nothing |
| a real access violation (`faulthandler._read_null()`) | standard | exit `0xC0000005` in 92 ms, printed nothing |

So the desktop, the window station, stdin, the job's limits and the pipes were not the cause. A child and a grandchild start, run and exit in the sandbox in well under a second, and a program that cannot start fails within 100 ms. The hang needs two things: a write the job is denied, in a folder that already exists, and CPython's retry loop.

Windows tools find their per-user folders through the known-folder API, which no environment variable moves. `LOCALAPPDATA=C:\x\local` left platformdirs 4.4.0 (black's) pointing at the real folder, and changing `USERPROFILE` made it return a relative path (`.\black\black\Cache`).

## The fix

1. **Caches with the slot.** On Windows, sandboxed jobs get `BLACK_CACHE_DIR=<slot>\scratch\cache\black` and `PIP_CACHE_DIR=<slot>\scratch\cache\pip`, the slot's own low-labelled scratch folder. This matches what Linux and macOS jobs already get through `XDG_CACHE_HOME`. A value the engine itself sets for a job still wins. Linux and macOS are unchanged.
2. **The security boundary is unchanged.** Jobs still run at low integrity, secrets keep their no-read-up labels, and the offline environment is the same. No folder is newly labelled low. The job still cannot write the user's cache: the integration test checks that the fixture's "user cache" folder stays empty.
3. **Trade-offs.** Each slot's black and pip caches start empty (black rebuilds its grammar cache once per slot). A tool whose cache throng does not know about still spins. That run now costs one time limit instead of four, and its output names the likely cause (below).
4. **Fail fast, with a clear error.** A program that cannot start already failed fast (probes above), but printed nothing. Exit codes `0xC0000135`, `0xC0000142`, `0xC0000022`, `0xC000007B`, `0xC0000005`, `0xC00000FD` and `0xC0000409` now get a line saying what they mean, in the output of checks that are not `cargo test` (cargo names these codes itself) and of `run` commands.

## The timeout retry policy

A timed-out unit is never cached. Before this change, `check_inner` ran it again on each of its 4 attempts, so a check that timed out at the 20-minute limit took 80 minutes. The output said "engine: unit did not produce a result (run was cancelled or crashed)".

Now:

- A timed-out unit runs again **at most once**, and only when its output shows that tests were running when the limit hit: a test summary, per-test result lines, or progress marks (see `ran_tests`). A run that never reached a test is not repeated. A Rust build that hits the limit is no longer retried as a "non-code build failure", and the flake guard does not re-run a timed-out unit's failing tests.
- The unit's output ends with `[throng: timed out after N s]`, then `[throng: not retried: no test had run when the limit hit]` or `[throng: retried once, because tests were still running when the limit hit; it timed out again]`. The check summary adds `; timed out after N s: <units>`, and `CheckResult.timed_out` lists the units.
- The verdict note says `the check did not finish on the change: test timed out after 1200 s (not retried: no test had run when the limit hit)`. A timed-out unit is named there and is no longer counted as "1 test failing".
- On Windows, a timed-out job that ran at low integrity gets one more line naming the cause above and how to rule it out (`THRONG_SANDBOX=off`).
- A `run` command that times out ends with `[throng: timed out after 300 s]`. Before, it showed only `exit -1`.
- The acceptance check (`check_accept`) does not run a unit that already timed out again: its re-verification of other agents' cached failures serves the timeout. (Review fix: before it, a settled timeout ran again in that re-verification, 4 runs in `timeout_retry::check_accept_does_not_run_a_settled_timeout_again`.)
- A timed-out unit has no test counts. A run that printed a passing summary and then hung (a non-daemon thread, a child holding the output pipe) kept `1 passed, 0 failed` from its partial output, and the hand-back gate accepted it as "verified (0 pre-existing failures unchanged)", which in verified mode applies the change. (Review fix; `crates/harness/tests/timeout_gate.rs`.)

## Measurements

### The repro, no model

`sandbox_probe.py --task django__django-16116 --editable --cmd "python tests/runtests.py --settings=test_sqlite --parallel 1 migrations.test_commands.MakeMigrationsTests.test_makemigrations_check"`: a scripted lead runs the command once through `run`. Command time is what `run` reports. Each run's tool time is about 25 s longer, for making the build slot.

| Build | Sandbox | Result | Command time |
| --- | --- | --- | --- |
| release-0.6 `50a5fc9` (release build, the binary wave 3 measured; same sandbox code as `12452a6`) | standard | timed out, exit -1 | 300,630 ms |
| release-0.6 `12452a6` (debug build) | standard | timed out, exit -1 | 300,723 ms |
| this branch (debug build) | standard | OK, exit 0 | **1,907 ms** |
| this branch (debug build) | off | OK, exit 0 | 1,891 ms |
| this branch, both migration tests (`_check`, `_conflict_exit`) | standard | OK, exit 0 | 1,878 ms |

### Tests, before and after

"Before" is release-0.6 `12452a6` with the new test files added (minus the assertions on the new `timed_out` field, which does not exist there). "After" is this branch.

| Test | Before | After |
| --- | --- | --- |
| `sandbox_python::a_sandboxed_python_grandchild_that_writes_a_user_cache_finishes` (Windows; a sandboxed check whose Python child runs a grandchild that writes its cache the way black does; 30 s limit) | fails: 120.2 s (4 x 30 s), "unit did not produce a result (run was cancelled or crashed)" | passes in 0.13 s |
| `sandbox_python::a_sandboxed_check_that_still_spins_times_out_once_and_names_the_cause` (Windows; a cache throng does not move; 5 s limit) | fails: 20.2 s (4 x 5 s) | passes: one run, 5.07 s, output names the low-integrity cause |
| `sandbox_python::a_sandboxed_program_that_cannot_start_fails_fast_and_says_why` (Windows) | fails: "`exit -1073741515` exited -1073741515 and printed nothing." | passes: names `0xC0000135`, a missing DLL |
| `timeout_retry::a_timeout_before_any_test_ran_is_not_retried` (3 s limit) | fails: ran 4 times, 12.2 s | passes: ran once |
| `timeout_retry::a_timeout_while_tests_were_running_is_retried_once` (3 s limit) | fails: ran 4 times, 12.2 s | passes: ran twice |
| `timeout_retry::a_command_that_times_out_says_so` | fails: no timeout line | passes |
| unit tests `timeout_tests` (retry rule, `ran_tests`, the notes) and `verdict::a_timed_out_check_says_so_in_the_note` | new | pass |
| `timeout_retry::a_timed_out_unit_has_no_test_counts_even_after_a_passing_summary` (review; before = branch head `865ce45`) | fails: counts `1 passed` kept on the timed-out unit | passes |
| `timeout_retry::check_accept_does_not_run_a_settled_timeout_again` (review; 15 s limit) | fails: the timed-out unit ran 4 times under `check_accept` | passes: twice (one run, one retry) |
| `harness timeout_gate::a_change_whose_check_hangs_after_a_passing_summary_is_not_accepted_or_applied` (review; verified mode, 3 s limit) | fails: the gate said "verified (0 pre-existing failures unchanged)" | passes: not accepted, not applied, the note says it timed out |

Also run locally after the change: the engine's sandbox, engine_e2e, check_regressions, cache_integrity, remote_cache, detect and sandbox_policy tests; the harness library tests and `proof_unittest`; the app's `real_repo_checks`. All pass. The two `sandbox` tests that run `type <path>` need a target dir written with backslashes: a `CARGO_TARGET_DIR` with forward slashes bakes a mixed-slash `CARGO_TARGET_TMPDIR` that `cmd` cannot read. That is a property of the test environment, not of this change.

### One real run

`throng -p "<issue text + the task's Python and test runner>" --json --model claude-code/haiku`, with a fresh `THRONG_HOME`, an empty `THRONG_CONFIG`, a fresh checkout installed in editable mode and a 30-minute cap. It ran on django__django-16116, a development task, not one of the 24 benchmark tasks. The build was this branch's debug build.

| Outcome | Exit | Check source | Replayed on the change (base) | Resolved (hidden tests) | Wall | Model calls | Cost |
| --- | --- | --- | --- | --- | --- | --- | --- |
| verified_change | 0 | agent_replay | 1 passed (1 passed) | yes (FAIL_TO_PASS 1/1, PASS_TO_PASS 137/137) | 125 s | 8 | $0.0163 list-price equivalent, Claude plan |

The agent's own run of `test_makemigrations_check` took 1.2 s in the sandbox. On the same task the two earlier runs ([real-repo checks](real-repo-checks-0.6.md), builds before this fix) took 1,000 s and 1,410 s, and their base replay timed out. One run is an example, not a rate.

## Caveats

- Measured on one Windows 11 machine. The Windows integration tests also run in CI on `windows-latest` (Python 3.12 from `actions/setup-python`).
- The fixed hang is the measured one: black's cache (and pip's cache, which writes the same way). Another tool that writes a folder outside the job that already exists will still spin until the time limit. It now runs once, not four times, and its output names the cause.
- The integration test reproduces black's cache write (`black/cache.py`: `BLACK_CACHE_DIR`, else the per-user folder; a temporary file next to the cache file, then a rename) in a few lines of Python. black itself is not installed in CI. Real black was measured with the probes and the repro above.
- `ran_tests` decides "tests were running" from the output's shape (pytest, unittest, Django, sympy, Rust, Go and jest markers). A runner that prints nothing until it finishes looks like "no test ran", and its timeout is not retried.
