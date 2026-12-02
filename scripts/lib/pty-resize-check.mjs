#!/usr/bin/env node
// Helper for scripts/integration-tests/37-exec-stream-control.sh -- like
// pty-check.mjs, because bash+curl has no good way to drive a WebSocket.
// Opens a real PTY session, checks the shell sees the size it was opened
// with, sends the resize control frame, and checks the shell now sees the new
// size and was sent SIGWINCH. Exits 0 when all of that held, 1 otherwise.

const [base, sandboxId, token] = process.argv.slice(2);
if (!base || !sandboxId) {
  console.error("usage: pty-resize-check.mjs <base-url> <sandbox-id> [token]");
  process.exit(2);
}

const url = new URL(`${base.replace(/^http/, "ws")}/sandboxes/${encodeURIComponent(sandboxId)}/pty`);
url.searchParams.set("cols", "80");
url.searchParams.set("rows", "24");
if (token) url.searchParams.set("token", token);

const ws = new WebSocket(url);
ws.binaryType = "arraybuffer";
let received = "";
ws.addEventListener("message", (event) => {
  received += event.data instanceof ArrayBuffer ? Buffer.from(event.data).toString("utf8") : String(event.data);
});

const fail = (message) => {
  console.error(`${message} (received so far: ${JSON.stringify(received.slice(-400))})`);
  process.exit(1);
};
setTimeout(() => fail("timed out"), 20000).unref();

async function until(pattern, what, ms = 8000) {
  const deadline = Date.now() + ms;
  while (Date.now() < deadline) {
    const match = pattern.exec(received);
    if (match) return match;
    await new Promise((r) => setTimeout(r, 50));
  }
  return fail(`did not see ${what}`);
}

await new Promise((resolve, reject) => {
  ws.addEventListener("open", resolve);
  ws.addEventListener("error", () => reject(new Error("WebSocket error")));
});

// The typed command is echoed back with `$(` still in it, so only the shell's
// own output carries digits after `SZ:`.
ws.send(Buffer.from("echo SZ:$(stty size | tr ' ' x)\n"));
const opening = await until(/SZ:(\d+)x(\d+)/, "the opening terminal size");
if (opening[1] !== "24" || opening[2] !== "80") fail(`opened at ${opening[1]}x${opening[2]} rows by cols, expected 24x80`);

ws.send(Buffer.from("trap 'echo GOT_$((1+1))_WINCH' WINCH\n"));
await new Promise((r) => setTimeout(r, 300));
received = "";

// A text frame, which the daemon recognises as a control message.
ws.send(JSON.stringify({ type: "resize", cols: 120, rows: 40 }));
await until(/GOT_2_WINCH/, "SIGWINCH reaching the shell after the resize");

received = "";
ws.send(Buffer.from("echo SZ:$(stty size | tr ' ' x)\n"));
const resized = await until(/SZ:(\d+)x(\d+)/, "the terminal size after the resize");
if (resized[1] !== "40" || resized[2] !== "120") fail(`resized to ${resized[1]}x${resized[2]} rows by cols, expected 40x120`);

// Text that merely looks a little like a control frame is still input.
received = "";
ws.send('{"type":"not-a-resize"}\n');
await until(/not-a-resize/, "an ordinary JSON-looking text frame echoed as input");

ws.send(Buffer.from("exit\n"));
console.log("PTY resize verified: 24x80 at open, SIGWINCH and 40x120 after the resize frame");
process.exit(0);
