//! `LogSession`: daemon-side state for one streamed background exec
//! session (`kiln logs -f` — see `crate::http::routes::logs` for the full
//! design). Own file, not part of `http/routes/logs.rs`: pure state a
//! background pump task mutates and any number of WebSocket clients read
//! concurrently, no HTTP/axum concern — same state/surface seam as
//! `pool.rs`/`http/routes/pool.rs`.
//!
//! stdout/stderr merge into one buffer in arrival order (like a real
//! terminal), even though the wire protocol still tags each chunk by
//! stream on the way in. Bounded ring buffer: holds only the last
//! [`BUFFER_CAP_BYTES`], older bytes dropped and counted in
//! `truncated_bytes` so a late attacher is told history is missing rather
//! than handed a silent partial log. Not persisted, not carried across
//! resume/fork/restore — same as `Sandbox::pty_session_count`, a resumed
//! sandbox is a *new* `Sandbox` value even though the guest's memory
//! carries over, so every session it held ends with it or a daemon
//! restart.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::SystemTime;
use tokio::sync::broadcast;

/// Kept modest on purpose — this is meant to cover "what did this
/// command already print," not serve as a general log-storage system.
/// 1 MiB is enough for a very large amount of ordinary CLI/build output
/// while staying cheap to hold per session, per sandbox.
const BUFFER_CAP_BYTES: usize = 1024 * 1024;

/// Broadcast channel capacity, in messages (each chunk from the guest,
/// pre-merge — see `pump_exec_stream`), not bytes. Only matters for a
/// slow live subscriber: the replay buffer above is what makes
/// reattaching after falling behind actually work, so this just needs to
/// be large enough that an ordinary transient slowdown doesn't trigger a
/// `Lagged` error, not large enough to *be* the replay mechanism itself.
const BROADCAST_CAPACITY: usize = 1024;

/// One chunk of new data, or the final exit — what a live subscriber
/// receives after the initial replay. `Data` is deliberately not
/// `Bytes`/`Arc<[u8]>`-shared: chunks are small (bounded by the guest's
/// own read buffer size) and this project doesn't otherwise reach for a
/// shared-buffer type, so a plain owned `Vec<u8>` per broadcast message
/// stays consistent with everything else here.
#[derive(Clone, Debug)]
pub enum LogEvent {
    Data(Vec<u8>),
    Exit(i32),
}

struct Inner {
    buffer: VecDeque<u8>,
    truncated_bytes: u64,
    exit_code: Option<i32>,
    /// The guest killed the process for reaching its `timeout_secs`.
    timed_out: bool,
    sender: broadcast::Sender<LogEvent>,
}

pub struct LogSession {
    pub id: String,
    pub command: String,
    pub args: Vec<String>,
    pub started_at: SystemTime,
    /// Started with a stdin pipe, so `POST .../stdin` has something to write to.
    pub has_stdin: bool,
    inner: Mutex<Inner>,
}

impl LogSession {
    pub fn new(id: String, command: String, args: Vec<String>, has_stdin: bool) -> Self {
        let (sender, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            id,
            command,
            args,
            started_at: SystemTime::now(),
            has_stdin,
            inner: Mutex::new(Inner { buffer: VecDeque::new(), truncated_bytes: 0, exit_code: None, timed_out: false, sender }),
        }
    }

    /// Appends one chunk of (already stream-merged) output. A no-op past
    /// `finish()` in practice, since nothing calls this again once the
    /// pump task has already sent an `Exit` and returned — not enforced
    /// here, just how `routes::logs::pump_exec_stream` actually drives it.
    pub fn append(&self, data: &[u8]) {
        let mut inner = self.inner.lock().unwrap();
        inner.buffer.extend(data.iter().copied());
        let cap = BUFFER_CAP_BYTES;
        if inner.buffer.len() > cap {
            let overflow = inner.buffer.len() - cap;
            inner.buffer.drain(0..overflow);
            inner.truncated_bytes += overflow as u64;
        }
        // No receivers is the common case (no client currently attached)
        // and not an error -- the buffer above is what makes a *later*
        // attach see this data; broadcast is purely for whoever's
        // already watching live.
        let _ = inner.sender.send(LogEvent::Data(data.to_vec()));
    }

    /// Marks the session finished. Idempotent in effect (a second call
    /// would just overwrite the same `Some`), but `routes::logs`'s pump
    /// task only ever calls this once, right before it returns.
    pub fn finish(&self, exit_code: i32, timed_out: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.exit_code = Some(exit_code);
        inner.timed_out = timed_out;
        let _ = inner.sender.send(LogEvent::Exit(exit_code));
    }

    pub fn exit_code(&self) -> Option<i32> {
        self.inner.lock().unwrap().exit_code
    }

    /// Whether the guest killed the process for reaching its `timeout_secs`.
    pub fn timed_out(&self) -> bool {
        self.inner.lock().unwrap().timed_out
    }

    /// Waits up to `timeout` for the process to exit and returns its exit code,
    /// or `None` if it is still running. Subscribes before checking, under the
    /// same lock `finish` takes, so an exit cannot slip between the two.
    pub async fn wait_exit(&self, timeout: std::time::Duration) -> Option<i32> {
        let (_, _, exit_code, mut rx) = self.subscribe();
        if exit_code.is_some() {
            return exit_code;
        }
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Ok(LogEvent::Exit(code))) => return Some(code),
                Ok(Ok(LogEvent::Data(_))) => continue,
                // Fell behind on output: the exit may have been dropped from the queue.
                Ok(Err(broadcast::error::RecvError::Lagged(_))) => {
                    if let Some(code) = self.exit_code() {
                        return Some(code);
                    }
                }
                Ok(Err(broadcast::error::RecvError::Closed)) => return self.exit_code(),
                Err(_) => return self.exit_code(),
            }
        }
    }

    /// Replay-then-live-tail: everything currently buffered, plus a
    /// receiver for everything appended from this point on. Snapshotting
    /// the buffer and subscribing happen under the same lock `append`/
    /// `finish` take, so no byte is ever missed or double-delivered.
    pub fn subscribe(&self) -> (Vec<u8>, u64, Option<i32>, broadcast::Receiver<LogEvent>) {
        let inner = self.inner.lock().unwrap();
        let replay: Vec<u8> = inner.buffer.iter().copied().collect();
        (replay, inner.truncated_bytes, inner.exit_code, inner.sender.subscribe())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn append_then_subscribe_replays_everything_buffered_so_far() {
        let session = LogSession::new("s1".to_string(), "tail".to_string(), vec!["-f".to_string()], false);
        session.append(b"hello ");
        session.append(b"world");

        let (replay, truncated, exit_code, _rx) = session.subscribe();
        assert_eq!(replay, b"hello world");
        assert_eq!(truncated, 0);
        assert_eq!(exit_code, None);
    }

    #[test]
    fn subscribe_before_any_append_replays_nothing() {
        let session = LogSession::new("s1".to_string(), "echo".to_string(), vec![], false);
        let (replay, truncated, exit_code, _rx) = session.subscribe();
        assert!(replay.is_empty());
        assert_eq!(truncated, 0);
        assert_eq!(exit_code, None);
    }

    #[test]
    fn append_beyond_the_cap_drops_from_the_front_and_tracks_truncation() {
        let session = LogSession::new("s1".to_string(), "yes".to_string(), vec![], false);
        session.append(&vec![b'a'; BUFFER_CAP_BYTES]);
        session.append(b"tail-end");

        let (replay, truncated, _, _rx) = session.subscribe();
        assert_eq!(replay.len(), BUFFER_CAP_BYTES);
        assert!(replay.ends_with(b"tail-end"));
        assert_eq!(truncated, 8);
    }

    #[test]
    fn finish_records_the_exit_code_and_is_visible_to_a_later_subscriber() {
        let session = LogSession::new("s1".to_string(), "true".to_string(), vec![], false);
        session.append(b"done\n");
        session.finish(0, false);

        assert_eq!(session.exit_code(), Some(0));
        let (replay, _, exit_code, _rx) = session.subscribe();
        assert_eq!(replay, b"done\n");
        assert_eq!(exit_code, Some(0));
    }

    #[test]
    fn a_live_subscriber_receives_appends_and_the_final_exit() {
        let session = LogSession::new("s1".to_string(), "sh".to_string(), vec![], false);
        let (_replay, _, _, mut rx) = session.subscribe();

        session.append(b"line one\n");
        session.finish(7, false);

        match rx.try_recv() {
            Ok(LogEvent::Data(data)) => assert_eq!(data, b"line one\n"),
            other => panic!("expected a Data event, got {other:?}"),
        }
        match rx.try_recv() {
            Ok(LogEvent::Exit(code)) => assert_eq!(code, 7),
            other => panic!("expected an Exit event, got {other:?}"),
        }
    }

    #[test]
    fn attaching_after_finish_still_reports_the_exit_code_and_full_replay() {
        let session = LogSession::new("s1".to_string(), "sh".to_string(), vec![], false);
        session.append(b"only line\n");
        session.finish(1, false);

        let (replay, _, exit_code, _rx) = session.subscribe();
        assert_eq!(replay, b"only line\n");
        assert_eq!(exit_code, Some(1));
    }

    #[tokio::test]
    async fn wait_exit_returns_at_once_for_a_finished_session_and_records_a_timeout() {
        let session = LogSession::new("s1".to_string(), "sleep".to_string(), vec![], false);
        session.finish(143, true);
        assert_eq!(session.wait_exit(std::time::Duration::from_secs(5)).await, Some(143));
        assert!(session.timed_out());
    }

    #[tokio::test]
    async fn wait_exit_sees_an_exit_that_arrives_while_waiting() {
        let session = std::sync::Arc::new(LogSession::new("s1".to_string(), "sleep".to_string(), vec![], false));
        let finisher = session.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            finisher.append(b"output first\n");
            finisher.finish(0, false);
        });
        assert_eq!(session.wait_exit(std::time::Duration::from_secs(5)).await, Some(0));
        assert!(!session.timed_out());
    }

    #[tokio::test]
    async fn wait_exit_gives_up_at_the_deadline_while_the_process_still_runs() {
        let session = LogSession::new("s1".to_string(), "sleep".to_string(), vec![], false);
        let started = std::time::Instant::now();
        assert_eq!(session.wait_exit(std::time::Duration::from_millis(100)).await, None);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }
}
