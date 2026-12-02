//! Admission control for `max_sandboxes`: one place that decides whether
//! another sandbox may start running.
//!
//! A check against `sandboxes.len()` alone is racy: a create takes seconds
//! between passing the check and inserting its sandbox, so N concurrent
//! requests could all pass at `max - 1`. Each admitted request therefore holds
//! an `AdmissionGuard` for the whole operation, and the check counts those too.
//! The check and the count increment happen under the `sandboxes` lock, so
//! two requests cannot both take the last slot. Once the sandbox is inserted
//! it is counted twice until the guard drops, which can only refuse a request
//! early, never admit one too many.

use super::AppState;
use crate::http::error::AppError;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// A reserved slot under `max_sandboxes`; released on drop, so every exit path
/// of a create, resume, fork or restore gives it back.
pub struct AdmissionGuard {
    state: Arc<AppState>,
}

impl Drop for AdmissionGuard {
    fn drop(&mut self) {
        self.state.admitting.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Whether one more sandbox fits. Pure so the boundary is testable.
pub(crate) fn has_room(running: usize, admitting: usize, max: Option<usize>) -> bool {
    match max {
        None => true,
        Some(max) => running + admitting < max,
    }
}

impl AppState {
    /// Reserves a slot for a sandbox about to start running, or refuses with
    /// `429` when `max_sandboxes` are already running or being started.
    pub fn admit(self: &Arc<Self>) -> Result<AdmissionGuard, AppError> {
        let sandboxes = self.sandboxes.lock().unwrap();
        let running = sandboxes.len();
        let admitting = self.admitting.load(Ordering::SeqCst);
        if !has_room(running, admitting, self.config.max_sandboxes) {
            self.metrics.record_limit_rejection();
            let max = self.config.max_sandboxes.unwrap_or_default();
            return Err(AppError::TooManyRequests(format!(
                "sandbox limit reached: {running} running and {admitting} starting of max_sandboxes = {max}; \
                 stop or destroy a sandbox and retry, or raise SANDKILN_MAX_SANDBOXES"
            )));
        }
        self.admitting.fetch_add(1, Ordering::SeqCst);
        drop(sandboxes);
        Ok(AdmissionGuard { state: self.clone() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_limit_always_has_room() {
        assert!(has_room(10_000, 10_000, None));
    }

    #[test]
    fn room_exists_until_running_plus_starting_reaches_the_limit() {
        assert!(has_room(0, 0, Some(2)));
        assert!(has_room(1, 0, Some(2)));
        assert!(!has_room(2, 0, Some(2)));
        assert!(has_room(0, 1, Some(2)));
        assert!(!has_room(1, 1, Some(2)), "a request still starting holds its slot");
        assert!(!has_room(5, 0, Some(2)), "lowering the limit under a running count refuses new work");
    }
}
