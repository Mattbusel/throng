"""Converger world hook: lands the upstream change after N experiments (once)."""
import os, shutil, sys
from pathlib import Path
overlay, after, marker = Path(sys.argv[1]), int(sys.argv[2]), Path(sys.argv[3])
n = int(os.environ.get("CONVERGE_EXPERIMENTS", "0"))
if n >= after and not marker.exists():
    shutil.copytree(overlay, Path.cwd(), dirs_exist_ok=True)
    marker.write_text(str(n))
    print(f"upstream changed after {n} experiments")
