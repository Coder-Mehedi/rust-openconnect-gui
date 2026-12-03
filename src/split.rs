//! Split tunneling: send only listed hosts/networks through the VPN.
//!
//! openconnect configures routes and DNS by running a vpnc-script with the
//! server's settings in environment variables. openconnect runs `--script`
//! through `/bin/sh -c`, so we pass a small shell command that overrides
//! those variables and then execs the real vpnc-script:
//!
//! - `CISCO_SPLIT_INC*` / `CISCO_IPV6_SPLIT_INC*` are replaced with our list,
//!   so no default route is installed (a count of 0 means "no routes").
//! - DNS variables are unset so the system resolver is left alone; hostnames
//!   are resolved before connecting, using that normal resolver.
//!
//! The same overrides apply when openconnect calls the script again on
//! disconnect, so exactly the routes we added get removed.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::path::Path;

/// Where distributions and package managers install vpnc-script.
const VPNC_SCRIPT_CANDIDATES: &[&str] = &[
    "/etc/vpnc/vpnc-script",
    "/usr/share/vpnc-scripts/vpnc-script",
    "/usr/local/etc/vpnc/vpnc-script",
    "/opt/homebrew/etc/vpnc/vpnc-script",
    "/opt/local/etc/vpnc-scripts/vpnc-script",
    "/usr/local/share/vpnc-scripts/vpnc-script",
];

pub fn vpnc_script() -> Option<&'static str> {
    VPNC_SCRIPT_CANDIDATES.iter().copied().find(|p| Path::new(p).is_file())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Net(IpAddr, u8),
    Host(String),
}

/// Accepts `10.0.0.0/8`, `192.0.2.7`, `2001:db8::/32`, `git.example.com`,
/// `https://git.example.com:8443/some/path`.
pub fn parse_entry(raw: &str) -> Result<Target, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty entry".into());
    }
    let s = s.split_once("://").map(|(_, rest)| rest).unwrap_or(s);

    // CIDR first, since it also contains a '/'.
    if let Some((addr, len)) = s.split_once('/')
        && let (Ok(ip), Ok(len)) = (addr.parse::<IpAddr>(), len.parse::<u8>())
    {
        let max = if ip.is_ipv4() { 32 } else { 128 };
        if len > max {
            return Err(format!("{raw}: prefix length must be at most {max}"));
        }
        return Ok(Target::Net(mask(ip, len), len));
    }

    // URL-ish: drop path/query, user info and port.
    let host = s.split(['/', '?', '#']).next().unwrap_or(s);
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else if host.matches(':').count() == 1 {
        host.split(':').next().unwrap_or(host)
    } else {
        host
    };

    if let Ok(ip) = host.parse::<IpAddr>() {
        let len = if ip.is_ipv4() { 32 } else { 128 };
        return Ok(Target::Net(ip, len));
    }
    let valid = !host.is_empty()
        && host.len() <= 253
        && host.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        && !host.starts_with(['-', '.']);
    if valid {
        Ok(Target::Host(host.trim_end_matches('.').to_ascii_lowercase()))
    } else {
        Err(format!("{raw}: not an IP address, network or hostname"))
    }
}

fn mask(ip: IpAddr, len: u8) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => {
            let m = if len == 0 { 0 } else { u32::MAX << (32 - len) };
            IpAddr::V4(Ipv4Addr::from(u32::from(v4) & m))
        }
        IpAddr::V6(v6) => {
            let m = if len == 0 { 0 } else { u128::MAX << (128 - len) };
            IpAddr::V6(Ipv6Addr::from(u128::from(v6) & m))
        }
    }
}

fn dotted_mask(len: u8) -> Ipv4Addr {
    Ipv4Addr::from(if len == 0 { 0 } else { u32::MAX << (32 - len) })
}

/// Parse and resolve every entry. Returns the networks to route plus
/// human-readable notes (what each hostname resolved to, and failures).
pub fn resolve(entries: &[String]) -> (Vec<(IpAddr, u8)>, Vec<String>) {
    let mut nets = BTreeSet::new();
    let mut notes = Vec::new();
    for raw in entries.iter().filter(|e| !e.trim().is_empty()) {
        match parse_entry(raw) {
            Ok(Target::Net(ip, len)) => {
                nets.insert((ip, len));
            }
            Ok(Target::Host(host)) => match (host.as_str(), 0u16).to_socket_addrs() {
                Ok(addrs) => {
                    let ips: BTreeSet<IpAddr> = addrs.map(|a| a.ip()).collect();
                    if ips.is_empty() {
                        notes.push(format!("split tunnel: {host} has no addresses — skipped"));
                    } else {
                        let list: Vec<String> = ips.iter().map(|i| i.to_string()).collect();
                        notes.push(format!("split tunnel: {host} → {}", list.join(", ")));
                        for ip in ips {
                            nets.insert((ip, if ip.is_ipv4() { 32 } else { 128 }));
                        }
                    }
                }
                Err(e) => notes.push(format!("split tunnel: cannot resolve {host} ({e}) — skipped")),
            },
            Err(e) => notes.push(format!("split tunnel: {e} — skipped")),
        }
    }
    (nets.into_iter().collect(), notes)
}

/// The `--script` value: override the routing/DNS variables, then hand over
/// to the real vpnc-script. Every interpolated value is a formatted IP
/// address or number, so nothing needs shell quoting.
pub fn script_command(vpnc_script: &str, nets: &[(IpAddr, u8)]) -> String {
    let mut assigns = Vec::new();
    let v4: Vec<_> = nets.iter().filter(|(ip, _)| ip.is_ipv4()).collect();
    let v6: Vec<_> = nets.iter().filter(|(ip, _)| ip.is_ipv6()).collect();

    assigns.push(format!("CISCO_SPLIT_INC={}", v4.len()));
    for (i, (ip, len)) in v4.iter().enumerate() {
        assigns.push(format!("CISCO_SPLIT_INC_{i}_ADDR={ip}"));
        assigns.push(format!("CISCO_SPLIT_INC_{i}_MASK={}", dotted_mask(*len)));
        assigns.push(format!("CISCO_SPLIT_INC_{i}_MASKLEN={len}"));
    }
    assigns.push(format!("CISCO_IPV6_SPLIT_INC={}", v6.len()));
    for (i, (ip, len)) in v6.iter().enumerate() {
        assigns.push(format!("CISCO_IPV6_SPLIT_INC_{i}_ADDR={ip}"));
        assigns.push(format!("CISCO_IPV6_SPLIT_INC_{i}_MASKLEN={len}"));
    }

    format!(
        "unset INTERNAL_IP4_DNS INTERNAL_IP6_DNS CISCO_DEF_DOMAIN CISCO_SPLIT_DNS \
         CISCO_SPLIT_EXC CISCO_IPV6_SPLIT_EXC; export {}; exec '{}'",
        assigns.join(" "),
        vpnc_script.replace('\'', r"'\''"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn net(s: &str, len: u8) -> Target {
        Target::Net(s.parse().unwrap(), len)
    }

    #[test]
    fn parses_entries() {
        assert_eq!(parse_entry("10.1.2.3/8").unwrap(), net("10.0.0.0", 8));
        assert_eq!(parse_entry(" 192.0.2.7 ").unwrap(), net("192.0.2.7", 32));
        assert_eq!(parse_entry("2001:db8::1/32").unwrap(), net("2001:db8::", 32));
        assert_eq!(parse_entry("[2001:db8::1]:443").unwrap(), net("2001:db8::1", 128));
        assert_eq!(
            parse_entry("https://gitlab.vivasoftltd.io").unwrap(),
            Target::Host("gitlab.vivasoftltd.io".into())
        );
        assert_eq!(
            parse_entry("https://user@Git.Example.com:8443/a/b?c").unwrap(),
            Target::Host("git.example.com".into())
        );
        assert_eq!(parse_entry("http://192.0.2.9:8080/x").unwrap(), net("192.0.2.9", 32));
        assert!(parse_entry("10.0.0.0/33").is_err());
        assert!(parse_entry("not a host").is_err());
        assert!(parse_entry("rm -rf;").is_err());
    }

    #[test]
    fn literal_entries_resolve_without_dns() {
        let (nets, notes) = resolve(&["10.0.0.0/8".into(), "".into(), "10.9.9.9/8".into()]);
        assert_eq!(nets, vec![("10.0.0.0".parse().unwrap(), 8)]);
        assert!(notes.is_empty());
    }

    #[test]
    fn builds_script_command() {
        let nets = vec![
            ("10.0.0.0".parse().unwrap(), 8),
            ("192.0.2.7".parse().unwrap(), 32),
            ("2001:db8::1".parse().unwrap(), 128),
        ];
        let cmd = script_command("/etc/vpnc/vpnc-script", &nets);
        assert!(cmd.contains("CISCO_SPLIT_INC=2 "));
        assert!(cmd.contains("CISCO_SPLIT_INC_0_ADDR=10.0.0.0 CISCO_SPLIT_INC_0_MASK=255.0.0.0 CISCO_SPLIT_INC_0_MASKLEN=8"));
        assert!(cmd.contains("CISCO_SPLIT_INC_1_MASK=255.255.255.255"));
        assert!(cmd.contains("CISCO_IPV6_SPLIT_INC=1 CISCO_IPV6_SPLIT_INC_0_ADDR=2001:db8::1 CISCO_IPV6_SPLIT_INC_0_MASKLEN=128"));
        assert!(cmd.starts_with("unset INTERNAL_IP4_DNS"));
        assert!(cmd.ends_with("exec '/etc/vpnc/vpnc-script'"));

        let none = script_command("/x", &[("10.0.0.0".parse().unwrap(), 8)]);
        assert!(none.contains("CISCO_IPV6_SPLIT_INC=0;"), "no IPv6 default route: {none}");
    }
}
