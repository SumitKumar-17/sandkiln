import asyncio
import json
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer

import pytest

from sandkiln import AsyncSandbox, KillResult, Sandbox, SandkilnApiError
from sandkiln.streams import exec_stream_session_from_body, kill_path, resize_frame, stdin_body


class FakeDaemon:
    """Records every request (method, path, body) and answers with a fixed reply."""

    def __init__(self, status: int, body: dict):
        outer = self
        self.seen: list[tuple[str, str, dict | None]] = []

        class Handler(BaseHTTPRequestHandler):
            def _handle(self):
                length = int(self.headers.get("Content-Length") or 0)
                parsed = json.loads(self.rfile.read(length)) if length else None
                outer.seen.append((self.command, self.path, parsed))
                payload = json.dumps(body).encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)

            do_POST = do_DELETE = do_GET = _handle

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


KILLED = {"signal": "term", "signaled": True, "escalated": True, "exited": True, "exit_code": 137, "timed_out": False}


def test_exec_stream_sends_timeout_and_stdin_only_when_asked(daemon):
    d = daemon(200, {"id": "sess-1"})
    sb = Sandbox.attach("sbx-1", base_url=d.url)
    assert sb.exec_stream("cat", timeout=30, stdin=True) == "sess-1"
    assert d.seen[0][2] == {"command": "cat", "args": [], "timeout_secs": 30, "stdin": True}
    sb.exec_stream("true")
    assert d.seen[1][2] == {"command": "true", "args": []}


def test_kill_exec_stream_sends_delete_with_options_and_maps_the_result(daemon):
    d = daemon(200, KILLED)
    result = Sandbox.attach("sbx-1", base_url=d.url).kill_exec_stream("s1", signal="term", grace=5)
    assert d.seen[0][:2] == ("DELETE", "/sandboxes/sbx-1/exec-stream/s1?signal=term&grace_secs=5")
    assert result == KillResult("term", True, True, True, 137, False)


def test_kill_path_validates_the_signal_and_grace_before_any_request():
    assert kill_path("a", "b", None, None) == "/sandboxes/a/exec-stream/b"
    for bad in ("usr1", "9", "TERM", ""):
        with pytest.raises(ValueError):
            kill_path("a", "b", bad, None)
    for bad in (-1, 1.5, True):
        with pytest.raises(ValueError):
            kill_path("a", "b", "term", bad)


def test_a_refused_kill_raises_the_api_error_with_its_status(daemon):
    d = daemon(409, {"error": "no running session s1"})
    with pytest.raises(SandkilnApiError) as caught:
        Sandbox.attach("sbx-1", base_url=d.url).kill_exec_stream("s1")
    assert caught.value.status == 409


def test_write_stdin_sends_text_or_base64_and_close(daemon):
    d = daemon(200, {"written": 3, "closed": False})
    sb = Sandbox.attach("sbx-1", base_url=d.url)
    assert sb.write_exec_stream_stdin("s1", "hi\n") == 3
    assert d.seen[0][1:] == ("/sandboxes/sbx-1/exec-stream/s1/stdin", {"text": "hi\n"})
    sb.write_exec_stream_stdin("s1", b"hi", close=True)
    assert d.seen[1][2] == {"data_base64": "aGk=", "close": True}
    sb.close_exec_stream_stdin("s1")
    assert d.seen[2][2] == {"close": True}
    assert stdin_body(None, False) == {}


def test_the_async_client_mirrors_kill_and_stdin(daemon):
    d = daemon(200, KILLED)
    sb = AsyncSandbox.attach("sbx-1", base_url=d.url)
    result = asyncio.run(sb.kill_exec_stream("s1"))
    assert (result.exit_code, result.escalated) == (137, True)
    d2 = daemon(200, {"written": 2, "closed": True})
    sb2 = AsyncSandbox.attach("sbx-1", base_url=d2.url)
    assert asyncio.run(sb2.write_exec_stream_stdin("s1", b"hi", close=True)) == 2
    assert d2.seen[0][2] == {"data_base64": "aGk=", "close": True}


def test_sessions_map_timed_out_and_stdin_with_defaults_for_older_daemons():
    base = {"id": "a", "command": "sleep", "args": ["9"], "started_at_unix": 1, "exit_code": 143}
    killed = exec_stream_session_from_body({**base, "timed_out": True, "stdin": False})
    assert (killed.timed_out, killed.stdin, killed.exit_code) == (True, False, 143)
    old = exec_stream_session_from_body(base)
    assert (old.timed_out, old.stdin) == (False, False)


def test_resize_frame_is_the_json_control_message_and_validates():
    assert json.loads(resize_frame(120, 40)) == {"type": "resize", "cols": 120, "rows": 40}
    for cols, rows in ((0, 24), (80, 0), (70000, 24), (80.5, 24), (True, 24)):
        with pytest.raises(ValueError):
            resize_frame(cols, rows)
