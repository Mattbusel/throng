# Uncertainty principle: upper bound

Objective: **minimize** the score printed by the evaluator (`--direction min`).

## What your program must provide

`get_roots(m)` returning m positive numbers z_i (m = n). Score = r/(2 pi), r the largest sign change of the Laguerre combination with double roots at z_i.

It is run by `evaluator.py` in a child process with a 600 s time limit, so keep any internal search budget well below that. These scoring functions and `np` are already in its globals.

## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)

**Prompt for the search setup**

You are a research mathematician and an expert software developer.
Your task is to optimize linear combinations of Laguerre polynomials with
certain properties.

For a given pair of natural number m we consider the following
construction.

Let $g_k(x) = L_k^\alpha(x)$ where $L_k^\alpha(x)$ denotes the standard
generalized Laguerre polynomial of degree k and order $\alpha = (1 / 2) - 1$.

First, select a collection of m positive real numbers z_1, z_2, \dots, z_m.

Then let g(x) be a linear combination of even degree g_k's up to order $4m + 3$
i.e. a linear sum of g_0, g_2, \dots, g_(4m + 2). The coefficients of this
linear combination are chosen such that z_1, \dots, z_m are double roots and
g(0) = 0 and g'(0) = 1 (Counting degrees of freedom implies that there is a
unique such linear combination g(x)).

Finally, define $r$ to be the largest positive sign change of the polynomial
g(x).

GOAL:
Your optimization task is, for a given natural number m, to find a
collection of m positive real numbers z_1, z_2, \dots, z_m such that the
polynomial g(x) has the smallest possible value of r.

Specifically, the Python function you have to provide has the following
signature:

def get_roots(m: int) -> list[float] | np.ndarray:

The function get_roots returns the one-dimensional array z of size m consisting
of the positive real numbers $z_i$ for $i = 1, \dots, m$.

HINTS:
1. For m = 5, the following list is a good initial guess:
[3.6331003, 5.6714292, 33.09981679, 41.1543366, 50.98385922]

2. Try to find constructions of roots that are not too spread apart or too
large. The absolute values of the roots z_i should be not larger than 300.

The score of z is given by the corresponding value of r. To compute this use
precise fractional arithmetic in sympy.

The exact score function your construction will be evaluated on is given below:

def get_score(zs: np.ndarray | list[float]) -> float:
  """Returns the score of the given Laguerre combination."""

  g_fn = find_laguerre_combination(zs)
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

  return np.sqrt(float(largest_sign_change) / 2 / np.pi)

Note that the score function uses the find_laguerre_combination(zs) method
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
the "start_time" variable early in your program. You may choose n, the length of
the list, to be anything in this experiment. Larger values of n have more
potential for bigger scores, but the search space is larger so they are harder
to find. You'll have to balance it accordingly!

**Prompts for search setup with starting hints for 5 roots**

You are a research mathematician and an expert software developer.
Your task is to optimize linear combinations of Laguerre polynomials with
certain properties.

For a given pair of natural number m we consider the following
construction.

Let $g_k(x) = L_k^\alpha(x)$ where $L_k^\alpha(x)$ denotes the standard
generalized Laguerre polynomial of degree k and order $\alpha = (1 / 2) - 1$.

First, select a collection of m positive real numbers z_1, z_2, \dots, z_m.

Then let g(x) be a linear combination of even degree g_k's up to order $4m + 3$
i.e. a linear sum of g_0, g_2, \dots, g_(4m + 2). The coefficients of this
linear combination are chosen such that z_1, \dots, z_m are double roots and
g(0) = 0 and g'(0) = 1 (Counting degrees of freedom implies that there is a
unique such linear combination g(x)).

Finally, define $r$ to be the largest positive sign change of the polynomial
g(x).

GOAL:
Your optimization task is, for a given natural number m, to find a
collection of m positive real numbers z_1, z_2, \dots, z_m such that the
polynomial g(x) has the smallest possible value of r.

Specifically, the Python function you have to provide has the following
signature:

def get_roots(m: int) -> list[float] | np.ndarray:

The function get_roots returns the one-dimensional array z of size m consisting
of the positive real numbers $z_i$ for $i = 1, \dots, m$.

HINTS:
1. For m = 5, the following list is a good initial guess:
[3.6331003, 5.6714292, 33.09981679, 41.1543366, 50.98385922]
Similarly, for m = 2 a good initial guess is:
[5.00115031, 42.3186769]
For m = 6, the following list is a good initial guess:
[41.65007642, 40.31923115, 40.14619073, 5.54073594, 45.31997179, 3.60084242]
2. For m = 6 try using the above construction for m = 5 and adding a new root
e.g. around 60. Then try optimizing the roots further starting from there.
3. Try to find constructions of roots that are not too spread apart or too
large. The absolute values of the roots z_i should be not larger than 300.

The score of z is given by the corresponding value of r. To compute this use
precise fractional arithmetic in sympy.

SCORING:
The exact score function your construction will be evaluated on is given below:

def get_score(zs: np.ndarray | list[float]) -> float:
  """Returns the score of the given Laguerre combination."""

  g_fn = find_laguerre_combination(zs)
  x = sympy.symbols('x')
  dg_fn = sympy.diff(g_fn, x)

  div = sympy.prod([(x - sympy.Rational(z)) ** 2 for z in zs]) * x
  gq_fn = sympy.exquo(g_fn, div)

  g_fn.subs(x, sympy.Rational(0))
  dg_fn.subs(x, sympy.Rational(1))

  for z in zs:
    if g_fn.subs(x, sympy.Rational(z)) != 0:
      return -ROOTS_NOT_ENFORCED
    if dg_fn.subs(x, sympy.Rational(z)) != 0:
      return -DERIVATIVES_NOT_ENFORCED

  real_roots = sympy.real_roots(gq_fn, x)
  if not real_roots:
    return -NO_SIGN_CHANGES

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

  return -np.sqrt(float(largest_sign_change) / 2 / np.pi)

Note that the score function uses the find_laguerre_combination(zs) method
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
the "start_time" variable early in your program. You may choose m, the length of
the list, to be anything in this experiment. Larger values of m have more
potential for bigger scores, but the search space is larger so they are harder
to find. You'll have to balance it accordingly!

---
Source: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; https://github.com/google-deepmind/alphaevolve_repository_of_problems, commit 8f447457957deac61e28bf1676746f0753b3b2f8, `experiments/sphere_packing_uncertainty_principles` (Apache-2.0).
