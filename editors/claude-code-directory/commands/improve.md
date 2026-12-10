---
description: Make this repo better in throng rounds where only verified changes are kept
argument-hint: "[focus, for example error handling in the parser]"
---

Run this with the Bash tool from the repository root (it can take a while; use a long timeout):

`throng run --repo . --provider claude-code --model sonnet --pattern improve --rounds 2 --agents 3 --goal "Make this project better. Focus: $ARGUMENTS"`

Each round a planner picks improvements, agents work them in parallel, and only changes the real test suite passes are merged. Summarize what was merged and show the diff (`git diff HEAD..throng/<id>`). Ask before applying it with `git apply <patch path>`.
