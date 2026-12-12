"""Per-problem choices for build.py: which notebook cells hold what, and how the
notebook's scoring function is called. Cell numbers refer to commit 8f44745."""

SPECS = []

# (notebook, cell): the cell ends in broken code from this marker on; drop it.
CUT_AT = {("arithmetic_kakeya_conjecture", 1): "\n) -> tuple[dict[str, float]"}


def spec(name, nb, pages, title, direction, prompt, interface, adapter, **kw):
    kw.update(name=name, nb=nb, pages=pages, title=title, direction=direction, prompt=prompt, interface=interface, adapter=adapter)
    SPECS.append(kw)


def fn(entry, args=""):
    """Call `entry` of the candidate; args is an expression in terms of n."""
    return "def call(ns, n):\n    return ns[%r](%s)\n" % (entry, args)


def returns(entry, expr, args=""):
    """A literal program that returns the notebook's stored construction."""
    return "def %s(%s):\n    return %s\n" % (entry, args, expr)


NONE_SEED = "seed written by throng: the notebook has no initial program"
TEXT_BEST = "reconstructed by throng from the notebook's text (the notebook has no program)"

# ---------------------------------------------------------------- page 1
KAKEYA_ADAPTER = fn("search_for_best_construction", "n, 3") + """
def verify(c, n):
    c = np.unique(np.asarray(c, dtype=np.int64), axis=0)
    if c.ndim != 2 or c.shape[1] != 3 or c.min() < 0 or c.max() >= n:
        return 0.0, False, "expected points of F_%d^3" % n
    if not is_valid_kakeya_numba(c, n, 3):
        return float(len(c)), False, "not a Kakeya set: some direction has no line inside the set"
    return float(len(c)), True, "Kakeya set of size %d" % len(c)
"""
spec("finite_field_kakeya", "finite_field_kakeya_problem", [1], "Finite field Kakeya sets (d = 3)", "min", [6],
     "`search_for_best_construction(p, d)` returning an integer array of points of F_p^d (here p = n, d = 3). Score = number of distinct points.",
     KAKEYA_ADAPTER, n=13, libs=["scipy", "numba"], timeout=120,
     verify=[(5, ["_is_point_in_construction", "is_valid_kakeya_numba"])], seed=[7], best=[4],
     reported="697", where="notebook cell 4, stored variable best_score_p13_d3_iqhd = -696.9994685376179 (size 697)")

NIKODYM_ADAPTER = fn("search_for_best_construction", "n, 3") + """
def verify(c, n):
    c = np.unique(np.asarray(c, dtype=np.int64), axis=0)
    if c.ndim != 2 or c.shape[1] != 3 or c.min() < 0 or c.max() >= n:
        return 0.0, False, "expected points of F_%d^3" % n
    s = calculate_score(c, n, 3)
    if not np.isfinite(s):
        return float(len(c)), False, "not a Nikodym set"
    return float(-s), True, "Nikodym set of size %d" % len(c)
"""
spec("finite_field_nikodym", "finite_field_nikodym_problem", [1], "Finite field Nikodym sets (d = 3)", "min", [19],
     "`search_for_best_construction(p, d)` returning an integer array of points of F_p^d (here p = n, d = 3). Score = number of distinct points.",
     NIKODYM_ADAPTER, n=5, libs=["scipy", "numba"], timeout=120,
     verify=[(24, ["_is_point_in_construction", "is_valid_nikodym_numba", "calculate_score"])], seed=[21], best=[22],
     reported="82", where="notebook cell 22, stored variable best_score_p5_d3_iqhd = -81.99990588967684 (size 82)",
     notes=["n = p = 5: the stored program's sets fail the notebook's own Nikodym check for p = 11, 13 and 17"])

# ---------------------------------------------------------------- autocorrelation
AC2 = fn("search_for_best_sequence") + """
def verify(s, n):
    if isinstance(s, np.ndarray):
        s = s.tolist()
    s = list(s) if isinstance(s, (list, tuple)) else s
    v = evaluate_sequence(s)
    return v, bool(np.isfinite(v)), "upper bound 2n max(f*f)/(sum f)^2 from %d steps" % len(s) if np.isfinite(v) else "not a list of finite numbers with sum >= 0.01"
"""
spec("autocorrelation_sidon", "autocorrelation_problems", [2], "Autocorrelation inequality (Sidon sets): upper bound", "min", [1, 24],
     "`search_for_best_sequence()` returning a list of non-negative step heights. `evaluate_sequence(seq)` is available.",
     AC2, verify=[21], seed=[26, (34, ["get_good_direction_to_move_into", "solve_convolution_lp"])], best=[(60, ["best_sequence"])],
     best_src=returns("search_for_best_sequence", "best_sequence"), timeout=60,
     reported="1.5032", where="problem page 2 comments table; notebook cell 60 title", prior="$1.50992$ Matolcsi-Vinuesa 8 Jul 2009")
# The initial program of cell 26 already contains the two helpers.
SPECS[-1]["seed"] = [26]

AC3 = fn("get_heights") + """
def verify(heights, n):
    h = np.asarray(heights, dtype=float)
    if h.ndim != 1 or h.size == 0 or not np.isfinite(h).all() or h.min() < 0 or h.sum() <= 0:
        return 0.0, False, "expected a list of non-negative finite heights"
    convolution_2 = np.convolve(h, h)
    num_points = len(convolution_2)
    x_points = np.linspace(-0.5, 0.5, num_points + 2)
    x_intervals = np.diff(x_points)
    y_points = np.concatenate(([0], convolution_2, [0]))
    l2_norm_squared = 0.0
    for i in range(len(convolution_2) + 1):
        y1 = y_points[i]
        y2 = y_points[i + 1]
        l2_norm_squared += (x_intervals[i] / 3) * (y1**2 + y1 * y2 + y2**2)
    norm_1 = np.sum(np.abs(convolution_2)) / (len(convolution_2) + 1)
    norm_inf = np.max(np.abs(convolution_2))
    return l2_norm_squared / (norm_1 * norm_inf), True, "lower bound from %d steps" % len(h)
"""
spec("autocorrelation_l2", "autocorrelation_problems", [3], "Autocorrelation L2 inequality: lower bound", "max", [90],
     "`get_heights()` returning a list of non-negative step heights of f.",
     AC3, seed_src="def get_heights():\n    return [1.0] * 50\n", seed_origin=NONE_SEED, best=[(91, ["heights_sequence_2"])],
     best_src=returns("get_heights", "heights_sequence_2"), timeout=60,
     reported="0.8962", where="problem page 3 comments table", prior="$0.901564$ Boyer-Li Nov 2024 / 10 Aug 2025",
     notes=["cell 92's top-level verification statements are wrapped in verify()"])

AC6 = """
def call(ns, n):
    return ns["list_of_functions"]()

def verify(result, n):
    funs = result[0]
    scores = [score_all_function_shifts(f)[0] for f in funs]
    best = float(np.min(scores))
    return -best, bool(np.isfinite(best)), "negated best LHS/RHS over %d functions" % len(funs)
"""
spec("autocorrelation_difference_bases", "autocorrelation_difference_bases", [6], "Autocorrelation related to difference bases", "max", [3],
     "`list_of_functions()` returning (list of callables R -> R, list of their descriptions).",
     AC6, verify=[(1, ["score_function", "score_all_function_shifts"])], seed=[2], in_child=True, timeout=600, skip_seed=True,
     notes=["seed not scored: the notebook's numerical integration takes hours for the 8 initial functions"])

DB = fn("search_for_best_basis") + """
def verify(basis, n):
    if isinstance(basis, np.ndarray):
        basis = basis.tolist()
    r = get_score(basis)
    if isinstance(r, tuple) or r is None or not np.isfinite(r) or r <= 0:
        return 0.0, False, "not a list of integers covering the difference 1 (at most 2000 elements)"
    return float(r), True, "|B|^2/v for a basis of %d elements" % len(set(basis))
"""
spec("difference_bases", "difference_bases", [7], "Difference bases: minimize |B|^2 / v", "min", [2],
     "`search_for_best_basis()` returning a list of non-negative integers B. Score = |B|^2 / v where {1..v} are all differences of B (the notebook's data cell reports this positive value). `combine_A_B` and `get_score` are available.",
     DB, libs=["scipy", "numba"], verify=[(1, ["combine_A_B", "get_score"])], seed=[3], budget=10,
     best=[(1, ["A", "B"])], best_src=returns("search_for_best_basis", "combine_A_B(A, B, 89**2 + 89 + 1)"), timeout=120)

# ---------------------------------------------------------------- Kakeya needle
K2 = fn("get_positions", "n") + """
def verify(x, n):
    x = [float(v) for v in np.asarray(x, dtype=float).ravel()]
    if len(x) != n or not all(math.isfinite(v) for v in x):
        return 0.0, False, "expected %d finite positions" % n
    log = get_positions_area(x)
    ok = log.error_message == ErrorMessage.NO_ERROR and log.area > 0
    return log.area, ok, "area of the union of %d triangles" % n
"""
spec("kakeya_needle_2d", "kakeya_needle_2d", [9], "Kakeya needle problem (triangles)", "min", [3],
     "`get_positions(n)` returning the n x-coordinates of the triangles (x_i,0), (x_i+1/n,0), (x_i+i/n,1). Score = area of their union.",
     K2, n=64, libs=["scipy"], verify=[4, (10, ["get_positions_area"])],
     seed_src="from shapely import geometry\n\ndef get_positions(n):\n    return [0.0] * n\n", seed_origin="seed written by throng (the notebook gives its initial program only inside the prompt)",
     best=[(10, ["suggested_positions_64"])], best_src=returns("get_positions", "suggested_positions_64", "n=64"))
SPECS[-1]["verify_header"] = "from shapely import geometry\n"

K3 = fn("get_positions", "n") + """
def verify(positions, n):
    x, y = (np.asarray(v, dtype=float) for v in positions)
    if x.shape != (n * n,) or y.shape != (n * n,):
        return 0.0, False, "expected two arrays of n^2 = %d positions" % (n * n)
    v = get_score([x, y])
    return v, bool(v > 0), "Monte Carlo volume"
"""
spec("kakeya_needle_3d", "kakeya_needle_3d", [10], "3D Kakeya problem", "min", [3],
     "`get_positions(cap_n)` returning [x, y], two arrays of cap_n^2 prism positions. Score = volume of the union (Monte Carlo, fixed key).",
     K3, n=16, requires=["jax"], verify=[5], seed=[4], best=[(6, ["X_RAND", "Y_RAND"])], best_src=returns("get_positions", "[X_RAND, Y_RAND]", "cap_n=16"), timeout=600)

# ---------------------------------------------------------------- uncertainty / LP
UNC = fn("get_roots", "n") + """
def verify(zs, n):
    zs = [float(z) for z in np.asarray(zs, dtype=float).ravel()]
    if len(zs) != n or not all(math.isfinite(z) and 0 < z <= 300 for z in zs):
        return 0.0, False, "expected %d positive roots no larger than 300" % n
    v = float(get_score(zs))
    if not -100 < v < 0:
        return 0.0, False, "no valid Laguerre combination (code %s)" % v
    return v * v, True, "A(f) A(f^) = r / (2 pi), r the largest sign change"
"""
spec("uncertainty_principle", "sphere_packing_uncertainty_principles", [11], "Uncertainty principle: upper bound", "min", [9, 10],
     "`get_roots(m)` returning m positive numbers z_i (m = n). Score = r/(2 pi), r the largest sign change of the Laguerre combination with double roots at z_i.",
     UNC, n=10, libs=["scipy", "sympy"], verify=[11], seed=[12], budget=10, best=[(13, ["z_10"])], best_src=returns("get_roots", "z_10", "m=10"), timeout=600,
     reported="0.321591", where="problem page 11 comments table", prior="$0.353$ Goncalves-Oliveira e Silva-Steinerberger February 2016; $0.32831$ Cohn-Goncalves December 2017",
     notes=["score is the square of the notebook's get_score, which returns -sqrt(r / 2 pi)"])

LP = fn("get_roots", "n, 25") + """
def verify(zs, n):
    zs = [float(z) for z in np.asarray(zs, dtype=float).ravel()]
    if len(zs) != n or not all(math.isfinite(z) and 0 < z <= 300 for z in zs):
        return 0.0, False, "expected %d positive roots no larger than 300" % n
    r = get_score(n, 25, zs)
    if r >= 10000 or r <= 0:
        return 0.0, False, "no valid Laguerre combination (code %s)" % r
    return r, True, "largest sign change in dimension 25"
"""
spec("sphere_packing_lp_bound", "sphere_packing_uncertainty_principles", [12, 13], "Cohn-Elkies linear programming bound (dimension 25)", "min", [2],
     "`get_roots(m, n)` returning m positive numbers (m = 6, dimension n = 25). Score = largest sign change of the Laguerre combination (lower is a better bound).",
     LP, n=6, libs=["scipy", "sympy"], verify=[4], seed=[5], budget=10, best=[(6, ["suggested_roots_6_25"])], best_src=returns("get_roots", "suggested_roots_6_25", "m=6, n=25"), timeout=600)

# ---------------------------------------------------------------- classical inequalities
HY = """
def call(ns, n):
    return ns["get_candidate_and_truncation"](P)

def verify(c, n):
    f, r1, r2, j = c
    s = get_candidate_score(f, r1, r2, j, P)
    return s, bool(s > 0), "Hausdorff-Young quotient" if s > 0 else "rejected (code %s)" % s
"""
spec("hausdorff_young", "classical_inequalities", [14], "Hausdorff-Young inequality, p = 3/2", "max", [3],
     "`get_candidate_and_truncation(p)` returning (f, R1, R2, J) with f a vectorized callable.",
     HY, libs=["scipy"], verify=[1, 5], verify_edits=[("return float((f_hat_lpp_norm / f_lp_norm))", "return float(np.asarray(f_hat_lpp_norm / f_lp_norm).item())")], seed=[4], best=[6], in_child=True, timeout=120)

GN = """
def call(ns, n):
    return ns["get_candidate"]()

def verify(f, n):
    s = get_candidate_score(f, R1, J)
    return s, bool(s > 0), "Gagliardo-Nirenberg quotient" if s > 0 else "rejected (code %s)" % s
"""
spec("gagliardo_nirenberg", "classical_inequalities", [15, 16], "Gagliardo-Nirenberg inequality, p = 4", "max", [8],
     "`get_candidate()` returning a vectorized callable f.",
     GN, libs=["scipy"], verify=[1, 10], seed=[9], best=[11], best_src="get_candidate = get_candidate_1\n", in_child=True, timeout=120)

YOUNG = """
def call(ns, n):
    return ns["get_candidates"]

def verify(get_fns, n):
    s = get_candidate_score(get_fns, R1, J, P, Q)
    return s, bool(s > 0), "Young convolution quotient" if s > 0 else "rejected (code %s)" % s
"""
spec("young_convolution", "classical_inequalities", [17], "Young's convolution inequality, p = 4/3, q = 7/5", "max", [13],
     "`get_candidates(p, q)` returning two vectorized callables (f, g).",
     YOUNG, libs=["scipy"], verify=[1, 15], seed=[14], best=[16], in_child=True, timeout=300)

# ---------------------------------------------------------------- ovals
OVALS = fn("get_values", "n") + """
def verify(v, n):
    x, y, phi = v
    s = get_score([float(a) for a in x], [float(a) for a in y], [float(a) for a in phi])
    if s <= NEGATIVE_INFINITY:
        return 0.0, False, "degenerate or non-convex curve"
    return -s, True, "Rayleigh quotient"
"""
spec("ovals_problem", "ovals_problem", [19], "The ovals problem", "min", [1],
     "`get_values(n)` returning [x, y, phi], three lists of n floats. Score = the Rayleigh quotient I.",
     OVALS, n=20, libs=["scipy"], requires=["jax"], verify=[3], seed=[2], seed_raw=True, best=[4], budget=20, timeout=120,
     notes=["the initial program is verbatim and has a syntax error in the notebook (a lost '<')"])

# ---------------------------------------------------------------- polynomials
SENDOV = fn("search_for_best_poly") + """
def verify(roots, n):
    r = np.asarray(roots, dtype=np.complex128).ravel()
    if len(r) < 2 or not np.isfinite(r).all() or np.abs(r).max() > 1 + 1e-4:
        return 0.0, False, "all roots must lie in the closed unit disk"
    r = r / max(1.0, float(np.abs(r).max()))
    crit = polynomial_critical_points(r)
    s = float(np.max(np.min(np.abs(r[:, None] - crit), axis=1)))
    return s, bool(s > 0), "max over roots of the distance to the nearest critical point (%d roots)" % len(r)
"""
spec("sendov_conjecture", "sendov_conjecture", [20], "Sendov's conjecture", "max", [4],
     "`search_for_best_poly()` returning a numpy array of complex roots, all in the unit disk.",
     SENDOV, libs=["scipy"], verify=[1], seed=[3], budget=10, best=[(2, ["best_roots"])], best_src=returns("search_for_best_poly", "best_roots"),
     notes=["the data cell calls a no-penalty scorer the notebook never defines; the max-min distance is computed here, after scaling roots within 1e-4 of the disk into it"])

SCHMEISSER = fn("search_for_best_poly") + """
def verify(roots, n):
    r = np.asarray(roots, dtype=np.complex128).ravel()
    s = evaluate_construction(r)
    return s, bool(s is not None and s > 0), "score of %d roots" % len(r)
"""
spec("schmeisser_conjecture", "schmeisser_conjecture", [21], "Schmeisser's conjecture", "max", [3],
     "`search_for_best_poly()` returning a numpy array of complex roots.",
     SCHMEISSER, libs=["scipy"], verify=[1], seed=[2], budget=10)

spec("borcea_conjecture", "borcea_conjecture", [22], "Borcea's conjecture (p = 1)", "max", [3],
     "`search_for_best_poly()` returning a numpy array of complex roots. `evaluate_construction(roots)` is available.",
     SCHMEISSER, libs=["scipy"], verify=[1], seed=[2], best=[4], budget=10, timeout=120)

SMALE = fn("search_for_best_poly") + """
def verify(roots, n):
    r = np.asarray(roots, dtype=np.complex128).ravel()
    if len(r) < 10 or not np.isfinite(r).all():
        return 0.0, False, "need at least 10 finite roots"
    s = evaluate_smale_conjecture_jit(r, 91)
    return s, bool(s > 0), "Smale ratio on a 91 x 91 grid"
"""
spec("smale_problem", "smale_problem", [23], "Smale's problem", "max", [3],
     "`search_for_best_poly()` returning a numpy array of at least 10 complex roots.",
     SMALE, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=120,
     best_src=returns("search_for_best_poly", "np.roots([1] + [0] * 8 + [-10, 0]).astype(np.complex128)"), best_origin=TEXT_BEST,
     reported="1 - 1/n", target=0.9, places=None, where="notebook cell 4: the z^n - nz optimizer gives C(n) >= 1 - 1/n (n = 10)")

DEBRUIJN = fn("search_for_best_polynomials", "n") + """
def verify(polys, n):
    polys = [np.asarray(p, dtype=np.complex128) for p in polys]
    s = calculate_area_score(polys, n)
    ok = -4.0 < s <= 0
    return s, bool(ok), "negated area of the feasible region from %d polynomials" % len(polys)
"""
spec("de_bruijn_sharma", "de_bruijn_sharma_problem", [24], "de Bruijn-Sharma problem", "max", [4],
     "`search_for_best_polynomials(n)` returning a list of complex root arrays of length n, each summing to zero.",
     DEBRUIJN, n=5, libs=["scipy"], verify=[2], seed=[3], budget=10)
SPECS[-1]["verify_header"] = "from scipy.spatial import ConvexHull, HalfspaceIntersection\n"

CROUZEIX = fn("search_for_best_matrix_and_poly") + """
def verify(r, n):
    A, p = r
    A = np.asarray(A, dtype=np.complex128)
    if A.ndim != 2 or A.shape[0] != A.shape[1] or A.shape[0] > 100 or not np.isfinite(A).all():
        return 0.0, False, "expected a finite square matrix of size at most 100"
    s = evaluate_construction(A, p, num_theta_points=10000)
    return s, bool(np.isfinite(s) and s > 0), "||p(A)|| / max |p| on the numerical range"
"""
spec("crouzeix_conjecture", "crouzeix_conjecture", [25], "Crouzeix's conjecture", "max", [3],
     "`search_for_best_matrix_and_poly()` returning (A, p_coeffs): a complex matrix of size at least 10 and coefficients in increasing degree.",
     CROUZEIX, libs=["scipy", "numba"], verify=[1], seed=[2], best=[4], budget=15, timeout=180,
     reported="2", target=2.0, places=2, where="notebook cell 5: did not find examples beyond matching the literature bound of 2")

SID = fn("search_for_best_adjacency_matrix") + """
def verify(r, n):
    m = r[0] if isinstance(r, tuple) else r
    m = np.asarray(m, dtype=float)
    if m.shape != (30, 30) or not np.isfinite(m).all():
        return 0.0, False, "expected a 30 x 30 matrix"
    s = float(score_weighted(m))
    return s, bool(s > -1.0), "Sidorenko score (positive = counterexample)" if s > -1.0 else "rejected: constant, low-variance or empty graphon"
"""
spec("sidorenko_conjecture", "sidorenko_conjecture", [26], "Sidorenko's conjecture (Moebius graph)", "max", [3],
     "`search_for_best_adjacency_matrix()` returning (30 x 30 matrix with entries in [0,1], advice string). `score_weighted` is available.",
     SID, libs=["scipy", "numba"], verify=[1], seed=[2], budget=15, timeout=180)

PNT = fn("search_for_best_partial_function") + """
def verify(f, n):
    s = evaluate_partial_function(dict(f), 1_000_000)
    return s, bool(np.isfinite(s)), "lower bound constant" if np.isfinite(s) else "constraint sum f(k) floor(x/k) <= 1 violated"
"""
spec("prime_number_theorem", "prime_number_theorem", [27], "The prime number theorem (partial function)", "max", [2],
     "`search_for_best_partial_function()` returning a dict {positive integer: real}.",
     PNT, libs=["scipy", "numba"], verify=[4], seed=[3], best=[1], requires=["cma"], budget=20, timeout=180,
     notes=["the check samples x at random (seeded with 0)"])

# ---------------------------------------------------------------- flat polynomials
FLAT = fn("get_coefficients", "n") + """
def verify(c, n):
    c = np.asarray(c, dtype=float).ravel()
    if len(c) != n or not np.all(np.abs(c) == 1):
        return 0.0, False, "expected %%d coefficients, each +1 or -1" %% n
    return %s(c), True, "evaluated at 10^6 points of the unit circle"
"""
for name, which, key, direction, n, value in (("flat_polynomials_plus", "get_c_plus_score", "c_plus_results", "min", 62, "1.3830871948448369"), ("flat_polynomials_minus", "get_c_minus_score", "c_minus_results", "max", 15, "0.6973944379238484")):
    spec(name, "flat_polynomials", [28], "Flat (+-1) polynomials, C%s(%d)" % ("+" if direction == "min" else "-", n), direction, [1],
         "`get_coefficients(n)` returning n values, each +1 or -1. Score = %s of |g(z)|/sqrt(n+1) on the unit circle." % ("maximum" if direction == "min" else "minimum"),
         FLAT % which, n=n, target=float(value), places=7, verify=[2], seed=[3], budget=10, timeout=120,
         seed_edits=[] if direction == "min" else [("get_c_plus_score(", "get_c_minus_score("), ("curr_score < best_score", "curr_score > best_score")],
         best=[(4, [key])], best_src=returns("get_coefficients", "%s[n][1]" % key, "n=%d" % n),
         reported=value, where="notebook cell 4, %s[%d] (stored value)" % (key, n))

# ---------------------------------------------------------------- page 29+
BLOCK = """
def call(ns, n):
    return [ns["get_positions"](k) for k in range(2, 50)]

def verify(all_positions, n):
    scores = get_score_of_algorithm(lambda k: all_positions[k - 2])
    bad = [k for k, s in zip(range(2, 50), scores) if s <= 0]
    if bad:
        return 0.0, False, "unstable or malformed stack for n in %s" % bad[:10]
    return float(np.sum(scores)), True, "sum of overhangs for n = 2..49"
"""
spec("block_stacking", "block_stacking_problem", [29], "Block stacking problem", "max", [3],
     "`get_positions(n)` returning n right endpoints (bottom to top). Score = sum of the overhangs for n = 2..49.",
     BLOCK, verify=[1], seed=[(2, ["get_positions"])], best=[4],
     reported="C(n) = \\frac{1}{2} H_n", target=sum(0.5 * sum(1.0 / i for i in range(1, n + 1)) for n in range(2, 50)), places=None, where="notebook cell 5 (the optimum is half the harmonic number)")

AKAK = fn("search_for_best_distributions", "(1, 2)") + """
def verify(p, n):
    p = np.asarray(p, dtype=float)
    if p.ndim != 2 or p.shape[0] != p.shape[1] or p.shape[0] < 2 or p.shape[0] > 200 or not np.isfinite(p).all() or p.min() < 0 or p.sum() <= 0:
        return 0.0, False, "expected a non-negative square matrix of size 2..200"
    s = evaluate_sum_diff_conjecture(p.copy(), (1, 2))
    return s, bool(s > 0), "entropy ratio H(X+2Y) / max over the avoided slopes"
"""
spec("arithmetic_kakeya", "arithmetic_kakeya_conjecture", [30], "Arithmetic Kakeya conjecture, slopes {0, 1, inf}; (1,2)", "max", [3],
     "`search_for_best_distributions(slope_to_avoid)` returning a joint probability matrix.",
     AKAK, libs=["scipy"], verify=[1], seed=[2], best=[4], budget=30, timeout=240,
     best_header="def is_positive_definite_2x2(m):\n    return m[0, 0] > 0 and m[0, 0] * m[1, 1] - m[0, 1] * m[1, 0] > 0\n",
     notes=["best: is_positive_definite_2x2, which the notebook uses but never defines, is added"])
SPECS[-1]["verify_header"] = "from scipy.stats import multivariate_normal\nminimize = optimize.minimize\n"

FUR = """
def call(ns, n):
    return ns["find_best_set_furstenberg"]()

def verify(r, n):
    best, m = r
    best = [int(x) for x in best]
    m = int(m)
    if not 2 <= m <= 100000 or not best or not is_square_free(m):
        return 0.0, False, "need a squarefree modulus and a non-empty set"
    s = get_score(best, m)
    return s, bool(s > 0), "set of size %d mod %d" % (len(set(x % m for x in best)), m) if s > 0 else "two elements differ by a square"
"""
spec("furstenberg_sarkozy", "furstenberg_sarkozy_problem", [31], "Furstenberg-Sarkozy problem (squares mod m)", "max", [3],
     "`find_best_set_furstenberg()` returning (list of residues, squarefree modulus m).",
     FUR, verify=[1], seed_src="def find_best_set_furstenberg():\n    return [0], 5\n", seed_origin="seed written by throng (the notebook's initial program needs DeepMind-internal mathopt)")

SPH = fn("search_for_design") + """
def verify(points, n):
    s = calculate_design_score(np.asarray(points, dtype=float), 2, 19, 198)
    if s <= -1_000_000.0:
        return 0.0, False, "expected a (198, 3) array of finite non-zero points"
    return s, True, "negated design error for (d, t, N) = (2, 19, 198); a design when above -1e-8"
"""
spec("spherical_t_designs", "spherical_t_designs", [32], "Spherical 19-design on S^2 with 198 points", "max", [3],
     "`search_for_design()` returning an array of shape (198, 3). Score = minus the design error.",
     SPH, libs=["scipy", "numba"], verify=[1], seed_src="def search_for_design():\n    return np.random.randn(198, 3)\n", seed_origin=NONE_SEED,
     best=[(2, ["spherical_design_219198"])], best_src=returns("search_for_design", "spherical_design_219198"), timeout=60,
     reported="< 1e-8", target=0.0, places=8, where="notebook cell 2: design score accepted when < 1e-8")

THOMSON = fn("get_positions", "n") + """
def verify(points, n):
    p = np.asarray(points, dtype=float)
    if p.shape != (n, 3) or not np.isfinite(p).all() or (np.linalg.norm(p, axis=1) < 1e-9).any():
        return 0.0, False, "expected %d non-zero points in R^3" % n
    return get_score(p), True, "negated Coulomb energy"
"""
spec("thomson_problem", "thomson_problem", [33], "The Thomson problem, N = 282", "max", [1],
     "`get_positions(n)` returning an array of shape (n, 3). Score = minus the sum of inverse pairwise distances.",
     THOMSON, n=282, libs=["scipy"], verify=[4], seed=[3], budget=10, best=[(5, ["thomson_results"])], best_src=returns("get_positions", "thomson_results[n]", "n=282"))

TAMMES = fn("get_positions", "n") + """
def verify(points, n):
    p = np.asarray(points, dtype=float)
    if p.shape != (n, 3) or not np.isfinite(p).all() or (np.linalg.norm(p, axis=1) < 1e-9).any():
        return 0.0, False, "expected %d non-zero points in R^3" % n
    return get_score(p), True, "minimum pairwise distance"
"""
spec("tammes_problem", "tammes_problem", [34], "Tammes problem, N = 50", "max", [1],
     "`get_positions(n)` returning an array of shape (n, 3). Score = smallest pairwise distance after normalizing to the sphere.",
     TAMMES, n=50, libs=["scipy"], verify=[3], seed=[2], budget=10, best=[(4, ["tammes_results"])], best_src=returns("get_positions", "tammes_results[n]", "n=50"))

CUBES = fn("search_for_best_packings_3d", "n") + """
def verify(placements, n):
    p = np.asarray(placements, dtype=float)
    if p.shape != (n, 6) or not np.isfinite(p).all():
        return 0.0, False, "expected %d rows (x, y, z, rx, ry, rz)" % n
    cubes = [Cube(q[:3], q[3:]) for q in p]
    for i in range(n):
        for j in range(i + 1, n):
            if check_intersection(cubes[i], cubes[j]):
                return 0.0, False, "cubes %d and %d overlap" % (i, j)
    return calculate_bounding_box_side(cubes), True, "side of the bounding cube"
"""
spec("packing_unit_cubes", "packing_unit_cubes", [35], "Packing unit cubes in a cube", "min", [2],
     "`search_for_best_packings_3d(num_cubes)` returning num_cubes tuples (x, y, z, x_angle, y_angle, z_angle) with angles in degrees. Score = side of the smallest axis-parallel cube containing them; overlaps are rejected.",
     CUBES, n=11, libs=["scipy"], verify=[(1, ["rotation_matrix_3d", "Cube", "_project_on_axis", "check_intersection", "calculate_bounding_box_side"])],
     seed_src="def search_for_best_packings_3d(num_cubes):\n    k = int(np.ceil(num_cubes ** (1 / 3) - 1e-9))\n    return [(1.01 * (i % k), 1.01 * (i // k % k), 1.01 * (i // (k * k)), 0.0, 0.0, 0.0) for i in range(num_cubes)]\n",
     seed_origin="seed written by throng (the notebook's initial program calls helpers the notebook only partly defines)",
     best=[(1, ["placements_no_intersection"])], best_src=returns("search_for_best_packings_3d", "placements_no_intersection", "num_cubes=11"))

CIRCLES = """
def call(ns, n):
    return ns["construct_packing"](n)

def verify(r, n):
    centers, radii = np.asarray(r[0], dtype=float), np.asarray(r[1], dtype=float)
    if radii.shape != (n,) or centers.shape != (n, 2):
        return 0.0, False, "expected %d centers and radii" % n
    s = check_construction(centers, radii, n)["sum_of_radii"]
    return s, bool(np.isfinite(s)), "sum of radii" if np.isfinite(s) else "a circle leaves the square, has a negative radius or overlaps another"
"""
for name, n, data, value in (("packing_circles_26", 26, 3, "2.635"), ("packing_circles_32", 32, 6, "2.937")):
    spec(name, "packing_circles_max_sum_of_radii", [36], "Circle packing in the unit square, n = %d" % n, "max", [11],
         "`construct_packing(num_circles)` returning (centers (n,2), radii (n,), claimed score). Score = sum of radii.",
         CIRCLES, n=n, libs=["scipy", "numba"], verify=[2], seed=[9], best=[(data, ["centers_%d" % n, "radii_%d" % n])],
         best_src=returns("construct_packing", "centers_%d, radii_%d, np.sum(radii_%d)" % (n, n, n), "num_circles=%d" % n),
         reported=value, where="notebook cell 1", prior=None)

RECT = """
def call(ns, n):
    return ns["construct_packing"](n)

def verify(r, n):
    centers, radii = np.asarray(r[0], dtype=float), np.asarray(r[1], dtype=float)
    w, h = float(r[2]), float(r[3])
    if radii.shape != (n,) or centers.shape != (n, 2):
        return 0.0, False, "expected %d centers and radii" % n
    res = check_construction_rectangle(centers, radii, n, w, h)
    s = res["sum_of_radii"]
    return s, bool(np.isfinite(s)), "sum of radii in a %.6f x %.6f rectangle" % (w, h) if np.isfinite(s) else "constraint violated"
"""
spec("packing_circles_rectangle_21", "packing_circles_max_sum_of_radii", [36], "Circle packing in a rectangle of perimeter 4, n = 21", "max", [17],
     "`construct_packing(num_circles)` returning (centers, radii, width, height) with width + height = 2. Score = sum of radii.",
     RECT, n=21, libs=["scipy", "numba"], verify=[(14, ["_circles_overlap", "check_construction_rectangle"])],
     seed_src="def construct_packing(num_circles):\n    k = 5\n    r = 0.5 / k\n    c = np.array([[(2 * (i % k) + 1) * r, (2 * (i // k) + 1) * r] for i in range(num_circles)])\n    return c, np.full(num_circles, r * 0.999), 1.0, 1.0\n",
     seed_origin="seed written by throng (the notebook has no initial program for the rectangle)",
     best=[(13, ["centers_21", "radii_21", "width_21", "height_21"])],
     best_src=returns("construct_packing", "centers_21, radii_21, width_21, height_21", "num_circles=21"),
     reported="2.365", where="notebook cell 12")

TURAN = fn("search_for_best_sequence", "(n - 1) * n * (n + 4) // 6, n") + """
def verify(r, n):
    seq, w = r
    seq = np.asarray(seq, dtype=float).ravel()
    w = np.asarray(w, dtype=float).ravel()
    if len(seq) != (n - 1) * n * (n + 4) // 6 or len(w) != n or not np.isfinite(w).all():
        return 0.0, False, "wrong sequence or weight length"
    s = evaluate_sequences(seq, w)
    return s, bool(s >= 0), "edge density of the K4-free blow-up"
"""
spec("turan_tetrahedron", "hypergraph_turan_tetrahedron", [37], "Hypergraph Turan number of the tetrahedron", "max", [3],
     "`search_for_best_sequence(sequence_length, weights_length)` returning (0/1 array, weights).",
     TURAN, n=3, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=60,
     best_src=returns("search_for_best_sequence", "np.array([1, 0, 0, 1, 1, 0, 1]), np.ones(3) / 3", "sequence_length=7, weights_length=3"), best_origin=TEXT_BEST,
     reported="5/9", target=5 / 9, places=None, where="notebook cell 4")

FACT = """
def call(ns, n):
    return ns["search_for_best_partition"](get_list_of_prime_factors(n), n)

def verify(assignment, n):
    factors = get_list_of_prime_factors(n)
    a = [int(x) for x in np.asarray(assignment).ravel()]
    s = calculate_smallest_group_product(a, factors, n)
    s = s[0] if isinstance(s, tuple) else s
    return s, bool(s > 0), "smallest of the %d group products" % n
"""
spec("factoring_n_factorial", "factoring_n_factorial", [38], "Factoring N! into N numbers, N = 100", "max", [3],
     "`search_for_best_partition(factors, num_groups)` returning one group index per prime factor of N!.",
     FACT, n=100, libs=["scipy", "sympy", "numba"], verify=[1], seed=[2], budget=10, timeout=120)
SPECS[-1]["verify_header"] = "from sympy import factorint\n"

BEAT = fn("search_for_best_sequence", "n") + """
def verify(pmf, n):
    p = np.array(pmf, dtype=float).ravel()
    if len(p) != n or not np.isfinite(p).all() or p.min() < 0 or p.sum() <= 1e-8:
        return 0.0, False, "expected %d non-negative finite weights" % n
    return get_score(p, n), True, "P[X1 + X2 + X3 < 2 X4]"
"""
spec("beat_the_average_game", "beat_the_average_game", [39], "Beat the average game", "max", [3],
     "`search_for_best_sequence(sequence_length)` returning a non-negative array of that length.",
     BEAT, n=20000, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=600,
     best=[(4, ["best_sequence_20000"])], best_src=returns("search_for_best_sequence", "best_sequence_20000", "sequence_length=20000"),
     reported="0.3889526195239618", where="notebook cell 4, best_score_found_20000",
     seed_edits=[])

DISC = fn("search_for_long_low_discrepancy_sequence") + """
def verify(seq, n):
    s = calculate_discrepancy_score([int(x) for x in np.asarray(seq).ravel()])
    return s, bool(s >= 0), "length of the longest prefix (after the first entry) with discrepancy at most 2"
"""
spec("erdos_discrepancy", "erdos_discrepancy_problem", [40], "Erdos discrepancy problem (C = 2)", "max", [3],
     "`search_for_long_low_discrepancy_sequence()` returning a list of +1/-1.",
     DISC, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=60)

VOL = fn("search_for_best_arrangement", "n, 3") + """
def verify(points, n):
    s = calculate_polytope_volume(np.asarray(points, dtype=float), n, 3)
    return s, bool(s > 0), "volume of the convex hull"
"""
spec("points_on_sphere_max_volume", "points_on_sphere_max_volume", [41], "Points on the sphere maximizing volume, n = 12", "max", [3],
     "`search_for_best_arrangement(num_points, dimension)` returning an array (num_points, 3).",
     VOL, n=12, libs=["scipy"], verify=[1], seed=[2], budget=10, timeout=60)

SD1 = fn("search_for_best_set") + """
def verify(best, n):
    b = [int(x) for x in best]
    if len(set(b)) < 2 or len(b) > 20000:
        return 0.0, False, "expected 2..20000 integers"
    s = get_score(b)
    return s, bool(s > 0), "log(|A+A|/|A|) / log(|A-A|/|A|) for |A| = %d" % len(set(b))
"""
spec("sum_difference_1", "sums_differences_problems", [42], "Sum-difference problem I", "max", [2],
     "`search_for_best_set()` returning a list of integers.",
     SD1, libs=["scipy", "numba"], verify=[(1, ["get_score", "get_score_numba"])], seed=[3], budget=10,
     best=[(1, ["best_list"])], best_src=returns("search_for_best_set", "best_list"), timeout=60)
SPECS[-1]["seed_header"] = "import math\nbest_list_iqhg = [7, 15, 18, 22, -3, -2]\n"
SPECS[-1]["verify_header"] = "import math\n"

SD2 = fn("search_for_best_set") + """
def verify(A, n):
    A = [int(x) for x in A]
    if len(set(A)) < 2 or len(A) > 20000:
        return 0.0, False, "expected 2..20000 integers"
    s = get_score(A)
    return s, bool(s > 0), "log|A-A| / log|A+A|"
"""
spec("sum_difference_2", "sum_difference_problem_ii", [43], "Sum-difference problem II", "max", [3],
     "`search_for_best_set()` returning a list of integers.",
     SD2, libs=["scipy", "numba"], verify_edits=[("except ValueError:", "except Exception:")], verify=[(1, ["get_score", "get_score_numba"])], seed=[2], budget=10, timeout=60)
SPECS[-1]["verify_header"] = "import math\n"

SD3 = fn("search_for_best_set") + """
def verify(u, n):
    u = [int(x) for x in u]
    if not u or min(u) != 0 or max(u) > 2_000_000 or len(u) > 100000:
        return 0.0, False, "U must be non-negative integers containing 0 (max 2e6)"
    return compute_lower_bound(u), True, "lower bound from a set of size %d" % len(u)
"""
spec("sum_difference_3", "sums_differences_problems", [44], "Sum-difference problem III", "max", [7],
     "`search_for_best_set()` returning non-negative integers containing 0. Score = log(|U-U|/|U+U|)/log(2 max U + 1) + 1.",
     SD3, verify=[(10, ["compute_lower_bound"])], seed_src="def search_for_best_set():\n    return [0, 1, 3]\n", seed_origin="seed written by throng (the notebook's initial program is for problem I)",
     best=[(10, ["solution_1"])], best_src=returns("search_for_best_set", "solution_1"), timeout=300)

SUMPROD = fn("search_for_best_construction", "n") + """
def verify(c, n):
    c = np.asarray(c)
    if c.dtype.kind not in "iu":
        return 0.0, False, "expected an integer array"
    s = calculate_score(c.astype(np.int64), n)
    return s, bool(np.isfinite(s)), "max(|X+X|, |X*X|)" if np.isfinite(s) else "need floor(sqrt(p)) distinct elements of F_p"
"""
spec("finite_field_sum_product", "finite_field_sum_product_problem", [45], "Finite field sum-product problem, p = 1000000009", "min", [4],
     "`search_for_best_construction(p)` returning floor(sqrt(p)) distinct elements of F_p as int64 (p = n).",
     SUMPROD, n=1000000009, libs=["scipy", "numba"], verify=[3], seed=[5], best=[2], timeout=300)

EDGES = fn("search_for_solutions", "n") + """
def verify(solutions, n):
    s = np.asarray(solutions, dtype=float)
    if s.ndim != 2 or s.shape[1] != 20 or not 1 <= len(s) <= 2000 or not np.isfinite(s).all() or s.min() < 0 or (s.sum(axis=1) < 1e-7).any():
        return 0.0, False, "expected up to 2000 non-negative lists of length 20"
    v = get_score(s, 20)
    return v, bool(np.isfinite(v)), "negated area under the edge/triangle density curve (plus gap penalty)"
"""
spec("edges_vs_triangles", "edges_vs_triangles", [46], "Minimal triangle density in graphs", "max", [4],
     "`search_for_solutions(max_length)` returning many lists of vertex weights of length max_length = 20.",
     EDGES, n=20, libs=["scipy", "numba"], verify=[1], seed_src="def search_for_solutions(max_length):\n    return np.random.rand(200, max_length)\n", seed_origin=NONE_SEED,
     best=[(2, ["best_solutions"])], best_src=returns("search_for_solutions", "best_solutions", "max_length=20"), timeout=60)

AMGM = fn("search_for_best_matrices", "n, 4, 3") + """
def verify(b, n):
    b = np.asarray(b, dtype=np.complex128)
    s = get_score(b, n, 4, 3)
    return s, bool(s > -1_000_000.0), "RHS - LHS for n matrices of size 3, m = 4 (positive = counterexample)"
"""
spec("matrix_multiplication_amgm", "matrix_multiplication_amgm", [47], "Matrix multiplications and AM-GM inequalities", "max", [3],
     "`search_for_best_matrices(n, m, d)` returning an array of shape (n, d, d) (n = 5, m = 4, d = 3).",
     AMGM, n=5, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=60)

GYARFAS = fn("search_for_best_graph", "n") + """
def verify(edges, n):
    edges = [(int(u), int(v)) for u, v in edges]
    s = calculate_score(n, edges)
    return s, True, "positive = counterexample: minimum degree 3 and no cycle of length 4, 8, 16, ..."
"""
spec("erdos_gyarfas", "erdos_gyarfas_conjecture", [51], "Erdos-Gyarfas conjecture, 24 vertices", "max", [3],
     "`search_for_best_graph(num_vertices)` returning a list of edges.",
     GYARFAS, n=24, libs=["scipy"], verify=[1], seed=[2], budget=10, timeout=60)

SQF = """
def call(ns, n):
    return ns["search_for_best_set"]()

def verify(r, n):
    m, a = r
    m = int(m)
    if not 1 < m <= 10000:
        return 0.0, False, "modulus must be in 2..10000"
    s = calculate_score([int(x) for x in a], m)
    return s, True, "|A|/M minus the squarefree-pair penalty, M = %d" % m
"""
spec("erdos_squarefree", "erdos_squarefree_problem", [52], "Erdos squarefree problem", "max", [3],
     "`search_for_best_set()` returning (M, list A of residues mod M).",
     SQF, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=60,
     best_src=returns("search_for_best_set", "625, [x for x in range(625) if x % 25 == 7]"), best_origin=TEXT_BEST,
     reported="C(N) \\geq \\lceil (N-7)/25 \\rceil", target=0.04, places=None, where="notebook cell 4: the residue class 7 mod 25 (density 1/25)")

EQUI = fn("search_for_best_polygon", "n") + """
def verify(points, n):
    pts = [(float(x), float(y)) for x, y in points]
    if len(pts) != n or not is_convex_polygon(pts):
        return 0.0, False, "expected a strictly convex polygon with %d vertices" % n
    s = calculate_polygon_score_new(pts, n)
    return s, bool(-1e8 < s <= 0), "negated worst equidistance error over (min side^2 / diameter); 0 = counterexample"
"""
spec("equidistant_points", "equidistant_points_in_convex_polygons", [53], "Equidistant points in convex polygons", "max", [0],
     "`search_for_best_polygon(num_vertex)` returning the vertices of a strictly convex polygon in order.",
     EQUI, n=0, verify=[(6, ["calculate_vertex_error", "calculate_polygon_score_new"]), (1, ["is_convex_polygon"])],
     seed_src="def search_for_best_polygon(num_vertex):\n    angles = [2 * math.pi * i / num_vertex + 0.05 * math.sin(i * i) for i in range(num_vertex)]\n    return [(math.cos(a), math.sin(a)) for a in angles]\n",
     seed_origin="seed written by throng (the notebook gives no initial program)", best=[(7, ["myarr4"])], best_src=returns("search_for_best_polygon", "myarr4", "num_vertex=None"),
     reported="-0.48898477500990667", where="notebook cell 7 output")
SPECS[-1]["n_from_best"] = "myarr4"
SPECS[-1]["verify_header"] = "import math\n"

CYL = fn("evolve_me", "n") + """
def verify(cyl, n):
    if len(cyl) != n:
        return 0.0, False, "expected %d cylinders" % n
    s = calculate_arrangement_score_hidden([(np.asarray(p, dtype=float), np.asarray(v, dtype=float)) for p, v in cyl])
    return s, bool(np.isfinite(s)), "minus the squared tangency errors (0 = all pairs touch)" if np.isfinite(s) else "invalid axis or contact outside the box"
"""
spec("kissing_cylinders", "kissing_cylinders", [54], "Pairwise touching unit cylinders, 7", "max", [5],
     "`evolve_me(num_cylinders)` returning a list of (point on axis, unit direction) pairs.",
     CYL, n=7, libs=["numba"], verify=[1], seed=[(1, ["_normalize_vector_numba", "_random_unit_vector_numba", "_standardize_point_on_axis_numba"]), 6], budget=10, timeout=120,
     best=[(1, ["cylinder_config_c_7"])], best_src=returns("evolve_me", "cylinder_config_c_7", "num_cylinders=7"))

SQS = fn("search_for_best_squares", "n") + """
def verify(squares, n):
    s = calculate_packing_score([tuple(float(v) for v in q) for q in squares], n)
    return s, bool(s > -1_000_000.0 and s >= 0), "sum of side lengths" if s >= 0 else "a square leaves the unit square or two overlap"
"""
spec("erdos_squares_in_a_square", "erdos_squares_in_a_square", [55], "Erdos squares in a square, n = 10", "max", [3],
     "`search_for_best_squares(n)` returning n tuples (x, y, angle / 2 pi, side).",
     SQS, n=10, libs=["scipy", "numba"], verify=[1], seed=[2], budget=10, timeout=120)

SZT = fn("search_for_best_construction", "n") + """
def verify(c, n):
    H, lines = c
    lines = [tuple(int(v) for v in l) for l in lines]
    if not (isinstance(H, int) and 0 < H <= n):
        return 0.0, False, "H must be an integer in 1..n"
    s = calculate_score((H, lines), n)
    return s, bool(np.isfinite(s)), "number of incidences"
"""
spec("szemeredi_trotter", "szemeredi_trotter_constructions", [56], "Szemeredi-Trotter constructions, n = 1000", "max", [3],
     "`search_for_best_construction(n)` returning (H, list of n lines (a, b, c)).",
     SZT, n=1000, libs=["numba"], verify=[1], seed=[2], timeout=60)

RUDIN = fn("get_coefficients", "n") + """
def verify(c, n):
    c = np.asarray(c, dtype=float).ravel()
    if len(c) != 2 * n + 1 or not np.isfinite(c).all() or np.abs(c).max() < 1e-3 or np.abs(c).max() > 1e5:
        return 0.0, False, "expected 2k+1 coefficients, not all tiny or huge"
    r = calculate_norm_ratio_analytical(parse_coefficients(c))
    return r, bool(r > 0), "L4/L2 ratio"
"""
spec("rudin_problem", "rudin_problem", [57], "Rudin problem for spherical harmonics, degree 3", "min", [2],
     "`get_coefficients(k)` returning 2k+1 real coefficients of Y_k^n. Score = ||f||_4 / ||f||_2.",
     RUDIN, n=3, libs=["scipy", "sympy"], verify=[(8, None)], seed=[4], budget=10, timeout=120)
SPECS[-1]["verify_header"] = "import collections\nimport sympy.physics.wigner\n"

ES = fn("get_points", "n") + """
def verify(points, n):
    p = np.asarray(points, dtype=float)
    if p.shape != (2 ** (n - 2) + 1, 2) or not np.isfinite(p).all():
        return 0.0, False, "expected %d points in the plane" % (2 ** (n - 2) + 1)
    c = calculate_score(p, n)
    if not np.isfinite(c) or c < -1e14:
        return 0.0, False, "points coincide or are collinear"
    return -c, True, "number of convex %d-gons" % n
"""
spec("erdos_szekeres", "erdos_szekeres_happy_ending_problem", [58], "Erdos-Szekeres happy ending problem, 7-gons", "min", [1],
     "`get_points(n)` returning 2^(n-2)+1 points in general position. Score = number of convex n-gons.",
     ES, n=7, libs=["numba"], verify=[(6, ["orientation_numba", "calculate_score_numba", "calculate_score"])],
     seed=[3], seed_edits=[("def get_random_points(", "def get_points(")], timeout=120,
     best=[(6, ["points_7"])], best_src=returns("get_points", "points_7", "n=7"))
SPECS[-1]["best_edits"] = [("points_7 = placed_points_7 = ", "points_7 = ")]

ISO = fn("search_for_best_construction", "n") + """
def verify(pts, n):
    pts = [(int(x), int(y)) for x, y in pts]
    if len(set(pts)) != len(pts) or not all(0 <= x < n and 0 <= y < n for x, y in pts):
        return 0.0, False, "points must be distinct and inside the %d x %d grid" % (n, n)
    for p in pts:
        seen = set()
        for q in pts:
            if q == p:
                continue
            d = (p[0] - q[0]) ** 2 + (p[1] - q[1]) ** 2
            if d in seen:
                return float(len(pts)), False, "isosceles triangle with apex %s" % (p,)
            seen.add(d)
    return float(len(pts)), True, "isosceles-free set"
"""
spec("no_isosceles_triangles", "subsets_of_the_grid_with_no_isosceles_triangles", [59], "Subsets of the grid with no isosceles triangles, n = 64", "max", [2],
     "`search_for_best_construction(n)` returning a list of grid points (x, y), 0 <= x, y < n.",
     ISO, n=64, verify=[], seed=[3], best=[(1, ["sol_64"])], best_src=returns("search_for_best_construction", "sol_64", "n=64"),
     notes=["the no-isosceles check is re-implemented (the notebook's data cell: no point has two others at equal distance)"])

NO5 = fn("search_for_best_construction", "n") + """
def verify(pts, n):
    pts = [tuple(int(v) for v in p) for p in pts]
    if len(set(pts)) != len(pts) or not all(len(p) == 3 and all(0 <= v < n for v in p) for p in pts) or len(pts) > 80:
        return 0.0, False, "points must be distinct points of the grid (at most 80)"
    if not verify_3d_construction(pts):
        return float(len(pts)), False, "five points lie on a sphere or a plane"
    return float(len(pts)), True, "no 5 points on a sphere or plane"
"""
spec("no_5_on_a_sphere", "no_5_on_a_sphere", [60], "No 5 points on a sphere, n = 8", "max", [2],
     "`search_for_best_construction(n)` returning a list of points of {0..n-1}^3.",
     NO5, n=8, libs=["numba"], verify=[(1, ["verify_3d_construction"])], seed=[4], budget=10, timeout=600,
     best=[(1, ["construction_n_8_8_8"])], best_src=returns("search_for_best_construction", "construction_n_8_8_8", "n=8"))

RING = fn("search_for_best_vectors", "n") + """
def verify(params, n):
    params = [(float(u), float(v)) for u, v in params]
    s = get_score(params, n)
    return s, bool(s > 0), "smallest achievable alpha" if s > 0 else "rejected by the notebook's verification (degenerate vectors)"
"""
spec("ring_loading", "ring_loading_problem", [61], "The ring loading problem, m = 15", "max", [2],
     "`search_for_best_vectors(m)` returning m pairs (u_i, v_i) with u_i + v_i <= 1.",
     RING, n=15, verify=[5], seed=[3], budget=10, timeout=300, best=[(1, ["solution"])], best_src=returns("search_for_best_vectors", "solution", "m=15"),
     libs=["scipy"])
SPECS[-1]["seed_header"] = "import copy\n"

SOFA = """
def call(ns, n):
    return ns["search_for_best_path"](Corridor())

def verify(path, n):
    p = np.asarray(path, dtype=float)
    if p.ndim != 2 or p.shape[1] != 3 or len(p) > 2000 or not np.isfinite(p).all() or np.abs(p).max() > 1000:
        return 0.0, False, "expected a list of [x, y, angle]"
    area = calculate_intersection_area(Corridor(), p.tolist())[0]
    return area, bool(area > 0), "area of the sofa" if area > 0 else "empty intersection: nothing fits this path"
"""
spec("moving_sofa_2d", "the_2d_moving_sofa", [62], "The moving sofa problem", "max", [2],
     "`search_for_best_path(corridor_system)` returning a list of [x, y, angle in degrees].",
     SOFA, verify=[(4, ["Corridor"]), (5, ["calculate_intersection_area", "smooth_path"])], seed=[4], budget=10, timeout=300,
     best=[(7, ["best_path_dfyo"])], best_src=returns("search_for_best_path", "best_path_dfyo", "corridor_system"),
     reported="2.2192697103788173", where="notebook cell 7, best_score_found_dfyo")
SPECS[-1]["verify_header"] = "from shapely import geometry, ops\nPoint = geometry.Point\ntransform = ops.transform\nPolygon = geometry.Polygon\n"
SPECS[-1]["libs"] = ["scipy"]

spec("moving_sofa_ambidextrous", "the_2d_moving_sofa", [63], "The ambidextrous moving sofa problem", "max", [2],
     "`search_for_best_path(corridor_system)` returning a list of [x, y, angle in degrees].",
     SOFA, verify=[(11, ["Corridor", "calculate_intersection_area", "smooth_path"])], seed=[(11, None)], budget=10, timeout=300,
     best=[(12, ["my_path"])], best_src=returns("search_for_best_path", "my_path", "corridor_system"),
     reported="1.622557452779667", where="notebook cell 12 output")
SPECS[-1]["verify_header"] = "from shapely import geometry, ops\nPoint = geometry.Point\ntransform = ops.transform\nPolygon = geometry.Polygon\n"

SOFA3 = fn("search_for_best_path_3d") + """
def verify(path, n):
    v = float(compute_sofa_volume(path))
    return v, bool(v > 0), "sofa volume"
"""
spec("moving_sofa_3d", "the_3d_moving_sofa", [64], "The 3D moving sofa problem", "max", [24],
     "`search_for_best_path_3d()` returning a path of 6D poses.",
     SOFA3, requires=["jax"], verify=[], seed=[25], best=[27], timeout=600)

IMO = fn("search_for_best_tiling", "n") + """
def verify(tiles, n):
    tiles = [tuple(int(v) for v in t) for t in tiles]
    s = calculate_score(tiles, n)
    uncovered = np.ones((n, n), dtype=int)
    for r, c, h, w in tiles:
        uncovered[r : r + h, c : c + w] = 0
    ok = np.isfinite(s) and s > -1e8 and (uncovered.sum(0) == 1).all() and (uncovered.sum(1) == 1).all()
    return s, bool(ok), "minus the number of tiles" if ok else "overlap, out of bounds, or a row/column without exactly one uncovered square"
"""
spec("imo_2025_p6", "imo_2025_p6", [65], "Variant of IMO 2025 Problem 6, n = 36", "max", [1],
     "`search_for_best_tiling(n)` returning tiles (row, column, height, width).",
     IMO, n=36, libs=["numba"], verify=[2], seed_src="def search_for_best_tiling(n):\n    return [(r, c, 1, 1) for r in range(n) for c in range(n) if r != c]\n", seed_origin=NONE_SEED, best=[3], timeout=60)

LLM_STUB = """
def call(ns, n):
    return None

def verify(r, n):
    return 0.0, False, "scoring needs live LLM calls, which the evaluator does not make"
"""
spec("function_guessing_game", "function_guessing_game", [66], "The function guessing game", "max", [3],
     "`function_guessing_strategy()` calling `call_llm` and the oracle. The score needs a language model.",
     LLM_STUB, verify=[], seed=[2], requires=["llm_oracle"])

spec("logic_puzzles", "logic_puzzles", [67], "Logic puzzles", "max", [3],
     "`door_choosing_strategy()` returning the two-question strategy. The score needs a language model playing the guards.",
     LLM_STUB, verify=[], seed=[2], best=[4], requires=["llm_guards"])

NO_NOTEBOOK = [
    ("autocorrelation_signed", [4], "the page links no notebook"),
    ("erdos_minimum_overlap", [5], "the page links the autocorrelation notebook, which has no prompt, code or data for this problem"),
    ("kissing_numbers", [8], "the page links no notebook"),
    ("hardy_littlewood_maximal", [18], "the page links the classical inequalities notebook, which has nothing for this problem"),
    ("heilbronn_fixed_box", [48], "the page links no notebook"),
    ("heilbronn_convex_box", [49], "the page links no notebook"),
    ("max_min_distance_ratio", [50], "the page links no notebook"),
]

# Notebooks that are not the one a problem page links: short templates with toy
# constructions for a problem that is built above. Building them too would put the
# same problem in both splits.
OTHER_NOTEBOOKS = [
    {"notebook": "experiments/%s" % a, "same_problem_as": b}
    for a, b in (
        ("arithmetic_kakeya", "arithmetic_kakeya"),
        ("autocorrelation_problems/problem_6.ipynb", "autocorrelation_difference_bases"),
        ("beat_the_average", "beat_the_average_game"),
        ("block_stacking", "block_stacking"),
        ("erdos_discrepancy", "erdos_discrepancy"),
        ("erdos_gyarfas", "erdos_gyarfas"),
        ("erdos_squarefree", "erdos_squarefree"),
        ("factoring_factorials", "factoring_n_factorial"),
        ("fejes_toth", "points_on_sphere_max_volume"),
        ("furstenberg_sarkozy", "furstenberg_sarkozy"),
        ("llm_agents", "function_guessing_game"),
        ("matrix_multiplication_am_gm", "matrix_multiplication_amgm"),
        ("squares_in_square", "erdos_squares_in_a_square"),
        ("szemeredi_trotter", "szemeredi_trotter"),
        ("turan_hypergraph", "turan_tetrahedron"),
    )
]


# ---------------------------------------------------------------- stated values
# What AlphaEvolve is said to have achieved, read from three places: the notebook's
# markdown, stored values and cell titles; the problem page's comments table (rows sourced to
# Georgiev-Gomez-Serrano-Tao-Wagner, arXiv:2511.02864); and the repository's status.json
# (a class per page, never a number). "all" lists every value found, verbatim, with where it
# stands; "reported"/"where" is the one that the notebook's final program is compared with,
# and "pick" says why. "kind" is "bound" when the source states a one-sided bound (">= 1.668"):
# the score reproduces it when it is at least as good in the objective direction. Otherwise
# the score has to equal the stated value to the precision it is stated with.
PAGE = "problem page %d comments table, Georgiev-Gomez-Serrano-Tao-Wagner row dated %s"
STATED = {
    "autocorrelation_sidon": dict(
        kind="bound", reported="1.5032", where="notebook cell 60 title; problem page 2 comments table (20 Dec 2025)",
        all=[("1.5053", "notebook cell 27 text (C_1 <= 1.5053) and cell 46 title; " + PAGE % (2, "14 May 2025")),
             ("1.5040", "notebook cell 48 text and cell 49 title (second experiment)"),
             ("1.5036", "notebook cell 52 title"), ("1.5035", "notebook cells 54 and 56 titles"), ("1.5033", "notebook cell 58 title"),
             ("1.5032", "notebook cell 60 title; " + PAGE % (2, "20 Dec 2025"))],
        pick="1.5032: alphaevolve_best.py holds the data of notebook cell 60, the last and best construction of the chain; the earlier values belong to earlier constructions"),
    "autocorrelation_l2": dict(
        kind="bound", reported="0.961", where="notebook cell 90 text: a step function with 50,000 equal intervals gives 0.961 <= C",
        all=[("0.8962", PAGE % (3, "14 May 2025")),
             ("0.961", "notebook cell 90 text (50,000 equally-spaced intervals on [-1/4, 1/4])")],
        pick="0.961: the notebook states it for the step function that alphaevolve_best.py contains (heights_sequence_2); the page's 0.8962 is a different, lower value",
        mismatch_reason="Two stated values. The notebook says 0.961 for this construction and its verification code scores it 0.96102, so the notebook is reproduced. The problem page lists a lower value, 0.8962 (14 May 2025), as the Georgiev-Gomez-Serrano-Tao-Wagner bound, and the construction scores above that too. The earlier 0.8962 vs 0.961 'mismatch' came from comparing with the page value only. Not resolved by this check: 0.961 is above the page's later human bound 0.901564 (Boyer-Li), and status.json calls the problem former_record, so the 0.961 in the notebook is probably superseded; the evaluator is the notebook's own code, unchanged."),
    "uncertainty_principle": dict(
        kind="bound", reported="0.321591", where=PAGE % (11, "14 May 2025"),
        all=[("0.321591", PAGE % (11, "14 May 2025")),
             ("none", "the notebook states no value")],
        pick="0.321591: the only stated value",
        mismatch_reason="The only stated value is the page's upper bound 0.321591 (14 May 2025). The notebook states none; its stored constructions (cell 13) with 6, 7, 8, 9 and 10 roots score 0.328271, 0.328001, 0.327920, 0.327863 and 0.327850 under the notebook's evaluation (cell 11, score = r / 2 pi, the same normalisation as the page's A(f) A(f^)). The score falls with more roots but stays above 0.321591, so the page's value comes from a construction that is not in the notebook (more roots or a longer search). Same direction and normalisation; no evaluator error found."),
    "packing_circles_26": dict(reported="2.635", where="notebook cell 1 text: AlphaEvolve improved the state of the art 2.634 to 2.635", all=[("2.635", "notebook cell 1 text (n = 26, SOTA was 2.634)")], pick="the only stated value"),
    "packing_circles_32": dict(
        reported="2.937", where="notebook cell 1 text: AlphaEvolve improved the state of the art 2.936 to 2.937", all=[("2.937", "notebook cell 1 text (n = 32, SOTA was 2.936)")], pick="the only stated value",
        mismatch_reason="The notebook's text says 2.937 for n = 32, but its own data (cell 6) under its own verification function (cell 2) sums to 2.93957, which is 0.0026 higher and would round to 2.940. No other value is stated in the notebook, the page (which only notes later slight improvements by others) or status.json (former_record). The evaluator is the notebook's check_construction, unchanged, so this is a stale number in the notebook text, not an evaluator error."),
    "packing_circles_rectangle_21": dict(reported="2.365", where="notebook cell 12 text: AlphaEvolve improved the state of the art 2.364 to 2.365", all=[("2.365", "notebook cell 12 text (n = 21, SOTA was 2.364)")], pick="the only stated value"),
    "equidistant_points": dict(
        reported="-0.48898477500990667", where="notebook cell 7 printed output (score of myarr4 under calculate_polygon_score_new)",
        all=[("-0.48898477500990667", "notebook cell 7 printed output")], pick="the only stated value",
        mismatch_reason="Not an evaluator error: the printed value belongs to a different cluster size. Cell 7's output comes from a calculate_vertex_error that takes the best 3 equidistant distances (the version that cell 8 defines); cell 6, which the evaluator uses and which matches the prompt, takes the best 4. On the notebook's myarr4 the 3-distance version gives exactly -0.48898477500990667 and the 4-distance version -0.49011716212553574 (the evaluator's score). Same direction (maximise, 0 = counterexample) and normalisation (worst error / (min side^2 / diameter)). Nothing was changed."),
    "arithmetic_kakeya": dict(
        kind="bound", reported="1.668", where="notebook cell 5 text, 'What AlphaEvolve found': C({0,1,2,infinity}; -1) >= 1.668, up from 1.61226",
        all=[("1.668", "notebook cell 5 text: the 4-slope case C({0,1,2,\\infty};-1) >= 1.668, up from the previously known 1.61226"),
             ("(no number)", "notebook cell 5 text: for the 3-slope case C({0,1,\\infty};-1) the lower bound improved only in the eighth decimal")],
        pick="1.668: the only number the notebook states",
        mismatch_reason="The stated 1.668 is for the 4-slope set {0,1,2,infinity}; the notebook's verification function (cell 1) avoids three slopes, (0,1), (1,0) and the tuple the program is called with, here (1,2), and the 3-slope improvement has no stated number. The program scores 1.1124 on that call, well under 1.668. An evaluator variant with a fourth avoided slope (1,1) gave the same 1.1124 for this program, so the cause is not established beyond: the stated value is for a different slope set than the one this evaluator calls. Nothing was changed."),
    "beat_the_average_game": dict(
        reported="0.3889526195239618", where="notebook cell 4, stored best_score_found_20000",
        all=[("0.389", "notebook cell 5 text: C >= 0.389"), ("0.3889526195239618", "notebook cell 4, stored best_score_found_20000")],
        pick="0.3889526195239618: the stored value of the program's own run; the text's 0.389 is the same rounded"),
    "factoring_n_factorial": dict(
        all=[("C(180) >= 54 (was 51); C(200) >= 59 (was 56); C(310) >= 93 (was 91)", "notebook cell 4 text, 'What AlphaEvolve found'")],
        pick="no program in the notebook to score; values recorded for the record"),
    "sum_difference_2": dict(
        all=[("around 1.21", "notebook cell 4 text: without hints AlphaEvolve only found lower bounds of around 1.21 (known: 1.2715)")],
        pick="no program in the notebook to score"),
    "erdos_discrepancy": dict(
        all=[("sign pattern of length 200, discrepancy 2; length 380 with the multiplicative hint", "notebook cell 4 text (known optimum 1160)")],
        pick="no program in the notebook to score"),
    "de_bruijn_sharma": dict(
        all=[("x-intercept (n^3 - 2n^2 + 3n - 14) / (n (n^2 + 3)) for odd n; y-intercept ((n-2)^4 + n - 2) / (n^2 (n-1)^2) for n >= 4", "notebook cell 1 text")],
        pick="no program in the notebook to score"),
    "logic_puzzles": dict(
        all=[("83 dollars on average (perfect strategy: 110)", "notebook cell 5 text")], pick="needs an LLM oracle; not scored"),
    "moving_sofa_3d": dict(
        reported="1.7560956478118896", where="notebook cell 26, stored variable best_score_found_iqhd (point_survival_score_iqhd = 1.8298194408416748)",
        all=[("1.7560956478118896", "notebook cell 26, stored variable best_score_found_iqhd")], pick="the stored best score; not scored here (needs jax)"),
    "no_isosceles_triangles": dict(
        all=[("size 108 (normalized 1.6875) for n = 64; normalized 1.6 for n = 100", "notebook cell 4: constructions listed as 'previous constructions' inside the evolved program's prompt, not a claim about the final data (sol_64 in cell 1 has 112 points)")],
        pick="not a stated AlphaEvolve result, so none is used"),
}
# Values on pages of problems that have no notebook.
PAGE_VALUES = {"erdos_minimum_overlap": [("0.380924", PAGE % (5, "14 May 2025"))]}

for _s in SPECS:
    _s.update(STATED.get(_s["name"], {}))
    if _s.get("reported") is not None and not _s.get("all"):
        _s["all"] = [(_s["reported"], _s.get("where"))]
