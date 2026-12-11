#!/usr/bin/env python3
"""Receiver webhook cho smoke test G8: log mọi request ra JSONL.
Chế độ: python3 hook_receiver.py <port> <always_500|ok> <verify_secret>"""
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
import json, time, hmac, hashlib

PORT = int(sys.argv[1])
MODE = sys.argv[2]
SECRET = sys.argv[3] if len(sys.argv) > 3 else ""

class H(BaseHTTPRequestHandler):
    def do_POST(self):
        n = int(self.headers.get("Content-Length", 0))
        body = self.rfile.read(n)
        entry = {
            "at": time.time(),
            "path": self.path,
            "headers": {k.lower(): v for k, v in self.headers.items()},
            "body": body.decode("utf-8", "replace"),
            "hmac_ok": None,
        }
        if SECRET:
            sig = self.headers.get("X-ZentBase-Signature", "")
            expect = "sha256=" + hmac.new(SECRET.encode(), body, hashlib.sha256).hexdigest()
            entry["hmac_ok"] = (sig == expect)
            entry["expect_sig"] = expect
        with open("/tmp/zb8-hook.jsonl", "a") as f:
            f.write(json.dumps(entry) + "\n")
        if MODE == "ok":
            self.send_response(204)
        else:
            self.send_response(500)
        self.end_headers()
    def log_message(self, *a):
        pass

HTTPServer(("127.0.0.1", PORT), H).serve_forever()
