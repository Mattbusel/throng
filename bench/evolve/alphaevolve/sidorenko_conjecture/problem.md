# Sidorenko's conjecture (Moebius graph)

Objective: **maximize** the score printed by the evaluator (`--direction max`).

## What your program must provide

`search_for_best_adjacency_matrix()` returning (30 x 30 matrix with entries in [0,1], advice string). `score_weighted` is available.

It is run by `evaluator.py` in a child process with a 180 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt used**

Act as an expert software developer and graph theorist specializing in finding
counterexamples to Sidorenko's conjecture. You will be trying to come up with a
counterexample to this conjecture, that is, a graphon G such that a particular
bipartite graph H has few homomorphisms into it relative to its density. The
graph H will be the Mobius graph, that is fixed. Your task is to find a good
candidate for G. All entries of the adjacency matrix of G will have to be
values between 0 and 1 (as G is a graphon).

As a reminder, this is the function you have to optimize:

def score_weighted(adjacency_matrix: Matrix) -> np.double:
  """Weighted score function for Sidorenko conjecture for Mobius graph.

Let H = K_(5,5) - C_10. For input weighted graph G (with adjacency matrix),
  this function computes:
  (2 * weighted_edges(G))^15 / (v(G)^20 * hom(H, G)) - 1
  where v(G) is the number of vertices, weighted_edges(G) is the sum of edge
  weights, and hom(H, G) is the weighted homomorphism count from H to G.
  A positive score would suggest a counterexample to (weighted) Sidorenko's
  conjecture.

Args:
    adjacency_matrix: Weighted adjacency matrix of the graph.

Returns:
    A score in [-1, infinity). Returns -1 if hom(H, G) = 0 or no edges.
  """

vertices: int = int(np.shape(adjacency_matrix)[0])
  if vertices != 30:
    return -1.0

# clip all the weights to be in [0, 1]
  adjacency_matrix = np.clip(adjacency_matrix, 0, 1)

# make sure that the adjacency matrix is symmetric
  adjacency_matrix = (adjacency_matrix + adjacency_matrix.T) / 2

# If the matrix is near-constant, return -1
  if np.max(adjacency_matrix) - np.min(adjacency_matrix) < 0.1:
    return -1.0

# If the standard deviation of the matrix is small, return -1
  if np.std(adjacency_matrix) < 0.1:
    return -1.0

weighted_twice_edges: float = np.sum(adjacency_matrix)  # Sum of all weights
  if weighted_twice_edges == 0:
    return -1.0

homomorphisms: float = count_homomorphisms_mobius_graph_weighted(
      adjacency_matrix
  )
  if homomorphisms == 0:
    return -1.0

numerator_weighted: float = (weighted_twice_edges15) - (
      vertices20
  ) * homomorphisms
  denominator_weighted: float = (vertices**20) * homomorphisms

return np.double(numerator_weighted / denominator_weighted)

Your task is to write a randomized search function that searches for the best
adjacency matrix. Your function will have 1000 seconds to run, and after that
it has to have returned the best construction it found. If after 1000 seconds
it has not returned anything, it will be terminated with negative infinity
points. You can use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to
define the "start_time" variable early in your program. The number of vertices,
n, will be fixed at 30 in this experiment.

You may code up any search method you want, and you are allowed to call the
score_weighted() function as many times as you want. You have access to it, you
don't need to code up the score_weighted() function.

Your function will also return an "advice" string. You can put into this
anything you want! Future generations will see this advice, and may follow it if
they choose to. I would recommend you put into here anything you have discovered
in your 1000 seconds -- things that seemed to work well, things that didn't work
well, what you would have tried if you had more time, some creative encouraging
words, etc. If you have no clue how to get a counterexample, feel free to say
so in the "advice", honesty is much preferred over false leads.

Constant matrices would receive a good score, but they are local optima and
clearly not interesting. Because of this, your constructions receive a penalty
if they are too close to the constant function, as you can see in the
score_weighted() function above. The counterexample will have to look very
different from a constant matrix.

Unfortunately we don't have a good idea what the counterexample will look like,
only that standard optimization methods have not been able to find it so far. We
know the counterexample will NOT be a nice, structured, regular object. So do
not hesitate to try unconventional and randomized methods, this problem is going
to be all about exploring novel ideas and trying enough random constructions
until we get lucky. Have fun!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/sidorenko_conjecture` (Apache-2.0).
