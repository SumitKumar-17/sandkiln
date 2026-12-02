//! `POST /sandboxes/:id/preview-url`: mints the short-lived signature a browser
//! opens a preview URL with (see `http::preview_signature` for why the master
//! token is not used in a URL any more). Behind the normal bearer middleware, so
//! only a caller who holds the API token can mint one.

use crate::http::error::AppError;
use crate::http::preview_signature::{sign, DEFAULT_TTL_SECS, MAX_TTL_SECS};
use crate::state::AppState;
use axum::extract::{Path, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
pub struct PreviewUrlRequest {
    port: u16,
    /// Seconds the signature stays valid. Default 15 minutes, at most 24 hours.
    #[serde(default)]
    ttl_secs: Option<u64>,
}

#[derive(Serialize, Debug, PartialEq, Eq)]
pub struct PreviewUrlResponse {
    /// Value for the `sk_sig` query parameter. `null` when the daemon runs
    /// without an auth token, where preview needs none.
    signature: Option<String>,
    expires_at_unix: Option<u64>,
}

/// Validates the request and resolves its lifetime. Pure, so the bounds are testable.
fn resolve_ttl(port: u16, ttl_secs: Option<u64>) -> Result<u64, String> {
    if port == 0 {
        return Err("port must be between 1 and 65535".to_string());
    }
    match ttl_secs {
        None => Ok(DEFAULT_TTL_SECS),
        Some(0) => Err("ttl_secs must be greater than 0".to_string()),
        Some(ttl) if ttl > MAX_TTL_SECS => Err(format!("ttl_secs {ttl} exceeds the maximum of {MAX_TTL_SECS}")),
        Some(ttl) => Ok(ttl),
    }
}

fn mint(auth_token: Option<&str>, sandbox_id: &str, port: u16, ttl: u64, now_unix: u64) -> PreviewUrlResponse {
    match auth_token {
        None => PreviewUrlResponse { signature: None, expires_at_unix: None },
        Some(token) => {
            let expires = now_unix + ttl;
            PreviewUrlResponse { signature: Some(sign(token, sandbox_id, port, expires)), expires_at_unix: Some(expires) }
        }
    }
}

#[tracing::instrument(skip(state, request))]
pub async fn create_preview_url(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(request): Json<PreviewUrlRequest>,
) -> Result<Json<PreviewUrlResponse>, AppError> {
    let ttl = resolve_ttl(request.port, request.ttl_secs).map_err(AppError::BadRequest)?;
    if !state.sandboxes.lock().unwrap().contains_key(&id) {
        return Err(AppError::NotFound(id));
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    Ok(Json(mint(state.config.auth_token.as_deref(), &id, request.port, ttl, now)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::preview_signature::verify;

    #[test]
    fn ttl_defaults_and_is_bounded() {
        assert_eq!(resolve_ttl(3000, None), Ok(DEFAULT_TTL_SECS));
        assert_eq!(resolve_ttl(3000, Some(60)), Ok(60));
        assert_eq!(resolve_ttl(3000, Some(MAX_TTL_SECS)), Ok(MAX_TTL_SECS));
        assert!(resolve_ttl(3000, Some(0)).is_err());
        assert!(resolve_ttl(3000, Some(MAX_TTL_SECS + 1)).is_err());
        assert!(resolve_ttl(0, None).is_err());
    }

    #[test]
    fn a_minted_signature_verifies_for_exactly_its_sandbox_port_and_window() {
        let r = mint(Some("tok"), "sbx", 8080, 60, 1_000);
        assert_eq!(r.expires_at_unix, Some(1_060));
        let sig = r.signature.unwrap();
        assert_eq!(verify("tok", "sbx", 8080, &sig, 1_059), Ok(()));
        assert!(verify("tok", "sbx", 8080, &sig, 1_060).is_err());
        assert!(verify("tok", "sbx", 8081, &sig, 1_000).is_err());
    }

    #[test]
    fn without_an_auth_token_there_is_nothing_to_sign() {
        assert_eq!(mint(None, "sbx", 8080, 60, 1_000), PreviewUrlResponse { signature: None, expires_at_unix: None });
    }
}
