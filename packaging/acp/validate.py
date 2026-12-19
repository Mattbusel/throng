#!/usr/bin/env python3
"""Validate packaging/acp/throng (agent.json + icon.svg) with the ACP registry's
own validator, pinned to one commit of github.com/agentclientprotocol/registry.

    python3 packaging/acp/validate.py                 # schema, ids, versions, icon (offline URLs skipped)
    python3 packaging/acp/validate.py --release       # also: every archive URL and the license URL return 200,
                                                      # agent.json's version matches Cargo.toml, and each
                                                      # archive matches its published .sha256 file
    python3 packaging/acp/validate.py --release --write-sha256   # put those sha256 values into agent.json
    python3 packaging/acp/validate.py --auth-check target/debug/throng   # the registry's initialize/auth check

Needs Python 3.10+ and `jsonschema` (pip install jsonschema). The registry
checkout is downloaded from codeload.github.com (no API token), or taken from
--registry-dir.
"""

import argparse
import hashlib
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.request
from pathlib import Path

# github.com/agentclientprotocol/registry main on 2026-12-18. Bump deliberately.
PINNED_COMMIT = "5318a55160e81ae247503a6057b27d706f68de5d"
HERE = Path(__file__).resolve().parent
ENTRY = HERE / "throng"
REPO_ROOT = HERE.parent.parent


def fetch_registry(dest: Path) -> Path:
    url = f"https://codeload.github.com/agentclientprotocol/registry/tar.gz/{PINNED_COMMIT}"
    req = urllib.request.Request(url, headers={"User-Agent": "throng-acp-validate"})
    with urllib.request.urlopen(req, timeout=120) as r:
        data = r.read()
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as t:
        if sys.version_info >= (3, 12):
            t.extractall(dest, filter="data")
        else:
            for m in t.getmembers():
                p = (dest / m.name).resolve()
                if not str(p).startswith(str(dest.resolve())) or m.issym() or m.islnk():
                    raise SystemExit(f"unsafe path in registry archive: {m.name}")
            t.extractall(dest)
    roots = [p for p in dest.iterdir() if p.is_dir()]
    if len(roots) != 1 or not (roots[0] / "agent.schema.json").is_file():
        raise SystemExit("the registry archive does not look like agentclientprotocol/registry")
    return roots[0]


def workspace_version() -> str:
    text = (REPO_ROOT / "Cargo.toml").read_text(encoding="utf-8")
    m = re.search(r'\[workspace\.package\][^\[]*?\nversion\s*=\s*"([^"]+)"', text, re.S)
    return m.group(1) if m else ""


def get(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": "throng-acp-validate"})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()


def check_release(agent: dict, write: bool) -> list[str]:
    """Each archive hashes to its published .sha256, which matches agent.json (or is written into it)."""
    errors = []
    archive_digests: dict[str, str] = {}
    want = agent["version"]
    have = workspace_version()
    if have != want:
        errors.append(f"agent.json version {want} != workspace version {have} (Cargo.toml)")
    for platform, t in agent["distribution"]["binary"].items():
        try:
            line = get(t["archive"] + ".sha256").decode().split()
            digest = line[0].lower() if line else ""
        except Exception as e:  # noqa: BLE001
            errors.append(f"{platform}: cannot fetch {t['archive']}.sha256: {e}")
            continue
        if not re.fullmatch(r"[0-9a-f]{64}", digest):
            errors.append(f"{platform}: {t['archive']}.sha256 holds no sha256")
            continue
        # The archive itself must hash to the published value (what the registry pins).
        if t["archive"] not in archive_digests:
            try:
                archive_digests[t["archive"]] = hashlib.sha256(get(t["archive"])).hexdigest()
            except Exception as e:  # noqa: BLE001
                errors.append(f"{platform}: cannot fetch {t['archive']}: {e}")
                continue
        if archive_digests[t["archive"]] != digest:
            errors.append(f"{platform}: {t['archive']} hashes to {archive_digests[t['archive']]}, not the published {digest}")
            continue
        if write:
            t["sha256"] = digest
        elif t.get("sha256") and t["sha256"].lower() != digest:
            errors.append(f"{platform}: sha256 {t['sha256']} != published {digest}")
        elif not t.get("sha256"):
            print(f"note: {platform} has no sha256 yet (published: {digest}); run with --write-sha256")
    return errors


def initialize_windows(cmd: list[str], cwd: Path, env: dict) -> dict:
    """The registry client waits on pipes with select(), which Windows lacks:
    send the same initialize request and read the reply with a thread."""
    import threading  # noqa: PLC0415

    full = {k: v for k, v in os.environ.items() if k.upper() in {"PATH", "PATHEXT", "SYSTEMROOT", "COMSPEC", "TEMP", "TMP", "WINDIR"}}
    full.update(env)
    p = subprocess.Popen(cmd, cwd=cwd, env=full, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    req = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": 1, "clientInfo": {"name": "ACP Registry Validator", "version": "1.0.0"}, "clientCapabilities": {"terminal": True, "fs": {"readTextFile": True, "writeTextFile": True}}}}
    p.stdin.write(json.dumps(req) + "\n")
    p.stdin.flush()
    out: list[str] = []
    t = threading.Thread(target=lambda: out.append(p.stdout.readline()), daemon=True)
    t.start()
    t.join(60)
    p.kill()
    p.wait()
    return json.loads(out[0]) if out and out[0].strip() else {}


def auth_check(registry: Path, exe: str) -> list[str]:
    sys.path.insert(0, str(registry / ".github" / "workflows"))
    from client import parse_auth_methods, run_auth_check, validate_auth_methods  # noqa: PLC0415  (the registry's own client)

    with tempfile.TemporaryDirectory(prefix="throng-acp-auth-") as home:
        env = {"THRONG_HOME": os.path.join(home, "throng"), "THRONG_CONFIG": os.path.join(home, "config.toml")}
        Path(env["THRONG_CONFIG"]).write_text("")
        cmd = [str(Path(exe).resolve()), "acp"]
        if os.name == "nt":
            reply = initialize_windows(cmd, Path(home), {**env, "USERPROFILE": home, "HOME": home})
            methods = parse_auth_methods(reply.get("result", {}).get("authMethods", []))
            ok, message = validate_auth_methods(methods)
            if not ok:
                return [f"auth check failed: {message} (reply: {reply})"]
        else:
            r = run_auth_check(cmd, Path(home), env, 60.0, home_dir=Path(home) / "home")
            if not r.success:
                return [f"auth check failed: {r.error} (stderr: {r.stderr_tail})"]
            methods = r.auth_methods
    print("auth check: " + ", ".join(f"{m.id}({m.type})" for m in methods))
    return []


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--release", action="store_true", help="the v<version> release exists: check URLs, version and checksums")
    ap.add_argument("--write-sha256", action="store_true", help="with --release: write the published checksums into agent.json")
    ap.add_argument("--auth-check", metavar="THRONG_EXE", help="run the registry's initialize/auth check against this binary")
    ap.add_argument("--registry-dir", metavar="DIR", help=f"an existing registry checkout at {PINNED_COMMIT[:12]} instead of downloading it")
    a = ap.parse_args()

    try:
        import jsonschema  # noqa: F401, PLC0415
    except ImportError:
        print("error: jsonschema is required (pip install jsonschema); without it the registry skips schema validation")
        return 2

    agent = json.loads((ENTRY / "agent.json").read_text(encoding="utf-8"))
    errors: list[str] = []
    with tempfile.TemporaryDirectory(prefix="throng-acp-registry-") as tmp:
        registry = Path(a.registry_dir).resolve() if a.registry_dir else fetch_registry(Path(tmp))
        # The registry's validator walks its own root: put our entry there as <id>/.
        work = Path(tmp) / "work"
        shutil.copytree(registry, work, dirs_exist_ok=True)
        target = work / agent["id"]
        if target.exists():
            shutil.rmtree(target)
        shutil.copytree(ENTRY, target)
        env = dict(os.environ)
        if not a.release:
            env["SKIP_URL_VALIDATION"] = "1"
        print(f"registry validator at {PINNED_COMMIT[:12]}" + ("" if a.release else " (URL checks skipped; --release checks them)"))
        r = subprocess.run([sys.executable, str(work / ".github" / "workflows" / "build_registry.py"), "--agents", agent["id"]], cwd=work, env=env, text=True, capture_output=True)
        out = (r.stdout + r.stderr).strip()
        print(out)
        if r.returncode != 0 or "Error:" in out:
            errors.append(f"the registry validator rejected {agent['id']} (exit {r.returncode})")
        if a.release:
            errors += check_release(agent, a.write_sha256)
            if a.write_sha256 and not errors:
                (ENTRY / "agent.json").write_text(json.dumps(agent, indent=2) + "\n", encoding="utf-8", newline="\n")
                print("wrote sha256 values into packaging/acp/throng/agent.json")
        if a.auth_check:
            errors += auth_check(work, a.auth_check)
    for e in errors:
        print(f"error: {e}")
    if not errors:
        print(f"ok: {agent['id']} {agent['version']} passes the ACP registry checks")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
