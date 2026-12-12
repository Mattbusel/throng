#!/usr/bin/env bash
# GPU kernel benchmark: single-turn vs `throng evolve` on the same GPU and model.
# usage: bench/evolve/kernels/run.sh --models <a,b> [--split dev|test] [--max-samples 32] [--tasks f1,f2] [--arms single,evolve]
# env: THRONG (binary), THRONG_KERNEL_PY (python with torch+triton, default python), THRONG_LLM_CMD (optional model command)
# Writes bench/evolve/results/kernels-<date>.json and .md. Defaults to the dev split; run --split test once, at the end.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
export THRONG_KERNEL_PY=${THRONG_KERNEL_PY:-python}
exec $THRONG_KERNEL_PY "$here/run_kernels.py" "$@"
