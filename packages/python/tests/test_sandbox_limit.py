import asyncio
import json
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest

from sandkiln import AsyncSandbox, Sandbox, SandkilnApiError, SandkilnSandboxLimitError
from sandkiln.status import to_daemon_status

LIMIT = "sandbox limit reached: 2 running and 0 starting of max_sandboxes = 2; stop or destroy a sandbox and retry"


class FakeDaemon:
    """A daemon stand-in that records the last request body and replies with a fixed answer."""

    def __init__(self, status: int, body: dict):
        outer = self
        self.seen: dict | None = None

        class Handler(BaseHTTPRequestHandler):
            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                outer.seen = json.loads(self.rfile.read(length)) if length else None
                payload = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            def log_message(self, *args):
                pass

        self.server = HTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def close(self):
        self.server.shutdown()
        self.server.server_close()


@pytest.fixture
def daemon():
    made = []

    def make(status, body):
        d = FakeDaemon(status, body)
        made.append(d)
        return d

    yield make
    for d in made:
        d.close()


def test_the_daemons_limit_429_is_a_typed_error_that_is_still_an_api_error(daemon):
    d = daemon(429, {"error": LIMIT})
    with pytest.raises(SandkilnSandboxLimitError) as caught:
        Sandbox.create(base_url=d.url)
    assert isinstance(caught.value, SandkilnApiError)
    assert caught.value.status == 429 and "max_sandboxes = 2" in caught.value.message


def test_any_other_429_stays_a_plain_api_error(daemon):
    d = daemon(429, {"error": "slow down"})
    with pytest.raises(SandkilnApiError) as caught:
        Sandbox.create(base_url=d.url)
    assert not isinstance(caught.value, SandkilnSandboxLimitError)


def test_the_async_client_raises_the_same_typed_error(daemon):
    d = daemon(429, {"error": LIMIT})
    with pytest.raises(SandkilnSandboxLimitError):
        asyncio.run(AsyncSandbox.create(base_url=d.url))


def test_max_lifetime_secs_is_sent_by_create_and_get_or_create_and_omitted_when_unset(daemon):
    d = daemon(200, {"id": "abc", "created": True})
    Sandbox.create(base_url=d.url, max_lifetime_secs=90)
    assert d.seen["max_lifetime_secs"] == 90
    Sandbox.get_or_create("n", base_url=d.url, max_lifetime_secs=30)
    assert d.seen["max_lifetime_secs"] == 30
    asyncio.run(AsyncSandbox.create(base_url=d.url, max_lifetime_secs=15))
    assert d.seen["max_lifetime_secs"] == 15
    Sandbox.create(base_url=d.url)
    assert d.seen is None


def test_status_maps_the_limits_and_tolerates_older_daemons():
    body = {
        "version": "0", "uptime_secs": 1, "auth_enabled": False, "jailer_enabled": False,
        "counts": {"sandboxes": 1, "held_snapshots": 0, "retired_checkpoints": 0, "pools": 0, "pool_warm_ready": 0},
        "tap_pool": {"size": 4, "free": 3}, "sandboxes_created_total": 1,
        "rootfs_clones": {"reflink": 0, "copy": 0}, "disk": [], "warnings": [],
    }
    older = to_daemon_status(body)
    assert older.max_sandboxes is None and older.max_sandbox_lifetime_secs is None
    limited = to_daemon_status({**body, "limits": {"max_sandboxes": 8, "max_sandbox_lifetime_secs": None}})
    assert limited.max_sandboxes == 8 and limited.max_sandbox_lifetime_secs is None
