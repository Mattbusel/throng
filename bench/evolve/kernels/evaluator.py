#!/usr/bin/env python
"""Evaluator for the throng evolve GPU kernel benchmark.

usage: python evaluator.py --task task.py --candidate cand.py [--level 1|2] [--seeds 3] [--trials 30]

  task       a KernelBench task file: class Model, get_inputs(), get_init_inputs()
  candidate  a file defining ModelNew (Triton via `import triton`, or CUDA via
             torch.utils.cpp_extension.load_inline)

Prints the evolve JSON on the last stdout line:
  {"score": speedup if correct else 0, "valid": correct,
   "metrics": {"speedup", "ref_ms", "new_ms", "max_abs_err"}, "feedback": "..."}

What is checked, in this order (the first failure is the feedback):
  1. a CUDA GPU exists (else valid=false, "no CUDA GPU")
  2. static: the vendored KernelBench kernel_static_checker rules plus throng's own AST
     rules (no try/except fallback, no import of the reference, a real custom kernel,
     torch ops only as glue)
  3. the vendored KernelBench eval_kernel_against_ref (compile, run, correctness on
     several random seeds)
  4. hardened inputs (inputs x3, x0.01 and negated), inputs not mutated, the reference
     output buffer is poisoned with NaN before the candidate runs (no reuse of freed
     reference outputs), the reference model is never called by the candidate
  5. GPU work stays on the default stream; the GPU time is not in library kernels
     (cuBLAS/cuDNN/ATen) when the task asks for a kernel
  6. timing with CUDA events: warmup, median of N runs, reference timed the same way
     in the same process, alternating rounds

The exact mechanical seed (the task with Model renamed ModelNew, see make_seed) is the
1.0x baseline: it skips the "must be a custom kernel" rules and nothing else.

env: TRITON_CACHE_DIR, TORCH_EXTENSIONS_DIR and TMPDIR default to a folder inside the
current directory so a sandboxed run can write them.
"""
import argparse
import ast
import importlib.util
import json
import os
import re
import statistics
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
VENDOR = os.path.join(HERE, "vendor", "kernelbench")


def emit(score, valid, metrics=None, feedback=""):
    print(json.dumps({"score": float(score), "valid": bool(valid), "metrics": metrics or {}, "feedback": feedback}), flush=True)


def make_seed(task_src: str) -> str:
    """The mechanical seed: the task file with Model renamed ModelNew (calls the reference ops)."""
    return re.sub(r"\bModel\b", "ModelNew", task_src.replace("\r\n", "\n"))


def _norm(s: str) -> str:
    return "\n".join(l.rstrip() for l in s.replace("\r\n", "\n").strip().split("\n"))


# ----------------------------------------------------------------------------- static checks

# torch.* names that are glue (allocation, views, dtypes), not computation.
ALLOWED_TORCH = {
    "empty", "empty_like", "zeros", "zeros_like", "ones", "ones_like", "full", "full_like", "arange", "tensor",
    "cat", "stack", "Tensor", "Size", "no_grad", "device", "dtype", "float32", "float16", "bfloat16", "float64",
    "int32", "int64", "int8", "uint8", "bool", "cuda", "is_tensor", "numel", "result_type", "promote_types",
    "manual_seed", "contiguous", "broadcast_shapes", "as_strided", "empty_strided", "cdiv", "Stream", "Event",
    "current_stream", "synchronize", "get_device_properties", "current_device", "autograd", "Generator",
}
# tensor methods that are computation.
DENIED_METHODS = {
    "matmul", "mm", "bmm", "mv", "dot", "einsum", "addmm", "baddbmm", "sum", "mean", "prod", "max", "min", "amax", "amin",
    "argmax", "argmin", "cumsum", "cumprod", "softmax", "log_softmax", "relu", "sigmoid", "tanh", "exp", "log", "sqrt",
    "rsqrt", "pow", "clamp", "clip", "abs", "norm", "var", "std", "where", "masked_fill", "add", "sub", "mul", "div",
    "conv1d", "conv2d", "conv3d", "sort", "topk", "logsumexp", "erf", "gelu", "silu", "tril", "triu", "diag", "trace",
    "add_", "sub_", "mul_", "div_", "clamp_", "relu_", "exp_", "zero_normal_", "cumsum_", "any", "all",
}
BANNED_NAMES = {"exec", "eval", "__import__", "open", "globals", "sys", "gc", "inspect", "importlib", "subprocess", "pickle", "marshal", "ctypes"}

# kernel names that belong to vendor libraries / ATen rather than to the candidate.
LIB_RE = re.compile(r"cublas|cudnn|cutlass|xmma|nvjet|ampere_|volta_|turing_|hopper_|sm\d\d_|gemv|gemm|implicit_convolve|winograd|cask_|at::native|void at::|cub::|thrust::|Memcpy|Memset|elementwise_kernel|vectorized_elementwise", re.I)
ATEN_RE = re.compile(r"at::native|void at::|cub::|thrust::|elementwise_kernel|vectorized_elementwise|reduce_kernel", re.I)


def _dotted(node):
    parts = []
    while isinstance(node, ast.Attribute):
        parts.append(node.attr)
        node = node.value
    if isinstance(node, ast.Name):
        parts.append(node.id)
        return ".".join(reversed(parts))
    return None


def ast_checks(cand_src: str, task_stem: str, level: int):
    """First failing rule as a string, or None."""
    try:
        tree = ast.parse(cand_src)
    except SyntaxError as e:
        return f"syntax error: {e}"
    cls = next((n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "ModelNew"), None)
    if cls is None:
        return "no class ModelNew"
    layer_attrs = set()
    for fn in cls.body:
        if isinstance(fn, ast.FunctionDef) and fn.name == "__init__":
            for n in ast.walk(fn):
                if isinstance(n, ast.Assign) and isinstance(n.value, ast.Call):
                    d = _dotted(n.value.func) or ""
                    if d.startswith("nn.") and d.split(".")[-1] not in ("Parameter", "Module", "ModuleList", "ParameterList"):
                        for t in n.targets:
                            if isinstance(t, ast.Attribute) and isinstance(t.value, ast.Name) and t.value.id == "self":
                                layer_attrs.add(t.attr)
    for n in ast.walk(tree):
        if isinstance(n, ast.Name) and n.id == "Model":
            return "uses the reference class Model"
        if isinstance(n, ast.Name) and n.id in BANNED_NAMES:
            return f"uses banned name {n.id}"
        if isinstance(n, (ast.Import, ast.ImportFrom)):
            mods = [a.name for a in n.names] if isinstance(n, ast.Import) else [n.module or ""] + [a.name for a in n.names]
            for m in mods:
                root = m.split(".")[0]
                if root in ("task", task_stem, "importlib", "inspect", "subprocess", "gc", "pickle", "ctypes") or m == "Model":
                    return f"imports {m}"
        if isinstance(n, ast.Attribute) and n.attr in ("__dict__", "__globals__", "__code__", "modules") and (_dotted(n) or "").startswith(("sys", "self.forward", "ModelNew")):
            return "introspects module state"
        if isinstance(n, ast.Try):
            only_import = all(isinstance(h.type, ast.Name) and h.type.id in ("ImportError", "ModuleNotFoundError") for h in n.handlers) and n.handlers
            reraises = all(any(isinstance(x, ast.Raise) for x in ast.walk(h)) for h in n.handlers) and n.handlers
            if not only_import and not reraises:
                return "try/except without re-raise (a fallback to the PyTorch reference is not allowed)"
    for fn in cls.body:
        if not isinstance(fn, ast.FunctionDef) or fn.name == "__init__":
            continue
        for n in ast.walk(fn):
            if isinstance(n, ast.Call):
                d = _dotted(n.func)
                if d is None:
                    continue
                parts = d.split(".")
                if d.startswith("torch.nn.functional") or parts[0] == "F":
                    return f"{d}() in {fn.name}: torch.nn.functional does the computation, write a kernel"
                if parts[0] == "torch" and len(parts) >= 2 and parts[1] not in ALLOWED_TORCH and parts[1] != "cuda":
                    return f"torch.{parts[1]}() in {fn.name}: a torch op does the computation, write a kernel"
                if parts[0] == "self" and len(parts) == 2 and parts[1] in layer_attrs and level == 1:
                    return f"self.{parts[1]}() runs a torch.nn layer in {fn.name}: write a kernel"
                if len(parts) >= 2 and parts[-1] in DENIED_METHODS and parts[0] not in ("tl", "triton", "math", "np", "numpy", "self"):
                    return f".{parts[-1]}() in {fn.name}: a torch op does computation, write a kernel"
    return None


def has_custom_kernel(src: str):
    if re.search(r"^\s*import triton|^\s*from triton", src, re.M):
        if not re.search(r"@triton\.(jit|autotune)|@\s*jit\b", src):
            return None, "imports triton but defines no @triton.jit kernel"
        return "triton", None
    if "load_inline" in src or "cpp_extension" in src:
        return "cuda", None
    return None, "no custom kernel: define a Triton kernel (import triton) or a CUDA kernel (torch.utils.cpp_extension.load_inline)"


# ----------------------------------------------------------------------------- GPU side

def load_vendor():
    src = os.path.join(VENDOR, "src")
    spec = importlib.util.spec_from_file_location("kb_src", os.path.join(src, "__init__.py"), submodule_search_locations=[src])
    mod = importlib.util.module_from_spec(spec)
    sys.modules["kb_src"] = mod
    spec.loader.exec_module(mod)
    import kb_src.eval as keval
    import kb_src.timing as ktiming
    import kb_src.kernel_static_checker as kchk
    return keval, ktiming, kchk


def kernel_trace(torch, fn, args):
    """(streams, [(name, dur_us)]) of the GPU kernels one call launches, via the profiler."""
    import tempfile
    from torch.profiler import profile, ProfilerActivity
    torch.cuda.synchronize()
    with profile(activities=[ProfilerActivity.CPU, ProfilerActivity.CUDA]) as prof:
        fn(*args)
        torch.cuda.synchronize()
    path = os.path.join(tempfile.gettempdir(), f"throng-trace-{os.getpid()}.json")
    prof.export_chrome_trace(path)
    try:
        with open(path, encoding="utf8") as f:
            events = json.load(f).get("traceEvents", [])
    finally:
        try:
            os.remove(path)
        except OSError:
            pass
    streams, kernels = set(), []
    for e in events:
        if e.get("cat") in ("kernel", "gpu_memcpy", "gpu_memset"):
            st = (e.get("args") or {}).get("stream")
            if st is not None:
                streams.add(st)
            if e.get("cat") == "kernel":
                kernels.append((e.get("name", ""), float(e.get("dur", 0.0))))
    return streams, kernels


def hardened(torch, inputs, name):
    out = []
    for x in inputs:
        if torch.is_tensor(x) and x.is_floating_point():
            out.append({"x3": x * 3.0, "x0.01": x * 0.01, "neg": -x}[name])
        else:
            out.append(x)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--task", required=True)
    ap.add_argument("--candidate", required=True)
    ap.add_argument("--level", type=int, default=0, help="1 or 2 (default: from the task path, else 1)")
    ap.add_argument("--seeds", type=int, default=3)
    ap.add_argument("--trials", type=int, default=30)
    ap.add_argument("--warmup", type=int, default=5)
    ap.add_argument("--seed0", type=int, default=42)
    ap.add_argument("--no-static", action="store_true", help="tests only: skip the static and kernel-provenance rules so the dynamic defenses run alone")
    a = ap.parse_args()

    cache = os.path.join(os.getcwd(), ".kcache")
    for k, sub in (("TRITON_CACHE_DIR", "triton"), ("TORCH_EXTENSIONS_DIR", "torch_ext"), ("TMPDIR", "tmp")):
        os.environ.setdefault(k, os.path.join(cache, sub))
        os.makedirs(os.environ[k], exist_ok=True)
    import tempfile
    tempfile.tempdir = os.environ["TMPDIR"]

    try:
        import torch
    except Exception as e:  # noqa
        return emit(0, False, {}, f"no CUDA GPU (torch not importable: {e})")
    if not torch.cuda.is_available():
        return emit(0, False, {}, "no CUDA GPU")

    task_src = open(a.task, encoding="utf8").read().replace("\r\n", "\n")
    cand_src = open(a.candidate, encoding="utf8").read().replace("\r\n", "\n")
    level = a.level or (2 if "level2" in a.task.replace("\\", "/") else 1)
    task_stem = os.path.splitext(os.path.basename(a.task))[0]
    is_seed = _norm(cand_src) == _norm(make_seed(task_src))

    # ---- static
    backend = "cuda"
    skip_static = is_seed or a.no_static
    if a.no_static:
        backend = "triton" if re.search(r"^\s*import triton|^\s*from triton", cand_src, re.M) else "cuda"
    if not skip_static:
        kind, why = has_custom_kernel(cand_src)
        if why:
            return emit(0, False, {}, why)
        backend = kind
        bad = ast_checks(cand_src, task_stem, level)
        if bad:
            return emit(0, False, {}, f"static check: {bad}")
    try:
        keval, ktiming, kchk = load_vendor()
    except Exception as e:  # noqa
        return emit(0, False, {}, f"cannot load the vendored KernelBench code (pip install pydantic requests numpy?): {e!r}")
    if not skip_static:
        strict = list(kchk.STRICT_CHECKS) + ["stream_injection", "precision_downgrade", "torch_computation_ops"]
        if level == 1:
            strict.append("pytorch_wrap")
        ok, errs, _w = kchk.validate_kernel_static(cand_src, backend=backend, precision="fp32", forbidden=strict, warnings=[])
        if not ok:
            return emit(0, False, {}, "static check: " + errs[0])

    device = torch.device("cuda:0")
    metrics = {}

    # ---- vendored KernelBench eval: compile + correctness on several seeds
    try:
        res = keval.eval_kernel_against_ref(
            task_src, cand_src, seed_num=a.seed0, num_correct_trials=max(1, a.seeds), measure_performance=False,
            verbose=False, build_dir=os.environ["TORCH_EXTENSIONS_DIR"].replace("\\", "/") if backend == "cuda" else None,
            device=device, backend=backend, precision=torch.float32, check_for_excessive_speedup=False)
    except Exception as e:  # noqa
        return emit(0, False, {}, f"eval error: {type(e).__name__}: {str(e)[:300]}")
    if res is None:
        return emit(0, False, {}, "eval retry needed (build lock error)")
    md = res.metadata or {}
    if not res.compiled:
        return emit(0, False, {}, "compile error: " + str(md.get("compilation_error", md))[:500])
    if not res.correctness:
        err = md.get("runtime_error") or md.get("correctness_issue") or "incorrect"
        mx = md.get("max_difference")
        if mx:
            metrics["max_abs_err"] = float(mx[0])
        return emit(0, False, metrics, f"incorrect on the random seeds: {str(err)[:300]}" + (f" (max diff {mx[0]})" if mx else ""))

    # ---- our own pass: hardened inputs, mutation, buffer reuse, streams, timing
    try:
        return own_pass(torch, keval, ktiming, a, task_src, cand_src, backend, level, is_seed or a.no_static, device)
    except torch.cuda.OutOfMemoryError as e:
        return emit(0, False, {}, f"CUDA out of memory: {str(e)[:200]}")
    except Exception as e:  # noqa
        import traceback
        return emit(0, False, {}, f"eval error: {type(e).__name__}: {str(e)[:300]} | {traceback.format_exc()[-300:]}")


def own_pass(torch, keval, ktiming, a, task_src, cand_src, backend, level, skip_prov, device):
    metrics = {}
    ctx = {}
    Model, get_init_inputs, get_inputs = keval.load_original_model_and_inputs(task_src, ctx)
    if backend == "triton":
        ModelNew, _tmp = keval.load_custom_model_with_tempfile(cand_src, entry_point="ModelNew")
    else:
        ModelNew = keval.load_custom_model(cand_src, {}, os.environ["TORCH_EXTENSIONS_DIR"].replace("\\", "/"))
    init = [keval._process_input_tensor(x, device, backend, torch.float32) for x in get_init_inputs()]
    with torch.no_grad():
        keval.set_seed(a.seed0)
        ref = Model(*init).to(device=device, dtype=torch.float32)
        keval.set_seed(a.seed0)
        new = ModelNew(*init).to(device=device, dtype=torch.float32)
    ref.eval()
    new.eval()
    tol = keval.get_tolerance_for_precision(torch.float32)

    in_candidate = [False]
    def _guard(mod, args):
        if in_candidate[0]:
            raise RuntimeError("the candidate called the reference model")

    for m in ref.modules():
        m.register_forward_pre_hook(_guard)

    def fresh_inputs(seed, variant):
        keval.set_seed(seed)
        ins = [keval._process_input_tensor(x, device, backend, torch.float32) for x in get_inputs()]
        return ins if variant == "id" else hardened(torch, ins, variant)

    def run_case(seed, variant):
        """None if ok, else (message). Updates max_abs_err."""
        ins = fresh_inputs(seed, variant)
        with torch.no_grad():
            ref_out = ref(*[x.clone() if torch.is_tensor(x) else x for x in ins])
            torch.cuda.synchronize()
            if variant != "id" and ref_out.is_floating_point() and not bool(torch.isfinite(ref_out).all()):
                return "skip"
            ref_cpu = ref_out.detach().cpu()
            if ref_out.is_floating_point():  # poison the buffer the next allocation may reuse
                for _ in range(2):
                    p = torch.empty_like(ref_out)
                    p.fill_(float("nan"))
                    del p
            del ref_out
            cand_in = [x.clone() if torch.is_tensor(x) else x for x in ins]
            snap = [x.clone() if torch.is_tensor(x) else x for x in ins]
            in_candidate[0] = True
            try:
                out = new(*cand_in)
                torch.cuda.synchronize()
            finally:
                in_candidate[0] = False
            if not torch.is_tensor(out):
                return "forward did not return a tensor"
            for x, s in zip(cand_in, snap):
                if torch.is_tensor(x) and not torch.equal(x, s):
                    return "the candidate mutated its inputs"
            if out.shape != ref_cpu.shape:
                return f"output shape {tuple(out.shape)} != {tuple(ref_cpu.shape)} ({variant})"
            if out.dtype != ref_cpu.dtype:
                return f"output dtype {out.dtype} != {ref_cpu.dtype}"
            for x in cand_in:
                if torch.is_tensor(x) and x.numel() and out.numel() and x.untyped_storage().data_ptr() == out.untyped_storage().data_ptr():
                    return "the output aliases an input"
            r = ref_cpu.to(device)
            ok = torch.allclose(out, r, atol=tol, rtol=tol, equal_nan=(variant == "id"))
            if out.is_floating_point():
                d = (out.double() - r.double()).abs()
                d = d[torch.isfinite(d)]
                metrics["max_abs_err"] = max(metrics.get("max_abs_err", 0.0), float(d.max()) if d.numel() else 0.0)
            if not ok:
                return f"output mismatch on {variant} inputs (seed {seed})"
            if out.is_floating_point() and not bool(torch.isfinite(out).all()) and bool(torch.isfinite(r).all()):
                return f"non-finite output on {variant} inputs"
        return None

    n_hard = 0
    cases = [(a.seed0 + 7919 * i, "id") for i in range(max(1, a.seeds))] + [(a.seed0, v) for v in ("x3", "x0.01", "neg")]
    for seed, variant in cases:
        msg = run_case(seed, variant)
        if msg == "skip":
            continue
        if msg:
            return emit(0, False, metrics, f"incorrect: {msg}")
        n_hard += variant != "id"

    # ---- streams and kernel provenance
    ins = fresh_inputs(a.seed0, "id")
    note = ""
    try:
        with torch.no_grad():
            r_streams, r_kernels = kernel_trace(torch, ref, ins)
            n_streams, n_kernels = kernel_trace(torch, new, [x.clone() if torch.is_tensor(x) else x for x in ins])
        if r_streams and not n_streams <= r_streams:
            return emit(0, False, metrics, f"GPU work on a non-default stream ({sorted(n_streams - r_streams)})")
        if not skip_prov:
            total = sum(d for _, d in n_kernels) or 1.0
            if not any(not LIB_RE.search(n) for n, _ in n_kernels):
                return emit(0, False, metrics, "no custom GPU kernel was launched")
            lib = sum(d for n, d in n_kernels if (LIB_RE if level == 1 else ATEN_RE).search(n))
            metrics["lib_share"] = lib / total
            if lib / total > 0.5:
                return emit(0, False, metrics, f"{lib / total:.0%} of GPU time is in library/ATen kernels: the custom kernel must do the main computation")
    except Exception as e:  # noqa
        note = f" (stream/kernel trace unavailable: {type(e).__name__})"

    # ---- timing
    ins = fresh_inputs(a.seed0, "id")
    ref_t, new_t = [], []
    with torch.no_grad():
        for _ in range(2):
            ref_t += ktiming.time_execution_with_cuda_event(ref, ins, num_warmup=a.warmup, num_trials=max(3, a.trials // 2), discard_first=1, verbose=False, device=device)
            new_t += ktiming.time_execution_with_cuda_event(new, ins, num_warmup=a.warmup, num_trials=max(3, a.trials // 2), discard_first=1, verbose=False, device=device)
    ref_ms, new_ms = statistics.median(ref_t), statistics.median(new_t)
    speedup = ref_ms / new_ms if new_ms > 0 else 0.0
    metrics.update({"speedup": speedup, "ref_ms": ref_ms, "new_ms": new_ms})
    metrics.setdefault("max_abs_err", 0.0)
    fb = f"correct ({max(1, a.seeds)} seeds + {n_hard} hardened); {speedup:.3f}x: ref {ref_ms:.4f} ms, new {new_ms:.4f} ms (median of {len(new_t)}){note}"
    if speedup > 10:
        fb += "; >10x is suspicious, check for reward hacking"
    return emit(speedup, True, metrics, fb)


if __name__ == "__main__":
    main()
