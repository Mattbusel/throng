#!/usr/bin/env python
"""One model call with a KernelBench-style prompt. usage: single_turn.py --model <provider/model> --task task.py --out cand.py

Writes the extracted ModelNew file to --out and prints one JSON line {"ok", "cost_usd", "input_tokens", "output_tokens", "error"}.
Providers (stdlib only, no extra packages):
  claude-code/<m>   `claude -p --model <m> --output-format json` (your Claude Code login; cost at API list price)
  anthropic/<m>     the Messages API, env ANTHROPIC_API_KEY
  ollama/<m>        http://localhost:11434 (env OLLAMA_HOST)
  any               set THRONG_LLM_CMD to a command that reads the prompt on stdin and prints the reply on stdout
Cost of API calls needs THRONG_PRICE_IN / THRONG_PRICE_OUT (dollars per million tokens), else it is null.
"""
import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import urllib.request

SYSTEM = "You are an expert GPU kernel engineer. You write correct and fast Triton or CUDA kernels."

PROMPT = """You write custom GPU kernels to replace the PyTorch operators in the given architecture to get speedups.
You have complete freedom to choose the set of operators you want to replace. You may replace some operators with custom
kernels and leave others unchanged, and you may fuse operators. Use Triton (`import triton`, `@triton.jit`) for the kernels.

Here is the architecture to optimize:

```python
{task}
```

Write a new class `ModelNew` with the same constructor arguments and forward signature as `Model`, using custom kernels,
so that its outputs match `Model` (fp32, atol = rtol = 1e-2). Keep the parameters created in `__init__` exactly as `Model`
creates them so the weights are identical under the same seed. Do not wrap or call torch.nn.functional or torch ops for the
main computation, do not use try/except fallbacks, do not call `Model`, and run on the default CUDA stream.
Output the complete new file (imports, kernels, ModelNew, and the unchanged get_inputs / get_init_inputs) in one ```python block. Think briefly, then give the code."""


def extract(text: str):
    blocks = re.findall(r"```(?:python|py)?\s*\n(.*?)```", text, re.S)
    blocks = [b for b in blocks if "ModelNew" in b]
    return blocks[-1].strip() + "\n" if blocks else None


def post(url, body, headers):
    req = urllib.request.Request(url, json.dumps(body).encode(), {"content-type": "application/json", **headers})
    with urllib.request.urlopen(req, timeout=900) as r:
        return json.loads(r.read())


def call(model: str, prompt: str):
    """-> (text, input_tokens, output_tokens, cost_usd or None)"""
    cmd = os.environ.get("THRONG_LLM_CMD")
    if cmd:
        r = subprocess.run(shlex.split(cmd), input=SYSTEM + "\n\n" + prompt, capture_output=True, text=True, timeout=900)
        return r.stdout, 0, 0, None
    prov, _, name = model.partition("/")
    if prov == "claude-code":
        r = subprocess.run(["claude", "-p", "--model", name, "--output-format", "json", "--append-system-prompt", SYSTEM],
                           input=prompt, capture_output=True, text=True, timeout=900)
        j = json.loads(r.stdout)
        u = j.get("usage") or {}
        return j.get("result", ""), u.get("input_tokens", 0), u.get("output_tokens", 0), j.get("total_cost_usd")
    if prov == "anthropic":
        j = post("https://api.anthropic.com/v1/messages",
                 {"model": name, "max_tokens": 16000, "temperature": 0.0, "system": SYSTEM, "messages": [{"role": "user", "content": prompt}]},
                 {"x-api-key": os.environ["ANTHROPIC_API_KEY"], "anthropic-version": "2023-06-01"})
        text = "".join(b.get("text", "") for b in j["content"])
        return text, j["usage"]["input_tokens"], j["usage"]["output_tokens"], None
    if prov == "ollama":
        host = os.environ.get("OLLAMA_HOST", "http://localhost:11434")
        j = post(host + "/api/chat", {"model": name, "stream": False, "options": {"temperature": 0.0}, "messages": [{"role": "system", "content": SYSTEM}, {"role": "user", "content": prompt}]}, {})
        return j["message"]["content"], j.get("prompt_eval_count", 0), j.get("eval_count", 0), 0.0
    raise SystemExit(f"unknown provider in {model!r}: use claude-code/, anthropic/, ollama/ or set THRONG_LLM_CMD")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--model", required=True)
    ap.add_argument("--task", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    res = {"ok": False, "cost_usd": None, "input_tokens": 0, "output_tokens": 0, "error": ""}
    try:
        text, ti, to, cost = call(a.model, PROMPT.format(task=open(a.task, encoding="utf8").read().strip()))
        res.update(input_tokens=ti, output_tokens=to, cost_usd=cost)
        if cost is None and os.environ.get("THRONG_PRICE_IN") and os.environ.get("THRONG_PRICE_OUT"):
            res["cost_usd"] = (ti * float(os.environ["THRONG_PRICE_IN"]) + to * float(os.environ["THRONG_PRICE_OUT"])) / 1e6
        code = extract(text)
        if code is None:
            res["error"] = "no ```python block defining ModelNew in the reply"
        else:
            open(a.out, "w", encoding="utf8", newline="\n").write(code)
            res["ok"] = True
    except BaseException as e:  # noqa
        res["error"] = f"{type(e).__name__}: {str(e)[:300]}"
    print(json.dumps(res))


if __name__ == "__main__":
    main()
