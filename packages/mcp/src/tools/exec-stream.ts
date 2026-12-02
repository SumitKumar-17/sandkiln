/** Background command tools: start, read output, list, signal and feed stdin.
 * They mirror the SDK's exec-stream methods. Live PTY resize is not here: an
 * MCP call has no interactive terminal session to resize. */

import type { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import { z } from "zod";
import { ToolFailure } from "../errors.js";
import { collectLogs, type LogSocket } from "../exec-logs.js";
import { truncateText } from "../truncate.js";
import { attach, defineTool, type ToolContext } from "./register.js";

/** Longest a background process may be limited to, matching the daemon (7 days). */
export const MAX_BACKGROUND_TIMEOUT_S = 604800;
export const MAX_LOG_WAIT_S = 60;
/** Raw output read per logs call, so a chatty process cannot balloon memory before truncation. */
const LOG_READ_CAP_BYTES = 4 * 1024 * 1024;

const sandboxId = z.string().min(1).describe("Sandbox id from sandbox_create.");
const sessionId = z.string().min(1).describe("Session id from sandbox_exec_start.");

export function registerExecStreamTools(server: McpServer, ctx: ToolContext): void {
  defineTool(
    server,
    ctx,
    "sandbox_exec_start",
    {
      title: "Start background command",
      description:
        "Start a long-running command in a sandbox and return immediately with a session_id. The command is executed directly, not through a shell (use sh -c for pipes). " +
        "Read its output with sandbox_exec_logs, stop it with sandbox_exec_kill. Set timeout_seconds to have the sandbox kill it automatically, and stdin=true to feed it input with sandbox_exec_stdin. " +
        "Sessions are lost when the sandbox is snapshotted, resumed or forked.",
      inputSchema: {
        sandbox_id: sandboxId,
        command: z.string().min(1).describe("Executable to run, for example python3 or sh."),
        args: z.array(z.string()).default([]).describe("Arguments, one array element each."),
        env: z.record(z.string(), z.string()).optional().describe("Extra environment variables for this command only."),
        timeout_seconds: z
          .number()
          .int()
          .min(1)
          .max(MAX_BACKGROUND_TIMEOUT_S)
          .optional()
          .describe("Kill the command and its child processes after this long (SIGTERM, then SIGKILL 2 s later). No limit when omitted."),
        stdin: z.boolean().default(false).describe("Give the command a stdin pipe for sandbox_exec_stdin. Off: it reads /dev/null."),
      },
      annotations: { title: "Start background command", readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: true },
    },
    async (a) => {
      const id = await attach(ctx, a.sandbox_id).execStream(a.command, a.args, {
        ...(a.env ? { env: a.env } : {}),
        ...(a.timeout_seconds !== undefined ? { timeoutSeconds: a.timeout_seconds } : {}),
        ...(a.stdin ? { stdin: true } : {}),
      });
      return { session_id: id };
    },
  );

  defineTool(
    server,
    ctx,
    "sandbox_exec_list",
    {
      title: "List background commands",
      description: "List the background command sessions of a sandbox, running or finished, with exit code, whether the sandbox killed it at its time limit, and whether it accepts stdin.",
      inputSchema: { sandbox_id: sandboxId },
      annotations: { title: "List background commands", readOnlyHint: true, openWorldHint: false },
    },
    async (a) => {
      const sessions = await attach(ctx, a.sandbox_id).listExecStreams();
      return {
        count: sessions.length,
        sessions: sessions.map((s) => ({
          session_id: s.id,
          command: s.command,
          args: s.args,
          started_at: s.startedAt.toISOString(),
          running: s.exitCode === null,
          exit_code: s.exitCode,
          timed_out: s.timedOut,
          stdin: s.stdin,
        })),
      };
    },
  );

  defineTool(
    server,
    ctx,
    "sandbox_exec_logs",
    {
      title: "Read background command output",
      description:
        "Read the output of a background command: everything captured since it started (stdout and stderr interleaved), then wait up to wait_seconds for more. " +
        "Returns as soon as the command exits. running=true means it is still going; call again to read more, the whole history is replayed each time. " +
        "Output beyond the size cap keeps its head and tail with a note in between. Needs a runtime with a global WebSocket (Node 22 or newer).",
      inputSchema: {
        sandbox_id: sandboxId,
        session_id: sessionId,
        wait_seconds: z
          .number()
          .min(0)
          .max(MAX_LOG_WAIT_S)
          .default(2)
          .describe("How long to wait for new output or the exit, after the history has been read. 0 returns what is captured right now."),
      },
      annotations: { title: "Read background command output", readOnlyHint: true, openWorldHint: false },
    },
    async (a) => {
      const sandbox = attach(ctx, a.sandbox_id);
      if (typeof WebSocket === "undefined") {
        throw new ToolFailure(
          "internal",
          "this runtime has no global WebSocket, which reading background output needs",
          "Run sandkiln-mcp on Node.js 22 or newer.",
        );
      }
      const session = (await sandbox.listExecStreams()).find((s) => s.id === a.session_id);
      if (!session) {
        throw new ToolFailure(
          "not_found",
          `no background session ${a.session_id} in sandbox ${a.sandbox_id}`,
          "Call sandbox_exec_list to see its sessions; they are lost across snapshot, resume and fork.",
        );
      }
      const logs = await collectLogs(sandbox.attachLogs(a.session_id) as unknown as LogSocket, {
        waitMs: Math.round(a.wait_seconds * 1000),
        maxBytes: LOG_READ_CAP_BYTES,
      });
      const out = truncateText(logs.output, ctx.config.maxOutputBytes);
      const exited = logs.exitCode !== undefined || session.exitCode !== null;
      return {
        running: !exited,
        exit_code: logs.exitCode ?? session.exitCode,
        timed_out: session.timedOut,
        output: out.text,
        output_truncated: out.truncated || logs.stoppedBy === "byte_cap",
        output_total_bytes: out.totalBytes,
        notices: logs.notices,
      };
    },
  );

  defineTool(
    server,
    ctx,
    "sandbox_exec_kill",
    {
      title: "Stop background command",
      description:
        "Signal a background command's whole process group, wait for it to end and, if a catchable signal is ignored, follow with SIGKILL after grace_seconds. " +
        "Safe to repeat: a command that already ended reports signaled=false. Returns whether it exited and its exit code (143 for SIGTERM, 137 for SIGKILL).",
      inputSchema: {
        sandbox_id: sandboxId,
        session_id: sessionId,
        signal: z.enum(["term", "kill", "int", "hup"]).default("term").describe("Signal to send."),
        grace_seconds: z
          .number()
          .int()
          .min(0)
          .max(60)
          .optional()
          .describe("Seconds to wait for a clean exit before SIGKILL (default 2; 0 never escalates). Ignored for kill."),
      },
      annotations: { title: "Stop background command", readOnlyHint: false, destructiveHint: true, idempotentHint: true, openWorldHint: false },
    },
    async (a) => {
      const r = await attach(ctx, a.sandbox_id).killExecStream(a.session_id, {
        signal: a.signal,
        ...(a.grace_seconds !== undefined ? { graceSeconds: a.grace_seconds } : {}),
      });
      return {
        signal: r.signal,
        signaled: r.signaled,
        escalated: r.escalated,
        exited: r.exited,
        exit_code: r.exitCode,
        timed_out: r.timedOut,
      };
    },
  );

  defineTool(
    server,
    ctx,
    "sandbox_exec_stdin",
    {
      title: "Send input to background command",
      description:
        "Write text to the stdin of a background command started with stdin=true (add your own newline). close=true then closes the pipe so the program sees end of input; " +
        "text may be omitted with close=true to only close. At most 1 MiB per call. A command that is not reading and has a full buffer answers rate_limited: read its output or wait, then retry.",
      inputSchema: {
        sandbox_id: sandboxId,
        session_id: sessionId,
        text: z.string().optional().describe("UTF-8 text to write as is."),
        close: z.boolean().default(false).describe("Close stdin after writing."),
      },
      annotations: { title: "Send input to background command", readOnlyHint: false, destructiveHint: false, idempotentHint: false, openWorldHint: false },
    },
    async (a) => {
      if (a.text === undefined && !a.close) {
        throw new ToolFailure("invalid_request", "nothing to do: give text, close=true, or both");
      }
      const sandbox = attach(ctx, a.sandbox_id);
      let written = 0;
      if (a.text !== undefined) {
        written = await sandbox.writeExecStreamStdin(a.session_id, a.text, { close: a.close });
      } else {
        await sandbox.closeExecStreamStdin(a.session_id);
      }
      return { bytes_written: written, closed: a.close };
    },
  );
}
