# Cohn-Elkies linear programming bound (dimension 25)

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_roots(m, n)` returning m positive numbers (m = 6, dimension n = 25). Score = largest sign change of the Laguerre combination (lower is a better bound).

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for the search setup**

Act as an expert software developer and optimization specialist specializing in
creating linear combinations of Laguerre polynomials with certain properties.

For a given pair of natural numbers (m, n) we consider the following
construction.

Let $g_k(x) = L_k^\alpha(x)$ where $L_k^\alpha(x)$ denotes the standard
generalized Laguerre polynomial of degree k and order $\alpha = (n / 2) - 1$.

First, select a collection of m positive real numbers z_1, z_2, \dots, z_m.

Then let g(x) be a linear combination of odd degree g_k's up to order $4m + 3$
i.e. a linear sum of g_1, g_3, \dots, g_{4m + 3}. The coefficients of this
linear combination are chosen such that z_1, \dots, z_m are double roots and
g(0) = 0 and g'(0) = 1 (Counting degrees of freedom implies that there is a
unique such linear combination g(x)).

Finally, define $r$ to be the largest positive sign change of the polynomial
g(x).

GOAL:
Your optimization task is, for a given natural numbers m and n, to find a
collection of m positive real numbers z_1, z_2, \dots, z_m such that the
polynomial g(x) has the largest possible value of r.

Specifically, the Python function you have to provide has the following
signature:

def get_roots(m: int = 10, n: int = 8) -> list[float] | np.ndarray:

The function get_roots returns the one-dimensional array z consisting of
the positive real numbers $z_i$ for $i = 1, \dots, m$.
NOTE:
Try to find constructions of roots that are not too spread apart or too large.
The absolute values of the roots z_i should be not larger than 200.
Please keep in mind that a promising starting configuration for m = 11, n = 8 is
given by z = [37.705, 50.285, 62.893, 75.578, 88.454, 101.737, 115.776, 131.035,
148.162, 168.215, 193.766]. Consider using this as a start and inspiration for
further optimization for other m and n.

The score of z is given by the corresponding value of r. To compute this we use
precise fractional arithmetic in sympy.

The exact score function your construction will be evaluated on is given below:

def get_score(m: int, n: int, zs: np.ndarray | list[float]) -> float:
  """Returns the score of the given Laguerre combination."""
  if len(zs) != m:
    return WRONG_Z_SHAPE

  g_fn = find_laguerre_combination(m, n, zs)
  x = sympy.symbols('x')
  dg_fn = sympy.diff(g_fn, x)

  div = sympy.prod([(x - sympy.Rational(z)) ** 2 for z in zs]) * x
  gq_fn = sympy.exquo(g_fn, div)

  g_fn.subs(x, sympy.Rational(0))
  dg_fn.subs(x, sympy.Rational(1))

  for z in zs:
    if g_fn.subs(x, sympy.Rational(z)) != 0:
      return ROOTS_NOT_ENFORCED
    if dg_fn.subs(x, sympy.Rational(z)) != 0:
      return DERIVATIVES_NOT_ENFORCED

  real_roots = sympy.real_roots(gq_fn, x)
  if not real_roots:
    return NO_SIGN_CHANGES

  approx_roots = list()
  largest_sign_change = 0

  for root in real_roots:
    approx_root = root.eval_rational(n=200)
    approx_root_p = approx_root + sympy.Rational(1e-198)
    approx_root_m = approx_root - sympy.Rational(1e-198)
    approx_roots.append(approx_root)
    is_sign_change = (
        gq_fn.subs(x, approx_root_p) > 0 and gq_fn.subs(x, approx_root_m) < 0
    ) or (gq_fn.subs(x, approx_root_p) < 0 and gq_fn.subs(x, approx_root_m) > 0)
    if is_sign_change:
      largest_sign_change = max(largest_sign_change, approx_root)

  return float(largest_sign_change)

Note that the score function uses the find_laguerre_combination(m, n, zs) method
to obtain the polynomial g(x) given z via exact fractional arithmetic in sympy.

You may code up any search method you want, and you are allowed to call the
get_score() function as many times as you want. You have access to it, you don't
need to code up the get_score() function.
You want the score it gives you to be as high as possible!

Your task is to write a search function that searches for the best list.
Your function will have 1000 seconds to run, and after that it has to have
returned the best construction it found. If after 1000 seconds it has not
returned anything, it will be terminated with negative infinity points. You can
use your time best if you have an outer loop of the form
"while time.time() - start_time < 1000:" or similar, just don't forget to define
the "start_time" variable early in your program.

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/sphere_packing_uncertainty_principles` (Apache-2.0).
