#!/usr/bin/env bash
# Print the size of a release executable and fail if it is larger than the
# limit (default: throng.exe 0.5.20, x86_64-pc-windows-msvc, 52,617,728 bytes).
#   bash scripts/size-guard.sh <exe> [max-bytes]
set -euo pipefail
exe="$1"
max="${2:-52617728}"
size=$(wc -c < "$exe" | tr -d ' ')
line="$(basename "$exe"): $size bytes (limit $max, 0.5.20 was 52617728)"
echo "$line"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then echo "- $line" >> "$GITHUB_STEP_SUMMARY"; fi
if [ "$size" -gt "$max" ]; then
  echo "::error::$(basename "$exe") is $size bytes, larger than the limit of $max bytes"
  exit 1
fi
