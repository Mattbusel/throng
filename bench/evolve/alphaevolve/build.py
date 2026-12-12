"""Generate the problem folders from a clone of google-deepmind/alphaevolve_repository_of_problems.

    python build.py <clone> [name ...]          write <name>/{problem.md,evaluator.py,seed.py,alphaevolve_best.py}
    python build.py <clone> --score [name ...]  also run the evaluators, write baseline.json and index.json
    python build.py <clone> --reconcile         keep the scores in each baseline.json, redo stated values, statuses and index.json

Notebooks are read as JSON. Only definitions, imports and constant assignments
are taken out of them (with `ast`); no notebook cell is executed here.
"""
import ast
import concurrent.futures
import glob
import hashlib
import json
import math
import os
import re
import subprocess
import sys
import warnings

import specs

warnings.simplefilter("ignore", SyntaxWarning)

sys.stdout.reconfigure(encoding="utf-8", errors="replace")

HERE = os.path.dirname(os.path.abspath(__file__))
COMMIT = "8f447457957deac61e28bf1676746f0753b3b2f8"
REPO = "https://github.com/google-deepmind/alphaevolve_repository_of_problems"
DROP_IMPORTS = ("matplotlib", "plotly", "google3", "IPython", "mpl_toolkits", "trimesh", "PIL", "cma_unused")


def status_classes(root):
    """Page number -> class from the repository's status.json (world_record, former_record, ...)."""
    with open(os.path.join(root, "status.json"), encoding="utf-8") as f:
        return {page: cls for cls, pages in json.load(f).items() for page in pages}


def class_of(classes, pages):
    found = sorted({classes[p] for p in pages if p in classes})
    return found[0] if len(found) == 1 else (found or None)


class Clone:
    def __init__(self, root):
        self.root = root
        self.cache = {}

    def cells(self, nb):
        if nb not in self.cache:
            files = sorted(glob.glob(os.path.join(self.root, "experiments", nb, "*.ipynb")))
            files = [f for f in files if not f.endswith("problem_6.ipynb")]
            with open(files[0], encoding="utf-8") as f:
                self.cache[nb] = (json.load(f)["cells"], os.path.basename(files[0]))
        return self.cache[nb]

    def source(self, nb, i):
        return "".join(self.cells(nb)[0][i]["source"])


def _is_data(node):
    """An assignment whose value is not a call to something the notebook defines."""
    v = node.value
    if not isinstance(v, ast.Call):
        return True
    f = ast.unparse(v.func)
    return f.startswith(("np.", "numpy.", "sys.float_info", "set", "dict", "list", "math.")) or f in ("float", "int")


def _imports(node):
    """The import statement, or None when it only serves plots or notebook hosting."""
    if isinstance(node, ast.ImportFrom):
        mod = node.module or ""
        if mod.split(".")[0] in DROP_IMPORTS:
            return None
        if mod == "collections.abc":
            node.module = "typing"
        return ast.unparse(node)
    node.names = [a for a in node.names if a.name.split(".")[0] not in DROP_IMPORTS]
    return ast.unparse(node) if node.names else None


def extract(clone, nb, part):
    """part = cell index, or (cell index, [names]) to keep only those definitions."""
    cell, names = part if isinstance(part, tuple) else (part, None)
    src = clone.source(nb, cell)
    src = "\n".join(l for l in src.split("\n") if not l.lstrip().startswith(("!", "%", "pip install")))
    if (nb, cell) in specs.CUT_AT:
        src = src[: src.index(specs.CUT_AT[(nb, cell)])]
    tree = ast.parse(src)
    lines = src.split("\n")
    out = []
    for node in tree.body:
        if isinstance(node, (ast.FunctionDef, ast.ClassDef)):
            if names is None or node.name in names:
                start = min([node.lineno] + [d.lineno for d in node.decorator_list])
                out.append("\n".join(lines[start - 1 : node.end_lineno]))
        elif isinstance(node, (ast.Assign, ast.AnnAssign)):
            targets = [ast.unparse(t) for t in (node.targets if isinstance(node, ast.Assign) else [node.target])]
            keep = any(t in names for t in targets) if names is not None else (node.value is not None and _is_data(node))
            if keep:
                out.append(ast.get_source_segment(src, node))
        elif isinstance(node, (ast.Import, ast.ImportFrom)) and names is None:
            text = _imports(node)
            if text:
                out.append(text)
    if names is not None:
        missing = [n for n in names if not re.search(r"(^|\n)\s*(def |class )?%s\b" % re.escape(n), "\n".join(out))]
        if missing:
            raise KeyError("%s cell %d has no %s" % (nb, cell, missing))
    return "# --- notebook cell %d ---\n%s\n" % (cell, "\n".join(out))


PRELUDE = """import collections, copy, dataclasses, enum, functools, itertools, logging, math, random, re, sys, time, warnings
from typing import Any, Callable, Dict, List, Mapping, Sequence, Set, Tuple, Union
import numpy as np
"""
OPTIONAL = {
    "scipy": "import scipy\nimport scipy.linalg as la\nfrom scipy import integrate, optimize\n",
    "numba": "import numba\nfrom numba import njit\n",
    "sympy": "import sympy\n",
}


def program_header(spec):
    libs = spec.get("libs", ["scipy"])
    text = PRELUDE + "".join(OPTIONAL[k] for k in libs)
    if "scipy" in libs:
        text += "minimize = optimize.minimize\n"
    return text


TIME_LOOP = re.compile(r"(time\.time\(\) - \w+\s*<=?\s*)(np\.random\.\w+\([^()]*\)|\d+(?:\.\d+)?)")
TIME_VAR = re.compile(r"\b((?:max_runtime|total_time|running_time|search_duration|time_limit|max_search_time|total_runtime|random_runtime|runtime_seconds|max_runtime_seconds|run_duration|MAX_TIME_SECONDS|max_time|max_duration)(?:\s*:\s*\w+)?\s*=\s*)(np\.random\.\w+\([^()]*\)|\d+(?:\.\d+)?)")


def limit_time(text, seconds):
    """Cut the program's own search budget so that it finishes under the evaluator."""
    for pattern in (TIME_LOOP, TIME_VAR):
        text = pattern.sub(lambda m: m.group(1) + str(seconds), text)
    return text


def build_program(clone, spec, key):
    """The seed or AlphaEvolve's program, or None when the notebook has none."""
    parts = spec.get(key)
    literal = spec.get(key + "_src")
    if parts is None and literal is None:
        return None
    chunks = [program_header(spec), spec.get(key + "_header", "")]
    for part in parts or []:
        if spec.get(key + "_raw"):
            chunks.append("# --- notebook cell %d (verbatim) ---\n%s\n" % (part, clone.source(spec["nb"], part)))
        else:
            chunks.append(extract(clone, spec["nb"], part))
    if literal:
        chunks.append(literal)
    text = "\n".join(chunks)
    for old, new in spec.get(key + "_edits", []):
        if old not in text:
            raise KeyError("%s: edit target %r not found in %s" % (spec["name"], old, key))
        text = text.replace(old, new)
    if parts:
        cut = limit_time(text, spec.get("budget", 10))
        if cut != text:
            spec.setdefault("cut", set()).add(key)
        text = cut
    return text


def build_evaluator(clone, spec):
    with open(os.path.join(HERE, "runner.py"), encoding="utf-8") as f:
        runner = f.read()
    out = ['"""Evaluator for %s. Generated by ../build.py; do not edit.' % spec["name"], "", "Verification code: %s experiments/%s, commit %s (Apache-2.0)." % (REPO, spec["nb"], COMMIT), "Usage: python evaluator.py [--program seed.py] [--n N] [--timeout S]", "Prints one JSON line: {\"score\", \"valid\", \"metrics\", \"feedback\"}.", '"""']
    if spec.get("requires"):
        out.append(
            "import importlib.util, json, sys\n"
            "_missing = [m for m in %r if importlib.util.find_spec(m) is None]\n"
            "if _missing:\n"
            "    print(json.dumps({\"score\": 0.0, \"valid\": False, \"feedback\": \"needs dependency: \" + \", \".join(_missing)}))\n"
            "    sys.exit(0)" % (spec["requires"],)
        )
    out.append(program_header(spec))
    out.append(spec.get("verify_header", ""))
    for part in spec.get("verify", []):
        text = extract(clone, spec["nb"], part)
        for old, new in spec.get("verify_edits", []):
            text = text.replace(old, new)
        out.append(text)
    out.append("# --- adapter ---")
    out.append("DEFAULT_N = %d\nTIMEOUT = %r\nIN_CHILD = %r\n" % (spec.get("n", 0), float(spec.get("timeout", 30)), bool(spec.get("in_child"))))
    out.append(spec["adapter"].strip() + "\n")
    out.append(runner)
    return "\n".join(out)


def problem_md(clone, spec):
    prompt = []
    for i in spec.get("prompt", []):
        text = clone.source(spec["nb"], i).strip()
        # A prompt is sometimes stored as a code cell.
        prompt.append(text)
    goal = "maximize" if spec["direction"] == "max" else "minimize"
    parts = [
        "# %s" % spec["title"],
        "Objective: **%s** the score printed by the evaluator (`--direction %s`)." % (goal, spec["direction"]),
        "## What your program must provide\n\n%s\n\nIt is run by `evaluator.py` in a child process with a %g s time limit%s. These scoring functions and `np` are already in its globals." % (spec["interface"], spec.get("timeout", 30), ", so keep any internal search budget well below that" if True else ""),
        "## Prompt from the AlphaEvolve notebook (verbatim; its time budgets and helper names are the original experiment's)\n\n" + ("\n\n".join(prompt) if prompt else "(The notebook contains no prompt for this problem.)"),
        "---\nSource: B. Georgiev, J. Gómez-Serrano, T. Tao, A. Z. Wagner, *Mathematical exploration and discovery at scale*, arXiv:2511.02864; %s, commit %s, `experiments/%s` (Apache-2.0)." % (REPO, COMMIT, spec["nb"]),
    ]
    return "\n\n".join(parts) + "\n"


def write(path, text):
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)


def split_of(name):
    return "dev" if int(hashlib.sha256(name.encode("utf-8")).hexdigest(), 16) % 2 == 0 else "test"


def run_eval(folder, program, timeout):
    path = os.path.join(folder, program)
    if not os.path.exists(path):
        return None
    try:
        p = subprocess.run([sys.executable, "evaluator.py", "--program", program], cwd=folder, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=timeout + 600)
    except subprocess.TimeoutExpired:
        return {"score": 0.0, "valid": False, "feedback": "verification did not finish in %ds" % (timeout + 600)}
    lines = [l for l in p.stdout.splitlines() if l.strip()]
    try:
        return json.loads(lines[-1])
    except (IndexError, ValueError):
        return {"score": 0.0, "valid": False, "feedback": "evaluator crashed: " + p.stderr[-600:]}


def matches(score, spec):
    """Does the score equal the stated value to the precision it is stated with?
    A stated one-sided bound (kind "bound") is reproduced by a score at least as good."""
    if spec.get("kind") == "bound":
        value = float(spec["reported"])
        return score >= value if spec["direction"] == "max" else score <= value
    if spec.get("target") is not None:
        value, places = spec["target"], spec.get("places")
    else:
        text = spec["reported"]
        value = float(text)
        places = len(text.split(".")[1]) if "." in text else 0
    if places is None:
        return math.isclose(score, value, rel_tol=1e-6, abs_tol=1e-9)
    unit = 10.0 ** -places
    # Stated values are either rounded or cut off after the last digit.
    return abs(score - value) <= unit / 2 + 1e-12 or 0 <= abs(score) - abs(value) < unit


def status_of(spec, best, seed):
    if spec.get("requires"):
        import importlib.util

        missing = [m for m in spec["requires"] if importlib.util.find_spec(m) is None]
        if missing:
            return "needs-dependency (%s)" % ", ".join(missing), None
    if best is None:
        return "failed (%s)" % spec.get("why", "the notebook has no AlphaEvolve program or construction"), None
    if not best["valid"]:
        return "failed (evaluator rejects alphaevolve_best.py: %s)" % best["feedback"][:200].replace("\n", " "), False
    if spec.get("reported") is None:
        return "failed (no AlphaEvolve value is stated in the notebook's text or outputs, the problem page's table or status.json (which gives a class only), so reproduction cannot be checked; the evaluator accepts the construction)", None
    if matches(best["score"], spec):
        # "ok" is AlphaEvolve's own program reproducing AlphaEvolve's stated value.
        return ("ok-reconstructed" if spec.get("best_origin") else "ok"), True
    return "evaluator-mismatch", False


def stated_fields(spec, classes):
    """The stated values and where they stand, shared by --score and --reconcile."""
    fields = {
        "alphaevolve_reported": spec.get("reported"),
        "reported_where": spec.get("where"),
        "reported_kind": (spec.get("kind") or "exact") if spec.get("reported") is not None else None,
        "alphaevolve_reported_all": [{"value": v, "where": w} for v, w in spec.get("all", [])],
        "reported_pick_reason": spec.get("pick"),
        "status_json_class": class_of(classes, spec["pages"]),
    }
    if spec.get("mismatch_reason"):
        fields["mismatch_reason"] = spec["mismatch_reason"]
    return fields


def score(spec, classes=None):
    folder = os.path.join(HERE, spec["name"])
    timeout = spec.get("timeout", 30)
    best = run_eval(folder, "alphaevolve_best.py", timeout)
    seed = run_eval(folder, "seed.py", timeout) if not spec.get("skip_seed") else None
    status, reproduces = status_of(spec, best, seed)
    base = {
        "alphaevolve_score": best["score"] if best and best["valid"] else None,
        **stated_fields(spec, classes or {}),
        "reproduces": reproduces,
        "seed_score": seed["score"] if seed and seed["valid"] else None,
        "seed_valid": bool(seed and seed["valid"]),
        "seed_origin": spec.get("seed_origin", "notebook initial program"),
        "best_origin": spec.get("best_origin", "notebook") if best is not None else None,
        "direction": spec["direction"],
        "prior_human_best": spec.get("prior"),
        "n": spec.get("n", 0),
        "modifications": ["%s: %r -> %r" % (k, o, n) for k in ("seed", "best", "verify") for o, n in spec.get(k + "_edits", [])]
        + ["%s: internal search time budgets cut to %d s" % (k, spec.get("budget", 10)) for k in sorted(spec.get("cut", ()))]
        + spec.get("notes", []),
    }
    for label, result in (("alphaevolve_feedback", best), ("seed_feedback", seed)):
        if result and not result["valid"]:
            base[label] = result["feedback"][:300]
    write(os.path.join(folder, "baseline.json"), json.dumps(base, indent=2, ensure_ascii=False) + "\n")
    print("%-52s %-20s best=%s seed=%s" % (spec["name"], status[:20], base["alphaevolve_score"], base["seed_score"]), flush=True)
    return status


STATUS_MEANINGS = {
    "ok": "AlphaEvolve's own program from the notebook reproduces AlphaEvolve's stated value",
    "ok-reconstructed": "a program throng reconstructed from the notebook's text (the notebook has none) reproduces the stated value",
    "evaluator-mismatch": "the notebook's program scores differently from the stated value; baseline.json has mismatch_reason",
    "failed": "no program, no stated value, or the evaluator rejects the program (the reason follows in brackets)",
    "needs-dependency": "the evaluator needs a package or an LLM that is not available",
    "no-notebook": "the problem page links no usable notebook",
}


def category(status):
    return status.split(" (")[0]


def summary(problems):
    by_status, by_class = {}, {}
    for p in problems:
        by_status[category(p["status"])] = by_status.get(category(p["status"]), 0) + 1
        key = p["status_json_class"] or "unclassified"
        by_class[key] = by_class.get(key, 0) + 1
    return {"total": len(problems), "by_status": dict(sorted(by_status.items())), "by_status_json_class": dict(sorted(by_class.items()))}


def reconcile(classes):
    """Recompute statuses and stated values from the scores already in each baseline.json,
    without running the evaluators (--score does that)."""
    statuses = {}
    for spec in specs.SPECS:
        path = os.path.join(HERE, spec["name"], "baseline.json")
        with open(path, encoding="utf-8") as f:
            old = json.load(f)
        have = old.get("alphaevolve_score") is not None
        best = {"score": old["alphaevolve_score"], "valid": True, "feedback": ""} if have else None
        if best is None and old.get("alphaevolve_feedback"):
            best = {"score": 0.0, "valid": False, "feedback": old["alphaevolve_feedback"]}
        if old.get("best_origin") is None and best is None:
            best = None
        status, reproduces = status_of(spec, best, None)
        new = {}
        for key, value in old.items():
            new[key] = value
            if key == "alphaevolve_score":
                new.update(stated_fields(spec, classes))
        new.pop("reproduces", None)
        new["reproduces"] = reproduces
        for key in ("alphaevolve_reported", "reported_where"):
            new[key] = stated_fields(spec, classes)[key]
        write(path, json.dumps(new, indent=2, ensure_ascii=False) + "\n")
        statuses[spec["name"]] = status
    return statuses


def write_index(statuses, classes):
    path = os.path.join(HERE, "index.json")
    problems = []
    for spec in specs.SPECS:
        name = spec["name"]
        problems.append(
            {
                "name": name,
                "pages": spec["pages"],
                "notebook": "experiments/%s" % spec["nb"],
                "status": statuses[name],
                "status_json_class": class_of(classes, spec["pages"]),
                "split": split_of(name),
                "direction": spec["direction"],
                "eval_timeout": int(spec.get("timeout", 30)) + 600,
            }
        )
    for name, pages, note in specs.NO_NOTEBOOK:
        entry = {"name": name, "pages": pages, "notebook": None, "status": "no-notebook", "status_json_class": class_of(classes, pages), "split": split_of(name), "note": note}
        if name in specs.PAGE_VALUES:
            entry["page_values"] = [{"value": v, "where": w} for v, w in specs.PAGE_VALUES[name]]
        problems.append(entry)
    index = {
        "source": REPO,
        "commit": COMMIT,
        "split_rule": "sha256(name) even = dev, odd = test",
        "status_meanings": STATUS_MEANINGS,
        "summary": summary(problems),
        "problems": problems,
        "other_notebooks": specs.OTHER_NOTEBOOKS,
    }
    write(path, json.dumps(index, indent=2, ensure_ascii=False) + "\n")


def main():
    args = [a for a in sys.argv[1:] if a not in ("--score", "--reconcile")]
    do_score = "--score" in sys.argv
    do_reconcile = "--reconcile" in sys.argv
    clone = Clone(args[0])
    classes = status_classes(args[0])
    wanted = args[1:]
    if do_reconcile:
        write_index(reconcile(classes), classes)
        return
    index_path = os.path.join(HERE, "index.json")
    statuses = {}
    if os.path.exists(index_path):
        with open(index_path, encoding="utf-8") as f:
            statuses = {p["name"]: p["status"] for p in json.load(f)["problems"]}
    built = []
    for spec in specs.SPECS:
        if wanted and spec["name"] not in wanted:
            continue
        folder = os.path.join(HERE, spec["name"])
        os.makedirs(folder, exist_ok=True)
        try:
            if spec.get("n_from_best"):
                data = extract(clone, spec["nb"], (spec["best"][0][0], [spec["n_from_best"]]))
                spec["n"] = len(ast.parse(data).body[0].value.elts)
            write(os.path.join(folder, "problem.md"), problem_md(clone, spec))
            write(os.path.join(folder, "evaluator.py"), build_evaluator(clone, spec))
            seed = build_program(clone, spec, "seed")
            if seed is None:
                raise KeyError("no seed specified")
            write(os.path.join(folder, "seed.py"), seed)
            best = build_program(clone, spec, "best")
            if best is not None:
                write(os.path.join(folder, "alphaevolve_best.py"), best)
        except Exception as e:
            statuses[spec["name"]] = "failed (build: %s)" % e
            print("BUILD FAILED", spec["name"], type(e).__name__, e)
            continue
        built.append(spec)
    if do_score:
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            for spec, status in zip(built, pool.map(lambda s: score(s, classes), built)):
                statuses[spec["name"]] = status
    if do_score and all(s["name"] in statuses for s in specs.SPECS):
        write_index(statuses, classes)


if __name__ == "__main__":
    main()
