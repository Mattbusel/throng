# Converger benchmark (interim)

Four configurations on the same model (Claude Haiku, through Claude Code):
A standalone Haiku (one call, no tools), B one throng agent, C a throng swarm of 4,
D the Converger (`throng converge`). Matched caps: 6M tokens, 30 minutes per run.
Every run is graded by an independent verifier with held-out tests no configuration sees.
The task suite itself (repos, held-out tests, reference solutions) is kept out of this
repository so it stays held out.

Status (Dec 16 2026): pilot on 4 dev tasks only. See RESULTS-pilot.md. The pilot found
three Converger defects (premature convergence before the terminal reality was sealed;
timed-out acceptance probes ignored instead of counted as unmet; Windows quoting in
world hooks); all three are fixed on this branch and the held-out evaluation is next.
No claim of advantage is made from the pilot.
