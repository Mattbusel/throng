"""Build the `lcb-v6-atcoder` eval suite from LiveCodeBench code_generation_lite test6.jsonl.

Usage: python build.py <test6.jsonl> <out_dir> [--n-medium 12] [--n-hard 18] [--seed 20261214]

Source: https://huggingface.co/datasets/livecodebench/code_generation_lite (file test6.jsonl,
problems dated Jan-Apr 2025, CC license per the dataset card). Only AtCoder stdin problems of
difficulty medium and hard are used. Public tests are the samples in the statement (arms may run
them); the hidden tests are the dataset's private test cases plus the public ones.

The private test cases are stored as base64(zlib(pickle(json string))). They are decoded with an
unpickler that refuses every global, so only plain strings can come out of it.
"""
import argparse, base64, io, json, pickle, random, zlib, os, sys
import blake3


class StrOnly(pickle.Unpickler):
    def find_class(self, module, name):
        raise pickle.UnpicklingError(f"refused global {module}.{name}")


def private_tests(s):
    try:
        return json.loads(s)
    except Exception:
        raw = zlib.decompress(base64.b64decode(s.encode("ascii")))
        v = StrOnly(io.BytesIO(raw)).load()
        if not isinstance(v, str):
            raise ValueError("private tests did not decode to a string")
        return json.loads(v)


def io_cases(cases):
    return [{"stdin": c["input"], "stdout": c["output"]} for c in cases if c.get("testtype", "stdin") == "stdin"]


ANSWER_FORMAT = (
    "Write a complete Python 3 program that reads standard input and writes standard output. "
    "Put the final program in one ```python block at the end of your reply. "
    "If you could not get a program that passes the sample tests, reply NOT DONE and give no code block."
)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("src")
    ap.add_argument("out")
    ap.add_argument("--n-medium", type=int, default=12)
    ap.add_argument("--n-hard", type=int, default=18)
    ap.add_argument("--seed", type=int, default=20261214)
    ap.add_argument("--all", action="store_true", help="every medium and hard AtCoder stdin problem (suite lcb-v6-atcoder-all)")
    a = ap.parse_args()
    src_hash = blake3.blake3(open(a.src, "rb").read()).hexdigest()
    by = {"medium": [], "hard": []}
    for line in open(a.src, encoding="utf-8"):
        d = json.loads(line)
        if d["platform"] != "atcoder" or d["starter_code"] or d["difficulty"] not in by:
            continue
        by[d["difficulty"]].append(d)
    rng = random.Random(a.seed)
    picked = []
    for diff, n in (("medium", a.n_medium), ("hard", a.n_hard)):
        pool = sorted(by[diff], key=lambda d: d["question_id"])
        picked += rng.sample(pool, n)
    if a.all:
        chosen = {d["question_id"] for d in picked}
        picked += [d for diff in ("medium", "hard") for d in sorted(by[diff], key=lambda d: d["question_id"]) if d["question_id"] not in chosen]
    os.makedirs(a.out, exist_ok=True)
    ids = []
    with open(os.path.join(a.out, "tasks.jsonl"), "w", encoding="utf-8", newline="\n") as f:
        for d in picked:
            public = io_cases(json.loads(d["public_test_cases"]))
            hidden = public + io_cases(private_tests(d["private_test_cases"]))
            if not public or not hidden:
                print("skip (no tests):", d["question_id"], file=sys.stderr)
                continue
            prompt = f"{d['question_title']}\n\n{d['question_content']}"
            f.write(json.dumps({"id": d["question_id"], "prompt": prompt, "public_tests": public, "tests": hidden}) + "\n")
            ids.append(f"{d['question_id']}\t{d['difficulty']}\t{len(hidden)}")
    name = "lcb-v6-atcoder-all" if a.all else "lcb-v6-atcoder"
    toml = f'''name = "{name}"
version = "1"
checker = "python-io"
split = "dev"
prompt_template = "{{prompt}}"
answer_format = "{ANSWER_FORMAT}"
timeout_s = 10
license = "LiveCodeBench code_generation_lite (see dataset card); problems from AtCoder"
source_url = "https://huggingface.co/datasets/livecodebench/code_generation_lite/resolve/main/test6.jsonl"
source_blake3 = "{src_hash}"
'''
    open(os.path.join(a.out, "suite.toml"), "w", encoding="utf-8", newline="\n").write(toml)
    print("\n".join(ids))


if __name__ == "__main__":
    main()
