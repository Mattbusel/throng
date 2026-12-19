# Claude-plan lane acceptance, throng 0.6.0 (Dec 18 2026)

Internal engineering record for the 0.6.0 lane work (V8). Per-run rows: `lane-accept-0.6.jsonl`; event streams: `lane-accept-0.6-raw/`. One Windows 11 PC, Claude Code 2.1.353 on a Claude plan (no API key, no spend), throng from branch `r060-lane` with the lane fix and the haiku default (`bench/results/lane-pilot-0.6.md`).

Evidence label: **Demonstrated** on these 10 fixtures, one run per arm and fixture.

## Fixtures

10 frozen Python repos in `bench/smoke/lane-accept/`, none of them pilot fixtures. Each has one failing visible test and a hidden test file (`hidden/test_hidden.py`) kept outside the repo the agent sees. After each run `bench/smoke/run_lane.py` runs the visible tests and the hidden file against the working tree. Every hidden file fails on the unfixed code, and a reference fix (written for this check, not committed) passes visible and hidden tests on all 10.

## Runs (30)

`throng -p "make the failing test pass" --json`, isolated (`THRONG_HOME` and an empty `THRONG_CONFIG` in a fresh temp folder; no API keys, no Ollama, no parent Claude Code session variables in the environment):

- **default**: no `--model`. throng picked `claude-code/haiku` (the verdict's `model`) in all 10 runs.
- **sonnet**: `--model claude-code/sonnet`.
- **haiku**: `--model claude-code/haiku`.

| arm | runs | verified fixes | edited | ran check | exit 0 | tests pass after | hidden check passes | exit 0 with hidden check failing | tokens (total) | tokens / run | list-price $ (total) | wall s (total) | markup leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | 10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0 | 146,495 | 14,650 | 0.0217 | 112.2 | 0 |
| sonnet | 10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0 | 105,767 | 10,577 | 0.2908 | 70.4 | 0 |
| haiku | 10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 10/10 | 0 | 134,957 | 13,496 | 0.0152 | 106.1 | 0 |

| arm | fixture | exit | outcome | model (verdict) | edit | check | tests after | hidden check | tokens | list-price $ | wall s | leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| default | a01-roman | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 15,200 | 0.0026 | 10.8 | 0 |
| default | a02-median | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 9,985 | 0.0014 | 7.5 | 0 |
| default | a03-duration | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 10,071 | 0.0014 | 7.3 | 0 |
| default | a04-chunk | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 10,821 | 0.0015 | 7.6 | 0 |
| default | a05-snake | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 22,405 | 0.0040 | 23.4 | 0 |
| default | a06-wrap | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 11,191 | 0.0016 | 8.1 | 0 |
| default | a07-dedupe | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 13,481 | 0.0017 | 9.0 | 0 |
| default | a08-version | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 21,175 | 0.0032 | 15.7 | 0 |
| default | a09-account | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 14,994 | 0.0021 | 11.0 | 0 |
| default | a10-rle | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 17,172 | 0.0021 | 11.8 | 0 |
| sonnet | a01-roman | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 11,107 | 0.0391 | 7.5 | 0 |
| sonnet | a02-median | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 10,560 | 0.0278 | 6.3 | 0 |
| sonnet | a03-duration | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 10,386 | 0.0266 | 5.9 | 0 |
| sonnet | a04-chunk | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 11,035 | 0.0303 | 7.2 | 0 |
| sonnet | a05-snake | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 11,467 | 0.0332 | 9.7 | 0 |
| sonnet | a06-wrap | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 10,868 | 0.0294 | 7.1 | 0 |
| sonnet | a07-dedupe | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 10,019 | 0.0265 | 7.4 | 0 |
| sonnet | a08-version | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 9,965 | 0.0259 | 6.8 | 0 |
| sonnet | a09-account | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 10,735 | 0.0282 | 6.5 | 0 |
| sonnet | a10-rle | 0 | verified_change | claude-code/sonnet | yes | yes | pass | pass | 9,625 | 0.0237 | 6.1 | 0 |
| haiku | a01-roman | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 11,049 | 0.0012 | 8.4 | 0 |
| haiku | a02-median | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 9,954 | 0.0008 | 7.2 | 0 |
| haiku | a03-duration | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 14,575 | 0.0015 | 9.4 | 0 |
| haiku | a04-chunk | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 10,007 | 0.0009 | 7.1 | 0 |
| haiku | a05-snake | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 15,777 | 0.0023 | 16.9 | 0 |
| haiku | a06-wrap | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 14,717 | 0.0017 | 11.2 | 0 |
| haiku | a07-dedupe | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 24,061 | 0.0032 | 21.1 | 0 |
| haiku | a08-version | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 10,495 | 0.0011 | 8.3 | 0 |
| haiku | a09-account | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 10,740 | 0.0011 | 8.3 | 0 |
| haiku | a10-rle | 0 | verified_change | claude-code/haiku | yes | yes | pass | pass | 13,582 | 0.0013 | 8.2 | 0 |

## Against the target

- Target: at least 29/30 runs that edit, verify, exit 0 and pass the hidden check afterwards. Result: **30/30**.
- Target: 0 runs that exit 0 while the hidden check fails. Result: **0**.
- Tool-call markup in any message event or final message: **0** of 30 runs (the markup pattern the runner counts: `<tool`, `</tool>`, `<invoke`, `</invoke>`, `<function_calls>`, `<function=`, `<parameter`).
- 0.5.20 on its auto-picked default (`claude-code/sonnet`): 0/2 verified, both exit 0 with the tests failing (research/r060/throng-hands-on.md).

Costs are list-price equivalents billed to the Claude plan (Claude Code's own `total_cost_usd` per call). Median wall time per run: 8.2 s.
