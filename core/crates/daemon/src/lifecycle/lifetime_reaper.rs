//! Destroys sandboxes that have run past their maximum lifetime
//! (`max_sandbox_lifetime_secs`, or a create request's own shorter
//! `max_lifetime_secs`).
//!
//! The limit is a resource ceiling, so expiry is a full destroy, not a
//! snapshot: nothing is kept on disk and the history row ends as
//! `lifetime_exceeded`. It runs every second, like the VM watcher, because a
//! per-request lifetime can be much shorter than any configured timeout and a
//! scan of the sandbox map is cheap. The deadline lives on the sandbox
//! (`Sandbox::lifetime_deadline`), set when the VM starts running, so a resume
//! starts a new span.

use crate::lifecycle::stop::destroy_with_reason;
use crate::state::AppState;
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHECK_INTERVAL: Duration = Duration::from_secs(1);

pub async fn run(state: Arc<AppState>) {
    loop {
        tokio::time::sleep(CHECK_INTERVAL).await;
        expire_overdue(&state, Instant::now()).await;
    }
}

/// Pulled out of the scan so the boundary is directly testable.
pub(crate) fn is_expired(deadline: Option<Instant>, now: Instant) -> bool {
    deadline.is_some_and(|deadline| now >= deadline)
}

fn find_expired(state: &AppState, now: Instant) -> Vec<String> {
    let sandboxes = state.sandboxes.lock().unwrap();
    sandboxes.iter().filter(|(_, sandbox)| is_expired(sandbox.lifetime_deadline, now)).map(|(id, _)| id.clone()).collect()
}

async fn expire_overdue(state: &Arc<AppState>, now: Instant) {
    for id in find_expired(state, now) {
        tracing::info!(sandbox_id = %id, "sandbox reached its maximum lifetime: destroying it");
        // An error means a request stopped it between the scan and here.
        if destroy_with_reason(state.clone(), id.clone(), sandkiln_store::EndReason::LifetimeExceeded).await.is_ok() {
            state.metrics.record_lifetime_expiration();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_deadline_never_expires() {
        assert!(!is_expired(None, Instant::now()));
    }

    #[test]
    fn expires_at_the_deadline_and_not_before() {
        let now = Instant::now();
        assert!(!is_expired(Some(now + Duration::from_secs(1)), now));
        assert!(is_expired(Some(now), now));
        assert!(is_expired(Some(now), now + Duration::from_secs(1)));
    }
}
