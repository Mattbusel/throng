#!/usr/bin/env bash
# Run `throng evolve` on one benchmark problem and write results/<problem>-<date>.json.
# usage: bench/evolve/run.sh <problem> <n> <models a,b> <max-samples> <seed>
#   e.g. bench/evolve/run.sh circle_packing 26 anthropic/claude-sonnet-4-5 100 1
# env: THRONG=path to the throng binary (default: throng), PYTHON (default: python)
set -euo pipefail
if [ $# -lt 5 ]; then echo "usage: $0 <problem> <n> <models> <max-samples> <seed>" >&2; exit 2; fi
problem=$1; n=$2; models=$3; samples=$4; seed=$5
here=$(cd "$(dirname "$0")" && pwd)
THRONG=${THRONG:-throng}; PYTHON=${PYTHON:-python}
src="$here/$problem"
[ -d "$src" ] || { echo "no such problem: $src" >&2; exit 2; }
date=$(date +%Y%m%d-%H%M%S)
work=$(mktemp -d)
cp "$src"/*.py "$src/problem.md" "$work/"
sha=$(git -C "$here" rev-parse --short HEAD 2>/dev/null || echo unknown)
version=$("$THRONG" --version 2>/dev/null | awk '{print $NF}' || echo unknown)
start=$(date +%s.%N)
"$THRONG" evolve --repo "$work" --evaluator "$PYTHON evaluator.py --n $n" --seed program.py \
  --problem "$work/problem.md" --models "$models" --max-samples "$samples" --rng-seed "$seed" \
  --name "$problem-$n-$date" --json > "$work/summary.json"
end=$(date +%s.%N)
wall=$(awk "BEGIN{print $end-$start}")
mkdir -p "$here/results"
"$PYTHON" "$here/collect.py" --summary "$work/summary.json" --run-dir "$work/.throng/evolve/$problem-$n-$date" \
  --problem "$problem-$n" --models "$models" --max-samples "$samples" --seed "$seed" --wall-secs "$wall" \
  --version "$version" --git-sha "$sha" --out "$here/results/$problem-$n-$date.json"
