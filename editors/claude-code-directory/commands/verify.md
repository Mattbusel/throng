---
description: Run this repo's build and tests through throng's engine and report the real result
argument-hint: "[profile: test, check, clippy, build, or a throng.toml name]"
---

Run `throng check --repo .` in the repository root with the Bash tool (add `--profile $ARGUMENTS` if a profile was given). It prints one line per test unit and a final PASS or FAIL line with counts.

Report in a few lines: pass or fail, tests passed and failed, the failing test names with the first relevant lines of their output, and whether results came from cache. If something failed, say which change most likely caused it and offer to fix it. Never describe work as done while this check fails.

If the command is not found, throng is not installed: tell the user to run `brew install mattbusel/tap/throng` or `cargo install throng`, or see https://github.com/Mattbusel/throng#install.
