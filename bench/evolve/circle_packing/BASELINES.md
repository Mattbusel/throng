# Published baselines: circle packing (sum of radii, unit square)

**Provenance note.** These rows were written without network access, from
memory of the cited sources. Nothing here has been re-checked against the
source text, so every number is marked **unverified** until someone opens the
URL and confirms it. Do not quote them as confirmed. Sample counts in particular
are rough and system-defined (what counts as a "sample" differs per system).

| System | n=26 best | n=32 best | Samples | Source | Status |
|---|---|---|---|---|---|
| Previous SOTA (before AlphaEvolve) | 2.634 | 2.936 | n/a | AlphaEvolve paper, Appendix B.12 | unverified |
| AlphaEvolve | 2.635 | 2.937 | not reported per problem | https://storage.googleapis.com/deepmind-media/DeepMind.com/Blog/alphaevolve-a-gemini-powered-coding-agent-for-designing-advanced-algorithms/AlphaEvolve.pdf ; results notebook https://github.com/google-deepmind/alphaevolve_results | unverified |
| OpenEvolve | ~2.634 (about 99.97% of AlphaEvolve) | not reported | ~800 iterations | https://github.com/codelion/openevolve (examples/circle_packing) | unverified |
| ShinkaEvolve | ~2.6360 | not reported | ~150 samples | https://arxiv.org/abs/2509.19349 ; https://github.com/SakanaAI/ShinkaEvolve | unverified |
| throng evolve | see `results/*.json` | see `results/*.json` | per run | this repo | measured by you |

Evaluator difference to note: this repo's evaluator uses the rule in the task
statement (tolerance 1e-9 on containment and on pairwise overlap, exactly n
circles, r > 0). The OpenEvolve and ShinkaEvolve evaluator source could not be
read offline, so it is unverified that their checks are identical (for example
whether they also apply a tolerance of 1e-9 to wall containment, or accept
r = 0). Compare against a published number only after reading their evaluator.
