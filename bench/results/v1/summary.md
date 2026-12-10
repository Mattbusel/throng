# SWE-bench Verified subset, run `v1`

5 tasks, graded by the official harness. Gold patch resolves 5 of 5 in this environment.

| Metric | A: Claude Code alone | B: throng, 3 workers + gate | A2: Claude Code alone, proof test cmd | B2: throng, 3 workers + proof gate |
| --- | --- | --- | --- | --- |
| Resolved (hidden tests pass) | 2/5 (40%) | 2/5 (40%) | 3/5 (60%) | 1/5 (20%) |
| Said done | 5 | 5 | 4 | 3 |
| False done: said done, hidden tests fail | 3 of 5 (60%) | 3 of 5 (60%) | 2 of 4 (50%) | 2 of 3 (67%) |
| Wall time per task, median | 19 s | 84 s | 130 s | 97 s |
| Wall time, all tasks | 3 min | 8 min | 14 min | 12 min |
| Tokens, all tasks | 0.34 M | 0.74 M | 1.67 M | 1.53 M |
| Cost-equivalent, all tasks | $0.25 | $0.48 | $0.76 | $0.69 |
| Cost-equivalent per resolved task | $0.13 | $0.24 | $0.25 | $0.69 |
| Test runs | 5 | 14 | 42 | 36 |

- A-B: both 2; A_only 0; B_only 0
- A2-B2: both 1; A2_only 2 ['django__django-16950', 'sympy__sympy-12096']; B2_only 0
- A-A2: both 2; A_only 0; A2_only 1 ['django__django-14404']
- B-B2: both 0; B_only 2 ['django__django-16950', 'sympy__sympy-12096']; B2_only 1 ['django__django-14404']
- B workers: 12 finished, 12 said DONE, the engine rejected 0 of those; 0 said NOT DONE but verified; 3 stopped when another worker won.
- B2 workers: 9 finished, 5 said DONE, the engine rejected 2 of those; 0 said NOT DONE but verified; 6 stopped when another worker won.
- B handed back nothing on 0 task(s); throng's unverified attempt would have resolved 0 of them [].
- B2 handed back nothing on 2 task(s); throng's unverified attempt would have resolved 2 of them ['sympy__sympy-12096', 'django__django-16950'].

| Task | A done / resolved / s / tokens | B done / resolved / s / tokens | A2 done / resolved / s / tokens | B2 done / resolved / s / tokens |
| --- | --- | --- | --- | --- |
| sympy__sympy-12096 | Y / Y / 19 / 48k | Y / Y / 28 / 96k | n / Y / 311 / 774k | n / n / 50 / 235k |
| matplotlib__matplotlib-26208 | Y / n / 130 / 202k | Y / n / 150 / 368k | Y / n / 307 / 591k | Y / n / 307 / 599k |
| django__django-14404 | Y / n / 32 / 31k | Y / n / 84 / 86k | Y / Y / 130 / 110k | Y / Y / 186 / 231k |
| django__django-16950 | Y / Y / 16 / 30k | Y / Y / 144 / 114k | Y / Y / 85 / 134k | n / n / 97 / 260k |
| django__django-16667 | Y / n / 11 / 27k | Y / n / 52 / 81k | Y / n / 29 / 65k | Y / n / 80 / 205k |

Superseded by bench/results/v2 (same runs plus arm C and the reruns). This file is the interim summary from early in run v1.
