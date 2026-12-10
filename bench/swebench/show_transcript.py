"""Print a compact view of a Claude Code stream-json transcript: python show_transcript.py <file> [width]"""
import json
import sys

w = int(sys.argv[2]) if len(sys.argv) > 2 else 160
for line in open(sys.argv[1], encoding="utf-8", errors="replace"):
    try:
        v = json.loads(line)
    except Exception:
        continue
    t = v.get("type")
    if t == "system" and v.get("subtype") == "init":
        print("INIT", v.get("model"), [x for x in v.get("tools", [])][:30])
    elif t == "assistant":
        for b in v["message"]["content"]:
            if b["type"] == "tool_use":
                print("TOOL", b["name"], json.dumps(b["input"])[:w])
            elif b["type"] == "text":
                print("TEXT", b["text"][:w].replace("\n", " | "))
    elif t == "user":
        c = v["message"]["content"]
        for b in c if isinstance(c, list) else []:
            if b.get("type") == "tool_result":
                txt = b.get("content")
                if isinstance(txt, list):
                    txt = " ".join(x.get("text", "") for x in txt if isinstance(x, dict))
                print("  RES", ("ERR " if b.get("is_error") else "") + str(txt)[:w].replace("\n", " | "))
    elif t == "result":
        print("RESULT", v.get("subtype"), v.get("num_turns"), v.get("duration_ms"), v.get("total_cost_usd"), str(v.get("result"))[-w:].replace("\n", " | "))
