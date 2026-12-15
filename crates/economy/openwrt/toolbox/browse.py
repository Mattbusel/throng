#!/usr/bin/env python3
"""throng-browse: headless Chromium (Playwright) for throng's agents, tools and effectors.

Reads one JSON request on stdin (or argv[1] as a bare URL) and prints one JSON result.

Request:
  {"url": "https://...",                  # first page (optional when steps start with goto)
   "steps": [                             # optional, run in order
     {"goto": "https://..."},
     {"fill": "css-or-text-selector", "value": "..."},
     {"click": "selector"}, {"check": "selector"}, {"select": "selector", "value": "..."},
     {"press": "selector", "key": "Enter"},
     {"wait_for": "selector"}, {"wait_ms": 1500}, {"wait_url": "**/dashboard**"},
     {"extract": "selector", "as": "name"},      # inner text of the first match
     {"screenshot": "/data/shot.png"}],
   "text_chars": 20000, "timeout_ms": 30000, "user_agent": "...", "storage_state": "/data/state.json"}

Result: {"ok", "status", "url", "title", "text", "links", "extracted", "error", "needs_owner"}
`needs_owner` is set (and the run stops) when the page shows a CAPTCHA or asks for a phone, ID or
payment card: those are human-only steps and go to the owner-actions queue, never around them.

Requests to private, loopback, link-local and CGNAT addresses are refused here (the same SSRF rules
as throng-router's fetch_url) and again by the container's firewall.
"""
import ipaddress, json, socket, sys, urllib.parse

BLOCK = [ipaddress.ip_network(n) for n in (
    "0.0.0.0/8", "10.0.0.0/8", "100.64.0.0/10", "127.0.0.0/8", "169.254.0.0/16", "172.16.0.0/12",
    "192.168.0.0/16", "224.0.0.0/4", "::1/128", "fc00::/7", "fe80::/10")]
CAPTCHA = ["iframe[src*='recaptcha']", "iframe[src*='hcaptcha']", "iframe[src*='challenges.cloudflare.com']",
           ".g-recaptcha", ".h-captcha", ".cf-turnstile", "#captcha", "[data-sitekey]", "iframe[src*='arkoselabs']"]
HUMAN_WORDS = {"phone": ["verify your phone", "enter the code we sent to your phone", "sms code", "phone verification"],
               "identity": ["upload your id", "government-issued id", "verify your identity", "selfie"],
               "payment_card": ["card number", "credit card", "add a payment method"]}


def allowed(url):
    u = urllib.parse.urlparse(url)
    if u.scheme not in ("http", "https"):
        return u.scheme in ("about", "data", "blob")
    try:
        infos = socket.getaddrinfo(u.hostname, u.port or (443 if u.scheme == "https" else 80))
    except Exception:
        return False
    for i in infos:
        ip = ipaddress.ip_address(i[4][0].split("%")[0])
        if any(ip in n for n in BLOCK):
            return False
    return True


def human_step(page, words=True):
    for sel in CAPTCHA:
        try:
            if page.locator(sel).count() > 0:
                return {"kind": "captcha", "detail": f"CAPTCHA on {page.url} ({sel})"}
        except Exception:
            pass
    if not words:
        return None
    try:
        body = page.inner_text("body", timeout=3000).lower()
    except Exception:
        body = ""
    for kind, words in HUMAN_WORDS.items():
        for w in words:
            if w in body:
                return {"kind": kind, "detail": f"page asks for {kind.replace('_', ' ')} ('{w}') on {page.url}"}
    return None


def main():
    raw = sys.argv[1] if len(sys.argv) > 1 else sys.stdin.read()
    req = {"url": raw.strip()} if raw.strip().startswith("http") else json.loads(raw or "{}")
    out = {"ok": False, "status": None, "url": None, "title": None, "text": "", "links": [], "extracted": {}, "error": None, "needs_owner": None}
    steps = list(req.get("steps") or [])
    interactive = any(k in s for s in steps for k in ("fill", "click", "check", "select", "press"))
    words = bool(req.get("detect_human_steps", interactive))
    if req.get("url"):
        steps.insert(0, {"goto": req["url"]})
    from playwright.sync_api import sync_playwright
    with sync_playwright() as p:
        b = p.chromium.launch(headless=True, args=["--no-sandbox", "--disable-dev-shm-usage"])
        kw = {}
        if req.get("user_agent"):
            kw["user_agent"] = req["user_agent"]
        if req.get("storage_state"):
            try:
                open(req["storage_state"]).close()
                kw["storage_state"] = req["storage_state"]
            except OSError:
                pass
        ctx = b.new_context(**kw)
        ctx.route("**/*", lambda route: route.continue_() if allowed(route.request.url) else route.abort("blockedbyclient"))
        page = ctx.new_page()
        page.set_default_timeout(int(req.get("timeout_ms", 30000)))
        try:
            resp = None
            for s in steps:
                if "goto" in s:
                    if not allowed(s["goto"]):
                        raise RuntimeError(f"refused: {s['goto']} resolves to a private or local address")
                    resp = page.goto(s["goto"], wait_until=s.get("wait_until", "domcontentloaded"))
                elif "fill" in s:
                    page.fill(s["fill"], str(s.get("value", "")))
                elif "click" in s:
                    page.click(s["click"])
                elif "check" in s:
                    page.check(s["check"])
                elif "select" in s:
                    page.select_option(s["select"], str(s.get("value", "")))
                elif "press" in s:
                    page.press(s["press"], s.get("key", "Enter"))
                elif "wait_for" in s:
                    page.wait_for_selector(s["wait_for"])
                elif "wait_ms" in s:
                    page.wait_for_timeout(min(int(s["wait_ms"]), 60000))
                elif "wait_url" in s:
                    page.wait_for_url(s["wait_url"])
                elif "extract" in s:
                    out["extracted"][s.get("as", s["extract"])] = page.locator(s["extract"]).first.inner_text()
                elif "screenshot" in s:
                    page.screenshot(path=s["screenshot"], full_page=True)
                h = human_step(page, words)
                if h:
                    out["needs_owner"] = h
                    break
            if resp is not None:
                out["status"] = resp.status
            out["url"], out["title"] = page.url, page.title()
            out["text"] = page.inner_text("body")[: int(req.get("text_chars", 20000))]
            out["links"] = page.eval_on_selector_all("a[href]", "els => els.slice(0, 200).map(e => [e.innerText.trim().slice(0, 80), e.href])")
            if req.get("storage_state"):
                ctx.storage_state(path=req["storage_state"])
            out["ok"] = out["needs_owner"] is None
        except Exception as e:
            out["error"] = str(e)[:2000]
            out["url"] = page.url
        finally:
            b.close()
    print(json.dumps(out))
    return 0 if out["ok"] else (3 if out["needs_owner"] else 1)


if __name__ == "__main__":
    sys.exit(main())
