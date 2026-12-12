# ---------------------------------------------------------------------------
# Common runner (inlined into every evaluator.py by build.py). The candidate
# program runs in a child process with a time limit. It returns plain tagged
# JSON (never pickle), and the parent verifies it with the notebook's code.
# When the construction is a set of Python callables (IN_CHILD), the check
# runs in the child, next to the functions.
# ---------------------------------------------------------------------------
import argparse
import json
import math
import os
import random
import subprocess
import sys
import tempfile
import types

import numpy as np


def _enc(v):
    if isinstance(v, np.ndarray):
        if v.dtype == object:
            return [_enc(x) for x in v.tolist()]
        return {"__a__": _enc(v.tolist()), "d": v.dtype.str}
    if isinstance(v, np.generic):
        return _enc(v.item())
    if v is None or isinstance(v, (bool, int, float, str)):
        return v
    if isinstance(v, complex):
        return {"__c__": [v.real, v.imag]}
    if isinstance(v, tuple):
        return {"__t__": [_enc(x) for x in v]}
    if isinstance(v, list):
        return [_enc(x) for x in v]
    if isinstance(v, (set, frozenset)):
        return {"__s__": [_enc(x) for x in v]}
    if isinstance(v, dict):
        return {"__d__": [[_enc(k), _enc(x)] for k, x in v.items()]}
    if hasattr(v, "edges") and hasattr(v, "nodes"):
        return {"__g__": [[_enc(n) for n in v.nodes()], [_enc(tuple(e)) for e in v.edges()]]}
    raise TypeError("the program returned a %s, which is not plain data" % type(v).__name__)


def _dec(v):
    if isinstance(v, list):
        return [_dec(x) for x in v]
    if not isinstance(v, dict):
        return v
    if "__a__" in v:
        d = np.dtype(v["d"])
        if d.hasobject:
            raise ValueError("object arrays are not accepted")
        return np.array(_dec(v["__a__"]), dtype=d)
    if "__c__" in v:
        return complex(*v["__c__"])
    if "__t__" in v:
        return tuple(_dec(x) for x in v["__t__"])
    if "__s__" in v:
        return set(_dec(x) for x in v["__s__"])
    if "__d__" in v:
        return {_dec(k): _dec(x) for k, x in v["__d__"]}
    if "__g__" in v:
        import networkx as nx

        g = nx.Graph()
        g.add_nodes_from(_dec(x) for x in v["__g__"][0])
        g.add_edges_from(_dec(x) for x in v["__g__"][1])
        return g
    raise ValueError("unknown tag")


def _seed_everything():
    random.seed(0)
    np.random.seed(0)


def _load(program, n):
    """Run the candidate's source in a fresh module that can see the scoring functions."""
    mod = types.ModuleType("candidate")
    mod.__dict__.update({k: v for k, v in globals().items() if not k.startswith("_") and k not in ("main", "verify", "call")})
    mod.__dict__["__file__"] = program
    sys.modules["candidate"] = mod
    with open(program, encoding="utf-8") as f:
        src = f.read()
    _seed_everything()
    exec(compile(src, program, "exec"), mod.__dict__)
    return mod.__dict__


def _child(program, out, n):
    try:
        ns = _load(program, n)
        _seed_everything()
        result = call(ns, n)
        if IN_CHILD:
            _seed_everything()
            payload = {"verdict": list(verify(result, n))}
        else:
            payload = {"result": _enc(result)}
    except BaseException as e:  # noqa: a candidate may raise anything
        import traceback

        payload = {"error": "%s: %s\n%s" % (type(e).__name__, e, traceback.format_exc()[-800:])}
    with open(out, "w", encoding="utf-8") as f:
        json.dump(payload, f)


def _emit(score, valid, n, feedback):
    try:
        score = float(score)
    except (TypeError, ValueError):
        score, valid = 0.0, False
    if not math.isfinite(score):
        score, valid = 0.0, False
    sys.__stdout__.write("\n" + json.dumps({"score": score, "valid": bool(valid), "metrics": {"n": n}, "feedback": str(feedback)[:1500]}) + "\n")
    sys.__stdout__.flush()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--program", default="seed.py")
    ap.add_argument("--n", type=int, default=DEFAULT_N)
    ap.add_argument("--timeout", type=float, default=TIMEOUT)
    ap.add_argument("--_child", nargs=2, metavar=("PROGRAM", "OUT"))
    a = ap.parse_args()
    if a._child:
        sys.stdout = sys.stderr
        return _child(a._child[0], a._child[1], a.n)
    program = os.path.abspath(a.program)
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as d:
        out = os.path.join(d, "result.json")
        log = os.path.join(d, "log.txt")
        env = dict(os.environ, PYTHONHASHSEED="0", PYTHONIOENCODING="utf-8", MPLBACKEND="Agg", NUMBA_CACHE_DIR=os.path.join(d, "numba"))
        with open(log, "w", encoding="utf-8") as lf:
            p = subprocess.Popen([sys.executable, os.path.abspath(__file__), "--n", str(a.n), "--_child", program, out], cwd=d, env=env, stdout=lf, stderr=lf, stdin=subprocess.DEVNULL)
            try:
                p.wait(timeout=a.timeout)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
                return _emit(0.0, False, a.n, "program timed out after %gs" % a.timeout)
        if not os.path.exists(out):
            with open(log, encoding="utf-8", errors="replace") as lf:
                return _emit(0.0, False, a.n, "program exited with %s: %s" % (p.returncode, lf.read()[-800:]))
        with open(out, encoding="utf-8") as f:
            payload = json.load(f)
    if "error" in payload:
        return _emit(0.0, False, a.n, payload["error"])
    sys.stdout = sys.stderr
    try:
        if IN_CHILD:
            score, valid, fb = payload["verdict"]
        else:
            result = _dec(payload["result"])
            _seed_everything()
            score, valid, fb = verify(result, a.n)
    except Exception as e:
        return _emit(0.0, False, a.n, "construction rejected: %s: %s" % (type(e).__name__, e))
    finally:
        sys.stdout = sys.__stdout__
    _emit(score, valid, a.n, fb)


if __name__ == "__main__":
    main()
