"""Tests for `Sandbox.preview_url` / `AsyncSandbox.preview_url`, which ask the
daemon for a short-lived signature and put it in the URL as `?sk_sig=`
(mirrors packages/sdk/test/previewUrl.test.js on the JS side). Uses stdlib
`unittest` and an in-process fake daemon, matching this package's
zero-added-dependency rule (see AGENTS.md).

Run: python packages/python/tests/test_preview_url.py
"""

from __future__ import annotations

import asyncio
import json
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "src"))

from sandkiln import AsyncSandbox, Sandbox  # noqa: E402

SIGNED = {"signature": "1700000900.abcdef", "expires_at_unix": 1700000900}
UNSIGNED = {"signature": None, "expires_at_unix": None}


class FakeDaemon:
    """Answers POST /sandboxes/:id/preview-url and records what it was sent."""

    def __init__(self, reply: dict):
        outer = self
        self.requests = 0
        self.path = ""
        self.body: dict = {}
        self.auth: str | None = None

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                outer.requests += 1
                outer.path = self.path
                outer.auth = self.headers.get("Authorization")
                outer.body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
                payload = json.dumps(reply).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *args):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


class PreviewUrlTests(unittest.TestCase):
    def daemon(self, reply: dict) -> FakeDaemon:
        d = FakeDaemon(reply)
        self.addCleanup(d.close)
        return d

    def test_puts_the_daemons_signature_in_the_url_and_never_the_auth_token(self) -> None:
        d = self.daemon(SIGNED)
        url = Sandbox.attach("sbx-1", base_url=d.url, auth_token="secret123").preview_url(3000)
        self.assertEqual(url, f"{d.url}/sandboxes/sbx-1/preview/3000/?sk_sig=1700000900.abcdef")
        self.assertNotIn("secret123", url)
        self.assertEqual(d.path, "/sandboxes/sbx-1/preview-url")
        self.assertEqual(d.body, {"port": 3000})
        self.assertEqual(d.auth, "Bearer secret123")

    def test_has_no_query_string_when_the_daemon_has_no_auth(self) -> None:
        d = self.daemon(UNSIGNED)
        self.assertEqual(Sandbox.attach("sbx-1", base_url=d.url).preview_url(3000), f"{d.url}/sandboxes/sbx-1/preview/3000/")

    def test_adds_a_leading_slash_to_a_path_missing_one_and_keeps_one_that_has_it(self) -> None:
        d = self.daemon(UNSIGNED)
        sb = Sandbox.attach("sbx-1", base_url=d.url)
        self.assertEqual(sb.preview_url(3000, "api/health"), f"{d.url}/sandboxes/sbx-1/preview/3000/api/health")
        self.assertEqual(sb.preview_url(3000, "/api/health"), f"{d.url}/sandboxes/sbx-1/preview/3000/api/health")

    def test_combines_a_custom_path_with_the_signature(self) -> None:
        d = self.daemon(SIGNED)
        url = Sandbox.attach("sbx-1", base_url=d.url).preview_url(3000, "/app")
        self.assertEqual(url, f"{d.url}/sandboxes/sbx-1/preview/3000/app?sk_sig=1700000900.abcdef")

    def test_sends_ttl_secs_only_when_given(self) -> None:
        d = self.daemon(SIGNED)
        sb = Sandbox.attach("sbx-1", base_url=d.url)
        sb.preview_url(3000, ttl_secs=60)
        self.assertEqual(d.body, {"port": 3000, "ttl_secs": 60})
        sb.preview_url(3000)
        self.assertEqual(d.body, {"port": 3000})

    def test_rejects_an_out_of_range_or_non_integer_port_before_any_request(self) -> None:
        d = self.daemon(UNSIGNED)
        for bad_port in (0, 65536, 3.5, -1, True):
            with self.assertRaises(ValueError):
                Sandbox.attach("sbx-1", base_url=d.url).preview_url(bad_port)
        self.assertEqual(d.requests, 0)

    def test_the_async_client_returns_the_same_url(self) -> None:
        d = self.daemon(SIGNED)
        url = asyncio.run(AsyncSandbox.attach("sbx-1", base_url=d.url).preview_url(3000, "/app", ttl_secs=30))
        self.assertEqual(url, f"{d.url}/sandboxes/sbx-1/preview/3000/app?sk_sig=1700000900.abcdef")
        self.assertEqual(d.body, {"port": 3000, "ttl_secs": 30})


if __name__ == "__main__":
    unittest.main()
