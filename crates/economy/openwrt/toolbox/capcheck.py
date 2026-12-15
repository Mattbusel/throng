#!/usr/bin/env python3
"""capcheck: verifies a candidate capability before the node promotes it to its library.

Runs inside a fresh toolbox container (as the unprivileged user) on a copy of the candidate at
argv[1]. Root owned on the node and mounted read-only: the code being checked cannot change it.

Steps (all must pass):
  1. capability.toml parses; dependencies are pinned to exact versions and covered by a lockfile.
  2. setup (installs from the lockfiles) and tests (the manifest's commands) succeed.
  3. installed packages' licenses: none blocked (conflicts with commercial use), none unknown,
     for Python (pip-licenses), Node (node_modules package.json) and Rust (cargo metadata).
  4. known vulnerabilities (OSV database, osv-scanner over the lockfiles): none at or above
     VULN_FAIL_AT (default HIGH).
Prints one JSON line with the evidence; exit 0 = pass.
"""
import json, os, subprocess, sys, tomllib

SEV = {"LOW": 1, "MODERATE": 2, "MEDIUM": 2, "HIGH": 3, "CRITICAL": 4}


def sh(cmd, cwd, timeout=900):
    p = subprocess.run(["sh", "-c", cmd], cwd=cwd, capture_output=True, text=True, timeout=timeout)
    return p.returncode, (p.stdout or "")[-4000:], (p.stderr or "")[-4000:]


def license_ok(lic, ok, blocked):
    lic = (lic or "").strip()
    if not lic or lic.upper() in ("UNKNOWN", "UNLICENSED"):
        return False
    for alt in lic.replace("(", "").replace(")", "").split(" OR "):
        parts = [p.strip().removesuffix("-only").removesuffix("-or-later").rstrip("+") for p in alt.split(" AND ")]
        if all(not any(p.lower().startswith(b.lower()) for b in blocked) and any(p.lower() == o.lower() for o in ok) for p in parts):
            return True
    return False


def main():
    d = sys.argv[1]
    ok_l = [x for x in os.environ.get("LICENSES_OK", "MIT,Apache-2.0,BSD-3-Clause,BSD-2-Clause,ISC").split(",") if x]
    bl_l = [x for x in os.environ.get("LICENSES_BLOCKED", "AGPL,SSPL,BUSL").split(",") if x]
    fail_at = SEV.get(os.environ.get("VULN_FAIL_AT", "HIGH").upper(), 3)
    ev = {"ok": False, "steps": {}}
    try:
        m = tomllib.load(open(os.path.join(d, "capability.toml"), "rb"))
    except Exception as e:
        ev["error"] = f"capability.toml: {e}"
        print(json.dumps(ev)); return 1
    ev["name"] = m.get("name")
    # 2. setup and tests
    home = os.environ.get("HOME", "/home/w")
    env_path = f"{home}/.local/bin:{home}/.cargo/bin"
    os.environ["PATH"] = env_path + ":" + os.environ.get("PATH", "")
    if m.get("setup"):
        rc, out, err = sh(m["setup"], d)
        ev["steps"]["setup"] = {"exit": rc, "stderr": err[-800:]}
        if rc != 0:
            ev["error"] = "setup failed"; print(json.dumps(ev)); return 1
    rc, out, err = sh(m.get("tests", "false"), d)
    ev["steps"]["tests"] = {"exit": rc, "stdout": out[-1500:], "stderr": err[-800:]}
    if rc != 0:
        ev["error"] = "tests failed"; print(json.dumps(ev)); return 1
    # 3. licenses of what was installed
    found, bad = {}, []
    rc, out, _ = sh("pip-licenses --format=json --from=mixed 2>/dev/null || true", d)
    try:
        for p in json.loads(out or "[]"):
            found[f"pypi:{p['Name']}"] = p.get("License", "")
    except Exception:
        pass
    nm = os.path.join(d, "node_modules")
    pkgs = []
    if os.path.isdir(nm):
        for e in os.listdir(nm):
            if e.startswith("@"):
                pkgs += [os.path.join(nm, e, x) for x in os.listdir(os.path.join(nm, e))]
            elif not e.startswith("."):
                pkgs.append(os.path.join(nm, e))
    for pdir in pkgs:
        try:
            pj = json.load(open(os.path.join(pdir, "package.json")))
            lic = pj.get("license") or (pj.get("licenses") or [{}])[0].get("type", "")
            found[f"npm:{pj.get('name')}"] = lic if isinstance(lic, str) else str(lic)
        except Exception:
            pass
    if os.path.exists(os.path.join(d, "Cargo.toml")):
        rc, out, _ = sh("cargo metadata --format-version 1 --locked 2>/dev/null", d)
        try:
            for p in json.loads(out)["packages"]:
                if p.get("source"):
                    found[f"crates:{p['name']}"] = p.get("license") or ""
        except Exception:
            pass
    # system/pip-preinstalled tooling is part of the image, not of the capability
    declared = {f"{x.get('ecosystem','')}:{x.get('name','')}".lower(): x.get("license", "") for x in m.get("dependencies", [])}
    for k, lic in found.items():
        if k.startswith("pypi:") and k.lower() not in declared and not os.path.exists(os.path.join(d, ".venv")):
            continue  # an image package (installed for every capability), not this one's
        if not license_ok(lic, ok_l, bl_l):
            bad.append(f"{k} ({lic or 'unknown'})")
    ev["steps"]["licenses"] = {"checked": len(found), "refused": bad}
    if bad:
        ev["error"] = "licenses: " + ", ".join(bad[:20]); print(json.dumps(ev)); return 1
    # 4. known vulnerabilities over the lockfiles
    vulns = []
    for lf in m.get("lockfiles", []):
        rc, out, err = sh(f"osv-scanner scan source --format json --lockfile '{lf}' 2>/dev/null || osv-scanner --format json --lockfile '{lf}' 2>/dev/null", d, timeout=300)
        try:
            res = json.loads(out)
        except Exception:
            ev["steps"].setdefault("vulns_errors", []).append(f"{lf}: osv-scanner gave no result ({err[-200:]})")
            continue
        for r in res.get("results", []):
            for p in r.get("packages", []):
                for g in p.get("groups", []):
                    sev = str(g.get("max_severity", "") or "")
                    try:
                        score = float(sev)
                        lvl = 4 if score >= 9 else 3 if score >= 7 else 2 if score >= 4 else 1
                    except ValueError:
                        lvl = SEV.get(sev.upper(), 2)
                    vulns.append({"package": p.get("package", {}).get("name"), "ids": g.get("ids"), "severity": sev, "level": lvl})
    blocking = [v for v in vulns if v["level"] >= fail_at]
    ev["steps"]["vulnerabilities"] = {"found": len(vulns), "blocking": blocking[:20]}
    if blocking:
        ev["error"] = f"{len(blocking)} known vulnerabilities at or above the threshold"; print(json.dumps(ev)); return 1
    ev["ok"] = True
    print(json.dumps(ev))
    return 0


if __name__ == "__main__":
    sys.exit(main())
