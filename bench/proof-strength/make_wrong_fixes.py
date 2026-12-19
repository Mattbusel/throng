"""Hand-written known-wrong fixes for three swe-dev tasks, as overlay folders (the changed files only).

python -I make_wrong_fixes.py   (reads ../tasks/<iid>/base read-only; writes ./wrong/<iid>/<name>/)

Each one is a plausible partial or misplaced fix that fails the task's official FAIL_TO_PASS test:
- sympy__sympy-24562 / isdigit: converts a digit-string q to int before the p branch multiplies it, so
  Rational('0.5', '100') == 1/200, but Rational('1.5', '1.5') still multiplies the string '1.5'.
- sympy__sympy-22456 / atom-only: makes String an Atom (the first half of the reference fix) without giving it a
  func that rebuilds it from no args, so st.func(*st.args) still raises.
- django__django-15467 / choice-field: applies a custom empty_label in formfield_for_choice_field (the code at
  "row 234" the issue names, in this checkout), not in formfield_for_foreignkey, so the foreign key case is unchanged.
"""
from pathlib import Path

HERE = Path(__file__).resolve().parent
TASKS = HERE.parent / "tasks"


def edit(iid: str, name: str, rel: str, old: str, new: str) -> None:
    src = (TASKS / iid / "base" / rel).read_text(encoding="utf-8")
    assert src.count(old) == 1, (iid, name, rel)
    dst = HERE / "wrong" / iid / name / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_text(src.replace(old, new), encoding="utf-8", newline="\n")
    print("wrote", dst.relative_to(HERE))


edit("sympy__sympy-24562", "isdigit", "sympy/core/numbers.py",
     "        if not isinstance(p, SYMPY_INTS):\n            p = Rational(p)\n            q *= p.q\n",
     "        if isinstance(q, str) and q.isdigit():\n            q = int(q)\n\n        if not isinstance(p, SYMPY_INTS):\n            p = Rational(p)\n            q *= p.q\n")
edit("sympy__sympy-22456", "atom-only", "sympy/codegen/ast.py",
     "from sympy.core.expr import Expr\n", "from sympy.core.expr import Expr, Atom\n")
# the second edit goes on top of the first
p = HERE / "wrong" / "sympy__sympy-22456" / "atom-only" / "sympy/codegen/ast.py"
t = p.read_text(encoding="utf-8")
assert t.count("class String(Token):") == 1
p.write_text(t.replace("class String(Token):", "class String(Atom, Token):"), encoding="utf-8", newline="\n")
edit("django__django-15467", "choice-field", "django/contrib/admin/options.py",
     '                kwargs["choices"] = db_field.get_choices(\n                    include_blank=db_field.blank, blank_choice=[("", _("None"))]\n                )\n',
     '                kwargs["choices"] = db_field.get_choices(\n                    include_blank=db_field.blank,\n                    blank_choice=[("", kwargs.pop("empty_label", _("None")))],\n                )\n')
