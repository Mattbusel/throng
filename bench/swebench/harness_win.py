"""Run the official harness (swebench.harness.run_evaluation) unchanged on Windows.

On Windows, Path.write_text writes CRLF and the ANSI code page, so the eval.sh and patch.diff the
harness copies into the Linux container arrive with CRLF and bash fails ("$'testbed\r'"). This
wrapper makes write_text write LF; run it with PYTHONUTF8=1 so files are UTF-8. Nothing else changes.
"""
import pathlib
import runpy
import sys

_orig = pathlib.Path.write_text


def _write_text(self, data, encoding=None, errors=None, newline=None):
    return _orig(self, data, encoding=encoding or "utf-8", errors=errors, newline="\n" if newline is None else newline)


pathlib.Path.write_text = _write_text
sys.argv[0] = "swebench.harness.run_evaluation"
runpy.run_module("swebench.harness.run_evaluation", run_name="__main__", alter_sys=True)
