import { test } from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import { Sandbox, SandkilnApiError } from "../dist/index.js";

/** A daemon stand-in that records every request and replies with `reply`. */
async function fakeDaemon(reply) {
  const seen = [];
  const server = http.createServer((req, res) => {
    let raw = "";
    req.on("data", (c) => (raw += c));
    req.on("end", () => {
      seen.push({ method: req.method, path: req.url, body: raw === "" ? undefined : JSON.parse(raw) });
      res.writeHead(reply.status ?? 200, { "content-type": "application/json" });
      res.end(JSON.stringify(reply.body));
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  return { seen, baseUrl: `http://127.0.0.1:${server.address().port}`, close: () => server.close() };
}

const sandbox = (d) => Sandbox.attach("sbx-1", { baseUrl: d.baseUrl });

test("execStream sends timeoutSeconds as timeout_secs and stdin, and omits both when unset", async () => {
  const d = await fakeDaemon({ body: { id: "sess-1" } });
  try {
    const sb = sandbox(d);
    assert.equal(await sb.execStream("cat", [], { timeoutSeconds: 30, stdin: true }), "sess-1");
    assert.deepEqual(d.seen[0].body, { command: "cat", args: [], timeout_secs: 30, stdin: true });
    await sb.execStream("true");
    assert.deepEqual(d.seen[1].body, { command: "true", args: [] });
  } finally { d.close(); }
});

test("listExecStreams maps timed_out and stdin, defaulting both for an older daemon", async () => {
  const d = await fakeDaemon({
    body: {
      sessions: [
        { id: "a", command: "sleep", args: ["9"], started_at_unix: 1, exit_code: 143, timed_out: true, stdin: false },
        { id: "b", command: "true", args: [], started_at_unix: 2, exit_code: null },
      ],
    },
  });
  try {
    const [a, b] = await sandbox(d).listExecStreams();
    assert.deepEqual([a.timedOut, a.stdin, a.exitCode], [true, false, 143]);
    assert.deepEqual([b.timedOut, b.stdin, b.exitCode], [false, false, null]);
  } finally { d.close(); }
});

test("killExecStream issues DELETE with signal and grace_secs and maps the result", async () => {
  const d = await fakeDaemon({ body: { signal: "term", signaled: true, escalated: true, exited: true, exit_code: 137, timed_out: false } });
  try {
    const result = await sandbox(d).killExecStream("sess 1", { signal: "term", graceSeconds: 5 });
    assert.deepEqual(d.seen[0], { method: "DELETE", path: "/sandboxes/sbx-1/exec-stream/sess%201?signal=term&grace_secs=5", body: undefined });
    assert.deepEqual(result, { signal: "term", signaled: true, escalated: true, exited: true, exitCode: 137, timedOut: false });
  } finally { d.close(); }
});

test("killExecStream with no options sends no query string", async () => {
  const d = await fakeDaemon({ body: { signal: "term", signaled: false, escalated: false, exited: true, exit_code: 0, timed_out: false } });
  try {
    await sandbox(d).killExecStream("s1");
    assert.equal(d.seen[0].path, "/sandboxes/sbx-1/exec-stream/s1");
  } finally { d.close(); }
});

test("a daemon refusal of a kill surfaces as a SandkilnApiError with its status", async () => {
  const d = await fakeDaemon({ status: 409, body: { error: "no running session s1" } });
  try {
    await assert.rejects(sandbox(d).killExecStream("s1"), (err) => err instanceof SandkilnApiError && err.status === 409);
  } finally { d.close(); }
});

test("writeExecStreamStdin sends a string as text and bytes as base64, with close", async () => {
  const d = await fakeDaemon({ body: { written: 3, closed: false } });
  try {
    const sb = sandbox(d);
    assert.equal(await sb.writeExecStreamStdin("s1", "hi\n"), 3);
    assert.equal(d.seen[0].path, "/sandboxes/sbx-1/exec-stream/s1/stdin");
    assert.deepEqual(d.seen[0].body, { text: "hi\n" });
    await sb.writeExecStreamStdin("s1", new Uint8Array([104, 105]), { close: true });
    assert.deepEqual(d.seen[1].body, { data_base64: "aGk=", close: true });
  } finally { d.close(); }
});

test("closeExecStreamStdin sends only close", async () => {
  const d = await fakeDaemon({ body: { written: 0, closed: true } });
  try {
    await sandbox(d).closeExecStreamStdin("s1");
    assert.deepEqual(d.seen[0].body, { close: true });
  } finally { d.close(); }
});

test("resizePty sends a resize control frame and validates the size", () => {
  const sent = [];
  const ws = { send: (m) => sent.push(m) };
  Sandbox.resizePty(ws, 120, 40);
  assert.deepEqual(JSON.parse(sent[0]), { type: "resize", cols: 120, rows: 40 });
  for (const [c, r] of [[0, 24], [80, 0], [70000, 24], [80.5, 24], [-1, 24]]) {
    assert.throws(() => Sandbox.resizePty(ws, c, r), RangeError);
  }
  assert.equal(sent.length, 1);
});
