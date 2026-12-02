use crate::state::{AttachedDrive, Mount};
use sandkiln_vmm::egress::EgressPolicy;
use sandkiln_vmm::network::{Lease, TapLease};
use std::net::Ipv4Addr;
use sandkiln_vmm::vm::Vm;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicU32;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// What a fork owns of its network: a tap and the (snapshot-owned) guest IP
/// it needs to address that tap's egress rules.
pub struct ForkNetwork {
    pub tap: TapLease,
    pub guest_ip: Ipv4Addr,
    /// Whether an egress chain was installed for this fork, so teardown only
    /// pays the iptables calls when there is something to remove.
    pub has_egress_chain: bool,
}

pub struct Sandbox {
    pub id: String,
    pub vm: Vm,
    /// `None` only for a fork (`source_snapshot_id.is_some()`): the
    /// source snapshot keeps the guest's IP for as long as the fork lives
    /// (see `Snapshot::forked_into`), so this sandbox's teardown never
    /// releases it — the fork owns only its tap, in `fork_network`. Every
    /// other sandbox owns its whole lease (IP and tap) outright.
    pub network: Option<Lease>,
    /// `Some` exactly when `network` is `None` (a fork): the tap this fork's
    /// guest is plugged into, returned to the pool when the fork stops.
    pub fork_network: Option<ForkNetwork>,
    /// Always this sandbox's own private rootfs clone (fork/restore each
    /// get a fresh one via `lifecycle::create::clone_rootfs`, never the
    /// source's file directly), so `destroy_sandbox_by_id` can always
    /// remove it unconditionally. Forking once shared the source's rootfs
    /// file directly — a real corruption bug (fork, mutate, stop, resume
    /// original: memory disagreed with disk), caught live. See
    /// `snapshots::ops::fork::fork_snapshot_by_id`.
    pub rootfs_path: PathBuf,
    /// Drives attached at creation, with read-only/write mode. Not
    /// touched on stop (drives outlive the sandbox) — removal from
    /// `AppState::sandboxes` is what "detaches" them, per
    /// `crate::state::can_attach_read_only`'s multi-holder rule.
    pub attached_drives: Vec<AttachedDrive>,
    /// Registered image this sandbox's rootfs was cloned from, if any
    /// (`None` = the `SANDKILN_BASE_ROOTFS` default). Checked by
    /// `AppState::image_holder` so `DELETE /images/:id` can refuse to
    /// remove an image a live sandbox depends on.
    pub image_id: Option<String>,
    /// Leased uid/gid if booted jailed, `None` otherwise — released back
    /// to `AppState::jailer_ids` in `stop_sandbox_by_id` (`Vm::stop` only
    /// tears down the chroot, not this daemon-level allocation).
    pub jail_id: Option<u32>,
    pub tags: HashMap<String, String>,
    pub created_at: SystemTime,
    /// Updated on every exec/read/write (`routes::exec::call_agent`),
    /// read by `idle_reaper`. A `Mutex` since `Sandbox` lives behind
    /// `AppState::sandboxes`'s one shared-map lock.
    pub last_activity: Mutex<Instant>,
    /// Set when forked from a snapshot without consuming it — the other
    /// half of `Snapshot::forked_into`: `stop_sandbox_by_id` clears that
    /// lock once this `Vm` stops, and skips releasing `network` (borrowed
    /// from the live snapshot, not owned). `rootfs_path` is still this
    /// sandbox's own clone to delete regardless.
    pub source_snapshot_id: Option<String>,
    /// Caller-given identity, unique among live sandboxes and held
    /// snapshots at claim time (`AppState::name_holder`/`lock_name`).
    /// Carried onto the `Snapshot` a stop produces and back onto the next
    /// `Sandbox` on resume/fork, so the name always resolves to whichever
    /// record currently represents it — see `docs/design-notes/pools-and-lineage.md`'s
    /// "Sandbox vs. session" note.
    pub name: Option<String>,
    /// Open `GET /sandboxes/:id/pty` sessions, checked/incremented under
    /// `AppState::sandboxes`'s lock (`routes::pty::MAX_PTY_SESSIONS_PER_SANDBOX`),
    /// decremented via an RAII guard on session end. `Arc` because the
    /// guard can outlive this `Sandbox`'s reachability through the map.
    pub pty_session_count: Arc<AtomicU32>,
    /// Set when this sandbox counts against a pool's `max_count` (warm
    /// claim or cold-create under headroom — see `crate::lifecycle::pool`). Released
    /// on stop by whichever path removes it. **Not** carried onto the
    /// resulting `Snapshot` — a later resume/fork is a fresh creation
    /// event, matched against whatever pool applies then.
    pub source_pool_id: Option<String>,
    /// Egress policy if set at create time (see `sandkiln_vmm::egress`).
    /// `None` for a fork, same ownership convention as `network`: the
    /// iptables chain is tied to the lease the snapshot owns — see
    /// `Snapshot::egress` for the copy actually (re-)applied on
    /// resume/fork.
    pub egress: Option<EgressPolicy>,
    /// Baked in at create time as the base layer under each
    /// exec/exec-stream call's own `env` (call wins on conflict — see
    /// `routes::exec::resolve_env`). Unlike `egress`, no external resource
    /// to re-apply, so it carries through resume **and** fork identically.
    pub env: HashMap<String, String>,
    /// Lineage pointer, carried onto `Snapshot::parent_snapshot_id` on a
    /// later snapshot. Separate from `source_snapshot_id` (see its own
    /// doc comment) on purpose: lineage needs `Some` on both resume and
    /// fork, the opposite shape — reusing that field first made every
    /// resumed sandbox's lineage a dead end, caught live
    /// (`docs/design-notes/pools-and-lineage.md`).
    pub parent_snapshot_id: Option<String>,
    /// Active remote-storage mounts (`crate::http::routes::mounts`). Never
    /// re-applied on resume/fork/restore — a mount is a live guest FUSE
    /// process, already captured whole by Firecracker's own snapshot.
    /// Exists purely so `GET /sandboxes/:id/mounts` can list without a
    /// live guest round-trip.
    pub mounts: Vec<Mount>,
    /// Streamed background exec sessions (`kiln logs -f`, see
    /// `crate::http::routes::logs`). Not carried across resume/fork/restore,
    /// same as `pty_session_count` — always empty on a fresh `Sandbox`.
    pub log_sessions: Mutex<HashMap<String, Arc<crate::log_session::LogSession>>>,
    /// When the lifetime reaper destroys this sandbox; `None` = no limit. Set
    /// from the moment the VM is running (create, resume, fork and restore each
    /// start it), so a resumed sandbox gets a fresh span.
    pub lifetime_deadline: Option<Instant>,
}

/// The deadline for a sandbox that starts running now with `lifetime` to live.
pub fn lifetime_deadline(lifetime: Option<Duration>) -> Option<Instant> {
    lifetime.map(|d| Instant::now() + d)
}
