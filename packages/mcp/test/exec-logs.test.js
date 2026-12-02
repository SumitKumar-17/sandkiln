import { test } from "node:test";
import assert from "node:assert/strict";
import { collectLogs, parseExitNotice } from "../dist/exec-logs.js";

/** A scripted socket: `frames` are delivered on the next tick, then optionally a close. */
function fakeSocket(frames, { close = false } = {}) {
  const listeners = { message: [], close: [], error: [] };
  const ws = {
    binaryType: "",
    closed: false,
    addEventListener: (type, fn) => listeners[type].push(fn),
    close() {
      ws.closed = true;
    },
  };
  setTimeout(() => {
    for (const data of frames) for (const fn of listeners.message) fn({ data });
    if (close) for (const fn of listeners.close) fn();
  }, 0);
  return ws;
}

const bytes = (s) => new TextEncoder().encode(s).buffer;

test("parseExitNotice reads the daemon's final notice and ignores other text", () => {
  assert.equal(parseExitNotice("[process exited with code 0]\n"), 0);
  assert.equal(parseExitNotice("[process exited with code -1]"), -1);
  assert.equal(parseExitNotice("[history truncated]"), undefined);
});

test("stops at the exit notice with the output and code", async () => {
  const ws = fakeSocket([bytes("hello\n"), bytes("world\n"), "[process exited with code 3]\n"]);
  const r = await collectLogs(ws, { waitMs: 5000, maxBytes: 1000 });
  assert.equal(r.stoppedBy, "exit");
  assert.equal(r.exitCode, 3);
  assert.equal(r.output, "hello\nworld\n");
  assert.ok(ws.closed);
});

test("returns after the wait for a process that keeps running", async () => {
  const ws = fakeSocket([bytes("tick\n")]);
  const r = await collectLogs(ws, { waitMs: 30, maxBytes: 1000 });
  assert.equal(r.stoppedBy, "wait_elapsed");
  assert.equal(r.exitCode, undefined);
  assert.equal(r.output, "tick\n");
  assert.ok(ws.closed);
});

test("a multi-byte character split across frames is decoded whole", async () => {
  const all = new TextEncoder().encode("é!");
  const ws = fakeSocket([all.slice(0, 1).buffer, all.slice(1).buffer, "[process exited with code 0]\n"]);
  const r = await collectLogs(ws, { waitMs: 5000, maxBytes: 1000 });
  assert.equal(r.output, "é!");
});

test("notices are kept apart from output", async () => {
  const ws = fakeSocket(["[earlier output was dropped]\n", bytes("x"), "[process exited with code 0]\n"]);
  const r = await collectLogs(ws, { waitMs: 5000, maxBytes: 1000 });
  assert.deepEqual(r.notices, ["[earlier output was dropped]"]);
  assert.equal(r.output, "x");
});

test("a closed connection without an exit notice reports closed", async () => {
  const ws = fakeSocket([bytes("partial")], { close: true });
  const r = await collectLogs(ws, { waitMs: 5000, maxBytes: 1000 });
  assert.equal(r.stoppedBy, "closed");
  assert.equal(r.exitCode, undefined);
});

test("reading stops at the byte cap", async () => {
  const ws = fakeSocket([bytes("a".repeat(600)), bytes("b".repeat(600)), bytes("c".repeat(600))]);
  const r = await collectLogs(ws, { waitMs: 5000, maxBytes: 1000 });
  assert.equal(r.stoppedBy, "byte_cap");
  assert.equal(r.receivedBytes, 1200);
});
