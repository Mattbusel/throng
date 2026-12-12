#!/usr/bin/env bash
# Run `throng evolve` on AlphaEvolve problems and write ../results/<problem>-<date>.json with ../collect.py.
# usage: run_all.sh <problems> <models a,b> <max-samples> [seed]
#   <problems>  names separated by commas or spaces (quoted), or dev | test | all
#               (dev/test/all take only the problems whose index.json status is ok)
#   e.g. run_all.sh packing_circles_26,block_stacking anthropic/claude-sonnet-4-5 100 1
# Keep tuning on dev; test problems are held out.
# env: THRONG=path to the throng binary (default: throng), PYTHON (default: python)
set -euo pipefail
if [ $# -lt 3 ]; then echo "usage: $0 <problems> <models> <max-samples> [seed]" >&2; exit 2; fi
list=$1; models=$2; samples=$3; seed=${4:-1}
here=$(cd "$(dirname "$0")" && pwd)
THRONG=${THRONG:-throng}; PYTHON=${PYTHON:-python}

# One "name direction eval-timeout" line per selected problem.
selected=$("$PYTHON" - "$here/index.json" "$list" <<'EOF'
import json, sys
problems = {p["name"]: p for p in json.load(open(sys.argv[1], encoding="utf-8"))["problems"]}
want = sys.argv[2].replace(",", " ").split()
if want in (["dev"], ["test"], ["all"]):
    want = [n for n, p in problems.items() if p["status"] == "ok" and want[0] in ("all", p["split"])]
for n in want:
    p = problems.get(n)
    if p is None or p["notebook"] is None:
        sys.exit("no such problem folder: " + n)
    sys.stdout.write("%s %s %d\n" % (n, p["direction"], p["eval_timeout"]))
EOF
)

sha=$(git -C "$here" rev-parse --short HEAD 2>/dev/null || echo unknown)
version=$("$THRONG" --version 2>/dev/null | awk '{print $NF}' || echo unknown)
results="$here/../results"
mkdir -p "$results"
failed=0
while read -r problem direction eval_timeout; do
  problem=${problem%$'\r'}; eval_timeout=${eval_timeout%$'\r'}
  date=$(date +%Y%m%d-%H%M%S)
  run="ae-$problem-$date"
  work=$(mktemp -d)
  cp "$here/$problem/evaluator.py" "$here/$problem/seed.py" "$here/$problem/problem.md" "$work/"
  start=$(date +%s)
  if "$THRONG" evolve --repo "$work" --evaluator "$PYTHON evaluator.py" --seed seed.py --direction "$direction" \
      --eval-timeout "$eval_timeout" --problem "$work/problem.md" --models "$models" --max-samples "$samples" \
      --rng-seed "$seed" --name "$run" --json < /dev/null > "$work/summary.json"; then
    "$PYTHON" "$here/../collect.py" --summary "$work/summary.json" --run-dir "$work/.throng/evolve/$run" \
      --problem "$problem" --models "$models" --max-samples "$samples" --seed "$seed" \
      --wall-secs "$(($(date +%s) - start))" --version "$version" --git-sha "$sha" --out "$results/$run.json"
  else
    echo "throng evolve failed on $problem (workspace kept: $work)" >&2
    failed=1
  fi
done <<< "$selected"
exit $failed
