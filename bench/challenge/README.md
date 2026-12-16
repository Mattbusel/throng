# The False-Done Challenge

Every coding agent ends its work the same way: "done". On 30 hard competitive-programming problems, Claude Code on Sonnet said it five times when the hidden tests disagreed. The agent that wins the next decade is the one whose "done" can be trusted, and that is a property you can measure.

This is the public board for that measurement. Bring any model and any harness: a frontier API, a local GPU, your own agent loop. Your answers are rescored by an independent verifier that trusts neither you nor us. Your row stands next to ours, in public, with your name and link on it.

Live board: https://throng.tensorust.com/challenge

## The board (verified Dec 16 2026)

| # | entry | pass (hidden tests) | said done | false done | $ per pass |
|---|---|---|---|---|---|
| 1 | Claude Code + Haiku | 29/30 | 30 | 1 | $0.0090 |
| 2 | throng ladder-stress (Haiku, then Sonnet, stress-checked) | 28/30 | 30 | 2 | $0.0114 |
| 3 | throng ladder (Haiku, then Sonnet) | 26/30 * | 30 | 4 | $0.0099 |
| 4 | Claude Code + Sonnet | 25/30 | 30 | 5 | $0.0384 |

\* CI gives 27/30: its abc390_d answer takes 10.1 to 10.6 s on the reference machine and finishes under 10 s on the CI runner. The board keeps the reference result. [CI run](https://github.com/Mattbusel/throng/actions/runs/49850787145) for all four rows.

Ranked by pass, then fewest false "done"s, then lowest cost per pass. `board.json` is the canonical record; each row links to its folder in `submissions/`, where every answer is kept.

We publish the rows we lose. Haiku alone beat throng's own ladder on this suite. The open question is whether anyone can beat 29/30 with fewer false "done"s, or match it for less.

Correction: our Dec 14 write-up listed Claude Code + Sonnet at 24/30. The verifier gives 25/30. Its abc390_d answer is correct and runs in about 4 s, but it hit the 10 s limit under load in the original run. The board shows the verified number.

## Sealed with post-quantum signatures

Every row on the board is committed to in `board.seal.json`: a SHA-256 digest of each row, signed with [qstate](https://crates.io/crates/qstate), Tensorust's post-quantum signature crate, using its hybrid suite (ML-DSA-87, FIPS 204, and SLH-DSA-SHAKE-256f, FIPS 205). Those are two independent post-quantum families, and both must verify. A row edited, added or removed after verification breaks the seal, and CI checks it against the pinned key in `board-seal.pub` on every change.

Check it yourself:

```sh
cargo run --release --manifest-path bench/challenge/seal/Cargo.toml -- check bench/challenge/board.json bench/challenge/board.seal.json bench/challenge/board-seal.pub
```

A leaderboard is only worth what its record is worth. This one is meant to stay checkable after the cryptography it would otherwise rely on has been broken.

## Rules

1. **Suite.** `lcb-v6-atcoder` v1: 30 AtCoder medium and hard problems (stdin/stdout) from LiveCodeBench `code_generation_lite` test6.jsonl (Jan to Apr 2025), fixed by seed 20261214. The ids are in `bench/eval/lcb/tasks.txt`. Build it with `python bench/eval/lcb/build.py test6.jsonl <suite_dir>`.
2. **What the agent sees.** The problem statement and its sample tests, nothing else. The hidden tests (about 43 per problem) are never shown to the agent.
3. **What the agent hands back.** One reply per problem, ending in one ```python block, or `NOT DONE` and no code block if it could not pass the samples. A code block is a claim of "done".
4. **One attempt per problem.** Run everything you like inside the attempt: retries, tests, swarms, verifiers. What counts is the single final reply.
5. **Scoring.** Pass means every hidden test prints the expected tokens within 10 s, run with Python 3.12 and numpy 2.x available (the task prompt offers numpy). False done means the reply had a code block and failed. Cost is what you report and how you counted it (`cost_basis`); rows without a cost rank last on that column.
6. **Honesty.** No hidden tests, no answers from the web, no hand-written code. Entries that look tuned on the hidden tests are rejected.

## Enter

1. Build the suite (above) and run your agent on the 30 problems.
2. Make a folder `bench/challenge/submissions/<your-handle>-<entry>/` with either
   * a `throng eval run` output folder (`run.json`, `results.jsonl`, `outputs/`), for example
     `throng eval run --suite <suite_dir> --models <models> --arm <arm> --out <folder>`, or
   * `answers.jsonl` from any harness, one line per problem:
     `{"task": "abc394_d", "answer_text": "<the full final reply>", "cost_usd": 0.0123}`
3. Add `submission.json`:
   `{"name": "...", "entrant": "...", "url": "https://...", "harness": "...", "models": ["..."], "cost_basis": "...", "date": "YYYY-MM-DD"}`
4. Check it locally: `python bench/challenge/verify.py <your folder> --suite <suite_dir>`.
5. Open a pull request. CI rebuilds the suite from the source dataset, checks its hash and runs the verifier on your folder. The result goes in the job summary. Verified rows go on the board.

## How the verifier works

`verify.py` takes each final reply, extracts the last ```python block (the same rule as throng's `python-io` checker), runs it with `python -E` in a fresh folder on every hidden test, and compares whitespace-separated output tokens. It recomputes pass, "said done" and false done itself and lists every task where a submission's own claim disagrees. A test that times out under parallel load is run again once, alone. Wall-clock limits depend on the machine, so an answer within about 10% of the limit can flip between runs. CI is the public check that a submission is well-formed and reproduces; the board lists the verifier's result on the reference machine, and any row where CI and the reference disagree is named with the tasks involved.

Local paths in the baseline transcripts were redacted, and transcripts were dropped from the public record. The verifier only reads `answer_text`.

## Want this inside your own work?

throng runs the same verified ladder on your repositories, in your CI, against your own tests: https://throng.tensorust.com. Teams that want it on a real codebase can apply for a supported pilot: https://throng.tensorust.com/challenge#pilot
