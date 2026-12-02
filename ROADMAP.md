# Roadmap

Current reality and the reasoning behind it. Every milestone ends with
something proven on real hardware, not just code that compiles. Detail,
findings and numbers live in [`docs/`](docs/README.md).

Last verified 2026-12-02 on the dev box (Intel i9-13900K, kernel 6.8,
Firecracker v1.18.0), for the exec-stream process control on top of the
Firecracker upgrade, egress safety defaults, sandbox limits, signed preview URLs
and the pool-claim change: unit tests passing, clippy clean, the live suite
(`scripts/integration-test.sh`) passed 532 of 532 against a daemon without auth
and an image whose guest agent was rebuilt with this change (507 of 507 with
`SANDKILN_AUTH_TOKEN` set before it, which is what exercises the preview
signature and auth checks), `scripts/restart-test.sh` and
`scripts/dev.sh examples-smoke` (12 passed, 1 skipped: needs an S3 endpoint)
passed. `scripts/limits-test.sh` was last run on the sandbox-limits change.
Snapshots taken under v1.16.1 do not load under v1.18.0
([finding 34](docs/findings.md)).

Status key: **done** works end to end and is verified; **partial** works with
a stated gap; **planned** not built.

## Status by area

| Area | State | Notes |
| --- | --- | --- |
| Boot, exec, guest agent | done | Spawn to `InstanceStart` 12.6-14.0ms, exec round trip about 245us. |
| Daemon HTTP API (`sandkilnd`) | done | Create, exec, list, stop, file ops, env vars, graceful SIGTERM shutdown. |
| Networking | done | Tap pool, shared bridge, NAT, DNS proxy, bridge port isolation between sandboxes. |
| Snapshot, resume, fork | partial | Durable across restart, persistent-by-default stop, named sandboxes. Fork is single-live per snapshot. A take of a cold-booted sandbox is 546ms median in the suite (was 1781ms), about 280ms of it a settling wait. |
| Time-travel restore, lineage | partial | Retired checkpoints (capped at 8) and parent pointers. Daemon API only, no SDK or CLI yet. |
| Idle lifecycle | partial | Auto-suspend, destroy and archive tier. Operator config only; no delete-after-archive. |
| Warm pools | done | `max_count` with queueing; a default pool (`default_warm_count`, 2) makes a plain create a resume, about 25ms to first command (the claim is 74% resume: tap lease 4ms, snapshot load 5.5ms, guest fixup 4.4ms). Explicit pool config is in memory only. |
| Drives and remote storage | done | Read-only sharing, S3-compatible mounts via rclone in the guest. |
| Egress policy | partial | IP/CIDR allow and deny per sandbox. Always-on drops of link-local, the bridge subnet and everything addressed to the host (`egress_safety_defaults`). No domain or port rules, per-sandbox policy IPv4 only. |
| Preview, tunnel, PTY, streamed exec | partial | HTTP preview only (no WebSocket proxy). PTY and exec-stream are in the JS/TS SDK, the Python SDK and the CLI; live PTY resize, exec-stream kill, stdin and timeout (needs a guest agent rebuilt with the daemon: older agents answer 409). |
| Security | partial | Bridge isolation, ceilings, rate limits, `max_sandboxes` and a maximum sandbox lifetime done. Jailer is opt-in and verified working on the dev box (finding 32 fixed). No seccomp. No seccomp. |
| Auth | partial | Single bearer token. Preview URLs are short-lived and signed (the master token is not accepted in a URL); the WebSocket routes still take `?token=`. Per-token scoping planned. |
| Images | partial | Register and boot prebuilt ext4 images. No OCI conversion, no managed catalog. |
| Density measurement | done | Opt-in `density` scenario in the benchmark suite: cold 92 MiB, resumed 49 MiB, churn not returned to the host (201 MiB retained), pool entry 92 MiB on disk. Free page reporting and pressure-driven suspend (research note rows 4 and 5) are the follow-ups it motivates. |
| Observability | done | Structured logs, request ids, `/metrics`, JSON logs, console capture. `GET /status` shipped with `kiln status` and SDK `getStatus`/`get_status`. |
| History store | done | Sqlite record of every sandbox and how it ended. Live sandboxes do not survive a daemon crash. |
| JS/TS SDK, Python SDK (sync and async), CLI | done | Published to npm and PyPI (`sandkiln`, `sandkiln-cli`). Gaps are the ones named in the rows above. |
| MCP server (`sandkiln-mcp`) | done | Stdio server with 17 tools (including background commands: start, logs, list, kill, stdin) and 2 resources, published to npm (0.1.0) and verified from the registry against a live daemon. `sandbox_exec` uses the guest-enforced exec timeout. |
| Docs site, website, examples | done | Ten runnable examples. |
| GitHub Actions integration | partial | `sandkiln-run` action and example verified against a real daemon; the action also runs on GitHub-hosted runners against a stub daemon (2026-11-24: exit codes, cleanup, masking, cancellation), not yet against a real microVM there. Daemon inside a hosted runner is not supported ([note](docs/design-notes/ci-integration.md)). |
| Load testing | planned | Concurrency-ceiling ramp, see [load testing](docs/design-notes/load-testing.md). |
| Multi-node, regions | planned | Deliberately last. |
| GPU, desktop automation, git-native filesystem | planned / not planned | See [ideas not started](docs/design-notes/ideas-not-started.md). |

## Headline numbers

| Metric | Value |
| --- | --- |
| Create to first command | 214ms |
| `POST /sandboxes` create (reflinked rootfs) | about 16ms |
| Resume from snapshot | 3.7-4.0ms |
| Snapshot take (suite: create, one command, snapshot) | 546ms, was 1781ms |

Directional, one shared box. Method, full table and history in
[benchmarks](docs/benchmarks.md).

## What's next

In order, most load-bearing first. Detail per item: [feature plan](docs/design-notes/feature-plan.md).

1. **Snapshot take, what is left.** A cold-booted sandbox is snapshotted as a
   diff of the touched pages (done). About 280 ms of a take right after create
   is the guest settling wait (`MIN_GUEST_AGE_BEFORE_PAUSE`, a correctness guard
   that needs its own large resume sweep before it moves); a resumed sandbox is
   still snapshotted in full; `sync_snapshot_files=false` needs Firecracker 1.17 (the box now runs 1.18.0; not yet evaluated)
   or later. See [snapshot take cost](docs/design-notes/snapshot-take-cost.md).
2. **Make the init-mode image the default.** It reaches the first command in
   about 147 ms against about 232 ms with systemd. Mounts, auth, PID 1
   shutdown and a real universal image are verified on it. Before it replaces
   systemd: measure guest entropy at cold boot, decide what happens to the
   cron and timesyncd services it drops, run the parallel benchmark on it, then
   the kernel levers for the last 80 to 100 ms ([latency floor](docs/design-notes/latency-floor.md)).
   After that, per-image warm defaults.
3. **Jailer follow-ups.** It works (supervisor, shared jail group, group-owned
   taps). Left: snapshots of jailed sandboxes, per-uid taps to close the
   shared-group tap risk, and a boot-time unit for the cgroup delegation.
4. **Reflink volume survives a reboot.** `create-reflink-volume.sh` makes a
   loop mount; add a systemd mount unit and make reflink the documented default.
5. **Published guest artifacts** (kernel and root filesystem images) so CI can
   start a real microVM; a status dashboard page on `GET /status`; a Python
   equivalent of `kiln doctor`.
6. **Code health.** Split the oversized daemon files (finding 6), bump the JS
   tooling (finding 7).
7. **Housekeeping.** Rotate the box password; delete the stale `pass.txt` in the
   remote repo directory; `create-reflink-volume.sh` after a box reboot.

## Engineering principles

- **Modular.** Each concern is its own crate or package with a narrow public
  API; no crate reaches into another's internals.
- **Benchmark the hot paths.** Boot, exec, snapshot and resume time, measured
  through to "the guest answered", never just to `create()` returning.
- **Prove it.** A milestone ends with something run on real hardware.
- **No half-finished surfaces.** A feature works end to end or is not
  claimed. Deferred work stays marked planned.

Development happens in this repo. Anything needing KVM, a Linux toolchain or
real hardware runs on the remote dev box via `scripts/remote.sh`. Full
standard: [AGENTS.md](AGENTS.md).

## Where the detail went

| Topic | File |
| --- | --- |
| Audit findings 1-24 | [docs/findings.md](docs/findings.md) |
| Benchmarking | [docs/benchmarks.md](docs/benchmarks.md) |
| Persistence and snapshotting | [docs/design-notes/snapshots.md](docs/design-notes/snapshots.md) |
| Warm pools, snapshot lineage | [docs/design-notes/pools-and-lineage.md](docs/design-notes/pools-and-lineage.md) |
| Drives and remote storage | [docs/design-notes/drives-and-storage.md](docs/design-notes/drives-and-storage.md) |
| Firewall and egress policy | [docs/design-notes/egress-firewall.md](docs/design-notes/egress-firewall.md) |
| Security hardening, multi-agent isolation, privileged workloads | [docs/design-notes/security-hardening.md](docs/design-notes/security-hardening.md) |
| Dev servers and live preview (preview, tunnel, PTY, exec-stream) | [docs/design-notes/preview.md](docs/design-notes/preview.md) |
| Tags and sandbox metadata | [docs/design-notes/tags-and-metadata.md](docs/design-notes/tags-and-metadata.md) |
| Observability | [docs/design-notes/observability.md](docs/design-notes/observability.md) |
| Client SDKs, CLI | [docs/design-notes/sdks-and-cli.md](docs/design-notes/sdks-and-cli.md) |
| Authentication, base and custom images, networking, documentation and examples | [docs/design-notes/images-and-auth.md](docs/design-notes/images-and-auth.md) |
| Load testing | [docs/design-notes/load-testing.md](docs/design-notes/load-testing.md) |
| Further latency investigation | [docs/design-notes/latency-investigation.md](docs/design-notes/latency-investigation.md) |
| Multi-node, ecosystem, ideas not started | [docs/design-notes/ideas-not-started.md](docs/design-notes/ideas-not-started.md) |

Other references: [SELF_HOSTING.md](SELF_HOSTING.md),
[CHANGELOG.md](CHANGELOG.md), `docs-site/` (user docs), `examples/AGENTS.md`.
