//! Startup removal of per-sandbox egress state left by a previous daemon.
//!
//! Per-sandbox chains (`SK-EG-<tap>`) and their `FORWARD` jump rules live in
//! the kernel, not in the daemon, so a daemon that dies hard (`SIGKILL`, a
//! panic, a power-cut that keeps the firewall) leaves them behind with no
//! owner: a sandbox does not survive a daemon restart, so none of them can
//! belong to anything live. Left alone they are not inert. The jump is keyed
//! by guest IP, so when that address is leased again the stale chain's policy
//! applies to the new sandbox before anything else does (a `deny_all` left by
//! a dead sandbox silently cuts off its successor).
//!
//! The daemon owns the whole `SK-EG-` namespace on the host, the same way it
//! owns `SK-HARD-DENY` and `SK-INPUT`, so the sweep takes everything with that
//! prefix. A Firecracker process orphaned by the same crash loses its policy
//! with it: it has no owner either, and keeping its chain would not make that
//! process manageable (see `docs/findings.md`). The parsing is pure and
//! unit-tested; only `sweep_stale` touches iptables.

use std::io;
use std::process::Command;

const CHAIN_PREFIX: &str = "SK-EG-";

/// What a sweep found and removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SweepReport {
    pub jumps_removed: usize,
    pub chains_removed: usize,
    /// Operations that failed, as one line each. A non-empty list means some
    /// stale state remains.
    pub failures: Vec<String>,
}

/// Whether `name` is a chain this daemon creates: the prefix and then only
/// characters a tap name can hold, so nothing here can be mistaken for another
/// tool's chain or smuggle an argument.
fn is_egress_chain(name: &str) -> bool {
    name.len() > CHAIN_PREFIX.len()
        && name.starts_with(CHAIN_PREFIX)
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// The `-D` argument lists that delete every `FORWARD` rule jumping to an
/// egress chain, from `iptables -S FORWARD` output. One entry per rule, so a
/// duplicated rule is deleted once per copy.
fn stale_jump_deletions(forward_rules: &str) -> Vec<Vec<String>> {
    forward_rules
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            if words.next() != Some("-A") || words.next() != Some("FORWARD") {
                return None;
            }
            let rest: Vec<&str> = words.collect();
            // The target is the last two words: `-j <chain>`.
            let [.., "-j", target] = rest.as_slice() else { return None };
            if !is_egress_chain(target) {
                return None;
            }
            let mut args = vec!["-D".to_string(), "FORWARD".to_string()];
            args.extend(rest.iter().map(|w| w.to_string()));
            Some(args)
        })
        .collect()
}

/// Names of the egress chains that exist, from `iptables -S` output (`-N <chain>`).
fn stale_chains(all_rules: &str) -> Vec<String> {
    all_rules
        .lines()
        .filter_map(|line| line.strip_prefix("-N "))
        .map(str::trim)
        .filter(|name| is_egress_chain(name))
        .map(String::from)
        .collect()
}

fn iptables_output(args: &[&str]) -> io::Result<String> {
    let out = Command::new("iptables").args(["-w", "5"]).args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!("iptables {args:?} failed: {}", String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn iptables_run(args: &[&str]) -> io::Result<()> {
    iptables_output(args).map(|_| ())
}

/// Removes every egress chain and `FORWARD` jump to one. Call once at daemon
/// start, before the listener binds, when no sandbox can hold a policy.
/// Returns `Err` only when the rule set could not be read at all; a single
/// failed deletion is recorded in `SweepReport::failures` and the sweep goes on.
pub fn sweep_stale() -> io::Result<SweepReport> {
    let mut report = SweepReport::default();
    for args in stale_jump_deletions(&iptables_output(&["-S", "FORWARD"])?) {
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        match iptables_run(&argv) {
            Ok(()) => report.jumps_removed += 1,
            Err(e) => report.failures.push(e.to_string()),
        }
    }
    // Read after the jumps are gone: a chain still referenced cannot be deleted.
    for chain in stale_chains(&iptables_output(&["-S"])?) {
        match iptables_run(&["-F", &chain]).and_then(|()| iptables_run(&["-X", &chain])) {
            Ok(()) => report.chains_removed += 1,
            Err(e) => report.failures.push(e.to_string()),
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORWARD: &str = "\
-P FORWARD ACCEPT
-A FORWARD -i sktapbr0 -j SK-HARD-DENY
-A FORWARD -s 172.16.0.27/32 -o enp0s31f6 -j SK-EG-sktap15
-A FORWARD -s 172.16.0.27/32 -o enp0s31f6 -j SK-EG-sktap15
-A FORWARD -j DOCKER-USER
-A FORWARD -s 10.0.0.1/32 -j SK-EGRESS-OTHER
-A FORWARD -i sktapbr0 -o enp0s31f6 -j ACCEPT
";

    #[test]
    fn only_forward_jumps_into_egress_chains_are_selected() {
        let deletions = stale_jump_deletions(FORWARD);
        assert_eq!(deletions.len(), 2, "both copies of the duplicated rule: {deletions:?}");
        assert_eq!(deletions[0].join(" "), "-D FORWARD -s 172.16.0.27/32 -o enp0s31f6 -j SK-EG-sktap15");
        assert_eq!(deletions[0], deletions[1]);
    }

    #[test]
    fn rules_of_other_chains_and_tools_are_left_alone() {
        let rules = "-A INPUT -j SK-EG-sktap1\n-A FORWARD -j DOCKER\n-A FORWARD -j SK-HARD-DENY\n-A FORWARD -j SK-EGRESS-X\n";
        assert!(stale_jump_deletions(rules).is_empty());
    }

    #[test]
    fn a_rule_with_a_target_that_is_not_a_plain_chain_name_is_not_touched() {
        assert!(stale_jump_deletions("-A FORWARD -j SK-EG-a;b\n").is_empty());
        assert!(stale_jump_deletions("-A FORWARD -j SK-EG-\n").is_empty());
        assert!(stale_jump_deletions("-A FORWARD -j\n").is_empty());
    }

    #[test]
    fn chains_are_the_n_lines_with_the_egress_prefix() {
        let all = "-P INPUT ACCEPT\n-N DOCKER\n-N SK-EG-sktap15\n-N SK-HARD-DENY\n-N SK-INPUT\n-N SK-EG-sktap3\n-A SK-EG-sktap3 -j DROP\n";
        assert_eq!(stale_chains(all), ["SK-EG-sktap15", "SK-EG-sktap3"]);
    }

    #[test]
    fn nothing_stale_means_nothing_to_do() {
        assert!(stale_jump_deletions("-P FORWARD ACCEPT\n").is_empty());
        assert!(stale_chains("-P INPUT ACCEPT\n-N SK-HARD-DENY\n").is_empty());
    }
}
