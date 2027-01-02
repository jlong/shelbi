//! Tailscale SSH, against a stand-in: an SSH server in this process that
//! behaves as Tailscale SSH does (no key, its check mode's banner with an
//! approval link, a sign-in held open until approved, its refusal as a
//! banner) and runs the command it is sent with a plain `PATH`, the way a
//! login shell there might. No real tailnet is used; the live check is listed
//! as not done.
//!
//! One difference: russh's server sends its banner along with its answer to
//! the sign-in, where Tailscale sends it at once and then waits. So the tests
//! check that the banner becomes the approval state before anything after
//! signing in, and, separately, that a held sign-in stays open until
//! cancelled.
//!
//! The approval and refusal tests need no Shelbi. The one that connects all
//! the way runs a real `shelbi relay` (a `shelbi` built from this checkout,
//! or `SHELBI_TEST_BIN`) in its own `SHELBI_ROOT`.

#![cfg(unix)]

mod support;

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::PrivateKey;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, ChannelMsg};
use shelbi_mobile_core::hostkey::KnownKey;
use shelbi_mobile_core::state::ConnectionState;
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const APPROVAL: &str = "# Tailscale SSH requires an additional check.\n# To authenticate, visit: https://login.tailscale.com/a/l1b2c3d4e5\n";
const DENIED: &str = "tailscale: tailnet policy does not permit you to SSH as user \"sam\"\n";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// Hold the sign-in open until the test approves it.
    Hold,
    /// Let it in after a moment, as a person approving in a browser would.
    Approve,
    /// Refuse, saying why in a banner.
    Deny,
}

struct Standin {
    port: u16,
    key: KnownKey,
    commands: Arc<Mutex<Vec<String>>>,
    _home: tempfile::TempDir,
    _rt: tokio::runtime::Runtime,
}

#[derive(Clone)]
struct Server {
    mode: Mode,
    commands: Arc<Mutex<Vec<String>>>,
    home: PathBuf,
    channels: Arc<Mutex<Vec<Channel<Msg>>>>,
}

impl server::Handler for Server {
    type Error = russh::Error;

    async fn authentication_banner(&mut self) -> Result<Option<String>, Self::Error> {
        Ok(Some(match self.mode {
            Mode::Hold | Mode::Approve => APPROVAL.into(),
            Mode::Deny => DENIED.into(),
        }))
    }

    async fn auth_none(&mut self, _user: &str) -> Result<Auth, Self::Error> {
        match self.mode {
            Mode::Hold => std::future::pending().await,
            Mode::Approve => {
                tokio::time::sleep(Duration::from_millis(300)).await;
                Ok(Auth::Accept)
            }
            Mode::Deny => Ok(Auth::reject()),
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.lock().unwrap().push(channel);
        reply.accept().await;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let command = String::from_utf8_lossy(data).into_owned();
        self.commands.lock().unwrap().push(command.clone());
        let channel = {
            let mut chans = self.channels.lock().unwrap();
            let at = chans
                .iter()
                .position(|c| c.id() == id)
                .expect("the channel");
            chans.remove(at)
        };
        session.channel_success(id)?;
        let home = self.home.clone();
        tokio::spawn(async move {
            // A plain PATH, as a login shell there might have: the command
            // has to find shelbi in $HOME/bin by itself.
            let mut child = tokio::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&command)
                .env_clear()
                .env("HOME", &home)
                .env("PATH", "/usr/bin:/bin")
                .env("SHELBI_ROOT", home.join("sh"))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .unwrap();
            let mut stdin = child.stdin.take().unwrap();
            let mut stdout = child.stdout.take().unwrap();
            let mut stderr = child.stderr.take().unwrap();
            let (mut read, write) = channel.split();
            let mut out = write.make_writer();
            let mut err = write.make_writer_ext(Some(1));
            let to_child = tokio::spawn(async move {
                while let Some(msg) = read.wait().await {
                    match msg {
                        ChannelMsg::Data { data } => {
                            if stdin.write_all(&data).await.is_err() {
                                break;
                            }
                        }
                        ChannelMsg::Eof | ChannelMsg::Close => break,
                        _ => {}
                    }
                }
            });
            let out_task = tokio::spawn(async move {
                let mut buf = vec![0u8; 32 * 1024];
                while let Ok(n) = stdout.read(&mut buf).await {
                    if n == 0 || out.write_all(&buf[..n]).await.is_err() {
                        break;
                    }
                    let _ = out.flush().await;
                }
            });
            let mut errbuf = Vec::new();
            let _ = stderr.read_to_end(&mut errbuf).await;
            let _ = err.write_all(&errbuf).await;
            let _ = err.flush().await;
            let status = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(1);
            let _ = out_task.await;
            to_child.abort();
            let _ = write.exit_status(status as u32).await;
            let _ = write.eof().await;
            let _ = write.close().await;
        });
        Ok(())
    }
}

impl Standin {
    fn start(mode: Mode, shelbi: Option<PathBuf>) -> Standin {
        let home = tempfile::Builder::new()
            .prefix("smt")
            .tempdir_in("/tmp")
            .unwrap();
        std::fs::create_dir_all(home.path().join("bin")).unwrap();
        if let Some(bin) = shelbi {
            std::os::unix::fs::symlink(bin, home.path().join("bin/shelbi")).unwrap();
        }
        let host = PrivateKey::new(
            KeypairData::Ed25519(Ed25519Keypair::from_seed(&[9; 32])),
            "",
        )
        .unwrap();
        let key = KnownKey::of(host.public_key());
        let mut config = server::Config::default();
        config.keys = vec![host];
        config.auth_rejection_time = Duration::from_millis(10);
        config.auth_rejection_time_initial = Some(Duration::from_millis(0));
        let config = Arc::new(config);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let listener = rt
            .block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let commands = Arc::new(Mutex::new(Vec::new()));
        let server = Server {
            mode,
            commands: commands.clone(),
            home: home.path().to_path_buf(),
            channels: Arc::new(Mutex::new(Vec::new())),
        };
        rt.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let config = config.clone();
                let server = server.clone();
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, stream, server).await {
                        let _ = running.await;
                    }
                });
            }
        });
        Standin {
            port,
            key,
            commands,
            _home: home,
            _rt: rt,
        }
    }

    fn code(&self) -> String {
        shelbi_mobile_core::code::tailnet_code("127.0.0.1", "sam", self.port, &self.key)
    }
}

/// The approval's banner, as the state the app draws: its message and link.
fn approval_state() -> ConnectionState {
    ConnectionState::WaitingForApproval {
        message: APPROVAL.trim().into(),
        url: Some("https://login.tailscale.com/a/l1b2c3d4e5".into()),
    }
}

#[test]
fn a_waiting_sign_in_stays_open_until_cancelled() {
    let standin = Standin::start(Mode::Hold, None);
    let data = tempfile::tempdir().unwrap();
    let keys = Arc::new(SoftKeys::default());
    let core = core(data.path(), keys.clone());
    let offer = core.read_code(standin.code()).unwrap();
    assert!(offer.tailscale_ssh);
    let id = core.add(offer).unwrap();
    assert_eq!(keys.held(), 0, "no key is made for Tailscale SSH");
    wait_for(&core, &id, 20, "signing in", |m| {
        m.state
            == ConnectionState::Connecting {
                step: shelbi_mobile_core::state::ConnectStep::SigningIn,
            }
    });
    // Still open a moment later: it waits as long as Tailscale does.
    std::thread::sleep(Duration::from_millis(500));
    assert!(core.machine(id.clone()).unwrap().state.is_busy());
    core.cancel(id.clone());
    wait_for(&core, &id, 5, "cancelled", |m| {
        m.state == ConnectionState::Idle
    });
}

#[test]
fn a_tailnet_refusal_reads_as_denied_with_tailscales_words() {
    let standin = Standin::start(Mode::Deny, None);
    let data = tempfile::tempdir().unwrap();
    let core = core(data.path(), Arc::new(SoftKeys::default()));
    let id = core.add(core.read_code(standin.code()).unwrap()).unwrap();
    let m = wait_for(&core, &id, 20, "denied", |m| {
        matches!(m.state, ConnectionState::Denied { .. })
    });
    assert_eq!(
        m.state,
        ConnectionState::Denied {
            message: DENIED.trim().into()
        }
    );
}

#[test]
fn a_machine_without_shelbi_on_its_path_says_so() {
    let standin = Standin::start(Mode::Approve, None);
    let data = tempfile::tempdir().unwrap();
    let (core, recorder) = recording_core(data.path(), Arc::new(SoftKeys::default()));
    let id = core.add(core.read_code(standin.code()).unwrap()).unwrap();
    let m = wait_for(&core, &id, 20, "unavailable", |m| {
        matches!(m.state, ConnectionState::Unavailable { .. })
    });
    let ConnectionState::Unavailable { title, .. } = m.state else {
        unreachable!()
    };
    assert_eq!(title, "Shelbi isn't on 127.0.0.1's path");
    assert!(
        recorder.states.lock().unwrap().contains(&approval_state()),
        "the approval link showed first"
    );
}

#[test]
fn approved_it_connects_through_a_real_relay() {
    let Some(bin) = shelbi_bin() else {
        eprintln!(
            "no shelbi binary: build it at the root (cargo build -p shelbi) or set SHELBI_TEST_BIN"
        );
        return;
    };
    let standin = Standin::start(Mode::Approve, Some(bin));
    let data = tempfile::tempdir().unwrap();
    let (core, recorder) = recording_core(data.path(), Arc::new(SoftKeys::default()));
    let id = core.add(core.read_code(standin.code()).unwrap()).unwrap();
    let m = wait_for(&core, &id, 30, "connected", |m| {
        m.state == ConnectionState::Connected
    });
    assert!(m.summary.is_some());
    assert_eq!(m.reach, "Tailscale SSH");
    // The link showed while signing in, and never after it.
    let states = recorder.states.lock().unwrap().clone();
    let shown = states
        .iter()
        .position(|s| *s == approval_state())
        .expect("the approval link showed");
    let started = states
        .iter()
        .position(|s| {
            *s == ConnectionState::Connecting {
                step: shelbi_mobile_core::state::ConnectStep::StartingShelbi,
            }
        })
        .unwrap();
    assert!(
        shown < started && !states[started..].contains(&approval_state()),
        "{states:?}"
    );
    let commands = standin.commands.lock().unwrap().clone();
    assert!(
        commands.iter().all(|c| c.ends_with("shelbi relay")),
        "{commands:?}"
    );
}

#[test]
fn an_address_that_doesnt_answer_is_asleep() {
    let key = KnownKey {
        kind: "ssh-ed25519".into(),
        fingerprint: "abc".into(),
    };
    let port = free_port(); // nothing listens there
    let data = tempfile::tempdir().unwrap();
    let core = core(data.path(), Arc::new(SoftKeys::default()));
    let code = shelbi_mobile_core::code::tailnet_code("127.0.0.1", "sam", port, &key);
    let id = core.add(core.read_code(code).unwrap()).unwrap();
    let m = wait_for(&core, &id, 20, "asleep", |m| {
        matches!(m.state, ConnectionState::Asleep { .. })
    });
    let ConnectionState::Asleep { detail } = m.state else {
        unreachable!()
    };
    assert!(
        detail.starts_with(&format!(
            "Nothing is taking SSH connections at 127.0.0.1:{port}."
        )),
        "{detail}"
    );
}

/// Not a test: keeps a stand-in running for the app's screenshots, writing
/// its `t=1` link to `$STANDIN_CODE`. Run with
/// `STANDIN_CODE=/tmp/x STANDIN_MODE=deny cargo test --test tailnet_standin -- --ignored serve`.
#[test]
#[ignore]
fn serve() {
    let Ok(out) = std::env::var("STANDIN_CODE") else {
        return;
    };
    let mode = match std::env::var("STANDIN_MODE").as_deref() {
        Ok("deny") => Mode::Deny,
        Ok("approve") => Mode::Approve,
        _ => Mode::Hold,
    };
    let standin = Standin::start(mode, shelbi_bin());
    std::fs::write(&out, standin.code()).unwrap();
    std::thread::sleep(Duration::from_secs(30 * 60));
}
