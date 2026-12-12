#!/usr/bin/env bash
# Runs one arm of combo-egraph-qd-archive over the given tasks with `throng eval`
# and writes a results file (docs/decide.md format) with arm = $THRONG_INT_ARM.
#   THRONG_INT_ARM    with | without   (with = fsamp-eg:K, without = fsamp:K)
#   THRONG_INT_TASKS  comma-separated task ids of the suite
#   THRONG_INT_OUT    results file to write
# Optional: THRONG_INT_K (model calls per task, default 6, the same for both arms),
#   THRONG_INT_MODELS (default claude-code/haiku).
set -euo pipefail
: "${THRONG_INT_ARM:?}" "${THRONG_INT_TASKS:?}" "${THRONG_INT_OUT:?}"
K="${THRONG_INT_K:-6}"
MODELS="${THRONG_INT_MODELS:-claude-code/haiku}"
case "$THRONG_INT_ARM" in
  with) SPEC="fsamp-eg:$K" ;;
  without) SPEC="fsamp:$K" ;;
  *) echo "THRONG_INT_ARM must be with or without" >&2; exit 2 ;;
esac
HERE="$(cd "$(dirname "$0")" && pwd)"
RUN="${THRONG_INT_OUT}.run"
rm -rf "$RUN"
mkdir -p "$(dirname "$THRONG_INT_OUT")"
throng eval run --suite "$HERE/suite" --arm "$SPEC" --models "$MODELS" \
  --tasks "$THRONG_INT_TASKS" --budget-calls "$K" --seed 0 --out "$RUN" --root "$RUN" >&2
PY="${THRONG_PYTHON:-python}"
command -v "$PY" >/dev/null 2>&1 || PY=python3
"$PY" -I - "$RUN/results.jsonl" "$THRONG_INT_OUT" "$THRONG_INT_ARM" <<'PYEOF'
import json, sys
src, dst, arm = sys.argv[1:4]
with open(src, encoding="utf-8") as f, open(dst, "w", encoding="utf-8", newline="\n") as o:
    for line in f:
        if line.strip():
            r = json.loads(line)
            r["arm"] = arm
            o.write(json.dumps(r) + "\n")
PYEOF
