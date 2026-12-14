Runs swebench-indep-1214/t1, swebench-indep-1214/t2; 12 (trial, task) pairs graded in every arm.

| arm | resolved | said done | false done | false-done rate | cost-equivalent | $ per resolved |
|---|---|---|---|---|---|---|
| Claude Code + sonnet | 4/12 | 12 | 8/12 | 67% | $0.40 | $0.101 |
| Claude Code + haiku | 6/12 | 12 | 6/12 | 50% | $0.11 | $0.019 |
| throng ladder (haiku, then sonnet; proof gate) | 5/12 | 11 | 6/11 | 55% | $0.35 | $0.070 |
| throng ladder + independent verifier (sonnet writes acceptance tests) | 5/12 | 11 | 6/11 | 55% | $1.08 | $0.215 |

- L vs A: 2 wins, 1 losses on resolved.
- LV vs A: 2 wins, 1 losses on resolved.
- L vs AH: 0 wins, 1 losses on resolved.
- LV vs AH: 0 wins, 1 losses on resolved.
- LV vs L: 1 wins, 1 losses on resolved.

Independent verifier: tests used as a gate on 12/12 runs; it rejected 2 worker result(s) that passed their own proof check and accepted 12.
