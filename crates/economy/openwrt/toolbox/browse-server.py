#!/usr/bin/env python3
"""The router's browser service: POST /browse with a throng-browse request, get its JSON result.

Runs in the toolbox container (published on 127.0.0.1 only) so throng-router's research agents get a
`browse` tool. At most 2 pages at once; each request runs in a fresh headless Chromium.
"""
import json, subprocess, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SLOTS = threading.BoundedSemaphore(2)


class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_GET(self):
        self._send(200, {"ok": True, "service": "throng-browse"})

    def do_POST(self):
        if self.path != "/browse":
            return self._send(404, {"error": "POST /browse"})
        n = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(min(n, 1 << 20))
        if not SLOTS.acquire(timeout=120):
            return self._send(503, {"ok": False, "error": "browser busy"})
        try:
            p = subprocess.run(["throng-browse"], input=body, capture_output=True, timeout=170)
            line = (p.stdout.decode(errors="replace").strip().splitlines() or ["{}"])[-1]
            try:
                out = json.loads(line)
            except Exception:
                out = {"ok": False, "error": p.stderr.decode(errors="replace")[-500:]}
        except subprocess.TimeoutExpired:
            out = {"ok": False, "error": "timed out"}
        finally:
            SLOTS.release()
        self._send(200, out)

    def _send(self, code, obj):
        b = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(b)))
        self.end_headers()
        self.wfile.write(b)


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 7791), H).serve_forever()
