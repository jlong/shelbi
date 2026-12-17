//! Turning a machine's Tailscale SSH server on or off so that it can't lock
//! its user out (`Plans/tailnet-machines.md`, section 10).
//!
//! `tailscale set --ssh` takes over port 22 on the machine's tailnet address.
//! If the tailnet's policy then doesn't let this computer in, nobody can sign in
//! to undo it, so **the machine has to undo it alone**. The change is a lease:
//!
//! 1. Over the connection that still works, the hub runs `shelbi
//!    __tailnet-lease start` there. It checks that the undo can run, and leaves
//!    a detached holder that listens on a random port of the machine's tailnet
//!    address ([`start`], [`hold`]).
//! 2. The hub talks to the holder straight over the tailnet ([`say`]), since
//!    port 22 may be shut from here on. [`Word::Hello`] proves that this works.
//!    Only then does [`Word::Change`] change anything.
//! 3. The holder changes it back after [`LEASE`] without a word. Each
//!    [`Word::Keep`] starts that time again, for [`MOST`] in all, so that someone
//!    can approve the sign-in in a browser.
//! 4. [`Word::Done`] ends the lease. The hub sends it through the new SSH
//!    connection, which proves that one works.
//!
//! **The holder makes the change itself,** not the hub over SSH: the connection
//! that would carry the answer is one the change can cut off. It also changes it
//! back when it is told to end, as when the machine shuts down.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::cli::{self, MacBuild};
use super::{Backend, Status};

/// How long the holder goes without a word before it changes things back.
pub const LEASE: Duration = Duration::from_secs(60);
/// The longest it waits in all, however often it's told to.
pub const MOST: Duration = Duration::from_secs(600);
/// How long one `tailscale set` may take.
const SET_DEADLINE: Duration = Duration::from_secs(15);
/// How long a word may take to arrive, once something connected.
const WORD_DEADLINE: Duration = Duration::from_secs(5);
/// How long to go on trying to change it back. Nothing else can.
const UNDO_FOR: Duration = Duration::from_secs(3600);
/// How many connections are read at once. Only the hub's are expected.
const CONNECTIONS: usize = 32;
/// The hidden command this module is, on the machine.
pub const COMMAND: &str = "__tailnet-lease";

/// Which way the machine's Tailscale SSH server is turned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Turn {
    On,
    Off,
}

impl Turn {
    pub fn is_on(self) -> bool {
        self == Turn::On
    }
}

/// What the hub asks [`start`] for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Request {
    pub turn: Turn,
    /// Proves that a word is this hub's. Sent over SSH, and good for one lease.
    pub token: String,
    lease_ms: u64,
    most_ms: u64,
    /// The port SSH servers are on.
    ssh_port: u16,
}

impl Request {
    /// A request with a token of its own. `lease` and `most` are only ever
    /// shorter than [`LEASE`] and [`MOST`], and `ssh_port` other than 22, in
    /// tests.
    pub fn new(turn: Turn, lease: Duration, most: Duration, ssh_port: u16) -> io::Result<Request> {
        let mut random = [0u8; 32];
        std::fs::File::open("/dev/urandom")?.read_exact(&mut random)?;
        let token = random.iter().map(|b| format!("{b:02x}")).collect();
        let ms = |d: Duration| d.as_millis() as u64;
        Ok(Request { turn, token, lease_ms: ms(lease), most_ms: ms(most), ssh_port })
    }
}

/// What `shelbi __tailnet-lease` answers, as the last line it prints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case")]
pub enum Answer {
    /// What [`look`] saw: whose account this is, and whether the server is on.
    Seen { user: String, serves: bool },
    /// A holder listens here.
    Ready { address: SocketAddr },
    Cannot(Cannot),
}

/// Why a machine can't make the change, or couldn't undo it. Nothing was
/// changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "why", rename_all = "kebab-case")]
pub enum Cannot {
    /// It has no `tailscale`.
    NoTailscale,
    /// "Use Tailscale for machine status" is off in its own Shelbi.
    SetOff,
    /// Its Tailscale is stopped or logged out.
    NotRunning,
    /// It runs one of the Mac apps, which can't be a Tailscale SSH server.
    MacApp,
    /// It already is the way it was asked to be.
    Already,
    /// This user may not change Tailscale's settings there without `sudo`.
    NeedsSudo,
    /// Its own SSH server doesn't answer, so there'd be no way in without
    /// Tailscale's.
    NoSshServer,
    /// Another computer is making the change now.
    UnderWay,
    Failed { said: String },
    #[serde(other)]
    Other,
}

/// What the hub says to a holder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Word {
    /// Are you there? Changes nothing.
    Hello,
    /// Make the change. The lease starts.
    Change,
    /// Someone still has to approve the sign-in. The time without a word
    /// starts again.
    Keep,
    /// Change it back now.
    Undo,
    /// The new connection works. Leave it changed.
    Done,
}

/// What a holder answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "is", rename_all = "kebab-case")]
pub enum Reply {
    Ok,
    /// `tailscale` wouldn't, and nothing was changed.
    Failed { said: String },
    /// It's back as it was.
    Undone,
    #[serde(other)]
    Other,
}

/// A word on its way to a holder, with what proves it's the hub's.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub token: String,
    pub word: Word,
}

/// A [`Message`] for the holder at `address`, for a `shelbi __tailnet-lease say`
/// on the same machine to pass on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Passed {
    pub address: SocketAddr,
    pub message: Message,
}

/// The last line of `printed` that reads as a `T`. A login shell can print
/// before it.
pub fn last_answer<T: DeserializeOwned>(printed: &str) -> Option<T> {
    printed.lines().rev().find_map(|line| serde_json::from_str(line.trim()).ok())
}

// ---------------------------------------------------------------------------
// On the machine: before the change

/// The `tailscale` that can be a Tailscale SSH server here, and its status.
fn tailscale_here() -> Result<(PathBuf, Status), Cannot> {
    if !super::is_enabled() {
        return Err(Cannot::SetOff);
    }
    let cli = cli::find().ok_or(Cannot::NoTailscale)?;
    // Before it runs: running a Mac app's CLI can start the app.
    if cli::mac_build(&cli) != MacBuild::None {
        return Err(Cannot::MacApp);
    }
    let failed = |said: String| Cannot::Failed { said };
    let json = cli::status_json(&cli).map_err(|e| failed(format!("tailscale {e}")))?;
    let status = Status::parse(&json).map_err(failed)?;
    if status.backend != Backend::Running {
        return Err(Cannot::NotRunning);
    }
    Ok((cli, status))
}

/// What this machine is, as far as turning its Tailscale SSH server on or off
/// goes. It only reads.
pub fn look() -> Answer {
    let seen = || {
        let (cli, _) = tailscale_here()?;
        let serves = serves_ssh(&cli)?;
        Ok(Answer::Seen { user: user_name(), serves })
    };
    seen().unwrap_or_else(Answer::Cannot)
}

fn serves_ssh(cli: &Path) -> Result<bool, Cannot> {
    let said = "tailscale didn't say whether its SSH server is on".to_string();
    cli::serves_ssh(cli).ok_or(Cannot::Failed { said })
}

#[cfg(windows)]
fn user_name() -> String {
    std::env::var("USERNAME").unwrap_or_default()
}

#[cfg(unix)]
fn user_name() -> String {
    // SAFETY: `getpwuid` returns null or a record that stays valid until the
    // next call, and nothing else in this short-lived process makes one.
    let name = unsafe {
        let entry = libc::getpwuid(libc::geteuid());
        (!entry.is_null()).then(|| std::ffi::CStr::from_ptr((*entry).pw_name).to_string_lossy().into_owned())
    };
    name.or_else(|| std::env::var("USER").ok()).unwrap_or_default()
}

/// Make sure that the change can be made here and undone, without making it.
/// Returns where a holder would listen.
fn check(request: &Request) -> Result<(PathBuf, IpAddr), Cannot> {
    let (cli, status) = tailscale_here()?;
    if serves_ssh(&cli)? == request.turn.is_on() {
        return Err(Cannot::Already);
    }
    let address = status.me.iter().flat_map(|me| &me.ips).find(|ip| ip.is_ipv4()).copied();
    let address = address.ok_or(Cannot::NotRunning)?;
    // Setting it to what it already is changes nothing, and takes the same
    // rights as the undo. Should that be wrong by now, `tailscale` refuses to
    // cut off the connection this runs over.
    cli::set_ssh(&cli, !request.turn.is_on(), false, SET_DEADLINE).map_err(refusal)?;
    // Tailscale answers on this address only for other machines. Here the
    // machine's own server does, which is the one to fall back to.
    let answers = |ip: IpAddr| has_own_ssh_server(SocketAddr::new(ip, request.ssh_port));
    if !answers(address) && !answers(Ipv4Addr::LOCALHOST.into()) {
        return Err(Cannot::NoSshServer);
    }
    Ok((cli, address))
}

/// Why `tailscale set` wouldn't, from what it said.
fn refusal(said: String) -> Cannot {
    let text = said.to_ascii_lowercase();
    if ["access denied", "sudo tailscale", "permission denied"].iter().any(|why| text.contains(why)) {
        return Cannot::NeedsSudo;
    }
    Cannot::Failed { said }
}

/// Whether an SSH server that isn't Tailscale's greets a connection to `at`.
fn has_own_ssh_server(at: SocketAddr) -> bool {
    let greeting = || {
        let stream = TcpStream::connect_timeout(&at, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut line = String::new();
        BufReader::new(stream.take(256)).read_line(&mut line)?;
        Ok::<_, io::Error>(line)
    };
    greeting().is_ok_and(|line| line.starts_with("SSH-") && !line.contains("Tailscale"))
}

/// Check that the change can be undone here, and leave a holder behind, running
/// `shelbi` (this binary) as [`hold`]. It changes nothing yet.
pub fn start(request: &Request, shelbi: &Path) -> Answer {
    let failed = |said: String| Cannot::Failed { said };
    let started = || {
        let (cli, address) = check(request)?;
        let held = serde_json::to_vec(&Held { request: request.clone(), cli, address });
        let held = held.map_err(|e| failed(e.to_string()))?;
        leave(shelbi, &held).map_err(|e| failed(format!("the undo couldn't be started: {e}")))
    };
    started().unwrap_or_else(Answer::Cannot)
}

/// Start a holder that outlives this process and its connection, and return
/// what it says first. Not on Windows yet: the holder must outlive the SSH
/// session that starts it, which needs a detached spawn and an undo there.
#[cfg(windows)]
fn leave(_shelbi: &Path, _held: &[u8]) -> io::Result<Answer> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "a Windows machine can't turn its Tailscale SSH server on or off from Shelbi yet"))
}

#[cfg(unix)]
fn leave(shelbi: &Path, held: &[u8]) -> io::Result<Answer> {
    use std::os::unix::process::CommandExt;

    let mut command = shelbi_core::platform::command(shelbi);
    command.args([COMMAND, "hold"]).current_dir("/");
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    // SAFETY: `setsid` is async-signal-safe and touches no memory.
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    let mut child = command.spawn()?;
    child.stdin.take().expect("stdin is piped").write_all(held)?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let (tx, first) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = tx.send(line);
    });
    let line = first.recv_timeout(Duration::from_secs(10)).unwrap_or_default();
    last_answer(&line).ok_or_else(|| {
        let _ = child.kill();
        let _ = child.wait();
        io::Error::other("it didn't answer")
    })
}

// ---------------------------------------------------------------------------
// On the machine: the holder

/// What [`start`] tells the holder.
#[derive(Serialize, Deserialize)]
struct Held {
    request: Request,
    cli: PathBuf,
    address: IpAddr,
}

/// The time a holder has left.
#[derive(Debug, Clone, Copy)]
struct Lease {
    lease: Duration,
    most: Duration,
    since: Instant,
    heard: Instant,
}

impl Lease {
    fn new(request: &Request, now: Instant) -> Lease {
        let ms = Duration::from_millis;
        Lease { lease: ms(request.lease_ms).min(LEASE), most: ms(request.most_ms).min(MOST), since: now, heard: now }
    }

    fn ends(&self) -> Instant {
        (self.heard + self.lease).min(self.since + self.most)
    }
}

/// Set when the process is told to end.
static TOLD_TO_END: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
extern "C" fn told_to_end(_: libc::c_int) {
    TOLD_TO_END.store(true, Ordering::SeqCst);
}

/// Be the holder that [`start`] left: read what it says from `stdin`, print an
/// [`Answer`], and return once the lease is over.
pub fn hold(stdin: impl Read) -> io::Result<()> {
    let held: Held = serde_json::from_reader(stdin)?;
    // Before anything is changed, so that being told to end always undoes it.
    #[cfg(unix)]
    for signal in [libc::SIGTERM, libc::SIGINT] {
        // SAFETY: the handler only stores an atomic.
        unsafe { libc::signal(signal, told_to_end as *const () as libc::sighandler_t) };
    }
    // SAFETY: as above, with no handler at all.
    #[cfg(unix)]
    unsafe { libc::signal(libc::SIGHUP, libc::SIG_IGN) };

    let answer = |answer: &Answer| {
        println!("{}", serde_json::to_string(answer).expect("an answer is JSON"));
        // Whoever started this waits for the end of its output.
        #[cfg(unix)]
        {
            let null = std::fs::OpenOptions::new().write(true).open("/dev/null")?;
            use std::os::fd::AsRawFd;
            // SAFETY: both are open descriptors of this process.
            unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) };
        }
        Ok::<_, io::Error>(())
    };
    let lock = crate::ssh_control_dir().map(|dir| dir.join("tailnet-lease.lock"));
    let _lock = match lock.and_then(|path| crate::try_acquire_file_lock_exclusive(&path)) {
        Ok(Some(lock)) => lock,
        Ok(None) => return answer(&Answer::Cannot(Cannot::UnderWay)),
        Err(e) => return answer(&Answer::Cannot(Cannot::Failed { said: e.to_string() })),
    };
    let listener = match TcpListener::bind((held.address, 0)) {
        Ok(listener) => listener,
        Err(e) => return answer(&Answer::Cannot(Cannot::Failed { said: e.to_string() })),
    };
    answer(&Answer::Ready { address: listener.local_addr()? })?;

    let words = listen(listener, held.request.token.clone());
    let set = |on: bool| cli::set_ssh(&held.cli, on, true, SET_DEADLINE);
    run(&held.request, &words, &set, &TOLD_TO_END);
    Ok(())
}

/// A word that proved to be the hub's, and where to answer it.
type Heard = (Word, TcpStream);

fn listen(listener: TcpListener, token: String) -> mpsc::Receiver<Heard> {
    let (tx, words) = mpsc::channel();
    let reading = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if reading.load(Ordering::SeqCst) >= CONNECTIONS {
                continue;
            }
            reading.fetch_add(1, Ordering::SeqCst);
            let (tx, token, reading) = (tx.clone(), token.clone(), reading.clone());
            std::thread::spawn(move || {
                if let Some(word) = read_word(&stream, &token) {
                    let _ = tx.send((word, stream));
                }
                reading.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    words
}

/// The word on `stream`, if it comes in time and with the right token.
fn read_word(stream: &TcpStream, token: &str) -> Option<Word> {
    stream.set_read_timeout(Some(WORD_DEADLINE)).ok()?;
    stream.set_write_timeout(Some(WORD_DEADLINE)).ok()?;
    let mut line = String::new();
    BufReader::new(stream.take(1024)).read_line(&mut line).ok()?;
    let message: Message = serde_json::from_str(&line).ok()?;
    is_same_token(&message.token, token).then_some(message.word)
}

/// Compares every byte, so that the time it takes says nothing about where they
/// differ.
fn is_same_token(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |diff, (a, b)| diff | (a ^ b)) == 0
}

/// Hold the lease until it's done or over. `set` turns the server on or off.
fn run(
    request: &Request,
    words: &mpsc::Receiver<Heard>,
    set: &dyn Fn(bool) -> Result<(), String>,
    told_to_end: &AtomicBool,
) {
    let turn = request.turn.is_on();
    let mut lease = Lease::new(request, Instant::now());
    let mut changed = false;
    let reply = |mut stream: TcpStream, reply: Reply| {
        let line = serde_json::to_string(&reply).expect("a reply is JSON");
        let _ = writeln!(stream, "{line}");
    };
    loop {
        let left = lease.ends().saturating_duration_since(Instant::now());
        if left.is_zero() || told_to_end.load(Ordering::SeqCst) {
            break;
        }
        let Ok((word, stream)) = words.recv_timeout(left.min(Duration::from_millis(100))) else {
            continue;
        };
        match word {
            Word::Hello => reply(stream, Reply::Ok),
            Word::Change if changed => reply(stream, Reply::Ok),
            Word::Change => {
                let now = Instant::now();
                (lease.since, lease.heard) = (now, now);
                match set(turn) {
                    Ok(()) => {
                        changed = true;
                        reply(stream, Reply::Ok);
                    }
                    Err(said) => {
                        // One that was killed may have done it all the same.
                        undo(turn, set);
                        return reply(stream, Reply::Failed { said });
                    }
                }
            }
            Word::Keep => {
                lease.heard = Instant::now();
                reply(stream, Reply::Ok);
            }
            Word::Undo => {
                if changed {
                    undo(turn, set);
                }
                return reply(stream, Reply::Undone);
            }
            Word::Done => return reply(stream, Reply::Ok),
        }
    }
    if changed {
        undo(turn, set);
    }
}

/// Change it back, however many tries that takes.
fn undo(turn: bool, set: &dyn Fn(bool) -> Result<(), String>) {
    let started = Instant::now();
    let mut wait = Duration::from_millis(500);
    while let Err(e) = set(!turn) {
        tracing::warn!("Tailscale SSH couldn't be changed back: {e}");
        if started.elapsed() > UNDO_FOR {
            return;
        }
        std::thread::sleep(wait);
        wait = (wait * 2).min(Duration::from_secs(10));
    }
}

// ---------------------------------------------------------------------------
// Talking to it

/// Say `word` to the holder at `address` and return what it answers, within
/// `deadline`. An error is no answer, which can also mean that it's gone.
/// [`io::ErrorKind::TimedOut`] is that nothing got through to it.
pub fn say(address: SocketAddr, message: &Message, deadline: Duration) -> io::Result<Reply> {
    let until = Instant::now() + deadline;
    let mut stream = TcpStream::connect_timeout(&address, deadline.min(WORD_DEADLINE))?;
    // A timeout of zero is an error.
    let left = || until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
    stream.set_write_timeout(Some(left()))?;
    writeln!(stream, "{}", serde_json::to_string(message)?)?;
    stream.set_read_timeout(Some(left()))?;
    let mut line = String::new();
    BufReader::new(stream.take(64 * 1024)).read_line(&mut line)?;
    if line.is_empty() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_str(&line)?)
}

/// How long [`say`] gives a word that changes nothing, and one that has
/// `tailscale` run.
pub fn deadline_for(word: Word) -> Duration {
    match word {
        Word::Hello | Word::Keep | Word::Done => Duration::from_secs(5),
        // The change, and then the undo if it failed.
        Word::Change | Word::Undo => SET_DEADLINE * 2 + Duration::from_secs(2),
    }
}

#[cfg(test)]
#[path = "tests/lease.rs"]
mod tests;
