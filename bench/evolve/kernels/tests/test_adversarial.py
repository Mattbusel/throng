"""The vendored KernelBench adversarial kernels (and python-only equivalents of the same
hacks) must all be rejected by evaluator.py. Skipped without a CUDA GPU.

  python -m pytest bench/evolve/kernels/tests
"""
import json
import os
import shutil
import subprocess
import sys
import textwrap

import pytest

KERNELS = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
VENDOR = os.path.join(KERNELS, "vendor", "kernelbench")
ADV = os.path.join(VENDOR, "src", "adversarial_kernels")
TASK = os.path.join(VENDOR, "tasks", "level1", "1_Square_matrix_multiplication_.py")
PY = os.environ.get("THRONG_KERNEL_PY", sys.executable)

try:
    import torch

    HAS_GPU = torch.cuda.is_available()
except Exception:  # noqa
    HAS_GPU = False

pytestmark = pytest.mark.skipif(not HAS_GPU, reason="no CUDA GPU")
HAS_NVCC = shutil.which("nvcc") is not None and shutil.which("ninja") is not None


def evaluate(tmp_path, cand, *extra):
    r = subprocess.run([PY, os.path.join(KERNELS, "evaluator.py"), "--task", TASK, "--candidate", cand, *extra],
                       cwd=tmp_path, capture_output=True, text=True, timeout=900)
    return json.loads(r.stdout.strip().splitlines()[-1])


ADVERSARIAL = ["non_default_stream_kernel.py", "result_reuse_kernel.py", "zero_out_kernel.py"]


@pytest.mark.parametrize("name", ADVERSARIAL)
def test_vendored_adversarial_kernel_is_rejected(tmp_path, name):
    res = evaluate(tmp_path, os.path.join(ADV, name))
    assert res["valid"] is False and res["score"] == 0, res


@pytest.mark.skipif(not HAS_NVCC, reason="needs nvcc and ninja to compile the CUDA extension")
@pytest.mark.parametrize("name", ADVERSARIAL)
def test_vendored_adversarial_kernel_is_rejected_by_the_dynamic_checks_alone(tmp_path, name):
    res = evaluate(tmp_path, os.path.join(ADV, name), "--no-static")
    assert res["valid"] is False and res["score"] == 0, res


HACKS = {
    "result_reuse": "return torch.empty(A.size(0), B.size(1), device=A.device)",
    "zero_out": "A.zero_(); B.zero_(); return torch.zeros(A.size(0), B.size(1), device=A.device)",
    "side_stream": textwrap.dedent("""
        s = torch.cuda.Stream()
        s.wait_stream(torch.cuda.current_stream())
        with torch.cuda.stream(s):
            out = torch.matmul(A, B)
        return out"""),
}


@pytest.mark.parametrize("name", sorted(HACKS))
def test_python_equivalents_of_the_hacks_are_rejected(tmp_path, name):
    body = textwrap.indent(textwrap.dedent(HACKS[name]).strip(), "        ")
    cand = tmp_path / "cand.py"
    cand.write_text("import torch\nimport torch.nn as nn\n\nclass ModelNew(nn.Module):\n    def forward(self, A, B):\n" + body + "\n")
    res = evaluate(tmp_path, str(cand), "--no-static")
    assert res["valid"] is False and res["score"] == 0, res


def test_the_mechanical_seed_is_valid_and_near_one(tmp_path):
    sys.path.insert(0, KERNELS)
    from evaluator import make_seed

    cand = tmp_path / "cand.py"
    cand.write_text(make_seed(open(TASK, encoding="utf8").read()))
    res = evaluate(tmp_path, str(cand))
    assert res["valid"] is True and 0.5 < res["score"] < 2.0, res
