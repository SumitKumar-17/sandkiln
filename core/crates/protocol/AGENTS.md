# AGENTS.md — sandkiln-protocol

Read root `AGENTS.md` first.

## What this crate is

The wire format shared by the host (`sandkiln-vmm`) and guest
(`sandkiln-guest-agent`) — both depend on it so message shapes and the
vsock port numbers can never silently drift apart.

Dependency-light (`serde` + `serde_json` only), zero knowledge of vsock,
HTTP, or Firecracker — just messages and framing. A networking or
process-related need belongs in `vmm`/`guest-agent`, not here.

## Files

- **`messages.rs`** — `Request`/`Response` enums: `Exec`, `ReadFile`,
  `WriteFile`, `ListDir`, `Chmod`, `Chown`, `Mkdir`, `Rename`, `Copy`,
  `Symlink`, `Readlink`, `Truncate`, plus `DirEntry` (a `ListDir` entry's
  metadata). New operation → new variant here (with a wire-shape test and
  an entry in `every_request_variant_roundtrips`) → implement in
  `guest-agent`'s `handler.rs` → expose via `daemon`'s `http/routes/exec.rs`
  (data transfer) or `http/routes/fs.rs` (filesystem structure).
  `Exec`/`ExecStreamHandshake`'s `env` is already fully resolved by the
  daemon (`routes::exec::resolve_env`) before it reaches this crate — no
  sandbox-level/call-level distinction here, just one final map.
  `Exec`'s optional `timeout_secs` (omitted from the wire when `None`, so a
  request without a limit is unchanged, and an agent that predates it ignores
  it) makes the guest enforce the limit and answer `Response::TimedOut {
  stdout, stderr }` instead of `Exec` — a separate variant, not a flag, since
  there is no exit code and an `Exec` consumer can never mistake a killed
  command for a finished one.
  Also defines `PtyHandshake { cols, rows, session_id? }` (not a `Request`/`Response`
  variant — a PTY session isn't request/response shaped; one framed
  handshake, then raw bytes, see `guest-agent`'s `pty.rs` and `daemon`'s
  `http/routes/pty.rs`) and `ExecStreamHandshake { command, args, env, session_id?, timeout_secs?, stdin? }`
  (every field after `env` is omitted from the wire when unset, so an older agent sees
  what it always did) + `Request::SessionSignal`/`SessionStdin`/`ResizePty` and
  `SessionSignal` (term, kill, int, hup) for process control, + `ExecStreamEvent` (`Stdout`/`Stderr`/`Exit`, internally tagged like
  `Response`) for `EXEC_STREAM_PORT` — framing never stops here, a
  structured exit code is part of the contract (see `exec_stream.rs` /
  `http/routes/logs.rs`). Also defines `Request::StartTunnel { tunnel_id,
  guest_port }`/`StopTunnel { tunnel_id }` (plain request/response over
  `AGENT_PORT`, for the local tunnel feature) and `TunnelOpen { tunnel_id,
  conn_id }` (the one framed handshake a guest-initiated `TUNNEL_PORT`
  connection sends — see `TUNNEL_PORT`'s own doc comment).
- **`framing.rs`** — length-prefixed framing (4-byte LE length + payload),
  not newline-delimited, so binary file content can never be
  misinterpreted as a frame boundary. Also what frames `PtyHandshake`/
  `TunnelOpen`, the only framed messages on `PTY_PORT`/`TUNNEL_PORT`.
- **`lib.rs`** — re-exports, `AGENT_PORT`/`PTY_PORT`/`EXEC_STREAM_PORT`/
  `TUNNEL_PORT`, and `encode_*`/`decode_*` helpers keeping `serde_json` an
  implementation detail. `TUNNEL_PORT` is the one deliberate exception to
  this protocol's universal "host connects in, guest only listens" rule —
  see its own doc comment for why and how (Firecracker's guest-initiated-
  connection mechanism, a `<uds_path>_<port>` listener, not the
  `CONNECT <port>` handshake the other three ports use).

## Changing the protocol

Both `guest-agent` and `vmm`/`daemon` need rebuilding and
redeploying together — no version negotiation. A new variant needs both
crates' `match` statements updated (`handler.rs`; `http/routes/exec.rs`/
`http/routes/fs.rs`) — the compiler catches missing arms only if you actually
rebuild both sides.

## Verifying a change

No live-testable behavior here (types + pure framing) — `cargo
build`/`clippy -p sandkiln-protocol` on the remote dev box is the bar. A
behavioral change needs the full guest-agent + daemon live-boot
verification (root `AGENTS.md`).
