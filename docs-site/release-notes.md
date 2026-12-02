---
title: Changelog
description: Every real change, nothing rounded up, across the daemon, the clients and the docs.
---

Tracks notable changes across the whole project (daemon, core crates,
clients). The JS/TS SDK is published as [`sandkiln` on
npm](https://www.npmjs.com/package/sandkiln), the CLI as
[`sandkiln-cli`](https://www.npmjs.com/package/sandkiln-cli) (installs
the `kiln` command), and the Python SDK as [`sandkiln` on
PyPI](https://pypi.org/project/sandkiln/) — each versioned
independently, since a Python-only or CLI-only change doesn't require
bumping the others. The daemon and core crates don't have their own
release yet; where a change only affects one of those, it's called out
explicitly instead of implying it shipped to a package registry. Format
loosely follows [Keep a Changelog](https://keepachangelog.com/).

## Density benchmark and the real cost of an idle sandbox — 2026-12-02

Nothing measured what an idle sandbox costs the host, and the docs said a warm pool entry was a full 512 MiB.

### Added
- `examples/benchmark-suite --only density` (opt-in; root on the daemon's host, default pool off): host memory per idle sandbox cold, after churn and resumed, sandboxes per GiB, `fit_in_gib` with the tap and address limits, disk of suspended sandboxes, wake latency, and the disk and CPU cost of a warm pool entry. Committed result `results/2026-12-02-density-i9-13900K.json`; the generated performance page and README speed block carry it.

### Measured
- Cold 91.7 MiB, resumed 48.8 MiB (9.8 private), a guest that wrote and freed 200 MiB keeps all of it resident (292.9 MiB). A warm pool entry has no process and is 92.3 MiB on disk (512 MiB apparent). The "512 MiB" statements in the configuration page, the engineering post and the benchmarks page were corrected. See [benchmarks](https://github.com/SumitKumar-17/sandkiln/blob/main/docs/benchmarks.md).

## Stale egress chains removed at daemon start — 2026-12-02

A daemon that died hard (`SIGKILL`, a panic) left every per-sandbox egress chain and its `FORWARD` jump in the kernel. The jump is keyed by guest IP, so the next sandbox to be leased that address was filtered by a dead sandbox's policy.

### Fixed
- The daemon removes every `SK-EG-*` chain and every `FORWARD` jump into one before it starts accepting requests, and logs how many it removed ([finding 36](https://github.com/SumitKumar-17/sandkiln/blob/main/docs/findings.md)). `scripts/restart-test.sh` gained a hard-crash section that checks it with three `deny_all` sandboxes. An orphaned Firecracker process loses its egress policy with its chain; clear orphans as before.

## Firecracker version in `/status` — 2026-12-02

Which Firecracker a daemon drives decides which snapshots it can restore (one minor version), but the only way to see it was the daemon log.

### Added
- `GET /status` carries `firecracker_version` (`v1.18.0`, read from the binary at startup, `null` if it could not be queried). JS/TS SDK `DaemonStatus.firecrackerVersion`, Python `DaemonStatus.firecracker_version` (both absent on an older daemon), and `kiln status` prints it in its first line. Integration topic `27-status` checks the shape.

## MCP server: background commands — 2026-12-02

An agent using `sandkiln-mcp` could only run a command to completion. It could not start a server, watch its output, feed it input or stop it.

### Added
- `sandbox_exec_start` (with `timeout_seconds` and `stdin`), `sandbox_exec_list`, `sandbox_exec_logs`, `sandbox_exec_kill` and `sandbox_exec_stdin`, mirroring the SDK's exec-stream methods. `sandbox_exec_logs` replays the captured output, waits up to `wait_seconds` for more and returns as soon as the command exits; its output is bounded like every other tool result. It needs a global `WebSocket` (Node 22 or newer) and says so when missing.
- Live PTY resize is not an MCP tool: a call has no interactive terminal to resize.

## Process control for streamed exec and the PTY — 2026-12-02

A streamed process could not be stopped, fed input or bounded, and a PTY could not be resized after it opened.

### Added
- `DELETE /sandboxes/:id/exec-stream/:session_id[?signal=&grace_secs=]`: signals the session's whole process group (`term`, `kill`, `int`, `hup`), waits for it to end and escalates a catchable signal to SIGKILL after the grace (default 2s). Exit codes follow the shell convention (143, 137). Safe to repeat.
- `POST /sandboxes/:id/exec-stream/:session_id/stdin` (`text` or `data_base64`, `close`) for a session started with `stdin: true`; a process that never reads gets `429` instead of stalling the agent.
- `timeout_secs` on exec-stream start: the guest kills the process group (SIGTERM, then SIGKILL after 2s) and the session ends `timed_out`. Sessions list `timed_out` and `stdin`.
- Live PTY resize: a `{"type":"resize","cols":N,"rows":N}` text frame on the PTY WebSocket resizes the terminal and the shell's foreground programs get SIGWINCH.
- Protocol: `Request::SessionSignal`/`SessionStdin`/`ResizePty`, `SessionSignal`, optional `session_id`/`timeout_secs`/`stdin` on `ExecStreamHandshake`, `session_id` on `PtyHandshake`, `timed_out` on the exit event. All are optional on the wire.
- Guest agent: `sessions.rs` registry (in guest memory, so a snapshot captures it), exec-stream processes in their own process group.
- JS/TS SDK: `execStream` options `timeoutSeconds` and `stdin`, `killExecStream`, `writeExecStreamStdin`, `closeExecStreamStdin`, `Sandbox.resizePty`. Python SDK (sync and async): `exec_stream(timeout=, stdin=)`, `kill_exec_stream`, `write_exec_stream_stdin`, `close_exec_stream_stdin`, `PtySession.resize`, `KillResult`. CLI: `exec-stream --timeout/--stdin`, `kiln sandbox kill`, `kiln sandbox stdin`, and `kiln sandbox pty` forwards terminal resizes.
- Integration topic `37-exec-stream-control` and `scripts/lib/pty-resize-check.mjs`.

### Compatibility
- A guest agent built before this change still runs the new handshake (it ignores the new fields), so an old image keeps working, but its sessions cannot be killed, fed or time-limited, a PTY cannot be resized, and the control requests answer `409` saying the agent predates process control. Rebuild the image with the current agent (`images/inject-agent.sh`) to get the feature.
- A pool snapshot or held snapshot keeps the agent that was running when it was taken, so images and their warm pool entries must be refreshed together.

## Pool claim path: phase metric and concurrent steps — 2026-12-02

### Added
- `claim_phase_duration_ms{phase}` on `/metrics` (`resume`, `health_check`, `egress_apply`, `metadata`, `bookkeeping`, `total`), and a `resume_vm phases` debug event (tap lease, VMM resume, guest fixup).
- `examples/benchmark-suite --egress-deny-cidr CIDR` creates every sandbox with an egress policy.

### Changed
- After the resume, a pool claim runs the health check, the egress apply and the MMDS write at the same time instead of one after another. A failed health check or egress apply still destroys the claimed sandbox and removes any egress chain. Measured: a claim with an egress policy 22.3ms to 19.5ms (client-side `create_to_first_command` 27.1ms to 24.3ms); without a policy 20.3ms to 19.7ms, within the noise. See `docs/benchmarks.md`. The claim's own `resume` step (15ms, 74% of it) is unchanged.

## Signed preview URLs — 2026-12-02

The preview route accepted the master API token as `?token=`, which put a credential that opens the whole API into proxy logs, browser history and referrers.

### Added
- `POST /sandboxes/:id/preview-url` (`{port, ttl_secs?}`) returns a signature, valid for 15 minutes by default and at most 24 hours, bound to one sandbox and one port: HMAC-SHA256 over the sandbox id, port and expiry, keyed from the auth token (nothing stored; rotating the token invalidates all of them). The preview route accepts it as `?sk_sig=`; the daemon strips it before the guest sees the request.
- JS/TS `previewUrl(port, { path, ttlSecs })`, Python `preview_url(port, path, ttl_secs)`, CLI `kiln sandbox preview --ttl`.
- Dependencies `hmac` and `sha2` in the daemon.

### Changed
- **Breaking:** the preview route no longer accepts the master token as `?token=` (`401`); the header still works. A `token` query parameter is now the dev server's own and is forwarded to it.
- **Breaking:** JS/TS `Sandbox.previewUrl()` returns a `Promise<string>`; `AsyncSandbox.preview_url()` is a coroutine. The sync Python `preview_url()` now makes a request. Clients that built `?token=` URLs themselves must use the new endpoint.
- Not changed: the PTY, exec-stream log and tunnel WebSocket routes still take `?token=`.

## Sandbox limits — 2026-12-02

A daemon had no ceiling on how many sandboxes ran or for how long (the tap pool was the only bound).

### Added
- `max_sandboxes` (`SANDKILN_MAX_SANDBOXES`, unset = no limit): a create, resume, fork or checkpoint restore past it is refused with `429` (`sandbox limit reached: ...`). The check counts requests still starting, so concurrent creates cannot overshoot (five racing for one slot: one admitted, four refused). `sandbox_limit_rejections_total` on `/metrics`.
- `max_sandbox_lifetime_secs` (`SANDKILN_MAX_SANDBOX_LIFETIME_SECS`, unset = no limit) and a per-sandbox `max_lifetime_secs` on `POST /sandboxes` and `get-or-create` (never longer than the configured value, `400` for `0`). A background reaper destroys a sandbox that has run that long (nothing is snapshotted); its history row ends as `lifetime_exceeded`. `sandbox_lifetime_expirations_total` on `/metrics`.
- `GET /status` reports `limits`.
- JS/TS SDK: `maxLifetimeSecs` on `create`/`getOrCreate`, `SandkilnSandboxLimitError` (429), `limits` in `getStatus`. Python SDK (sync and async): `max_lifetime_secs`, `SandkilnSandboxLimitError`, `max_sandboxes`/`max_sandbox_lifetime_secs` on the status. CLI: `kiln sandbox create|get-or-create --max-lifetime <seconds>`, a `limits` line in `kiln status`.
- Integration topic `36-sandbox-lifetime` and `scripts/limits-test.sh` (`dev.sh limits-test`), which restarts the daemon with the limits set.
- `AppError::TooManyRequests`, `state/admission.rs`, `lifecycle/lifetime_reaper.rs`.

### Notes
- A lifetime counts from when the VM starts running, so a resumed sandbox gets the configured default again, not its earlier per-request value (the override is not recorded on a snapshot).
- Pool replenishment boots are not counted against `max_sandboxes`.

## Egress safety defaults — 2026-12-02

A sandbox could reach services on the host itself and any link-local address. Evidence and design: `docs/findings.md` finding 35.

### Added
- `egress_safety_defaults` (`SANDKILN_EGRESS_SAFETY_DEFAULTS`, default `true`): always-on chains installed at daemon start. `SK-HARD-DENY` drops `169.254.0.0/16` and the bridge subnet in front of every per-sandbox policy; `SK-INPUT` and `SK-INPUT6` drop everything a sandbox sends to the host except DNS and ping to the gateway, neighbour discovery and replies to host-initiated connections. `false` removes them.
- Integration topic `35-egress-safety-defaults`: from inside sandboxes, a host service is unreachable through the gateway, LAN and IPv6 link-local addresses, with and without an `allow_cidrs` entry naming the host.
- `sandkiln_vmm::network_safety` and `NetworkManager::apply_safety_defaults`.

### Changed
- Every per-sandbox egress chain starts with a jump to `SK-HARD-DENY`, so `allow_cidrs` can no longer open link-local or the bridge subnet.

## Firecracker 1.18.0 and snapshot version records — 2026-12-02

The pinned Firecracker moves from v1.16.1, inside the range of CVE-2026-122192, to v1.18.0. Evidence and the snapshot incompatibility found on the way: `docs/findings.md` finding 34.

### Added
- `install-firecracker.sh` verifies the release tarball against a pinned SHA-256 before extracting it. Another release needs `FIRECRACKER_VERSION` and `FIRECRACKER_SHA256`; a version without a digest is refused.
- Snapshots (held and retired) record `firecracker_version` in `meta.json`. Resume, fork and history restore refuse with `409` when its `major.minor` differs from the running Firecracker's, naming both versions. A snapshot with no recorded version is attempted and a failed load carries a hint.
- `sandkiln_vmm::version`: `query`, `parse`, `check_restore`.
- `restart-test.sh` checks that the version is recorded and that a mismatched snapshot is refused and left in place.

### Changed
- Default Firecracker release v1.16.1 to v1.18.0.
- Snapshots written by v1.16.1 cannot be restored by v1.18.0 (Firecracker reports `bitcode error`). Snapshots on a box that upgrades stay on disk but need the old binary to restore.

## Snapshot take: only the touched pages — 2026-11-25

Taking a snapshot of a cold-booted sandbox writes the pages the guest touched instead of the whole memory file. Suite median for a create, one command and a snapshot: 1781 ms to 546 ms (60 takes each, alternated, pool off); p95 3380 ms to 775 ms. Evidence, levers weighed and not built: `docs/design-notes/snapshot-take-cost.md`.

### Added
- `snapshot_dirty_tracking` (`SANDKILN_SNAPSHOT_DIRTY_TRACKING`, default `true`): VMs boot with Firecracker dirty-page tracking, and `Vm::snapshot` asks a tracked VM for a `Diff` snapshot, which is a complete, sparse memory file for a booted guest. A resumed sandbox is still snapshotted in full. `false` restores full writes. Diff snapshots are a developer preview upstream.
- `snapshot_take_phase_duration_ms{phase}` on `/metrics`: pause, create (Firecracker's write), force_stop, release, persist and total.
- `scripts/snapshot-profile.sh` (`scripts/dev.sh snapshot-profile`): per-step breakdown of a take with medians.
- Integration topic `34-snapshot-memory-integrity`: checksums of guest-only data across a diff take, a fork, a resume and a full take of the resumed sandbox.
- `VmConfig::track_dirty_pages` in `sandkiln-vmm`.

### Changed
- `mem.bin` of a cold-booted sandbox's snapshot is sparse: its apparent size is still the guest's RAM, the allocated size is what the guest touched (92 MiB for a fresh 512 MiB guest).
- The benchmark page gains before/after take scenarios and a create-with-tracking comparison.

## Jailer works — 2026-11-24

Finding 32 is fixed: a jailed sandbox can be created, used and stopped by the unprivileged daemon, which gains no privilege. Design and rejected alternatives: `docs/design-notes/security-hardening.md`.

### Added
- `sandkiln-firecracker-supervisor` (`core/crates/jail-supervisor`, static musl): jailer's exec file. It opens the jail to the shared jail group, runs Firecracker, and kills it when the daemon closes a pipe, so a jailed VM cannot outlive a crashed daemon.
- `jailer_gid` (default 600000) and `jailer_supervisor_bin` settings.
- `scripts/host-setup/prepare-jailer.sh` (jail group, setuid jailer, parent cgroup, chroot base) and an optional group argument to `create-tap-pool.sh` (group-owned taps, which a jailed Firecracker may attach to).
- The daemon removes each VM's cgroup after it exits and sweeps jails left by a previous process at startup.
- Integration topic `10-jailer` also runs two concurrent jailed sandboxes and checks they are separate.

### Changed
- The jailer self-check now runs the supervisor, and also checks the daemon can remove the jail and the cgroup.
- A jailed sandbox's writable rootfs and drives get the jail group with group read-write instead of being world-writable. The pre-existing `jailer_uid_gid_base` now only sizes the uid range; the gid is `jailer_gid`.
- `scripts/setup.sh` builds and installs the supervisor.

### Fixed
- A writable persistent drive on a different filesystem than the jail base directory was silently copied into the jail, losing its writes when the jail was removed. The create now fails with an explanation.

## Jailer: bounded failure and startup self-check — 2026-11-24

Finding 32 (a jailed create hangs) is mitigated, not fixed: the jailer path still cannot create a sandbox, but it now fails fast and says why.

### Added
- `jailer_self_check` (`SANDKILN_JAILER_SELF_CHECK`, default `true`): with the jailer enabled the daemon runs the real jailer once against a throwaway jail at startup and refuses to start when it cannot enter the jail root.
- `JailerIdPool::quarantine`: a uid whose process could not be killed is never handed to another VM.

### Fixed
- A failed jailed boot hung forever: the cleanup `kill()` is refused for a process under another uid and the following `wait()` had no deadline. Teardown waits at most 5 seconds; the jailed API socket wait is 10 seconds and ends early if the jailer process dies; every Firecracker API call during boot has an I/O deadline. The error names the likely cause.

## Init-mode image validation — 2026-11-24

Work to find out whether the init-mode image (agent as PID 1) can become the default. It cannot yet; see the go/no-go list in `docs/design-notes/latency-floor.md`.

### Added
- `images/build-universal-image.sh --agent <binary> [--init]` injects the guest agent as its last step, as a systemd service or as PID 1; `scripts/dev.sh inject-agent --init`.
- Integration topic `32-guest-supervision` (agent restart after `SIGKILL`, zombie reaping with a positive control, `SIGTERM` to PID 1 on init-mode images), and `scripts/restart-test.sh` takes an image and counts only its own daemon's Firecracker children, so it is safe on a box with other daemons.
- Cold-path results for both images, three alternated runs of 20 with the warm pool off, in `examples/benchmark-suite/results/` and on the generated numbers page: 231.7ms against 147.5ms median create to first command (n=60 each).

### Changed
- PID 1 takes `LANG`/`LC_*` from the image's `/etc/locale.conf` or `/etc/default/locale` and falls back to `C.UTF-8`, so an init-mode guest sees the same locale as the systemd one (`init/environment.rs`).

### Fixed
- A sandbox whose guest shuts itself down (`reboot -f`, `kill -TERM 1`) or crashes is cleaned up automatically within about a second instead of staying listed with a dead VM: it leaves `GET /sandboxes`, its tap and address return to the pools, calls to it answer 404, and its history row ends as `vm_exited` (new `EndReason`). `/metrics` gains `sandbox_vm_exits_total`.
- Integration topics 18 and 25 no longer depend on a quiet daemon: the pool topic counts only snapshots tagged with its own pool (the default warm pool's churn leaked into a global diff), and the snapshot-latency check uses a 128 MiB sandbox so background snapshot writes cannot push it over its bound.
- `build-universal-image.sh` failed in debootstrap on an Ubuntu 22.04 host because `/dev` was bind-mounted before it ran; the binds now come after it. `DEBOOTSTRAP_CACHE` keeps packages between retries.
- The universal image's `/etc/resolv.conf` was a dangling symlink into `/run`, so an init-mode guest had no resolver at all (and a systemd one only its fallback servers). It is now a plain file naming the bridge gateway.

### Found, not fixed
- The jailer cannot create a sandbox on a real jailer (finding 32): the unprivileged daemon cannot reach the jailed Firecracker's API socket and `POST /sandboxes` hangs. The jailer docs now say not to use it.
- A guest that shuts itself down leaves its sandbox listed with a dead VM until deleted (finding 33), on both image kinds.

## Exec error clarity — 2026-11-24

Found by running every example. Daemon and guest agent; the SDKs, CLI and MCP server needed no change and gained tests.

### Fixed
- A command that cannot be started is a normal exec result with the shell's exit code, not an HTTP `500` ("unexpected agent response: No such file or directory"): `127` when it is not found, `126` for a directory, a file without the execute bit or an unloadable binary, with a one-line reason on `stderr`. Plain exec, exec with `timeout_secs`, streamed exec (the session's `exit_code` and log) and the PTY shell all follow it; any other spawn error stays an error. Needs a re-injected guest agent.
- `POST /sandboxes/:id/mounts` checks that the sandbox has `rclone` and `/dev/fuse` before it writes anything into the guest, and a `400` names which is missing, instead of a bare "No such file or directory".

### Added
- Integration topic `31-exec-spawn-failure`, guest agent unit tests with real child processes for each mapping, and SDK, Python and CLI tests that a `127`/`126` result is returned (CLI: exits with that code) rather than thrown.

## sandkiln (Python) [0.6.0] — 2026-11-24

Brings the Python SDK level with the JS/TS SDK. Still no runtime dependencies.

### Added
- `Sandbox.pty(cols, rows)` returns a `PtySession` (`send`, `recv(timeout)`, iteration, context manager); `AsyncSandbox.pty()` returns an `AsyncPtySession`. A refused session raises `SandkilnApiError` (`404`, `409`) before any connection is made. Terminal size applies once at open; the daemon has no live resize.
- `exec_stream(command, args, env)`, `list_exec_streams()` (typed `ExecStreamSession`) and `attach_logs(session_id)` (a `LogStream` with `exit_code` and `read_all()` returning a `LogOutput`), sync and async.
- `upload_dir()` / `download_dir()` returning a `TransferResult`, sync and async, with `exclude` and `concurrency`. `download_dir` treats the guest as untrusted: unsafe or duplicate entry names raise `ValueError`, a symlink is only recreated when its target resolves inside the destination (checked against links already on disk, which the JS check does not do), files are written without following links, and setuid/setgid/sticky bits are dropped.
- Tests for framing, masking against the RFC 6455 vectors, message reassembly, the handshake, sync and async round trips against an in-process server, and the transfer safety rules.

### Changed
- The RFC 6455 client is one module (`_ws.py`, with `_ws_async.py` for `asyncio`) shared by the tunnel, the PTY and the log stream, instead of living inside the tunnel. It now reassembles fragmented messages, caps a message at 64 MiB, masks with one integer XOR instead of a byte loop, and turns a handshake rejected by the daemon into a typed `SandkilnApiError` rather than a bare `ConnectionError`.

## sandkiln-run tested on hosted runners — 2026-11-24

### Added
- `.github/workflows/test-action.yml` runs the action on GitHub-hosted runners against a stub daemon (`.github/actions/sandkiln-run/test/stub-daemon.mjs`): success, failing command (exit 3), timeout (124), cleanup recorded by the stub, auth token masking, bad input (exit 2), and a manual cancellation probe. The stub tests the action's wiring, not microVM behaviour.

### Changed
- The action's `cli-version` default is `0.14.0` (was `0.12.0`), and it uses `actions/setup-node@v5`; the example workflows use `actions/checkout@v5` (Node 24 runtimes; v4 raised a deprecation warning on the runner).

### Verified
- A cancelled run still runs the action's final step and destroys the sandbox (plain cancel only). Documented in the action README and the CI integration note.

## Exec timeout that kills the command — 2026-11-24

### Added
- `POST /sandboxes/:id/exec` takes an optional `timeout_secs` (1 to `exec_timeout_secs`, which is also the default; `0` or more than the ceiling is `400`). The guest agent runs the command in its own process group, and at the limit sends the group `SIGTERM`, then `SIGKILL` after a 2 second grace, and reports what it had captured. The daemon answers `504` with `{"timed_out": true, "timeout_secs", "stdout", "stderr"}`. A `504` without `timed_out` is still the daemon giving up waiting (limit plus a 10 second margin, or a guest agent that predates the field, which ignores it and runs unbounded).
- Protocol: `Request::Exec.timeout_secs` (omitted from the wire when unset, so existing requests are byte-identical) and `Response::TimedOut { stdout, stderr }`. The guest agent must be re-injected for the limit to take effect.
- JS SDK `runCommand(..., { timeoutSeconds })` throws `SandkilnExecTimeoutError` (a `SandkilnApiError`, status 504) with `stdout`, `stderr`, `timeoutSeconds`. Python `run_command(..., timeout=)` (sync and async) raises `SandkilnExecTimeoutError` the same way. `kiln sandbox exec --timeout <secs>` prints the partial output and exits 124 like coreutils `timeout`.
- Integration topic `30-exec-timeout`: `sleep 30` with `timeout_secs=2` answers in about 2s and no `sleep` is left in the guest, including the children of a shell.

### Changed
- MCP `sandbox_exec` passes `timeout_seconds` to the daemon instead of abandoning the call client-side; a killed command is a `timeout` tool error whose `details` carry the partial output, and nothing keeps running. `ToolError` gains optional `details`. The internal `withTimeout` helper is gone.
- The GitHub Action runs the job under `timeout --kill-after=10` inside the sandbox (the streamed exec API has no limit of its own), with a client-side backstop 30 seconds longer. Needs `timeout` in the image.
- Without `timeout_secs` an exec is now limited by `exec_timeout_secs` inside the guest too, so a command that outlives it is killed instead of left running after the `504`.

### Not covered
- `exec-stream` has no timeout. A process that calls `setsid` leaves the group and survives the kill.

## Snapshots no longer hold a tap device — 2026-11-24

### Changed
- The pool replenisher wakes immediately when a claim drains a pool or a pool is created (it used to wait for a fixed 2-second tick) and boots up to two instances in parallel. Recorded: with 1.5 s between creates the median create to first command is 27.2 ms; 20 creates back to back are still mostly cold (227.5 ms median).
- **Warm path by default.** `default_warm_count` (default 2) keeps warm instances of the daemon's default shape ready, so a plain `POST /sandboxes` resumes one: create to first command measured 26.4ms against 233.9ms cold (paced, n=20). Set `default_warm_count = 0` to disable. Each warm instance costs a held full-RAM snapshot on disk and a guest address; replenishment pauses when addresses or disk run low. `GET /status` gains `pool_claims`, `/metrics` gains `pool_claims_total{result}`. The benchmark suite gains `--pause-ms`.

### Fixed
- A pool wanting more than one warm instance never got past one: the replenisher consumed its own pool's warm snapshot. Pool claims no longer retain the placeholder as a time-travel checkpoint (it evicted real checkpoints and cost 50-90ms), and a pool-created sandbox starts its own lineage.
- A held snapshot kept its tap device, so with a 32-tap pool the 33rd snapshot made every create fail, and `DELETE /sandboxes/:id` keeps a snapshot by default. The network lease is now two: an IP lease (kept by a snapshot, because the guest's address is frozen in its memory image) and a tap lease (held only by a running VM). Snapshot returns the tap; resume, fork, pool claim and checkpoint restore lease any free tap and repoint the restored interface with Firecracker's `network_overrides`. Held snapshots are now bounded by the sandbox /24 (253 addresses), not the tap pool. Finding 29 in `docs/findings.md`.
- Egress rules follow the guest across a tap change: the per-tap chain is removed when a snapshot is taken and applied to the new tap on resume, fork, claim and restore.

### Changed
- Creating, resuming or forking when every tap is in use is now `503` (retry later) instead of `500`.
- `GET /status`: `tap_pool.in_use` and a new `ip_pool` (`size`, `free`, `held_by_snapshots`), warnings when taps or sandbox IPs run low. `tap_pool` now counts running sandboxes only.
- Restoring a retired checkpoint claims its guest IP atomically from the free pool (a `409` names the holder); the per-tap pending-restore set is gone. A tap name saved by an older daemon in a snapshot's `meta.json` is ignored.

### Added
- Integration topic `29-snapshots-hold-no-taps`: more snapshots than taps, concurrent resumes, fork, and (with `SANDKILN_INTEGRATION_TEST_EGRESS_PROBE_IP`) deny_all after a tap change.

## Guest agent init mode — 2026-11-24

### Added
- The guest agent can run as the guest's PID 1 (`core/crates/guest-agent/src/init/`): mounts the pseudo filesystems, sets the hostname, brings loopback up, reaps orphans, restarts the agent if it dies, and syncs then restarts the guest on SIGTERM. Opt-in per image: `images/inject-agent.sh --init` on a copy of a rootfs, then register it (`kiln image create`). Default images are unchanged. Measured cold create plus first command: median 232ms with systemd, 147ms with init mode (30 sequential creates each); the 110ms goal was not met, the rest is mostly kernel boot. Integration suite 353/353 on the init image. Details in `docs/benchmarks.md`.
- `examples/benchmark-suite --image ID` and `SANDKILN_INTEGRATION_TEST_IMAGE` for the integration suite, to run either against a non-default image.

## Website and docs — 2026-11-24

### Changed
- Two sites only. The website is now a single product page (headline, install command, a real session, links); everything technical moved to the Mintlify docs site, including the 37 engineering posts, which now live under `docs-site/engineering/` in the new Engineering tab. The architecture, performance and roadmap pages were removed from the website: their content is in the docs and `docs/`.
- One brand mark (a kiln arch holding sand grains) used for the README header, docs logo, favicons, website header and social card, all generated by `scripts/dev-tools/make-logo.py`.
- A docs page, `performance/current-numbers`, and the README's speed table are generated from the recorded benchmark results by `scripts/dev-tools/make-benchmark-page.py`, as is the website's figure; `docs-check` fails when any is stale.
- No copies of numbers on the product surfaces: the website computes its figures at build time from the committed benchmark results, and the README carries none. Generated files that remain (logo, favicon, the session image) are checked by `scripts/dev.sh docs-check` for staleness.

## Examples — 2026-11-24

### Added
- `examples/benchmark-suite`: a reproducible client-side benchmark (create,
  first command, exec round trip, snapshot, fork, resume, parallel create)
  with JSON and Markdown output, a `compare` mode that flags regressions, a
  committed sample result, and `scripts/dev.sh bench-suite`.

## GitHub Actions integration — 2026-11-24

### Added
- `.github/actions/sandkiln-run`: a composite action that runs a command in a
  fresh sandbox with the checked-out workspace uploaded, streams output,
  propagates the exit code (124 on timeout, 125 when none was reported), and
  always destroys the sandbox. Guide: [Run CI jobs in a
  sandbox](/guides/run-ci-jobs-in-a-sandbox).
- `examples/github-actions`: a sample project and two workflows (remote
  daemon over HTTPS, self-hosted KVM runner). Verified against a real
  daemon; not yet run on GitHub itself.
- `ci-actions.yml`: `actionlint` over the workflows and an offline test of the
  action's script.

## sandkiln-mcp 0.1.0 — 2026-11-24

### Added
- `packages/mcp`: a Model Context Protocol server over stdio that exposes
  sandboxes to AI agents. Tools: `sandbox_create`, `sandbox_exec`,
  `sandbox_write_file`, `sandbox_read_file`, `sandbox_list_dir`,
  `sandbox_snapshot`, `snapshot_list`, `sandbox_resume`, `sandbox_fork`,
  `sandbox_stop`, `sandbox_list`, `daemon_status`; resources
  `sandkiln://sandboxes` and `sandkiln://status`. Output is size-bounded,
  errors are structured, and sandboxes a session created are destroyed when it
  ends. Reference: [MCP server](/api-reference/mcp/overview).

## Daemon & core — 2026-11-24

### Added
- `GET /status`: one authenticated document with version, uptime, object
  counts, tap devices free, disk headroom for the state and rootfs volumes,
  rootfs clone methods, and plain-language warnings. Integration topic
  `27-status`. Clients: see the SDK and CLI releases below.

### Fixed
- Clones of one snapshot shared a random stream and a resumed clock was stale. The daemon now sends the guest agent a `ResumeFixup` (host entropy, forced reseed, wall clock) after every resume, claim and fork. Re-inject the guest agent into existing images (`scripts/dev.sh inject-agent`).
- A resumed guest could die about 0.5s after resume when it had been paused
  right after boot (the flaky pool claims, finding 20). `Vm::pause` now lets a
  fresh guest run for 500ms first; 0 of 180 early-snapshot resumes failed
  afterwards, against about half before.
- MMDS metadata after a pool claim was never refreshed (Firecracker rejects
  `PUT /mmds/config` on a started VM); it now writes the data only.
- Each VM leaked a tunnel listener thread and file descriptor, which ended in
  "Too many open files"; fixed, and the daemon raises its open-file limit.
- A command silent for more than 3 seconds returned an error after ~6.5s **and
  ran twice**: the 3s control-plane vsock timeout applied to user commands and
  the retry re-sent an already-delivered request. Requests are now retried only
  if they never reached the guest, and user commands use the new
  `exec_timeout_secs` (default 600), returning `504` on expiry.
- One slow command no longer freezes every other sandbox operation (the
  daemon-wide sandbox lock was held across the guest call).
- Snapshot requests dropped from 6.8s to 0.56s: stopping the paused VM no
  longer waits on a guest `sync` that cannot be answered.
- The create path now unwinds the rootfs clone and network lease on every
  failure.
- Bearer-token comparison is constant time.

### Added
- Orderly shutdown: `SIGTERM`/`SIGINT` snapshots every live sandbox before the
  daemon exits (no leaked Firecracker processes; resumable after restart).
  `scripts/restart-test.sh`.
- `sandkiln.toml` config file under env vars, `sandkilnd --check-config`,
  `--print-config`, `--config-reference`; `sandkiln.example.toml`.
- `exec_timeout_secs` setting. Integration topic 25 (long-running commands).
- `retained_checkpoints_max` (default 8): the oldest time-travel checkpoints are
  evicted after each resume so ordinary resumes cannot fill the disk.
- Website: an Engineering section of 24+ posts with diagrams.

### Changed
- Daemon source reorganised into `http/routes`, `lifecycle`, `snapshots` and
  `config` modules. `scripts/setup.sh` writes `sandkiln.toml`; `sandkilnd-ctl.sh`
  validates config before starting; `preflight-check.sh` reads the daemon's
  effective config and checks the base image and `rootfs_dir` share a reflink
  filesystem. `scripts/remote.sh sync` now prunes deleted files.

## Daemon & core — 2026-11-23

### Changed
- Per-sandbox rootfs clones now use a native `FICLONE` reflink
  (`sandkiln_vmm::rootfs`) instead of spawning `cp --reflink=auto`, and
  report whether a reflink or a full copy happened
  (`rootfs_clone_total{method}` on `/metrics`). On an XFS reflink volume a
  cold create fell from ~187ms to ~18ms (clone 128ms to 0.08ms).
- Snapshots and retired checkpoints moved from the OS temp dir to
  `SANDKILN_STATE_DIR` (default `~/sandkiln-tools/state`); rootfs copies to
  `SANDKILN_ROOTFS_DIR`. Snapshots left in the old temp location by earlier
  versions are not migrated.
- Guest DNS forwarder now installs as a systemd service with
  `--bind-dynamic`, fixing a start-order failure and loss after reboot.

### Fixed
- RUSTSEC-2026-0459 (bundled SQLite) via `rusqlite` 0.43; `tokio`/`rustix`
  bumped past unsound-API advisories. `Cargo.lock` is now committed.
- `scripts/remote.sh sync` no longer copies local credential files to the
  dev box.

### Added
- `scripts/host-setup/create-reflink-volume.sh`;
  `SANDKILN_INTEGRATION_TEST_ONLY` topic filter for the integration suite.

## Daemon & core — 2026-10-07

Covers every daemon/`sandkiln-vmm`/`sandkiln-guest-agent`/`sandkiln-protocol`
change since the dated section below. Full narrative in `ROADMAP.md`'s "Dev
servers and live preview" section and the engineering notebook.

### Added
- Local tunnel: a new `TUNNEL_PORT` vsock port, the one deliberate
  exception to this project's "host always connects in" invariant — the
  guest agent dials *out* to the host using Firecracker's guest-initiated-
  connection mechanism (a pre-bound `<uds_path>_<port>` Unix socket, not
  the `CONNECT <port>` handshake the other three ports use). New
  `Request::StartTunnel`/`StopTunnel` (`sandkiln-protocol`), a guest-side
  TCP listener + relay (`sandkiln-guest-agent::tunnel`), a host-side
  acceptor dispatching by `tunnel_id` (`sandkiln-vmm::tunnel`), and
  `POST/DELETE /sandboxes/:id/tunnel` + a multiplexing `GET
  .../tunnel/:tunnel_id/ws` (`sandkiln-daemon::routes_tunnel`). See
  ROADMAP's "Dev servers and live preview" section and the Internals page
  for the full design.

## Daemon & core — 2026-09-16

The daemon and core crates don't have their own release train (see the
note above), so everything below is dated instead of versioned — it
covers every daemon/`sandkiln-vmm`/`sandkiln-store` change since the last
SDK/CLI release (`0.7.0`, 2026-09-08). None of it needed an SDK, CLI, or
package-registry change unless a line says otherwise. Full narrative for
any of this lives in `ROADMAP.md`'s matching section (linked per entry);
this list stays terse on purpose.

### Fixed
- `POST /sandboxes` returning `200` doesn't mean the guest agent is
  listening yet: a cold sandbox's real first `exec` measured
  ~420-460ms (every exec after: ~3-5ms) — a gap no existing benchmark
  caught, since they all stopped at `InstanceStart` succeeding. A
  pre-warmed pool's resumed sandbox pays ~4-18ms instead: a real
  ~25-100x win, not the ~2x previously measured. Also fixed the same
  fixed-sleep bug in `Vm::call`/`open_pty`/`open_exec_stream`'s retry
  loops via one shared `retry_with_backoff` helper. See ROADMAP's
  Benchmarking section.
- `wait_for_socket` polled Firecracker's API socket with a fixed
  `sleep(20ms)` on every single boot; replaced with a real connect-retry.
  `Vm::boot` 34.00ms → ~11.3ms, cold create 167.65ms → ~144ms (~14%
  faster). 300/300 integration suite.
- Corrected two earlier benchmarking conclusions after a full per-phase
  profiling pass: the network lease (~4.4ms) and Firecracker's
  config-PUT calls (~1.6ms) were never the bottleneck, and neither was a
  non-CoW filesystem — the rootfs clone is the actual dominant cost
  (74% of a cold create). A device-mapper/CoW-filesystem layer is no
  longer planned for this reason. See ROADMAP's Benchmarking section for
  the full corrected story.
- `egress::apply` batched from ~9 sequential `iptables` spawns into one
  `iptables-restore` call: ~8.3ms → ~3.1ms average per policy-bearing
  create. New `egress_apply` `CreatePhase` metric makes this cost
  visible going forward.
- `scripts/integration-test.sh`'s topic files now run in parallel
  (default 4 at a time, `SANDKILN_INTEGRATION_TEST_PARALLELISM=1` for
  the old fully-sequential behavior) instead of one shared sourced
  shell — each topic gets its own `WORKDIR`/counters/tracked-resource
  arrays, and the untracked-checkpoint history sweep moved to run once,
  after every topic finishes, instead of once per topic (racing another
  still-running topic's own checkpoints otherwise).
- `sandkiln-store`'s sqlite history write used sqlite's default
  `journal_mode=DELETE`/`synchronous=FULL` (fsyncs twice per write).
  Switched to `journal_mode=WAL`/`synchronous=NORMAL`: an isolated A/B
  on the same disk measured 1897.8µs → 37.1µs mean per write, a ~51x
  cut.

### Added
- Per-phase cold-create timings: `/metrics` gains
  `create_phase_duration_ms{phase="rootfs_clone"|"network_lease"|"setup"|"egress_apply"|"total"}`.
  `scripts/dev-tools/profile-cold-create.sh` drives a repeatable run.
- Streamed background exec sessions (`kiln sandbox exec-stream`/`logs`,
  `Sandbox.execStream()`/`.listExecStreams()`/`.attachLogs()` in the
  JS/TS SDK — not published under a new npm version yet). Any number of
  callers can attach to one running/finished command's output over time,
  each getting a full replay then a live tail. See ROADMAP's "Dev
  servers and live preview" section.
- Remote storage mounts (daemon HTTP API only so far):
  `POST/GET/DELETE /sandboxes/:id/mounts` mounts an S3-compatible bucket
  via `rclone mount` inside the guest. Needed a custom guest kernel
  (`CONFIG_FUSE_FS`, not in Firecracker's stock kernels) and a
  statically-linked `rclone`+`fusermount3` baked into the rootfs. See
  ROADMAP's "Drives and remote storage" section.
- Time-travel restore (daemon HTTP API only so far): `POST
  /snapshots/:id/resume` retires its checkpoint into `GET
  /snapshots/history` instead of deleting it by default, restorable
  again via `POST /snapshots/history/:id/restore`, reclaimable via
  `DELETE /snapshots/history/:id`. Found and fixed a real pre-existing
  bug along the way: `fork` shared its source's rootfs file directly
  instead of a private copy, corrupting state across two *sequential*
  forks of the same snapshot. See ROADMAP's "Persistence and
  snapshotting" section, including the real unbounded-disk-growth cost
  this surfaced.
- Snapshot lineage: `Snapshot.parent_snapshot_id` plus a
  `?parent_snapshot_id=` filter, walking a full resume/fork lineage tree
  in either direction. See ROADMAP's "Persistence and snapshotting"
  section.
- Per-sandbox egress (outbound) policy (daemon HTTP API only so far):
  `egress: {mode, allow_cidrs, deny_cidrs}` on `POST /sandboxes`,
  enforced via one iptables chain per sandbox, deny always beating allow
  by rule order. Survives snapshot/resume/fork. See ROADMAP's "Firewall
  and egress policy" section.
- Tiered idle lifecycle, archive tier: `SANDKILN_ARCHIVE_TIMEOUT_SECS`
  moves a held snapshot's memory/state files to a separate
  `SANDKILN_ARCHIVE_DIR` once it's sat unresumed that long. See
  ROADMAP's "Persistence and snapshotting" section.
- Pre-warmed pools: `max_count` ceiling with queueing — a claim at
  capacity queues (event-driven, not polled) for up to 30s instead of
  rejecting outright or silently exceeding the ceiling. Also added to
  the Python SDK (`Pool.create/list/delete`, not published to PyPI under
  a new version yet).
- Guest-accessible metadata service: every named/tagged sandbox serves
  `{id, name, tags}` via Firecracker's native MMDS. See ROADMAP's "Tags
  and sandbox metadata" section.
- Durable sandbox history: `GET /sandboxes/history`, backed by a new
  `sandkiln-store` sqlite crate, surviving a daemon restart (live
  sandboxes themselves still don't). See ROADMAP's "Tags and sandbox
  metadata" section.
- PTY WebSocket sessions now covered by `scripts/integration-test.sh`
  itself, plus a fix for an orphaned-shell-on-client-disconnect bug.
- Two new reference examples verifying real distinctions live against
  the daemon: `examples/snapshot-lifecycle` (fork vs. resume) and
  `examples/named-persistent-sandbox` (persistent-by-default stop
  across two separate process runs).

## sandkiln (Python) [0.4.0] — 2026-11-24

### Added
- `get_status()` (and `sandkiln.astatus.get_status`): host health and capacity from `GET /status`.

## sandkiln (Python) [0.3.0] — 2026-10-07

### Added
- Local tunnel: `Sandbox.tunnel(guest_port, local_port)` and
  `AsyncSandbox.tunnel(...)` — the reverse of `preview_url`. This
  package's first WebSocket-based feature: since the standard library has
  no WebSocket client, `tunnel.py`/`atunnel.py` hand-roll the RFC 6455
  handshake and frame masking directly (verified against the RFC's own
  published test vector), matching this SDK's existing zero-runtime-
  dependency design.

## sandkiln (Python) [0.2.0] — 2026-09-16

### Added
- `AsyncSandbox`/`AsyncDrive`/`AsyncImage`/`AsyncPool` — `asyncio`-native
  mirrors of `Sandbox`/`Drive`/`Image`/`Pool`, same methods, built on a
  hand-rolled `asyncio.open_connection`-based HTTP client
  (`_http_async.py`) rather than a new dependency. Separate classes from
  the sync ones by design, not a mixed sync/async API on one class — see
  `packages/python/AGENTS.md`.

## sandkiln (Python) [0.1.0] — 2026-09-15

First PyPI release (`pip install sandkiln`) — the package itself has
mirrored the JS/TS SDK's full surface for a while (see the `[0.7.0]`
entry below and earlier), this just ships it to PyPI via
`.github/workflows/publish-python-sdk.yml`'s OIDC trusted-publishing
flow. No code change; versioned separately from the JS/TS SDK/CLI table
below from here on, since the two don't need to move in lockstep.

## [0.14.1] — 2026-11-24

JS SDK `sandkiln` and CLI `sandkiln-cli`. **Security fix for `downloadDir` / `kiln sandbox download-dir`.**

### Fixed
- A hostile guest could make `downloadDir` leave the destination: the symlink check was lexical, so a chain such as `s -> ..` then `t -> s/..` passed it and resolved outside, and a listing that named one path twice (a link, then a file of the same name) could write through the link. Symlink targets are now resolved component by component through the real filesystem and refused if any step leaves the destination; links are created last; duplicate names in one listing are refused; files are written with `O_NOFOLLOW`; an existing symlink in the destination is never descended or written through. Upgrade if you use `downloadDir` on sandboxes that run untrusted code. `uploadDir` is not affected.

## [0.14.0] — 2026-11-24

JS SDK `sandkiln` and CLI `sandkiln-cli`. Needs a daemon with the per-request exec timeout and the tap/IP split for the matching behavior; older daemons ignore `timeout_secs`.

### Added
- `runCommand(..., { timeoutSeconds })` throws `SandkilnExecTimeoutError` (with partial output) when the daemon killed the command in the guest; `kiln sandbox exec --timeout <secs>` exits 124.
- `getStatus()` and `kiln status` report `tapPool.inUse` and the new `ipPool` (size, free, held by snapshots).
- `kiln --version`.

## sandkiln-mcp 0.2.0 — 2026-11-24

### Changed
- `sandbox_exec` passes its timeout to the daemon, which kills the command in the guest; a kill is a `timeout` tool error whose details carry the partial output. Requires `sandkiln` 0.14.0.

## sandkiln (Python) [0.5.0] — 2026-11-24

### Added
- `run_command(..., timeout=)` (sync and async) raises `SandkilnExecTimeoutError` with partial output when the command was killed.
- `get_status()` includes tap in use and the guest IP pool.

## [0.13.0] — 2026-11-24

JS SDK `sandkiln` and CLI `sandkiln-cli`.

### Added
- `getStatus()` (SDK) and `kiln status`: host health and capacity from `GET /status`; the CLI exits 2 on warnings.
- `kiln --version` prints the package version.
- `kiln doctor`: end-to-end daemon check (reachable, host warnings, then a real create, exec and stop), timed per step; exits 0, 1 or 2.
- `sandbox.uploadDir` / `downloadDir` (SDK) and `kiln sandbox upload-dir` / `download-dir`: copy directory trees with modes and symlinks; downloads validate names and symlinks from the untrusted guest.

## [0.12.0] — 2026-10-07

### Added
- Local tunnel: `Sandbox.tunnel(guestPort, { localPort })` (JS/TS),
  `kiln sandbox tunnel <id> <guest-port> --local-port <port>` (CLI) — the
  reverse of dev-server preview, exposing a service on the caller's own
  machine to code running inside a sandbox. New `examples/local-tunnel`
  reference project. See the daemon/core section above for the
  guest-initiated-vsock mechanism this is built on.

## [0.11.0] — 2026-09-16

### Added
- Per-sandbox egress (outbound network) policy, now exposed in both SDKs
  and the CLI (the daemon HTTP API itself shipped earlier — see the
  dated daemon/core section above): `Sandbox.create({ egress })`/
  `.getOrCreate({ egress })` (JS/TS), `egress_mode`/`egress_allow_cidrs`/
  `egress_deny_cidrs` kwargs (Python), `--egress-mode`/`--allow-cidr`/
  `--deny-cidr` (CLI). New `examples/egress-policy` reference project.

## [0.10.0] — 2026-09-16

### Added
- Remote storage mounts, now exposed in both SDKs and the CLI (the
  daemon HTTP API itself shipped earlier — see the dated daemon/core
  section above): `Sandbox.mount()`/`.listMounts()`/`.unmount()` (JS/TS),
  `mount()`/`list_mounts()`/`unmount()` (Python), `kiln sandbox
  mount|mounts|unmount` (CLI). `examples/remote-storage-mount` updated
  to use the real methods instead of raw `fetch()` calls.

## [0.9.0] — 2026-09-16

### Added
- Per-exec/per-create environment variables: `env: {key: value}` on
  `POST /sandboxes`/`get-or-create` is baked in for a sandbox's whole
  lifetime; `exec`/`exec-stream` each accept their own `env`, merged on
  top with the per-call value winning on a key conflict.
  `Sandbox.create({env})`/`.runCommand(cmd, args, {env})`/
  `.execStream(cmd, args, {env})` (JS/TS SDK), matching `env=` kwargs
  (Python SDK — `create()`/`get_or_create()`/`run_command()`, no
  `execStream()` there yet), `--env key=value` (repeatable) on
  `kiln sandbox create|get-or-create|exec|exec-stream` (CLI). Persists
  through snapshot/resume/fork like `tags`. See `ROADMAP.md`'s Client
  SDKs section.

## [0.8.0] — 2026-09-16

### Added
- Streamed background exec sessions: `POST /sandboxes/:id/exec-stream`
  starts a detached command inside a sandbox and returns a session id
  immediately; `GET /sandboxes/:id/exec-stream` lists sessions; `GET
  /sandboxes/:id/exec-stream/:id/logs` (WebSocket) attaches, replaying
  everything captured so far then live-tailing — any number of callers
  can attach over time, including after the command has finished, and
  each gets the identical output. `Sandbox.execStream()`/
  `.listExecStreams()`/`.attachLogs()` (JS/TS SDK), `kiln sandbox
  exec-stream &lt;id> -- &lt;command> [args...]` / `kiln sandbox logs &lt;id>
  [session-id]` (CLI). See `ROADMAP.md`'s "Dev servers and live preview"
  section for the full design.
- Pool `max_count`: an optional ceiling on total (warm + claimed)
  instances for a pool. A claim past it queues instead of cold-creating
  unbounded, waking the instant a slot frees rather than polling, and
  returns a real `503` after 30s if nothing frees up in time.

### Changed
- `sandkiln-cli`'s dependency on `sandkiln` bumped to match this
  release — both are published together going forward when either one's
  API surface changes.

## [0.7.0] — 2026-09-08

### Added
- Pre-warmed snapshot pools: `POST/GET /pools`, `DELETE /pools/:id`
  (daemon), `Pool.create/list/delete` (JS/TS SDK), `kiln pool create|ls|rm`
  (CLI). A plain `POST /sandboxes`/`Sandbox.create()` (no `drives`, no
  `rateLimit`) matching a configured pool's image/resources
  transparently resumes a warm snapshot instead of cold-booting, once
  the background replenisher has one ready — no separate "create from
  pool" call. Live-verified with a real measured win on a clean claim
  (roughly 70–200ms vs. a cold create's ~160–200ms) — but that clean case
  is honestly **not** the reliable common case on this dev box today: see
  `ROADMAP.md`'s "Persistence and snapshotting" section for two real
  Firecracker/KVM findings this surfaced and exactly how each is
  handled — a guest-kernel-panic-on-resume failure mode measured at
  roughly 1-in-3 to 2-in-3 resumes (not rare), handled with a real
  post-resume health check that falls back to a normal cold create
  rather than ever handing back a broken sandbox, and MMDS not
  surviving snapshot/restore. 19 new `scripts/integration-test.sh`
  checks (`18-pool.sh`), 234/234 passing overall.

## [0.6.0] — 2026-09-08

### Added
- Interactive terminal access: `Sandbox.pty()` (JS/TS SDK, returns a
  native `WebSocket`) and `kiln sandbox pty <id>` (CLI, raw terminal
  mode) open a live, bidirectional shell session inside a sandbox over
  `GET /sandboxes/:id/pty`, distinct from batch `exec`. A new
  `examples/interactive-terminal` reference project replaces ad hoc
  testing for this one. Live-verified end to end on real hardware,
  including a real bug found and fixed during that verification: the
  guest agent originally left one side of a disconnected session blocked
  forever (or, in the other direction, an orphaned shell process running
  with nothing attached to it) — fixed with an explicit socket shutdown
  and a `SIGHUP` to the shell's process group, matching real terminal
  hangup semantics. See `ROADMAP.md`'s "Dev servers and live preview"
  section for the auth (`?token=`), the per-sandbox 64-session cap, and
  the no-live-resize caveat.

## [0.5.0] — 2026-09-08

### Added
- Persistent drives exposed in both SDKs and the CLI for the first time
  (`Drive.create/list/delete`, attach at create time via `drives`/
  `--drive <id[:ro]>`) — previously daemon-HTTP-API-only.
- Full filesystem operations: `chmod`/`chown`/`mkdir`/`rename`/`copy`/
  `symlink`/`readlink`/`truncate`/directory listing with metadata, as
  new vsock protocol commands plus daemon routes, both SDKs, and the
  CLI. Also exposes `list_dir`, which existed in the protocol/guest
  agent already but was never wired up above that layer. **Live-verified
  end to end** after rebuilding and re-injecting the guest agent: 21 new
  `scripts/integration-test.sh` checks, 193/193 passing — see
  `ROADMAP.md` for exactly what's covered.

### Changed
- Reorganized `scripts/`: one-time host-provisioning steps
  (`create-tap-pool.sh`, `grant-net-admin.sh`, `install-firecracker.sh`,
  `allow-passwordless-cap-grant.sh`, `start-dns-proxy.sh`) moved into
  `scripts/host-setup/`; narrow manual-debugging tools
  (`boot-test-vm.sh`, `setup-tap-network.sh`) moved into
  `scripts/dev-tools/`. Every internal call site and doc reference was
  updated. `preflight-check.sh`, `setup.sh`, `sandkilnd-ctl.sh`,
  `install-systemd-service.sh` (+ its template), `integration-test.sh`,
  `load-test.sh`, `remote.sh`, and the new `dev.sh` dispatcher all stay
  at the top level — no code deleted, purely a reorganization.
  **Action needed on any host that already ran
  `allow-passwordless-cap-grant.sh` under its old path**: that sudoers
  rule is keyed to the exact old path and won't match the new one —
  re-run `sudo scripts/host-setup/allow-passwordless-cap-grant.sh` once,
  interactively, to restore passwordless `CAP_NET_ADMIN` granting on
  daemon restart. **Verified live** on the dev box after applying that
  fix: `sandkilnd-ctl.sh restart` grants the capability cleanly again,
  and a full `scripts/integration-test.sh` run with `SANDKILN_AUTH_TOKEN`
  set passes 167/167 (154 base + 8 rate-limit + 5 auth checks).

## [0.4.0] — 2026-09-08

### Added
- Per-sandbox I/O rate limiting via Firecracker's own token-bucket rate
  limiter: `POST /sandboxes` (and `get-or-create`) accepts an optional
  `rate_limit: {bandwidth_bytes_per_sec?, ops_per_sec?}`, applied
  uniformly to the rootfs drive, every attached drive, and both
  directions of the network interface. At least one sub-field must be
  set and non-zero if `rate_limit` is present at all — `0` or an empty
  object is rejected with `400`, the same convention as `vcpu_count`/
  `mem_size_mib`. `None`/omitted means unlimited host I/O, unchanged
  from before this existed. Both SDKs (`rateLimit`/
  `rate_limit_bandwidth_bytes_per_sec`+`rate_limit_ops_per_sec`) and the
  CLI (`--rate-bandwidth`/`--rate-ops` on `kiln sandbox create` and
  `get-or-create`) are updated to match. Not yet exposed as a
  standalone daemon-level ceiling/floor — see `ROADMAP.md`'s Security
  hardening section.

## [0.3.0] — 2026-09-01

Custom/managed images, named sandboxes, persistent-by-default stop,
read-only shared drives, and auto-suspend on idle — all new,
backward-compatible additions, nothing removed or changed.

### Added
- Custom/managed base images: `POST /images` registers an already-built
  ext4 rootfs from a host path (`GET /images` to list, `DELETE /images/:id`
  refused while anything still references it); `POST /sandboxes` accepts
  an `image_id` to boot from one instead of the daemon's default rootfs.
  The daemon can't verify the guest agent is baked in (runs unprivileged,
  no loop-mount) — `scripts/preflight-check.sh --root-checks --rootfs-image
  &lt;path>` does that check out of band. Both SDKs (`Image.register/list/
  delete`, `imageId`/`image_id` on `create`) and the CLI (`kiln image
  ls|create|rm`, `kiln sandbox create --image`) are updated to match.
- Named sandboxes and persistent-by-default stop: `DELETE /sandboxes/:id`
  now auto-snapshots on stop by default instead of destroying (`?keep=false`
  or `kiln sandbox rm --destroy` opts back into the old hard-destroy
  behavior); sandboxes can carry a caller-given `name` (unique among live
  sandboxes) via `POST /sandboxes`, resolved with `GET
  /sandboxes/by-name/:name` (live only) or resumed/created in one
  race-safe call with `POST /sandboxes/get-or-create`. Both SDKs and the
  CLI (`--name`, `sandbox get-or-create`, `sandbox get`, `rm --destroy`)
  are updated to match.
- Auto-suspend on idle (`SANDKILN_AUTO_SUSPEND_TIMEOUT_SECS`): an idle
  sandbox is paused and snapshotted instead of destroyed, freeing its
  VM/network while keeping it resumable. `SANDKILN_IDLE_TIMEOUT_SECS`
  (plain destroy) still works as before and now acts as a backstop when
  both are set (must be strictly longer). `GET /snapshots
  ?source_sandbox_id=&lt;id>` and matching SDK/CLI methods find what a
  vanished sandbox turned into.
- Read-only shared drives: a drive attached read-only may now be attached
  to arbitrarily many sandboxes (and held snapshots) concurrently; any
  read-write attachment, existing or requested, still needs exclusive
  access. **API shape change**: `GET /drives`/`POST /drives`'s
  `attached_to` field changed from `Option<String>` to a list of holders
  (each with a `read_only` flag) — not yet published to any SDK, so no
  external break, but worth knowing if you're consuming the daemon's raw
  HTTP API directly.

### Fixed
- `scripts/integration-test.sh` grew 65 checks covering all of the above
  (154 total, up from 89) — running it for real against live hardware
  after this release caught two genuine bugs, both fixed: five of the
  script's own `DELETE /sandboxes/:id` calls predating persistent-by-
  default stop still expected the old full-destroy response and needed
  an explicit `?keep=false`; and `POST /sandboxes/get-or-create` with no
  `name` field returned an undocumented `422` instead of a clean `400`
  (missing `#[serde(default)]` let axum's own JSON rejection fire before
  the daemon's validation ever ran).

## [0.2.0] — 2026-08-30

`resume`/`fork`/`snapshot`/`previewUrl` and `vcpuCount`/`memSizeMib`
overrides — all new, backward-compatible additions to the SDK. First
publish of the CLI, as `sandkiln-cli` rather than the obvious `kiln`
(already an unrelated package on npm) — `npm install -g sandkiln-cli`
still gives you the `kiln` command.

### Added
- Persistent drives (`POST /drives`, attachable at sandbox creation),
  with cross-sandbox conflict detection and persistence across sandboxes
  verified live.
- Snapshot/resume/fork: save a running sandbox's full state to disk and
  boot a new sandbox from it, either consuming the snapshot (`resume`) or
  not (`fork`, so the same state can be resumed repeatedly). Durable
  across a daemon restart (metadata persisted atomically, reconciled at
  startup). Exposed through both SDKs and `kiln`.
- Host-side reverse proxy for dev-server preview
  (`/sandboxes/:id/preview/:port`), token-in-query-param auth for
  browser/iframe use, `Sandbox.previewUrl()` in both SDKs, `kiln sandbox
  preview`, and an `examples/dev-server-preview` reference.
- Per-sandbox resource overrides (`vcpu_count`/`mem_size_mib` on
  `POST /sandboxes`) with enforced, configurable ceilings.
- Automatic idle-timeout reaper (`SANDKILN_IDLE_TIMEOUT_SECS`).
- Opt-in Firecracker jailer support (chroot, cgroup v2 limits, a
  dedicated uid/gid per VM) via `SANDKILN_JAILER_ENABLED`.
- Request-id correlation (caller-supplied or generated `X-Request-Id`)
  threaded through every VM operation an HTTP request triggers; a
  `/metrics` endpoint (Prometheus text format); `SANDKILN_LOG_FORMAT=json`;
  guest serial console captured to a per-VM log file.
- Universal base rootfs image build (`images/build-universal-image.sh`):
  Ubuntu, current Node.js/Python, common tooling, multi-agent isolation
  users, built reproducibly rather than a fetched test image.
- `scripts/preflight-check.sh`, `scripts/sandkilnd-ctl.sh`, and
  `scripts/install-systemd-service.sh` + a real systemd unit template —
  a tested, reproducible self-hosting path, written up in full in
  `SELF_HOSTING.md`.
- `kiln` CLI first published to npm (as `sandkiln-cli`), and the CLI/SDK
  publish workflows gained signed provenance.

### Fixed
- Preview URLs 404ing on every SDK-generated URL: axum's `*path` wildcard
  doesn't match a bare trailing slash with nothing after it, which is
  exactly what `previewUrl()`'s default path produces — added the missing
  explicit route.
- Snapshots living only in memory, so a daemon restart made every
  existing snapshot's files permanently unreachable through the API even
  though the bytes were still on disk — fixed by persisting metadata
  atomically and reconciling it at startup.

## [0.1.0] — 2026-08-26

First publish. The core execution primitive plus a full first pass of
lifecycle, networking, auth, and tooling.

### Added
- Core execution primitive: Firecracker microVM boot, a guest agent
  (vsock exec / read_file / write_file / list_dir), and a host-side
  vsock client, all proven end to end on real hardware.
- HTTP daemon (`sandkilnd`) with full sandbox lifecycle: create, list,
  exec, stop.
- Per-sandbox networking: tap device pool, shared bridge, NAT, and a
  DNS proxy — verified with concurrent sandboxes reaching the internet.
- Cross-sandbox network isolation on the shared bridge (bridge port
  isolation) — verified: sandboxes can't reach each other, gateway and
  outbound internet still work.
- Bearer-token authentication on the daemon's API (`SANDKILN_AUTH_TOKEN`).
- Sandbox tags: set at creation, filterable via `?tag.<key>=<value>`.
- File read/write endpoints (`POST /sandboxes/:id/read-file`,
  `/write-file`), exposing the guest agent's existing file protocol
  through the HTTP API.
- Structured observability: `tracing` spans from the VM lifecycle layer
  up through HTTP request/response logging.
- JS/TS SDK (`sandkiln` package, first npm publish):
  `Sandbox.create()`/`attach()`/`list()` (tags, auth token), `runCommand()`,
  `readFile()`/`writeFile()`, `stop()`. ESM + CJS + full types — matches
  the daemon's entire HTTP surface, verified live against an auth-enabled
  daemon, published with signed provenance from the CI build.
- Python SDK (`sandkiln`, not published to PyPI yet): mirrors the JS SDK
  exactly, zero runtime dependencies (stdlib `urllib`). Verified live end
  to end, including `attach()` and correct 404 handling on a stopped
  sandbox.
- `kiln` CLI: `sandbox create|ls|rm|exec|read|write`, a thin wrapper over
  the SDK for manual/agentic use without writing code (published to npm
  in 0.2.0 — see above).
- `criterion` benchmarks (boot time, exec latency) and a scripted
  concurrent load-test script against the daemon's HTTP API.
- `scripts/integration-test.sh`: a full end-to-end test suite against a
  real running daemon (89 checks as of this release), covering every
  HTTP route this changelog lists.
- `AGENTS.md`: onboarding doc covering the non-obvious gotchas hit and
  fixed during development, so they don't get repeated.
- Project website (`website/`), deployed via GitHub Pages on every push.
- GitHub Actions: CI (build + clippy + SDK typecheck/build on every push)
  and a manual/tag-triggered npm publish workflow.
- `examples/code-playground` (JS/TS) and `examples/agent-runner` (Python)
  reference projects.

### Fixed
- Ambient `CAP_NET_ADMIN` not reaching Tokio's worker/blocking threads
  because `#[tokio::main]` starts the runtime before the capability was
  raised — restructured `main()` to raise it before entering the runtime.
- `DELETE /sandboxes/:id` returning `200` with an empty body instead of
  the documented `204`, which crashed the SDK's response parsing — found
  via live integration testing against a real daemon.
- Tap device creation via `ip tuntap add` failing under ambient
  `CAP_NET_ADMIN` (the `TUNSETIFF` ioctl needs real root) — switched to a
  pre-created persistent tap pool, leased/released via netlink calls
  only, which do work under ambient capability.
- A `pkill -f` pattern that could match its own invocation and kill the
  wrong process (including, once, the SSH session running it).
- A duplicate-command crash in the CLI (`program.command()` already
  registers a command; a trailing `addCommand()` re-added the same
  instance) — caught on the very first live run.
- Sandbox creation latency: rootfs clone now runs concurrently with the
  network lease instead of after it, and uses `cp --reflink=auto` (free
  copy-on-write where the filesystem supports it). Measured `create`
  latency mean dropped 369ms → 211ms.
- Python SDK import crash on Python &lt;3.14 (`from __future__ import
  annotations` needed — see `AGENTS.md`), caught by CI on 3.12 even
  though local testing on 3.14 didn't hit it.
- CI build order: `kiln` needs `sandkiln`'s `dist/` built before it can
  typecheck, since it resolves it as a real workspace dependency.

## Known gaps (tracked in `ROADMAP.md`)

Current as of 0.7.0 plus the unreleased work above — check `ROADMAP.md`
for anything that's landed since:

- No true simultaneous parallel snapshot forking — at most one live fork
  of a given snapshot at a time (see the Persistence section).
- No OCI/Docker-image conversion for custom images — only an
  already-built ext4 rootfs file.
- WebSocket proxying (dev-server HMR/live-reload) through the preview
  proxy isn't implemented — plain HTTP only.
- Jailer's actual chroot/cgroup/uid-drop behavior hasn't been proven
  against a real installed jailer binary on real hardware yet — opt-in,
  not recommended as-is for adversarial workloads until verified.
- Egress policy covers IP/CIDR allow/deny only. No domain-level rules
  and no port matching — both need the shared DNS proxy to become
  source-IP-aware first.
- No per-sandbox seccomp filters and no disk-size ceiling.
- Three daemon capabilities have no SDK or CLI wrapper yet, and are
  reachable only over the raw HTTP API: remote storage mounts, snapshot
  history / time-travel restore, and per-sandbox egress policy.
- Remote storage mounts additionally need a guest kernel built with
  `CONFIG_FUSE_FS` and `rclone`/`fusermount3` in the rootfs; they are
  not re-applied after resume, fork, or restore; and they have been
  verified against a local S3-compatible fixture rather than a hosted
  object store.
- Time-travel restore has no automatic expiry — retained history grows
  disk usage until deleted explicitly.
- On ext4 (no copy-on-write), sandbox creation still pays real rootfs
  copy time — needs a CoW-capable filesystem or a device-mapper layer to
  actually eliminate, not just overlap with other work.
- Snapshot storage lives under `$TMPDIR` — durable across a daemon
  restart, not necessarily a host reboot (depends on whether `/tmp` is
  tmpfs on that host).
