| arm | n | pass | answered | false done (of answered) | $/task | $/pass | p50 s |
|---|---|---|---|---|---|---|---|
| Claude Code + sonnet | 30 | 24 (80.0%) | 30 | 6/30 (20.0%) | 0.0320 | 0.0400 | 13 |
| Claude Code + haiku | 30 | 29 (96.7%) | 30 | 1/30 (3.3%) | 0.0087 | 0.0090 | 33 |
| throng ladder | 30 | 26 (86.7%) | 30 | 4/30 (13.3%) | 0.0086 | 0.0099 | 33 |
| throng ladder-stress (60 s kits) | 30 | 26 (86.7%) | 30 | 4/30 (13.3%) | 0.0104 | 0.0120 | 49 |
| throng ladder-stress (bounded kits) | 30 | 28 (93.3%) | 30 | 2/30 (6.7%) | 0.0106 | 0.0114 | 67 |

Paired against Claude Code + sonnet (tasks both have):

| arm | tasks | pass ref/arm | wins/losses | sign p | false done ref/arm | $ ref/arm |
|---|---|---|---|---|---|---|
| Claude Code + haiku | 30 | 24/29 | 5/0 | 0.0625 | 6/1 | 0.9611/0.2605 |
| throng ladder | 30 | 24/26 | 2/0 | 0.5000 | 6/4 | 0.9611/0.2578 |
| throng ladder-stress (60 s kits) | 30 | 24/26 | 3/1 | 0.6250 | 6/4 | 0.9611/0.3111 |
| throng ladder-stress (bounded kits) | 30 | 24/28 | 4/0 | 0.1250 | 6/2 | 0.9611/0.3183 |
