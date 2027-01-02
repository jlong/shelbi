//! What a machine's connection is doing, and how each way it can fail reads.
//!
//! A connection goes Connecting (reaching, signing in, starting Shelbi,
//! reading) and ends Connected or in one of the states the designs draw:
//!
//! - **Asleep**: nothing answered. The app adds when it last did.
//! - **Too old**: the machine's Shelbi lacks a feature the app can't do
//!   without. Never decided by version numbers: by the features both sides
//!   list ([`NEEDS`]).
//! - **Removed**: the phone's key no longer signs in there, because someone
//!   removed the phone on the machine.
//! - **Wrong host key**: the machine presented a host key other than the one
//!   the pairing named. Nothing was signed.
//! - **Waiting for approval**: Tailscale SSH asked for a check in a browser.
//! - **Denied**: Tailscale SSH's rules refused the sign-in.
//! - **Unavailable**: anything else, with a title and a sentence.
//!
//! [`Failure`] is what went wrong, as the connection saw it; [`state_for`]
//! turns it into the state to show. Both are pure, so every case is tested
//! here.

use shelbi_remote_api::{features, Missing, MissingFeature, Update};

use crate::hostkey::KnownKey;
use crate::reach;

/// The features this app uses. The hub is told these in the hello.
pub const USES: &[&str] = &[
    features::MACHINE_SUMMARY,
    features::PROJECTS_LIST,
    features::CHANGES_NOTIFY,
];

/// The features the app can't do without. A machine whose Shelbi doesn't
/// have one of them is too old.
pub const NEEDS: &[&str] = &[features::MACHINE_SUMMARY, features::PROJECTS_LIST];

/// A connection's state, as the app draws it.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConnectionState {
    /// Not connected, and not trying: the app was away, or it hasn't tried
    /// yet. The last summary shows, dimmed.
    Idle,
    /// On the way.
    Connecting { step: ConnectStep },
    /// Tailscale SSH asked for approval in a browser. `message` is what it
    /// said; `url` the link in it, when there is one. The sign-in stays open
    /// until it is approved or cancelled.
    WaitingForApproval {
        message: String,
        url: Option<String>,
    },
    /// Connected, and the summary is current.
    Connected,
    /// Nothing answered. `detail` says where and how.
    Asleep { detail: String },
    /// The machine's Shelbi lacks a feature the app needs. `needs` is the
    /// version that first has the remote API, `runs` what it runs when it
    /// said, `missing` the features.
    TooOld {
        needs: String,
        runs: Option<String>,
        missing: Vec<String>,
    },
    /// The phone's key no longer signs in there.
    Removed { detail: String },
    /// The machine presented another host key than the pairing named.
    WrongHostKey {
        presented: String,
        expected: String,
        address: String,
    },
    /// Tailscale SSH's rules refused the sign-in.
    Denied { message: String },
    /// Anything else.
    Unavailable { title: String, message: String },
}

impl ConnectionState {
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            ConnectionState::Connecting { .. } | ConnectionState::WaitingForApproval { .. }
        )
    }
}

/// Where a connection has got to.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum ConnectStep {
    /// Reaching the machine (the first address tried).
    Reaching { address: String },
    /// Checking the host key and signing in with this phone's key (or the
    /// tailnet identity).
    SigningIn,
    /// Starting `shelbi relay` and agreeing features.
    StartingShelbi,
    /// Reading the summary.
    Reading,
}

/// Why an address didn't answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReachWhy {
    /// No answer within the time given.
    Timeout { secs: u64 },
    /// It answered, but nothing listens for SSH on that port.
    Refused,
    /// The name didn't resolve.
    NotFound,
    /// Anything else (no route, the network is down).
    Other(String),
}

/// What went wrong, as the connection saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// No address answered. `address` is the first (the best) and `why` is
    /// why it didn't.
    Unreachable {
        address: String,
        port: u16,
        why: ReachWhy,
    },
    /// The machine presented a key the pairing didn't name.
    HostKey {
        presented: KnownKey,
        expected: Vec<KnownKey>,
        address: String,
    },
    /// The key (or the tailnet identity) was refused. `banner` is what the
    /// server said while refusing, if anything.
    SignInRefused { banner: Option<String> },
    /// Cancelled by the app (it left, or the user cancelled).
    Cancelled,
    /// The phone's keystore couldn't sign.
    Key(String),
    /// SSH failed some other way.
    Ssh(String),
    /// `shelbi relay` ended before the remote API opened: its exit status and
    /// what it wrote to stderr.
    RelayEnded { status: Option<u32>, stderr: String },
    /// The machine's Shelbi has no remote API at all.
    HubTooOld { needs: String },
    /// The two sides share no remote API protocol.
    NoSharedProtocol { update: Update, message: String },
    /// A feature the app needs isn't offered.
    Missing {
        missing: Vec<MissingFeature>,
        notice: Option<String>,
    },
    /// A read failed.
    Read(String),
}

/// The update commands to offer for a machine whose Shelbi is too old.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UpdateCommand {
    /// Where it applies ("On a Mac").
    pub label: String,
    pub command: String,
}

/// How to update Shelbi, one command per way it is installed.
#[uniffi::export]
pub fn update_commands() -> Vec<UpdateCommand> {
    vec![
        UpdateCommand {
            label: "With Homebrew (a Mac)".into(),
            command: "brew upgrade shelbi".into(),
        },
        UpdateCommand {
            label: "With APT (Ubuntu)".into(),
            command: "sudo apt update && sudo apt install --only-upgrade shelbi".into(),
        },
    ]
}

/// What the machine is, for the words: its name, the first address, whether
/// it is on Tailscale SSH, and whether it looks like a Mac.
pub struct About<'a> {
    pub name: &'a str,
    pub tailscale_ssh: bool,
    pub mac: bool,
}

/// The state to show for `failure` on the machine `about`.
pub fn state_for(failure: &Failure, about: &About<'_>) -> ConnectionState {
    let name = about.name;
    match failure {
        Failure::Unreachable { address, port, why } => {
            let mut detail = match why {
                ReachWhy::Timeout { secs } => {
                    format!("It didn't answer at {address}:{port} within {secs} seconds.")
                }
                ReachWhy::Refused => format!("Nothing is taking SSH connections at {address}:{port}."),
                ReachWhy::NotFound => format!("This phone couldn't find {address}."),
                ReachWhy::Other(e) => format!("It couldn't be reached at {address}:{port} ({e})."),
            };
            if reach::is_tailscale(address) || about.tailscale_ssh {
                detail.push_str(" Is Tailscale on for this phone?");
            } else if reach::is_local(address) {
                detail.push_str(" This phone has to be on the same network.");
            }
            ConnectionState::Asleep { detail }
        }
        Failure::HostKey { presented, expected, address } => ConnectionState::WrongHostKey {
            presented: presented.openssh(),
            expected: expected.first().map(KnownKey::openssh).unwrap_or_default(),
            address: address.clone(),
        },
        Failure::SignInRefused { banner } if about.tailscale_ssh => ConnectionState::Denied {
            message: banner
                .as_deref()
                .map(|b| b.trim().to_string())
                .filter(|b| !b.is_empty())
                .unwrap_or_else(|| format!("Tailscale SSH on {name} didn't let this phone sign in.")),
        },
        Failure::SignInRefused { .. } => ConnectionState::Removed {
            detail: format!("Someone removed it in Settings ▸ Phones on {name}, so its key no longer signs in."),
        },
        Failure::RelayEnded { stderr, .. } if stderr.contains("isn't paired with") || stderr.contains("was removed") => {
            ConnectionState::Removed {
                detail: format!("Someone removed it in Settings ▸ Phones on {name}, so Shelbi there turns it away."),
            }
        }
        Failure::RelayEnded { status, stderr } => {
            let not_found = *status == Some(127) || stderr.contains("not found") || stderr.contains("No such file");
            if not_found {
                ConnectionState::Unavailable {
                    title: format!("Shelbi isn't on {name}'s path"),
                    message: format!(
                        "{name} answered, but running shelbi there didn't find it. Install Shelbi on {name}, or \
                         make sure your shell finds it when you sign in with ssh."
                    ),
                }
            } else {
                let said = last_line(stderr);
                ConnectionState::Unavailable {
                    title: format!("Shelbi on {name} stopped"),
                    message: if said.is_empty() {
                        format!("shelbi relay ended on {name} before it answered.")
                    } else {
                        format!("shelbi relay ended on {name}: {said}")
                    },
                }
            }
        }
        Failure::HubTooOld { needs } => {
            ConnectionState::TooOld { needs: needs.clone(), runs: None, missing: Vec::new() }
        }
        Failure::NoSharedProtocol { update: Update::Client, message } => ConnectionState::Unavailable {
            title: "Update Shelbi Remote".into(),
            message: message.clone(),
        },
        Failure::NoSharedProtocol { message, .. } => ConnectionState::TooOld {
            needs: shelbi_remote_api::FIRST_SHELBI_VERSION.into(),
            runs: None,
            missing: vec![message.clone()],
        },
        Failure::Missing { missing, notice } => {
            let unsupported: Vec<&MissingFeature> =
                missing.iter().filter(|m| m.reason == Missing::Unsupported).collect();
            if !unsupported.is_empty() {
                let runs = unsupported.iter().map(|m| m.shelbi_version.clone()).find(|v| !v.is_empty());
                return ConnectionState::TooOld {
                    needs: shelbi_remote_api::FIRST_SHELBI_VERSION.into(),
                    runs,
                    missing: unsupported.iter().map(|m| m.feature.clone()).collect(),
                };
            }
            let first = &missing[0];
            let mut message = first.explain();
            if let Some(notice) = notice.as_deref().filter(|n| !n.is_empty()) {
                message = format!("{message} {notice}");
            }
            ConnectionState::Unavailable { title: format!("Shelbi on {name} isn't letting this phone in"), message }
        }
        Failure::Cancelled => ConnectionState::Idle,
        Failure::Key(e) => ConnectionState::Unavailable {
            title: "This phone's key didn't sign".into(),
            message: format!("{e}. Try again, or remove {name} and pair it again."),
        },
        Failure::Ssh(e) => ConnectionState::Unavailable {
            title: format!("Couldn't sign in to {name}"),
            message: format!("SSH failed: {e}."),
        },
        Failure::Read(e) => ConnectionState::Unavailable {
            title: format!("{name} answered, but its summary didn't read"),
            message: e.clone(),
        },
    }
}

/// The first `https://` link in a banner: Tailscale's approval link.
pub fn approval_link(message: &str) -> Option<String> {
    let start = message.find("https://")?;
    let link: String = message[start..]
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | '<' | '>' | ')'))
        .collect();
    let link = link.trim_end_matches(['.', ',', ';']).to_string();
    (link.len() > "https://".len()).then_some(link)
}

fn last_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn about(ts: bool) -> About<'static> {
        About {
            name: "devbox",
            tailscale_ssh: ts,
            mac: false,
        }
    }

    fn missing(feature: &str, reason: Missing) -> MissingFeature {
        MissingFeature {
            feature: feature.into(),
            reason,
            machine: "devbox".into(),
            shelbi_version: "0.18.0".into(),
        }
    }

    #[test]
    fn nothing_answering_is_asleep_and_says_where() {
        let f = Failure::Unreachable {
            address: "devbox.tail4e2a.ts.net".into(),
            port: 22,
            why: ReachWhy::Timeout { secs: 10 },
        };
        assert_eq!(
            state_for(&f, &about(false)),
            ConnectionState::Asleep {
                detail: "It didn't answer at devbox.tail4e2a.ts.net:22 within 10 seconds. Is Tailscale on for this phone?"
                    .into()
            }
        );
        let f = Failure::Unreachable {
            address: "192.168.1.20".into(),
            port: 22,
            why: ReachWhy::Refused,
        };
        let ConnectionState::Asleep { detail } = state_for(&f, &about(false)) else {
            panic!()
        };
        assert!(
            detail.contains("Nothing is taking SSH") && detail.contains("same network"),
            "{detail}"
        );
    }

    #[test]
    fn a_refused_key_is_removed_but_a_refused_tailnet_identity_is_denied() {
        let f = Failure::SignInRefused { banner: None };
        assert!(matches!(
            state_for(&f, &about(false)),
            ConnectionState::Removed { .. }
        ));
        let f = Failure::SignInRefused {
            banner: Some(
                "tailscale: tailnet policy does not permit you to SSH as user \"sam\"\n".into(),
            ),
        };
        assert_eq!(
            state_for(&f, &about(true)),
            ConnectionState::Denied {
                message: "tailscale: tailnet policy does not permit you to SSH as user \"sam\""
                    .into()
            }
        );
        // The relay's own refusal of a removed phone reads the same.
        let f = Failure::RelayEnded {
            status: Some(1),
            stderr:
                "Error: This phone isn't paired with devbox any more. Pair it again to connect."
                    .into(),
        };
        assert!(matches!(
            state_for(&f, &about(false)),
            ConnectionState::Removed { .. }
        ));
    }

    #[test]
    fn too_old_is_a_missing_feature_never_a_version() {
        // No remote API at all.
        let f = Failure::HubTooOld {
            needs: "0.19.0".into(),
        };
        assert_eq!(
            state_for(&f, &about(false)),
            ConnectionState::TooOld {
                needs: "0.19.0".into(),
                runs: None,
                missing: vec![]
            }
        );
        // A hub that has the API but not a feature the app needs.
        let f = Failure::Missing {
            missing: vec![missing(features::PROJECTS_LIST, Missing::Unsupported)],
            notice: None,
        };
        assert_eq!(
            state_for(&f, &about(false)),
            ConnectionState::TooOld {
                needs: shelbi_remote_api::FIRST_SHELBI_VERSION.into(),
                runs: Some("0.18.0".into()),
                missing: vec![features::PROJECTS_LIST.into()],
            }
        );
        // Turned off there is not "too old": updating wouldn't help.
        let f = Failure::Missing {
            missing: vec![missing(features::MACHINE_SUMMARY, Missing::TurnedOff)],
            notice: None,
        };
        let ConnectionState::Unavailable { message, .. } = state_for(&f, &about(false)) else {
            panic!()
        };
        assert_eq!(message, "This is turned off in Shelbi on devbox.");
        // The client being the old side asks to update the app.
        let f = Failure::NoSharedProtocol {
            update: Update::Client,
            message: "Update Shelbi Remote.".into(),
        };
        assert!(
            matches!(state_for(&f, &about(false)), ConnectionState::Unavailable { title, .. } if title == "Update Shelbi Remote")
        );
    }

    #[test]
    fn a_relay_that_isnt_found_says_so() {
        let f = Failure::RelayEnded {
            status: Some(127),
            stderr: "zsh:1: command not found: shelbi\n".into(),
        };
        let ConnectionState::Unavailable { title, .. } = state_for(&f, &about(true)) else {
            panic!()
        };
        assert_eq!(title, "Shelbi isn't on devbox's path");
        let f = Failure::RelayEnded {
            status: Some(1),
            stderr: "warming up\nError: the disk is full\n".into(),
        };
        let ConnectionState::Unavailable { message, .. } = state_for(&f, &about(false)) else {
            panic!()
        };
        assert_eq!(
            message,
            "shelbi relay ended on devbox: Error: the disk is full"
        );
    }

    #[test]
    fn the_approval_link_is_found_in_the_banner() {
        let banner = "# Tailscale SSH requires an additional check.\n# To authenticate, visit: https://login.tailscale.com/a/l1b2c3d4e5.\n";
        assert_eq!(
            approval_link(banner).as_deref(),
            Some("https://login.tailscale.com/a/l1b2c3d4e5")
        );
        assert_eq!(approval_link("no link here"), None);
        assert_eq!(approval_link("see https://"), None);
    }
}
