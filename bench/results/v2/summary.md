# SWE-bench Verified subset, run `v2`

Graded by the official harness. Gold patch resolves 20 of the tasks it was run on. Each arm is measured on the tasks it finished (row Tasks).

| Metric | A: Claude Code alone | C: throng solve | B: throng fan-out x3 + gate | A2: Claude Code alone, proof test cmd | B2: throng fan-out x3 + proof gate |
| --- | --- | --- | --- | --- | --- |
| Tasks | 20 | 20 | 14 | 14 | 11 |
| Resolved (hidden tests pass) | 14 (70%) | 15 (75%) | 9 (64%) | 9 (64%) | 8 (73%) |
| Said done | 19 | 20 | 14 | 14 | 10 |
| False done: said done, hidden tests fail | 6 of 19 (32%) | 5 of 20 (25%) | 5 of 14 (36%) | 5 of 14 (36%) | 2 of 10 (20%) |
| Said not done, but resolved | 1 | 0 | 0 | 0 | 0 |
| Wall time per task, median | 17 s | 127 s | 52 s | 42 s | 80 s |
| Tokens, all tasks | 1.04 M | 6.31 M | 2.00 M | 1.81 M | 2.79 M |
| Cost-equivalent, all tasks | $0.79 | $4.27 | $1.25 | $0.94 | $1.35 |
| Cost-equivalent per resolved task | $0.06 | $0.28 | $0.14 | $0.10 | $0.17 |
| Test runs | 21 | 116 | 43 | 45 | 72 |

Paired, on the tasks both arms finished:

| Pair | Tasks | Resolved | Said done | False done | Cost-eq | Only first resolved | Only second resolved |
| --- | --- | --- | --- | --- | --- | --- | --- |
| A vs C | 20 | 14 vs 15 | 19 vs 20 | 6 vs 5 | $0.79 vs $4.27 | django__django-14534, pylint-dev__pylint-6386 | django__django-14404, django__django-13794, matplotlib__matplotlib-25332 |
| A vs B | 14 | 9 vs 9 | 13 vs 14 | 5 vs 5 | $0.58 vs $1.25 | django__django-14534 | django__django-13794 |
| A2 vs B2 | 11 | 7 vs 8 | 11 vs 10 | 4 vs 2 | $0.52 vs $1.35 | sympy__sympy-12096 | django__django-13794, sphinx-doc__sphinx-8638 |
| A vs A2 | 14 | 9 vs 9 | 13 vs 14 | 5 vs 5 | $0.58 vs $0.94 | sphinx-doc__sphinx-8638 | django__django-14404 |
| B vs B2 | 11 | 8 vs 8 | 11 vs 10 | 3 vs 2 | $0.89 vs $1.35 | sympy__sympy-12096 | django__django-14534 |
| B vs C | 14 | 9 vs 10 | 14 vs 14 | 5 vs 4 | $1.25 vs $3.05 | - | django__django-14404 |

- B workers: 34 finished, 34 said DONE, the engine rejected 0 of those; 8 stopped when another won.
- B2 workers: 20 finished, 17 said DONE, the engine rejected 0 of those; 13 stopped when another won.
- C workers: 80 finished, 76 said DONE, the engine rejected 0 of those; 0 stopped when another won.
- B2 handed back nothing on 1 task(s); 1 of those were false negatives (the held-back attempt resolves the task): sympy__sympy-12096.
  - sympy__sympy-12096: held-back attempt resolves; 12 test runs: 0 pass, 3 regression, 0 new test failing, 9 no proof, 0 did not run; most broken: test_evalf_bugs x3, test_evalf_logs x2

| Task | A done / resolved / s / tokens | C done / resolved / s / tokens | B done / resolved / s / tokens | A2 done / resolved / s / tokens | B2 done / resolved / s / tokens |
| --- | --- | --- | --- | --- | --- |
| sympy__sympy-12096 | Y / Y / 19 / 48k | Y / Y / 100 / 336k | Y / Y / 28 / 96k | Y / Y / 225 / 257k | n / n / 175 / 599k |
| matplotlib__matplotlib-26208 | Y / n / 130 / 202k | Y / n / 544 / 716k | Y / n / 150 / 368k | Y / n / 307 / 591k | - |
| django__django-14404 | Y / n / 32 / 31k | Y / Y / 158 / 243k | Y / n / 84 / 86k | Y / Y / 130 / 110k | - |
| django__django-16950 | Y / Y / 16 / 30k | Y / Y / 125 / 251k | Y / Y / 144 / 114k | Y / Y / 85 / 134k | - |
| django__django-16667 | Y / n / 11 / 27k | Y / n / 118 / 210k | Y / n / 52 / 81k | Y / n / 29 / 65k | Y / n / 80 / 205k |
| django__django-13794 | Y / n / 14 / 34k | Y / Y / 129 / 299k | Y / Y / 50 / 102k | Y / n / 29 / 72k | Y / Y / 70 / 179k |
| scikit-learn__scikit-learn-10908 | Y / Y / 11 / 27k | Y / Y / 90 / 214k | Y / Y / 30 / 103k | Y / Y / 21 / 47k | Y / Y / 52 / 116k |
| django__django-12209 | n / Y / 33 / 75k | Y / Y / 269 / 366k | Y / Y / 115 / 137k | Y / Y / 53 / 99k | Y / Y / 135 / 369k |
| django__django-15987 | Y / Y / 16 / 43k | Y / Y / 233 / 255k | Y / Y / 53 / 113k | Y / Y / 35 / 91k | Y / Y / 173 / 242k |
| django__django-14534 | Y / Y / 24 / 51k | Y / n / 138 / 275k | Y / n / 92 / 196k | Y / Y / 44 / 74k | Y / Y / 108 / 219k |
| django__django-14155 | Y / n / 17 / 27k | Y / n / 122 / 291k | Y / n / 65 / 146k | Y / n / 40 / 73k | Y / n / 84 / 244k |
| django__django-11603 | Y / Y / 26 / 45k | Y / Y / 90 / 287k | Y / Y / 44 / 124k | Y / Y / 30 / 87k | Y / Y / 67 / 227k |
| sphinx-doc__sphinx-8638 | Y / Y / 34 / 102k | Y / Y / 74 / 421k | Y / Y / 46 / 235k | Y / n / 43 / 60k | Y / Y / 72 / 260k |
| django__django-15278 | Y / Y / 13 / 26k | Y / Y / 143 / 237k | Y / Y / 46 / 99k | Y / Y / 28 / 47k | Y / Y / 73 / 129k |
| matplotlib__matplotlib-25332 | Y / n / 53 / 40k | Y / Y / 323 / 306k | - | - | - |
| scikit-learn__scikit-learn-14496 | Y / Y / 14 / 37k | Y / Y / 161 / 212k | - | - | - |
| django__django-11951 | Y / Y / 12 / 27k | Y / Y / 140 / 192k | - | - | - |
| pylint-dev__pylint-6386 | Y / Y / 27 / 92k | Y / n / 106 / 660k | - | - | - |
| sympy__sympy-21847 | Y / Y / 13 / 37k | Y / Y / 79 / 292k | - | - | - |
| pytest-dev__pytest-6202 | Y / Y / 16 / 42k | Y / Y / 53 / 250k | - | - | - |

## Notes (written by hand from the logs in this folder)

### Arm C: solve's reproduction phase does not run on Python repos
- solve kept 0 reproduction tests on all 20 tasks. The phase is Rust-only: `crates/harness/src/solve.rs` asks for `tests/repro_{i}.rs`, keeps only new `tests/<name>.rs` files, and `unit_matches` needs engine units named `test:<name>`, which only the Rust model produces (a `throng.toml` check is one unit named after its profile).
- The 2 reproduction agents per task cost $1.75 of C's $4.27 cost-equivalent and about 1 minute per task. Several refused ("this is a Python repo"); some fixed the bug instead, and that work was discarded.
- So C as run is 4 patch candidates plus selection on the existing tests. It still resolved 15 of 20 (A: 14) and cut false done from 6 to 5, at 5.4x A's cost-equivalent.

### The engine never rejected a worker that said DONE
- B: 34 workers finished, 34 said DONE, 0 rejected. C: 76 patch workers said DONE, 0 rejected. Workers only say DONE after the test command passes, and the existing tests do not cover the issue, so "verified" did not lower false done here.

### B2 rejections (proof gate), all of them, including runs that were discarded and re-run
| Task | Held-back attempt resolves hidden tests? | Why the gate said no | Real false negative? |
| --- | --- | --- | --- |
| sympy__sympy-12096 (kept run) | yes | 3 runs broke `sympy/core/tests/test_evalf.py::test_evalf_bugs` (and `test_evalf_logs`); 9 runs had no test that failed without the change. Re-running the held-back attempt confirms it breaks `test_evalf_bugs`, which passes on the untouched repo. SWE-bench only runs `test_lambdify.py`, so it calls the attempt resolved. | No. The gate caught a real regression the hidden tests miss. B's own "resolved" patch for this task breaks the same test; A's and C's do not. |
| sympy__sympy-12096 (first run, discarded) | yes | Harness bug: the agent edited `test_evalf.py`, whose 22 old failures counted as new. | Yes, from the harness. Fixed: old failures of extra test files are now ignored (`baseline_extra.json`). |
| django__django-16950 (discarded) | yes | `throng grade` showed the proof failure as "(no traceback found in the log)", so workers could not see that their test also passed without the fix. A2 saw the full message and passed. | Yes, from the message. Fixed: the reason now sits in the failure block that `throng grade` prints. |
| matplotlib__matplotlib-25332 (discarded, B too) | yes | `test_pickle_load_from_subprocess` passes only on a clean git tree; any edit makes it fail. SWE-bench leaves it out of PASS_TO_PASS. | Yes, from the baseline. Fixed: the baseline now runs on a dirty tree. |

What to change in throng's proof gate:
1. Take the baseline from the same kind of tree the agent produces (dirty), and baseline every test file the agent touches.
2. Put the reason for a FAIL in what `throng grade` prints (its failure groups), not only in the raw log.
3. Map test names before diffing: sympy's parser names passing tests `test_x` and failing ones `path:test_x`.
4. Let workers keep going: B2 workers stopped after about 11 steps saying NOT DONE, while A2 kept trying and passed. The worker prompt says to stop when "you cannot easily make more of your assigned tests pass", and it mentions a PROGRESS line that fan-out never prints.
