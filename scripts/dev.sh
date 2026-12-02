#!/usr/bin/env bash
# One command in front of every other script in this directory — a
# dev-loop shortcut, not a replacement for any of them (each still works
# standalone with its own full flag set; this just saves remembering
# which file does what). Every subcommand below is a thin pass-through:
# it execs the real script with whatever arguments follow the subcommand
# name, so `scripts/dev.sh preflight --root-checks` is exactly
# `scripts/preflight-check.sh --root-checks`, nothing hidden.
#
# Usage: scripts/dev.sh <subcommand> [args...]
#
# Host setup:
#   setup [--production] ...    scripts/setup.sh
#   preflight [...]             scripts/preflight-check.sh
#
# Daemon lifecycle:
#   start|stop|restart|status|logs [...]   scripts/sandkilnd-ctl.sh <same>
#
# Build and test (Rust workspace, in core/):
#   build [cargo args...]       cargo build --release --workspace
#   check [cargo args...]       cargo build --release --workspace (compile-only sanity, same as build)
#   unit-test [cargo args...]   cargo test --workspace
#   bench                       cargo bench -p sandkiln-vmm --bench vm_lifecycle
#                                (SANDKILN_BENCH_FIRECRACKER_BIN/_KERNEL_PATH/_ROOTFS_PATH
#                                 default to the standard ~/sandkiln-tools layout if unset —
#                                 override any of them to point elsewhere)
#
# Documentation:
#   docs-check                  scripts/dev-tools/check-docs.sh (links, docs.json, wording, size budgets)
#
# Against a running daemon:
#   integration-test [base-url]                       scripts/integration-test.sh
#   load-test [concurrency] [iterations] [base-url]    scripts/load-test.sh
#   restart-test                  scripts/restart-test.sh (restarts the daemon: shutdown snapshots survive)
#   limits-test                   scripts/limits-test.sh (restarts the daemon with max_sandboxes and a max lifetime set)
#   bench-report [iterations] [base-url]               scripts/bench-report.sh
#                                cold-create phase breakdown (rootfs clone,
#                                network lease, setup join, boot, total) from
#                                the daemon's own /metrics, diffed against the
#                                last run automatically -- the fast, routine
#                                complement to `bench` above (which re-runs the
#                                full criterion suite) and to
#                                scripts/dev-tools/profile-cold-create.sh
#                                (which needs debug logs for finer detail than
#                                /metrics exposes).
#
#   snapshot-profile [opts] [base-url]                 scripts/snapshot-profile.sh
#                                one snapshot take per run, split into pause, Firecracker's
#                                memory write, force stop, lease release and metadata persist
#                                (snapshot_take_phase_duration_ms), with medians; --mem, --dirty.
#
#   bench-suite [args...]        examples/benchmark-suite: client-side suite (create, first
#                                command, exec, snapshot, fork, resume, parallel) against any
#                                daemon; `bench-suite compare A.json B.json` diffs two results.
#                                Installs deps on first use; needs Node >= 22.18.
#
#   examples-smoke [opts]        scripts/dev-tools/examples-smoke.sh: runs every example under
#                                examples/ per its README against the daemon, prints a
#                                pass/fail/skip table, deletes what they created. Tests this
#                                repo's SDK build; --published installs from the registry.
#
# Guest agent (after any protocol/guest-agent/vmm change):
#   inject-agent [--init] [rootfs-path]
#                                 builds sandkiln-guest-agent for the musl
#                                 target, then `sudo images/inject-agent.sh`
#                                 into rootfs-path (default: $SANDKILN_BASE_ROOTFS
#                                 if set, else the daemon's own configured
#                                 default, ~/sandkiln-tools/images/ubuntu-22.04.ext4)
#                                 -- one command instead of remembering both
#                                 the exact target triple and which image
#                                 file the daemon is actually configured to
#                                 boot from (a real, previously-made mistake:
#                                 injecting into a different, unrelated
#                                 .ext4 file that happened to also exist).
#
# Remote storage mounts (optional; see routes_mounts.rs's module doc
# comment for the feature itself):
#   inject-rclone <rclone-binary> [rootfs-path]
#                                 `sudo images/inject-rclone.sh` into
#                                 rootfs-path (default: same
#                                 $SANDKILN_BASE_ROOTFS/daemon-default
#                                 resolution as inject-agent above) —
#                                 also needs a guest kernel built with
#                                 CONFIG_FUSE_FS; see
#                                 images/build-guest-kernel.sh (not
#                                 wrapped here — a rare, one-time step).
#
# Everything else is intentionally NOT wrapped here — one-time or
# narrowly-scoped steps `setup.sh` already calls in the right order; run
# them directly if you need one in isolation:
#   scripts/host-setup/   create-tap-pool, grant-net-admin,
#                         install-firecracker, start-dns-proxy,
#                         allow-passwordless-cap-grant
#   scripts/dev-tools/    boot-test-vm, setup-tap-network (a narrower,
#                         older single-tap networking model — not part
#                         of a normal setup, see their own comments)
#   scripts/install-systemd-service.sh   persistent, boot-surviving
#                                         deployment (vs. sandkilnd-ctl's
#                                         direct-run dev loop above)
#
# Run with no arguments (or `help`/`-h`/`--help`) to print this again.

set -uo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"

usage() {
  # Prints this file's own leading comment block (everything from line 2
  # up to the first non-comment line), so the usage text and this
  # function can never drift apart the way a hardcoded line range would.
  awk 'NR==1 {next} /^#/ {sub(/^# ?/, ""); print; next} {exit}' "${BASH_SOURCE[0]}"
}

# Sensible defaults matching scripts/setup.sh's own layout — only applied
# when the caller hasn't already set these, so an explicit override (e.g.
# a second kernel/rootfs you're bisecting against) always wins.
default_bench_env() {
  export SANDKILN_BENCH_FIRECRACKER_BIN="${SANDKILN_BENCH_FIRECRACKER_BIN:-$HOME/sandkiln-tools/bin/firecracker}"
  export SANDKILN_BENCH_KERNEL_PATH="${SANDKILN_BENCH_KERNEL_PATH:-$HOME/sandkiln-tools/images/vmlinux-5.10.223}"
  export SANDKILN_BENCH_ROOTFS_PATH="${SANDKILN_BENCH_ROOTFS_PATH:-$HOME/sandkiln-tools/images/sandkiln-base.ext4}"
}

subcommand="${1:-help}"
[ $# -gt 0 ] && shift

case "$subcommand" in
  setup)
    exec "$SCRIPT_DIR/setup.sh" "$@"
    ;;
  preflight)
    exec "$SCRIPT_DIR/preflight-check.sh" "$@"
    ;;
  start | stop | restart | status | logs)
    exec "$SCRIPT_DIR/sandkilnd-ctl.sh" "$subcommand" "$@"
    ;;
  build | check)
    exec cargo build --release --manifest-path "$REPO_ROOT/core/Cargo.toml" --workspace "$@"
    ;;
  unit-test)
    exec cargo test --manifest-path "$REPO_ROOT/core/Cargo.toml" --workspace "$@"
    ;;
  bench)
    default_bench_env
    exec cargo bench --manifest-path "$REPO_ROOT/core/Cargo.toml" -p sandkiln-vmm --bench vm_lifecycle "$@"
    ;;
  integration-test)
    exec "$SCRIPT_DIR/integration-test.sh" "$@"
    ;;
  docs-check)
    exec "$SCRIPT_DIR/dev-tools/check-docs.sh" "$@"
    ;;
  examples-smoke)
    exec "$SCRIPT_DIR/dev-tools/examples-smoke.sh" "$@"
    ;;
  load-test)
    exec "$SCRIPT_DIR/load-test.sh" "$@"
    ;;
  snapshot-profile)
    exec "$SCRIPT_DIR/snapshot-profile.sh" "$@"
    ;;
  bench-report)
    exec "$SCRIPT_DIR/bench-report.sh" "$@"
    ;;
  restart-test)
    exec "$SCRIPT_DIR/restart-test.sh" "$@"
    ;;
  limits-test)
    exec "$SCRIPT_DIR/limits-test.sh" "$@"
    ;;
  bench-suite)
    suite="$REPO_ROOT/examples/benchmark-suite"
    command -v npm >/dev/null || { echo "bench-suite: node/npm not found (needs Node >= 22.18)" >&2; exit 1; }
    [ -d "$suite/node_modules" ] || (cd "$suite" && npm install --silent)
    exec node "$suite/src/cli.ts" "$@"
    ;;
  inject-agent)
    init_flag=()
    if [ "${1:-}" = "--init" ]; then
      init_flag=(--init)
      shift
    fi
    rootfs="${1:-${SANDKILN_BASE_ROOTFS:-$HOME/sandkiln-tools/images/ubuntu-22.04.ext4}}"
    echo "==> building sandkiln-guest-agent for x86_64-unknown-linux-musl"
    cargo build --release --manifest-path "$REPO_ROOT/core/Cargo.toml" \
      -p sandkiln-guest-agent --target x86_64-unknown-linux-musl
    agent_bin="$REPO_ROOT/core/target/x86_64-unknown-linux-musl/release/sandkiln-agent"
    echo "==> injecting into $rootfs (needs sudo)"
    exec sudo "$REPO_ROOT/images/inject-agent.sh" ${init_flag[@]+"${init_flag[@]}"} "$agent_bin" "$rootfs"
    ;;
  inject-rclone)
    rclone_bin="${1:?path to a static rclone binary required -- see docs-site/self-hosting/manual-setup.mdx}"
    rootfs="${2:-${SANDKILN_BASE_ROOTFS:-$HOME/sandkiln-tools/images/ubuntu-22.04.ext4}}"
    echo "==> injecting rclone + fusermount3 into $rootfs (needs sudo)"
    exec sudo "$REPO_ROOT/images/inject-rclone.sh" "$rclone_bin" "$rootfs"
    ;;
  help | -h | --help)
    usage
    ;;
  *)
    echo "unknown subcommand: $subcommand" >&2
    echo >&2
    usage >&2
    exit 1
    ;;
esac
