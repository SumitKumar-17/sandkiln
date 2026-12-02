//! The Firecracker release a daemon runs against, and whether a snapshot taken
//! by one release can be loaded by another.
//!
//! A snapshot's `state.snap` is written in Firecracker's own versioned format.
//! Firecracker supports loading across patch releases of one minor version but
//! makes no promise across minors, so a restore is refused up front on a
//! `major.minor` mismatch with an error that names both versions, instead of
//! surfacing as an opaque deserialisation failure from the VMM process.

use std::io;
use std::path::Path;
use std::process::Command;

/// Runs `<bin> --version` and returns the release, e.g. `v1.18.0`.
pub fn query(firecracker_bin: &Path) -> io::Result<String> {
    let out = Command::new(firecracker_bin).arg("--version").output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("`{} --version` exited with {}", firecracker_bin.display(), out.status)));
    }
    parse(&String::from_utf8_lossy(&out.stdout)).ok_or_else(|| {
        io::Error::other(format!("could not find a version in the output of `{} --version`", firecracker_bin.display()))
    })
}

/// Pulls `v1.18.0` out of `--version` output (`Firecracker v1.18.0` plus
/// possibly further lines).
pub fn parse(output: &str) -> Option<String> {
    output
        .split_whitespace()
        .find(|word| major_minor(word).is_some())
        .map(|word| if word.starts_with('v') { word.to_string() } else { format!("v{word}") })
}

fn major_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    // A patch component is required, so a bare "1.18" or a stray number is not a version.
    parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Whether a snapshot recorded under `recorded` may be loaded by `running`.
/// `Ok` when they share `major.minor`, or when either is unknown (a snapshot
/// from before the version was recorded: Firecracker's own format check is
/// then the only guard and its error is surfaced as is). `Err` carries the
/// message to show the caller.
pub fn check_restore(recorded: Option<&str>, running: Option<&str>) -> Result<(), String> {
    let (Some(recorded), Some(running)) = (recorded, running) else { return Ok(()) };
    match (major_minor(recorded), major_minor(running)) {
        (Some(a), Some(b)) if a != b => Err(format!(
            "this snapshot was taken by Firecracker {recorded} and cannot be loaded by the running {running}: \
             Firecracker only guarantees snapshot compatibility within one minor version. Run the daemon with \
             a {recorded} binary (firecracker_bin) to restore it, or delete the snapshot"
        )),
        _ => Ok(()),
    }
}

/// Appended to a failed load of a snapshot with no recorded version. Observed
/// live: a snapshot written by v1.16.1 fails to load under v1.18.0 with only
/// "bitcode error", so the bare Firecracker message is not enough to act on.
pub fn unrecorded_load_hint(running: Option<&str>) -> String {
    let running = running.unwrap_or("the running release");
    format!(
        "this snapshot has no recorded Firecracker version; if it was taken by a different minor release than \
         {running} (for example v1.16.1, which v1.18.0 cannot load) it can only be restored with the binary that wrote it"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_output() {
        assert_eq!(parse("Firecracker v1.18.0\n").as_deref(), Some("v1.18.0"));
        assert_eq!(parse("Firecracker v1.16.1\n\nExtra line\n").as_deref(), Some("v1.16.1"));
        assert_eq!(parse("Firecracker 1.18.0").as_deref(), Some("v1.18.0"));
        assert_eq!(parse("Firecracker").as_deref(), None);
        assert_eq!(parse("").as_deref(), None);
    }

    #[test]
    fn same_minor_is_compatible_across_patches() {
        assert!(check_restore(Some("v1.18.0"), Some("v1.18.3")).is_ok());
        assert!(check_restore(Some("v1.18.0"), Some("v1.18.0")).is_ok());
    }

    #[test]
    fn different_minor_or_major_is_refused_with_both_versions_named() {
        let err = check_restore(Some("v1.16.1"), Some("v1.18.0")).unwrap_err();
        assert!(err.contains("v1.16.1") && err.contains("v1.18.0"), "{err}");
        assert!(check_restore(Some("v1.18.0"), Some("v2.0.0")).is_err());
    }

    #[test]
    fn hint_names_the_running_release() {
        assert!(unrecorded_load_hint(Some("v1.18.0")).contains("v1.18.0"));
    }

    #[test]
    fn unknown_versions_are_allowed_through() {
        assert!(check_restore(None, Some("v1.18.0")).is_ok());
        assert!(check_restore(Some("v1.16.1"), None).is_ok());
        assert!(check_restore(Some("garbage"), Some("v1.18.0")).is_ok());
    }
}
