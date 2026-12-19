r"""Shared paths, task records, change detection and patch building for the SWE-bench runs.

Layout (nothing here is committed; results are copied into bench/results):
  %SWEB_WORK%\w\<instance>\base         pristine /testbed from the task image (no .git)
  %SWEB_WORK%\w\<instance>\task.json    instance record + the dev test script
  %SWEB_WORK%\w\<instance>\index.json   base file index: path -> [size, sha1]
  %SWEB_WORK%\w\<instance>\baseline.json  test statuses of the untouched repo
  %SWEB_WORK%\w\<instance>\a, b         working copies for arm A and arm B
SWEB_WORK defaults to sbw in your home folder (short, because Windows paths stop at 260 chars).
"""
from __future__ import annotations

import hashlib
import json
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

BENCH = Path(__file__).resolve().parent
LANE = BENCH.parent.parent
RESULTS = LANE / "bench" / "results"
WORK = Path(os.environ.get("SWEB_WORK", str(Path.home() / "sbw")))
DATASET = "SWE-bench/SWE-bench_Verified"
TASKS_FILE = BENCH / "tasks.txt"

# Never part of a change: VCS data, caches, throng's own config and state.
SKIP_DIRS = {".git", ".throng", "__pycache__", ".pytest_cache", ".claude", ".tox", ".mypy_cache", ".hypothesis"}
SKIP_FILES = {"throng.toml"}


def task_ids() -> list[str]:
    return [l.strip() for l in TASKS_FILE.read_text(encoding="utf-8").splitlines() if l.strip()]


def tdir(iid: str) -> Path:
    return WORK / "w" / iid


def load_task(iid: str) -> dict:
    return json.loads((tdir(iid) / "task.json").read_text(encoding="utf-8"))


def skipped(rel: str) -> bool:
    parts = rel.split("/")
    return any(p in SKIP_DIRS for p in parts) or rel in SKIP_FILES or rel.endswith((".pyc", ".pyo"))


def walk(root: Path):
    """Relative posix paths of regular files under root (symlinks and skipped paths left out)."""
    root = Path(root)
    for dirpath, dirnames, filenames in os.walk(root):
        rel_dir = os.path.relpath(dirpath, root).replace("\\", "/")
        rel_dir = "" if rel_dir == "." else rel_dir + "/"
        dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS and not os.path.islink(os.path.join(dirpath, d))]
        for f in filenames:
            rel = rel_dir + f
            p = os.path.join(dirpath, f)
            if skipped(rel) or os.path.islink(p):
                continue
            yield rel


def sha1(b: bytes) -> str:
    return hashlib.sha1(b).hexdigest()


def normalize(new: bytes, old: bytes | None) -> bytes:
    """Windows editors may write CRLF; the repos are LF. Keep CRLF only where the base file had it."""
    if b"\r\n" in new and (old is None or b"\r\n" not in old):
        return new.replace(b"\r\n", b"\n")
    return new


def load_index(iid: str) -> dict:
    return json.loads((tdir(iid) / "index.json").read_text(encoding="utf-8"))


def changes(work: Path, iid: str) -> tuple[dict[str, bytes], list[str]]:
    """Files that differ from the task's base (after line-ending normalization), and deleted files."""
    index = load_index(iid)
    base = tdir(iid) / "base"
    changed: dict[str, bytes] = {}
    seen = set()
    for rel in walk(work):
        seen.add(rel)
        data = (Path(work) / rel).read_bytes()
        rec = index.get(rel)
        if rec and len(data) == rec[0] and sha1(data) == rec[1]:
            continue
        old = (base / rel).read_bytes() if rec else None
        data = normalize(data, old)
        if rec and sha1(data) == rec[1]:
            continue
        changed[rel] = data
    deleted = sorted(r for r in index if r not in seen and not skipped(r))
    return changed, deleted


def _git(cwd: Path, *args: str, check: bool = True) -> subprocess.CompletedProcess:
    cmd = ["git", "-c", "core.autocrlf=false", "-c", "core.safecrlf=false", "-c", "core.quotepath=false",
           "-c", "user.name=bench", "-c", "user.email=bench@localhost", *args]
    return subprocess.run(cmd, cwd=cwd, capture_output=True, check=check)


def make_patch(iid: str, changed: dict[str, bytes], deleted: list[str]) -> str:
    """A git diff (a/ b/ paths relative to /testbed) that turns the base into the changed tree."""
    if not changed and not deleted:
        return ""
    index = load_index(iid)
    base = tdir(iid) / "base"
    (WORK / "tmp").mkdir(parents=True, exist_ok=True)
    tmp = Path(tempfile.mkdtemp(dir=WORK / "tmp", prefix="p"))
    try:
        _git(tmp, "init", "-q")
        for rel in list(changed) + deleted:
            if rel in index:
                dest = tmp / rel
                dest.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(base / rel, dest)
        _git(tmp, "add", "-A")
        _git(tmp, "commit", "-q", "--allow-empty", "-m", "base")
        for rel, data in changed.items():
            dest = tmp / rel
            dest.parent.mkdir(parents=True, exist_ok=True)
            dest.write_bytes(data)
        for rel in deleted:
            (tmp / rel).unlink(missing_ok=True)
        _git(tmp, "add", "-A")
        out = _git(tmp, "diff", "--cached", "--binary").stdout
        return out.decode("utf-8", errors="replace")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def patch_from_dir(work: Path, iid: str) -> tuple[str, list[str]]:
    changed, deleted = changes(work, iid)
    return make_patch(iid, changed, deleted), sorted(list(changed) + deleted)


def copy_base(iid: str, dest: Path) -> None:
    """Fresh working copy of the task's base tree."""
    if dest.exists():
        shutil.rmtree(dest)
    shutil.copytree(tdir(iid) / "base", dest)


def free_ram_gb() -> float:
    try:
        out = subprocess.run(["powershell", "-NoProfile", "-Command",
                              "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory/1MB"],
                             capture_output=True, text=True, timeout=60).stdout.strip()
        return float(out.replace(",", "."))
    except Exception:
        return -1.0
