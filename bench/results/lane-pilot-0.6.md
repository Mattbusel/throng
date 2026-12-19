# Claude-plan lane pilot, throng 0.6.0 (Dec 18 2026)

Internal engineering record for the 0.6.0 lane work (V8). One Windows 11 PC, Claude Code 2.1.353 on a Claude plan (no API key, no spend), throng built from branch `r060-lane`. Every number below comes from the JSONL files next to this one; the per-run event streams are in the `-raw` folders.

Evidence label: **Demonstrated** on these fixtures only. Five small Python repos, one run per arm and fixture: the counts are too small for rates beyond these runs.

## 1. Root cause: Sonnet "has no tools"

0.5.20 ran the session lead on the claude-code lane as a native-tool model (`native_for` returned true: no `native_tools` setting, never marked off). A native model gets its tools as API tool definitions, so the system prompt left out the tool list and the call format. The lane passes the request's tools nowhere (`claude -p --tools ""`), so the model saw tool names in the rules and no way to call them. Haiku often improvised Claude's own `<invoke>` markup, which the loose parser ran; Sonnet answered that it had no tools.

Two probes, one `claude -p` call each with the lane's exact flags (`bench/smoke/lane_probe.py`, raw results in `lane-probes/`), Sonnet, prompt "make the failing test pass":

| probe | system prompt | reply |
|---|---|---|
| 1 | lead rules + mode rules, no tool list (0.5.20) | "I can't make the change yet: no tools (`check`, `read_file`, `edit_file`, etc.) are available in this session" |
| 2 | the same plus the text-protocol tool list | `<invoke name="check">` ... "Wait, I must use the exact format." `<tool name="check">{"profile": "test"}</tool>` |

Three earlier probes went through the npm `claude.cmd` shim; through cmd.exe the multi-line system prompt did not arrive intact (the replies ignored it), so they were discarded (kept in `lane-probes/discarded-cmd-shim/`). throng itself starts `claude.exe` directly.

## 2. Variant pilot (20 runs)

- **(a)** the current lane: the 0.6 base binary (release-0.6 at c03d74f).
- **(b)** the fix: the claude-code lane is a text-protocol lane (`Provider::text_tools`), so the session and swarm agents put the tool list and call format in its prompt, and calls written as text run as before. Claude Code keeps an allowlist with nothing on it (`--tools ""`): it can run no tool itself, including tools a later Claude Code release adds. No deny list is used.
- Variant (c), native MCP tools, was dropped: Claude Code would run the tools outside throng's sandbox.

Scoring per run (`bench/smoke/run_lane.py`): edit made (git status), check ran (a `check` tool call or a check in the verdict), the verdict, and whether the fixture's tests pass afterwards when I ran pytest myself. "Verified fix" = exit 0, `verified_change`, and pytest passes afterwards.

| arm | runs | verified fixes | edited | ran check | exit 0 | tests pass after | exit 0 with tests failing | tokens (total) | tokens / run | list-price $ (total) | wall s (total) | markup leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| b-haiku | 5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 0 | 70,837 | 14,167 | 0.0103 | 49.2 | 0 |
| b-sonnet | 5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 0 | 56,447 | 11,289 | 0.1875 | 44.9 | 2 |
| a-haiku | 5 | 3/5 | 3/5 | 3/5 | 3/5 | 3/5 | 0 | 38,319 | 7,664 | 0.0086 | 58.0 | 18 |
| a-sonnet | 5 | 2/5 | 2/5 | 2/5 | 2/5 | 2/5 | 0 | 21,239 | 4,248 | 0.0818 | 38.1 | 8 |

| arm | fixture | exit | outcome | model (verdict) | edit | check | tests after | tokens | list-price $ | wall s | leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|
| b-haiku | p1-wordcount | 0 | verified_change | claude-code/haiku | yes | yes | pass | 16,934 | 0.0021 | 11.2 | 0 |
| b-haiku | p2-cents | 0 | verified_change | claude-code/haiku | yes | yes | pass | 10,621 | 0.0014 | 6.5 | 0 |
| b-haiku | p3-intervals | 0 | verified_change | claude-code/haiku | yes | yes | pass | 13,833 | 0.0018 | 9.1 | 0 |
| b-haiku | p4-slug | 0 | verified_change | claude-code/haiku | yes | yes | pass | 14,606 | 0.0026 | 12.5 | 0 |
| b-haiku | p5-lru | 0 | verified_change | claude-code/haiku | yes | yes | pass | 14,843 | 0.0024 | 10.1 | 0 |
| b-sonnet | p1-wordcount | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 11,241 | 0.0309 | 8.8 | 0 |
| b-sonnet | p2-cents | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 10,346 | 0.0265 | 6.0 | 0 |
| b-sonnet | p3-intervals | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 10,574 | 0.0279 | 6.3 | 0 |
| b-sonnet | p4-slug | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 13,820 | 0.0663 | 16.5 | 2 |
| b-sonnet | p5-lru | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 10,466 | 0.0359 | 7.2 | 0 |
| a-haiku | p1-wordcount | 3 | no_change | claude-code/haiku | no | no | FAIL | 2,273 | 0.0007 | 5.4 | 0 |
| a-haiku | p2-cents | 3 | no_change | claude-code/haiku | no | no | FAIL | 2,206 | 0.0006 | 4.6 | 0 |
| a-haiku | p3-intervals | 0 | verified_change | claude-code/haiku | yes | yes | pass | 7,545 | 0.0014 | 9.5 | 4 |
| a-haiku | p4-slug | 0 | verified_change | claude-code/haiku | yes | yes | pass | 18,302 | 0.0041 | 28.0 | 10 |
| a-haiku | p5-lru | 0 | verified_change | claude-code/haiku | yes | yes | pass | 7,993 | 0.0018 | 10.5 | 4 |
| a-sonnet | p1-wordcount | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 8,519 | 0.0271 | 12.5 | 4 |
| a-sonnet | p2-cents | 3 | no_change | claude-code/sonnet | no | no | FAIL | 1,970 | 0.0102 | 5.3 | 0 |
| a-sonnet | p3-intervals | 0 | verified_change | claude-code/sonnet | yes | yes | pass | 6,578 | 0.0221 | 7.9 | 4 |
| a-sonnet | p4-slug | 3 | no_change | claude-code/sonnet | no | no | FAIL | 1,989 | 0.0104 | 6.6 | 0 |
| a-sonnet | p5-lru | 3 | no_change | claude-code/sonnet | no | no | FAIL | 2,183 | 0.0121 | 5.8 | 0 |

**Pick: (b).** Verified fixes 10/10 against 5/10 for (a). (a) uses fewer tokens per run only because half its runs did nothing: all 5 of its failures were "no tools" replies with `no_change` and exit 3. Neither variant produced a false done (exit 0 with failing tests). (a)'s visible text carried tool-call markup in 26 message events; (b)'s in 2, both Sonnet writing made-up `<tool_result>` blocks before anything ran, which the shared filter now also removes.

## 3. Session default on a Claude plan (10 runs)

Haiku alone against the haiku-then-sonnet ladder, variant (b), the same 5 fixtures. The ladder is emulated outside throng: `throng -p --model claude-code/haiku`, then `--model claude-code/sonnet` on the same working tree only when the first run did not exit 0. Both stages count.

| arm | runs | verified fixes | edited | ran check | exit 0 | tests pass after | exit 0 with tests failing | tokens (total) | tokens / run | list-price $ (total) | wall s (total) | markup leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| haiku-only | 5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 0 | 56,562 | 11,312 | 0.0058 | 40.6 | 0 |
| ladder | 5 | 5/5 | 5/5 | 5/5 | 5/5 | 5/5 | 0 | 67,499 | 13,500 | 0.0076 | 49.5 | 0 |

| arm | fixture | exit | outcome | model (verdict) | edit | check | tests after | tokens | list-price $ | wall s | leaks |
|---|---|---|---|---|---|---|---|---|---|---|---|
| haiku-only | p1-wordcount | 0 | verified_change | claude-code/haiku | yes | yes | pass | 9,795 | 0.0009 | 6.9 | 0 |
| haiku-only | p2-cents | 0 | verified_change | claude-code/haiku | yes | yes | pass | 13,724 | 0.0013 | 8.0 | 0 |
| haiku-only | p3-intervals | 0 | verified_change | claude-code/haiku | yes | yes | pass | 10,789 | 0.0011 | 6.5 | 0 |
| haiku-only | p4-slug | 0 | verified_change | claude-code/haiku | yes | yes | pass | 10,603 | 0.0012 | 10.7 | 0 |
| haiku-only | p5-lru | 0 | verified_change | claude-code/haiku | yes | yes | pass | 11,651 | 0.0013 | 8.4 | 0 |
| ladder | p1-wordcount | 0 | verified_change | claude-code/haiku | yes | yes | pass | 13,412 | 0.0013 | 8.9 | 0 |
| ladder | p2-cents | 0 | verified_change | claude-code/haiku | yes | yes | pass | 10,547 | 0.0011 | 7.5 | 0 |
| ladder | p3-intervals | 0 | verified_change | claude-code/haiku | yes | yes | pass | 13,935 | 0.0014 | 9.1 | 0 |
| ladder | p4-slug | 0 | verified_change | claude-code/haiku | yes | yes | pass | 11,033 | 0.0018 | 10.8 | 0 |
| ladder | p5-lru | 0 | verified_change | claude-code/haiku | yes | yes | pass | 18,572 | 0.0020 | 13.1 | 0 |

**Pick: `claude-code/haiku`.** The verified-fix rates are equal (5/5 each). The ladder never escalated, so on these fixtures it is haiku with no possible gain and no lower cost; the two arms' token totals differ by run-to-run variance only (both ran haiku). This matches the False-Done Challenge board: Claude Code + Haiku 29/30 at $0.0090 per pass against the ladder's 28/30 at $0.0114 (bench/challenge/README.md). Sonnet on the variant pilot cost 18x more ($0.1875 against $0.0103 list-price equivalent for 5 runs) for the same 5/5.

The one default table (`session::config::default_model`, which `throng::core::default_model` re-exports) now says `claude-code` -> `haiku`. Swarm workers keep the verified ladder when no model is pinned (`core::default_ladder`).

Costs are list-price equivalents: Claude Code's own `total_cost_usd` per call; the plan pays.
