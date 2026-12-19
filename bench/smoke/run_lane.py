"""Run `throng -p` on the lane fixtures and score each run.

One run = one fixture repo, copied to a temp folder and committed to a fresh
git repo, then `throng -p "make the failing test pass" --json [--model M]`
with an isolated THRONG_HOME and an empty THRONG_CONFIG. Afterwards the
script runs the fixture's tests itself (and, with --hidden, the fixture's
hidden test file, which the agent never sees) and writes one JSON line per run.

    python bench/smoke/run_lane.py --exe <throng> --group lane-pilot --model claude-code/haiku \\
        --label b-haiku --out bench/results/lane-pilot-0.6.jsonl [--hidden] [--ladder] [--only p1-wordcount]

--model default runs without --model (throng picks the model, as a new user
gets it). --ladder runs claude-code/haiku first and, only when that run does
not exit 0, claude-code/sonnet on the same working tree (an outside emulation
of a haiku-then-sonnet ladder; both stages are recorded and summed).

The environment is cleaned so throng sees what a new user's shell would:
no *_API_KEY, no parent Claude Code session variables, no Ollama.
"""

import argparse, json, os, re, shutil, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
PROMPT = "make the failing test pass"
MARKUP = re.compile(r"<tool[\s>_]|</tool>|<invoke[\s>]|</invoke>|<function_calls>|<function=|<parameter[\s=]")
DROP_ENV = ("CLAUDECODE", "CLAUDE_PID", "CLAUDE_EFFORT", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_PROFILE", "THRONG_TEST_SCRIPT", "THRONG_CONFIG", "THRONG_HOME")


def clean_env(home):
    env = {k: v for k, v in os.environ.items() if not (k.endswith("_API_KEY") or k.startswith("CLAUDE_CODE_") or k in DROP_ENV)}
    env["THRONG_HOME"] = os.path.join(home, "data")
    env["THRONG_CONFIG"] = os.path.join(home, "config.toml")
    env["OLLAMA_HOST"] = "127.0.0.1:9"
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    return env


def git(repo, *args):
    env = dict(os.environ, GIT_AUTHOR_NAME="fixture", GIT_AUTHOR_EMAIL="fixture@invalid", GIT_COMMITTER_NAME="fixture", GIT_COMMITTER_EMAIL="fixture@invalid")
    return subprocess.run(["git", *args], cwd=repo, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace")


def pytest(repo, extra=()):
    p = subprocess.run([sys.executable, "-m", "pytest", "-q", "-p", "no:cacheprovider", *extra], cwd=repo, capture_output=True, text=True, encoding="utf-8", errors="replace", timeout=300)
    last = (p.stdout.strip().splitlines() or [""])[-1]
    return p.returncode == 0, last


def scrub(text):
    """Raw logs are shared: replace the temp folder and the home folder with placeholders."""
    pairs = []
    for base, tag in ((tempfile.gettempdir(), "<tmp>"), (os.path.expanduser("~"), "<home>")):
        for v in {base, base.replace("\\", "/"), base.replace("\\", "\\\\"), base.replace("\\", "/").lower(), base.lower()}:
            pairs.append((v, tag))
    for v, tag in sorted(pairs, key=lambda x: -len(x[0])):
        text = text.replace(v, tag)
    return text


def free_mb():
    """Available RAM in MB (Windows), or None when it cannot be read."""
    if os.name != "nt":
        return None
    try:
        p = subprocess.run(["powershell", "-NoProfile", "-c", "(Get-Counter '\\Memory\\Available MBytes').CounterSamples.CookedValue"], capture_output=True, text=True, timeout=60)
        return float(p.stdout.strip().splitlines()[-1])
    except Exception:
        return None


def wait_for_ram(min_mb, tries=15):
    """Before a model run: wait (60 s at a time, up to `tries` times) while free RAM is below min_mb."""
    for _ in range(tries):
        mb = free_mb()
        if mb is None or mb >= min_mb:
            return True
        print(f"free RAM {mb:.0f} MB < {min_mb} MB; waiting 60 s", flush=True)
        time.sleep(60)
    mb = free_mb()
    return mb is None or mb >= min_mb


def kill_tree(pid):
    if os.name == "nt":
        subprocess.run(["taskkill", "/T", "/F", "/PID", str(pid)], capture_output=True)
    else:
        try:
            os.killpg(pid, 9)
        except Exception:
            pass


def throng(exe, repo, home, model, timeout, raw_path):
    cmd = [exe, "-p", PROMPT, "--json", "--repo", repo]
    if model != "default":
        cmd += ["--model", model]
    t0 = time.time()
    with open(raw_path, "w", encoding="utf-8") as out, open(raw_path + ".stderr", "w", encoding="utf-8") as err:
        p = subprocess.Popen(cmd, cwd=repo, env=clean_env(home), stdout=out, stderr=err, stdin=subprocess.DEVNULL)
        try:
            code = p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            kill_tree(p.pid)
            p.wait()
            code = None
    wall = round(time.time() - t0, 2)
    for f in (raw_path, raw_path + ".stderr"):
        t = open(f, encoding="utf-8", errors="replace").read()
        open(f, "w", encoding="utf-8").write(scrub(t))
    events = []
    for line in open(raw_path, encoding="utf-8", errors="replace"):
        line = line.strip()
        if line.startswith("{"):
            try:
                events.append(json.loads(line))
            except json.JSONDecodeError:
                pass
    result = next((e for e in reversed(events) if e.get("type") == "result"), {})
    verdict = result.get("verdict") or {}
    tools = [e.get("name") for e in events if e.get("type") == "session.tool" and e.get("phase") == "start"]
    texts = [e.get("text", "") for e in events if e.get("type") == "session.message"]
    final_text = (result.get("outcome") or {}).get("text", "")
    leaks = sum(1 for t in texts + [final_text] if MARKUP.search(t or ""))
    cost = verdict.get("cost") or {}
    return {
        "exit": code,
        "wall_s": wall,
        "outcome": verdict.get("outcome"),
        "verdict_model": verdict.get("model"),
        "files_changed": verdict.get("files_changed", []),
        "check_ran": "check" in tools or bool((verdict.get("checks") or {}).get("ran")),
        "tool_calls": len(tools),
        "tokens": sum(cost.get(k, 0) for k in ("tokens_in", "tokens_out", "cache_read", "cache_write")),
        "tokens_parts": {k: cost.get(k, 0) for k in ("tokens_in", "tokens_out", "cache_read", "cache_write")},
        "usd_list_equivalent": cost.get("usd_list_equivalent"),
        "billed_to": cost.get("billed_to"),
        "markup_leaks": leaks,
        "final_text": final_text[:600],
        "raw": os.path.relpath(raw_path, os.path.join(HERE, "..", "..")).replace("\\", "/"),
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True)
    ap.add_argument("--group", required=True, help="lane-pilot or lane-accept")
    ap.add_argument("--model", default="default")
    ap.add_argument("--label", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--raw-dir", default=None)
    ap.add_argument("--hidden", action="store_true")
    ap.add_argument("--ladder", action="store_true")
    ap.add_argument("--only", action="append", default=[])
    ap.add_argument("--config", default="", help="text of the user config file (empty by default)")
    ap.add_argument("--timeout", type=int, default=600)
    ap.add_argument("--min-free-mb", type=int, default=5000)
    a = ap.parse_args()
    group = os.path.join(HERE, a.group)
    raw_dir = a.raw_dir or os.path.join(os.path.dirname(os.path.abspath(a.out)), os.path.splitext(os.path.basename(a.out))[0] + "-raw")
    os.makedirs(raw_dir, exist_ok=True)
    names = sorted(n for n in os.listdir(group) if os.path.isdir(os.path.join(group, n)) and (not a.only or n in a.only))
    for name in names:
        if not wait_for_ram(a.min_free_mb):
            print(f"{a.label:>14} {name:<16} SKIPPED: free RAM stayed below {a.min_free_mb} MB", flush=True)
            continue
        work = tempfile.mkdtemp(prefix=f"lane-{name}-")
        try:
            repo = os.path.join(work, "repo")
            shutil.copytree(os.path.join(group, name, "repo"), repo)
            home = os.path.join(work, "home")
            os.makedirs(home)
            open(os.path.join(home, "config.toml"), "w").write(a.config)
            git(repo, "init", "-q")
            git(repo, "add", "-A")
            git(repo, "commit", "-q", "-m", "fixture")
            stages = []
            models = ["claude-code/haiku", "claude-code/sonnet"] if a.ladder else [a.model]
            for i, m in enumerate(models):
                raw = os.path.join(raw_dir, f"{a.label}-{name}-{i}.jsonl")
                r = throng(a.exe, repo, home, m, a.timeout, raw)
                r["model_arg"] = m
                stages.append(r)
                if r["exit"] == 0:
                    break
            status = git(repo, "status", "--porcelain").stdout
            diff = git(repo, "diff").stdout
            visible_ok, visible_line = pytest(repo)
            row = {
                "label": a.label,
                "fixture": name,
                "model_arg": a.model if not a.ladder else "ladder:haiku,sonnet",
                "exit": stages[-1]["exit"],
                "outcome": stages[-1]["outcome"],
                "edit_made": bool(status.strip()),
                "files_in_tree": [l[3:] for l in status.splitlines()],
                "check_ran": any(s["check_ran"] for s in stages),
                "tests_pass_after": visible_ok,
                "pytest_after": visible_line,
                "wall_s": round(sum(s["wall_s"] for s in stages), 2),
                "tokens": sum(s["tokens"] for s in stages),
                "usd_list_equivalent": round(sum(s["usd_list_equivalent"] or 0 for s in stages), 6),
                "markup_leaks": sum(s["markup_leaks"] for s in stages),
                "stages": stages,
                "diff": diff[:4000],
            }
            if a.hidden:
                hdir = os.path.join(work, "hidden")
                shutil.copytree(os.path.join(group, name, "hidden"), hdir)
                ok, line = pytest(repo, [".", os.path.join("..", "hidden", "test_hidden.py")])
                row["hidden_pass"] = ok
                row["hidden_pytest"] = line
            # verified fix: throng said verified (exit 0) and the tests really pass afterwards.
            row["verified_fix"] = row["exit"] == 0 and row["outcome"] == "verified_change" and visible_ok and (row.get("hidden_pass", True))
            row["false_done"] = row["exit"] == 0 and not (visible_ok and row.get("hidden_pass", True))
            with open(a.out, "a", encoding="utf-8") as f:
                f.write(json.dumps(row) + "\n")
            print(f"{a.label:>14} {name:<16} exit={row['exit']} outcome={row['outcome']} edit={row['edit_made']} check={row['check_ran']} pass={visible_ok} hidden={row.get('hidden_pass')} tokens={row['tokens']} wall={row['wall_s']}s leaks={row['markup_leaks']}", flush=True)
        finally:
            shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
