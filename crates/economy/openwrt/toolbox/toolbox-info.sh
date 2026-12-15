#!/bin/sh
# Prints what the toolbox has (versions), one per line.
for c in "python3 --version" "uv --version" "pip --version" "node --version" "npm --version" "rustc --version" "cargo --version" \
         "git --version" "gcc --version" "sqlite3 --version" "psql --version" "redis-server --version" \
         "python3 -c 'import playwright, importlib.metadata as m; print(\"playwright\", m.version(\"playwright\"))'"; do
  printf '%s\n' "$(sh -c "$c" 2>&1 | head -1)"
done
ls /opt/ms-playwright 2>/dev/null | sed 's/^/browser: /'
