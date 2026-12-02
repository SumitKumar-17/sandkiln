//! Always-on network safety rules for the sandbox bridge, installed before any
//! per-sandbox policy and not removable by one.
//!
//! Two chains, each entered by one jump keyed on the bridge interface:
//!
//! - `SK-HARD-DENY`, entered from `FORWARD` for traffic arriving from the
//!   bridge: drops `169.254.0.0/16` (link-local, which holds the cloud metadata
//!   address on a cloud host) and the bridge's own subnet (guest to guest,
//!   already blocked at L2 by port isolation; this is the second layer). Every
//!   per-sandbox egress chain begins with a jump here (`egress::apply`), so an
//!   `allow_cidrs` entry cannot reopen what this closes. Firecracker answers
//!   the metadata service itself inside the device model, so MMDS is not
//!   affected: only the path out through the uplink is.
//! - `SK-INPUT`, entered from `INPUT` for traffic arriving from the bridge,
//!   which is traffic addressed to the host itself. Without it a guest reaches
//!   every host service bound to `0.0.0.0` (verified live before this chain
//!   existed) through the gateway address or any other address of the host.
//!   Only replies to connections the host opened (the daemon's preview proxy
//!   dials into guests), DNS and ping to the gateway are accepted.
//!
//! `SK-INPUT6` does the `SK-INPUT` job for IPv6 (`ip6tables`). Guests get a
//! link-local IPv6 address, and a host service listening on `::` was reachable
//! over the bridge's link-local address (verified live), so the IPv4 lock alone
//! left the hole open. Only neighbour discovery, ping and replies are accepted.
//! Forwarding of IPv6 is not set up, so there is no IPv6 `FORWARD` counterpart.
//! A host without `ip6tables` gets a warning, not a startup failure.
//!
//! Turning the feature off empties the chains and removes the jumps; the
//! `SK-HARD-DENY` chain itself stays so per-sandbox chains can always jump to it.

use crate::network::run;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::process::{Command, Stdio};

/// Entered first by every per-sandbox egress chain; always exists.
pub(crate) const HARD_DENY_CHAIN: &str = "SK-HARD-DENY";
const INPUT_CHAIN: &str = "SK-INPUT";

const INPUT6_CHAIN: &str = "SK-INPUT6";

const LINK_LOCAL: &str = "169.254.0.0/16";

/// The network address of `gateway`/`prefix_len` in CIDR form.
pub fn subnet_cidr(gateway: Ipv4Addr, prefix_len: u8) -> String {
    let mask = if prefix_len == 0 { 0 } else { u32::MAX << (32 - u32::from(prefix_len.min(32))) };
    format!("{}/{prefix_len}", Ipv4Addr::from(u32::from(gateway) & mask))
}

/// `iptables-restore` input for the `SK-HARD-DENY` chain. Empty body when
/// `enabled` is false, which flushes it.
pub(crate) fn hard_deny_restore(enabled: bool, subnet: &str) -> String {
    let mut out = format!("*filter\n:{HARD_DENY_CHAIN} - [0:0]\n");
    if enabled {
        out.push_str(&format!("-A {HARD_DENY_CHAIN} -d {LINK_LOCAL} -j DROP\n"));
        out.push_str(&format!("-A {HARD_DENY_CHAIN} -d {subnet} -j DROP\n"));
    }
    out.push_str("COMMIT\n");
    out
}

/// `iptables-restore` input for the `SK-INPUT` chain.
pub(crate) fn input_restore(enabled: bool, gateway: Ipv4Addr) -> String {
    let mut out = format!("*filter\n:{INPUT_CHAIN} - [0:0]\n");
    if enabled {
        out.push_str(&format!("-A {INPUT_CHAIN} -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT\n"));
        out.push_str(&format!("-A {INPUT_CHAIN} -d {gateway} -p udp --dport 53 -j ACCEPT\n"));
        out.push_str(&format!("-A {INPUT_CHAIN} -d {gateway} -p tcp --dport 53 -j ACCEPT\n"));
        out.push_str(&format!("-A {INPUT_CHAIN} -d {gateway} -p icmp --icmp-type echo-request -j ACCEPT\n"));
        out.push_str(&format!("-A {INPUT_CHAIN} -j DROP\n"));
    }
    out.push_str("COMMIT\n");
    out
}

/// `ip6tables-restore` input for the `SK-INPUT6` chain. ICMPv6 neighbour
/// discovery must pass or the guest and host cannot resolve each other's link
/// layer address at all.
pub(crate) fn input6_restore(enabled: bool) -> String {
    let mut out = format!("*filter\n:{INPUT6_CHAIN} - [0:0]\n");
    if enabled {
        out.push_str(&format!("-A {INPUT6_CHAIN} -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT\n"));
        for icmp_type in ["neighbour-solicitation", "neighbour-advertisement", "echo-request"] {
            out.push_str(&format!("-A {INPUT6_CHAIN} -p ipv6-icmp --icmpv6-type {icmp_type} -j ACCEPT\n"));
        }
        out.push_str(&format!("-A {INPUT6_CHAIN} -j DROP\n"));
    }
    out.push_str("COMMIT\n");
    out
}

/// Installs (`enabled`) or removes the safety rules for `bridge`. Idempotent:
/// both chains are rewritten and the jumps are added only when missing, so it
/// is safe on every daemon start and after a host reboot wiped iptables.
pub fn apply(enabled: bool, bridge: &str, gateway: Ipv4Addr, prefix_len: u8) -> io::Result<()> {
    // Chains are (re)written before the jumps exist when installing, and the
    // jumps are removed before the chains are emptied when uninstalling, so
    // there is never a moment where the jump points at a half-built chain.
    let subnet = subnet_cidr(gateway, prefix_len);
    if enabled {
        restore("iptables-restore", &hard_deny_restore(true, &subnet))?;
        restore("iptables-restore", &input_restore(true, gateway))?;
        ensure_jump("iptables", "FORWARD", bridge, HARD_DENY_CHAIN)?;
        ensure_jump("iptables", "INPUT", bridge, INPUT_CHAIN)?;
        if let Err(e) = restore("ip6tables-restore", &input6_restore(true)).and_then(|_| ensure_jump("ip6tables", "INPUT", bridge, INPUT6_CHAIN)) {
            tracing::warn!(error = %e, "could not install the IPv6 host lockdown: a sandbox may reach host services over IPv6 link-local");
        }
    } else {
        remove_jump("iptables", "FORWARD", bridge, HARD_DENY_CHAIN);
        remove_jump("iptables", "INPUT", bridge, INPUT_CHAIN);
        remove_jump("ip6tables", "INPUT", bridge, INPUT6_CHAIN);
        restore("iptables-restore", &hard_deny_restore(false, &subnet))?;
        restore("iptables-restore", &input_restore(false, gateway))?;
        // Best effort: a host without ip6tables never had the chain.
        let _ = restore("ip6tables-restore", &input6_restore(false));
    }
    Ok(())
}

/// `-I <chain> 1`, so the jump sits above anything a per-sandbox policy or
/// another tool inserted later at the top.
fn ensure_jump(program: &str, chain: &str, bridge: &str, target: &str) -> io::Result<()> {
    let rule = ["-i", bridge, "-j", target];
    let mut check = vec!["-C", chain];
    check.extend_from_slice(&rule);
    if Command::new(program).args(&check).output()?.status.success() {
        return Ok(());
    }
    let mut insert = vec!["-I", chain, "1"];
    insert.extend_from_slice(&rule);
    run(program, &insert)
}

fn remove_jump(program: &str, chain: &str, bridge: &str, target: &str) {
    // A loop, not one call: an earlier daemon version or a manual run may have
    // left the jump in more than once.
    while Command::new(program).args(["-D", chain, "-i", bridge, "-j", target]).output().map(|o| o.status.success()).unwrap_or(false) {}
}

fn restore(program: &str, input: &str) -> io::Result<()> {
    let mut child = Command::new(program).arg("--noflush").stdin(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    child.stdin.take().expect("stdin was piped").write_all(input.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{program} failed: {}\n--- input ---\n{input}",
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnet_is_the_masked_network_address() {
        assert_eq!(subnet_cidr("172.16.0.1".parse().unwrap(), 24), "172.16.0.0/24");
        assert_eq!(subnet_cidr("10.1.2.77".parse().unwrap(), 16), "10.1.0.0/16");
        assert_eq!(subnet_cidr("10.1.2.77".parse().unwrap(), 32), "10.1.2.77/32");
        assert_eq!(subnet_cidr("10.1.2.77".parse().unwrap(), 0), "0.0.0.0/0");
    }

    #[test]
    fn hard_deny_drops_link_local_and_the_bridge_subnet() {
        let rules = hard_deny_restore(true, "172.16.0.0/24");
        assert!(rules.contains("-A SK-HARD-DENY -d 169.254.0.0/16 -j DROP"));
        assert!(rules.contains("-A SK-HARD-DENY -d 172.16.0.0/24 -j DROP"));
        assert!(rules.starts_with("*filter\n:SK-HARD-DENY - [0:0]\n") && rules.ends_with("COMMIT\n"));
    }

    #[test]
    fn input_chain_accepts_only_replies_dns_and_ping_to_the_gateway_then_drops() {
        let rules = input_restore(true, "172.16.0.1".parse().unwrap());
        let body: Vec<&str> = rules.lines().filter(|l| l.starts_with("-A")).collect();
        assert_eq!(body.len(), 5, "{rules}");
        assert!(body[0].contains("ESTABLISHED,RELATED"), "replies to host-initiated connections must come first");
        assert!(body[1].contains("-d 172.16.0.1") && body[1].contains("udp --dport 53"));
        assert!(body[2].contains("-d 172.16.0.1") && body[2].contains("tcp --dport 53"));
        assert!(body[3].contains("echo-request"));
        assert_eq!(body[4], "-A SK-INPUT -j DROP", "the last rule must be the catch-all drop");
    }

    #[test]
    fn input6_chain_lets_neighbour_discovery_through_and_drops_the_rest() {
        let rules = input6_restore(true);
        let body: Vec<&str> = rules.lines().filter(|l| l.starts_with("-A")).collect();
        assert!(body[0].contains("ESTABLISHED,RELATED"));
        assert!(rules.contains("neighbour-solicitation") && rules.contains("neighbour-advertisement"));
        assert_eq!(body.last().copied(), Some("-A SK-INPUT6 -j DROP"));
    }

    #[test]
    fn disabled_rewrites_the_chains_empty() {
        for rules in [hard_deny_restore(false, "172.16.0.0/24"), input_restore(false, "172.16.0.1".parse().unwrap()), input6_restore(false)] {
            assert!(!rules.contains("-A "), "{rules}");
            assert!(rules.contains("COMMIT"));
        }
    }
}
