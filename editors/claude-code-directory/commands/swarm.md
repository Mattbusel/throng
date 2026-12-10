---
description: Hand a goal to a throng swarm of Claude Code agents and keep only a change your tests passed
argument-hint: "<goal, stated so a test run can confirm it>"
---

Run this with the Bash tool from the repository root (it can take several minutes; use a long timeout):

`throng run --repo . --provider claude-code --model sonnet --agents 3 --goal "$ARGUMENTS"`

Each agent is a headless Claude Code session in its own copy of the repo; throng's engine checks every change with the real build and tests. The command prints a status line (verified or not), the check result, a branch `throng/<id>` and a patch path.

Show the user how many agents verified a change, the check line and the diff (`git diff HEAD..throng/<id> --stat`, then the diff). Ask before applying it with `git apply <patch path>`.
