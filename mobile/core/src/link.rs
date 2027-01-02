//! A live connection to one machine's Shelbi.
//!
//! SSH with the host key the pairing named, then `shelbi relay` over one
//! channel, then the relay's `remote` service ([`RemoteClient`]), which
//! agrees on features with the hub. The app needs [`NEEDS`]; a machine whose
//! Shelbi lacks one of them is too old, whatever its version says.
//!
//! The relay and the remote API client are blocking (`shelbi-client-core`
//! has no runtime): they run over the async SSH channel through
//! `SyncIoBridge`, always from blocking threads, never on the runtime's own.

use std::sync::mpsc::Receiver;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::PublicKey;
use shelbi_client_core::{RelayChannel, RemoteClient, RemoteEvent, RemoteOpenError};
use shelbi_remote_api::{Answer, Call, ClientHello, MachineSummary, ProjectInfo};
use tokio::runtime::Handle;
use tokio_util::io::SyncIoBridge;
use tokio_util::sync::CancellationToken;

use crate::keys::PhoneKeys;
use crate::ssh::{self, SignIn, Target};
use crate::state::{approval_link, ConnectStep, ConnectionState, Failure, NEEDS};
use crate::store::Machine;

/// The command a Tailscale SSH machine runs. A paired key's line in
/// `authorized_keys` runs `shelbi relay --device <phone>` whatever is sent,
/// but Tailscale SSH runs what it is asked, in a shell that may not have
/// Shelbi's folder on its path: so the usual install folders are added.
pub const TAILNET_RELAY: &str =
    "exec env PATH=\"$HOME/bin:$HOME/.local/bin:$HOME/.cargo/bin:/opt/homebrew/bin:/usr/local/bin:$PATH\" shelbi relay";

/// What a paired key sends. sshd runs the key's own command instead.
pub const PAIRED_RELAY: &str = "shelbi relay";

/// The reads a machine's summary is made of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reads {
    pub summary: MachineSummary,
    pub projects: Vec<ProjectInfo>,
}

/// An open connection.
pub struct Link {
    session: ssh::Session,
    pub remote: Arc<RemoteClient>,
    relay: Arc<RelayChannel>,
}

impl Link {
    /// The address that answered.
    pub fn address(&self) -> &str {
        &self.session.address
    }

    /// Close it: the SSH connection first, so the relay's and the client's
    /// own goodbyes fail at once rather than wait on a channel, then those,
    /// on a blocking thread (they write through the runtime).
    pub fn close(self, rt: &Handle) {
        let Link {
            session,
            remote,
            relay,
        } = self;
        rt.spawn(async move {
            session.close().await;
            let _ = tokio::task::spawn_blocking(move || {
                drop(remote);
                drop(relay);
            })
            .await;
        });
    }
}

/// How a connection reports where it has got to.
pub type Progress = Arc<dyn Fn(ConnectionState) + Send + Sync>;

/// Open a link to `machine`: reach it, sign in, start the relay, agree
/// features, and read its summary.
pub async fn open(
    machine: &Machine,
    keys: Arc<dyn PhoneKeys>,
    hello: ClientHello,
    progress: Progress,
    cancel: &CancellationToken,
) -> Result<(Link, Receiver<RemoteEvent>, Reads), Failure> {
    let target = Target {
        addresses: ordered_addresses(machine),
        port: machine.port,
        user: machine.user.clone(),
        host_keys: machine.host_keys.clone(),
    };
    progress(ConnectionState::Connecting {
        step: ConnectStep::Reaching {
            address: target.addresses.first().cloned().unwrap_or_default(),
        },
    });

    let (sign_in, command) = if machine.tailscale_ssh {
        let progress = progress.clone();
        let on_banner: ssh::BannerFn = Arc::new(move |banner: String| {
            let url = approval_link(&banner);
            progress(ConnectionState::WaitingForApproval {
                message: banner.trim().to_string(),
                url,
            });
        });
        (SignIn::Tailnet { on_banner }, TAILNET_RELAY)
    } else {
        let public = PublicKey::from_openssh(&machine.public_key).map_err(|e| {
            Failure::Key(format!(
                "this phone's key for {} doesn't read ({e})",
                machine.name
            ))
        })?;
        (
            SignIn::Key {
                keys,
                tag: machine.key_tag.clone(),
                public,
            },
            PAIRED_RELAY,
        )
    };
    let reached = {
        let progress = progress.clone();
        move |_: &str| {
            progress(ConnectionState::Connecting {
                step: ConnectStep::SigningIn,
            })
        }
    };
    let session = ssh::open_with(&target, sign_in, cancel, &reached).await?;

    progress(ConnectionState::Connecting {
        step: ConnectStep::StartingShelbi,
    });
    let exec = match ssh::exec(&session, command).await {
        Ok(exec) => exec,
        Err(f) => {
            session.close().await;
            return Err(f);
        }
    };
    let rt = Handle::current();
    let ssh::Exec {
        output,
        input,
        leftovers,
        closed,
    } = exec;
    let opened = tokio::task::spawn_blocking(move || {
        let read = SyncIoBridge::new_with_handle(output, rt.clone());
        let write = SyncIoBridge::new_with_handle(input, rt);
        let relay =
            RelayChannel::new(Box::new(read), Box::new(write)).map_err(RemoteOpenError::Relay)?;
        let (client, events) = RemoteClient::open(&relay, None, hello)?;
        Ok::<_, RemoteOpenError>((Arc::new(relay), Arc::new(client), events))
    });
    let opened = tokio::select! {
        _ = cancel.cancelled() => {
            session.close().await;
            return Err(Failure::Cancelled);
        }
        r = opened => r.map_err(|e| Failure::Ssh(e.to_string()))?,
    };
    let (relay, remote, events) = match opened {
        Ok(x) => x,
        Err(e) => {
            // The relay may have ended: say why, from its exit and stderr.
            let (status, stderr) =
                ssh::wait_ended(&leftovers, &closed, Duration::from_secs(2)).await;
            session.close().await;
            return Err(open_failure(e, status, stderr));
        }
    };
    let link = Link {
        session,
        remote: remote.clone(),
        relay,
    };

    let agreement = remote.agreement();
    let missing: Vec<_> = NEEDS.iter().filter_map(|f| agreement.missing(f)).collect();
    if !missing.is_empty() {
        link.close(&Handle::current());
        return Err(Failure::Missing {
            missing,
            notice: agreement.notice.clone(),
        });
    }

    progress(ConnectionState::Connecting {
        step: ConnectStep::Reading,
    });
    let reads = {
        let remote = remote.clone();
        tokio::task::spawn_blocking(move || read_all(&remote))
            .await
            .map_err(|e| Failure::Read(e.to_string()))?
    };
    match reads {
        Ok(reads) => Ok((link, events, reads)),
        Err(f) => {
            link.close(&Handle::current());
            Err(f)
        }
    }
}

/// The addresses to try: the one that last answered first, then the rest in
/// the pairing's order.
pub fn ordered_addresses(machine: &Machine) -> Vec<String> {
    let mut out = Vec::with_capacity(machine.addresses.len());
    if let Some(last) = machine
        .last_address
        .as_ref()
        .filter(|a| machine.addresses.contains(a))
    {
        out.push(last.clone());
    }
    for a in &machine.addresses {
        if !out.contains(a) {
            out.push(a.clone());
        }
    }
    out
}

/// Read the summary: the machine, then its projects. Blocking.
pub fn read_all(remote: &RemoteClient) -> Result<Reads, Failure> {
    let summary = match remote.call(Call::MachineSummary) {
        Ok(Answer::MachineSummary(s)) => s,
        Ok(other) => {
            return Err(Failure::Read(format!(
                "it answered {other:?} to the summary"
            )))
        }
        Err(e) => return Err(Failure::Read(e.explain())),
    };
    let projects = match remote.call(Call::Projects) {
        Ok(Answer::Projects { projects }) => projects,
        Ok(other) => {
            return Err(Failure::Read(format!(
                "it answered {other:?} to the projects"
            )))
        }
        Err(e) => return Err(Failure::Read(e.explain())),
    };
    Ok(Reads { summary, projects })
}

/// Why the remote API didn't open, with the relay's exit and stderr when it
/// ended.
pub fn open_failure(e: RemoteOpenError, status: Option<u32>, stderr: String) -> Failure {
    match e {
        RemoteOpenError::HubTooOld { needs } => Failure::HubTooOld {
            needs: needs.to_string(),
        },
        RemoteOpenError::Refused(refusal) => Failure::NoSharedProtocol {
            update: refusal.update,
            message: refusal.message,
        },
        // A relay that ended explains itself better than the channel can.
        _ if status.is_some() || !stderr.trim().is_empty() => {
            Failure::RelayEnded { status, stderr }
        }
        other => Failure::Ssh(other.explain("the machine")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{state_for, About};
    use shelbi_remote_api::{
        encode, features, take_frame, HubFeature, HubMessage, Welcome, PROTOCOLS,
    };
    use std::io::{Read, Write};

    #[test]
    fn the_address_that_answered_last_goes_first() {
        let mut m = crate::store::tests::machine("studio");
        m.addresses = vec!["a".into(), "b".into(), "c".into()];
        assert_eq!(ordered_addresses(&m), ["a", "b", "c"]);
        m.last_address = Some("c".into());
        assert_eq!(ordered_addresses(&m), ["c", "a", "b"]);
        m.last_address = Some("gone".into());
        assert_eq!(ordered_addresses(&m), ["a", "b", "c"]);
    }

    /// A hub that welcomes with `features` over a pipe, then hangs up after
    /// the hello.
    fn fake_hub(features: Vec<HubFeature>) -> (Box<dyn Read + Send>, Box<dyn Write + Send>) {
        let (client_read, mut hub_write) = std::io::pipe().unwrap();
        let (mut hub_read, client_write) = std::io::pipe().unwrap();
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                if let Ok(Some(_)) = take_frame(&mut buf) {
                    break;
                }
                let n = hub_read.read(&mut chunk).unwrap();
                if n == 0 {
                    return;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
            let welcome = Welcome {
                protocol: PROTOCOLS[0],
                shelbi_version: "0.19.4".into(),
                machine: "buildbox".into(),
                features,
                project: None,
                notice: None,
            };
            hub_write
                .write_all(&encode(&HubMessage::Welcome(welcome)).unwrap())
                .unwrap();
            std::thread::sleep(Duration::from_millis(200));
        });
        (Box::new(client_read), Box::new(client_write))
    }

    #[test]
    fn a_hub_without_a_needed_feature_is_too_old_by_features_alone() {
        // A newer version number than the app knows, but no projects list.
        let (read, write) = fake_hub(vec![HubFeature::available(features::MACHINE_SUMMARY)]);
        let hello = ClientHello::new("test", "0.1.0", crate::state::USES);
        let (client, _events) = RemoteClient::connect(read, write, hello).unwrap();
        let agreement = client.agreement();
        let missing: Vec<_> = NEEDS.iter().filter_map(|f| agreement.missing(f)).collect();
        let state = state_for(
            &Failure::Missing {
                missing,
                notice: None,
            },
            &About {
                name: "buildbox",
                tailscale_ssh: false,
                mac: false,
            },
        );
        assert_eq!(
            state,
            ConnectionState::TooOld {
                needs: shelbi_remote_api::FIRST_SHELBI_VERSION.into(),
                runs: Some("0.19.4".into()),
                missing: vec![features::PROJECTS_LIST.into()],
            }
        );
    }

    #[test]
    fn an_old_relay_and_a_relay_that_ended_read_as_such() {
        assert_eq!(
            open_failure(
                RemoteOpenError::HubTooOld { needs: "0.19.0" },
                None,
                String::new()
            ),
            Failure::HubTooOld {
                needs: "0.19.0".into()
            }
        );
        assert_eq!(
            open_failure(
                RemoteOpenError::Closed,
                Some(127),
                "sh: shelbi: not found\n".into()
            ),
            Failure::RelayEnded {
                status: Some(127),
                stderr: "sh: shelbi: not found\n".into()
            }
        );
        assert!(matches!(
            open_failure(RemoteOpenError::NoAnswer, None, String::new()),
            Failure::Ssh(_)
        ));
    }
}
