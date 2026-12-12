# GPU kernel benchmark: single-turn vs `throng evolve` on the same GPU and model.
# usage: bench\evolve\kernels\run.ps1 --models <a,b> [--split dev|test] [--max-samples 32] [--tasks f1,f2] [--arms single,evolve]
# env: THRONG (binary), THRONG_KERNEL_PY (python with torch+triton, default python), THRONG_LLM_CMD (optional model command)
# Writes bench\evolve\results\kernels-<date>.json and .md. Defaults to the dev split; run --split test once, at the end.
$ErrorActionPreference = "Stop"
if (-not $env:THRONG_KERNEL_PY) { $env:THRONG_KERNEL_PY = "python" }
& $env:THRONG_KERNEL_PY "$PSScriptRoot\run_kernels.py" @args
exit $LASTEXITCODE
