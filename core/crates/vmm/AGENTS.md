# AGENTS.md — sandkiln-vmm

Read root `AGENTS.md` first — several of its gotchas (Tokio capability
ordering, the tuntap ioctl privilege issue) happened in this crate.

## What this crate is

The host-side library that drives Firecracker and networking.
`sandkiln-daemon` is a thin HTTP wrapper around it — new VM-lifecycle
behavior belongs here, not in `daemon`.

## Files

- **`firecracker_api.rs`** — hand-rolled HTTP/1.1 client for Firecracker's
  API Unix socket. Deliberately not a full HTTP dependency — a handful of
  fixed-shape JSON PUT/PATCH calls isn't worth `hyper` for. New
  Firecracker call → new method here, following the `put`/`patch`
  pattern.
- **`vm/mod.rs`** — `Vm`/`VmConfig` public surface
  (`boot`/`is_jailed`/`call`/`open_pty`/`open_exec_stream`/
  `update_metadata`/`stop`/`force_stop`) plus shared helpers both
  submodules use. Guest stdout/stderr is captured to
  `/tmp/sandkiln-fc-<id>.log`, not discarded — `annotate_with_console_log`
  appends that path to a boot failure, since a kernel panic before vsock
  comes up is otherwise invisible. This caught a real bug: a resumed
  guest kernel can panic early (divide-by-zero in the console driver,
  restored CPU/timer state vs. timing-sensitive init) — measured at
  roughly 1-in-3 to 2-in-3 resumes on this box, handled by a real
  post-resume health check (`daemon`'s `pool` module), not just
  documented. `update_metadata` writes `PUT /mmds` (re-applying `PUT /mmds/config` only as a fallback, since Firecracker rejects it on a started VM); it used to redo `PUT /mmds/config` + `PUT
  /mmds` rather than a bare `PATCH` — a resumed VM's MMDS store comes
  back uninitialized, and `PATCH` alone fails on it. `force_stop` skips
  `stop`'s "sync before kill" call, for a VM already known dead — without
  it, a failed health check paid two 5s timeouts back to back (~10.3s)
  instead of one (~5.4s).
- **`vm/boot.rs`** — boot mechanics, a submodule (not sibling) of `vm` so
  it can see `Vm`'s private fields. `spawn_direct`/`spawn_jailed` resolve
  the process and paths (host paths direct, in-jail paths like `/kernel`
  jailed — see `jailer/`); `configure_and_start` runs the same PUT
  sequence either way, built by `configuration_requests` as an ordered
  list so each PUT times individually (debug event `"vm boot phase
  breakdown"`). `InstanceStart` is timed separately — it's the one call
  that actually starts vCPUs, the rest only record config. Ordering
  constraint: MMDS after `/network-interfaces`. `insert_rate_limiter`
  wires `rate_limit` into drive/network bodies. MMDS setup
  (`VmConfig::metadata`) is a separate mechanism entirely — no vsock, no
  guest agent, Firecracker's device model answers
  `169.254.169.254` directly; errors loudly if `metadata` is set without
  `network`.
- **`vm/snapshot.rs`** — `Vm::pause`/`snapshot`/`resume`, `ResumeConfig`
  (`tap_override` repoints `eth0` via `network_overrides` on snapshot load).
  `resume` always spawns directly — jailer covers `Vm::boot` only;
  `daemon`'s `snapshots/ops/take.rs` (`snapshot_and_stop`) refuses to snapshot a
  jailed sandbox for this reason. A VM booted with
  `VmConfig::track_dirty_pages` snapshots as a Firecracker `Diff` (only the pages
  dirtied since boot, a sparse file); a resumed VM never does, because its memory
  came from a file (`Vm::dirty_tracked`). See `docs/design-notes/snapshot-take-cost.md`.
- **`version.rs`** — `query` (`firecracker --version`), `parse`, `check_restore`
  (a snapshot loads only under the same `major.minor` as the release that wrote
  it; unknown versions pass) and `unrecorded_load_hint`. The daemon records the
  version in each snapshot's `meta.json` and checks it before every restore.
- **`rootfs.rs`** — per-sandbox rootfs clone via native `FICLONE` reflink,
  falling back to a full copy, reporting which happened
  (`rootfs_clone_total{method}` on `/metrics`).
- **`jailer/`** — chroot, cgroup v2, a dedicated uid per VM plus one shared
  jail group, split by concern; `mod.rs` re-exports everything so callers use
  `jailer::X`. `ids.rs`: `JailerIdPool` (mirrors `network.rs`'s tap/IP pool, with
  `quarantine` for a uid whose process could not be killed).
  `chroot.rs`: `link_resource_into_jail` (hard link, falls back to copy;
  writable files get the jail group), `copy_binary_into_jail`. `mod.rs`:
  `JailLaunch`, `build_jailer_args` (pure, unit tested). `cgroup.rs`:
  `cgroup_limits` and `sweep_stale_jails`. `selfcheck.rs`: `self_check`
  (startup probe with the real jailer). `test_support.rs`: the shared
  `TempDir` for the submodules' tests. Verified live; the design (supervisor as jailer's exec
  file, shared group, group-owned taps) is in
  `docs/design-notes/security-hardening.md`. Setup: `docs-site/self-hosting/jailer.mdx`.
- **`vm/terminate.rs`, `vm/jail_state.rs`** — bounded termination (`kill` +
  `try_wait` with a deadline; a process under another uid cannot be signalled)
  and the host-side handles of a jailed VM (jail directory, cgroup, the control
  pipe whose closing makes the supervisor end Firecracker).
- **`core/crates/jail-supervisor`** (own crate, static musl binary) — what jailer
  runs in the chroot in place of Firecracker; see its module doc.
- **`network.rs`** — `NetworkManager`: tap pool, bridge
  attachment, IP allocation, port isolation. The identity is two leases with
  different lifetimes: `IpLease` (guest IP/MAC/host octet; owned by a running
  sandbox *and* a held snapshot) and `TapLease` (a pooled tap; owned only while
  a VM runs); `Lease` is the pair for a running VM. `detach` returns the tap
  and keeps the IP (snapshotting), `release` returns both, `try_reserve_ip`
  claims a frozen identity atomically (checkpoint restore), `reserve_ip` is the
  tolerant startup variant. `PoolExhausted` rides in the `io::Error` so the
  daemon can answer `503`. Pool exists (not on-demand
  creation) because ambient `CAP_NET_ADMIN` covers netlink, not the
  `TUNSETIFF` ioctl. `uplink()` exposes the uplink interface so
  `egress.rs` scopes rules to it the same way the bridge-wide `FORWARD`
  rule does. `attach_tap`'s three `ip`/`bridge` calls are each
  `fork`+`exec`, individually timed (~1.4ms each / ~4.3ms total) — not
  batched or moved to netlink, see `ROADMAP.md` Benchmarking.
- **`network_safety.rs`** — the always-on rules: `SK-HARD-DENY` (link-local and
  bridge-subnet drops, entered from `FORWARD`, and the first rule of every
  per-sandbox egress chain) and `SK-INPUT`/`SK-INPUT6` (drop everything a sandbox
  sends to the host except DNS and ping to the gateway, neighbour discovery and
  replies). Rule text is pure and unit-tested; `apply(enabled, ..)` is idempotent
  and also removes the rules when disabled. Called once at daemon start via
  `NetworkManager::apply_safety_defaults`.
- **`egress_sweep.rs`** — `sweep_stale()`, called once at daemon start: deletes
  every `SK-EG-*` chain and every `FORWARD` jump into one (no sandbox survives
  a restart, so all of them are left by a daemon that died hard). The daemon
  owns that namespace. Parsing (`stale_jump_deletions`, `stale_chains`) is pure
  and unit-tested; a single failed deletion is reported, not fatal.
- **`egress.rs`** — per-sandbox firewall: `EgressPolicy`
  (`AllowAll`/`DenyAll` + CIDRs), `apply()`/`remove()` managing one
  iptables chain per sandbox (`SK-EG-<tap_device>`) with a jump rule
  ahead of the bridge-wide `FORWARD` rule. Deny rules precede allow rules
  precede the mode default — first-match-wins makes deny always beat
  allow on overlap, no special-casing. Rules match only `-o <uplink>`
  traffic, so gateway-bound DNS never transits it and is structurally
  exempt. `apply()` uses one `iptables-restore --noflush` call instead of
  one spawn per rule (~8.3ms → ~3.1ms for a 6-CIDR policy, see
  `metrics::CreatePhase::EgressApply`); idempotent via a restore-format
  chain reset. Only the two `FORWARD`-touching rules stay individual
  `iptables` calls (`--noflush` can't touch `FORWARD` safely).
  `validate_cidr()` is string-format-only (`Ipv4Addr::from_str` + manual
  prefix bounds, no new dependency). Keyed by the tap: removed when a
  snapshot returns its tap and re-applied to the new tap at resume — see
  `sandkiln-daemon/AGENTS.md` for call sites. IPv4 only.
- **`vsock_client.rs`** — host-side vsock via Firecracker's UDS bridging
  (`CONNECT <port>\n` handshake, then raw bytes). `open_pty` is the same
  handshake against `PTY_PORT`, then one framed `PtyHandshake`, then raw
  passthrough with read/write timeouts cleared (a PTY sits idle between
  keystrokes). `Vm::open_pty` wraps it with `retry_with_backoff` (1ms→20ms,
  up to 5s — the guest agent's startup race is slower/more variable than
  Firecracker's own API socket). This retry fix led to finding a cold
  sandbox's first real exec measures ~420-460ms end to end (resumed:
  ~4-18ms) — previously unmeasured. `open_exec_stream` is the same shape
  against `EXEC_STREAM_PORT` with an `ExecStreamHandshake`, reading
  framed `ExecStreamEvent`s instead of raw bytes.
- **`drive.rs`** — `DriveStore`: persistent, standalone ext4 block-device
  files that outlive any one sandbox and can be detached/reattached
  across sandboxes — distinct from the per-sandbox rootfs copy
  `Vm::boot` writes to in place. Formats new drives as ext4, one file per
  drive, filesystem is the source of truth (same pattern `image.rs` and
  `sandkiln-store` all follow).
- **`image.rs`** — `ImageStore`: registers an already-built ext4 rootfs
  file under a caller-given id by checking its superblock magic
  (`looks_like_ext4`) then `cp --reflink=auto`-copying it into a managed
  directory — registration never builds or uploads an image, only
  adopts one already on the host. Can't verify the guest agent is
  actually baked in (needs loop-mounting as root, which this
  unprivileged daemon doesn't have) — every response says so plainly via
  `guest_agent_verified: false` plus a `verification_hint` pointing at
  `scripts/preflight-check.sh --root-checks`. See
  `docs-site/internals/images.mdx`.
- **`tunnel.rs`** — host-side acceptor for guest-*initiated* `TUNNEL_PORT`
  connections, the local tunnel feature's one deliberate exception to
  every other port's host-connects-in direction (see
  `sandkiln_protocol::TUNNEL_PORT`'s doc comment). `listen(vsock_socket)`
  binds a `UnixListener` at `tunnel_socket_path()` (the vsock UDS path
  with `_<TUNNEL_PORT>` appended — Firecracker's own guest-initiated-
  connection convention, not the `CONNECT <port>` handshake
  `vsock_client.rs` uses) and accepts on a background thread for the
  VM's whole life; each accepted connection reads one `TunnelOpen` and
  is dispatched by `tunnel_id` to whoever called `register()` for it.
  Deliberately `std::sync::mpsc`, not a tokio channel — this crate has no
  async runtime dependency, and the daemon already bridges every vmm call
  through `spawn_blocking`; bridging this channel the same way keeps that
  boundary consistent. `Vm::boot`/`Vm::resume` both call `listen()` right
  after constructing the VM (non-fatal on failure — a tunnel-listener
  bind failure shouldn't fail an otherwise-successful boot/resume, same
  reasoning as egress re-apply being a warning, not fatal, on resume);
  `stop_inner` calls `cleanup()`.

## Building and testing

No KVM locally — `cargo build`/`clippy -p sandkiln-vmm` catch compile
errors only. `examples/` (`exec_test.rs`, `file_test.rs`) are real
end-to-end checks against a booted VM; extend them before writing a new
harness. Benchmarks: `benches/vm_lifecycle.rs` (criterion), env vars in
`ROADMAP.md`.

## Non-obvious things

- Raise capabilities before the Tokio runtime starts, not inside
  `spawn_blocking` — this crate itself is sync and doesn't touch Tokio,
  but re-read root `AGENTS.md` §12 if that changes.
- `NetworkManager` doesn't track which sandbox holds which lease —
  that mapping lives in `daemon`'s `Sandbox` tracking. A snapshot's saved tap
  name is meaningless; never reserve a tap by name from saved metadata.
- Privileged ops (`ip`/`iptables`/`bridge`) run via
  `std::process::Command`, not a netlink library — deliberate, matches
  the shell scripts exactly. Don't switch to `rtnetlink` without
  understanding why ambient-capability propagation works for spawned
  processes but may not for a library call.
- `jailer` itself needs privileges the daemon deliberately doesn't have
  — that's why the `jailer` binary is setuid-root (one-time setup), not
  why the daemon's own capability set should be loosened.
- The `jailer/` tests use real temp dirs/hard links/chmod, no KVM needed
  — they can't verify the actual installed jailer's directory
  ownership/permissions match what this module assumes. Verify that on
  the dev box before trusting jailer boot in production.
