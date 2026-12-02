//! Controlling a streamed exec session that is already running: kill it and
//! write to its stdin. Both reach the process through the guest agent's session
//! registry (`Request::SessionSignal`/`SessionStdin` on the ordinary agent
//! port), because the session's own vsock connection only carries output back.
//!
//! `DELETE /sandboxes/:id/exec-stream/:session_id[?signal=&grace_secs=]` sends
//! a signal to the process group, waits for the session to end, and (for a
//! catchable signal) escalates to SIGKILL after the grace period.
//! `POST .../stdin` writes bytes or closes the pipe.

use crate::http::error::AppError;
use crate::http::routes::exec::call_agent;
use crate::log_session::LogSession;
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::Json;
use base64::Engine;
use sandkiln_protocol::{Request, Response as AgentResponse, SessionSignal};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;

/// How long a catchable signal gets before SIGKILL, when the caller does not say.
const DEFAULT_GRACE_SECS: u64 = 2;
/// The longest grace a caller may ask for.
const MAX_GRACE_SECS: u64 = 60;
/// How long to wait for the session to report its exit after SIGKILL.
const KILL_SETTLE: Duration = Duration::from_secs(5);
/// Largest single stdin write. Bigger inputs go in several requests, so one call
/// cannot pin a large buffer in the daemon and the guest.
const MAX_STDIN_BYTES: usize = 1024 * 1024;

#[derive(Deserialize)]
pub struct KillQuery {
    signal: Option<String>,
    grace_secs: Option<u64>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct KillResponse {
    /// The signal asked for (`term` by default).
    signal: &'static str,
    /// A signal was sent. `false` when the session had already ended.
    signaled: bool,
    /// SIGKILL was sent because the process outlived the grace period.
    escalated: bool,
    /// The session had ended by the time this answered.
    exited: bool,
    exit_code: Option<i32>,
    timed_out: bool,
}

/// What a kill request asks for, validated. Pure so it is unit-tested.
#[derive(Debug, PartialEq, Eq)]
struct KillPlan {
    signal: SessionSignal,
    name: &'static str,
    /// How long to wait for a clean exit before SIGKILL; `None` means never escalate.
    grace: Option<Duration>,
}

fn plan_kill(signal: Option<&str>, grace_secs: Option<u64>) -> Result<KillPlan, String> {
    let (signal, name) = match signal.unwrap_or("term") {
        "term" => (SessionSignal::Term, "term"),
        "kill" => (SessionSignal::Kill, "kill"),
        "int" => (SessionSignal::Int, "int"),
        "hup" => (SessionSignal::Hup, "hup"),
        other => return Err(format!("invalid 'signal' query parameter '{other}': expected term, kill, int or hup")),
    };
    let grace_secs = grace_secs.unwrap_or(DEFAULT_GRACE_SECS);
    if grace_secs > MAX_GRACE_SECS {
        return Err(format!("grace_secs {grace_secs} exceeds the maximum of {MAX_GRACE_SECS}"));
    }
    // SIGKILL cannot be caught, so there is nothing to escalate to; and a grace of 0 opts out.
    let grace = (signal != SessionSignal::Kill && grace_secs > 0).then(|| Duration::from_secs(grace_secs));
    Ok(KillPlan { signal, name, grace })
}

fn find_session(state: &AppState, id: &str, session_id: &str) -> Result<Arc<LogSession>, AppError> {
    let sandboxes = state.sandboxes.lock().unwrap();
    let sandbox = sandboxes.get(id).ok_or_else(|| AppError::NotFound(id.to_string()))?;
    let found = sandbox.log_sessions.lock().unwrap().get(session_id).cloned();
    found.ok_or_else(|| AppError::NotFound(session_id.to_string()))
}

/// Turns the guest's answer to a session request into a result. The agent says
/// "no running session" when it has no such process (it exited, or this is an
/// older agent restarted since): that is a conflict with the session's state.
fn expect_ok(response: AgentResponse) -> Result<(), AppError> {
    match response {
        AgentResponse::Ok => Ok(()),
        AgentResponse::Error { message } if message.contains("no running session") => Err(AppError::Conflict(message)),
        AgentResponse::Error { message } if message.contains("buffer is full") => Err(AppError::TooManyRequests(message)),
        AgentResponse::Error { message } if message.contains("not started with stdin") || message.contains("is closed") => {
            Err(AppError::Conflict(message))
        }
        // An agent that predates process control does not know the request.
        AgentResponse::Error { message } if message.starts_with("bad request:") => Err(AppError::Conflict(
            "the guest agent in this sandbox's image predates process control (kill and stdin): rebuild the image with the current agent"
                .to_string(),
        )),
        AgentResponse::Error { message } => Err(AppError::Internal(std::io::Error::other(message))),
        other => Err(AppError::Internal(std::io::Error::other(format!("unexpected agent response: {other:?}")))),
    }
}

#[tracing::instrument(skip(state, query), fields(sandbox_id = %id, session_id = %session_id))]
pub async fn kill_exec_stream(
    State(state): State<Arc<AppState>>,
    Path((id, session_id)): Path<(String, String)>,
    Query(query): Query<KillQuery>,
) -> Result<Json<KillResponse>, AppError> {
    let plan = plan_kill(query.signal.as_deref(), query.grace_secs).map_err(AppError::BadRequest)?;
    let session = find_session(&state, &id, &session_id)?;

    let respond = |signaled: bool, escalated: bool, exit_code: Option<i32>| KillResponse {
        signal: plan.name,
        signaled,
        escalated,
        exited: exit_code.is_some(),
        exit_code,
        timed_out: session.timed_out(),
    };

    // Already over: nothing to signal, and saying so is not an error (a retried
    // or racing kill must be safe).
    if let Some(code) = session.exit_code() {
        return Ok(Json(respond(false, false, Some(code))));
    }

    let signal_request = |signal| Request::SessionSignal { session_id: session_id.clone(), signal };
    expect_ok(call_agent(state.clone(), id.clone(), signal_request(plan.signal)).await?)?;

    let first_wait = plan.grace.unwrap_or(KILL_SETTLE);
    if let Some(code) = session.wait_exit(first_wait).await {
        return Ok(Json(respond(true, false, Some(code))));
    }
    if plan.grace.is_none() {
        // SIGKILL (or no escalation asked for) and still running: say so.
        return Ok(Json(respond(true, false, None)));
    }

    // The process outlived its grace period.
    expect_ok(call_agent(state.clone(), id.clone(), signal_request(SessionSignal::Kill)).await?)?;
    let code = session.wait_exit(KILL_SETTLE).await;
    Ok(Json(respond(true, true, code)))
}

#[derive(Deserialize)]
pub struct StdinRequest {
    /// Raw bytes, base64-encoded. Exclusive with `text`.
    #[serde(default)]
    data_base64: Option<String>,
    /// UTF-8 text, written as is (add your own newline). Exclusive with `data_base64`.
    #[serde(default)]
    text: Option<String>,
    /// Close the pipe after writing, so the process sees end of input.
    #[serde(default)]
    close: bool,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct StdinResponse {
    written: usize,
    closed: bool,
}

/// The bytes a stdin request carries, or why it is invalid. Pure so it is unit-tested.
fn stdin_bytes(request: &StdinRequest) -> Result<Vec<u8>, String> {
    let bytes = match (&request.data_base64, &request.text) {
        (Some(_), Some(_)) => return Err("send either data_base64 or text, not both".to_string()),
        (Some(encoded), None) => {
            base64::engine::general_purpose::STANDARD.decode(encoded).map_err(|e| format!("data_base64 is not valid base64: {e}"))?
        }
        (None, Some(text)) => text.clone().into_bytes(),
        (None, None) => Vec::new(),
    };
    if bytes.is_empty() && !request.close {
        return Err("nothing to do: give data_base64 or text, or set close".to_string());
    }
    if bytes.len() > MAX_STDIN_BYTES {
        return Err(format!("{} bytes exceeds the {MAX_STDIN_BYTES}-byte limit for one stdin write: send it in several requests", bytes.len()));
    }
    Ok(bytes)
}

#[tracing::instrument(skip(state, request), fields(sandbox_id = %id, session_id = %session_id))]
pub async fn write_exec_stream_stdin(
    State(state): State<Arc<AppState>>,
    Path((id, session_id)): Path<(String, String)>,
    Json(request): Json<StdinRequest>,
) -> Result<Json<StdinResponse>, AppError> {
    let bytes = stdin_bytes(&request).map_err(AppError::BadRequest)?;
    let session = find_session(&state, &id, &session_id)?;
    if !session.has_stdin {
        return Err(AppError::Conflict(format!("session {session_id} was not started with stdin: set stdin: true when starting it")));
    }
    if session.exit_code().is_some() {
        return Err(AppError::Conflict(format!("session {session_id} has already exited")));
    }
    let written = bytes.len();
    let call = Request::SessionStdin {
        session_id: session_id.clone(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        close: request.close,
    };
    expect_ok(call_agent(state, id, call).await?)?;
    Ok(Json(StdinResponse { written, closed: request.close }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kill_defaults_to_term_with_a_two_second_grace() {
        let plan = plan_kill(None, None).unwrap();
        assert_eq!((plan.signal, plan.name, plan.grace), (SessionSignal::Term, "term", Some(Duration::from_secs(2))));
    }

    #[test]
    fn kill_accepts_exactly_the_four_signals() {
        for (name, signal) in [("term", SessionSignal::Term), ("kill", SessionSignal::Kill), ("int", SessionSignal::Int), ("hup", SessionSignal::Hup)] {
            assert_eq!(plan_kill(Some(name), None).unwrap().signal, signal);
        }
        for bad in ["usr1", "9", "TERM", "", "sigterm"] {
            assert!(plan_kill(Some(bad), None).unwrap_err().contains("invalid 'signal'"), "{bad:?}");
        }
    }

    #[test]
    fn sigkill_and_a_zero_grace_never_escalate() {
        assert_eq!(plan_kill(Some("kill"), Some(30)).unwrap().grace, None);
        assert_eq!(plan_kill(Some("term"), Some(0)).unwrap().grace, None);
        assert_eq!(plan_kill(Some("int"), Some(5)).unwrap().grace, Some(Duration::from_secs(5)));
    }

    #[test]
    fn grace_is_capped() {
        assert!(plan_kill(None, Some(MAX_GRACE_SECS)).is_ok());
        assert!(plan_kill(None, Some(MAX_GRACE_SECS + 1)).unwrap_err().contains("exceeds"));
    }

    fn stdin(data: Option<&str>, text: Option<&str>, close: bool) -> StdinRequest {
        StdinRequest { data_base64: data.map(str::to_string), text: text.map(str::to_string), close }
    }

    #[test]
    fn stdin_takes_text_or_base64_and_decodes_it() {
        assert_eq!(stdin_bytes(&stdin(None, Some("hi\n"), false)).unwrap(), b"hi\n");
        assert_eq!(stdin_bytes(&stdin(Some("aGk="), None, false)).unwrap(), b"hi");
        assert_eq!(stdin_bytes(&stdin(None, None, true)).unwrap(), Vec::<u8>::new(), "close alone is a valid request");
    }

    #[test]
    fn stdin_rejects_ambiguous_empty_invalid_and_oversized_requests() {
        assert!(stdin_bytes(&stdin(Some("aGk="), Some("hi"), false)).unwrap_err().contains("not both"));
        assert!(stdin_bytes(&stdin(None, None, false)).unwrap_err().contains("nothing to do"));
        assert!(stdin_bytes(&stdin(Some("!!!"), None, false)).unwrap_err().contains("base64"));
        let big = "x".repeat(MAX_STDIN_BYTES + 1);
        assert!(stdin_bytes(&stdin(None, Some(&big), false)).unwrap_err().contains("limit"));
    }

    #[test]
    fn guest_errors_map_to_the_status_a_client_can_act_on() {
        let err = |m: &str| expect_ok(AgentResponse::Error { message: m.to_string() }).unwrap_err();
        assert!(matches!(err("no running session abc"), AppError::Conflict(_)));
        assert!(matches!(err("session abc's stdin buffer is full: the process is not reading it"), AppError::TooManyRequests(_)));
        assert!(matches!(err("session abc was not started with stdin"), AppError::Conflict(_)));
        assert!(matches!(err("session abc's stdin is closed"), AppError::Conflict(_)));
        assert!(matches!(err("bad request: unknown variant `session_signal`"), AppError::Conflict(_)));
        assert!(matches!(err("something else broke"), AppError::Internal(_)));
        assert!(expect_ok(AgentResponse::Ok).is_ok());
    }
}
