//! SSH: reach a machine, check its host key, sign in, run one command.
//!
//! - **Reaching** tries every address the pairing gave, best first, each a
//!   little after the one before, and takes the first that answers
//!   ([`reach`]).
//! - **The host key** must be one the pairing named ([`Handler`]). Anything
//!   else stops the connection before a signature is made, and the key it
//!   presented is kept to show.
//! - **Signing in** is with the phone's key through the keystore
//!   ([`SignIn::Key`]), with a pairing code's one-time key
//!   ([`SignIn::OneTime`]), or with no key on Tailscale SSH
//!   ([`SignIn::Tailnet`]), where the server's banner may carry an approval
//!   link and the sign-in waits for it.
//! - **Running a command** gives its output as a byte stream, keeps its
//!   stderr and exit status aside, and takes input ([`Exec`]).
//!
//! Everything here is async, on the core's tokio runtime.

use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client;
use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::PublicKeyOrCertificate;
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey};
use russh::{ChannelMsg, Disconnect};
use tokio::io::{AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use crate::hostkey::{self, KnownKey};
use crate::keys::{ForeignSigner, PhoneKeys, SignError};
use crate::state::{Failure, ReachWhy};

/// How long one address has to answer.
pub const REACH_TIMEOUT: Duration = Duration::from_secs(10);
/// How long after one address the next is tried too.
pub const REACH_STAGGER: Duration = Duration::from_millis(300);
/// How long the SSH handshake and a key sign-in may take.
pub const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a Tailscale SSH sign-in may wait for its approval. Tailscale
/// itself waits about 35 minutes.
pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(40 * 60);

/// Where to connect, and the host keys to accept.
#[derive(Debug, Clone)]
pub struct Target {
    pub addresses: Vec<String>,
    pub port: u16,
    pub user: String,
    /// The host keys the machine may present. Empty only for
    /// [`probe_host_key`].
    pub host_keys: Vec<KnownKey>,
}

/// How to sign in.
pub enum SignIn {
    /// With the phone's key, `tag` in the keystore, whose public half is
    /// `public`.
    Key {
        keys: Arc<dyn PhoneKeys>,
        tag: String,
        public: PublicKey,
    },
    /// With a pairing code's one-time key.
    OneTime(Box<PrivateKey>),
    /// With no key: Tailscale SSH signs in by tailnet identity. Each banner
    /// is handed to `on_banner` as it arrives (its approval link comes in
    /// one), always before the sign-in's own answer.
    Tailnet { on_banner: BannerFn },
}

/// The one-time key from a pairing code's seed (unpadded base64url of 32
/// bytes).
pub fn one_time_key(seed: &str) -> Result<PrivateKey, String> {
    let bytes = data_encoding::BASE64URL_NOPAD
        .decode(seed.trim_end_matches('=').as_bytes())
        .map_err(|_| "the code's key doesn't read".to_string())?;
    let seed: [u8; 32] = bytes
        .try_into()
        .map_err(|_| "the code's key is the wrong length".to_string())?;
    PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)), "")
        .map_err(|e| format!("the code's key doesn't make a key: {e}"))
}

/// What is called with each banner the server sends while signing in.
pub type BannerFn = Arc<dyn Fn(String) + Send + Sync>;

/// The SSH client's handler: the host key check and the banner.
pub struct Handler {
    expected: Vec<KnownKey>,
    /// Accept any host key (probing one to show), keeping it in `presented`.
    probe: bool,
    presented: Arc<Mutex<Option<KnownKey>>>,
    banners: Option<BannerFn>,
    last_banner: Arc<Mutex<Option<String>>>,
}

impl client::Handler for Handler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        // A certificate is a host key the pairing can't have named.
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else {
            return Ok(false);
        };
        let known = KnownKey::of(key);
        let ok = self.probe || hostkey::matches(&self.expected, &known);
        *self.presented.lock().unwrap() = Some(known);
        Ok(ok)
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        *self.last_banner.lock().unwrap() = Some(banner.to_string());
        // Called here, in the session's own task, so it always comes before
        // the answer the sign-in is waiting for.
        if let Some(on_banner) = &self.banners {
            on_banner(banner.to_string());
        }
        Ok(())
    }
}

/// A signed-in SSH connection.
pub struct Session {
    pub handle: client::Handle<Handler>,
    /// The address that answered.
    pub address: String,
}

impl Session {
    /// Close the connection.
    pub async fn close(&self) {
        let _ = self
            .handle
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
    }
}

fn config() -> Arc<client::Config> {
    let mut config = client::Config::default();
    // The relay has its own keepalive too; this catches a dead network under
    // it.
    config.keepalive_interval = Some(Duration::from_secs(15));
    config.keepalive_max = 3;
    config.inactivity_timeout = None;
    config.nodelay = true;
    Arc::new(config)
}

/// Reach the first of `addresses` that answers on `port`: each starts
/// [`REACH_STAGGER`] after the one before, and each has [`REACH_TIMEOUT`].
/// When none does, the failure names the first (the best) address.
pub async fn reach(
    addresses: &[String],
    port: u16,
    cancel: &CancellationToken,
) -> Result<(TcpStream, String), Failure> {
    let Some(first) = addresses.first().cloned() else {
        return Err(Failure::Unreachable {
            address: String::new(),
            port,
            why: ReachWhy::Other("no address".into()),
        });
    };
    let mut tries = tokio::task::JoinSet::new();
    for (i, address) in addresses.iter().cloned().enumerate() {
        tries.spawn(async move {
            tokio::time::sleep(REACH_STAGGER * i as u32).await;
            let result = match tokio::time::timeout(
                REACH_TIMEOUT,
                TcpStream::connect((address.as_str(), port)),
            )
            .await
            {
                Ok(Ok(stream)) => Ok(stream),
                Ok(Err(e)) => Err(reach_why(&e)),
                Err(_) => Err(ReachWhy::Timeout {
                    secs: REACH_TIMEOUT.as_secs(),
                }),
            };
            (i, address, result)
        });
    }
    let mut first_why = None;
    loop {
        let next = tokio::select! {
            _ = cancel.cancelled() => return Err(Failure::Cancelled),
            next = tries.join_next() => next,
        };
        let Some(joined) = next else { break };
        let Ok((i, address, result)) = joined else {
            continue;
        };
        match result {
            Ok(stream) => {
                tries.abort_all();
                return Ok((stream, address));
            }
            Err(why) if i == 0 => first_why = Some(why),
            Err(_) => {}
        }
    }
    Err(Failure::Unreachable {
        address: first,
        port,
        why: first_why.unwrap_or(ReachWhy::Timeout {
            secs: REACH_TIMEOUT.as_secs(),
        }),
    })
}

fn reach_why(e: &std::io::Error) -> ReachWhy {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::ConnectionRefused => ReachWhy::Refused,
        ErrorKind::TimedOut => ReachWhy::Timeout {
            secs: REACH_TIMEOUT.as_secs(),
        },
        _ => {
            let text = e.to_string();
            // getaddrinfo's failures have no ErrorKind of their own.
            if text.contains("nodename nor servname")
                || text.contains("failed to lookup")
                || text.contains("Name or service not known")
            {
                ReachWhy::NotFound
            } else {
                ReachWhy::Other(text)
            }
        }
    }
}

/// Reach `target`, check its host key, and sign in.
pub async fn open(
    target: &Target,
    sign_in: SignIn,
    cancel: &CancellationToken,
) -> Result<Session, Failure> {
    open_with(target, sign_in, cancel, &|_| {}).await
}

/// [`open`], calling `reached` with the address that answered before it
/// signs in.
pub async fn open_with(
    target: &Target,
    sign_in: SignIn,
    cancel: &CancellationToken,
    reached: &(dyn Fn(&str) + Send + Sync),
) -> Result<Session, Failure> {
    let (stream, address) = reach(&target.addresses, target.port, cancel).await?;
    reached(&address);
    let presented = Arc::new(Mutex::new(None));
    let last_banner = Arc::new(Mutex::new(None));
    let banners = match &sign_in {
        SignIn::Tailnet { on_banner } => Some(on_banner.clone()),
        _ => None,
    };
    let handler = Handler {
        expected: target.host_keys.clone(),
        probe: false,
        presented: presented.clone(),
        banners,
        last_banner: last_banner.clone(),
    };
    let connect = client::connect_stream(config(), stream, handler);
    let mut handle = tokio::select! {
        _ = cancel.cancelled() => return Err(Failure::Cancelled),
        r = tokio::time::timeout(SIGN_IN_TIMEOUT, connect) => match r {
            Err(_) => return Err(Failure::Ssh(format!("{address} didn't finish the SSH handshake"))),
            Ok(Err(e)) => {
                // Refused in `check_server_key`: the key it presented isn't
                // the pairing's.
                if let Some(key) = presented.lock().unwrap().clone() {
                    if !hostkey::matches(&target.host_keys, &key) {
                        return Err(Failure::HostKey { presented: key, expected: target.host_keys.clone(), address });
                    }
                }
                return Err(Failure::Ssh(e.to_string()));
            }
            Ok(Ok(handle)) => handle,
        },
    };

    let user = target.user.clone();
    let result = match sign_in {
        SignIn::Key { keys, tag, public } => {
            let mut signer = ForeignSigner { keys, tag };
            let auth = handle.authenticate_publickey_with(user, public, None, &mut signer);
            match with_limits(auth, SIGN_IN_TIMEOUT, cancel).await? {
                Ok(r) => r,
                Err(SignError::Key(e)) => return Err(Failure::Key(e)),
                Err(e) => return Err(Failure::Ssh(e.to_string())),
            }
        }
        SignIn::OneTime(key) => {
            let auth = handle
                .authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(*key), None));
            with_limits(auth, SIGN_IN_TIMEOUT, cancel)
                .await?
                .map_err(|e| Failure::Ssh(e.to_string()))?
        }
        SignIn::Tailnet { .. } => {
            let auth = handle.authenticate_none(user);
            with_limits(auth, APPROVAL_TIMEOUT, cancel)
                .await?
                .map_err(|e| Failure::Ssh(e.to_string()))?
        }
    };
    if !result.success() {
        let banner = last_banner.lock().unwrap().clone();
        let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
        return Err(Failure::SignInRefused { banner });
    }
    Ok(Session { handle, address })
}

async fn with_limits<F: std::future::Future>(
    f: F,
    limit: Duration,
    cancel: &CancellationToken,
) -> Result<F::Output, Failure> {
    tokio::select! {
        _ = cancel.cancelled() => Err(Failure::Cancelled),
        r = tokio::time::timeout(limit, f) => r.map_err(|_| Failure::Ssh("signing in took too long".into())),
    }
}

/// Connect to `addresses` on `port` only to read the host key it presents,
/// without signing in: for a Tailscale SSH machine added without a code,
/// whose key the phone shows once to confirm.
pub async fn probe_host_key(
    addresses: &[String],
    port: u16,
    cancel: &CancellationToken,
) -> Result<(KnownKey, String), Failure> {
    let (stream, address) = reach(addresses, port, cancel).await?;
    let presented = Arc::new(Mutex::new(None));
    let handler = Handler {
        expected: Vec::new(),
        probe: true,
        presented: presented.clone(),
        banners: None,
        last_banner: Arc::new(Mutex::new(None)),
    };
    let connect = client::connect_stream(config(), stream, handler);
    let handle = match tokio::time::timeout(SIGN_IN_TIMEOUT, connect).await {
        Ok(Ok(h)) => h,
        Ok(Err(e)) => return Err(Failure::Ssh(e.to_string())),
        Err(_) => {
            return Err(Failure::Ssh(format!(
                "{address} didn't finish the SSH handshake"
            )))
        }
    };
    let _ = handle.disconnect(Disconnect::ByApplication, "", "en").await;
    let key = presented
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| Failure::Ssh("no host key".into()))?;
    Ok((key, address))
}

/// What a command's channel left aside: its stderr (the first 64 KiB) and
/// its exit status.
#[derive(Debug, Default)]
pub struct Leftovers {
    pub stderr: Vec<u8>,
    pub status: Option<u32>,
    /// The channel has closed.
    pub done: bool,
}

/// A command running over one channel.
pub struct Exec {
    /// Its stdout.
    pub output: DuplexStream,
    /// Its stdin.
    pub input: Pin<Box<dyn AsyncWrite + Send>>,
    pub leftovers: Arc<Mutex<Leftovers>>,
    /// Signalled when the channel closes.
    pub closed: Arc<tokio::sync::Notify>,
}

impl Exec {
    /// Wait up to `limit` for the channel to close, then answer its status
    /// and stderr.
    pub async fn ended(&self, limit: Duration) -> (Option<u32>, String) {
        wait_ended(&self.leftovers, &self.closed, limit).await
    }
}

/// [`Exec::ended`] from its parts, once the streams have been handed on.
pub async fn wait_ended(
    leftovers: &Arc<Mutex<Leftovers>>,
    closed: &Arc<tokio::sync::Notify>,
    limit: Duration,
) -> (Option<u32>, String) {
    let wait = async {
        loop {
            let notified = closed.notified();
            if leftovers.lock().unwrap().done {
                return;
            }
            notified.await;
        }
    };
    let _ = tokio::time::timeout(limit, wait).await;
    let left = leftovers.lock().unwrap();
    (
        left.status,
        String::from_utf8_lossy(&left.stderr).into_owned(),
    )
}

const STDERR_KEPT: usize = 64 * 1024;

/// Run `command` over a new channel of `session`.
pub async fn exec(session: &Session, command: &str) -> Result<Exec, Failure> {
    let channel = session
        .handle
        .channel_open_session()
        .await
        .map_err(|e| Failure::Ssh(e.to_string()))?;
    channel
        .exec(true, command)
        .await
        .map_err(|e| Failure::Ssh(e.to_string()))?;
    let (mut read, write) = channel.split();
    let input: Pin<Box<dyn AsyncWrite + Send>> = Box::pin(write.make_writer());
    let (mut pipe, output) = tokio::io::duplex(256 * 1024);
    let leftovers = Arc::new(Mutex::new(Leftovers::default()));
    let closed = Arc::new(tokio::sync::Notify::new());
    {
        let leftovers = leftovers.clone();
        let closed = closed.clone();
        tokio::spawn(async move {
            // Keep the write half alive as long as the channel is read: the
            // channel closes when both halves are gone.
            let _write = write;
            let mut pipe_open = true;
            while let Some(msg) = read.wait().await {
                match msg {
                    ChannelMsg::Data { data } => {
                        if pipe_open && pipe.write_all(&data).await.is_err() {
                            pipe_open = false;
                        }
                    }
                    ChannelMsg::ExtendedData { data, .. } => {
                        let mut left = leftovers.lock().unwrap();
                        let room = STDERR_KEPT.saturating_sub(left.stderr.len());
                        left.stderr.extend_from_slice(&data[..data.len().min(room)]);
                    }
                    ChannelMsg::ExitStatus { exit_status } => {
                        leftovers.lock().unwrap().status = Some(exit_status);
                    }
                    ChannelMsg::Eof => {
                        let _ = pipe.shutdown().await;
                        pipe_open = false;
                    }
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
            let _ = pipe.shutdown().await;
            drop(pipe);
            leftovers.lock().unwrap().done = true;
            closed.notify_waiters();
        });
    }
    Ok(Exec {
        output,
        input,
        leftovers,
        closed,
    })
}
