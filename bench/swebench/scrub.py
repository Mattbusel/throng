"""Replace the local home folder in result artifacts with <HOME> before they are shared.

python bench/swebench/scrub.py bench/results/v2
Covers plain, JSON-escaped and forward-slash spellings, in text files and .gz transcripts.
"""
import gzip
import os
import re
import sys
from pathlib import Path

home = Path(os.environ.get("USERPROFILE", str(Path.home())))
parts = home.parts  # ('C:\\', 'Users', 'Name')
drive = parts[0].rstrip("\\/")
rest = list(parts[1:])
pats = [
    re.escape(drive + "\\" + "\\".join(rest)),
    re.escape(drive + "\\\\" + "\\\\".join(rest)),
    re.escape(drive + "/" + "/".join(rest)),
    re.escape("/" + drive[0].lower() + "/" + "/".join(rest)),
]
rx = re.compile("|".join(pats), re.IGNORECASE)
TEXT = {".json", ".jsonl", ".log", ".txt", ".diff", ".md", ".yaml", ".patch", ".sh"}
n = 0
for p in Path(sys.argv[1]).rglob("*"):
    if not p.is_file():
        continue
    if p.suffix == ".gz":
        data = gzip.decompress(p.read_bytes()).decode("utf-8", errors="surrogateescape")
        new = rx.sub("<HOME>", data)
        if new != data:
            p.write_bytes(gzip.compress(new.encode("utf-8", errors="surrogateescape"), compresslevel=9))
            n += 1
    elif p.suffix in TEXT:
        data = p.read_bytes().decode("utf-8", errors="surrogateescape")
        new = rx.sub("<HOME>", data)
        if new != data:
            p.write_bytes(new.encode("utf-8", errors="surrogateescape"))
            n += 1
print(f"scrubbed {n} files")
