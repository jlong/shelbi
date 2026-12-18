//! Turning a machine's own Tailscale SSH server on or off: the hub's side of
//! [`shelbi_state::tailnet::lease`] (`Plans/tailnet-machines.md`, section 10).
//!
//! **Only call [`turn`] after the user agreed to it, for this machine.** It runs
//! `tailscale set` there, which is the one thing Shelbi ever changes about
//! Tailscale.
//!
//! The change can lock this computer out, so nothing is changed unless all of
//! this holds: no worker runs on the machine, for any hub, and none can start
//! until this is over; the machine can undo the change by itself; and the hub
//! gets through to whatever will undo it without using SSH. Then the machine is
//! signed in to the new way, and unless that works, the change is undone.
//! Where the undo can't run, Shelbi changes nothing and gives the steps
//! ([`Stopped::steps`]).

use std::io;
use std::net::SocketAddr;
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

use shelbi_app::launch::setup::SetupKind;
use shelbi_app::settings::tailscale_ssh::{Again, Failed};
use shelbi_core::Host;
use shelbi_ssh::failure::{classify_failure, ConnectionFailure, FailedPart};
use shelbi_state::tailnet::lease::{self, Answer, Cannot, Message, Passed, Reply, Request, Word};
use shelbi_state::tailnet::policy::{self, Suggestion};
use shelbi_state::tailnet::ssh::{self, Connection, WhyNot};
use shelbi_state::tailnet::{self, Peer, PeerState};

pub use shelbi_app::settings::tailscale_ssh::{Progress, Step};
pub use shelbi_state::tailnet::lease::Turn;

use super::{hold_idle, ready_forward, Busy, Idle, Reach};
use crate::remote_session;

/// Why the machine isn't turned the way it was asked to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Why {
    Cancelled,
    /// This computer has no Tailscale right now, or doesn't use it.
    NoTailscaleHere,
    /// The host isn't a machine on the tailnet.
    NotOnTailnet,
    Offline,
    /// The SSH config leads to another server on the machine than the one
    /// Tailscale would answer with.
    OtherServer,
    /// To turn off what Shelbi didn't turn on.
    NotOurs,
    /// A worker runs there.
    Busy(Busy),
    /// SSH didn't connect the old way, so nothing could be asked.
    NoConnection(String),
    NoShelbi,
    /// Its Shelbi can't do this yet.
    OldShelbi,
    /// Why the machine itself can't.
    Cannot(Cannot),
    /// Tailscale has no SSH server for that kind of machine, in its own words.
    Unsupported(String),
    /// What would undo it can't be reached over the tailnet.
    NoUndo,
    /// The tailnet's policy doesn't let this computer sign in.
    Refused(String),
    /// Nobody approved the sign-in in time.
    NotApproved,
    /// Signing in the new way failed in some other way, as `ssh` says.
    NoSignIn(String),
    /// Tailscale didn't show this computer the change in time.
    NotShown,
    /// The user turned it on there, and Tailscale doesn't show it.
    NotOnYet,
    /// The machine undid it before the sign-in worked.
    TooLate,
    Failed(String),
}

/// What the machine is like now that it stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Now {
    NothingChanged,
    /// It was changed, and is back as it was.
    ChangedBack,
    /// It was changed, and Shelbi can't tell whether the machine undid it.
    Unknown,
}

/// The machine isn't turned the way it was asked to be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stopped {
    pub turn: Turn,
    /// What the machine is called.
    pub name: String,
    pub why: Why,
    pub now: Now,
    /// The rule the tailnet's policy needs, when that is what is missing or the
    /// first of the [`steps`](Stopped::steps).
    pub policy: Option<Suggestion>,
}

const ON_BY_HAND: &str = "sudo tailscale set --ssh";
const OFF_BY_HAND: &str = "sudo tailscale set --ssh=false";

impl Stopped {
    /// What happened, for the user.
    pub fn message(&self) -> String {
        let after = match self.now {
            Now::NothingChanged => None,
            Now::ChangedBack => Some(match self.turn {
                Turn::On => format!("{} turned Tailscale SSH back off.", self.name),
                Turn::Off => format!("{} turned Tailscale SSH back on.", self.name),
            }),
            Now::Unknown => Some(match self.turn {
                Turn::On => format!("Shelbi can't tell whether {} turned Tailscale SSH back off.", self.name),
                Turn::Off => format!("Shelbi can't tell whether {} turned Tailscale SSH back on.", self.name),
            }),
        };
        let why = self.why_sentence();
        [Some(why), after].into_iter().flatten().collect::<Vec<_>>().join(" ")
    }

    fn why_sentence(&self) -> String {
        let name = &self.name;
        let (on_off, this) = match self.turn {
            Turn::On => ("on", "Turn this on"),
            Turn::Off => ("off", "Turn this off"),
        };
        match &self.why {
            Why::Cancelled => "Cancelled.".into(),
            Why::NoTailscaleHere => "Tailscale isn't running on this computer.".into(),
            Why::NotOnTailnet => format!("{name} isn't a machine on your tailnet."),
            Why::Offline => format!("{name} is offline. {this} when it's back."),
            Why::OtherServer => format!(
                "Your SSH config connects to {name} on a port or host key of its own, which Tailscale SSH doesn't \
                 answer."
            ),
            Why::NotOurs => format!("Shelbi didn't turn on Tailscale SSH on {name}, so it doesn't turn it off."),
            Why::Busy(busy) => busy.refusal(name, this),
            Why::NoConnection(line) => format!("Shelbi couldn't connect to {name}: {line}."),
            Why::NoShelbi => {
                format!("Shelbi isn't installed on {name}, so nothing there could undo this. Set it up first.")
            }
            Why::OldShelbi => format!("The Shelbi on {name} is too old to undo this. Update it first."),
            Why::Cannot(cannot) => self.cannot_sentence(cannot),
            Why::Unsupported(said) => format!("{name} can't accept Tailscale SSH. Tailscale says: {said}"),
            Why::NoUndo => format!(
                "Shelbi can reach {name} only over SSH, so it couldn't tell {name} to undo this. A firewall there or \
                 your tailnet policy may allow only port 22."
            ),
            Why::Refused(_) => format!("Your tailnet policy doesn't let this computer sign in to {name}."),
            Why::NotApproved => "Nobody approved the sign-in on Tailscale in time.".into(),
            Why::NoSignIn(line) => format!("Shelbi couldn't sign in to {name} with Tailscale SSH {on_off}: {line}."),
            Why::NotShown => format!("Tailscale didn't say in time that Tailscale SSH is on at {name}."),
            Why::NotOnYet => format!("Tailscale doesn't say that Tailscale SSH is on at {name}."),
            Why::TooLate => format!("{name} heard nothing from Shelbi for too long."),
            Why::Failed(said) => format!("Tailscale SSH couldn't be turned {on_off} on {name}: {said}"),
        }
    }

    fn cannot_sentence(&self, cannot: &Cannot) -> String {
        let name = &self.name;
        match cannot {
            Cannot::NoTailscale => format!("Shelbi didn't find Tailscale on {name}."),
            Cannot::SetOff => format!("Shelbi on {name} is set not to use Tailscale."),
            Cannot::NotRunning => format!("Tailscale isn't running on {name}."),
            Cannot::MacApp => format!(
                "{name} uses the Tailscale app, which can't accept Tailscale SSH. Shelbi keeps using your SSH keys."
            ),
            Cannot::Already => format!("{name} was just changed by someone else. Try again."),
            Cannot::NeedsSudo => format!(
                "Changing Tailscale's settings on {name} needs sudo. The undo would too, with nobody there to type a \
                 password."
            ),
            Cannot::NoSshServer => format!(
                "{name}'s own SSH server doesn't answer, so without Tailscale SSH there would be no way in."
            ),
            Cannot::UnderWay => format!("Another computer is changing Tailscale SSH on {name} now."),
            Cannot::Failed { said } => format!("{name} couldn't make sure that it can undo this: {said}"),
            Cannot::Other => format!("{name} couldn't make sure that it can undo this."),
        }
    }

    /// Whether setting up or updating Shelbi on the machine is what to offer
    /// first.
    pub fn offers_setup(&self) -> bool {
        matches!(self.why, Why::NoShelbi | Why::OldShelbi)
    }

    /// What the user can do by hand, in the safe order: where Shelbi changed
    /// nothing because the machine couldn't undo it, and where it can't tell
    /// what the machine did. `check` is how the user has Shelbi try to sign in
    /// after that: "Press Check Again".
    pub fn steps(&self, check: &str) -> Vec<Step> {
        let step = |text: String, copy| Step { text, copy: Some(copy) };
        let at_it = |copy| {
            let back = if copy == OFF_BY_HAND { "off" } else { "on" };
            step(format!("At {} itself, run this to turn it back {back}.", self.name), copy)
        };
        match (self.now, self.turn) {
            (Now::Unknown, Turn::On) => return vec![at_it(OFF_BY_HAND)],
            (Now::Unknown, Turn::Off) => return vec![at_it(ON_BY_HAND)],
            // It was on before Shelbi looked.
            (Now::NothingChanged, Turn::On) if matches!(self.why, Why::Refused(_) | Why::NoSignIn(_)) => {
                return vec![at_it(OFF_BY_HAND)];
            }
            _ if !self.is_for_steps() => return Vec::new(),
            _ => {}
        }
        let name = &self.name;
        let no_undo = "There's no automatic undo this way, so don't do it from far away.";
        let by_hand = format!("At {name} itself, or over a connection that isn't Tailscale, run this.");
        match self.turn {
            Turn::On => vec![
                Step { text: "Add the rule to your tailnet policy first.".into(), copy: None },
                step(by_hand, ON_BY_HAND),
                step(
                    format!("{check}. If Shelbi can't sign in, run this at {name}. {no_undo}"),
                    OFF_BY_HAND,
                ),
            ],
            Turn::Off => vec![
                Step { text: format!("Make sure that your SSH key is on {name}."), copy: None },
                step(format!("{by_hand} {no_undo}"), OFF_BY_HAND),
            ],
        }
    }

    /// The change itself could work. Only its undo couldn't.
    fn is_for_steps(&self) -> bool {
        let can_by_hand = match &self.why {
            Why::NoUndo | Why::NoShelbi | Why::OldShelbi | Why::NotOnYet => true,
            Why::Cannot(cannot) => matches!(
                cannot,
                Cannot::NeedsSudo | Cannot::SetOff | Cannot::NoSshServer | Cannot::Failed { .. } | Cannot::Other
            ),
            _ => false,
        };
        can_by_hand && self.now == Now::NothingChanged
    }

    /// What can come after this.
    pub fn again(&self) -> Again {
        match &self.why {
            Why::NotOnTailnet | Why::OtherServer | Why::NotOurs | Why::Unsupported(_) => Again::No,
            Why::Cannot(Cannot::MacApp) => Again::No,
            // The machine is the user's to change. Only the sign-in is left.
            _ if self.turn.is_on() && !self.steps("").is_empty() => Again::Check,
            _ => Again::Try,
        }
    }

    /// For the dialog that asked for it. `check` is as in [`Stopped::steps`].
    pub fn into_failed(self, check: &str) -> Failed {
        let update = || SetupKind::Update { from: String::new() };
        Failed {
            message: self.message(),
            steps: self.steps(check),
            again: self.again(),
            setup: match self.why {
                Why::NoShelbi => Some(SetupKind::Install),
                Why::OldShelbi => Some(update()),
                _ => None,
            },
            policy: self.policy.map(Box::new),
        }
    }
}

/// The times that go into a change.
#[derive(Debug, Clone)]
pub struct Timing {
    pub lease: Duration,
    pub most: Duration,
    /// How often the machine is told to keep waiting for an approval.
    pub keep: Duration,
    /// How long Tailscale gets to show this computer the change.
    pub shown: Duration,
    /// How long the new sign-in gets to work, not counting an approval.
    pub sign_in: Duration,
    pub one_try: Duration,
    /// Between tries, and between looks at anything else.
    pub again: Duration,
    /// The refusals in a row that count. One can come from a machine that
    /// hasn't got the policy's SSH rules yet, as it asks for them only now.
    pub refusals: u32,
    pub ssh_port: u16,
}

impl Default for Timing {
    fn default() -> Timing {
        Timing {
            lease: lease::LEASE,
            most: lease::MOST,
            keep: Duration::from_secs(15),
            shown: Duration::from_secs(30),
            sign_in: Duration::from_secs(30),
            one_try: Duration::from_secs(10),
            again: Duration::from_secs(1),
            refusals: 3,
            ssh_port: 22,
        }
    }
}

/// Turn the Tailscale SSH server of the machine `host` is, called `name`, on or
/// off, and have Shelbi sign in to it that way from then on.
///
/// It blocks, mostly under a minute, but for as long as ten when someone has to
/// approve the sign-in. `cancel` undoes it. `tell` hears how far it is.
///
/// **The user has to have agreed to this, for this machine.** Where the server
/// is already on, turning it on changes nothing there and only tries to sign in.
pub fn turn(
    host: &str,
    name: &str,
    turn: Turn,
    tell: &dyn Fn(Progress),
    cancel: &AtomicBool,
) -> Result<(), Box<Stopped>> {
    // A change that never ended, as when its command was killed, can leave
    // connections going the way the machine has since undone.
    super::settle_before_connecting(host);
    turn_with(&Timing::default(), host, name, turn, tell, cancel)
}

/// Sign in with Tailscale SSH to the machine `host` is, called `name`, after the
/// user turned it on there by hand, and have Shelbi do so from then on. It
/// changes nothing on the machine, and needs no Shelbi there.
pub fn check(host: &str, name: &str, tell: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), Box<Stopped>> {
    super::settle_before_connecting(host);
    check_with(&Timing::default(), host, name, tell, cancel)
}

/// [`check`], for a test that can't take as long.
#[doc(hidden)]
pub fn check_with(
    timing: &Timing,
    host: &str,
    name: &str,
    tell: &dyn Fn(Progress),
    cancel: &AtomicBool,
) -> Result<(), Box<Stopped>> {
    Change::new(timing, host, Turn::On, tell, cancel).end(name, Change::check)
}

/// [`turn`], for a test that can't take as long.
#[doc(hidden)]
pub fn turn_with(
    timing: &Timing,
    host: &str,
    name: &str,
    turn: Turn,
    tell: &dyn Fn(Progress),
    cancel: &AtomicBool,
) -> Result<(), Box<Stopped>> {
    Change::new(timing, host, turn, tell, cancel).end(name, Change::run)
}

/// One change of one machine.
struct Change<'a> {
    timing: &'a Timing,
    host: &'a str,
    ssh: Host,
    turn: Turn,
    tell: &'a dyn Fn(Progress),
    cancel: &'a AtomicBool,
    /// The machine, once that is known.
    peer: Option<Peer>,
    /// Whose account Shelbi uses there, once that is known.
    user: Option<String>,
}

/// The holder of a machine's lease.
struct Holder {
    address: SocketAddr,
    token: String,
}

impl Holder {
    fn message(&self, word: Word) -> Message {
        Message { token: self.token.clone(), word }
    }

    fn say(&self, word: Word) -> io::Result<Reply> {
        lease::say(self.address, &self.message(word), lease::deadline_for(word))
    }
}

type Ended<T> = Result<T, (Why, Now)>;

fn unchanged(why: Why) -> (Why, Now) {
    (why, Now::NothingChanged)
}

impl<'a> Change<'a> {
    fn new(
        timing: &'a Timing,
        host: &'a str,
        turn: Turn,
        tell: &'a dyn Fn(Progress),
        cancel: &'a AtomicBool,
    ) -> Change<'a> {
        let ssh = Host::Ssh { host: host.to_string() };
        Change { timing, host, ssh, turn, tell, cancel, peer: None, user: None }
    }

    /// Run `what`, and where that didn't work, say what would.
    fn end(mut self, name: &str, what: impl FnOnce(&mut Self) -> Ended<()>) -> Result<(), Box<Stopped>> {
        what(&mut self).map_err(|(why, now)| {
            let turn = self.turn;
            // Not `info`, which a command prints above what it tells the user.
            tracing::debug!(host = self.host, ?turn, ?why, ?now, "Tailscale SSH wasn't changed");
            let mut stopped = Stopped { turn, name: name.to_string(), why, now, policy: None };
            if turn.is_on() && (matches!(stopped.why, Why::Refused(_)) || stopped.is_for_steps()) {
                stopped.policy = self.policy();
            }
            Box::new(stopped)
        })
    }

    /// Only the sign-in, where the user made the change.
    fn check(&mut self) -> Ended<()> {
        (self.tell)(Progress::Checking);
        let peer = self.find_peer().map_err(unchanged)?;
        self.peer = Some(peer.clone());
        // It may have been turned on just now.
        if !self.wait_until_shown(true, self.timing.one_try) {
            return Err(unchanged(if self.is_cancelled() { Why::Cancelled } else { Why::NotOnYet }));
        }
        self.as_it_is(&peer).map_err(unchanged)
    }

    fn run(&mut self) -> Ended<()> {
        (self.tell)(Progress::Checking);
        let peer = self.find_peer().map_err(unchanged)?;
        self.peer = Some(peer.clone());
        let serves = self.look().map_err(unchanged)?;
        if serves == self.turn.is_on() {
            return self.as_it_is(&peer).map_err(unchanged);
        }
        // For as long as this runs.
        let _idle = self.hold_idle(Reach::Everyone).map_err(unchanged)?;
        let holder = self.start(&peer).map_err(unchanged)?;
        if self.is_cancelled() {
            let _ = holder.say(Word::Undo);
            return Err(unchanged(Why::Cancelled));
        }

        (self.tell)(Progress::Changing);
        let before = ssh::in_force(self.host);
        let changed = match holder.say(Word::Change) {
            Ok(Reply::Ok) => self.sign_in_again(&peer, Some(&holder)),
            Ok(Reply::Failed { said }) => return Err(unchanged(self.not_changed(said))),
            Ok(_) => Err(Why::Failed("it didn't say what it did".into())),
            // It may have done it.
            Err(e) => Err(Why::Failed(format!("it stopped answering ({e})"))),
        };
        match changed {
            Ok(()) => {
                self.keep_it();
                Ok(())
            }
            Err(why) => Err(self.undo(&holder, &before, why)),
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    // -- Before ------------------------------------------------------------

    /// The machine, when this could work there as far as this computer knows.
    fn find_peer(&self) -> Result<Peer, Why> {
        if let Err(e) = tailnet::refresh_if_older_than(Duration::from_secs(5)) {
            tracing::debug!("Tailscale's status couldn't be read: {e}");
        }
        let file = tailnet::read().filter(|file| file.me.as_ref().is_some_and(|me| me.online));
        let file = file.ok_or(Why::NoTailscaleHere)?;
        let is = file.hosts.get(self.host).ok_or(Why::NotOnTailnet)?;
        if is.tailscale != PeerState::Online {
            return Err(Why::Offline);
        }
        if is.own_server {
            return Err(Why::OtherServer);
        }
        if self.turn == Turn::Off && ssh::turned_on_by_shelbi(self.host).is_none() {
            return Err(Why::NotOurs);
        }
        file.peers.iter().find(|p| p.id == is.peer).cloned().ok_or(Why::NotOnTailnet)
    }

    /// Run `shelbi __tailnet-lease <what>` on the machine, over the connection
    /// in force.
    fn ask<T: serde::de::DeserializeOwned>(&self, what: &str, stdin: &[u8]) -> Result<T, Why> {
        self.ask_until(what, stdin, self.cancel)
    }

    fn ask_until<T: serde::de::DeserializeOwned>(
        &self,
        what: &str,
        stdin: &[u8],
        cancel: &AtomicBool,
    ) -> Result<T, Why> {
        let shelbi = remote_session::relay_bin_for_host(&self.ssh);
        let out = self.over_ssh(&[&shelbi, lease::COMMAND, what], stdin, cancel);
        let out = out.map_err(|e| match e.kind() {
            io::ErrorKind::Interrupted if cancel.load(Ordering::SeqCst) => Why::Cancelled,
            _ => Why::NoConnection(e.to_string()),
        })?;
        if let Some(answer) = lease::last_answer(&String::from_utf8_lossy(&out.stdout)) {
            return Ok(answer);
        }
        let failure = classify_failure(out.status.code(), &String::from_utf8_lossy(&out.stderr));
        let line = failure.line.clone().unwrap_or_else(|| "it didn't say why".into());
        Err(match out.status.code() {
            Some(126 | 127) => Why::NoShelbi,
            // How `shelbi` ends for a command it doesn't have.
            Some(2) => Why::OldShelbi,
            Some(255) | None if is_policy(&failure) => Why::Refused(line),
            Some(255) | None => Why::NoConnection(line),
            Some(_) => Why::Failed(line),
        })
    }

    fn over_ssh(&self, argv: &[&str], stdin: &[u8], cancel: &AtomicBool) -> io::Result<Output> {
        if let Some(refused) = shelbi_ssh::not_ready(&self.ssh, self.timing.one_try)? {
            return Ok(refused);
        }
        let mut command = shelbi_ssh::build_command(&self.ssh, argv);
        // Longer than the checks there can take together.
        let deadline = Duration::from_secs(45);
        shelbi_ssh::askpass::run_until_fed(&mut command, None, deadline, Some(stdin), Some(cancel))
    }

    /// Whether its Tailscale SSH server is on. It changes nothing there, so it
    /// comes before anything that could.
    fn look(&mut self) -> Result<bool, Why> {
        match self.ask("look", b"")? {
            Answer::Seen { user, serves } => {
                self.user = Some(user);
                Ok(serves)
            }
            Answer::Cannot(cannot) => Err(self.cannot(cannot)),
            Answer::Ready { .. } => Err(Why::Cannot(Cannot::Other)),
        }
    }

    /// The machine can't. What stays true is remembered.
    fn cannot(&self, cannot: Cannot) -> Why {
        if cannot == Cannot::MacApp {
            self.remember(WhyNot::App);
        }
        Why::Cannot(cannot)
    }

    fn remember(&self, why: WhyNot) {
        if let Err(e) = ssh::note_cannot_serve(self.host, why) {
            tracing::warn!("that {} can't have Tailscale SSH couldn't be saved: {e}", self.host);
        }
    }

    fn hold_idle(&self, reach: Reach) -> Result<Idle, Why> {
        match hold_idle(self.host, reach) {
            Ok(Ok(idle)) => Ok(idle),
            Ok(Err(busy)) => Err(Why::Busy(busy)),
            Err(e) => Err(Why::Failed(e.to_string())),
        }
    }

    /// Leave a holder on the machine, and make sure that it can be told things
    /// without SSH. Nothing is changed yet, and one that isn't told to goes away
    /// by itself.
    fn start(&self, peer: &Peer) -> Result<Holder, Why> {
        let timing = self.timing;
        let failed = |e: io::Error| Why::Failed(e.to_string());
        let request = Request::new(self.turn, timing.lease, timing.most, timing.ssh_port).map_err(failed)?;
        let asked = serde_json::to_vec(&request).map_err(|e| failed(e.into()))?;
        let address = match self.ask("start", &asked)? {
            Answer::Ready { address } => address,
            Answer::Cannot(cannot) => return Err(self.cannot(cannot)),
            Answer::Seen { .. } => return Err(Why::Cannot(Cannot::Other)),
        };
        let holder = Holder { address, token: request.token };
        // Anywhere else isn't the machine, and isn't over the tailnet.
        let hears = || peer.ips.contains(&address.ip()) && matches!(holder.say(Word::Hello), Ok(Reply::Ok));
        match hears() || hears() {
            true => Ok(holder),
            false => Err(Why::NoUndo),
        }
    }

    // -- The change --------------------------------------------------------

    /// Why `tailscale` wouldn't make the change.
    fn not_changed(&self, said: String) -> Why {
        let text = said.to_ascii_lowercase();
        let is_about_ssh = text.contains("tailscale ssh server");
        if is_about_ssh && ["does not run", "not supported", "not available"].iter().any(|why| text.contains(why)) {
            self.remember(WhyNot::Unsupported);
            return Why::Unsupported(said);
        }
        Why::Failed(said)
    }

    /// Sign in the new way, and tell the machine so over that connection.
    /// `holder` is none for a machine that was already turned this way.
    fn sign_in_again(&self, peer: &Peer, holder: Option<&Holder>) -> Result<(), Why> {
        let changed_at = Instant::now();
        let to = match self.turn {
            Turn::Off => Connection::Plain,
            Turn::On => {
                // With it come the host keys, without which `ssh` trusts nobody.
                if !self.wait_until_shown(true, self.timing.shown) {
                    return Err(if self.is_cancelled() { Why::Cancelled } else { Why::NotShown });
                }
                let host_name = ssh::host_name_for(peer).ok_or(Why::NotShown)?;
                Connection::Tailscale { host_name }
            }
        };
        self.keep(holder)?;
        self.connect_as(&to).map_err(|e| Why::Failed(e.to_string()))?;
        (self.tell)(Progress::SigningIn);

        let (mut kept, mut link_told) = (Instant::now(), None);
        let (mut until, mut refused) = (Instant::now() + self.timing.sign_in, 0);
        loop {
            if self.is_cancelled() {
                return Err(Why::Cancelled);
            }
            let Err(failure) = self.sign_in() else { break };
            let line = failure.line.clone().unwrap_or_else(|| "no answer".into());
            if let Some(link) = ssh::approval_in(&line) {
                if changed_at.elapsed() >= self.timing.most {
                    return Err(Why::NotApproved);
                }
                if link_told.as_deref() != Some(link) {
                    (self.tell)(Progress::NeedsApproval { link: link.to_string() });
                    link_told = Some(link.to_string());
                }
                if kept.elapsed() >= self.timing.keep {
                    self.keep(holder)?;
                    kept = Instant::now();
                }
                (until, refused) = (Instant::now() + self.timing.sign_in, 0);
            } else if failure.part == FailedPart::SignIn {
                refused += 1;
                if refused >= self.timing.refusals {
                    // With nobody to approve it, the machine changes back, and
                    // then refuses.
                    if link_told.is_some() {
                        self.keep(holder).map_err(|_| Why::NotApproved)?;
                    }
                    return Err(if is_policy(&failure) { Why::Refused(line) } else { Why::NoSignIn(line) });
                }
            } else if Instant::now() >= until {
                return Err(Why::NoSignIn(line));
            } else {
                refused = 0;
            }
            sleep(self.timing.again.min(self.timing.keep));
        }
        self.keep(holder)?;
        self.say_done(holder)
    }

    /// Have the machine wait on. One that is gone has undone it already. One
    /// that only doesn't answer is asked again next time.
    fn keep(&self, holder: Option<&Holder>) -> Result<(), Why> {
        match holder.map(|holder| holder.say(Word::Keep)) {
            Some(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => Err(Why::TooLate),
            _ => Ok(()),
        }
    }

    fn say_done(&self, holder: Option<&Holder>) -> Result<(), Why> {
        let Some(holder) = holder else { return Ok(()) };
        let passed = Passed { address: holder.address, message: holder.message(Word::Done) };
        let passed = serde_json::to_vec(&passed).map_err(|e| Why::Failed(e.to_string()))?;
        // Not cut short by a cancel: without its answer nobody knows whether the
        // machine heard it, and then whether an undo is still to come.
        match self.ask_until("say", &passed, &AtomicBool::new(false))? {
            Reply::Ok => Ok(()),
            _ => Err(Why::TooLate),
        }
    }

    /// One try to sign in the way that is in force now.
    fn sign_in(&self) -> Result<(), ConnectionFailure> {
        let out = shelbi_ssh::run_with_deadline(&self.ssh, ["true"], self.timing.one_try)
            .map_err(|e| classify_failure(None, &e.to_string()))?;
        match out.status.code() {
            Some(code) if code != 255 => Ok(()),
            code => Err(classify_failure(code, &String::from_utf8_lossy(&out.stderr))),
        }
    }

    /// Have every command connect as `to` says, and close what is open: those
    /// connections hang once port 22 changes hands.
    fn connect_as(&self, to: &Connection) -> shelbi_core::Result<()> {
        let before = ssh::in_force(self.host);
        // First, so that nothing opens the old one again once it's closed.
        ssh::set_connection(self.host, to, false)?;
        ssh::set_approval(self.host, None);
        remote_session::drop_relay(&self.ssh);
        shelbi_ssh::close_shared(self.host, &before);
        shelbi_app::launch::ssh::close_shared(self.host, &shelbi_ssh::opts_for(&before));
        Ok(())
    }

    /// Wait until Tailscale shows this computer that the machine does, or
    /// doesn't, offer Tailscale SSH.
    fn wait_until_shown(&self, offers: bool, at_most: Duration) -> bool {
        let until = Instant::now() + at_most;
        loop {
            // It's what the next command, and the daemon, go by.
            let _ = tailnet::refresh_if_older_than(Duration::ZERO);
            if tailnet::read().is_some_and(|file| file.offers_ssh(self.host) == offers) {
                return true;
            }
            // Undoing it isn't cut short.
            let is_undoing = offers != self.turn.is_on();
            if Instant::now() >= until || (self.is_cancelled() && !is_undoing) {
                return false;
            }
            sleep(self.timing.again);
        }
    }

    // -- After -------------------------------------------------------------

    /// It worked: save it, and have the connection ready for the next dispatch.
    fn keep_it(&self) {
        if let Err(e) = ssh::note_turned(self.host, self.turn.is_on()) {
            tracing::warn!("that Tailscale SSH was changed on {} couldn't be saved: {e}", self.host);
        }
        if self.turn == Turn::Off {
            // While it still seems to offer it, the global switch would count.
            self.wait_until_shown(false, self.timing.shown);
        }
        ready_forward(self.host);
    }

    fn undo(&self, holder: &Holder, before: &Connection, why: Why) -> (Why, Now) {
        (self.tell)(Progress::ChangingBack);
        // Right away, instead of leaving the machine shut until it gives up.
        let mut reply = holder.say(Word::Undo);
        // Only one that didn't hear it is told again.
        if reply.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::TimedOut) {
            reply = holder.say(Word::Undo);
        }
        let is_undone = matches!(reply, Ok(Reply::Undone));
        if let Err(e) = self.connect_as(before) {
            tracing::warn!("how Shelbi connects to {} couldn't be put back: {e}", self.host);
        }
        // Not told, it undoes it once it has heard nothing for long enough.
        let wait = if is_undone { self.timing.shown } else { self.timing.lease + self.timing.shown };
        let is_shown = self.wait_until_shown(!self.turn.is_on(), wait);
        if !is_undone && !is_shown {
            return (why, Now::Unknown);
        }
        ready_forward(self.host);
        (why, Now::ChangedBack)
    }

    /// The machine already is the way it was asked to be, by someone else's
    /// hand. Then only how Shelbi signs in is left.
    fn as_it_is(&self, peer: &Peer) -> Result<(), Why> {
        let _idle = self.hold_idle(Reach::ThisHub)?;
        let failed = |e: shelbi_core::Error| Why::Failed(e.to_string());
        if self.turn == Turn::Off {
            self.connect_as(&Connection::Plain).map_err(failed)?;
            self.keep_it();
            return Ok(());
        }
        let before = ssh::in_force(self.host);
        if let Err(why) = self.sign_in_again(peer, None) {
            self.connect_as(&before).map_err(failed)?;
            return Err(why);
        }
        ssh::set_choice(self.host, Some(ssh::Use::On)).map_err(failed)?;
        ready_forward(self.host);
        Ok(())
    }

    fn policy(&self) -> Option<Suggestion> {
        let machine = &self.peer.as_ref()?.id;
        let asked = || {
            let out = shelbi_ssh::run_with_deadline(&self.ssh, ["id", "-un"], self.timing.one_try).ok()?;
            let name = String::from_utf8_lossy(&out.stdout).lines().last()?.trim().to_string();
            (out.status.success() && !name.is_empty()).then_some(name)
        };
        // Without Shelbi there, only SSH can say. Most often it's the same.
        let user = self.user.clone().or_else(asked).or_else(|| std::env::var("USER").ok())?;
        policy::suggest(&tailnet::status_now()?, machine, &user)
    }
}

/// Tailscale's own refusal, which a rule in the policy can change.
fn is_policy(failure: &ConnectionFailure) -> bool {
    failure.line.as_ref().is_some_and(|line| line.to_ascii_lowercase().starts_with("tailscale:"))
}
