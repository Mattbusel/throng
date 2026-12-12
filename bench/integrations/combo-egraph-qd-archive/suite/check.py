"""Hidden-data checker: the answer formula (python syntax, constants already
substituted) must reach normalized MSE < 1e-6 on 60 fresh points per task.
Only a whitelisted expression grammar is evaluated."""
import ast, json, math, os, sys
sys.dont_write_bytecode = True
import feynman

ALLOWED = {"sin": math.sin, "cos": math.cos, "exp": math.exp, "log": math.log, "sqrt": math.sqrt}
CONSTS = {"pi": math.pi, "e": math.e}
NODES = (ast.Expression, ast.BinOp, ast.UnaryOp, ast.Constant, ast.Name, ast.Call, ast.Load,
         ast.Add, ast.Sub, ast.Mult, ast.Div, ast.Pow, ast.USub, ast.UAdd)


def compile_formula(text, names):
    text = text.strip().strip("`").replace("^", "**")
    if "=" in text:
        text = text.rsplit("=", 1)[1]
    tree = ast.parse(text.strip(), mode="eval")
    for n in ast.walk(tree):
        if not isinstance(n, NODES):
            raise ValueError("disallowed syntax")
        if isinstance(n, ast.Name) and n.id not in names and n.id not in ALLOWED and n.id not in CONSTS:
            raise ValueError("unknown name " + n.id)
        if isinstance(n, ast.Call) and not (isinstance(n.func, ast.Name) and n.func.id in ALLOWED):
            raise ValueError("disallowed call")
        if isinstance(n, ast.Constant) and not isinstance(n.value, (int, float)):
            raise ValueError("disallowed constant")
    code = compile(tree, "<answer>", "eval")
    return lambda env: eval(code, {"__builtins__": {}}, {**ALLOWED, **CONSTS, **env})


def main():
    out = json.load(open(sys.argv[-1], encoding="utf-8"))
    tid = os.environ["THRONG_TASK_ID"]
    spec, formula = next((s, f) for i, s, f in feynman.EQS if i == tid)
    names = [v for v, _, _ in spec]
    ans = out.get("answer_text") or ""
    line = [l for l in ans.splitlines() if l.strip().upper().startswith("ANSWER:")]
    if not line:
        return print(json.dumps({"score": 0.0, "pass": False}))
    try:
        f = compile_formula(line[-1].split(":", 1)[1], names)
        pts = feynman.points(spec, formula, 60, "hidden-" + tid)
        ys = [p[-1] for p in pts]
        mean = sum(ys) / len(ys)
        var = sum((y - mean) ** 2 for y in ys) / len(ys)
        err = sum((f(dict(zip(names, p[:-1]))) - p[-1]) ** 2 for p in pts) / len(pts) / max(var, 1e-300)
        ok = math.isfinite(err) and err < 1e-6
        print(json.dumps({"score": 1.0 if ok else max(0.0, 1.0 - min(err, 1.0)) * 0.0, "pass": ok}))
    except Exception:
        print(json.dumps({"score": 0.0, "pass": False}))


main()
