---
description: Make this repo better in self-improving throng rounds where only verified changes are kept
argument-hint: "[focus, e.g. 'error handling in the parser'] [--rounds N]"
---

Start `throng_improve` on the current repository (absolute path of the working directory) with focus "$ARGUMENTS" (omit focus if empty) and the default 3 rounds unless the user gave --rounds. Follow it with `throng_status` (wait_seconds 300) until finished, then `throng_result`. Summarize what was merged, what the swarm learned (`throng_knowledge`), and ask before `throng_apply`.
