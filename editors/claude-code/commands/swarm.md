---
description: Hand a goal to a throng swarm; only a change your tests passed comes back
argument-hint: "<goal, stated so a test run can confirm it>"
---

Start a throng swarm on the current repository with the `throng_swarm` tool: repo = absolute path of the working directory, goal = "$ARGUMENTS". Use provider and model from the user's environment if they named one; otherwise leave the defaults.

Then call `throng_status` with wait_seconds 300 (repeat until it reports finished), and `throng_result`. Show the user: how many agents verified a change, the engine's check line, the diff stat and the patch. Ask before calling `throng_apply`; it refuses if any touched file changed meanwhile.
