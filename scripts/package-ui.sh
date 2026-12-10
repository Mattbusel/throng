#!/bin/sh
# Copy the built web UI into the throng crate (crates/app/ui-dist), so a
# packaged or published crate carries it. Run after `cd ui && npm run build`,
# before `cargo package` or `cargo publish`.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/ui/dist"
dst="$root/crates/app/ui-dist"
if [ ! -f "$src/index.html" ]; then
  echo "ui/dist is not built: cd ui && npm ci && npm run build" >&2
  exit 1
fi
if grep -q "The throng UI is not built" "$src/index.html"; then
  echo "ui/dist holds the placeholder page, not the built UI: cd ui && npm ci && npm run build" >&2
  exit 1
fi
rm -rf "$dst"
cp -R "$src" "$dst"
echo "copied ui/dist to crates/app/ui-dist ($(find "$dst" -type f | wc -l | tr -d ' ') files)"
