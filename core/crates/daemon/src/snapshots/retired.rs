//! Retired snapshot checkpoints — the durable record behind "time-travel
//! restore" (`docs/design-notes/snapshots.md`). Without this,
//! `resume_snapshot_by_id` deletes what it resumes and the new sandbox
//! takes over the exact same rootfs file, making "restore an earlier
//! point" structurally impossible once you've moved forward.
//!
//! The fix: `resume_snapshot_by_id` (by default — see its own doc comment
//! for the `retain_history` opt-out) *retires* instead of deletes:
//! - `state.snap`/`mem.bin` move into this module's directory tree
//!   (`retired_root()`), same three-file-plus-`meta.json` shape as
//!   `snapshot.rs`.
//! - The referenced rootfs file is left **completely untouched** — the
//!   new live sandbox gets a fresh `clone_rootfs` copy instead, so a
//!   future write can never retroactively corrupt a checkpoint whose
//!   `state.snap` still describes the file as of the moment it was taken.
//!   This is the load-bearing property: without it, restoring could hand
//!   back a memory image believing bytes the shared, since-mutated rootfs
//!   no longer has.
//! - The record is inert data, not a live resource: it holds a
//!   `GuestAddr` + `host_octet`, **not** an `IpLease` — nothing is
//!   reserved from `NetworkManager`'s pool just by sitting in history. The
//!   IP is only claimed at *restore* time with `NetworkManager::try_reserve_ip`,
//!   which is atomic with the free pool (unlike `reconcile()`'s
//!   once-at-startup guarantee, a restore can race an already-live user
//!   of the same frozen guest address, or a sibling checkpoint of the same
//!   lineage). No tap is recorded or reserved at all: a restore plugs the
//!   guest into whichever tap is free.
//!
//! **Sequential, not branching**: restoring an old checkpoint doesn't
//! invalidate what came after it (like `git checkout` of an ancestor
//! commit doesn't delete its descendants) — it only requires nothing else
//! sharing this checkpoint's guest IP is live right now, the same
//! one-live-descendant rule `Snapshot::forked_into` enforces for fork,
//! generalized across a whole lineage. True parallel branching is a
//! separate, harder, still-open problem (see `snapshots/ops/fork.rs`) that
//! restoring never attempts.
//!
//! Restoring does **not** consume the checkpoint — same `clone_rootfs`
//! trick in reverse, so it can be restored again later, repeatedly.

use crate::state::{AttachedDrive, Mount};
use sandkiln_vmm::egress::EgressPolicy;
use sandkiln_vmm::network::GuestAddr;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One retired checkpoint — everything needed to restore it, minus any
/// actively-held resource (an `IpLease`). See the module doc comment.
/// `Clone` (unlike `Snapshot`, which holds an `IpLease` nothing should
/// silently duplicate) is safe here precisely because nothing in this
/// struct is exclusively held — `restore_snapshot_history_by_id` clones
/// one out from under a short-lived lock rather than removing it from
/// `AppState::retired_snapshots`, since restoring doesn't consume it.
#[derive(Clone)]
pub struct RetiredSnapshot {
    pub id: String,
    pub source_sandbox_id: String,
    pub snapshot_path: PathBuf,
    pub mem_file_path: PathBuf,
    /// Left exactly where it was at retirement — never moved, never
    /// mutated. The property that makes retiring safe at all.
    pub rootfs_path: PathBuf,
    /// The guest's frozen address, not a held lease — see the module doc
    /// comment. `host_octet` travels alongside since
    /// `NetworkManager::try_reserve_ip` needs it (same reason `SnapshotMeta`
    /// stores it).
    pub addr: GuestAddr,
    pub host_octet: u8,
    pub attached_drives: Vec<AttachedDrive>,
    pub image_id: Option<String>,
    pub tags: HashMap<String, String>,
    pub created_at: SystemTime,
    pub retired_at: SystemTime,
    pub name: Option<String>,
    /// Same lineage-parent-pointer meaning as `Snapshot::parent_snapshot_id`
    /// — carried over so history doesn't go dark on retirement.
    pub parent_snapshot_id: Option<String>,
    pub egress: Option<EgressPolicy>,
    /// Carried over from `Snapshot::mounts` — no credentials, nothing to
    /// re-apply on restore.
    pub mounts: Vec<Mount>,
    /// Carried over from `Snapshot::env`, restored onto the new sandbox
    /// unchanged.
    pub env: HashMap<String, String>,
    /// Carried over from `Snapshot::firecracker_version`.
    pub firecracker_version: Option<String>,
}

/// On-disk mirror of `RetiredSnapshot`, same "filesystem is the source of
/// truth" shape as `snapshot::SnapshotMeta` but deliberately not shared
/// with it as one type: a `Snapshot`'s metadata round-trips an
/// `IpLease` to reclaim at startup; a retired checkpoint's doesn't reclaim
/// anything until an explicit restore. Conflating the two would blur a
/// real hot-vs-dormant distinction into one struct with a flag.
#[derive(Serialize, Deserialize)]
struct RetiredSnapshotMeta {
    id: String,
    source_sandbox_id: String,
    rootfs_path: PathBuf,
    guest_ip: Ipv4Addr,
    gateway_ip: Ipv4Addr,
    guest_mac: String,
    host_octet: u8,
    attached_drives: Vec<AttachedDrive>,
    image_id: Option<String>,
    tags: HashMap<String, String>,
    created_at_unix: u64,
    retired_at_unix: u64,
    name: Option<String>,
    parent_snapshot_id: Option<String>,
    egress: Option<EgressPolicy>,
    #[serde(default)]
    mounts: Vec<Mount>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    firecracker_version: Option<String>,
}

impl RetiredSnapshot {
    /// Mirrors `Snapshot::persist`. A `tap_device` key from an older daemon is ignored on read.
    pub fn persist(&self, dir: &Path) -> io::Result<()> {
        let meta = RetiredSnapshotMeta {
            id: self.id.clone(),
            source_sandbox_id: self.source_sandbox_id.clone(),
            rootfs_path: self.rootfs_path.clone(),
            guest_ip: self.addr.guest_ip,
            gateway_ip: self.addr.gateway_ip,
            guest_mac: self.addr.guest_mac.clone(),
            host_octet: self.host_octet,
            attached_drives: self.attached_drives.clone(),
            image_id: self.image_id.clone(),
            tags: self.tags.clone(),
            created_at_unix: self.created_at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            retired_at_unix: self.retired_at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            name: self.name.clone(),
            parent_snapshot_id: self.parent_snapshot_id.clone(),
            egress: self.egress.clone(),
            mounts: self.mounts.clone(),
            env: self.env.clone(),
            firecracker_version: self.firecracker_version.clone(),
        };
        let json =
            serde_json::to_vec_pretty(&meta).map_err(|e| io::Error::other(format!("serializing retired-snapshot metadata: {e}")))?;
        crate::snapshots::layout::write_atomically(&crate::snapshots::layout::meta_path(dir), &json)
    }
}

/// Sibling of `snapshot::snapshots_root()`, deliberately a separate root:
/// `snapshot::reconcile` expects every entry under its root to be a hot,
/// lease-holding `Snapshot` — mixing in lease-free checkpoints there would
/// break that assumption for no benefit.
pub fn retired_root() -> PathBuf {
    crate::storage::retired_root()
}

/// Where one retired checkpoint's state, memory, and metadata files live.
pub fn retired_dir(id: &str) -> PathBuf {
    retired_root().join(id)
}

/// Scans `retired_root()`, mirroring `snapshot::reconcile`'s shape.
/// **Never touches `NetworkManager`** — a retired checkpoint holds no
/// live lease, nothing to reclaim. Call at startup alongside
/// `snapshot::reconcile`; order between the two doesn't matter.
pub fn reconcile() -> HashMap<String, RetiredSnapshot> {
    let mut retired = HashMap::new();
    let entries = match fs::read_dir(retired_root()) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return retired,
        Err(e) => {
            tracing::warn!(error = %e, dir = %retired_root().display(), "failed to scan the snapshot-history directory on startup — treating it as having nothing to reconcile");
            return retired;
        }
    };

    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!(error = %e, dir = %retired_root().display(), "failed to read a directory entry while scanning snapshot history");
                continue;
            }
        };
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let Some(id) = dir.file_name().and_then(|s| s.to_str()) else {
            continue;
        };

        if let Some(checkpoint) = load_one(&dir, id) {
            tracing::info!(retired_snapshot_id = %id, "reconciled a retired snapshot checkpoint from disk");
            retired.insert(id.to_string(), checkpoint);
        }
    }
    retired
}

/// Loads and validates one retired-checkpoint directory. `None` (having
/// already logged why) for anything that isn't a complete, valid one —
/// same three-cases-of-invalid shape as `snapshot::load_one`.
fn load_one(dir: &Path, id: &str) -> Option<RetiredSnapshot> {
    let meta_file = crate::snapshots::layout::meta_path(dir);
    let state_file = crate::snapshots::layout::state_path(dir);
    let mem_file = crate::snapshots::layout::mem_path(dir);

    let meta_exists = meta_file.is_file();
    let state_exists = state_file.is_file();
    let mem_exists = mem_file.is_file();

    if !meta_exists && !state_exists && !mem_exists {
        return None;
    }
    if !(meta_exists && state_exists && mem_exists) {
        tracing::warn!(
            retired_snapshot_id = %id,
            meta_exists,
            state_exists,
            mem_exists,
            "incomplete retired-snapshot directory found on startup (likely a crash mid-retire) \
             — skipping; files are left on disk for manual inspection rather than guessed at"
        );
        return None;
    }

    let bytes = match fs::read(&meta_file) {
        Ok(bytes) => bytes,
        Err(e) => {
            tracing::warn!(retired_snapshot_id = %id, error = %e, "failed to read retired-snapshot metadata file — skipping");
            return None;
        }
    };
    let meta: RetiredSnapshotMeta = match serde_json::from_slice(&bytes) {
        Ok(meta) => meta,
        Err(e) => {
            tracing::warn!(retired_snapshot_id = %id, error = %e, "retired-snapshot metadata file is corrupt — skipping");
            return None;
        }
    };
    if meta.id != id {
        tracing::warn!(
            retired_snapshot_id = %id,
            meta_id = %meta.id,
            "retired-snapshot metadata id does not match its directory name — skipping"
        );
        return None;
    }

    Some(RetiredSnapshot {
        id: meta.id,
        source_sandbox_id: meta.source_sandbox_id,
        snapshot_path: state_file,
        mem_file_path: mem_file,
        rootfs_path: meta.rootfs_path,
        addr: GuestAddr {
            guest_ip: meta.guest_ip,
            gateway_ip: meta.gateway_ip,
            guest_mac: meta.guest_mac,
        },
        host_octet: meta.host_octet,
        attached_drives: meta.attached_drives,
        image_id: meta.image_id,
        tags: meta.tags,
        created_at: UNIX_EPOCH + Duration::from_secs(meta.created_at_unix),
        retired_at: UNIX_EPOCH + Duration::from_secs(meta.retired_at_unix),
        name: meta.name,
        parent_snapshot_id: meta.parent_snapshot_id,
        egress: meta.egress,
        mounts: meta.mounts,
        env: meta.env,
        firecracker_version: meta.firecracker_version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(test_name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("sandkiln-retired-test-{test_name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn sample_checkpoint(id: &str, dir: &Path) -> RetiredSnapshot {
        RetiredSnapshot {
            id: id.to_string(),
            source_sandbox_id: "sandbox-1".to_string(),
            snapshot_path: crate::snapshots::layout::state_path(dir),
            mem_file_path: crate::snapshots::layout::mem_path(dir),
            rootfs_path: PathBuf::from("/tmp/sandkiln-rootfs-1.ext4"),
            addr: GuestAddr {
                guest_ip: "172.16.0.5".parse().unwrap(),
                gateway_ip: "172.16.0.1".parse().unwrap(),
                guest_mac: "AA:FC:00:00:05:05".to_string(),
            },
            host_octet: 5,
            attached_drives: vec![AttachedDrive { drive_id: "d1".to_string(), read_only: true }],
            image_id: Some("base-image".to_string()),
            tags: HashMap::from([("env".to_string(), "test".to_string())]),
            created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            retired_at: UNIX_EPOCH + Duration::from_secs(1_700_000_500),
            name: Some("sample-checkpoint".to_string()),
            parent_snapshot_id: Some("snap-parent-1".to_string()),
            egress: None,
            env: HashMap::from([("API_KEY".to_string(), "shh".to_string())]),
            firecracker_version: Some("v1.18.0".to_string()),
            mounts: vec![Mount {
                id: "mount-1".to_string(),
                bucket: "my-bucket".to_string(),
                endpoint: "https://s3.example.com".to_string(),
                mount_path: "/mnt/data".to_string(),
                read_only: false,
            }],
        }
    }

    #[test]
    fn persist_then_load_one_round_trips_every_field() {
        let t = TempDir::new("round-trip");
        fs::write(crate::snapshots::layout::state_path(&t.path), b"state").unwrap();
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();

        let checkpoint = sample_checkpoint("retired-1", &t.path);
        checkpoint.persist(&t.path).unwrap();

        let loaded = load_one(&t.path, "retired-1").expect("a fully-written retired checkpoint must reconcile");
        assert_eq!(loaded.id, "retired-1");
        assert_eq!(loaded.source_sandbox_id, "sandbox-1");
        assert_eq!(loaded.rootfs_path, PathBuf::from("/tmp/sandkiln-rootfs-1.ext4"));
        assert_eq!(loaded.addr.guest_ip, "172.16.0.5".parse::<Ipv4Addr>().unwrap());
        assert_eq!(loaded.host_octet, 5);
        assert_eq!(loaded.attached_drives, vec![AttachedDrive { drive_id: "d1".to_string(), read_only: true }]);
        assert_eq!(loaded.image_id, Some("base-image".to_string()));
        assert_eq!(loaded.tags.get("env"), Some(&"test".to_string()));
        assert_eq!(loaded.created_at.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1_700_000_000);
        assert_eq!(loaded.retired_at.duration_since(UNIX_EPOCH).unwrap().as_secs(), 1_700_000_500);
        assert_eq!(loaded.name.as_deref(), Some("sample-checkpoint"));
        assert_eq!(loaded.parent_snapshot_id.as_deref(), Some("snap-parent-1"));
        assert_eq!(loaded.env.get("API_KEY"), Some(&"shh".to_string()));
        assert_eq!(loaded.firecracker_version.as_deref(), Some("v1.18.0"));
        assert_eq!(
            loaded.mounts,
            vec![Mount {
                id: "mount-1".to_string(),
                bucket: "my-bucket".to_string(),
                endpoint: "https://s3.example.com".to_string(),
                mount_path: "/mnt/data".to_string(),
                read_only: false,
            }]
        );
    }

    /// A checkpoint persisted by an older daemon names the tap it was frozen
    /// with. That name is meaningless now (a restore leases any free tap) and
    /// must neither block loading nor survive into the record.
    #[test]
    fn load_one_ignores_the_tap_device_key_an_older_daemon_wrote() {
        let t = TempDir::new("legacy-tap-key");
        fs::write(crate::snapshots::layout::state_path(&t.path), b"state").unwrap();
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();
        let mut meta: serde_json::Value = {
            sample_checkpoint("retired-legacy", &t.path).persist(&t.path).unwrap();
            serde_json::from_slice(&fs::read(crate::snapshots::layout::meta_path(&t.path)).unwrap()).unwrap()
        };
        assert!(meta.get("tap_device").is_none(), "new metadata must not record a tap");
        meta["tap_device"] = serde_json::json!("sktap99");
        fs::write(crate::snapshots::layout::meta_path(&t.path), serde_json::to_vec(&meta).unwrap()).unwrap();

        let loaded = load_one(&t.path, "retired-legacy").expect("legacy metadata must still load");
        assert_eq!(loaded.host_octet, 5);
    }

    #[test]
    fn load_one_skips_a_directory_missing_state_snap() {
        let t = TempDir::new("missing-state");
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();
        sample_checkpoint("retired-2", &t.path).persist(&t.path).unwrap();
        // state.snap deliberately never written.

        assert!(load_one(&t.path, "retired-2").is_none());
    }

    #[test]
    fn load_one_skips_a_directory_missing_meta_json() {
        let t = TempDir::new("missing-meta");
        fs::write(crate::snapshots::layout::state_path(&t.path), b"state").unwrap();
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();
        // meta.json deliberately never written.

        assert!(load_one(&t.path, "retired-3").is_none());
    }

    #[test]
    fn load_one_skips_a_directory_with_corrupt_metadata() {
        let t = TempDir::new("corrupt-meta");
        fs::write(crate::snapshots::layout::state_path(&t.path), b"state").unwrap();
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();
        fs::write(crate::snapshots::layout::meta_path(&t.path), b"not valid json{{{").unwrap();

        assert!(load_one(&t.path, "retired-4").is_none());
    }

    #[test]
    fn load_one_ignores_an_empty_unrelated_directory_without_warning_fields() {
        let t = TempDir::new("empty-dir");
        assert!(load_one(&t.path, "not-a-checkpoint").is_none());
    }

    #[test]
    fn load_one_returns_none_when_metadata_id_does_not_match_directory_name() {
        let t = TempDir::new("id-mismatch");
        fs::write(crate::snapshots::layout::state_path(&t.path), b"state").unwrap();
        fs::write(crate::snapshots::layout::mem_path(&t.path), b"mem").unwrap();
        sample_checkpoint("a-different-id", &t.path).persist(&t.path).unwrap();

        assert!(load_one(&t.path, "dir-name-that-does-not-match").is_none());
    }
}
