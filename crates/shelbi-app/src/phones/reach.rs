//! How a phone reaches this machine: the addresses, user, port and host keys
//! a pairing code holds, and whether the machine is on Tailscale SSH.
//!
//! The host keys are the ones the SSH server here presents
//! (`ssh-keyscan`), so a phone checks the server it reaches against the
//! server that is running, not against files that may be stale. Nothing
//! answering is how a Mac with Remote Login off shows: Shelbi says so and
//! links to the setting, but never turns it on.

use std::net::{IpAddr, UdpSocket};
use std::time::Duration;

use super::keys::PublicKey;

/// System Settings ▸ General ▸ Sharing, where Remote Login is.
pub const REMOTE_LOGIN_SETTINGS: &str = "x-apple.systempreferences:com.apple.Sharing-Settings.extension";

/// How long `ssh-keyscan` waits for the server.
const KEYSCAN_TIMEOUT: Duration = Duration::from_secs(5);

/// What a code needs to reach this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// This machine's name, to show.
    pub machine: String,
    pub user: String,
    pub port: u16,
    /// Best first.
    pub addresses: Vec<String>,
    /// The host key the server presents, of the best kind it has.
    pub host_keys: Vec<PublicKey>,
    /// Tailscale SSH answers on the tailnet address: no key to pair.
    pub tailscale_ssh: bool,
}

/// What stands in the way of pairing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReachError {
    /// What is wrong, as a sentence.
    pub message: String,
    /// Where to fix it: System Settings' Sharing on a Mac.
    pub link: Option<String>,
}

impl std::fmt::Display for ReachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// What to look for.
#[derive(Debug, Clone, Default)]
pub struct Ask {
    /// The SSH port (22 when not given).
    pub port: Option<u16>,
    /// Addresses to put in the code instead of the ones found.
    pub addresses: Vec<String>,
    /// Don't look at Tailscale: pair by key even on Tailscale SSH.
    pub no_tailscale: bool,
}

impl Reach {
    /// Look at this machine. Blocks for as long as `tailscale` and
    /// `ssh-keyscan` take (a few seconds at most).
    pub fn discover(ask: &Ask) -> Result<Reach, ReachError> {
        let me = if ask.no_tailscale { None } else { shelbi_state::tailnet::status_now().and_then(|s| s.me) };
        let user = super::super::launch::ssh::local_user_name();
        let machine = me
            .as_ref()
            .map(|m| m.name().to_string())
            .filter(|n| !n.is_empty())
            .or_else(shelbi_core::platform::hostname)
            .map(|h| h.split('.').next().unwrap_or_default().to_string())
            .unwrap_or_else(|| "this machine".into());

        if let Some(me) = me.as_ref().filter(|m| m.offers_ssh()) {
            // Tailscale SSH answers port 22 on the tailnet address.
            let mut addresses = ask.addresses.clone();
            if addresses.is_empty() {
                addresses.extend((!me.dns_name.is_empty()).then(|| me.dns_name.clone()));
                addresses.extend(me.ips.iter().filter(|ip| ip.is_ipv4()).map(IpAddr::to_string));
            }
            let mut host_keys: Vec<PublicKey> = me.ssh_host_keys.iter().filter_map(|k| PublicKey::parse(k).ok()).collect();
            order(&mut host_keys);
            if host_keys.is_empty() || addresses.is_empty() {
                return Err(ReachError {
                    message: "Tailscale SSH is on here, but Tailscale didn't say this machine's address or host keys."
                        .into(),
                    link: None,
                });
            }
            return Ok(Reach { machine, user, port: 22, addresses, host_keys, tailscale_ssh: true });
        }

        let port = ask.port.unwrap_or(22);
        let mut host_keys = keyscan("127.0.0.1", port).map_err(|why| no_server(port, &why))?;
        order(&mut host_keys);
        let mut addresses = ask.addresses.clone();
        if addresses.is_empty() {
            if let Some(me) = &me {
                addresses.extend((!me.dns_name.is_empty()).then(|| me.dns_name.clone()));
                addresses.extend(me.ips.iter().filter(|ip| ip.is_ipv4()).map(IpAddr::to_string));
            }
            addresses.extend(local_ipv4().map(|ip| ip.to_string()));
            if let Some(host) = shelbi_core::platform::hostname() {
                let host = if cfg!(target_os = "macos") && !host.contains('.') { format!("{host}.local") } else { host };
                addresses.push(host);
            }
            addresses.dedup();
        }
        Ok(Reach { machine, user, port, addresses, host_keys, tailscale_ssh: false })
    }

    /// "you@devbox · port 22".
    pub fn summary(&self) -> String {
        format!("{}@{} · port {}", self.user, self.machine, self.port)
    }
}

/// Nothing answers SSH on `port` here.
fn no_server(port: u16, why: &str) -> ReachError {
    tracing::debug!("no SSH server answered on port {port}: {why}");
    if cfg!(target_os = "macos") && port == 22 {
        ReachError {
            message: "Remote Login is off on this Mac, so a phone can't reach it. Turn it on in System Settings ▸ \
                      General ▸ Sharing, then try again."
                .into(),
            link: Some(REMOTE_LOGIN_SETTINGS.into()),
        }
    } else {
        ReachError {
            message: format!(
                "Nothing answers SSH on port {port} here, so a phone can't reach this machine. Start its SSH \
                 server (sshd), then try again."
            ),
            link: None,
        }
    }
}

/// The host keys the SSH server at `host:port` presents.
pub fn keyscan(host: &str, port: u16) -> Result<Vec<PublicKey>, String> {
    let out = shelbi_core::platform::command("ssh-keyscan")
        .args(["-T", &KEYSCAN_TIMEOUT.as_secs().to_string(), "-p", &port.to_string(), host])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run ssh-keyscan: {e}"))?;
    let keys = parse_keyscan(&String::from_utf8_lossy(&out.stdout));
    if keys.is_empty() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(keys)
}

/// `ssh-keyscan`'s lines: `<host> <type> <base64>`, and `#` comments.
fn parse_keyscan(text: &str) -> Vec<PublicKey> {
    let mut keys: Vec<PublicKey> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once(' ').and_then(|(_, key)| PublicKey::parse(key).ok()))
        .collect();
    keys.dedup();
    keys
}

/// Only the best key: Ed25519, else ECDSA, else what there is. The phone
/// asks the server for that kind, and one key keeps the code small enough to
/// scan off a terminal.
fn order(keys: &mut Vec<PublicKey>) {
    let rank = |k: &PublicKey| match k.kind.as_str() {
        "ssh-ed25519" => 0,
        k if k.starts_with("ecdsa-") => 1,
        _ => 2,
    };
    keys.sort_by_key(rank);
    keys.truncate(1);
}

/// The address this machine's default route leaves from. Connecting a UDP
/// socket sends nothing: it only asks the routing table.
fn local_ipv4() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH";

    #[test]
    fn keyscan_output_reads_and_orders_best_first() {
        let rsa = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAAAAQC7";
        let text = format!("# 127.0.0.1:22 SSH-2.0-OpenSSH_9.8\n[127.0.0.1]:2222 {rsa}\n127.0.0.1 {ED}\n");
        let mut keys = parse_keyscan(&text);
        order(&mut keys);
        assert_eq!(keys.iter().map(PublicKey::line).collect::<Vec<_>>(), vec![ED.to_string()]);
        let mut only_rsa = parse_keyscan(&format!("h {rsa}\n"));
        order(&mut only_rsa);
        assert_eq!(only_rsa.len(), 1, "RSA stays when it's all there is");
    }

    #[test]
    fn nothing_answering_says_what_to_turn_on() {
        let err = no_server(22, "connection refused");
        if cfg!(target_os = "macos") {
            assert!(err.message.starts_with("Remote Login is off on this Mac"));
            assert_eq!(err.link.as_deref(), Some(REMOTE_LOGIN_SETTINGS));
        } else {
            assert!(err.message.starts_with("Nothing answers SSH on port 22"));
        }
        assert!(no_server(2222, "").message.contains("port 2222"));
    }
}
