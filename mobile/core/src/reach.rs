//! How the phone reaches a machine, in words: the label under a machine's
//! name ("Tailscale", "Tailscale SSH", "Local network").

use std::net::IpAddr;

/// The label for reaching a machine at `address`.
pub fn label(address: &str, tailscale_ssh: bool) -> String {
    if tailscale_ssh {
        return "Tailscale SSH".into();
    }
    if is_tailscale(address) {
        return "Tailscale".into();
    }
    if is_local(address) {
        return "Local network".into();
    }
    address.to_string()
}

/// A tailnet name (`*.ts.net`) or address (100.64.0.0/10, fd7a:115c:a1e0::/48).
pub fn is_tailscale(address: &str) -> bool {
    let host = address.trim_end_matches('.').to_ascii_lowercase();
    if host.ends_with(".ts.net") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let [a, b, ..] = v4.octets();
            a == 100 && (64..128).contains(&b)
        }
        Ok(IpAddr::V6(v6)) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
        Err(_) => false,
    }
}

/// A name or address only the same network reaches: `.local`, a private or
/// link-local address, or loopback.
pub fn is_local(address: &str) -> bool {
    let host = address.trim_end_matches('.').to_ascii_lowercase();
    if host.ends_with(".local") || host == "localhost" {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_private() || v4.is_link_local() || v4.is_loopback(),
        Ok(IpAddr::V6(v6)) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
        Err(_) => false,
    }
}

/// Whether the machine is likely a Mac: the pairing code names a Mac's
/// `.local` host name among its addresses. Used only to word the asleep
/// screen (a Mac needs to be awake with Remote Login on).
pub fn looks_like_mac(addresses: &[String]) -> bool {
    addresses.iter().any(|a| {
        a.trim_end_matches('.')
            .to_ascii_lowercase()
            .ends_with(".local")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        assert_eq!(label("devbox.tail4e2a.ts.net", false), "Tailscale");
        assert_eq!(label("100.101.102.103", false), "Tailscale");
        assert_eq!(label("100.128.0.1", false), "100.128.0.1");
        assert_eq!(label("fd7a:115c:a1e0::1", false), "Tailscale");
        assert_eq!(label("192.168.1.20", false), "Local network");
        assert_eq!(label("studio.local", false), "Local network");
        assert_eq!(label("example.com", false), "example.com");
        assert_eq!(label("192.168.1.20", true), "Tailscale SSH");
    }

    #[test]
    fn a_mac_by_its_local_name() {
        assert!(looks_like_mac(&["100.1.2.3".into(), "Studio.local".into()]));
        assert!(!looks_like_mac(&["devbox.tail4e2a.ts.net".into()]));
    }
}
