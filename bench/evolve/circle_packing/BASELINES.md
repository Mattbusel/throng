# Published baselines: circle packing (sum of radii, unit square)

Checked against the sources on Dec 11 2026 (evaluator code read from both repos). "Samples" means
what each system calls one evaluated candidate; the definitions differ, so compare sample counts loosely.

| System | n=26 best | n=32 best | Samples | Source | Status |
|---|---|---|---|---|---|
| AlphaEvolve (DeepMind) | 2.635 (precise 2.6358627564136983 as quoted by later work) | 2.937 | not reported per problem | AlphaEvolve paper https://storage.googleapis.com/deepmind-media/DeepMind.com/Blog/alphaevolve-a-gemini-powered-coding-agent-for-designing-advanced-algorithms/AlphaEvolve.pdf ; precise value quoted in https://arxiv.org/pdf/2604.24372 | n=26 confirmed; n=32 value from the paper's table, not re-read |
| OpenEvolve | 2.635977394746595 (best_program in the repo) | not reported | 450 iterations (phase_1 x100, phase_2 x100, phase_2 x250, from repo provenance) | https://github.com/algorithmicsuperintelligence/openevolve/blob/main/examples/circle_packing/best_program_info.json | confirmed from the repo file |
| ShinkaEvolve (Sakana) | claims a new state of the art (above AlphaEvolve) | not reported | about 150 samples (Sakana's own claim) | https://sakana.ai/shinka-evolve/ ; https://arxiv.org/abs/2509.19349 | sample count is the vendor's claim; exact score not re-read |
| throng evolve 0.4 (e1-run1) | 2.6357429045 (exact rule) | not run | 150 samples, $1.12 list | ../results/circle_packing-26-e1-run1.json | measured, packing saved |

## Validity rules (read from the evaluator code)
- ShinkaEvolve `examples/circle_packing/evaluate.py`: `atol=0.0` on wall containment and on pairwise overlap (exact), radii >= 0, finite values, reported sum must match.
- OpenEvolve `examples/circle_packing/evaluator.py`: tolerance 1e-6 on containment and overlap, radii >= 0.
- This repo: tolerance 0 by default (exact, same as ShinkaEvolve), r > 0. `--tol 1e-6` reproduces OpenEvolve. A layout valid at 0 is valid under both, so throng's numbers are reported at 0.
- OpenEvolve's 2.635977 was checked under its own 1e-6 rule; under the exact rule it may need a tiny shrink. Re-check any external program with this evaluator at `--tol 0` before comparing.
