# throng for Claude Code

**throng is the open-source coding agent that hands back only the changes your tests verified.**

Claude says "done" on a red build. throng checks it.

- `/verify` runs your build and tests through throng's cached engine and reports the real result.
- `/swarm <goal>` hands a hard task to parallel Claude Code agents. Only a change your tests passed comes back.
- `/improve` runs rounds of verified improvements on the repo.
- A skill tells Claude to run the check before it calls anything done.

Needs the throng CLI: `brew install mattbusel/tap/throng` or `cargo install throng` (more: https://github.com/Mattbusel/throng#install).

| | throng | Claude Code alone |
| --- | --- | --- |
| Hands back only changes your tests passed | Yes | No |
| Parallel agents on one shared build engine | Yes | No |

Open source (MIT) by Tensorust: https://github.com/Mattbusel/throng
