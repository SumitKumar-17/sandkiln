/** Bounded collection of a background exec session's output.
 *
 * The daemon serves a session's log as a WebSocket that replays everything
 * captured so far and then live-tails until the process exits. A tool call has
 * to return, so this reads for at most `waitMs` (or until the exit notice) and
 * hands back what it saw. Pure over a minimal socket interface so the framing
 * and the stop conditions are unit-tested without a daemon. */

/** The part of a WebSocket this module uses; the global one satisfies it. */
export interface LogSocket {
  binaryType: string;
  addEventListener(type: "message", listener: (event: { data: unknown }) => void): void;
  addEventListener(type: "close" | "error", listener: () => void): void;
  close(): void;
}

export interface CollectedLogs {
  /** Process output (stdout and stderr interleaved, as the guest wrote it), UTF-8 decoded. */
  output: string;
  /** Daemon notices such as a truncated-history warning, one per text frame. */
  notices: string[];
  /** The exit code, once the process has ended and the daemon said so. */
  exitCode: number | undefined;
  /** Why reading stopped. */
  stoppedBy: "exit" | "closed" | "wait_elapsed" | "byte_cap";
  /** Bytes of output received before the cut (equals the output size unless `byte_cap`). */
  receivedBytes: number;
}

const EXIT_NOTICE = /^\[process exited with code (-?\d+)\]/;

/** Exit code from the daemon's final notice, or undefined for any other text. */
export function parseExitNotice(text: string): number | undefined {
  const match = EXIT_NOTICE.exec(text);
  return match ? Number(match[1]) : undefined;
}

export function collectLogs(ws: LogSocket, opts: { waitMs: number; maxBytes: number }): Promise<CollectedLogs> {
  ws.binaryType = "arraybuffer";
  return new Promise((resolve) => {
    const chunks: Uint8Array[] = [];
    const notices: string[] = [];
    let received = 0;
    let exitCode: number | undefined;
    let done = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const finish = (stoppedBy: CollectedLogs["stoppedBy"]) => {
      if (done) return;
      done = true;
      clearTimeout(timer);
      try {
        ws.close();
      } catch {
        // already closing
      }
      // Decode once over the joined bytes so a multi-byte character split across frames survives.
      const output = Buffer.concat(chunks).toString("utf8");
      resolve({ output, notices, exitCode, stoppedBy, receivedBytes: received });
    };

    timer = setTimeout(() => finish("wait_elapsed"), opts.waitMs);
    ws.addEventListener("message", (event) => {
      if (done) return;
      const data = event.data;
      if (typeof data === "string") {
        const code = parseExitNotice(data);
        if (code !== undefined) {
          exitCode = code;
          finish("exit");
        } else {
          notices.push(data.trim());
        }
        return;
      }
      const bytes =
        data instanceof ArrayBuffer
          ? new Uint8Array(data)
          : ArrayBuffer.isView(data)
            ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
            : new Uint8Array();
      chunks.push(bytes);
      received += bytes.length;
      if (received >= opts.maxBytes) finish("byte_cap");
    });
    ws.addEventListener("close", () => finish("closed"));
    ws.addEventListener("error", () => finish("closed"));
  });
}
