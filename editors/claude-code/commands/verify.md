---
description: Run this repo's build and tests through throng's engine and report the real result
argument-hint: "[profile: test | check | clippy | build | a throng.toml name]"
---

Call the throng `throng_verify` tool on the current repository (absolute path of the working directory), with profile `$ARGUMENTS` if given, otherwise the default.

Then report in a few lines: pass or fail, tests passed and failed, the failing test names with the first relevant lines of their output, and whether results came from cache. If something failed, say which change most likely caused it and offer to fix it. Never describe work as done while this check is failing.
