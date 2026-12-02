use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Exec {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        /// Already fully resolved by the daemon (create-time defaults
        /// merged with any per-call override, per-call winning) -- the
        /// guest agent is a dumb executor and has no notion of
        /// "sandbox-level" vs. "call-level" env, see this crate's own
        /// `AGENTS.md`. Added to the process's own inherited
        /// environment, not a replacement for it.
        #[serde(default)]
        env: HashMap<String, String>,
        /// Wall-clock limit the guest agent enforces itself: on expiry it
        /// kills the command's whole process group and answers
        /// [`Response::TimedOut`] with the output captured so far. Absent
        /// means no limit. Omitted from the wire when `None`, so a request
        /// without a limit is byte-identical to what an agent that predates
        /// the field expects; an old agent that is sent a limit ignores the
        /// unknown field and simply runs unbounded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    ReadFile {
        path: String,
    },
    WriteFile {
        path: String,
        content_base64: String,
    },
    ListDir {
        path: String,
    },
    /// `mode` is the raw permission bits (e.g. `0o644`), same as the
    /// argument to POSIX `chmod(2)` — not a symbolic string like the
    /// `chmod` shell command accepts.
    Chmod {
        path: String,
        mode: u32,
    },
    Chown {
        path: String,
        uid: u32,
        gid: u32,
    },
    /// `parents: true` behaves like `mkdir -p` (creates missing parent
    /// directories, succeeds if the target already exists); `false`
    /// (the default) behaves like plain `mkdir` — fails if the parent is
    /// missing or the target already exists.
    Mkdir {
        path: String,
        #[serde(default)]
        parents: bool,
    },
    Rename {
        from: String,
        to: String,
    },
    /// A full byte-for-byte copy to a new path — `from` is left
    /// untouched, unlike `Rename`.
    Copy {
        from: String,
        to: String,
    },
    Symlink {
        target: String,
        link_path: String,
    },
    Readlink {
        path: String,
    },
    Truncate {
        path: String,
        size: u64,
    },
    /// Starts a guest-side TCP listener on `guest_port` for the local
    /// tunnel feature — see `crate::TUNNEL_PORT`'s doc comment for the
    /// full design. The daemon sends this once per tunnel, right after
    /// allocating a fresh `tunnel_id`.
    StartTunnel {
        tunnel_id: String,
        guest_port: u16,
    },
    /// Stops a previously-started tunnel's listener and every connection
    /// it currently has open on `TUNNEL_PORT`. Not an error if the
    /// tunnel is already gone.
    StopTunnel {
        tunnel_id: String,
    },
    /// Sends `signal` to the whole process group of a streamed exec session
    /// (an `EXEC_STREAM_PORT` connection started with a `session_id`), so a
    /// shell's children die with it. `Response::Error` when no such session is
    /// running in the guest (it already exited, or the agent restarted).
    SessionSignal {
        session_id: String,
        signal: SessionSignal,
    },
    /// Writes to a streamed exec session's stdin (it must have been started with
    /// `stdin: true`) and, with `close`, closes it afterwards so the process
    /// sees end of input. `data_base64` may be empty to only close.
    SessionStdin {
        session_id: String,
        #[serde(default)]
        data_base64: String,
        #[serde(default)]
        close: bool,
    },
    /// Resizes the terminal of a PTY session (a `PTY_PORT` connection opened with
    /// a `session_id`); the kernel then delivers SIGWINCH to its foreground
    /// process group.
    ResizePty {
        session_id: String,
        cols: u16,
        rows: u16,
    },
    /// Sent by the daemon after every resume, claim and fork: a restored
    /// guest wakes with the entropy pool and wall clock it had when the
    /// snapshot was taken, so clones of one snapshot would otherwise share
    /// random streams and see a stale clock (the 5.10 guest kernel has no
    /// automatic reseed after restore). The agent mixes `entropy_base64`
    /// into the kernel pool, forces a reseed and sets the wall clock.
    ResumeFixup {
        unix_secs: u64,
        unix_nanos: u32,
        entropy_base64: String,
    },
}

/// The signals a caller may send to a streamed session. A closed set, not a
/// raw number: the daemon validates the name at the API boundary and the guest
/// never has to trust an arbitrary signal number from the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionSignal {
    /// SIGTERM: ask the process to stop.
    Term,
    /// SIGKILL: cannot be caught.
    Kill,
    /// SIGINT: what Ctrl+C sends.
    Int,
    /// SIGHUP: what a closed terminal sends.
    Hup,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One entry from a `ListDir` response — enough metadata to distinguish
/// files/dirs/symlinks and their size/permissions/mtime without a
/// separate round trip per entry.
#[derive(Debug, Serialize, Deserialize)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub size: u64,
    /// Permission bits only (e.g. `0o644`), same shape `Chmod::mode` takes.
    pub mode: u32,
    pub mtime_unix: u64,
}

/// The one framed message sent at the start of a [`crate::PTY_PORT`]
/// connection, before it becomes a raw byte passthrough — see that
/// constant's own doc comment for the full picture. Not part of the
/// `Request`/`Response` enums: a PTY connection is a different protocol
/// entirely, not a new operation on the existing one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtyHandshake {
    pub cols: u16,
    pub rows: u16,
    /// Names this session so `Request::ResizePty` can find it. Omitted from the
    /// wire when `None`, so a daemon without live resize sends exactly what an
    /// older agent expects; an old agent ignores it and the terminal stays at
    /// its opening size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// The one framed message sent at the start of a
/// [`crate::EXEC_STREAM_PORT`] connection — same role as [`PtyHandshake`]
/// on [`crate::PTY_PORT`], but naming the command to run instead of a
/// terminal size. See that constant's own doc comment for why this is a
/// third, separate connection shape rather than a new `Request` variant.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecStreamHandshake {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Same already-resolved-by-the-daemon shape as `Request::Exec`'s
    /// own `env` field -- see its doc comment.
    #[serde(default)]
    pub env: HashMap<String, String>,
    /// Names this session so `Request::SessionSignal`/`SessionStdin` can find
    /// it. Omitted from the wire when `None`; every field added after
    /// `command`/`args`/`env` follows the same rule, so an older agent sees the
    /// handshake it always did and simply ignores what it does not know (no
    /// kill, no stdin, no timeout).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Wall-clock limit the guest enforces: on expiry the process group gets
    /// SIGTERM, then SIGKILL after a grace period, and `Exit` reports
    /// `timed_out`. Absent means no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    /// Give the process a stdin pipe (`Request::SessionStdin`). `false` (the
    /// default) gives it `/dev/null`, as before.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stdin: bool,
}

/// One framed message in the sequence an [`crate::EXEC_STREAM_PORT`]
/// connection sends after the handshake. Unlike [`crate::PTY_PORT`],
/// framing never stops here — each chunk of the spawned process's own
/// stdout/stderr becomes one of these, in the order produced, ending
/// with exactly one `Exit` right before the guest closes the connection.
/// `data_base64` (not raw bytes) for the same reason `WriteFile`/`File`
/// already encode file content that way: this whole protocol is framed
/// JSON, and process output isn't guaranteed to be valid UTF-8.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "stream", rename_all = "snake_case")]
pub enum ExecStreamEvent {
    Stdout { data_base64: String },
    Stderr { data_base64: String },
    /// The process is done. `exit_code` is the shell convention: its own code,
    /// or 128 plus the signal that killed it (143 for SIGTERM, 137 for SIGKILL).
    /// `timed_out` is set when the guest killed it for reaching `timeout_secs`.
    Exit {
        exit_code: i32,
        #[serde(default, skip_serializing_if = "is_false")]
        timed_out: bool,
    },
}

/// The one framed message a guest-initiated [`crate::TUNNEL_PORT`]
/// connection sends immediately after connecting, before it becomes a
/// raw byte passthrough — same handshake-then-passthrough shape as
/// [`PtyHandshake`], except this connection is opened by the *guest*
/// (see [`crate::TUNNEL_PORT`]'s doc comment for why). `tunnel_id` says
/// which tunnel this belongs to (one listener, many possible concurrent
/// connections); `conn_id` identifies this one connection among however
/// many are open on that tunnel right now, since the host multiplexes
/// them all over a single relay to the original caller.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TunnelOpen {
    pub tunnel_id: String,
    pub conn_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Response {
    Exec {
        stdout: String,
        stderr: String,
        exit_code: i32,
    },
    /// An `Exec` whose `timeout_secs` expired: the command's process group
    /// was killed and reaped, and this carries the (lossily UTF-8 decoded)
    /// output captured up to the kill. A separate variant rather than a flag
    /// on `Exec` because there is no meaningful exit code to report, and an
    /// existing `Exec` consumer can never mistake a killed command for a
    /// finished one.
    TimedOut {
        stdout: String,
        stderr: String,
    },
    File {
        content_base64: String,
    },
    Dir {
        entries: Vec<DirEntry>,
    },
    /// The result of `Readlink` — the target a symlink points at,
    /// exactly as stored (not resolved/canonicalized).
    Link {
        target: String,
    },
    Ok,
    Error {
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    // These pin the exact wire shape both sides of the protocol depend
    // on — a passing roundtrip test alone wouldn't catch an accidental
    // rename of the tag field or a variant that silently changed shape,
    // since serde would happily round-trip the *new* shape through
    // itself. Fixed expected JSON catches that.

    #[test]
    fn exec_request_wire_shape() {
        let req = Request::Exec { command: "echo".to_string(), args: vec!["hi".to_string()], env: HashMap::new(), timeout_secs: None };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"exec","command":"echo","args":["hi"],"env":{}}"#);
    }

    #[test]
    fn resume_fixup_request_wire_shape() {
        let req = Request::ResumeFixup { unix_secs: 1, unix_nanos: 2, entropy_base64: "AAEC".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"resume_fixup","unix_secs":1,"unix_nanos":2,"entropy_base64":"AAEC"}"#);
    }

    #[test]
    fn exec_request_args_and_env_default_to_empty_when_omitted() {
        let req: Request = serde_json::from_str(r#"{"cmd":"exec","command":"echo"}"#).unwrap();
        let Request::Exec { command, args, env, timeout_secs } = req else { panic!("expected Exec") };
        assert_eq!(command, "echo");
        assert!(args.is_empty());
        assert!(env.is_empty());
        assert_eq!(timeout_secs, None);
    }

    #[test]
    fn exec_request_with_timeout_wire_shape() {
        let req = Request::Exec { command: "sleep".to_string(), args: vec!["9".to_string()], env: HashMap::new(), timeout_secs: Some(2) };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"exec","command":"sleep","args":["9"],"env":{},"timeout_secs":2}"#);
        let back: Request = serde_json::from_str(&json).unwrap();
        let Request::Exec { timeout_secs, .. } = back else { panic!("expected Exec") };
        assert_eq!(timeout_secs, Some(2));
    }

    #[test]
    fn timed_out_response_wire_shape() {
        let resp = Response::TimedOut { stdout: "out".to_string(), stderr: "err".to_string() };
        assert_eq!(serde_json::to_string(&resp).unwrap(), r#"{"status":"timed_out","stdout":"out","stderr":"err"}"#);
    }

    #[test]
    fn exec_request_carries_env() {
        let req: Request = serde_json::from_str(r#"{"cmd":"exec","command":"env","env":{"FOO":"bar"}}"#).unwrap();
        let Request::Exec { env, .. } = req else { panic!("expected Exec") };
        assert_eq!(env.get("FOO"), Some(&"bar".to_string()));
    }

    #[test]
    fn read_file_request_wire_shape() {
        let req = Request::ReadFile { path: "/tmp/x".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"read_file","path":"/tmp/x"}"#);
    }

    #[test]
    fn write_file_request_wire_shape() {
        let req = Request::WriteFile { path: "/tmp/x".to_string(), content_base64: "aGk=".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"write_file","path":"/tmp/x","content_base64":"aGk="}"#);
    }

    #[test]
    fn list_dir_request_wire_shape() {
        let req = Request::ListDir { path: "/tmp".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"list_dir","path":"/tmp"}"#);
    }

    #[test]
    fn chmod_request_wire_shape() {
        let req = Request::Chmod { path: "/tmp/x".to_string(), mode: 0o644 };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"chmod","path":"/tmp/x","mode":420}"#);
    }

    #[test]
    fn chown_request_wire_shape() {
        let req = Request::Chown { path: "/tmp/x".to_string(), uid: 1000, gid: 1000 };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"chown","path":"/tmp/x","uid":1000,"gid":1000}"#);
    }

    #[test]
    fn mkdir_request_wire_shape() {
        let req = Request::Mkdir { path: "/tmp/x".to_string(), parents: true };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"mkdir","path":"/tmp/x","parents":true}"#);
    }

    #[test]
    fn mkdir_request_parents_defaults_to_false_when_omitted() {
        let req: Request = serde_json::from_str(r#"{"cmd":"mkdir","path":"/tmp/x"}"#).unwrap();
        let Request::Mkdir { path, parents } = req else { panic!("expected Mkdir") };
        assert_eq!(path, "/tmp/x");
        assert!(!parents);
    }

    #[test]
    fn rename_request_wire_shape() {
        let req = Request::Rename { from: "/a".to_string(), to: "/b".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"rename","from":"/a","to":"/b"}"#);
    }

    #[test]
    fn copy_request_wire_shape() {
        let req = Request::Copy { from: "/a".to_string(), to: "/b".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"copy","from":"/a","to":"/b"}"#);
    }

    #[test]
    fn symlink_request_wire_shape() {
        let req = Request::Symlink { target: "/a".to_string(), link_path: "/b".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"symlink","target":"/a","link_path":"/b"}"#);
    }

    #[test]
    fn readlink_request_wire_shape() {
        let req = Request::Readlink { path: "/a".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"readlink","path":"/a"}"#);
    }

    #[test]
    fn truncate_request_wire_shape() {
        let req = Request::Truncate { path: "/a".to_string(), size: 1024 };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"truncate","path":"/a","size":1024}"#);
    }

    #[test]
    fn exec_response_wire_shape() {
        let resp = Response::Exec { stdout: "out".to_string(), stderr: "err".to_string(), exit_code: 1 };
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(json, r#"{"status":"exec","stdout":"out","stderr":"err","exit_code":1}"#);
    }

    #[test]
    fn dir_response_wire_shape() {
        let resp = Response::Dir {
            entries: vec![DirEntry {
                name: "a.txt".to_string(),
                is_dir: false,
                is_symlink: false,
                size: 12,
                mode: 0o644,
                mtime_unix: 1700000000,
            }],
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(
            json,
            r#"{"status":"dir","entries":[{"name":"a.txt","is_dir":false,"is_symlink":false,"size":12,"mode":420,"mtime_unix":1700000000}]}"#
        );
    }

    #[test]
    fn link_response_wire_shape() {
        let resp = Response::Link { target: "/a".to_string() };
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(json, r#"{"status":"link","target":"/a"}"#);
    }

    #[test]
    fn ok_response_wire_shape() {
        assert_eq!(serde_json::to_string(&Response::Ok).unwrap(), r#"{"status":"ok"}"#);
    }

    #[test]
    fn error_response_wire_shape() {
        let resp = Response::Error { message: "boom".to_string() };
        assert_eq!(serde_json::to_string(&resp).unwrap(), r#"{"status":"error","message":"boom"}"#);
    }

    #[test]
    fn pty_handshake_wire_shape() {
        let handshake = PtyHandshake { cols: 80, rows: 24, session_id: None };
        let json = serde_json::to_string(&handshake).unwrap();
        assert_eq!(json, r#"{"cols":80,"rows":24}"#);
    }

    #[test]
    fn pty_handshake_with_a_session_id_and_the_old_form_both_decode() {
        let named = PtyHandshake { cols: 80, rows: 24, session_id: Some("s1".to_string()) };
        assert_eq!(serde_json::to_string(&named).unwrap(), r#"{"cols":80,"rows":24,"session_id":"s1"}"#);
        let old: PtyHandshake = serde_json::from_str(r#"{"cols":80,"rows":24}"#).unwrap();
        assert_eq!(old.session_id, None);
    }

    #[test]
    fn exec_stream_handshake_wire_shape() {
        let handshake = ExecStreamHandshake {
            command: "tail".to_string(),
            args: vec!["-f".to_string(), "/log".to_string()],
            env: HashMap::new(),
            session_id: None,
            timeout_secs: None,
            stdin: false,
        };
        let json = serde_json::to_string(&handshake).unwrap();
        assert_eq!(json, r#"{"command":"tail","args":["-f","/log"],"env":{}}"#);
    }

    #[test]
    fn exec_stream_handshake_with_control_fields_wire_shape() {
        let handshake = ExecStreamHandshake {
            command: "cat".to_string(),
            args: vec![],
            env: HashMap::new(),
            session_id: Some("s1".to_string()),
            timeout_secs: Some(30),
            stdin: true,
        };
        let json = serde_json::to_string(&handshake).unwrap();
        assert_eq!(json, r#"{"command":"cat","args":[],"env":{},"session_id":"s1","timeout_secs":30,"stdin":true}"#);
        let back: ExecStreamHandshake = serde_json::from_str(&json).unwrap();
        assert_eq!((back.session_id.as_deref(), back.timeout_secs, back.stdin), (Some("s1"), Some(30), true));
    }

    #[test]
    fn an_older_handshake_without_the_control_fields_decodes_with_defaults() {
        let handshake: ExecStreamHandshake = serde_json::from_str(r#"{"command":"tail"}"#).unwrap();
        assert_eq!((handshake.session_id, handshake.timeout_secs, handshake.stdin), (None, None, false));
    }

    #[test]
    fn session_control_request_wire_shapes() {
        let signal = Request::SessionSignal { session_id: "s1".to_string(), signal: SessionSignal::Term };
        assert_eq!(serde_json::to_string(&signal).unwrap(), r#"{"cmd":"session_signal","session_id":"s1","signal":"term"}"#);
        let stdin = Request::SessionStdin { session_id: "s1".to_string(), data_base64: "aGk=".to_string(), close: true };
        assert_eq!(serde_json::to_string(&stdin).unwrap(), r#"{"cmd":"session_stdin","session_id":"s1","data_base64":"aGk=","close":true}"#);
        let resize = Request::ResizePty { session_id: "s1".to_string(), cols: 120, rows: 40 };
        assert_eq!(serde_json::to_string(&resize).unwrap(), r#"{"cmd":"resize_pty","session_id":"s1","cols":120,"rows":40}"#);
    }

    #[test]
    fn session_stdin_defaults_to_an_empty_write_without_close() {
        let req: Request = serde_json::from_str(r#"{"cmd":"session_stdin","session_id":"s1"}"#).unwrap();
        let Request::SessionStdin { data_base64, close, .. } = req else { panic!("expected SessionStdin") };
        assert_eq!((data_base64.as_str(), close), ("", false));
    }

    #[test]
    fn every_session_signal_has_a_stable_wire_name_and_unknown_names_are_rejected() {
        for (signal, name) in [(SessionSignal::Term, "term"), (SessionSignal::Kill, "kill"), (SessionSignal::Int, "int"), (SessionSignal::Hup, "hup")] {
            assert_eq!(serde_json::to_string(&signal).unwrap(), format!("\"{name}\""));
            assert_eq!(serde_json::from_str::<SessionSignal>(&format!("\"{name}\"")).unwrap(), signal);
        }
        assert!(serde_json::from_str::<SessionSignal>("\"usr1\"").is_err());
        assert!(serde_json::from_str::<SessionSignal>("9").is_err());
    }

    #[test]
    fn exec_stream_handshake_args_and_env_default_to_empty_when_omitted() {
        let handshake: ExecStreamHandshake = serde_json::from_str(r#"{"command":"tail"}"#).unwrap();
        assert_eq!(handshake.command, "tail");
        assert!(handshake.args.is_empty());
        assert!(handshake.env.is_empty());
    }

    #[test]
    fn exec_stream_event_wire_shapes() {
        let stdout = ExecStreamEvent::Stdout { data_base64: "aGk=".to_string() };
        assert_eq!(serde_json::to_string(&stdout).unwrap(), r#"{"stream":"stdout","data_base64":"aGk="}"#);

        let stderr = ExecStreamEvent::Stderr { data_base64: "b29wcw==".to_string() };
        assert_eq!(serde_json::to_string(&stderr).unwrap(), r#"{"stream":"stderr","data_base64":"b29wcw=="}"#);

        let exit = ExecStreamEvent::Exit { exit_code: 0, timed_out: false };
        assert_eq!(serde_json::to_string(&exit).unwrap(), r#"{"stream":"exit","exit_code":0}"#);
    }

    #[test]
    fn exit_event_reports_a_timeout_and_an_older_exit_decodes() {
        let exit = ExecStreamEvent::Exit { exit_code: 143, timed_out: true };
        assert_eq!(serde_json::to_string(&exit).unwrap(), r#"{"stream":"exit","exit_code":143,"timed_out":true}"#);
        let old: ExecStreamEvent = serde_json::from_str(r#"{"stream":"exit","exit_code":0}"#).unwrap();
        assert!(matches!(old, ExecStreamEvent::Exit { exit_code: 0, timed_out: false }));
    }

    #[test]
    fn start_tunnel_request_wire_shape() {
        let req = Request::StartTunnel { tunnel_id: "t1".to_string(), guest_port: 8080 };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"start_tunnel","tunnel_id":"t1","guest_port":8080}"#);
    }

    #[test]
    fn stop_tunnel_request_wire_shape() {
        let req = Request::StopTunnel { tunnel_id: "t1".to_string() };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"cmd":"stop_tunnel","tunnel_id":"t1"}"#);
    }

    #[test]
    fn tunnel_open_wire_shape() {
        let open = TunnelOpen { tunnel_id: "t1".to_string(), conn_id: "c1".to_string() };
        let json = serde_json::to_string(&open).unwrap();
        assert_eq!(json, r#"{"tunnel_id":"t1","conn_id":"c1"}"#);
    }

    #[test]
    fn every_request_variant_roundtrips() {
        let requests = [
            Request::Exec { command: "ls".to_string(), args: vec!["-la".to_string()], env: HashMap::new(), timeout_secs: None },
            Request::Exec { command: "ls".to_string(), args: vec![], env: HashMap::new(), timeout_secs: Some(5) },
            Request::ReadFile { path: "/a".to_string() },
            Request::WriteFile { path: "/a".to_string(), content_base64: "x".to_string() },
            Request::ListDir { path: "/a".to_string() },
            Request::Chmod { path: "/a".to_string(), mode: 0o644 },
            Request::Chown { path: "/a".to_string(), uid: 0, gid: 0 },
            Request::Mkdir { path: "/a".to_string(), parents: true },
            Request::Rename { from: "/a".to_string(), to: "/b".to_string() },
            Request::Copy { from: "/a".to_string(), to: "/b".to_string() },
            Request::Symlink { target: "/a".to_string(), link_path: "/b".to_string() },
            Request::Readlink { path: "/a".to_string() },
            Request::Truncate { path: "/a".to_string(), size: 0 },
            Request::StartTunnel { tunnel_id: "t1".to_string(), guest_port: 8080 },
            Request::StopTunnel { tunnel_id: "t1".to_string() },
            Request::SessionSignal { session_id: "s1".to_string(), signal: SessionSignal::Kill },
            Request::SessionStdin { session_id: "s1".to_string(), data_base64: "aGk=".to_string(), close: false },
            Request::ResizePty { session_id: "s1".to_string(), cols: 100, rows: 30 },
        ];
        for req in requests {
            let json = serde_json::to_vec(&req).unwrap();
            let back: Request = serde_json::from_slice(&json).unwrap();
            // Request has no PartialEq (it wraps plain data, not worth
            // deriving just for this) — comparing the re-serialized form
            // is an equally strong roundtrip check.
            assert_eq!(serde_json::to_vec(&back).unwrap(), json);
        }
    }
}
