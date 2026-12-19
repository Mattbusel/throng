# Proof strength: a stronger examiner, 3 requirement-tied tests, and the "raised inside" keep rule (throng 0.6.0)

Measured Dec 19 2026 on Windows, natively (no Docker), on the 6 SWE-bench Verified development tasks the earlier proof measurements used. Raw rows: [proof-strength-0.6.jsonl](proof-strength-0.6.jsonl). Examiner replies: [proof-strength-0.6-raw/](proof-strength-0.6-raw/). Driver and helpers: [`bench/proof-strength/`](../proof-strength/) around [`crates/harness/examples/proof_bench.rs`](../../crates/harness/examples/proof_bench.rs). How the gate works: [docs/DETAILS.md, "The proof gate"](../../docs/DETAILS.md#the-proof-gate).

Status: **Experimental.** n = 6 tasks, 2 trials each, and these tasks were used to develop the gate.

## Why

On several Django tasks in earlier runs, the kept proof tests failed on the starting commit and passed on the change, yet the official hidden tests still failed: the examiner had tested one aspect of the goal. And the keep rule discarded tests whose failure on the starting commit was the bug itself, such as a `TypeError` raised deep inside the code when the goal says "accept X". Three changes target that:

1. **Examiner one rung stronger than the worker.** For a `claude-code/haiku` worker the examiner is `claude-code/sonnet` (configurable with `[proof] examiner`).
2. **Requirements first, then K = 3 tests.** The examiner lists every requirement and behaviour the goal states, including its error and edge cases, then writes 3 tests, each tied to one listed requirement. It still uses only inputs and results the goal states, and still never sees the diff or the transcript.
3. **Keep rule extension.** A test is also kept when its failure on the starting commit is an exception raised inside the code under test: the innermost frame of the traceback the runner prints is in a non-test source file of the repository (never the test file, a test folder, site-packages or the standard library). Exceptions raised in the test's own frame stay discarded.

## What was measured

| Task | Runner | Wrong fix written by hand (fails the official FAIL_TO_PASS test) |
| --- | --- | --- |
| django__django-14434 | Django's `tests/runtests.py` | none |
| django__django-15467 | Django's `tests/runtests.py` | `choice-field`: applies a custom `empty_label` in `formfield_for_choice_field`, the code at the line number the issue names, not in `formfield_for_foreignkey` |
| django__django-16116 | Django's `tests/runtests.py` | none |
| sympy__sympy-22456 | sympy's `bin/test` | `atom-only`: makes `String` an `Atom` (half of the reference fix) without a `func` that rebuilds it from no arguments |
| sympy__sympy-24562 | sympy's `bin/test` | `isdigit`: converts a digit-string denominator to `int` first, so `Rational('0.5', '100')` is right but `Rational('1.5', '1.5')` still multiplies a string |
| sphinx-doc__sphinx-9320 | pytest | none |

For each task and trial: one examiner call (`claude-code/sonnet`, k = 3, the issue text as the goal), the keep rule on the starting commit, then every kept test against the reference fix (a kept test that fails there is a false reject), the untouched starting commit (every kept test should fail there) and the wrong fix. "Before (c)" counts the tests the assertion-only rule keeps on the same replies: the extension only adds tests, so this isolates its effect. 12 examiner calls in total (the limit was 16).

## Results

| | Value |
| --- | --- |
| Tests written | 36 (12 replies of 3) |
| Kept, assertion-only rule (before the extension) | **21 / 36 (58%)**; at least 1 kept on 9 of 12 task trials |
| Kept, with the "raised inside" extension | **27 / 36 (75%)**; at least 1 kept on 11 of 12 task trials |
| Kept tests that pass on the reference fix | **27 / 27 (100%)** (target: at least 90%); the 6 added by the extension: 6 / 6 |
| Kept tests that fail on the starting commit | 27 / 27 |
| Wrong fixes rejected | **4 of 6 runs**: `choice-field` 2 / 2, `atom-only` 2 / 2, `isdigit` 0 / 2 |

Per task and trial:

| Task | Trial | Kept before | Kept after | Reference fix | Wrong fix |
| --- | --- | --- | --- | --- | --- |
| django__django-14434 | 1 | 1 | 1 | passes 1/1 | |
| django__django-14434 | 2 | 0 | 0 | (no proof) | |
| django__django-15467 | 1 | 3 | 3 | passes 3/3 | rejected (3 kept tests fail) |
| django__django-15467 | 2 | 3 | 3 | passes 3/3 | rejected (3) |
| django__django-16116 | 1 | 1 | 1 | passes 1/1 | |
| django__django-16116 | 2 | 3 | 3 | passes 3/3 | |
| sphinx-doc__sphinx-9320 | 1 | 2 | 2 | passes 2/2 | |
| sphinx-doc__sphinx-9320 | 2 | 3 | 3 | passes 3/3 | |
| sympy__sympy-22456 | 1 | 0 | 3 | passes 3/3 | rejected (3) |
| sympy__sympy-22456 | 2 | 0 | 3 | passes 3/3 | rejected (3) |
| sympy__sympy-24562 | 1 | 3 | 3 | passes 3/3 | **accepted** |
| sympy__sympy-24562 | 2 | 2 | 2 | passes 2/2 | **accepted** |

What the numbers say:

- **The extension decided one task.** On sympy__sympy-22456 every test the examiner wrote failed on the starting commit with a `TypeError` raised inside `sympy/codegen/ast.py` (`String` cannot be rebuilt from its arguments: the bug the goal describes). The assertion-only rule kept none of the 6, so the gate would have read `none_kept` and accepted the `atom-only` wrong fix on existing tests alone. With the extension all 6 were kept, all 6 pass on the reference fix, and the wrong fix is rejected on both trials.
- **No false reject was measured.** All 27 kept tests pass on the reference fix.
- **Coverage is still incomplete.** On sympy__sympy-24562 the examiner listed three requirements, all about a decimal string over an integer string (`Rational('0.5', '100')`), and its tests never used a non-integer denominator string, so the `isdigit` partial fix passed them. Proof still means "passed independent tests written from the goal", not "met every part of the goal".
- Discards: 8 tests passed on the starting commit (they do not reach the bug), and on sphinx-doc__sphinx-9320 trial 1 one test hung on the starting commit (the bug re-prompts forever) and was discarded as timed out.

## Cost

12 examiner calls, $0.409 list-price equivalent in total, billed to a Claude plan: $0.007 to $0.076 per call (mean $0.034), 5 to 21 s each. Sonnet's list price per token is 20 times Haiku's, so a Sonnet examiner costs more per call than the Haiku examiner it replaces as the default for a Haiku session (the earlier Haiku runs on these tasks, with k = 2 and the older prompt, cost $0.002 to $0.006 per call: [proof-unittest-0.6.md](proof-unittest-0.6.md)).

## Changes made while measuring

sympy's runner prints a traceback header wider than the terminal with no underscores around it. A long proof path and test name (`sympy\codegen\tests\test_throng_proof_2.py:test_string_with_spaces_args_invariance`) did that on sympy__sympy-22456 trial 1, and the keep rule could not find the section, so it read the test as an error with no traceback and discarded it. The keep rule now also reads a bare header that follows a line of underscores. The two sympy tasks were re-graded from their saved replies with the final build (no new model call); the rows above are the final build's. Before the change, sympy__sympy-22456 kept 2 tests on trial 1 and 1 on trial 2, every other row was the same.

## Caveats

- n = 6 tasks, 2 trials each, all on Windows with Python 3.8 to 3.9 environments. These tasks were used to develop the gate, so these are not held-out numbers.
- The worker is not part of this measurement: the examiner and the keep rule are, with the examiner a haiku worker would get by default. The earlier Haiku numbers on the same tasks used k = 2 and the older prompt, so this is not a controlled comparison of the examiner model alone.
- 3 hand-written wrong fixes, each checked against the official FAIL_TO_PASS test by reading it, not by running the hidden tests.
