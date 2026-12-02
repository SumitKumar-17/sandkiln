//! Streamed background exec sessions — a fundamentally different shape
//! from `handler.rs`'s one-request-one-response exec, and from `pty.rs`'s
//! raw byte passthrough: a connection here reads one framed
//! `ExecStreamHandshake`, spawns that command with its stdout/stderr
//! piped (no controlling terminal, unlike a PTY session — this is for a
//! long-running background command, not an interactive shell), then
//! keeps sending framed `ExecStreamEvent`s back — one per chunk of
//! output, in the order produced — until the process exits, ending with
//! exactly one `Exit` before closing. See
//! `sandkiln_protocol::EXEC_STREAM_PORT`'s own doc comment for why this
//! gets a third port rather than a new `Request` variant or reusing
//! `PTY_PORT`.
//!
//! The process runs in its own process group so the whole tree can be
//! signalled, and a handshake with a `session_id` registers it in
//! `sessions` so a request on the ordinary agent port can kill it or write to
//! its stdin. A handshake `timeout_secs` makes the agent itself kill the
//! group when it is reached: SIGTERM, then SIGKILL after a grace period.
//!
//! No concurrent-session cap enforced here, same reasoning as `pty.rs`:
//! that's a host-side (daemon) concern, tracked per sandbox without this
//! process needing any cross-connection state.

use base64::Engine;
use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use sandkiln_protocol::{decode_exec_stream_handshake, encode_exec_stream_event, read_message, write_message, ExecStreamEvent, ExecStreamHandshake};
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use vsock::VsockStream;

/// How long a timed-out process group gets after SIGTERM before SIGKILL.
const TERM_GRACE: Duration = Duration::from_secs(2);

/// Handles one accepted [`sandkiln_protocol::EXEC_STREAM_PORT`]
/// connection start to finish. Blocks the calling thread for the whole
/// session — callers (see `main.rs`) spawn one OS thread per connection,
/// same as `pty::handle_connection`, since a background command can run
/// for a long time.
pub fn handle_connection(mut stream: VsockStream) {
    let handshake = match read_handshake(&mut stream) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("exec-stream: failed to read handshake: {e}");
            return;
        }
    };
    run_session(stream, handshake, TERM_GRACE);
}

/// The session itself, over any writer so it can be tested without vsock.
fn run_session(mut out: impl Write, handshake: ExecStreamHandshake, term_grace: Duration) {
    let mut command = Command::new(&handshake.command);
    command
        .args(&handshake.args)
        .envs(&handshake.env)
        .stdin(if handshake.stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Its own group: the whole tree can be signalled as one, and the
        // agent can never be in it.
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            let (exit_code, msg) = spawn_failure_event(&handshake.command, &e);
            let _ = send_event(&mut out, &ExecStreamEvent::Stderr { data_base64: base64_encode(msg.as_bytes()) });
            let _ = send_event(&mut out, &ExecStreamEvent::Exit { exit_code, timed_out: false });
            return;
        }
    };

    let pgid = Pid::from_raw(child.id() as i32);
    // Held until the Exit event is sent: a finished session must not stay
    // signallable under a process group id that may be reused.
    // A stdin pipe with no session to write through is dropped here, which
    // closes it: the process sees end of input instead of waiting forever.
    let stdin = child.stdin.take();
    let _registration = handshake.session_id.as_deref().map(|id| crate::sessions::register_stream(id, pgid, stdin));
    let timed_out = Arc::new(AtomicBool::new(false));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    if let Some(secs) = handshake.timeout_secs {
        spawn_deadline(pgid, Duration::from_secs(secs), term_grace, timed_out.clone(), done_rx);
    }

    pump_and_wait(&mut out, &mut child, &timed_out);
    // Wakes the deadline thread so it ends instead of waiting out its timer.
    drop(done_tx);
}

/// Kills the process group when `timeout` passes before the session ends: SIGTERM
/// first so the command can clean up, SIGKILL after `grace` for whatever
/// remains. Ends as soon as `done` is dropped (the session finished).
fn spawn_deadline(pgid: Pid, timeout: Duration, grace: Duration, timed_out: Arc<AtomicBool>, done: mpsc::Receiver<()>) {
    thread::spawn(move || {
        if done.recv_timeout(timeout) != Err(RecvTimeoutError::Timeout) {
            return;
        }
        timed_out.store(true, Ordering::SeqCst);
        let _ = killpg(pgid, Signal::SIGTERM);
        if done.recv_timeout(grace) == Err(RecvTimeoutError::Timeout) {
            let _ = killpg(pgid, Signal::SIGKILL);
        }
    });
}

/// Same convention as a plain exec: 127/126 and a shell-style line when the
/// command cannot be started, the old generic message and -1 for anything else.
fn spawn_failure_event(command: &str, err: &std::io::Error) -> (i32, String) {
    crate::handler::spawn_failure(command, err).unwrap_or_else(|| (-1, format!("exec-stream: failed to spawn {command}: {err}\n")))
}

/// The shell convention: a process's own exit code, or 128 plus the signal that
/// killed it, so a killed session reads 143 or 137 instead of an anonymous -1.
fn exit_code_of(status: ExitStatus) -> i32 {
    status.code().or_else(|| status.signal().map(|s| 128 + s)).unwrap_or(-1)
}

fn read_handshake(stream: &mut VsockStream) -> std::io::Result<ExecStreamHandshake> {
    let payload = read_message(stream)?;
    decode_exec_stream_handshake(&payload).map_err(std::io::Error::from)
}

fn send_event(stream: &mut impl Write, event: &ExecStreamEvent) -> std::io::Result<()> {
    let payload = encode_exec_stream_event(event).map_err(std::io::Error::from)?;
    write_message(stream, &payload)
}

fn base64_encode(data: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(data)
}

/// Reads the child's stdout and stderr concurrently (each on its own
/// thread, since either pipe can fill up and block if only read
/// sequentially), funnels both into one channel so this function's own
/// thread is the *only* one that ever writes to `out` — avoiding any
/// need to synchronize concurrent writers, since a single thread writing
/// one message at a time can never interleave two messages' framing.
/// Waits for the child only after both pipes have hit EOF, never before
/// — waiting first risks deadlock if the child is still blocked writing
/// to a pipe nobody's draining yet.
fn pump_and_wait(out: &mut impl Write, child: &mut Child, timed_out: &AtomicBool) {
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");

    let (tx, rx) = mpsc::channel::<ExecStreamEvent>();

    let stdout_tx = tx.clone();
    let stdout_thread = thread::spawn(move || pump_reader(stdout, stdout_tx, true));
    let stderr_thread = thread::spawn(move || pump_reader(stderr, tx, false));

    for event in rx {
        if send_event(out, &event).is_err() {
            break;
        }
    }

    let _ = stdout_thread.join();
    let _ = stderr_thread.join();

    let exit_code = match child.wait() {
        Ok(status) => exit_code_of(status),
        Err(_) => -1,
    };
    let _ = send_event(out, &ExecStreamEvent::Exit { exit_code, timed_out: timed_out.load(Ordering::SeqCst) });
}

fn pump_reader(mut reader: impl Read, tx: mpsc::Sender<ExecStreamEvent>, is_stdout: bool) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let data_base64 = base64_encode(&buf[..n]);
                let event = if is_stdout { ExecStreamEvent::Stdout { data_base64 } } else { ExecStreamEvent::Stderr { data_base64 } };
                if tx.send(event).is_err() {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sandkiln_protocol::{decode_exec_stream_event, SessionSignal};
    use std::collections::HashMap;
    use std::io::Cursor;
    use std::time::Instant;

    fn spawn_err(command: &str) -> std::io::Error {
        Command::new(command).stdout(Stdio::null()).spawn().unwrap_err()
    }

    #[test]
    fn missing_command_exits_127_with_a_readable_line() {
        let (code, msg) = spawn_failure_event("sk-no-such-command", &spawn_err("sk-no-such-command"));
        assert_eq!((code, msg.as_str()), (127, "sk-no-such-command: command not found\n"));
    }

    #[test]
    fn directory_exits_126() {
        let (code, msg) = spawn_failure_event("/tmp", &spawn_err("/tmp"));
        assert_eq!((code, msg.as_str()), (126, "/tmp: Is a directory\n"));
    }

    #[test]
    fn other_errors_keep_minus_one_and_the_cause() {
        let (code, msg) = spawn_failure_event("x", &std::io::Error::from_raw_os_error(libc::ENOMEM));
        assert_eq!(code, -1);
        assert!(msg.starts_with("exec-stream: failed to spawn x: "), "{msg}");
    }

    /// Runs one session to the end against an in-memory writer and returns the
    /// decoded events, plus how long it took.
    fn run(handshake: ExecStreamHandshake, grace: Duration) -> (Vec<ExecStreamEvent>, Duration) {
        let mut wire = Vec::new();
        let started = Instant::now();
        run_session(&mut wire, handshake, grace);
        let elapsed = started.elapsed();
        let mut cursor = Cursor::new(wire);
        let mut events = Vec::new();
        while let Ok(raw) = read_message(&mut cursor) {
            events.push(decode_exec_stream_event(&raw).unwrap());
        }
        (events, elapsed)
    }

    fn handshake(script: &str) -> ExecStreamHandshake {
        ExecStreamHandshake {
            command: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            env: HashMap::new(),
            session_id: None,
            timeout_secs: None,
            stdin: false,
        }
    }

    /// Stdout only: the two pipes are read on separate threads, so their relative
    /// order is not defined and a test must not depend on it.
    fn output(events: &[ExecStreamEvent]) -> String {
        let mut bytes = Vec::new();
        for event in events {
            if let ExecStreamEvent::Stdout { data_base64 } = event {
                bytes.extend(base64::engine::general_purpose::STANDARD.decode(data_base64).unwrap());
            }
        }
        String::from_utf8(bytes).unwrap()
    }

    fn stderr_output(events: &[ExecStreamEvent]) -> String {
        let mut bytes = Vec::new();
        for event in events {
            if let ExecStreamEvent::Stderr { data_base64 } = event {
                bytes.extend(base64::engine::general_purpose::STANDARD.decode(data_base64).unwrap());
            }
        }
        String::from_utf8(bytes).unwrap()
    }

    fn exit_of(events: &[ExecStreamEvent]) -> (i32, bool) {
        match events.last() {
            Some(ExecStreamEvent::Exit { exit_code, timed_out }) => (*exit_code, *timed_out),
            other => panic!("the last event must be Exit, got {other:?}"),
        }
    }

    #[test]
    fn a_normal_session_streams_output_and_exits_with_its_own_code() {
        let (events, _) = run(handshake("echo hi; echo err >&2; exit 3"), TERM_GRACE);
        assert_eq!(output(&events), "hi\n");
        assert_eq!(stderr_output(&events), "err\n");
        assert_eq!(exit_of(&events), (3, false));
    }

    #[test]
    fn the_timeout_kills_the_tree_and_reports_it() {
        let mut h = handshake("echo started; sleep 60 & wait");
        h.timeout_secs = Some(1);
        let (events, elapsed) = run(h, TERM_GRACE);
        assert_eq!(output(&events), "started\n");
        assert_eq!(exit_of(&events), (143, true), "SIGTERM by the deadline is 128 + 15");
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    }

    #[test]
    fn a_command_ignoring_sigterm_is_killed_after_the_grace() {
        let mut h = handshake("trap '' TERM; echo ready; while true; do sleep 1; done");
        h.timeout_secs = Some(1);
        let (events, elapsed) = run(h, Duration::from_millis(300));
        assert_eq!(output(&events), "ready\n");
        assert_eq!(exit_of(&events), (137, true), "SIGKILL is 128 + 9");
        assert!(elapsed < Duration::from_secs(5), "took {elapsed:?}");
    }

    #[test]
    fn a_session_that_finishes_before_its_timeout_is_not_marked_timed_out() {
        let mut h = handshake("echo quick");
        h.timeout_secs = Some(30);
        let (events, elapsed) = run(h, TERM_GRACE);
        assert_eq!(exit_of(&events), (0, false));
        assert!(elapsed < Duration::from_secs(5), "the deadline thread must not hold the session open: {elapsed:?}");
    }

    #[test]
    fn a_registered_session_can_be_killed_and_reports_the_signal_as_its_exit_code() {
        let mut h = handshake("echo up; sleep 60");
        h.session_id = Some(format!("kill-{}", std::process::id()));
        let id = h.session_id.clone().unwrap();
        let killer = thread::spawn(move || {
            // Wait for registration, then kill.
            for _ in 0..200 {
                if crate::sessions::signal(&id, SessionSignal::Kill).is_ok() {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        });
        let (events, elapsed) = run(h, TERM_GRACE);
        assert!(killer.join().unwrap(), "the session never registered");
        assert_eq!(exit_of(&events), (137, false), "an explicit kill is not a timeout");
        assert!(elapsed < Duration::from_secs(10), "took {elapsed:?}");
    }

    #[test]
    fn stdin_reaches_the_process_and_closing_it_ends_cat() {
        let h = ExecStreamHandshake {
            command: "cat".to_string(),
            args: vec![],
            env: HashMap::new(),
            session_id: Some(format!("cat-{}", std::process::id())),
            timeout_secs: Some(20),
            stdin: true,
        };
        let id = h.session_id.clone().unwrap();
        let writer = thread::spawn(move || {
            for _ in 0..200 {
                if crate::sessions::write_stdin(&id, b"ping\n".to_vec(), true).is_ok() {
                    return true;
                }
                thread::sleep(Duration::from_millis(20));
            }
            false
        });
        let (events, _) = run(h, TERM_GRACE);
        assert!(writer.join().unwrap(), "the session never registered");
        assert_eq!(output(&events), "ping\n");
        assert_eq!(exit_of(&events), (0, false));
    }
}
