//! Registry of the live streamed-exec and PTY sessions, keyed by the id the
//! daemon gave each one in its handshake. It is what lets a request on the
//! ordinary `AGENT_PORT` (kill, stdin, resize) reach a process that belongs to a
//! different, long-lived connection.
//!
//! In guest memory on purpose: a snapshot captures it with the processes it
//! describes, so a session is still controllable after a resume.
//!
//! The `AGENT_PORT` loop handles one request at a time, so nothing here may
//! block on a slow process. Stdin therefore goes through a bounded channel to a
//! writer thread per session: a full channel is an error the caller sees, not a
//! stalled agent.

use nix::sys::signal::{killpg, Signal};
use nix::unistd::Pid;
use sandkiln_protocol::SessionSignal;
use std::collections::HashMap;
use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::process::ChildStdin;
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;

/// Messages queued for a session's stdin writer before `write_stdin` starts
/// refusing. With 1 MiB per request at most this bounds queued input to 64 MiB.
const STDIN_QUEUE_DEPTH: usize = 64;

enum StdinMsg {
    Data(Vec<u8>),
    Close,
}

enum Session {
    /// `stdin` is `None` for a session started without one; `stdin_closed` once a caller closed it.
    Stream { pgid: Pid, stdin: Option<SyncSender<StdinMsg>>, stdin_closed: bool },
    Pty { master: Arc<File> },
}

fn registry() -> &'static Mutex<HashMap<String, Session>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, Session>>> = OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<String, Session>> {
    registry().lock().unwrap_or_else(|e| e.into_inner())
}

/// Keeps a session in the registry; removes it on drop, so a finished session
/// cannot be signalled (its process group id could by then belong to another
/// process).
pub struct Registration {
    id: String,
}

impl Drop for Registration {
    fn drop(&mut self) {
        lock().remove(&self.id);
    }
}

/// Registers a streamed exec session whose process leads the group `pgid`.
/// `stdin` is the child's pipe when the session was started with one: a writer
/// thread takes ownership of it.
pub fn register_stream(id: &str, pgid: Pid, stdin: Option<ChildStdin>) -> Registration {
    let sender = stdin.map(spawn_stdin_writer);
    lock().insert(id.to_string(), Session::Stream { pgid, stdin: sender, stdin_closed: false });
    Registration { id: id.to_string() }
}

/// Registers a PTY session by (a duplicate of) its master side.
pub fn register_pty(id: &str, master: Arc<File>) -> Registration {
    lock().insert(id.to_string(), Session::Pty { master });
    Registration { id: id.to_string() }
}

fn spawn_stdin_writer(mut stdin: ChildStdin) -> SyncSender<StdinMsg> {
    let (tx, rx) = mpsc::sync_channel::<StdinMsg>(STDIN_QUEUE_DEPTH);
    thread::spawn(move || {
        for msg in rx {
            match msg {
                StdinMsg::Data(bytes) => {
                    if stdin.write_all(&bytes).and_then(|_| stdin.flush()).is_err() {
                        // The process closed its stdin or died: nothing more to deliver.
                        return;
                    }
                }
                StdinMsg::Close => return,
            }
        }
        // Dropping `stdin` here closes the pipe, which is the process's EOF.
    });
    tx
}

fn os_signal(signal: SessionSignal) -> Signal {
    match signal {
        SessionSignal::Term => Signal::SIGTERM,
        SessionSignal::Kill => Signal::SIGKILL,
        SessionSignal::Int => Signal::SIGINT,
        SessionSignal::Hup => Signal::SIGHUP,
    }
}

/// Sends `signal` to the whole process group of a streamed session. A group
/// with no process left (`ESRCH`) is success: the goal, no running process, is
/// already met.
pub fn signal(id: &str, signal: SessionSignal) -> Result<(), String> {
    let pgid = match lock().get(id) {
        Some(Session::Stream { pgid, .. }) => *pgid,
        Some(Session::Pty { .. }) => return Err(format!("session {id} is a terminal, not a streamed exec session")),
        None => return Err(format!("no running session {id}")),
    };
    match killpg(pgid, os_signal(signal)) {
        Ok(()) | Err(nix::errno::Errno::ESRCH) => Ok(()),
        Err(e) => Err(format!("could not signal session {id}: {e}")),
    }
}

/// Queues `bytes` for the session's stdin and, with `close`, closes it after
/// them. Errors when the session has no stdin, its input is already closed, or
/// the process is not reading and the queue is full.
pub fn write_stdin(id: &str, bytes: Vec<u8>, close: bool) -> Result<(), String> {
    let mut registry = lock();
    let sender = match registry.get_mut(id) {
        Some(Session::Stream { stdin_closed: true, .. }) => return Err(format!("session {id}'s stdin is closed")),
        Some(Session::Stream { stdin: Some(sender), .. }) => sender.clone(),
        Some(Session::Stream { stdin: None, .. }) => return Err(format!("session {id} was not started with stdin")),
        Some(Session::Pty { .. }) => return Err(format!("session {id} is a terminal: send input over its WebSocket")),
        None => return Err(format!("no running session {id}")),
    };
    // Not held across the send: it never blocks, but the lock need not be held for it.
    drop(registry);

    let send = |msg: StdinMsg| match sender.try_send(msg) {
        Ok(()) => Ok(()),
        Err(TrySendError::Full(_)) => Err(format!("session {id}'s stdin buffer is full: the process is not reading it")),
        Err(TrySendError::Disconnected(_)) => Err(format!("session {id}'s stdin is closed")),
    };
    if !bytes.is_empty() {
        send(StdinMsg::Data(bytes))?;
    }
    if close {
        send(StdinMsg::Close)?;
        // Later writes fail with "closed" instead of queuing behind the close.
        if let Some(Session::Stream { stdin_closed, .. }) = lock().get_mut(id) {
            *stdin_closed = true;
        }
    }
    Ok(())
}

/// Sets a PTY session's window size. The kernel raises SIGWINCH for the
/// foreground process group when the size actually changes.
pub fn resize(id: &str, cols: u16, rows: u16) -> Result<(), String> {
    if cols == 0 || rows == 0 {
        return Err("cols and rows must be at least 1".to_string());
    }
    let master = match lock().get(id) {
        Some(Session::Pty { master }) => master.clone(),
        Some(Session::Stream { .. }) => return Err(format!("session {id} is a streamed exec session, not a terminal")),
        None => return Err(format!("no running session {id}")),
    };
    let size = libc::winsize { ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: `master` is an open pty master for the duration of the call and
    // `size` is a valid `winsize` that outlives it.
    let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCSWINSZ, &size as *const libc::winsize) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!("could not resize session {id}: {}", std::io::Error::last_os_error()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn unique(name: &str) -> String {
        format!("{name}-{}", std::process::id())
    }

    fn spawn_in_group(script: &str, stdin: Stdio) -> std::process::Child {
        Command::new("sh")
            .args(["-c", script])
            .stdin(stdin)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap()
    }

    fn wait_for(deadline: Duration, mut done: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + deadline;
        while Instant::now() < end {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    #[test]
    fn an_unknown_session_is_an_error_for_every_operation() {
        assert!(signal("sk-nope", SessionSignal::Term).unwrap_err().contains("no running session"));
        assert!(write_stdin("sk-nope", b"x".to_vec(), false).unwrap_err().contains("no running session"));
        assert!(resize("sk-nope", 80, 24).unwrap_err().contains("no running session"));
    }

    #[test]
    fn a_signal_reaches_the_whole_process_group_including_grandchildren() {
        let mut child = spawn_in_group("sleep 60 & echo $!; wait", Stdio::null());
        let mut out = String::new();
        let mut stdout = child.stdout.take().unwrap();
        let mut buf = [0u8; 32];
        let n = stdout.read(&mut buf).unwrap();
        out.push_str(&String::from_utf8_lossy(&buf[..n]));
        let grandchild: i32 = out.trim().parse().expect("grandchild pid");

        let id = unique("sig");
        let _registration = register_stream(&id, Pid::from_raw(child.id() as i32), None);
        signal(&id, SessionSignal::Term).unwrap();

        assert!(wait_for(Duration::from_secs(3), || child.try_wait().unwrap().is_some()), "the group leader survived SIGTERM");
        let gone = |pid: i32| std::fs::read_to_string(format!("/proc/{pid}/stat")).map(|s| s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z')).unwrap_or(true);
        assert!(wait_for(Duration::from_secs(3), || gone(grandchild)), "grandchild {grandchild} survived the group signal");
    }

    #[test]
    fn signalling_an_already_gone_group_is_success_and_a_finished_session_is_unknown() {
        let mut child = spawn_in_group("true", Stdio::null());
        child.wait().unwrap();
        let id = unique("gone");
        let registration = register_stream(&id, Pid::from_raw(child.id() as i32), None);
        assert!(signal(&id, SessionSignal::Kill).is_ok());
        drop(registration);
        assert!(signal(&id, SessionSignal::Kill).is_err(), "a deregistered session must not be signalled by a stale pgid");
    }

    #[test]
    fn stdin_is_delivered_and_close_gives_the_process_end_of_input() {
        let mut child = Command::new("cat").stdin(Stdio::piped()).stdout(Stdio::piped()).process_group(0).spawn().unwrap();
        let id = unique("stdin");
        let _registration = register_stream(&id, Pid::from_raw(child.id() as i32), child.stdin.take());

        write_stdin(&id, b"hello ".to_vec(), false).unwrap();
        write_stdin(&id, b"world\n".to_vec(), true).unwrap();
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        assert_eq!(out, "hello world\n");
        assert!(child.wait().unwrap().success());
        assert!(write_stdin(&id, b"late".to_vec(), false).unwrap_err().contains("closed"));
    }

    #[test]
    fn a_session_started_without_stdin_refuses_input() {
        let mut child = spawn_in_group("sleep 30", Stdio::null());
        let id = unique("nostdin");
        let _registration = register_stream(&id, Pid::from_raw(child.id() as i32), None);
        assert!(write_stdin(&id, b"x".to_vec(), false).unwrap_err().contains("not started with stdin"));
        let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
        let _ = child.wait();
    }

    #[test]
    fn a_process_that_never_reads_stdin_makes_writes_fail_instead_of_stalling_the_agent() {
        let mut child = spawn_in_group("sleep 30", Stdio::piped());
        let id = unique("full");
        let _registration = register_stream(&id, Pid::from_raw(child.id() as i32), child.stdin.take());
        let started = Instant::now();
        let mut refused = None;
        for _ in 0..(STDIN_QUEUE_DEPTH * 4) {
            if let Err(e) = write_stdin(&id, vec![b'x'; 64 * 1024], false) {
                refused = Some(e);
                break;
            }
        }
        assert!(refused.expect("the queue must fill").contains("buffer is full"));
        assert!(started.elapsed() < Duration::from_secs(5), "writes blocked for {:?}", started.elapsed());
        let _ = killpg(Pid::from_raw(child.id() as i32), Signal::SIGKILL);
        let _ = child.wait();
    }

    #[test]
    fn resizing_a_pty_changes_the_window_size_the_kernel_reports() {
        let pty = nix::pty::openpty(None, None).unwrap();
        let master = Arc::new(File::from(pty.master));
        let id = unique("resize");
        let _registration = register_pty(&id, master.clone());

        resize(&id, 132, 43).unwrap();
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: valid fd and out-pointer.
        let rc = unsafe { libc::ioctl(master.as_raw_fd(), libc::TIOCGWINSZ, &mut size as *mut libc::winsize) };
        assert_eq!((rc, size.ws_col, size.ws_row), (0, 132, 43));
        assert!(resize(&id, 0, 10).is_err());
    }

    #[test]
    fn operations_on_the_wrong_kind_of_session_say_what_it_is() {
        let pty = nix::pty::openpty(None, None).unwrap();
        let id = unique("kind");
        let _registration = register_pty(&id, Arc::new(File::from(pty.master)));
        assert!(signal(&id, SessionSignal::Term).unwrap_err().contains("terminal"));
        assert!(write_stdin(&id, b"x".to_vec(), false).unwrap_err().contains("terminal"));
    }
}
