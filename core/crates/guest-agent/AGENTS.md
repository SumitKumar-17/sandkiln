# AGENTS.md — sandkiln-guest-agent

Read root `AGENTS.md` first.

## What this crate is

A ~1MB static binary running *inside* every microVM, as a systemd
service by default or as the guest's PID 1 in an init-mode image (see
`init/`), listening on four vsock ports: `AGENT_PORT` (request/response —
exec, file ops, chmod/chown/mkdir/rename/copy/symlink/readlink/truncate),
`PTY_PORT` (interactive shell, long-lived, drops to raw bytes after one
handshake — see `pty.rs`), `EXEC_STREAM_PORT` (streamed background exec,
long-lived but stays framed the whole time — see `exec_stream.rs`),
`TUNNEL_PORT` (local tunnel — see `tunnel.rs`, the one port this crate
*dials out on* instead of listening, per `TUNNEL_PORT`'s own doc
comment). The only code that runs inside the guest; everything else is
host-side.

Built for `x86_64-unknown-linux-musl` (static, no glibc-version
dependency). Size-optimized in the workspace root `Cargo.toml` since it
ships inside every rootfs image.

## Files

- **`main.rs`** — when `getpid() == 1` hands off to `init::run`, otherwise
  runs the agent directly (`run_agent`). Three listener loops. `AGENT_PORT`: accept, read framed
  messages in a loop, dispatch to `handler::handle`, write response,
  repeat until disconnect. `PTY_PORT`/`EXEC_STREAM_PORT`: accept and spawn
  a thread per session (`pty::handle_connection`/
  `exec_stream::handle_connection`) so a long session never blocks the
  next `accept()`.
- **`init/`** — init mode (the agent as PID 1). `mod.rs` selects by
  `getpid() == 1` only (a stray local run can never mount over a host);
  `setup.rs` mounts `/proc /sys /dev/pts /dev/shm /run /tmp` and cgroup2,
  makes the `/dev/fd`/`stdin`/`stdout`/`stderr` links, sets the hostname,
  brings `lo` up, sets `RLIMIT_NOFILE` and disables Ctrl-Alt-Del's instant
  reset; `environment.rs` resets the environment to what the systemd service had: `PATH`, and the image's own locale
  (`/etc/locale.conf`, then `/etc/default/locale`) with `C.UTF-8` only when the image has none;
  `supervisor.rs` forks the agent as a child, reaps with
  `waitpid(-1)`, restarts the agent with capped backoff if it dies, and on
  SIGTERM/SIGINT/SIGUSR1/SIGUSR2 syncs and restarts the guest (Firecracker
  exits on reset). The agent is a child, not PID 1 itself, so the reaper
  never steals exit statuses from the agent's own `Command`/`forkpty`
  children. The network interface is still set by the kernel `ip=` argument.
- **`fixup.rs`** — `Request::ResumeFixup`: mixes host entropy into the kernel pool (`RNDADDENTROPY`), forces a reseed and sets the wall clock, so clones of one snapshot differ.
- **`handler.rs`** — each `Request` variant, as thin wrappers over
  `std::process::Command`/`std::fs` plus one raw `libc::chown` (std has
  no equivalent; `libc` over `nix` for one syscall). No path validation
  of any kind, deliberately — the guest agent is a dumb executor, a path
  is scoped to whatever it resolves to inside that one microVM's own
  filesystem regardless. `spawn_failure` is the one place that maps a failed
  spawn to the shell convention (127 not found, 126 not executable, with a
  shell-style line); exec, `bounded_exec` (via `Outcome::SpawnFailed`),
  `exec_stream` and the `pty` shell all use it, and anything it does not
  recognise stays an error.
- **`bounded_exec.rs`** — `Request::Exec` with `timeout_secs`: runs the command
  in its own process group (`process_group(0)`), drains stdout and stderr on
  their own threads into shared buffers, and enforces one deadline over three
  completion events (child reaped, both pipes at EOF) with `recv_timeout`. On
  expiry: SIGTERM the group, wait up to 2s for the leader, SIGKILL the group
  unconditionally, then wait up to 2s for the pipes, and return what was
  captured (`Outcome::TimedOut`). A process that left the group (`setsid`) can
  keep a pipe open past that, so the return does not wait for it. The no-limit
  path stays `Command::output` in `handler.rs`, untouched. Unit-tested on the
  host with real `sh`/`sleep` children (grandchild, TERM-ignoring, chatty).
- **`pty.rs`** — read `PtyHandshake`, `forkpty(2)` a shell sized to it
  (via `nix`), shovel bytes between the vsock connection and pty master
  on two threads until either side ends. See the hangup gotcha below.
- **`exec_stream.rs`** — read `ExecStreamHandshake`, spawn with
  stdout/stderr piped (no pty), fan both pipes into one channel so only
  the connection thread writes framed `ExecStreamEvent`s (no writer
  synchronization needed), wait for the child only after both pipes hit
  EOF (waiting first risks deadlocking on a full pipe buffer), send one
  final `Exit`.
- **`sessions.rs`** — registry of live streamed-exec and PTY sessions by the
  daemon-given session id: `signal` (`killpg`, `ESRCH` counts as success),
  `write_stdin` (bounded channel to a writer thread, so a process that never reads
  gives a "buffer is full" error instead of blocking the one-request-at-a-time agent
  port) and `resize` (`TIOCSWINSZ` on a dup of the pty master). `Registration`
  removes on drop. `exec_stream.rs` now spawns in its own process group, enforces
  `timeout_secs` (SIGTERM, grace, SIGKILL) and reports `128 + signal`; `run_session`
  is generic over the writer so it is tested without vsock.
- **`tunnel.rs`** — local tunnel: `start(tunnel_id, guest_port)` binds a
  `TcpListener` on `127.0.0.1:guest_port` and accepts in the background;
  each accepted connection dials `TUNNEL_PORT` (`VsockStream::
  connect_with_cid_port(VMADDR_CID_HOST, ...)`), sends one framed
  `TunnelOpen`, then shovels bytes until either side ends — same
  `try_clone()`-on-one-socket hangup hazard and `shutdown(Shutdown::Both)`
  fix as `pty.rs`'s `shovel_bytes`. `stop(tunnel_id)` sets a flag and
  connects to the listener itself to unblock its `accept()` (std has no
  other way to cancel a blocking accept). A process-wide registry
  (`OnceLock<Mutex<HashMap<...>>>`) tracks active tunnels by id.

## Building

```
cargo build --release -p sandkiln-guest-agent --target x86_64-unknown-linux-musl
```
On the remote dev box (needs the musl target + `musl-tools`).

## Getting a change into a real microVM

Building isn't enough — it has to be baked into a rootfs image.
`scripts/dev.sh inject-agent [rootfs-path]` does build-then-inject in one
command (defaults to `SANDKILN_BASE_ROOTFS`) — safer than the two steps
separately (a wrong-image injection happened once during development):
```
sudo bash images/inject-agent.sh \
  core/target/x86_64-unknown-linux-musl/release/sandkiln-agent \
  <path-to-rootfs.ext4>
```
Mounts the image, copies the binary to `/usr/local/bin/`, enables the
systemd service. With `--init` it instead points `/sbin/init` at the agent
(systemd stays as `/sbin/init.systemd`): run it on a copy of an image to get
an opt-in init-mode image. `SANDKILN_BASE_ROOTFS` must point at whatever you
injected into, or the daemon keeps booting the old image.

## Non-obvious things

- No error recovery inside a connection — a bad frame or serialize
  failure just ends that connection, deliberately, rather than resyncing.
- Runs as a regular systemd service by default — don't assume init
  semantics in the request handlers. Only `init/` may assume it is PID 1,
  and only after `is_init_process()`.
- A capability needing more system access here should assume Firecracker
  jailer hardening (see root `ROADMAP.md`) will eventually restrict it —
  don't build in an unrestricted-root assumption.
- **`pty.rs`'s two vsock handles are `try_clone()`d, dup'd fds on one
  socket, not two connections** — dropping one doesn't close it, so a
  blocked read on the other would wait forever. `shovel_bytes` handles
  both hangup directions explicitly: the pty-output thread calls
  `shutdown(Shutdown::Both)` on shell exit; the vsock-input side sends
  the child `SIGHUP` (same as a real terminal) if it ends first. This was
  a real 10-second-hang bug, only ever caught via a live CLI test.
  `tunnel.rs`'s `relay` function applies the identical `shutdown(Shutdown::Both)`
  pattern proactively (no process to `SIGHUP` here, just two plain
  sockets) — built in from the start, not found the hard way twice.

## Verifying a change

Compiling isn't proof — needs the full build → inject into a fresh
rootfs copy → boot → talk over vsock loop (root `AGENTS.md`).
