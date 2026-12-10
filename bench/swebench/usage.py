"""Token and cost-equivalent accounting for Claude Code stream-json transcripts.

Cost-equivalent = tokens x list price from llm-prices 1.8.1 (bench/results/llm-prices-1.8.1-anthropic.json).
The runs themselves used a Claude Max subscription, so no money was charged; this is what the same
tokens would cost on the API.
"""
from __future__ import annotations

import json
import re
from pathlib import Path

PRICES = json.loads((Path(__file__).resolve().parents[1] / "results" / "llm-prices-1.8.1-anthropic.json").read_text(encoding="utf-8"))
FIELDS = ("input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens")


def price_for(model: str) -> dict | None:
    m = re.sub(r"-\d{8}$", "", model or "")
    m = re.sub(r"\[.*\]$", "", m)
    for p in PRICES["models"]:
        if p["model"] == m or m in (p.get("aliases") or []) or p["model"] == model:
            return p
    return None


def cost(model: str, u: dict) -> float | None:
    p = price_for(model)
    if not p:
        return None
    cw = p["cache_write"]
    w5 = u.get("cache_write_5m", 0)
    w1h = u.get("cache_write_1h", 0)
    rest = max(0, u.get("cache_creation_input_tokens", 0) - w5 - w1h)
    usd = (u.get("input_tokens", 0) * p["input"] + u.get("output_tokens", 0) * p["output"]
           + u.get("cache_read_input_tokens", 0) * p["cache_read"]
           + (w5 + rest) * cw["5m"] + w1h * cw["1h"]) / 1e6
    return round(usd, 4)


def parse(path: Path) -> dict:
    """Summary of one `claude -p --output-format stream-json --verbose` transcript."""
    msgs: dict[str, dict] = {}
    model, result, tools, texts = None, None, 0, []
    tool_names: dict[str, int] = {}
    if not Path(path).exists():
        return {"missing": True}
    for line in Path(path).read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            v = json.loads(line)
        except Exception:
            continue
        t = v.get("type")
        if t == "system" and v.get("subtype") == "init":
            model = v.get("model")
        elif t == "assistant":
            m = v.get("message", {})
            mid = m.get("id") or str(len(msgs))
            u = m.get("usage") or {}
            cur = msgs.setdefault(mid, {"model": m.get("model") or model})
            for k in FIELDS:
                cur[k] = max(cur.get(k, 0), u.get(k) or 0)
            cc = u.get("cache_creation") or {}
            cur["cache_write_5m"] = max(cur.get("cache_write_5m", 0), cc.get("ephemeral_5m_input_tokens") or 0)
            cur["cache_write_1h"] = max(cur.get("cache_write_1h", 0), cc.get("ephemeral_1h_input_tokens") or 0)
            for b in m.get("content") or []:
                if b.get("type") == "tool_use":
                    tools += 1
                    tool_names[b.get("name", "?")] = tool_names.get(b.get("name", "?"), 0) + 1
                elif b.get("type") == "text" and b.get("text"):
                    texts.append(b["text"])
        elif t == "result":
            result = v
    tot = {k: sum(m.get(k, 0) for m in msgs.values()) for k in FIELDS + ("cache_write_5m", "cache_write_1h")}
    by_model: dict[str, dict] = {}
    for m in msgs.values():
        bm = by_model.setdefault(m.get("model") or model or "?", {k: 0 for k in FIELDS + ("cache_write_5m", "cache_write_1h")})
        for k in bm:
            bm[k] += m.get(k, 0)
    # A finished session's result event carries exact totals per model. The streamed assistant
    # events only carry each message's opening usage, so output tokens of a session that was
    # stopped before its result (a throng worker that lost the race) are a lower bound.
    complete = bool(result and result.get("modelUsage"))
    if complete:
        by_model = {}
        for mod, mu in result["modelUsage"].items():
            by_model[mod] = {
                "input_tokens": mu.get("inputTokens", 0), "output_tokens": mu.get("outputTokens", 0),
                "cache_read_input_tokens": mu.get("cacheReadInputTokens", 0),
                "cache_creation_input_tokens": mu.get("cacheCreationInputTokens", 0),
                "cache_write_5m": mu.get("cacheCreationEphemeral5mInputTokens", 0),
                "cache_write_1h": mu.get("cacheCreationEphemeral1hInputTokens", 0),
            }
        tot = {k: sum(u.get(k, 0) for u in by_model.values()) for k in FIELDS + ("cache_write_5m", "cache_write_1h")}
    usd = 0.0
    for mod, u in by_model.items():
        c = cost(mod, u)
        usd += c or 0.0
    out = {
        "model": model,
        "assistant_messages": len(msgs),
        "tool_calls": tools,
        "tool_names": tool_names,
        "tokens": tot,
        "tokens_total": sum(tot[k] for k in FIELDS),
        "cost_equiv_usd": round(usd, 4),
        "by_model": by_model,
        "final_text": (result or {}).get("result") or (texts[-1] if texts else ""),
        "result_subtype": (result or {}).get("subtype"),
        "is_error": (result or {}).get("is_error"),
        "num_turns": (result or {}).get("num_turns"),
        "duration_ms": (result or {}).get("duration_ms"),
        "claude_reported_cost_usd": (result or {}).get("total_cost_usd"),
        "result_usage": (result or {}).get("usage"),
        "has_result": result is not None,
        "tokens_exact": complete,
    }
    return out


def claim(text: str) -> bool | None:
    """DONE / NOT DONE from the last non-empty line of the final reply."""
    for line in reversed((text or "").strip().splitlines()):
        s = re.sub(r"[*_`#>\s.!]+", " ", line).strip().upper()
        if not s:
            continue
        if s == "NOT DONE" or s.endswith(" NOT DONE"):
            return False
        if s == "DONE" or s.endswith(" DONE"):
            return True
        return None
    return None
