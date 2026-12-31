//! Remote session spawn and transport for the session backend (Phase 5,
//! `rt-remote-spawn`).
//!
//! On the session backend a *remote* workspace is the same `shelbi __session`
//! process a local one is — it just lives on another machine, started over SSH
//! and detached so it outlives the connection, and reached through one **relay
//! per machine** ([`shelbi_client::RelayChannel`], wired by `rt-relay`). This
//! module is the hub side of that: it spawns remote sessions, manages the
//! per-machine relay, and exposes the session operations the
//! [`SessionProcessBackend`](crate::session_process_backend) performs against a
//! remote target (probe, send, snapshot, title, kill, resize, enumerate).
//!
//! ## The SSH seam
//!
//! Every SSH interaction goes through the [`RemoteSsh`] seam so the whole remote
//! path is unit- and integration-testable without a real remote: the production
//! [`SshSeam`] shells out through [`shelbi_ssh`] (inheriting the reverse
//! `hub.sock` forward and the `SHELBI_HUB_ADDR` env prefix every Shelbi `ssh`
//! carries, so worker events still reach the hub unchanged), while a test
//! installs a fake seam via [`set_test_seam`] that spawns sessions locally and
//! bridges an in-process relay.
//!
//! ## Three states, never "dead" on a blip
//!
//! A remote session is dead, alive, or **unreachable**. A relay that cannot be
//! reached ([`shelbi_client::ClientError::RelayUnreachable`], or an SSH child
//! that will not start) yields [`Liveness::Unreachable`] — never
//! [`Liveness::Dead`] — so supervision does not redispatch a workspace whose
//! machine we merely failed to reach. The relay's last line of stderr is the
//! reason it carries ([`ConnectionFailure`]).
//!
//! ## A machine Tailscale says is offline
//!
//! Is **unreachable** at once, with "devbox is offline · last seen 2h ago" as
//! the reason: no relay is started, so nobody waits out an SSH timeout
//! ([`offline`]). A relay that is up is used whatever Tailscale says, and each
//! answer over one is noted for every other process on this computer, since
//! relays are cached per process. Nothing here tries an offline machine
//! anyway: whoever must (the daemon, every five minutes, or a person asking)
//! runs [`try_host`], and an answer there opens the way here.
//!
//! ## Reconnect after an SSH drop
//!
//! The relay is cached per machine. When it dies mid-task the cached channel
//! flips unreachable; the next operation drops it and starts a fresh relay, and
//! the client reconnects to the still-running session by sequence number
//! (handled inside the session/relay stack — the agent keeps running throughout).

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use shelbi_client::{ClientError, Connection, RelayChannel};
use shelbi_core::{Error, Host, Result};
use shelbi_proto::capability;
use shelbi_session::SpawnSpec;
use shelbi_ssh::failure::{classify_failure, without_chatter, ConnectionFailure, StderrTail};
use shelbi_state::tailnet::{self, ssh, MachineState};

use crate::session_backend::{Liveness, SlotInfo};

/// Wall-clock bound for the remote `session new` launch. The remote launcher
/// detaches and returns at once (its child's stdio is redirected), so this is a
/// generous upper bound that only fires on a wedged connection.
const LAUNCH_DEADLINE: Duration = Duration::from_secs(60);

/// How long [`try_host`] may take.
const TRY_DEADLINE: Duration = Duration::from_secs(10);

/// How long a relay whose channel just went down has to exit, for its exit
/// code. `ssh` closes the channel as it exits, so this only runs out on one
/// that is still running (the far side went quiet).
const EXIT_WAIT: Duration = Duration::from_millis(500);

/// How long to wait, once it exited, for the end of its stderr. What it printed
/// itself is there without waiting ([`StderrTail::text`]).
const LAST_WORDS_WAIT: Duration = Duration::from_millis(200);

// ===========================================================================
// The SSH seam
// ===========================================================================

/// A relay channel plus whatever keeps its transport alive (the SSH child for
/// the production seam, a server thread for a test seam). Dropping it tears the
/// relay down.
pub struct RelayHandle {
    channel: RelayChannel,
    /// The child the channel runs over, for saying why it ended.
    process: Option<RelayProcess>,
    _guard: Box<dyn std::any::Any + Send + Sync>,
}

impl RelayHandle {
    /// Bundle a channel with the guard that owns its transport's lifetime.
    pub fn new(channel: RelayChannel, guard: Box<dyn std::any::Any + Send + Sync>) -> Self {
        Self {
            channel,
            process: None,
            _guard: guard,
        }
    }

    /// Start `cmd`, a command whose stdio speaks the relay protocol, and open
    /// the channel over it. The production seam passes its `ssh`; tests pass a
    /// local stand-in.
    pub fn spawn(cmd: Command) -> std::result::Result<Self, ConnectionFailure> {
        Self::start(cmd, false)
    }

    /// [`spawn`](Self::spawn), for an `ssh` whose stderr may have more in it
    /// than why it failed (`at_info`, [`shelbi_ssh::build_command_at_info`]).
    fn start(mut cmd: Command, at_info: bool) -> std::result::Result<Self, ConnectionFailure> {
        let child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                let program = cmd.get_program().to_string_lossy();
                Error::Other(format!("couldn't run {program}: {e}"))
            })?;
        Self::greet(child, at_info)
    }

    /// Open the channel over `child`, which may have exited already.
    fn greet(mut child: Child, at_info: bool) -> std::result::Result<Self, ConnectionFailure> {
        let stdout = child.stdout.take().expect("relay stdout piped");
        let stdin = child.stdin.take().expect("relay stdin piped");
        let stderr = StderrTail::follow(child.stderr.take().expect("relay stderr piped"));
        let process = RelayProcess {
            child: Mutex::new(child),
            stderr,
            at_info,
        };
        match RelayChannel::new(Box::new(stdout), Box::new(stdin)) {
            Ok(channel) => Ok(Self {
                channel,
                process: Some(process),
                _guard: Box::new(()),
            }),
            // It exited before it could be greeted.
            Err(_) => Err(process.failure(false)),
        }
    }

    /// The relay channel for issuing requests.
    pub fn channel(&self) -> &RelayChannel {
        &self.channel
    }

    fn reachable(&self) -> bool {
        self.channel.is_reachable()
    }

    /// Whether the far `shelbi relay` ever said hello: whether SSH ever got it
    /// there.
    fn greeted(&self) -> bool {
        self.channel.peer_version(Duration::ZERO).is_ok()
    }

    /// Why the channel went down. Blocks briefly ([`EXIT_WAIT`]) for the
    /// relay to finish exiting.
    fn failure(&self) -> ConnectionFailure {
        match &self.process {
            Some(process) => process.failure(self.channel.peer_version(Duration::ZERO).is_ok()),
            None => ConnectionFailure::silent(),
        }
    }

    /// Whether `e`, from an operation on this relay, says the relay itself is
    /// down ([`shelbi_client::link_lost`]).
    fn lost(&self, e: &ClientError) -> bool {
        shelbi_client::link_lost(e, self.reachable().then(|| self.channel.silent_for()))
    }

    /// `e` from an operation on this relay, with the relay's reason when the
    /// relay itself is what failed.
    fn op_error(&self, e: ClientError) -> OpError {
        if self.lost(&e) {
            OpError::Unreachable(self.failure())
        } else {
            OpError::Client(e)
        }
    }
}

/// Everything the remote session backend does over SSH, behind one seam.
///
/// `launch` starts a detached session on the remote; `open_relay` starts one
/// `shelbi relay` channel bridging every session on the machine. Both take the
/// resolved remote `shelbi` binary path (`bin`).
pub trait RemoteSsh: Send + Sync {
    /// Start a detached remote session running `spec` (via `shelbi session new`
    /// on the remote, which detaches and returns at once). An `Err` means the
    /// launch could not be performed (the host is unreachable or the launcher
    /// reported a failure).
    fn launch(&self, host: &Host, bin: &str, spec: &SpawnSpec) -> Result<()>;

    /// Open a relay channel to every session on `host`, started as
    /// `ssh <host> <bin> relay`.
    fn open_relay(&self, host: &Host, bin: &str) -> std::result::Result<RelayHandle, ConnectionFailure>;

    /// Sign in to `host` for a connection the user started ([`attach`]),
    /// asking for a password in a dialog when ssh needs one, so the relay
    /// (and the hub's polling after it) rides a connection that is already
    /// in. Only [`attach`] calls it: background work never asks. A seam with
    /// nothing to sign in to (the tests') has nothing to do.
    fn sign_in(&self, _host: &Host) -> std::result::Result<(), RemoteAttachError> {
        Ok(())
    }

    /// Run one command that does nothing on `host` ([`try_host`]). A seam with
    /// no machine to lose answers.
    fn answers(&self, _host: &Host) -> std::result::Result<(), ConnectionFailure> {
        Ok(())
    }

    /// Have the shared connection to `host` open where a sign-in there may wait
    /// for someone ([`shelbi_ssh::not_ready`]). `Err` is why it isn't.
    fn ready(&self, _host: &Host) -> std::result::Result<(), ConnectionFailure> {
        Ok(())
    }
}

/// Production [`RemoteSsh`] over the host's `ssh`, via [`shelbi_ssh`].
pub struct SshSeam;

/// `ssh <host> <bin> relay`, and whether it runs at `LogLevel=INFO`.
fn relay_command(host: &Host, bin: &str) -> (Command, bool) {
    let argv = [bin, "relay"];
    if shelbi_ssh::hears_tailscale(host) {
        (shelbi_ssh::build_command_at_info(host, argv), true)
    } else {
        (shelbi_ssh::build_command(host, argv), false)
    }
}

impl RemoteSsh for SshSeam {
    fn launch(&self, host: &Host, bin: &str, spec: &SpawnSpec) -> Result<()> {
        let argv = remote_session_new_argv(bin, spec);
        // `run_with_deadline` goes through `shelbi_ssh`, so the reverse
        // `hub.sock` forward and the `SHELBI_HUB_ADDR` env prefix ride along as
        // for any Shelbi ssh. The remote launcher detaches and returns promptly.
        let out = shelbi_ssh::run_with_deadline(host, &argv, LAUNCH_DEADLINE).map_err(|e| {
            Error::Other(format!(
                "ssh launch of remote session `{}` on `{}` failed: {e}",
                spec.name,
                host_label(host)
            ))
        })?;
        if !out.status.success() {
            return Err(Error::Other(format!(
                "remote session launch for `{}` on `{}` exited {}: {}",
                spec.name,
                host_label(host),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }

    fn open_relay(&self, host: &Host, bin: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
        self.ready(host)?;
        let (cmd, at_info) = relay_command(host, bin);
        RelayHandle::start(cmd, at_info)
    }

    fn sign_in(&self, host: &Host) -> std::result::Result<(), RemoteAttachError> {
        sign_in_over_ssh(host)
    }

    fn answers(&self, host: &Host) -> std::result::Result<(), ConnectionFailure> {
        let out = shelbi_ssh::run_with_deadline(host, ["true"], TRY_DEADLINE)
            .map_err(ConnectionFailure::from)?;
        let code = out.status.code();
        match code {
            // The far side's own exit code: it ran.
            Some(code) if code != 255 => Ok(()),
            _ => Err(classify_failure(code, &String::from_utf8_lossy(&out.stderr))),
        }
    }

    fn ready(&self, host: &Host) -> std::result::Result<(), ConnectionFailure> {
        match shelbi_ssh::not_ready(host, TRY_DEADLINE) {
            Ok(None) => Ok(()),
            Ok(Some(out)) => Err(classify_failure(out.status.code(), &String::from_utf8_lossy(&out.stderr))),
            Err(e) => Err(e.into()),
        }
    }
}

/// [`shelbi_ssh::sign_in`] for a user's attach: through the dialog where one
/// can be shown, else in batch mode, which only finds out why a sign-in
/// fails. A refusal is [`RemoteAttachError::Failed`], so the client shows it
/// and stops rather than reconnecting into the same refusal (and, with a
/// dialog, asking again and again after a Cancel).
fn sign_in_over_ssh(host: &Host) -> std::result::Result<(), RemoteAttachError> {
    let askpass = shelbi_ssh::askpass::Askpass::available();
    let label = host_label(host);
    shelbi_ssh::sign_in(host, askpass.as_ref(), shelbi_ssh::SIGN_IN_DEADLINE).map_err(|e| match e {
        shelbi_ssh::SignInError::Auth(reason) => RemoteAttachError::Failed(
            shelbi_ssh::askpass::auth_failed_message(&label, &reason, askpass.is_some()),
        ),
        shelbi_ssh::SignInError::NeedsApproval(link) => {
            RemoteAttachError::Failed(format!("{}: {link}", ssh::needs_approval(&label)))
        }
        shelbi_ssh::SignInError::HostKey(_) if ssh::in_force(&label).is_tailscale() => {
            RemoteAttachError::Failed(ssh::wrong_tailnet_key(&label))
        }
        shelbi_ssh::SignInError::HostKey(_) => RemoteAttachError::Failed(format!(
            "{label}'s host key isn't trusted. Run `ssh {label}` in a terminal once to check and accept it."
        )),
        shelbi_ssh::SignInError::Unreachable(reason) => {
            RemoteAttachError::Unreachable(format!("`{label}` is unreachable: {reason}"))
        }
    })
}

/// The `ssh … relay` child behind a channel, and the end of its stderr. Kept
/// for the channel's lifetime and reaped on drop, so a torn-down relay never
/// leaves an ssh zombie.
struct RelayProcess {
    child: Mutex<Child>,
    stderr: StderrTail,
    /// It runs at `LogLevel=INFO`.
    at_info: bool,
}

impl RelayProcess {
    /// Why the relay ended, from its exit code and what it said last.
    /// `greeted` is whether it ever spoke the relay protocol.
    fn failure(&self, greeted: bool) -> ConnectionFailure {
        let status = self.wait_exit(EXIT_WAIT);
        if status.is_none() && greeted {
            // It was working and is still running: the far side went quiet.
            // Whatever it printed earlier isn't why.
            return ConnectionFailure::silent();
        }
        if status.is_some() {
            self.stderr.wait_end(LAST_WORDS_WAIT);
        }
        let mut said = self.stderr.text();
        if self.at_info {
            said = without_chatter(&said);
        }
        classify_failure(status.and_then(|s| s.code()), &said)
    }

    fn wait_exit(&self, max: Duration) -> Option<ExitStatus> {
        let until = Instant::now() + max;
        let mut child = self.child.lock().unwrap_or_else(|p| p.into_inner());
        loop {
            match child.try_wait() {
                Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(5)),
                Ok(status) => return status,
                Err(_) => return None,
            }
        }
    }
}

impl Drop for RelayProcess {
    fn drop(&mut self) {
        let child = self.child.get_mut().unwrap_or_else(|p| p.into_inner());
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// The `shelbi session new …` argv the remote launcher runs. Mirrors the
/// [`shelbi session new`](crate) CLI; the trailing child argv comes after `--`.
fn remote_session_new_argv(bin: &str, spec: &SpawnSpec) -> Vec<String> {
    let mut argv = vec![bin.to_string()];
    argv.extend(session_new_args(spec));
    argv
}

/// [`remote_session_new_argv`] without the program. It leaves out `spec.env` and
/// `spec.pane`, which only split panes set.
pub(crate) fn session_new_args(spec: &SpawnSpec) -> Vec<String> {
    let mut argv = vec![
        "session".to_string(),
        "new".to_string(),
        "--name".to_string(),
        spec.name.clone(),
        "--cwd".to_string(),
        spec.cwd.to_string_lossy().into_owned(),
        "--cols".to_string(),
        spec.cols.to_string(),
        "--rows".to_string(),
        spec.rows.to_string(),
    ];
    if let Some(task) = &spec.task {
        argv.push("--task".to_string());
        argv.push(task.clone());
    }
    if spec.raw_output_log {
        argv.push("--raw-log".to_string());
    }
    argv.push("--".to_string());
    argv.extend(spec.child_argv.iter().cloned());
    argv
}

// ===========================================================================
// Seam + relay-cache globals (test-overridable)
// ===========================================================================

fn seam_slot() -> &'static Mutex<Option<Arc<dyn RemoteSsh>>> {
    static SEAM: OnceLock<Mutex<Option<Arc<dyn RemoteSsh>>>> = OnceLock::new();
    SEAM.get_or_init(|| Mutex::new(None))
}

/// The active SSH seam — the test override if one is installed, else the
/// production [`SshSeam`].
fn seam() -> Arc<dyn RemoteSsh> {
    seam_slot()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .unwrap_or_else(|| Arc::new(SshSeam))
}

/// Install (or clear, with `None`) a fake SSH seam. Test-only: it also clears
/// the relay cache so a stale channel from a previous seam is never reused.
pub fn set_test_seam(seam: Option<Arc<dyn RemoteSsh>>) {
    *seam_slot().lock().unwrap_or_else(|p| p.into_inner()) = seam;
    reset_relays();
}

fn relay_cache() -> &'static Mutex<HashMap<String, Arc<RelayHandle>>> {
    static RELAYS: OnceLock<Mutex<HashMap<String, Arc<RelayHandle>>>> = OnceLock::new();
    RELAYS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Drop every cached relay (closing its SSH child). Used by tests and when
/// swapping the seam.
pub fn reset_relays() {
    relay_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear();
    relay_failures().lock().unwrap_or_else(|p| p.into_inner()).clear();
}

// ===========================================================================
// Relay start backoff
// ===========================================================================

/// How long after a relay fails to start the next background start may wait,
/// at first. Doubles with each failure in a row, up to [`RELAY_RETRY_MAX`].
const RELAY_RETRY_FIRST: Duration = Duration::from_secs(5);

/// The longest a machine that stopped answering goes without a background
/// try: how late, at most, the hub notices it's back (Tailscale or a person
/// opening one of its workspaces says so sooner).
const RELAY_RETRY_MAX: Duration = Duration::from_secs(30);

/// A relay that couldn't be started: when, why, and how long the next
/// background start waits.
struct RelayFailure {
    at: Instant,
    wait: Duration,
    failure: ConnectionFailure,
}

/// The machines whose relay last failed to start, by [`host_key`]. One for
/// the process, like the relay cache: every workspace loop of every project
/// on a machine shares its answer, so a machine that is down costs one `ssh`
/// per wait, not one per workspace per poll.
fn relay_failures() -> &'static Mutex<HashMap<String, RelayFailure>> {
    static FAILURES: OnceLock<Mutex<HashMap<String, RelayFailure>>> = OnceLock::new();
    FAILURES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One lock per machine, held while its relay starts, so the loops that all
/// find it missing start one between them and the rest use it (or its
/// failure).
fn relay_start_lock(key: &str) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(Mutex::default).lock().unwrap_or_else(|p| p.into_inner());
    locks.entry(key.to_string()).or_default().clone()
}

/// Why the last start failed, while the next background one still waits.
fn waiting_failure(key: &str) -> Option<ConnectionFailure> {
    let failures = relay_failures().lock().unwrap_or_else(|p| p.into_inner());
    failures.get(key).filter(|f| f.at.elapsed() < f.wait).map(|f| f.failure.clone())
}

/// Who an operation over a machine's relay is for, which decides whether a
/// failed start's wait holds for it.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Asker {
    /// Background work (a poll, a sweep): it waits out the last failure with
    /// every other poll of the machine ([`waiting_failure`]).
    Poll,
    /// A person waiting on it, such as a pane being opened or reconnected:
    /// it tries the machine rather than take the polls' last failure, still
    /// one start at a time for the machine. Only a failure from a start that
    /// ended after `since` (its own, or one it waited on) holds for it, so
    /// its own pace (a pane's reconnect backoff) is what spaces its tries.
    Person { since: Instant },
}

impl Asker {
    /// A person, asking now.
    pub(crate) fn person() -> Self {
        Asker::Person { since: Instant::now() }
    }
}

/// The failure that holds for `asker` instead of a fresh start of `key`'s
/// relay, if any.
fn failure_for(key: &str, asker: Asker) -> Option<ConnectionFailure> {
    match asker {
        Asker::Poll => waiting_failure(key),
        Asker::Person { since } => {
            let failures = relay_failures().lock().unwrap_or_else(|p| p.into_inner());
            failures.get(key).filter(|f| f.at >= since).map(|f| f.failure.clone())
        }
    }
}

fn note_relay_failure(key: &str, failure: &ConnectionFailure) {
    let mut failures = relay_failures().lock().unwrap_or_else(|p| p.into_inner());
    let wait = failures
        .get(key)
        .map_or(RELAY_RETRY_FIRST, |last| (last.wait * 2).min(RELAY_RETRY_MAX));
    failures.insert(
        key.to_string(),
        RelayFailure {
            at: Instant::now(),
            wait,
            failure: failure.clone(),
        },
    );
}

/// Whether `host` is waiting out a relay start that failed because SSH itself
/// couldn't connect or sign in: every other `ssh` to it would fail the same
/// way, after the same timeout, until the wait is over.
pub(crate) fn cannot_connect_for_now(host: &Host) -> bool {
    use shelbi_ssh::failure::FailedPart;
    waiting_failure(&host_key(host)).is_some_and(|f| matches!(f.part, FailedPart::Ssh | FailedPart::SignIn))
}

/// Whether SSH reaches `host`, as its relay says: the cached one, or one
/// started now (one start at a time for the machine, and none while a failed
/// one waits). Only a relay that failed to connect or sign in, or a machine
/// Tailscale says is offline, says no; a relay that connected and then failed
/// says nothing about plain `ssh`.
pub(crate) fn ssh_reaches(host: &Host) -> bool {
    use shelbi_ssh::failure::FailedPart;
    let refused = |f: &ConnectionFailure| matches!(f.part, FailedPart::Ssh | FailedPart::SignIn);
    match get_relay(host, &relay_bin_for_host(host)) {
        // A relay just started says nothing until it says hello, or its `ssh`
        // gives up: wait for one or the other (no longer than an attempt).
        Ok(handle) => {
            if handle.channel().peer_version(TRY_DEADLINE).is_ok() || handle.reachable() {
                return true;
            }
            // It went down without a word: its own `ssh` says why.
            forget_dead_relay(host, &handle);
            !refused(&handle.failure())
        }
        Err(OpError::Client(_)) => true,
        Err(OpError::Offline(_)) => false,
        Err(OpError::Unreachable(f)) => !refused(&f),
    }
}

/// Try `host` again at the next operation, without waiting out the last
/// failure: a person asked for it, or the machine is known to be back.
pub(crate) fn retry_relay_now(host: &Host) {
    forget_relay_failures(&host_key(host));
}

/// Start `key`'s waits over: its relay got there, or it is to be tried now.
fn forget_relay_failures(key: &str) {
    let mut failures = relay_failures().lock().unwrap_or_else(|p| p.into_inner());
    if !failures.is_empty() {
        failures.remove(key);
    }
}

/// The per-machine cache key (the SSH hostname; `local` for the local host,
/// which never uses this path).
fn host_key(host: &Host) -> String {
    match host {
        Host::Ssh { host } => host.clone(),
        Host::Local => "local".to_string(),
    }
}

/// A human label for a host, for messages.
fn host_label(host: &Host) -> String {
    match host {
        Host::Ssh { host } => host.clone(),
        Host::Local => "local".to_string(),
    }
}

/// "devbox is offline · last seen 2h ago", when Tailscale says so and nothing
/// has reached the machine since. `None` for every other machine, and without
/// Tailscale.
pub fn offline(host: &Host) -> Option<String> {
    match tailnet::host_state(host, None)? {
        MachineState::Offline(offline) => Some(offline.sentence(&host_label(host), chrono::Utc::now())),
        _ => None,
    }
}

/// Get a reachable relay for `host`, creating it (or replacing a dead one) via
/// the seam, unless the machine is offline. The channel is opened outside the
/// cache lock so a slow SSH start never serializes other machines.
///
/// One start at a time per machine, and after one fails the next waits
/// ([`RELAY_RETRY_FIRST`], doubling to [`RELAY_RETRY_MAX`]): until then every
/// caller gets that failure at once. A machine that is down without Tailscale
/// saying so would otherwise cost an `ssh` (and its connect timeout) per
/// workspace per poll, in every project on it. [`retry_relay_now`] ends the
/// wait.
fn get_relay(host: &Host, bin: &str) -> std::result::Result<Arc<RelayHandle>, OpError> {
    get_relay_for(host, bin, Asker::Poll)
}

/// [`get_relay`] for `asker`: a person ([`Asker::Person`]) doesn't wait out
/// the background polls' last failure, but still starts no relay while
/// another start for the machine is under way, and shares how that one went.
fn get_relay_for(host: &Host, bin: &str, asker: Asker) -> std::result::Result<Arc<RelayHandle>, OpError> {
    let key = host_key(host);
    let cached = || {
        let cache = relay_cache().lock().unwrap_or_else(|p| p.into_inner());
        let handle = cache.get(&key).cloned();
        drop(cache);
        match handle {
            Some(handle) if handle.reachable() => {
                if handle.greeted() {
                    forget_relay_failures(&key);
                }
                Some(handle)
            }
            Some(dead) => {
                forget_dead_relay(host, &dead);
                None
            }
            None => None,
        }
    };
    if let Some(handle) = cached() {
        return Ok(handle);
    }
    if let Some(offline) = offline(host) {
        return Err(OpError::Offline(offline));
    }
    if let Some(failure) = failure_for(&key, asker) {
        return Err(OpError::Unreachable(failure));
    }
    let start = relay_start_lock(&key);
    let _starting = start.lock().unwrap_or_else(|p| p.into_inner());
    // Whoever held the lock before us has just started one, or failed to.
    if let Some(handle) = cached() {
        return Ok(handle);
    }
    if let Some(failure) = failure_for(&key, asker) {
        return Err(OpError::Unreachable(failure));
    }
    // Open a fresh relay without holding the cache lock.
    let handle = match seam().open_relay(host, bin) {
        Ok(handle) => Arc::new(handle),
        Err(failure) => {
            note_relay_failure(&key, &failure);
            return Err(OpError::Unreachable(failure));
        }
    };
    // Its failures are forgotten once it says hello, not here: `ssh`
    // starting says nothing about the machine answering.
    let mut cache = relay_cache().lock().unwrap_or_else(|p| p.into_inner());
    cache.insert(key, handle.clone());
    Ok(handle)
}

/// Whether a reachable relay to `host` is cached (so its connection is in).
pub(crate) fn relay_cached(host: &Host) -> bool {
    relay_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&host_key(host))
        .is_some_and(|handle| handle.reachable())
}

/// Forget the cached relay for `host` (its SSH child is reaped on drop).
pub(crate) fn drop_relay(host: &Host) {
    relay_cache()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&host_key(host));
}

/// Forget `dead`, `host`'s cached relay that went down. One that never said
/// hello never got there: its failure is the machine's
/// ([`note_relay_failure`]), and the next start waits. `ssh` starting is
/// all [`SshSeam::open_relay`] waits for, so a machine that doesn't answer
/// shows up here, when the connect times out, rather than as a failed start.
fn forget_dead_relay(host: &Host, dead: &Arc<RelayHandle>) {
    let key = host_key(host);
    let removed = {
        let mut cache = relay_cache().lock().unwrap_or_else(|p| p.into_inner());
        match cache.get(&key) {
            Some(cached) if Arc::ptr_eq(cached, dead) => cache.remove(&key),
            _ => None,
        }
    };
    // Whoever removed it says why, once.
    if removed.is_some() {
        if dead.greeted() {
            forget_relay_failures(&key);
        } else {
            note_relay_failure(&key, &dead.failure());
        }
    }
}

/// Cache a relay to `host` from the seam, even for an offline machine: it
/// opened before that.
#[cfg(test)]
pub(crate) fn open_for_test(host: &Host) {
    let handle = seam().open_relay(host, "shelbi").unwrap_or_else(|e| panic!("{e:?}"));
    relay_cache().lock().unwrap().insert(host_key(host), Arc::new(handle));
}

/// Forget the cached relay for `host` if the machine hasn't been heard from
/// over it for `silence`: its connection went down with the machine, and
/// waiting for it to notice takes up to half a minute.
pub(crate) fn drop_relay_silent_for(host: &Host, silence: Duration) {
    let mut cache = relay_cache().lock().unwrap_or_else(|p| p.into_inner());
    let silent = |handle: &Arc<RelayHandle>| handle.channel.silent_for() >= silence;
    let dropped = if cache.get(&host_key(host)).is_some_and(silent) { cache.remove(&host_key(host)) } else { None };
    // Ending its `ssh` isn't for under the lock.
    drop(cache);
    drop(dropped);
}

/// Why an operation over a machine's relay failed.
enum OpError {
    /// Tailscale says the machine is offline, in so many words ([`offline`]).
    Offline(String),
    /// The machine couldn't be reached: its relay wouldn't start, or died.
    Unreachable(ConnectionFailure),
    /// The relay answered, and the operation failed.
    Client(ClientError),
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OpError::Offline(sentence) => f.write_str(sentence),
            OpError::Unreachable(ConnectionFailure { line: Some(line), .. }) => {
                write!(f, "relay channel is unreachable: {line}")
            }
            OpError::Unreachable(_) => ClientError::RelayUnreachable.fmt(f),
            OpError::Client(e) => e.fmt(f),
        }
    }
}

/// Run `f` against a reachable relay for `host`, reconnecting once if the
/// channel turns out to be dead — the SSH-drop recovery path. A relay that
/// cannot be opened at all, or that dies again, is [`OpError::Unreachable`]
/// with the reason it gave, and a machine known to be offline
/// [`OpError::Offline`].
///
/// An answer is noted for every other process ([`tailnet::note_answer`]). A
/// relay that is merely open is not one.
fn with_channel<T>(
    host: &Host,
    bin: &str,
    f: impl Fn(&RelayChannel) -> std::result::Result<T, ClientError>,
) -> std::result::Result<T, OpError> {
    with_channel_for(host, bin, Asker::Poll, f)
}

/// [`with_channel`] for `asker` ([`get_relay_for`]). A person's retry after
/// the relay died takes the failure that relay left, if it never got there,
/// rather than start another at once: one start per attempt.
fn with_channel_for<T>(
    host: &Host,
    bin: &str,
    asker: Asker,
    f: impl Fn(&RelayChannel) -> std::result::Result<T, ClientError>,
) -> std::result::Result<T, OpError> {
    let on_relay = |handle: &RelayHandle| {
        let result = f(handle.channel());
        // "No such session" is the machine talking too.
        if let (Ok(_) | Err(ClientError::Relay(_)), Host::Ssh { host }) = (&result, host) {
            tailnet::note_answer(host);
        }
        result
    };
    let attempt = || {
        let handle = get_relay_for(host, bin, asker)?;
        match on_relay(&handle) {
            Err(e) if handle.lost(&e) => {
                // The relay died mid-request: start a fresh one and retry. The
                // session kept running; the client reconnects by sequence number.
                // Unless it never got there: then the retry waits.
                forget_dead_relay(host, &handle);
                let handle = get_relay_for(host, bin, asker)?;
                on_relay(&handle).map_err(|e| handle.op_error(e))
            }
            other => other.map_err(OpError::Client),
        }
    };
    // Tailscale may have noticed while SSH was still waiting for it.
    attempt().map_err(|e| match e {
        OpError::Unreachable(_) => offline(host).map_or(e, OpError::Offline),
        _ => e,
    })
}

/// Open a client connection to the live remote session named `name` over the
/// relay `ch`.
fn open_connection(ch: &RelayChannel, name: &str) -> std::result::Result<Connection, ClientError> {
    let session = ch
        .list_sessions()?
        .into_iter()
        .find(|s| s.alive && s.name == name)
        .ok_or_else(|| ClientError::Relay(format!("no live remote session `{name}`")))?;
    let stream = ch.open(&session.short_id)?;
    let (conn, _events) =
        Connection::connect(Box::new(stream), None, &[capability::PASTE, capability::INFO])?;
    Ok(conn)
}

/// Map a relay/client error to the orchestrator [`Error`] with context.
fn to_err(op: &str, host: &Host, name: &str, e: OpError) -> Error {
    Error::Other(format!(
        "remote {op} on session `{name}` ({}): {e}",
        host_label(host)
    ))
}

// ===========================================================================
// Remote binary resolution
// ===========================================================================

/// The remote `shelbi` binary recorded for `machine` by `shelbi machine setup`.
///
/// `Err` (naming `shelbi machine setup <machine>`) when nothing is recorded or
/// the recorded binary is incompatible with this hub — a dispatch that cannot
/// name a usable remote binary must fail loudly, not silently run the wrong one.
pub fn resolve_remote_bin(machine: &str) -> Result<String> {
    match shelbi_state::machine_state::load_machine_record(machine) {
        Some(rec) if rec.compatible => Ok(rec.path),
        Some(rec) => Err(Error::Other(format!(
            "the `shelbi` recorded for machine `{machine}` is version {} and is incompatible with this hub; \
             run `shelbi machine setup {machine}` to install a compatible build",
            rec.version
        ))),
        None => Err(Error::Other(format!(
            "no `shelbi` binary is recorded for machine `{machine}`; \
             run `shelbi machine setup {machine}` first",
        ))),
    }
}

/// One real SSH attempt at `host`, [`TRY_DEADLINE`] at most, whatever Tailscale
/// says about it. An answer is noted, so every process then knows it's up.
pub fn try_host(host: &Host) -> std::result::Result<(), ConnectionFailure> {
    seam().answers(host)?;
    // It answers: the next operation starts its relay at once.
    retry_relay_now(host);
    if let Host::Ssh { host } = host {
        tailnet::note_answer(host);
    }
    Ok(())
}

/// The link to approve before anything can be started on `host`, when Tailscale
/// wants that. It opens the shared connection to find out, if it's down, and
/// asks nothing of a machine that has no Tailscale SSH server.
pub(crate) fn approval_link(host: &Host) -> Option<ssh::ApprovalLink> {
    seam().ready(host).err()?.approval
}

/// Start a relay of its own on `host` and wait for its hello: whether Shelbi's
/// connection works there, once SSH does.
pub fn try_relay(host: &Host) -> std::result::Result<(), ConnectionFailure> {
    let handle = seam().open_relay(host, &relay_bin_for_host(host))?;
    match handle.channel().peer_version(TRY_DEADLINE) {
        Ok(_) => Ok(()),
        Err(_) => Err(handle.failure()),
    }
}

/// Best-effort remote `shelbi` path for a host, for starting its relay.
///
/// The session backend addresses a target by [`Host`] alone, so it looks up the
/// machine record keyed by the SSH hostname (machine name and host coincide in
/// the common config), else a compatible record resolved on that host under
/// another machine name (a labelled machine such as "Build server"), and uses
/// its path; failing that it falls back to `shelbi` on the remote PATH. The authoritative compatibility gate runs at dispatch
/// ([`resolve_remote_bin`], which has the machine name), so this only picks the
/// binary to drive once dispatch has cleared it.
pub fn relay_bin_for_host(host: &Host) -> String {
    match host {
        Host::Ssh { host } => {
            let records = shelbi_state::machine_state::load_machine_records();
            records
                .get(host)
                .filter(|rec| rec.is_for_host(host))
                .or_else(|| {
                    records
                        .values()
                        .filter(|rec| rec.compatible && rec.host.as_deref() == Some(host.as_str()))
                        .max_by_key(|rec| rec.checked_at)
                })
                .map(|rec| rec.path.clone())
                .unwrap_or_else(|| "shelbi".to_string())
        }
        Host::Local => "shelbi".to_string(),
    }
}

// ===========================================================================
// Spawn
// ===========================================================================

/// Spawn a detached session running `spec` on `host`, using remote binary
/// `bin`. The session outlives the SSH connection (the remote launcher detaches
/// it with stdio redirected).
///
/// A launch that went through means `ssh` reached the machine: the relay is
/// tried again at once ([`retry_relay_now`]) rather than after the last
/// failure's wait, so the dispatch that launched it sees its agent come up.
pub fn spawn_remote_session(host: &Host, bin: &str, spec: &SpawnSpec) -> Result<()> {
    seam().launch(host, bin, spec)?;
    retry_relay_now(host);
    Ok(())
}

// ===========================================================================
// Relay-backed session operations (what the backend's remote branch calls)
// ===========================================================================

/// Three-state liveness of the remote session named `name`.
///
/// A relay that answers (even "no such session") is definitive: present+alive →
/// [`Liveness::Alive`], otherwise [`Liveness::Dead`]. A relay we cannot reach →
/// [`Liveness::Unreachable`], never `Dead`, with the relay's last line as the
/// reason, or that the machine is offline.
pub fn probe(host: &Host, name: &str) -> Liveness {
    let bin = relay_bin_for_host(host);
    match with_channel(host, &bin, |ch| ch.list_sessions()) {
        Ok(sessions) => {
            if sessions.iter().any(|s| s.name == name && s.alive) {
                Liveness::Alive
            } else {
                Liveness::Dead
            }
        }
        Err(OpError::Offline(reason)) => Liveness::Unreachable { reason },
        Err(OpError::Unreachable(failure)) => Liveness::Unreachable {
            reason: failure.relay_reason(&host_label(host)),
        },
        Err(e) => Liveness::Unreachable {
            reason: format!("relay to `{}` failed: {e}", host_label(host)),
        },
    }
}

/// Which live remote session carries `name`
/// ([`Backend::slot_session`](crate::session_backend::Backend::slot_session)).
/// A machine that can't be reached is [`SlotSession::Unknown`], never `Gone`.
pub(crate) fn slot_session(host: &Host, name: &str) -> crate::session_backend::SlotSession {
    use crate::session_backend::SlotSession;
    let bin = relay_bin_for_host(host);
    match with_channel(host, &bin, |ch| ch.list_sessions()) {
        Ok(sessions) => match sessions.into_iter().find(|s| s.alive && s.name == name) {
            Some(session) => SlotSession::Live(session.short_id),
            None => SlotSession::Gone,
        },
        Err(_) => SlotSession::Unknown,
    }
}

/// The task the live remote session `name` was started for: `None` when there
/// is no live session of that name or the machine can't be reached,
/// `Some(None)` for one that names no task.
pub fn live_session_task(host: &Host, name: &str) -> Option<Option<String>> {
    let bin = relay_bin_for_host(host);
    let sessions = with_channel(host, &bin, |ch| ch.list_sessions()).ok()?;
    sessions.into_iter().find(|s| s.alive && s.name == name).map(|s| s.task)
}

/// Send text (no trailing Enter) to the remote session's input.
pub fn send_text(host: &Host, name: &str, text: &str) -> Result<()> {
    let bin = relay_bin_for_host(host);
    with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.paste(text)
    })
    .map_err(|e| to_err("send-text", host, name, e))
}

/// Send a bare Enter keypress to the remote session.
pub fn send_enter(host: &Host, name: &str) -> Result<()> {
    send_input_as(host, name, b"\r", "send-enter")
}

/// Send raw keypress bytes (an arrow key, ...) to the remote session's input.
pub fn send_input(host: &Host, name: &str, bytes: &[u8]) -> Result<()> {
    send_input_as(host, name, bytes, "send-input")
}

fn send_input_as(host: &Host, name: &str, bytes: &[u8], op: &str) -> Result<()> {
    let bin = relay_bin_for_host(host);
    with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.input(bytes)
    })
    .map_err(|e| to_err(op, host, name, e))
}

/// Snapshot the remote session's screen (`history_lines` of scrollback, `0` for
/// the visible screen only), in `capture-pane -p -J` shape.
pub fn snapshot(host: &Host, name: &str, history_lines: usize) -> Result<String> {
    let history = if history_lines == 0 {
        None
    } else {
        Some(history_lines as u32)
    };
    let bin = relay_bin_for_host(host);
    with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.snapshot(history).map(|snap| snap.text)
    })
    .map_err(|e| to_err("snapshot", host, name, e))
}

/// The remote session's title (carrying the `shelbi:<state>` worker marker), or
/// empty when the session is gone.
pub fn title(host: &Host, name: &str) -> Result<String> {
    let bin = relay_bin_for_host(host);
    let info = with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.info()
    });
    match info {
        Ok(info) => Ok(info.title.unwrap_or_default().trim_end().to_string()),
        // A dead session has no live title (no running emulator to emit it);
        // report empty, which `parse_pane_title_marker` reads as "no marker".
        Err(OpError::Client(ClientError::Relay(_))) => Ok(String::new()),
        Err(e) => Err(to_err("title", host, name, e)),
    }
}

/// Kill the remote session's child process group (best-effort: an already-gone
/// session is fine).
pub fn kill(host: &Host, name: &str) -> Result<()> {
    signal(host, name, None)
}

/// [`kill`] with an explicit signal for the child's process group (`None` is
/// the session's default, SIGTERM).
pub fn signal(host: &Host, name: &str, signal: Option<i32>) -> Result<()> {
    let bin = relay_bin_for_host(host);
    let result = with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.kill(signal)
    });
    match result {
        Ok(()) => Ok(()),
        // Nothing live to kill — already gone.
        Err(OpError::Client(ClientError::Relay(_))) => Ok(()),
        Err(e) => Err(to_err("kill", host, name, e)),
    }
}

/// Resize the remote session.
pub fn resize(host: &Host, name: &str, cols: u16, rows: u16) -> Result<()> {
    let bin = relay_bin_for_host(host);
    let result = with_channel(host, &bin, |ch| {
        let conn = open_connection(ch, name)?;
        conn.resize(cols, rows)
    });
    match result {
        Ok(()) => Ok(()),
        Err(OpError::Client(ClientError::Relay(_))) => Ok(()),
        Err(e) => Err(to_err("resize", host, name, e)),
    }
}

/// Enumerate the live workspace slots on `host` under `project` — the remote
/// analogue of listing a project session's windows. `None` when the machine
/// could not be asked (distinct from "no sessions").
pub fn enumerate(host: &Host, project: &str) -> Option<Vec<SlotInfo>> {
    let bin = relay_bin_for_host(host);
    let prefix = format!("{project}/ws/");
    match with_channel(host, &bin, |ch| ch.list_sessions()) {
        Ok(sessions) => Some(
            sessions
                .into_iter()
                .filter(|s| s.alive)
                .filter_map(|s| {
                    s.name.strip_prefix(&prefix).map(|workspace| SlotInfo {
                        id: s.name.clone(),
                        name: workspace.to_string(),
                    })
                })
                .collect(),
        ),
        Err(_) => None,
    }
}

/// The logical names of every live session on `host`. `Err` when the machine
/// could not be reached.
pub fn live_session_names(host: &Host) -> Result<Vec<String>> {
    let bin = relay_bin_for_host(host);
    with_channel(host, &bin, |ch| ch.list_sessions())
        .map(|sessions| {
            sessions
                .into_iter()
                .filter(|s| s.alive)
                .map(|s| s.name)
                .collect()
        })
        .map_err(|e| Error::Other(format!("listing remote sessions on `{}`: {e}", host_label(host))))
}

/// A worker's session that runs on a machine, whichever hub started it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveWorker {
    /// The project id its own hub knows it by.
    pub project: String,
    pub workspace: String,
    pub task: Option<String>,
}

/// Every worker that runs on `host`, for any hub. `Err` when the machine
/// couldn't be asked.
pub fn live_workers(host: &Host) -> Result<Vec<LiveWorker>> {
    let bin = relay_bin_for_host(host);
    let sessions = with_channel(host, &bin, |ch| ch.list_sessions())
        .map_err(|e| Error::Other(format!("listing remote sessions on `{}`: {e}", host_label(host))))?;
    let workers = sessions.into_iter().filter(|s| s.alive).filter_map(|s| {
        let (project, workspace) = worker_of(&s.name)?;
        Some(LiveWorker { project: project.into(), workspace: workspace.into(), task: s.task })
    });
    Ok(workers.collect())
}

/// The project and workspace of the agent the session `name` runs. `None` for
/// any other session, such as a viewer beside it
/// (`<project>/ws/<workspace>/diff`) or a job.
fn worker_of(name: &str) -> Option<(&str, &str)> {
    let parts: Vec<&str> = name.split('/').collect();
    match parts.as_slice() {
        [project, "ws", workspace] | [project, "review", workspace, "agent"] => Some((project, workspace)),
        _ => None,
    }
}

/// A remote session attached for streaming through its machine's relay: a
/// client's terminal view over a session on another machine. The relay is the
/// one this process caches for the machine, so every view over that machine
/// shares one SSH connection.
pub struct RemoteAttach {
    pub conn: Connection,
    /// The output/event stream, starting with the attach replay. It ends when
    /// the session closes the connection or the relay dies (an SSH drop wakes
    /// every stream on the channel with EOF).
    pub events: shelbi_client::SessionEvents,
    /// The session's grid size at attach time.
    pub cols: u16,
    pub rows: u16,
}

/// Why [`attach`] didn't yield a live remote session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteAttachError {
    /// The machine couldn't be reached (its relay won't start or died). The
    /// session may well still be running: a client keeps reconnecting.
    Unreachable(String),
    /// The machine answered and has no live session by that name. `exited` is
    /// whether a dead one is on record there (it ran and stopped) rather than
    /// none ever having run (an idle workspace).
    NoSession { exited: bool },
    /// Anything else (a handshake or attach that failed past discovery).
    Failed(String),
}

impl std::fmt::Display for RemoteAttachError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoteAttachError::Unreachable(m) | RemoteAttachError::Failed(m) => f.write_str(m),
            RemoteAttachError::NoSession { .. } => f.write_str("no live remote session"),
        }
    }
}

/// `e` from a machine that couldn't be asked at all, so a client keeps trying.
fn unreachable(host: &Host, e: OpError) -> RemoteAttachError {
    let host = host_label(host);
    RemoteAttachError::Unreachable(match e {
        OpError::Offline(sentence) => sentence,
        OpError::Unreachable(failure) => failure.explain(&host),
        OpError::Client(e) => format!("relay to `{host}` failed: {e}"),
    })
}

/// Sign in to `host` for something the user just opened, when no relay is up:
/// see [`attach`].
pub(crate) fn sign_in_for_user(host: &Host) -> std::result::Result<(), RemoteAttachError> {
    // A person is waiting on this one: it doesn't wait out the background
    // polls' last failure.
    retry_relay_now(host);
    if relay_cached(host) {
        return Ok(());
    }
    match offline(host) {
        Some(offline) => Err(RemoteAttachError::Unreachable(offline)),
        None => seam().sign_in(host),
    }
}

/// Whether `host` has a session named `name`, and it is live (`Some(false)`:
/// only ones that ended).
///
/// For a person ([`crate::machine_panes`] opening or restoring a pane): it
/// tries the machine rather than wait out the polls' last failure
/// ([`Asker::Person`]).
pub(crate) fn found(host: &Host, name: &str) -> std::result::Result<Option<bool>, RemoteAttachError> {
    let bin = relay_bin_for_host(host);
    let sessions =
        with_channel_for(host, &bin, Asker::person(), |ch| ch.list_sessions()).map_err(|e| unreachable(host, e))?;
    Ok(sessions.iter().filter(|s| s.name == name).map(|s| s.alive).max())
}

/// A `simulator` stream to `host`'s relay (`crate::sim_far`): `Ok(Err)` is the
/// relay's own refusal, for the caller to say (a far Shelbi too old, a
/// simulator that isn't there); `Err` a machine that can't be reached. For
/// `person` it tries the machine rather than take the background polls' last
/// failure.
pub(crate) fn open_simulator(
    host: &Host,
    service: shelbi_proto::RelayService,
    person: bool,
) -> std::result::Result<std::result::Result<shelbi_client::RelayStream, ClientError>, String> {
    let asker = if person { Asker::person() } else { Asker::Poll };
    match with_channel_for(host, &relay_bin_for_host(host), asker, |ch| ch.open_service(service.clone())) {
        Ok(stream) => Ok(Ok(stream)),
        Err(OpError::Client(e)) => Ok(Err(e)),
        Err(e) => Err(match unreachable(host, e) {
            RemoteAttachError::Unreachable(why) | RemoteAttachError::Failed(why) => why,
            RemoteAttachError::NoSession { .. } => format!("{} isn't answering", host_label(host)),
        }),
    }
}

/// Ask `host`'s own relay about one of `project`'s panes there
/// (`shelbi_app::panes::remote`). [`RemoteAttachError::Failed`] from a relay
/// that can't be asked. For a person, as [`found`] is.
pub(crate) fn ask_panes(
    host: &Host,
    project: &str,
    request: &[u8],
) -> std::result::Result<Vec<u8>, RemoteAttachError> {
    let bin = relay_bin_for_host(host);
    with_channel_for(host, &bin, Asker::person(), |ch| ch.open_pane(project)?.call(request)).map_err(|e| match e {
        OpError::Client(e) => RemoteAttachError::Failed(e.to_string()),
        e => unreachable(host, e),
    })
}

/// Attach to the live session `name` on `host` through the machine's relay,
/// with a full replay, for streaming into a client's terminal view. A relay
/// that turns out dead is replaced once (the SSH-drop recovery path), so a
/// client reattaching after a drop gets a fresh relay; a session that kept
/// running replays its screen and carries on. Blocking: run it off the UI
/// thread.
///
/// The user opened this, so with no relay up it first signs in
/// ([`RemoteSsh::sign_in`]): a host that wants a password asks for it once,
/// in a dialog, and the relay and the hub's polling then share that
/// connection. Not to a machine that is offline: the client keeps retrying, so
/// the workspace opens once it's back.
pub fn attach(host: &Host, name: &str) -> std::result::Result<RemoteAttach, RemoteAttachError> {
    sign_in_for_user(host)?;
    let bin = relay_bin_for_host(host);
    let asker = Asker::person();
    let sessions = with_channel_for(host, &bin, asker, |ch| ch.list_sessions()).map_err(|e| unreachable(host, e))?;
    let Some(session) = sessions.iter().find(|s| s.alive && s.name == name) else {
        return Err(RemoteAttachError::NoSession {
            exited: sessions.iter().any(|s| s.name == name),
        });
    };
    with_channel_for(host, &bin, asker, |ch| {
        let stream = ch.open(&session.short_id)?;
        let (conn, events) = Connection::connect(Box::new(stream), None, capability::VIEWER)?;
        let (cols, rows) = match conn.info() {
            Ok(info) => (info.cols.max(1), info.rows.max(1)),
            Err(_) => (80, 24),
        };
        conn.attach(None)?;
        Ok(RemoteAttach { conn, events, cols, rows })
    })
    .map_err(|e| match e {
        OpError::Offline(_) | OpError::Unreachable(_) => unreachable(host, e),
        other => RemoteAttachError::Failed(format!("attaching to `{name}` on `{}`: {other}", host_label(host))),
    })
}

/// A raw stream to the live session `name` on `host`, through the machine's
/// cached relay (replaced once if it turns out dead), for a caller that speaks
/// the session protocol itself: the relay's `session` service, which bridges
/// it to a remote window on yet another machine (the second hop). Nothing is
/// sent on it: the far client does its own hello and attach.
///
/// Unlike [`attach`] it never signs in: the relay that calls it runs over a
/// non-interactive SSH channel, with nobody to ask, so it relies on the
/// machine's credentials as the hub's own background polling does.
///
/// A pane is being opened or reconnected for a person, so it tries the
/// machine rather than take the background polls' last failure: one start at
/// a time for the machine, at the pace of the pane's own reconnects
/// ([`Asker::Person`]). Blocking.
pub fn open_stream(host: &Host, name: &str) -> std::result::Result<shelbi_client::RelayStream, RemoteAttachError> {
    open_stream_for(host, name, Asker::person())
}

/// [`open_stream`] for background work (a look at what a pane is doing): it
/// waits out a failed start with the polls.
pub(crate) fn open_stream_in_background(
    host: &Host,
    name: &str,
) -> std::result::Result<shelbi_client::RelayStream, RemoteAttachError> {
    open_stream_for(host, name, Asker::Poll)
}

fn open_stream_for(
    host: &Host,
    name: &str,
    asker: Asker,
) -> std::result::Result<shelbi_client::RelayStream, RemoteAttachError> {
    let bin = relay_bin_for_host(host);
    let sessions =
        with_channel_for(host, &bin, asker, |ch| ch.list_sessions()).map_err(|e| unreachable(host, e))?;
    let Some(session) = sessions.iter().find(|s| s.alive && s.name == name) else {
        return Err(RemoteAttachError::NoSession {
            exited: sessions.iter().any(|s| s.name == name),
        });
    };
    with_channel_for(host, &bin, asker, |ch| ch.open(&session.short_id)).map_err(|e| match e {
        OpError::Offline(_) | OpError::Unreachable(_) => unreachable(host, e),
        other => RemoteAttachError::Failed(format!("opening `{name}` on `{}`: {other}", host_label(host))),
    })
}

/// The machine `host`, taking what is dropped on a terminal of a session there,
/// through its relay. A person is waiting on a drop, so it tries the machine
/// rather than take the background polls' last failure ([`Asker::Person`]).
pub struct HostDrops(pub Host);

impl shelbi_app::drops::FarMachine for HostDrops {
    fn name(&self) -> String {
        host_label(&self.0)
    }

    fn open(&self) -> std::result::Result<shelbi_client::RelayStream, String> {
        let (host, name) = (&self.0, self.name());
        let here = || shelbi_proto::RelayService::Drop { project: String::new(), target: None };
        let opened =
            with_channel_for(host, &relay_bin_for_host(host), Asker::person(), |ch| ch.open_service(here()));
        opened.map_err(|e| match e {
            OpError::Client(e) => shelbi_app::drops::open_failure(&name, &e),
            e => format!("Couldn't send files to {name}: {}.", unreachable(host, e).to_string().trim_end_matches('.')),
        })
    }
}

/// Build the default-size `SpawnSpec` for a remote dispatch launch line. The
/// launch `cd`s into the worktree, sets the hub env and `exec`s the remote
/// user's own login shell, so all it needs here is a POSIX shell that is on
/// every machine. Never the hub's `$SHELL`: the remote may not have it (a
/// Homebrew fish), and the session then dies without a word.
pub fn remote_launch_spec(name: String, worktree: PathBuf, task: Option<String>, launch_line: String) -> SpawnSpec {
    let (cols, rows) = crate::session_process_backend::SessionProcessBackend::default_size();
    SpawnSpec {
        env: Vec::new(),
        pane: None,
        name,
        cwd: worktree,
        cols,
        rows,
        task,
        raw_output_log: false,
        child_argv: vec!["/bin/sh".to_string(), "-c".to_string(), launch_line],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A seam that records who signs in and never opens a relay: `refuse`
    /// makes its sign-in fail as a refused password would.
    struct SignInSeam {
        sign_ins: Mutex<Vec<String>>,
        relays: Mutex<usize>,
        refuse: bool,
    }

    impl RemoteSsh for SignInSeam {
        fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
            Err(Error::Other("no launches here".into()))
        }
        fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
            *self.relays.lock().unwrap() += 1;
            Err(Error::Other("unreachable (test)".into()).into())
        }
        fn sign_in(&self, host: &Host) -> std::result::Result<(), RemoteAttachError> {
            self.sign_ins.lock().unwrap().push(host_label(host));
            if self.refuse {
                Err(RemoteAttachError::Failed("Couldn't sign in to box: Permission denied.".into()))
            } else {
                Ok(())
            }
        }
    }

    fn sign_in_seam(refuse: bool) -> Arc<SignInSeam> {
        Arc::new(SignInSeam {
            sign_ins: Mutex::new(Vec::new()),
            relays: Mutex::new(0),
            refuse,
        })
    }

    #[test]
    fn only_a_users_attach_signs_in_and_background_operations_never_do() {
        let _g = crate::test_lock::isolated_home();
        let seam = sign_in_seam(false);
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };

        // The hub's polling: probe, snapshot, title, enumerate. None asks.
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        let _ = snapshot(&host, "p/ws/a", 0);
        let _ = title(&host, "p/ws/a");
        assert_eq!(enumerate(&host, "p"), None);
        assert!(seam.sign_ins.lock().unwrap().is_empty(), "background work never signs in");

        // The user opening the workspace signs in first, then opens the relay.
        assert!(matches!(attach(&host, "p/ws/a"), Err(RemoteAttachError::Unreachable(_))));
        assert_eq!(*seam.sign_ins.lock().unwrap(), vec!["box".to_string()]);
        set_test_seam(None);
    }

    /// `box`, which Tailscale says is offline, last heard from over SSH `answered`
    /// seconds ago.
    fn write_offline_box(answered: Option<i64>) {
        let mut known = shelbi_state::test_support::tailscale_offline(125);
        if let Some(secs) = answered {
            known["last_ssh_ok"] = serde_json::json!(chrono::Utc::now() - chrono::TimeDelta::seconds(secs));
        }
        shelbi_state::test_support::write_tailnet_file(&shelbi_state::shelbi_home().unwrap(), 1, "box", known);
    }

    #[test]
    fn an_offline_machine_is_unreachable_at_once() {
        let _g = crate::test_lock::isolated_home();
        write_offline_box(None);
        let seam = sign_in_seam(false);
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };
        let said = "box is offline · last seen 2h ago";

        assert_eq!(probe(&host, "p/ws/a"), Liveness::Unreachable { reason: said.into() });
        let unreachable = Some(RemoteAttachError::Unreachable(said.into()));
        assert_eq!(attach(&host, "p/ws/a").err(), unreachable);
        assert_eq!(open_stream(&host, "p/ws/a").err(), unreachable);
        assert_eq!(
            send_text(&host, "p/ws/a", "hi").unwrap_err().to_string(),
            format!("remote send-text on session `p/ws/a` (box): {said}")
        );
        assert_eq!(*seam.relays.lock().unwrap(), 0, "no SSH is started");
        assert!(seam.sign_ins.lock().unwrap().is_empty(), "and no password asked for");

        // Any process reached it a moment ago, so this one tries.
        write_offline_box(Some(10));
        let _ = probe(&host, "p/ws/a");
        assert_eq!(*seam.relays.lock().unwrap(), 1);
        set_test_seam(None);
    }

    /// A seam whose relay is this process serving its own (empty) sessions.
    struct AnsweringSeam;

    impl RemoteSsh for AnsweringSeam {
        fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
            Err(Error::Other("no launches here".into()))
        }
        fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
            let root = shelbi_state::sessions_dir()?;
            let (hub, relay) = shelbi_core::platform::ipc::UnixStream::pair().map_err(Error::Io)?;
            let relay_read = relay.try_clone().map_err(Error::Io)?;
            let server = std::thread::spawn(move || {
                let _ = shelbi_client::serve_relay(Box::new(relay_read), Box::new(relay), &root);
            });
            let channel = RelayChannel::new(Box::new(hub.try_clone().map_err(Error::Io)?), Box::new(hub))
                .map_err(|e| Error::Other(e.to_string()))?;
            Ok(RelayHandle::new(channel, Box::new(server)))
        }
    }

    #[test]
    fn a_relay_that_answers_is_noted_and_used_whatever_tailscale_says() {
        let _g = crate::test_lock::isolated_home();
        let answered = || tailnet::read().unwrap().hosts["box"].last_ssh_ok;
        write_offline_box(Some(30));
        let before = answered();
        set_test_seam(Some(Arc::new(AnsweringSeam)));
        let host = Host::Ssh { host: "box".into() };

        // "No such session" is an answer.
        assert_eq!(probe(&host, "p/ws/a"), Liveness::Dead);
        assert!(answered() > before);
        // Its relay is up, so nothing else is asked.
        write_offline_box(None);
        assert_eq!(probe(&host, "p/ws/a"), Liveness::Dead);
        assert!(answered().is_some());

        // A relay that merely opened isn't one.
        write_offline_box(Some(30));
        let before = answered();
        set_test_seam(Some(Arc::new(ScriptSeam("exit 255".into()))));
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(answered(), before);
        set_test_seam(None);
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn only_a_machine_that_offers_tailscale_ssh_is_heard_at_info() {
        let _g = crate::test_lock::isolated_home();
        let home = shelbi_state::shelbi_home().unwrap();
        let levels = |host: &str| {
            let (cmd, at_info) = relay_command(&Host::Ssh { host: host.into() }, "shelbi");
            let args: Vec<String> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
            (at_info, args.into_iter().filter(|a| a.starts_with("LogLevel=")).collect::<Vec<_>>())
        };
        let usual = (false, vec!["LogLevel=ERROR".to_string()]);
        assert_eq!(levels("box"), usual, "no Tailscale here");

        let online = serde_json::json!({ "tailscale": "online" });
        shelbi_state::test_support::write_tailnet_file(&home, 1, "box", online);
        assert_eq!(levels("box"), usual);
        let path = home.join("tailnet.json");
        let mut file: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        file["peers"] = serde_json::json!([
            { "id": "nTest", "name": "box", "dns_name": "box.tail0000.ts.net", "offers_ssh": true },
        ]);
        std::fs::write(&path, file.to_string()).unwrap();
        // `ssh` goes by the first one it's given.
        assert_eq!(levels("box"), (true, vec!["LogLevel=INFO".to_string(), "LogLevel=ERROR".to_string()]));
        assert_eq!(levels("github.com"), usual);
        // Someone debugging has the last word.
        std::env::set_var("SHELBI_SSH_LOG_LEVEL", "DEBUG1");
        let debugging = levels("box");
        std::env::remove_var("SHELBI_SSH_LOG_LEVEL");
        assert_eq!(debugging, (false, vec!["LogLevel=DEBUG1".to_string()]));
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn a_relay_at_info_says_only_why_it_was_refused() {
        let chatter = "echo '# Authentication checked with Tailscale SSH.' >&2; echo 'Warning: Permanently added' >&2;";
        let refusal = "tailscale: tailnet policy does not permit you to SSH as user \"root\"";
        let refused = format!("{chatter} echo '{refusal}' >&2; echo 'Connection closed by 100.64.0.3 port 22' >&2; exit 255");
        let silent = format!("{chatter} exit 255");
        // It can exit before it is greeted, which fails the start, or after,
        // which ends the channel. Both say the same.
        for exits_first in [false, true] {
            let reason = |script: &str| {
                let mut child = Command::new("/bin/sh")
                    .args(["-c", script])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                // Not `wait`, which closes the stdin it is greeted on.
                while exits_first && child.try_wait().unwrap().is_none() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                match RelayHandle::greet(child, true) {
                    Ok(handle) => handle.failure(),
                    Err(failure) => failure,
                }
                .relay_reason("box")
            };
            assert_eq!(reason(&refused), format!("relay to `box`: {refusal}"), "exits first: {exits_first}");
            assert_eq!(reason(&silent), "relay to `box` is unreachable", "exits first: {exits_first}");
        }
    }

    #[test]
    fn a_refused_sign_in_ends_the_attach_without_a_relay() {
        let _g = crate::test_lock::isolated_home();
        let seam = sign_in_seam(true);
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };
        let before = *seam.relays.lock().unwrap();
        // A refusal (a wrong password, a Cancel) is a message the client shows
        // and stops on, not an unreachable machine it keeps retrying (which,
        // with a dialog, would ask again and again).
        assert_eq!(
            attach(&host, "p/ws/a").err(),
            Some(RemoteAttachError::Failed("Couldn't sign in to box: Permission denied.".into()))
        );
        assert_eq!(*seam.relays.lock().unwrap(), before, "no relay after a refusal");
        set_test_seam(None);
    }

    /// A seam whose relay is a local shell script standing in for `ssh … relay`.
    struct ScriptSeam(String);

    impl RemoteSsh for ScriptSeam {
        fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
            Err(Error::Other("no launches here".into()))
        }
        fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
            let mut cmd = Command::new("/bin/sh");
            cmd.args(["-c", &self.0]);
            RelayHandle::spawn(cmd)
        }
    }

    /// Run `f` against the machine `box`, whose relay is `script`.
    #[cfg_attr(windows, allow(dead_code))]
    fn with_relay_script<T>(script: &str, f: impl FnOnce(&Host) -> T) -> T {
        let _g = crate::test_lock::isolated_home();
        set_test_seam(Some(Arc::new(ScriptSeam(script.to_string()))));
        let out = f(&Host::Ssh { host: "box".into() });
        set_test_seam(None);
        out
    }

    /// What `shelbi workspace list` puts in the cell.
    #[cfg_attr(windows, allow(dead_code))]
    fn unreachable_reason(script: &str) -> String {
        with_relay_script(script, probed_reason)
    }

    #[cfg_attr(windows, allow(dead_code))]
    fn probed_reason(host: &Host) -> String {
        match probe(host, "p/ws/a") {
            Liveness::Unreachable { reason } => reason,
            other => panic!("expected Unreachable, got {other:?}"),
        }
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn a_dead_relays_last_line_is_the_reason() {
        for (script, reason) in [
            (
                "echo 'ssh: connect to host box port 22: Connection refused' >&2; exit 255",
                "relay to `box`: Connection refused",
            ),
            (
                "echo 'ssh: connect to host box port 22: Operation timed out' >&2; exit 255",
                "relay to `box`: Operation timed out",
            ),
            // SSH worked; nothing here says it didn't.
            (
                "echo 'zsh:1: command not found: shelbi' >&2; exit 127",
                "relay to `box`: zsh:1: command not found: shelbi",
            ),
            // It read our hello, then died.
            (
                "head -c 1 >/dev/null; echo 'the relay crashed' >&2; exit 1",
                "relay to `box`: the relay crashed",
            ),
        ] {
            assert_eq!(unreachable_reason(script), reason, "{script}");
        }
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn a_silent_relay_reads_as_it_always_has() {
        for script in ["exit 255", "exit 0", "echo >&2; exit 1"] {
            assert_eq!(unreachable_reason(script), "relay to `box` is unreachable", "{script}");
        }
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn a_relay_that_prints_a_lot_is_drained_to_its_last_line() {
        // Well past a pipe's buffer: undrained, it would never get to exit.
        assert_eq!(
            unreachable_reason("yes 'some noise on stderr' | head -n 40000 >&2; echo 'out of memory' >&2; exit 1"),
            "relay to `box`: out of memory"
        );
    }

    #[test]
    fn a_relay_that_cant_be_run_says_so() {
        let Err(failure) = RelayHandle::spawn(Command::new("/nonexistent/ssh")) else {
            panic!("nothing to run");
        };
        let reason = failure.relay_reason("box");
        assert!(reason.starts_with("relay to `box`: couldn't run /nonexistent/ssh: "), "{reason}");
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn a_relays_stderr_held_open_doesnt_hold_up_the_reason() {
        // A ControlMaster left behind keeps the pipe open after `ssh` exits.
        let script = "sleep 20 <&- >&- & echo 'Connection refused' >&2; exit 255";
        // Timed in here, once the home lock is held: other tests can hold it for longer than the limit.
        let (reason, took) = with_relay_script(script, |host| {
            let started = Instant::now();
            (probed_reason(host), started.elapsed())
        });
        assert_eq!(reason, "relay to `box`: Connection refused");
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    // Unix only: the relay is a `/bin/sh` stand-in for `ssh`, and a Windows hub runs no SSH.
    #[cfg(unix)]
    #[test]
    fn an_attach_and_an_operation_say_why_too() {
        with_relay_script("echo 'zsh:1: command not found: shelbi' >&2; exit 127", |host| {
            assert_eq!(
                attach(host, "p/ws/a").err(),
                Some(RemoteAttachError::Unreachable(
                    "SSH to box works, but Shelbi's connection to it didn't start: zsh:1: command not found: shelbi"
                        .into()
                ))
            );
            assert_eq!(
                send_text(host, "p/ws/a", "hi").unwrap_err().to_string(),
                "remote send-text on session `p/ws/a` (box): relay channel is unreachable: \
                 zsh:1: command not found: shelbi"
            );
        });
        with_relay_script("exit 255", |host| {
            assert_eq!(
                attach(host, "p/ws/a").err(),
                Some(RemoteAttachError::Unreachable("`box` is unreachable".into()))
            );
            assert_eq!(
                send_text(host, "p/ws/a", "hi").unwrap_err().to_string(),
                format!("remote send-text on session `p/ws/a` (box): {}", ClientError::RelayUnreachable)
            );
        });
    }

    fn rec(path: &str, version: &str, compatible: bool) -> shelbi_state::machine_state::MachineRecord {
        shelbi_state::machine_state::MachineRecord {
            path: path.to_string(),
            version: version.to_string(),
            compatible,
            source: shelbi_state::machine_state::SOURCE_PATH.to_string(),
            checked_at: chrono::Utc::now(),
            host: None,
        }
    }

    #[test]
    fn remote_session_new_argv_is_the_session_new_cli() {
        let spec = SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: "demo/ws/alice".into(),
            cwd: PathBuf::from("/home/u/wt/alice"),
            cols: 120,
            rows: 40,
            task: Some("t-7".into()),
            raw_output_log: false,
            child_argv: vec!["/bin/sh".into(), "-lc".into(), "exec claude".into()],
        };
        let argv = remote_session_new_argv("/home/u/.shelbi/bin/shelbi", &spec);
        assert_eq!(
            argv,
            vec![
                "/home/u/.shelbi/bin/shelbi",
                "session",
                "new",
                "--name",
                "demo/ws/alice",
                "--cwd",
                "/home/u/wt/alice",
                "--cols",
                "120",
                "--rows",
                "40",
                "--task",
                "t-7",
                "--",
                "/bin/sh",
                "-lc",
                "exec claude",
            ]
        );
    }

    #[test]
    fn remote_session_new_argv_omits_optional_flags() {
        let spec = SpawnSpec {
            env: Vec::new(),
            pane: None,
            name: "demo/orch".into(),
            cwd: PathBuf::from("/tmp"),
            cols: 80,
            rows: 24,
            task: None,
            raw_output_log: false,
            child_argv: vec!["codex".into()],
        };
        let argv = remote_session_new_argv("shelbi", &spec);
        assert!(!argv.iter().any(|a| a == "--task"));
        assert!(!argv.iter().any(|a| a == "--raw-log"));
        assert_eq!(argv.last().unwrap(), "codex");
    }

    #[test]
    fn resolve_remote_bin_requires_a_compatible_record() {
        let _g = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("SHELBI_HOME", home.path());

        // Nothing recorded → error names `shelbi machine setup <machine>`.
        let err = resolve_remote_bin("devbox").unwrap_err().to_string();
        assert!(err.contains("shelbi machine setup devbox"), "{err}");

        // Incompatible → same remedy, naming the version.
        shelbi_state::machine_state::save_machine_record(
            "devbox",
            Some(rec("/usr/bin/shelbi", "0.1.0", false)),
        )
        .unwrap();
        let err = resolve_remote_bin("devbox").unwrap_err().to_string();
        assert!(err.contains("shelbi machine setup devbox"), "{err}");
        assert!(err.contains("0.1.0"), "{err}");

        // Compatible → the recorded path.
        shelbi_state::machine_state::save_machine_record(
            "devbox",
            Some(rec("/home/u/.shelbi/bin/shelbi", "0.9.0", true)),
        )
        .unwrap();
        assert_eq!(
            resolve_remote_bin("devbox").unwrap(),
            "/home/u/.shelbi/bin/shelbi"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn relay_bin_falls_back_to_path_shelbi_without_a_record() {
        let _g = crate::test_lock::acquire();
        let home = tempfile::tempdir().unwrap();
        std::env::set_var("SHELBI_HOME", home.path());
        assert_eq!(
            relay_bin_for_host(&Host::Ssh { host: "unknown".into() }),
            "shelbi"
        );
        shelbi_state::machine_state::save_machine_record(
            "box",
            Some(rec("/opt/shelbi", "0.9.0", true)),
        )
        .unwrap();
        assert_eq!(
            relay_bin_for_host(&Host::Ssh { host: "box".into() }),
            "/opt/shelbi"
        );
        // A labelled machine's record, bound to its host, serves that host
        // (and only it).
        shelbi_state::machine_state::save_machine_record(
            "Build server",
            Some(shelbi_state::machine_state::MachineRecord {
                host: Some("build-server".into()),
                ..rec("/home/u/.shelbi/bin/shelbi", "0.9.0", true)
            }),
        )
        .unwrap();
        assert_eq!(
            relay_bin_for_host(&Host::Ssh { host: "build-server".into() }),
            "/home/u/.shelbi/bin/shelbi"
        );
        assert_eq!(relay_bin_for_host(&Host::Ssh { host: "build-2".into() }), "shelbi");
        std::env::remove_var("SHELBI_HOME");
    }

    /// A machine that is down without Tailscale saying so: every relay start
    /// fails, after `delay`, and is counted. `up` brings it back.
    struct DownSeam {
        starts: Mutex<usize>,
        delay: Duration,
        up: std::sync::atomic::AtomicBool,
        /// Its `ssh` starts, and then gives up before the relay says hello.
        vanishes: bool,
        far_ends: Mutex<Vec<shelbi_core::platform::ipc::UnixStream>>,
    }

    impl RemoteSsh for DownSeam {
        fn launch(&self, _: &Host, _: &str, _: &SpawnSpec) -> Result<()> {
            Err(Error::Other("no launches here".into()))
        }
        fn open_relay(&self, _: &Host, _: &str) -> std::result::Result<RelayHandle, ConnectionFailure> {
            *self.starts.lock().unwrap() += 1;
            std::thread::sleep(self.delay);
            if !self.up.load(std::sync::atomic::Ordering::SeqCst) && !self.vanishes {
                return Err(Error::Other("ssh: connect to host box port 22: Operation timed out".into()).into());
            }
            let (hub, far) = shelbi_core::platform::ipc::UnixStream::pair().unwrap();
            let channel = RelayChannel::new(Box::new(hub.try_clone().unwrap()), Box::new(hub)).unwrap();
            if self.vanishes {
                drop(far);
            } else {
                self.far_ends.lock().unwrap().push(far);
            }
            Ok(RelayHandle::new(channel, Box::new(())))
        }
    }

    fn down_seam(delay: Duration) -> Arc<DownSeam> {
        Arc::new(DownSeam {
            starts: Mutex::new(0),
            delay,
            up: std::sync::atomic::AtomicBool::new(false),
            vanishes: false,
            far_ends: Mutex::new(Vec::new()),
        })
    }

    #[test]
    fn a_relay_that_never_says_hello_waits_like_one_that_wont_start() {
        let _g = crate::test_lock::isolated_home();
        let seam = Arc::new(DownSeam {
            starts: Mutex::new(0),
            delay: Duration::ZERO,
            up: std::sync::atomic::AtomicBool::new(false),
            vanishes: true,
            far_ends: Mutex::new(Vec::new()),
        });
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };

        // It starts (as `ssh` does), and is gone before it says anything.
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(*seam.starts.lock().unwrap(), 1, "the retry after it died waits");
        for _ in 0..3 {
            assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        }
        assert_eq!(*seam.starts.lock().unwrap(), 1);
        assert!(waiting_failure("box").is_some());

        // Once the wait is over it is tried again, and fails again: a start
        // that `ssh` began isn't one that worked, so the next wait is longer.
        let wait = |failures: &HashMap<String, RelayFailure>| failures["box"].wait;
        let first = wait(&relay_failures().lock().unwrap());
        relay_failures().lock().unwrap().get_mut("box").unwrap().at -= first;
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(*seam.starts.lock().unwrap(), 2);
        assert_eq!(wait(&relay_failures().lock().unwrap()), first * 2);

        // A person's attach tries it now, once: the pane's own reconnects
        // space the tries after that.
        assert!(matches!(attach(&host, "p/ws/a"), Err(RemoteAttachError::Unreachable(_))));
        assert_eq!(*seam.starts.lock().unwrap(), 3);
        set_test_seam(None);
    }

    #[test]
    fn a_machine_that_is_down_is_tried_once_per_wait_by_every_poll_together() {
        let _g = crate::test_lock::isolated_home();
        let seam = down_seam(Duration::from_millis(200));
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };

        // Six workspace loops (two projects' worth) poll it at the same moment.
        let polls: Vec<_> = (0..6)
            .map(|i| {
                let host = host.clone();
                std::thread::spawn(move || probe(&host, &format!("p/ws/{i}")))
            })
            .collect();
        for poll in polls {
            assert!(matches!(poll.join().unwrap(), Liveness::Unreachable { .. }));
        }
        assert_eq!(*seam.starts.lock().unwrap(), 1, "one ssh between them");

        // And every poll until the wait is over says why, without an ssh.
        for _ in 0..5 {
            let Liveness::Unreachable { reason } = probe(&host, "p/ws/a") else { panic!("reachable") };
            assert!(reason.contains("Operation timed out"), "{reason}");
        }
        assert!(live_session_task(&host, "p/ws/a").is_none());
        assert_eq!(*seam.starts.lock().unwrap(), 1);

        // Someone opening one of its workspaces tries it now.
        assert!(attach(&host, "p/ws/a").is_err());
        assert_eq!(*seam.starts.lock().unwrap(), 2);
        set_test_seam(None);
    }

    #[test]
    fn a_machine_that_comes_back_is_used_and_its_wait_forgotten() {
        let _g = crate::test_lock::isolated_home();
        let seam = down_seam(Duration::ZERO);
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };

        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        seam.up.store(true, std::sync::atomic::Ordering::SeqCst);
        // Still waiting: it hasn't been tried.
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(*seam.starts.lock().unwrap(), 1);

        // Tailscale (or `try_host`) says it's back.
        retry_relay_now(&host);
        assert!(get_relay(&host, "shelbi").is_ok());
        assert_eq!(*seam.starts.lock().unwrap(), 2);
        assert!(relay_failures().lock().unwrap().is_empty(), "trying it now forgot the failures");
        assert!(get_relay(&host, "shelbi").is_ok());
        assert_eq!(*seam.starts.lock().unwrap(), 2, "and the relay is reused");
        set_test_seam(None);
    }

    #[test]
    fn a_pane_opened_for_a_person_tries_a_machine_the_polls_wait_on() {
        let _g = crate::test_lock::isolated_home();
        let seam = down_seam(Duration::from_millis(200));
        set_test_seam(Some(seam.clone()));
        let host = Host::Ssh { host: "box".into() };

        // A poll fails, and the polls wait.
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(*seam.starts.lock().unwrap(), 1);

        // Three panes reconnecting at once try it, with one start between them.
        let panes: Vec<_> = (0..3)
            .map(|i| {
                let host = host.clone();
                std::thread::spawn(move || open_stream(&host, &format!("p/ws/{i}")))
            })
            .collect();
        for pane in panes {
            assert!(matches!(pane.join().unwrap(), Err(RemoteAttachError::Unreachable(_))));
        }
        assert_eq!(*seam.starts.lock().unwrap(), 2, "one ssh for the panes");
        // Its failure is the polls' too: they still wait.
        assert!(matches!(probe(&host, "p/ws/a"), Liveness::Unreachable { .. }));
        assert_eq!(*seam.starts.lock().unwrap(), 2);

        // The machine is back: the pane's next try gets there at once, though
        // the polls' wait isn't over.
        seam.up.store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(waiting_failure("box").is_some());
        assert!(get_relay_for(&host, "shelbi", Asker::person()).is_ok());
        assert_eq!(*seam.starts.lock().unwrap(), 3, "the pane tried the machine");
        assert!(relay_cached(&host), "and its relay is up for everyone");
        set_test_seam(None);
    }

    #[test]
    fn the_wait_doubles_with_each_failure_and_stops_at_the_most() {
        let _g = crate::test_lock::isolated_home();
        let failure = ConnectionFailure::silent();
        let waits: Vec<Duration> = (0..6)
            .map(|_| {
                note_relay_failure("doubling", &failure);
                relay_failures().lock().unwrap()["doubling"].wait
            })
            .collect();
        let secs: Vec<u64> = waits.iter().map(Duration::as_secs).collect();
        assert_eq!(secs, [5, 10, 20, 30, 30, 30]);
        retry_relay_now(&Host::Ssh { host: "doubling".into() });
        assert!(waiting_failure("doubling").is_none());
    }
}
