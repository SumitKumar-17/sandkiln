//! Signed, short-lived preview URLs.
//!
//! A preview URL is opened by a browser tab or an `<iframe>`, neither of which
//! can send an `Authorization` header. Putting the master API token in the
//! query string (what `?token=` used to do) leaks a credential that opens the
//! whole API into proxy logs, browser history and `Referer` headers. A
//! signature instead proves only "the holder of the API token allowed this
//! sandbox and this port until this time": leaking it exposes one dev server
//! for minutes, and it cannot be used against any other route.
//!
//! The signature is `<expires_unix>.<hex HMAC-SHA256>` over the sandbox id, the
//! port and the expiry. The key is derived from the configured auth token with a
//! domain-separation label, so nothing is stored, signatures survive a daemon
//! restart, and rotating the token invalidates every outstanding one. The
//! signature is carried in the reserved `sk_sig` query parameter, stripped
//! before the request reaches the guest.

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;

/// Query parameter carrying the signature. Reserved: never forwarded to the guest.
pub(crate) const SIGNATURE_QUERY_PARAM: &str = "sk_sig";
/// Lifetime of a signature when the caller does not ask for one.
pub(crate) const DEFAULT_TTL_SECS: u64 = 900;
/// Longest lifetime a caller may ask for.
pub(crate) const MAX_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SignatureError {
    Malformed,
    Mismatch,
    Expired,
}

fn mac_for(auth_token: &str, sandbox_id: &str, port: u16, expires_unix: u64) -> HmacSha256 {
    let mut key_mac = HmacSha256::new_from_slice(auth_token.as_bytes()).expect("HMAC accepts a key of any length");
    key_mac.update(b"sandkiln preview url signing key v1");
    let key = key_mac.finalize().into_bytes();

    let mut mac = HmacSha256::new_from_slice(&key).expect("HMAC accepts a key of any length");
    // Newline-separated: a sandbox id cannot contain one, so fields cannot bleed into each other.
    mac.update(format!("preview\n{sandbox_id}\n{port}\n{expires_unix}").as_bytes());
    mac
}

/// The signature value for `sandbox_id`:`port`, valid until `expires_unix`.
pub(crate) fn sign(auth_token: &str, sandbox_id: &str, port: u16, expires_unix: u64) -> String {
    let tag = mac_for(auth_token, sandbox_id, port, expires_unix).finalize().into_bytes();
    let hex: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    format!("{expires_unix}.{hex}")
}

/// Checks `signature` for `sandbox_id`:`port` at `now_unix`. The MAC is compared
/// in constant time and before the expiry is trusted, so a forged expiry reads
/// as a mismatch.
pub(crate) fn verify(auth_token: &str, sandbox_id: &str, port: u16, signature: &str, now_unix: u64) -> Result<(), SignatureError> {
    let (expires, hex) = signature.split_once('.').ok_or(SignatureError::Malformed)?;
    let expires_unix: u64 = expires.parse().map_err(|_| SignatureError::Malformed)?;
    let tag = decode_hex(hex).ok_or(SignatureError::Malformed)?;
    mac_for(auth_token, sandbox_id, port, expires_unix).verify_slice(&tag).map_err(|_| SignatureError::Mismatch)?;
    if now_unix >= expires_unix {
        return Err(SignatureError::Expired);
    }
    Ok(())
}

fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if s.len() & 1 == 1 || !s.is_ascii() {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "operator-secret";

    #[test]
    fn a_fresh_signature_verifies() {
        let sig = sign(TOKEN, "sbx-1", 3000, 2_000);
        assert_eq!(verify(TOKEN, "sbx-1", 3000, &sig, 1_000), Ok(()));
    }

    #[test]
    fn it_expires_at_its_expiry_second() {
        let sig = sign(TOKEN, "sbx-1", 3000, 2_000);
        assert_eq!(verify(TOKEN, "sbx-1", 3000, &sig, 1_999), Ok(()));
        assert_eq!(verify(TOKEN, "sbx-1", 3000, &sig, 2_000), Err(SignatureError::Expired));
        assert_eq!(verify(TOKEN, "sbx-1", 3000, &sig, 9_999), Err(SignatureError::Expired));
    }

    #[test]
    fn it_is_bound_to_the_sandbox_and_the_port() {
        let sig = sign(TOKEN, "sbx-1", 3000, 2_000);
        assert_eq!(verify(TOKEN, "sbx-2", 3000, &sig, 1_000), Err(SignatureError::Mismatch));
        assert_eq!(verify(TOKEN, "sbx-1", 3001, &sig, 1_000), Err(SignatureError::Mismatch));
    }

    #[test]
    fn a_different_auth_token_invalidates_it() {
        let sig = sign(TOKEN, "sbx-1", 3000, 2_000);
        assert_eq!(verify("rotated-secret", "sbx-1", 3000, &sig, 1_000), Err(SignatureError::Mismatch));
    }

    #[test]
    fn extending_the_expiry_breaks_the_mac() {
        let sig = sign(TOKEN, "sbx-1", 3000, 2_000);
        let (_, mac) = sig.split_once('.').unwrap();
        let forged = format!("999999999.{mac}");
        assert_eq!(verify(TOKEN, "sbx-1", 3000, &forged, 1_000), Err(SignatureError::Mismatch));
    }

    #[test]
    fn the_master_token_itself_is_not_a_signature() {
        assert_eq!(verify(TOKEN, "sbx-1", 3000, TOKEN, 1_000), Err(SignatureError::Malformed));
    }

    #[test]
    fn malformed_values_are_rejected_without_panicking() {
        for bad in ["", ".", "abc", "12.", ".ab", "12.zz", "12.abc", "x.00", "12.é1", "18446744073709551616.00"] {
            assert!(verify(TOKEN, "sbx-1", 3000, bad, 1).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_signature_does_not_contain_the_auth_token() {
        assert!(!sign(TOKEN, "sbx-1", 3000, 2_000).contains(TOKEN));
    }

    #[test]
    fn fields_cannot_bleed_into_each_other() {
        // "sbx-1" + port 30001 vs "sbx-13" + port 0001 would collide without separators.
        let a = sign(TOKEN, "sbx-1", 30001, 2_000);
        assert_eq!(verify(TOKEN, "sbx-13", 1, &a, 1_000), Err(SignatureError::Mismatch));
    }
}
