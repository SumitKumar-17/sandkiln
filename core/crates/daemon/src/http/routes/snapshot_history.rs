//! `GET /snapshots/history` and `POST /snapshots/history/:id/restore` —
//! the caller-facing half of "time-travel restore." See
//! `crate::snapshots::retired`'s doc comment for the full design (why a
//! retired checkpoint holds no live lease, what makes retiring safe).

use crate::http::error::AppError;
use crate::sandbox::Sandbox;
use crate::snapshots::retired::RetiredSnapshot;
use crate::state::AppState;
use crate::tracing_util::spawn_blocking_in_current_span;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

pub fn router() -> Router<Arc<AppState>> {
    Router::new()
        .route("/snapshots/history", get(list_snapshot_history))
        .route("/snapshots/history/:id/restore", post(restore_snapshot_history))
        .route("/snapshots/history/:id", delete(delete_snapshot_history))
}

#[derive(Serialize)]
pub struct RetiredSnapshotSummary {
    id: String,
    source_sandbox_id: String,
    created_at_unix: u64,
    retired_at_unix: u64,
    tags: HashMap<String, String>,
    name: Option<String>,
    /// See `RetiredSnapshot::parent_snapshot_id`. With
    /// `?parent_snapshot_id=<id>` below, walks a lineage's retired history
    /// the same way `list_snapshots` walks live lineage.
    parent_snapshot_id: Option<String>,
}

#[derive(Serialize)]
pub struct ListSnapshotHistoryResponse {
    checkpoints: Vec<RetiredSnapshotSummary>,
}

/// Same two filters as `routes::snapshot::list_snapshots`.
pub async fn list_snapshot_history(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HashMap<String, String>>,
) -> Json<ListSnapshotHistoryResponse> {
    let source_sandbox_id_filter = query.get("source_sandbox_id").map(String::as_str);
    let parent_snapshot_id_filter = query.get("parent_snapshot_id").map(String::as_str);

    let checkpoints = state
        .retired_snapshots
        .lock()
        .unwrap()
        .values()
        .filter(|r| source_sandbox_id_filter.is_none_or(|wanted| r.source_sandbox_id == wanted))
        .filter(|r| parent_snapshot_id_filter.is_none_or(|wanted| r.parent_snapshot_id.as_deref() == Some(wanted)))
        .map(|r| RetiredSnapshotSummary {
            id: r.id.clone(),
            source_sandbox_id: r.source_sandbox_id.clone(),
            created_at_unix: r.created_at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            retired_at_unix: r.retired_at.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            tags: r.tags.clone(),
            name: r.name.clone(),
            parent_snapshot_id: r.parent_snapshot_id.clone(),
        })
        .collect();
    Json(ListSnapshotHistoryResponse { checkpoints })
}

#[derive(Serialize)]
pub struct RestoreSnapshotHistoryResponse {
    id: String,
}

/// Thin HTTP wrapper; see `restore_snapshot_history_by_id` for the
/// mechanics.
#[tracing::instrument(skip(state))]
pub async fn restore_snapshot_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<Json<RestoreSnapshotHistoryResponse>, AppError> {
    let _admission = state.admit()?;
    let new_id = restore_snapshot_history_by_id(state, id).await?;
    Ok(Json(RestoreSnapshotHistoryResponse { id: new_id }))
}

/// Does **not** consume the checkpoint — "rewind," not "pop," it stays in
/// `AppState::retired_snapshots`, restorable again later. The resulting
/// sandbox owns everything outright: the checkpoint's guest IP, claimed
/// atomically below (a restore can race live use of the same address, or a
/// sibling checkpoint of the lineage), a tap leased fresh at resume time (the
/// checkpoint froze none), and its own private rootfs clone (never the
/// checkpoint's file, so nothing it does can corrupt future restores) —
/// so unlike a fork it stays snapshottable: `source_snapshot_id: None`,
/// resume's convention. `parent_snapshot_id` records where it came from.
pub(crate) async fn restore_snapshot_history_by_id(state: Arc<AppState>, id: String) -> Result<String, AppError> {
    let retired: RetiredSnapshot =
        state.retired_snapshots.lock().unwrap().get(&id).cloned().ok_or_else(|| AppError::NotFound(id.clone()))?;

    state.check_snapshot_version(&id, retired.firecracker_version.as_deref())?;

    // A checkpoint's name is inert while it sits in history (destroying
    // its holder frees the name for reuse, on purpose), so restoring must
    // re-check it's still free now, under the same per-name lock every
    // other claiming path uses.
    let _name_guard = match &retired.name {
        Some(name) => {
            if let Some(holder) = state.name_holder(name) {
                return Err(AppError::Conflict(format!(
                    "checkpoint {id}'s name '{name}' is currently claimed by {holder} — stop or destroy it first"
                )));
            }
            Some(state.lock_name(name).await)
        }
        None => None,
    };

    // Claimed before the slow clone/resume so the identity is held throughout.
    // `try_reserve_ip` takes the octet out of the free pool atomically, so
    // exactly one of two concurrent restores of one lineage (its checkpoints
    // share an IP) gets it, as does a live sandbox against a restore.
    let guest_ip = retired.addr.guest_ip;
    let ip_lease = match state.network.try_reserve_ip(retired.addr.clone(), retired.host_octet) {
        Some(lease) => lease,
        None => {
            let holder = state.guest_ip_holder(guest_ip).unwrap_or_else(|| "another restore or a sandbox being created".to_string());
            return Err(AppError::Conflict(format!(
                "checkpoint {id}'s guest IP {guest_ip} is currently in use by {holder} — stop or destroy it first"
            )));
        }
    };

    let new_id = Uuid::new_v4().to_string();
    let new_rootfs_path = crate::storage::rootfs_path(&new_id);
    if let Err(e) = spawn_blocking_in_current_span("restore rootfs clone task panicked", {
        let source = retired.rootfs_path.clone();
        let dest = new_rootfs_path.clone();
        let state = state.clone();
        move || crate::lifecycle::create::clone_rootfs(&source, &dest, &state.metrics)
    })
    .await
    {
        state.network.release_ip(ip_lease);
        return Err(AppError::from(e));
    }

    // `Some(clone)`: the restored VM writes to its own disk, never the retired
    // checkpoint's, which must stay pristine so it can be restored again.
    let result = crate::snapshots::ops::resume::resume_vm(
        &state,
        retired.snapshot_path.clone(),
        retired.mem_file_path.clone(),
        Some(new_rootfs_path.clone()),
        retired.firecracker_version.as_deref(),
    )
    .await;
    let (vm, tap) = match result {
        Ok(resumed) => resumed,
        Err(e) => {
            let _ = std::fs::remove_file(&new_rootfs_path);
            state.network.release_ip(ip_lease);
            return Err(AppError::from(e));
        }
    };

    let lease = ip_lease.with_tap(tap);
    let tap_device = lease.config.tap_device.clone();

    let sandbox = Sandbox {
        id: new_id.clone(),
        vm,
        network: Some(lease),
        fork_network: None,
        rootfs_path: new_rootfs_path,
        attached_drives: retired.attached_drives.clone(),
        image_id: retired.image_id.clone(),
        // `Vm::resume` always spawns directly — never jailed, so there's
        // no uid/gid allocation to track here, same as a plain resume.
        jail_id: None,
        tags: retired.tags.clone(),
        created_at: SystemTime::now(),
        last_activity: std::sync::Mutex::new(std::time::Instant::now()),
        source_snapshot_id: None,
        name: retired.name.clone(),
        pty_session_count: Default::default(),
        source_pool_id: None,
        egress: retired.egress.clone(),
        env: retired.env.clone(),
        parent_snapshot_id: Some(retired.id.clone()),
        // Carried straight over, not re-applied -- a mount is a live
        // guest-side FUSE process, restored along with everything else
        // in the checkpoint's memory image. See
        // `crate::http::routes::mounts`'s module doc comment.
        mounts: retired.mounts.clone(),
        log_sessions: Default::default(),
        lifetime_deadline: crate::sandbox::lifetime_deadline(state.config.max_sandbox_lifetime),
    };
    state.sandboxes.lock().unwrap().insert(new_id.clone(), sandbox);

    // Re-applied idempotently, not assumed still installed -- same
    // reasoning as `resume_snapshot_by_id`: a warning, not fatal, since
    // tearing down a freshly restored sandbox over an iptables hiccup is
    // worse than a security warning for a best-effort hardening layer.
    if let Some(policy) = &retired.egress {
        if let Err(e) = sandkiln_vmm::egress::apply(guest_ip, &tap_device, state.network.uplink(), policy) {
            tracing::error!(
                sandbox_id = %new_id, error = %e,
                "failed to re-apply this sandbox's egress policy after restoring a retired checkpoint — \
                 it is running WITHOUT its configured network restrictions enforced"
            );
        }
    }

    Ok(new_id)
}

/// Deletes a retired checkpoint outright (`state.snap`/`mem.bin` plus its
/// private rootfs). Not a nice-to-have: retiring is now the default on
/// every resume, so without this disk usage grows unbounded. **Found
/// live**: manual testing filled a 468GB disk to 100% via ordinary
/// resumes alone, each retiring a full-RAM checkpoint nothing cleaned up.
///
/// Which retired checkpoints to delete so at most `max` remain: the oldest
/// first. `max == 0` means unlimited. Pure, so the policy is unit-tested
/// without a daemon.
pub(crate) fn evict_candidates(retired: &[(String, SystemTime)], max: usize) -> Vec<String> {
    if max == 0 || retired.len() <= max {
        return Vec::new();
    }
    let mut by_age: Vec<&(String, SystemTime)> = retired.iter().collect();
    by_age.sort_by_key(|(_, at)| *at);
    by_age[..retired.len() - max].iter().map(|(id, _)| id.clone()).collect()
}

/// Deletes the oldest retired checkpoints beyond `retained_checkpoints_max`.
/// Called after every retiring resume: without it each resume left a full-RAM
/// snapshot plus a rootfs behind forever and filled disks. Removed from the
/// map before the files are touched, like `delete_snapshot_history`.
pub(crate) async fn enforce_retention(state: &Arc<AppState>) {
    let evicted: Vec<RetiredSnapshot> = {
        let mut retired = state.retired_snapshots.lock().unwrap();
        let listing: Vec<(String, SystemTime)> = retired.iter().map(|(id, r)| (id.clone(), r.retired_at)).collect();
        evict_candidates(&listing, state.config.retained_checkpoints_max)
            .into_iter()
            .filter_map(|id| retired.remove(&id))
            .collect()
    };
    if evicted.is_empty() {
        return;
    }
    tracing::info!(count = evicted.len(), max = state.config.retained_checkpoints_max, "evicting the oldest retired checkpoints over the retention cap");
    spawn_blocking_in_current_span("evict retired checkpoints task panicked", move || {
        for retired in evicted {
            let _ = std::fs::remove_file(&retired.rootfs_path);
            if let Some(dir) = retired.snapshot_path.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    })
    .await;
}

/// Removed from `AppState::retired_snapshots` *before* the files are
/// touched (same remove-before-act ordering as `resume_snapshot_by_id`)
/// so a concurrent restore's lookup is atomic, never racing a
/// half-deleted one.
#[tracing::instrument(skip(state))]
pub async fn delete_snapshot_history(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Result<StatusCode, AppError> {
    let retired = state.retired_snapshots.lock().unwrap().remove(&id).ok_or_else(|| AppError::NotFound(id.clone()))?;
    spawn_blocking_in_current_span("delete retired checkpoint task panicked", move || {
        let _ = std::fs::remove_file(&retired.rootfs_path);
        if let Some(dir) = retired.snapshot_path.parent() {
            let _ = std::fs::remove_dir_all(dir);
        }
    })
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod retention_tests {
    use super::*;
    use std::time::Duration;

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn under_or_at_the_cap_evicts_nothing() {
        let r = vec![("a".to_string(), at(1)), ("b".to_string(), at(2))];
        assert!(evict_candidates(&r, 2).is_empty());
        assert!(evict_candidates(&r, 5).is_empty());
    }

    #[test]
    fn over_the_cap_evicts_the_oldest_first() {
        let r = vec![("new".to_string(), at(30)), ("old".to_string(), at(10)), ("mid".to_string(), at(20))];
        assert_eq!(evict_candidates(&r, 2), vec!["old".to_string()]);
        let mut two = evict_candidates(&r, 1);
        two.sort();
        assert_eq!(two, vec!["mid".to_string(), "old".to_string()]);
    }

    #[test]
    fn zero_means_unlimited() {
        let r: Vec<(String, SystemTime)> = (0..100).map(|i| (i.to_string(), at(i))).collect();
        assert!(evict_candidates(&r, 0).is_empty());
    }
}
