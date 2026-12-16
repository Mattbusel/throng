## Verified outcome completion (held-out tests, independent verifier)

| arm | runs | resolved | rate | mean hidden-test pass | tokens/run | $/run | $ per success | tokens per success | wall s/run |
|---|---|---|---|---|---|---|---|---|---|
| A | 4 | 4 | 100% | 100.0% | 17,424 | 0.0048 | 0.0048 | 17,424 | 25 |
| B | 4 | 4 | 100% | 100.0% | 939,868 | 0.0103 | 0.0103 | 939,868 | 54 |
| C | 4 | 4 | 100% | 100.0% | 633,844 | 0.0080 | 0.0080 | 633,844 | 45 |
| D | 4 | 2 | 50% | 72.3% | 1,471,425 | 0.0374 | 0.0747 | 2,942,850 | 320 |

## Per task (resolved trials / trials; mean hidden pass)

| task | category | A | B | C | D |
|---|---|---|---|---|---|
| dev-01-invoice-cents | complex_defect | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) |
| dev-02-window-distinct | performance | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) | 0/1 (89%) |
| dev-03-skyfeed-upstream | changing_conditions | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) | 0/1 (0%) |
| dev-04-quota-isolation | hypothesis_state | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) | 1/1 (100%) |

## Objectives no conventional agent or swarm run resolved (0): none


## Changing conditions (Converger sees the change mid-run; others start after it)

- A: 1/1 resolved, mean hidden pass 100.0%
- B: 1/1 resolved, mean hidden pass 100.0%
- C: 1/1 resolved, mean hidden pass 100.0%
- D: 0/1 resolved, mean hidden pass 0.0%

## Converger internals

- D: causal prediction accuracy 122/143 (85%), variables refuted 9, drifts detected 0, stops {'converged': 3, 'limit reached': 1}
