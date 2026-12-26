//! "Connect with Tailscale SSH" (`Plans/tailnet-machines.md`, section 10): the
//! Tailscale group's table of machines, and the dialog that turns Tailscale SSH
//! on or off at one of them.
//!
//! ```text
//!  Machine     Offers it                                   Use it
//!  devbox      Yes                                         [ Automatic ▾ ]
//!  mac2        No · uses the Tailscale app, which can't accept it
//!  ohmacky     No                                          [ Turn On… ]
//! ```
//!
//! - [`Machine`] is a row: what it says, and what can be done there
//!   ([`Control`]). [`read_machines`] makes them from files that are already
//!   there, so looking never connects to anything.
//! - [`SshTable`] is the rows with a choice being saved, for a page to keep.
//! - [`SshDialog`] asks, then runs the change and shows how it ends.
//!
//! What reaches a machine is [`SshActions`], which
//! `shelbi_orchestrator::tailscale_ssh` implements (this crate can't depend on
//! it).
//!
//! **Nothing changes at a machine before the user agrees in the dialog.** Making
//! an [`SshDialog`] runs nothing. Only its confirm button does, and dropping the
//! dialog cancels what runs, which undoes it.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use chrono::{DateTime, Utc};
use shelbi_state::tailnet::policy::{Suggestion, PORT_22};
use shelbi_state::tailnet::ssh::{self, ApprovalLink, Next, Use, WhyNot};
use shelbi_state::tailnet::{self, machine_state, MachineState, Offline, PeerState, TailnetFile};

pub use shelbi_state::tailnet::lease::Turn;
pub use shelbi_state::tailnet::policy::ACCESS_CONTROLS;

use crate::launch::setup::{Changed, HostInstaller, HostSetup, SetupFlow, SetupKind, SetupPress, Spawn};

/// The switch, and what it does.
pub const SSH_LABEL: &str = "Connect with Tailscale SSH";
pub const SSH_HELP: &str = "Signs in with your tailnet identity instead of SSH keys, on machines that offer it. Pushing \
                            to Git from a machine can still need a key.";
/// Under the table. A machine whose Tailscale SSH is on answers with it
/// whatever is chosen here.
pub const OFF_NOTE: &str = "Off means that Shelbi doesn't rely on it. A machine that offers Tailscale SSH still answers \
                            with it on your tailnet.";
/// The table's headings.
pub const COLUMNS: [&str; 3] = ["Machine", "Offers it", "Use it"];
pub const TURN_ON_LABEL: &str = "Turn On…";
pub const OPEN_LINK_LABEL: &str = "Open Link";
pub const OPEN_POLICY_LABEL: &str = "Open Access Controls";
pub const COPY_LABEL: &str = "Copy";

// ===========================================================================
// The rows
// ===========================================================================

/// Whether a machine has its Tailscale SSH server on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offers {
    Yes,
    No,
    /// It can't, as found when the user asked for it.
    Cant(WhyNot),
    /// Its SSH config leads to another SSH server there than Tailscale's.
    OwnServer,
    /// It's offline, in [`Offline::short`]'s words.
    Offline(String),
    /// Tailscale doesn't say.
    Unknown,
}

/// A machine Shelbi connects to that is on the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    /// Which tailnet machine it is, whichever of its names Shelbi uses.
    pub id: String,
    /// What Shelbi gives `ssh` for it.
    pub host: String,
    /// What the tailnet calls it.
    pub name: String,
    pub offers: Offers,
    /// `None` is automatic.
    pub choice: Option<Use>,
    /// Shelbi turned it on there, so it offers to turn it off again.
    pub is_ours: bool,
    /// How Shelbi connects isn't what is chosen yet.
    pub is_pending: bool,
    /// What is running there: "fix-login is running on devbox (delta)".
    pub busy: Option<String>,
    /// Where the user approves the sign-in that waits for it now.
    pub approval: Option<ApprovalLink>,
}

/// What can be done about a machine, in the table's last column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    None,
    TurnOn,
    Choose,
}

/// An entry of the menu that [`Control::Choose`] opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Use(Option<Use>),
    /// Turn it off at the machine itself. It asks first.
    TurnOff,
}

impl Pick {
    pub fn label(self, machine: &str) -> String {
        match self {
            Pick::Use(choice) => choice_label(choice).into(),
            Pick::TurnOff => format!("Turn Off on {machine}…"),
        }
    }

    /// What it does, after the label.
    pub fn detail(self) -> Option<&'static str> {
        match self {
            Pick::Use(None) => Some("follows the switch above"),
            Pick::Use(_) | Pick::TurnOff => None,
        }
    }
}

pub fn choice_label(choice: Option<Use>) -> &'static str {
    match choice {
        None => "Automatic",
        Some(Use::On) => "On",
        Some(Use::Off) => "Off",
    }
}

impl Machine {
    /// The "Offers it" column.
    pub fn says(&self) -> String {
        match &self.offers {
            Offers::Offline(short) => {
                let mut chars = short.chars();
                chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
            Offers::Unknown => "Unknown".into(),
            Offers::Cant(WhyNot::App) => "No · uses the Tailscale app, which can't accept it".into(),
            Offers::Cant(WhyNot::Unsupported) => "No · Tailscale doesn't support it there".into(),
            Offers::OwnServer => "No · your SSH config uses another SSH server there".into(),
            Offers::Yes if self.approval.is_some() => "Yes · needs you to approve the sign-in".into(),
            Offers::Yes if self.is_pending && self.busy.is_some() => "Yes · switches when its workers finish".into(),
            Offers::Yes if self.is_pending => "Yes · switching".into(),
            Offers::Yes => self.with_busy("Yes"),
            // It's chosen, and signs in with keys until it's offered again.
            Offers::No if self.choice == Some(Use::On) => self.with_busy("No longer"),
            Offers::No => self.with_busy("No"),
        }
    }

    fn with_busy(&self, offers: &str) -> String {
        match &self.busy {
            Some(busy) => format!("{offers} · {busy}"),
            None => offers.into(),
        }
    }

    pub fn control(&self) -> Control {
        match self.offers {
            Offers::Yes => Control::Choose,
            Offers::No => Control::TurnOn,
            // With a choice made, it can still be changed.
            Offers::Offline(_) | Offers::Unknown if self.choice.is_some() => Control::Choose,
            Offers::Cant(_) | Offers::OwnServer | Offers::Offline(_) | Offers::Unknown => Control::None,
        }
    }

    /// Why the control is dimmed. The change itself checks again.
    pub fn dimmed(&self) -> Option<String> {
        if let Offers::Offline(_) = self.offers {
            return Some(format!("{} is offline. Change this when it's back.", self.name));
        }
        if self.offers == Offers::Unknown {
            return Some(format!("Tailscale doesn't say how {} is.", self.name));
        }
        let asked = if self.control() == Control::TurnOn { "Turn this on" } else { "Change this" };
        self.busy.as_ref().map(|busy| format!("{busy}. {asked} when it's done."))
    }

    /// The menu's entries.
    pub fn picks(&self) -> Vec<Pick> {
        let mut picks = [None, Some(Use::On), Some(Use::Off)].map(Pick::Use).to_vec();
        if self.is_ours && self.offers == Offers::Yes {
            picks.push(Pick::TurnOff);
        }
        picks
    }
}

/// The machines for the table: each tailnet machine among the hosts Shelbi
/// connects to, by name. It only reads files. `busy` says what runs at a host
/// (its second argument is what to call it).
pub fn read_machines(file: &TailnetFile, busy: &dyn Fn(&str, &str) -> Option<String>) -> Vec<Machine> {
    machines_in(file, &tailnet::hosts_in_use(), busy, Utc::now())
}

fn machines_in(
    file: &TailnetFile,
    in_use: &BTreeSet<String>,
    busy: &dyn Fn(&str, &str) -> Option<String>,
    now: DateTime<Utc>,
) -> Vec<Machine> {
    let peers: BTreeSet<&str> = in_use.iter().filter_map(|h| file.hosts.get(h)).map(|h| h.peer.as_str()).collect();
    let mut machines: Vec<Machine> = peers.into_iter().map(|peer| machine_in(file, in_use, peer, busy, now)).collect();
    machines.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
    machines
}

fn machine_in(
    file: &TailnetFile,
    in_use: &BTreeSet<String>,
    peer: &str,
    busy: &dyn Fn(&str, &str) -> Option<String>,
    now: DateTime<Utc>,
) -> Machine {
    let names = || in_use.iter().filter(|h| file.hosts.get(*h).is_some_and(|is| is.peer == peer));
    // The one that Tailscale's server answers, when there is a choice.
    let host = names().min_by_key(|h| file.hosts[*h].own_server).cloned().unwrap_or_default();
    let is = &file.hosts[&host];
    let listed = file.peers.iter().find(|p| p.id == peer);
    let name = listed.map(|p| p.name.clone()).filter(|n| !n.is_empty()).unwrap_or_else(|| host.clone());
    let offers = match (is.tailscale, machine_state(Some(file), &host, None, now)) {
        (_, MachineState::Offline(offline)) => Offers::Offline(offline.short(now)),
        (PeerState::Offline, _) => {
            Offers::Offline(Offline { last_seen: is.last_seen, expired: is.expired }.short(now))
        }
        (PeerState::Unknown, _) => Offers::Unknown,
        (PeerState::Online, _) if is.own_server => Offers::OwnServer,
        (PeerState::Online, _) if file.offers_ssh(&host) => Offers::Yes,
        (PeerState::Online, _) => match ssh::cannot_serve(&host) {
            Some(cannot) => Offers::Cant(cannot.why),
            None => Offers::No,
        },
    };
    Machine {
        id: peer.to_string(),
        choice: ssh::choice(&host),
        is_ours: ssh::turned_on_by_shelbi(&host).is_some(),
        is_pending: names().any(|h| ssh::next(h) != Next::Stay),
        // Nothing can be done where it isn't asked.
        busy: matches!(offers, Offers::Yes | Offers::No).then(|| busy(&host, &name)).flatten(),
        approval: names().find_map(|h| ssh::waiting_approval(h)).map(|a| a.link),
        host,
        name,
        offers,
    }
}

/// A choice to save, off the UI thread: hand it to [`SshActions::choose`], and
/// what comes back to [`SshTable::chosen`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub host: String,
    pub name: String,
    pub choice: Option<Use>,
}

/// The table, as a page keeps it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SshTable {
    machines: Vec<Machine>,
    saving: Option<Choice>,
    /// Why the last choice wasn't taken, and for which machine.
    refused: Option<(String, String)>,
}

impl SshTable {
    pub fn set_machines(&mut self, machines: Vec<Machine>) {
        self.machines = machines;
    }

    /// The rows, with a choice being saved shown as chosen.
    pub fn machines(&self) -> Vec<Machine> {
        let mut machines = self.machines.clone();
        if let Some(saving) = &self.saving {
            machines.iter_mut().filter(|m| m.host == saving.host).for_each(|m| m.choice = saving.choice);
        }
        machines
    }

    pub fn machine(&self, id: &str) -> Option<Machine> {
        self.machines().into_iter().find(|m| m.id == id)
    }

    /// What to say under a machine's row.
    pub fn refused(&self, id: &str) -> Option<&str> {
        self.refused.as_ref().filter(|(machine, _)| machine == id).map(|(_, why)| why.as_str())
    }

    pub fn is_saving(&self) -> bool {
        self.saving.is_some()
    }

    /// The user picked `choice` for a machine. `None` when it's chosen already,
    /// or can't be now.
    pub fn choose(&mut self, id: &str, choice: Option<Use>) -> Option<Choice> {
        let machine = self.machines.iter().find(|m| m.id == id)?;
        if self.saving.is_some() || machine.control() != Control::Choose || machine.dimmed().is_some() {
            return None;
        }
        self.refused = None;
        if machine.choice == choice {
            return None;
        }
        self.saving = Some(Choice { host: machine.host.clone(), name: machine.name.clone(), choice });
        self.saving.clone()
    }

    /// It was saved, or why it wasn't.
    pub fn chosen(&mut self, result: Result<(), String>) {
        let Some(saved) = self.saving.take() else { return };
        for machine in self.machines.iter_mut().filter(|m| m.host == saved.host) {
            match &result {
                Ok(()) => machine.choice = saved.choice,
                Err(why) => self.refused = Some((machine.id.clone(), why.clone())),
            }
        }
    }
}

// ===========================================================================
// What reaches a machine
// ===========================================================================

/// How far a change is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Progress {
    /// Nothing is changed yet.
    Checking,
    /// The machine is being changed. From here on it undoes it by itself.
    Changing,
    SigningIn,
    /// Tailscale wants someone to open this link and approve the sign-in. Open
    /// it only when the user says so.
    NeedsApproval { link: ApprovalLink },
    ChangingBack,
}

/// One thing for the user to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub text: String,
    /// A command to copy.
    pub copy: Option<&'static str>,
}

/// What to do after a change that didn't work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Again {
    /// It would end the same way.
    No,
    /// Make the change again.
    Try,
    /// Only sign in, after the user changed the machine.
    Check,
}

/// Why nothing can change at a machine from this hub, when it can't:
/// [`shelbi_ssh::ssh_supported`] refuses SSH on Windows, and every change runs
/// over it.
pub fn unsupported_here() -> Option<Failed> {
    let refused = shelbi_ssh::ssh_supported().err()?;
    Some(Failed {
        message: format!("{refused}, so Shelbi can't change Tailscale SSH at a machine from this computer."),
        steps: Vec::new(),
        policy: None,
        again: Again::No,
        setup: None,
    })
}

/// A change that didn't work, in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub message: String,
    /// What the user can do by hand, in order.
    pub steps: Vec<Step>,
    /// The rule the tailnet's policy needs.
    pub policy: Option<Box<Suggestion>>,
    pub again: Again,
    /// What would let Shelbi do it after all.
    pub setup: Option<SetupKind>,
}

/// What reaches a machine, or may wait for something. Every call blocks, so make
/// it off the UI thread.
pub trait SshActions: Send + Sync {
    /// What runs on the machine `host` is, called `name`, in words. It only
    /// looks, and a change checks again.
    fn busy(&self, host: &str, name: &str) -> Option<String>;

    /// Save the user's choice, or say why not.
    fn choose(&self, choice: &Choice) -> Result<(), String>;

    /// Turn the machine's own Tailscale SSH server on or off. **Only after the
    /// user agreed to it, for this machine.**
    fn turn(
        &self,
        host: &str,
        name: &str,
        turn: Turn,
        tell: &dyn Fn(Progress),
        cancel: &AtomicBool,
    ) -> Result<(), Failed>;

    /// Sign in to a machine that the user turned it on at. Changes nothing
    /// there.
    fn check(&self, host: &str, name: &str, tell: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), Failed>;

    /// Connect the way the settings say, where no daemon does it.
    fn settle(&self);
}

// ===========================================================================
// The dialog
// ===========================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Nothing runs until the user agrees.
    Ask,
    Running {
        progress: Progress,
        /// The user cancelled, and it's being undone.
        cancelled: bool,
    },
    Failed(Failed),
    /// Set Up was pressed.
    SettingUp(SetupFlow),
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Press {
    Cancel,
    /// The one that agrees.
    Confirm,
    OpenLink,
    TryAgain,
    CheckAgain,
    SetUp,
    /// One of the setup's own buttons.
    Setup(SetupPress),
    Close,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub press: Press,
    pub label: String,
    pub enabled: bool,
}

/// The dialog, to draw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub name: String,
    pub turn: Turn,
    /// The shells this app has open there.
    pub shells: usize,
    pub phase: Phase,
}

impl View {
    pub fn ask(name: &str, turn: Turn, shells: usize) -> View {
        View { name: name.into(), turn, shells, phase: Phase::Ask }
    }

    pub fn title(&self) -> String {
        let name = &self.name;
        match (&self.phase, self.turn) {
            (Phase::SettingUp(flow), _) => flow.title(),
            (Phase::Ask, Turn::On) => format!("Turn on Tailscale SSH on {name}?"),
            (Phase::Ask, Turn::Off) => format!("Turn off Tailscale SSH on {name}?"),
            (Phase::Done, Turn::On) => format!("Tailscale SSH is on at {name}"),
            (Phase::Done, Turn::Off) => format!("Tailscale SSH is off at {name}"),
            (_, Turn::On) => format!("Turn on Tailscale SSH on {name}"),
            (_, Turn::Off) => format!("Turn off Tailscale SSH on {name}"),
        }
    }

    /// The command the user agrees to.
    pub fn command(&self) -> &'static str {
        match self.turn {
            Turn::On => "tailscale set --ssh",
            Turn::Off => "tailscale set --ssh=false",
        }
    }

    /// The line over [`Self::command`].
    pub fn will_run(&self) -> String {
        format!("Shelbi will run this on {}:", self.name)
    }

    /// What it means, for the user to agree to.
    pub fn means(&self) -> Vec<String> {
        let name = &self.name;
        let shells = match self.shells {
            0 => String::new(),
            1 => " 1 shell is open there.".into(),
            n => format!(" {n} shells are open there."),
        };
        let hang = format!("SSH connections open to {name} over Tailscale will hang, yours included.{shells}");
        match self.turn {
            Turn::On => vec![
                format!("Anyone your tailnet policy allows can then sign in to {name} without an SSH key."),
                hang,
                "Tailscale may ask you to approve the sign-in in a browser.".into(),
                format!("If Shelbi can't sign in, {name} turns it back off by itself within a minute."),
            ],
            Turn::Off => vec![
                format!("Signing in to {name} then needs an SSH key again, from every device."),
                hang,
                format!("If Shelbi can't sign in with your key, {name} turns it back on by itself within a minute."),
            ],
        }
    }

    /// What is going on, or how it ended.
    pub fn message(&self) -> Option<String> {
        let name = &self.name;
        Some(match &self.phase {
            Phase::Ask => return None,
            Phase::SettingUp(flow) => return flow.message(),
            Phase::Running { cancelled: true, .. } | Phase::Running { progress: Progress::ChangingBack, .. } => {
                format!("{name} is changing it back. You can close this.")
            }
            Phase::Running { progress, .. } => match progress {
                Progress::Checking => format!("Checking {name}…"),
                Progress::Changing if self.turn.is_on() => format!("Turning on Tailscale SSH on {name}…"),
                Progress::Changing => format!("Turning off Tailscale SSH on {name}…"),
                Progress::NeedsApproval { .. } => ssh::needs_approval(name) + ". Shelbi waits up to 10 minutes.",
                Progress::SigningIn | Progress::ChangingBack => format!("Signing in to {name}…"),
            },
            Phase::Failed(failed) => failed.message.clone(),
            Phase::Done if self.turn.is_on() => format!("Shelbi signs in to {name} with Tailscale SSH now."),
            Phase::Done => format!("Shelbi signs in to {name} with your SSH key now."),
        })
    }

    /// The link to approve the sign-in at, while it waits for that.
    pub fn link(&self) -> Option<&ApprovalLink> {
        match &self.phase {
            Phase::Running { progress: Progress::NeedsApproval { link }, cancelled: false } => Some(link),
            _ => None,
        }
    }

    pub fn is_running(&self) -> bool {
        match &self.phase {
            Phase::Running { .. } => true,
            Phase::SettingUp(flow) => flow.running(),
            _ => false,
        }
    }

    /// What the policy section under the steps says, when there is one.
    pub fn policy(&self) -> Option<&Suggestion> {
        match &self.phase {
            Phase::Failed(failed) => failed.policy.as_deref(),
            _ => None,
        }
    }

    pub fn steps(&self) -> &[Step] {
        match &self.phase {
            Phase::Failed(failed) => &failed.steps,
            _ => &[],
        }
    }

    /// The buttons, the main one last.
    pub fn buttons(&self) -> Vec<Button> {
        let on = |press, label: &str| Button { press, label: label.into(), enabled: true };
        match &self.phase {
            Phase::Ask => {
                let agree = if self.turn.is_on() { "Turn On Tailscale SSH" } else { "Turn Off Tailscale SSH" };
                vec![on(Press::Cancel, "Cancel"), on(Press::Confirm, agree)]
            }
            Phase::Running { cancelled: true, .. } | Phase::Running { progress: Progress::ChangingBack, .. } => {
                vec![on(Press::Close, "Close")]
            }
            Phase::Running { .. } => {
                let open = self.link().map(|_| on(Press::OpenLink, OPEN_LINK_LABEL));
                std::iter::once(on(Press::Cancel, "Cancel")).chain(open).collect()
            }
            Phase::Failed(failed) => {
                let setup = failed.setup.as_ref().map(|kind| on(Press::SetUp, kind.label()));
                let again = match failed.again {
                    Again::No => None,
                    Again::Try => Some(on(Press::TryAgain, "Try Again")),
                    Again::Check => Some(on(Press::CheckAgain, "Check Again")),
                };
                std::iter::once(on(Press::Close, "Close")).chain(setup).chain(again).collect()
            }
            Phase::SettingUp(flow) => {
                let mut buttons: Vec<Button> = flow
                    .buttons()
                    .into_iter()
                    .map(|b| Button { press: Press::Setup(b.press), label: b.label.into(), enabled: b.enabled })
                    .collect();
                if !flow.running() {
                    buttons.insert(0, on(Press::Close, "Close"));
                }
                buttons
            }
            Phase::Done => vec![on(Press::Close, "Done")],
        }
    }
}

/// What the keys can be on in the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    Press(Press),
    /// Copy `.0` of [`View::copies`].
    Copy(usize),
    /// Open the admin console's policy page.
    Policy,
}

impl View {
    /// What the Copy buttons copy, in the order they show: the steps'
    /// commands, then the rules.
    pub fn copies(&self) -> Vec<String> {
        let steps = self.steps().iter().filter_map(|s| s.copy).map(str::to_string);
        steps.chain(self.rules().into_iter().map(|(_, rule)| rule.text.clone())).collect()
    }

    fn rules(&self) -> Vec<(&'static str, &tailnet::policy::Rule)> {
        self.policy().and_then(|p| rules(p).ok()).unwrap_or_default()
    }

    /// The places, in the order they show.
    pub fn places(&self) -> Vec<Place> {
        let copies = (0..self.copies().len()).map(Place::Copy);
        let policy = (!self.rules().is_empty()).then_some(Place::Policy);
        let buttons = self.buttons().into_iter().filter(|b| b.enabled).map(|b| Place::Press(b.press));
        copies.chain(policy).chain(buttons).collect()
    }

    /// Where the keys start: what's safe to press without reading. That is
    /// Cancel while it asks. While it runs it's Cancel too, with or without
    /// Open Link next to it: the link can come before a client first looks,
    /// and the keys mustn't be somewhere else then.
    pub fn first_place(&self) -> Place {
        let buttons = self.buttons();
        let button = match self.phase {
            Phase::Ask | Phase::Running { .. } => buttons.first(),
            Phase::Failed(_) if !self.copies().is_empty() => return Place::Copy(0),
            _ => buttons.last(),
        };
        button.map_or(Place::Press(Press::Close), |b| Place::Press(b.press))
    }

    /// Where the keys are after the view changed, from `was`. They stay on a
    /// button that's still there, so that Return never presses another one
    /// than the user saw.
    pub fn place_after(&self, was: Place) -> Place {
        let is_there = matches!(was, Place::Press(_)) && self.places().contains(&was);
        match is_there && !matches!(self.phase, Phase::Failed(_)) {
            true => was,
            false => self.first_place(),
        }
    }
}

/// The suggestion in the order to show it: the rules with a title for each, or
/// why there is none.
pub fn rules(policy: &Suggestion) -> Result<Vec<(&'static str, &tailnet::policy::Rule)>, &str> {
    match policy {
        Suggestion::None(why) => Err(why),
        Suggestion::Add { rule, narrower } => {
            let narrower = narrower.iter().map(|rule| ("Or allow only this computer", rule));
            Ok(std::iter::once(("Add this rule to your tailnet policy", rule)).chain(narrower).collect())
        }
    }
}

/// Said with the rules.
pub const POLICY_NOTE: &str = PORT_22;
/// Also said with the rules: why "accept", and not "check".
pub const ACCEPT_NOTE: &str =
    "\"accept\" never asks for an approval in a browser, so it suits machines that run agents unattended.";

/// What a client does after a press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pressed {
    /// Nothing more.
    Stay,
    /// Take the dialog away (dropping it).
    Close,
    /// Open this in the browser.
    Open(String),
    Copy(String),
}

/// The dialog, and the change it runs. It isn't `Clone`: dropping it cancels
/// what runs. The change then finishes undoing in the background, and should
/// the app end first, the machine undoes it by itself.
pub struct SshDialog {
    shared: Shared,
    installer: Arc<dyn HostInstaller>,
    setup: Option<HostSetup>,
}

#[derive(Clone)]
struct Shared {
    host: String,
    state: Arc<Mutex<State>>,
    actions: Arc<dyn SshActions>,
    spawn: Spawn,
    changed: Changed,
}

struct State {
    view: View,
    cancel: Arc<AtomicBool>,
    revision: u64,
}

impl std::fmt::Debug for SshDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshDialog").field("view", &self.shared.lock().view).finish()
    }
}

impl Drop for SshDialog {
    fn drop(&mut self) {
        self.shared.lock().cancel.store(true, Ordering::SeqCst);
        if let Some(setup) = &self.setup {
            setup.cancel();
        }
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn change(&self, change: impl FnOnce(&mut View)) {
        {
            let mut state = self.lock();
            change(&mut state.view);
            state.revision += 1;
        }
        (self.changed)();
    }

    /// Make the change, or with `only_check` sign in.
    fn run(&self, only_check: bool) {
        let (name, turn, cancel) = {
            let mut state = self.lock();
            state.cancel = Arc::default();
            (state.view.name.clone(), state.view.turn, state.cancel.clone())
        };
        self.change(|view| view.phase = Phase::Running { progress: Progress::Checking, cancelled: false });
        let this = self.clone();
        (self.spawn)(Box::new(move || {
            let tell = |now| {
                this.change(|view| {
                    if let Phase::Running { progress, .. } = &mut view.phase {
                        *progress = now;
                    }
                })
            };
            let result = match only_check {
                true => this.actions.check(&this.host, &name, &tell, &cancel),
                false => this.actions.turn(&this.host, &name, turn, &tell, &cancel),
            };
            this.change(|view| {
                view.phase = match result {
                    Ok(()) => Phase::Done,
                    Err(failed) => Phase::Failed(failed),
                }
            });
        }));
    }
}

impl SshDialog {
    /// Ask about turning it on or off at `machine`. Nothing runs yet. `shells`
    /// is how many this app has open there. On a hub that can't reach machines
    /// over SSH (Windows) it says why not instead, with only Close
    /// ([`unsupported_here`]).
    pub fn ask(
        machine: &Machine,
        turn: Turn,
        shells: usize,
        actions: Arc<dyn SshActions>,
        installer: Arc<dyn HostInstaller>,
        spawn: Spawn,
        changed: Changed,
    ) -> SshDialog {
        Self::ask_on(unsupported_here(), machine, turn, shells, actions, installer, spawn, changed)
    }

    /// [`ask`](Self::ask), `refused` in place of this hub's own answer.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ask_on(
        refused: Option<Failed>,
        machine: &Machine,
        turn: Turn,
        shells: usize,
        actions: Arc<dyn SshActions>,
        installer: Arc<dyn HostInstaller>,
        spawn: Spawn,
        changed: Changed,
    ) -> SshDialog {
        let mut view = View::ask(&machine.name, turn, shells);
        if let Some(refused) = refused {
            view.phase = Phase::Failed(refused);
        }
        let state = Arc::new(Mutex::new(State { view, cancel: Arc::default(), revision: 0 }));
        let shared = Shared { host: machine.host.clone(), state, actions, spawn, changed };
        SshDialog { shared, installer, setup: None }
    }

    /// The dialog as it is now.
    pub fn view(&self) -> View {
        let mut view = self.shared.lock().view.clone();
        if let Some(setup) = &self.setup {
            let flow = setup.flow();
            // Shelbi is there now, so it's back to the question.
            view.phase = match flow.phase() {
                crate::launch::setup::Phase::Done => Phase::Ask,
                _ => Phase::SettingUp(flow),
            };
        }
        view
    }

    /// Changes with the view.
    pub fn revision(&self) -> u64 {
        let setup = self.setup.as_ref().map_or(0, HostSetup::revision);
        self.shared.lock().revision + setup
    }

    /// Esc: what the first button does.
    pub fn escape(&mut self) -> Pressed {
        match self.view().buttons().first() {
            Some(Button { press: press @ (Press::Cancel | Press::Close | Press::Setup(SetupPress::Cancel)), .. }) => {
                self.press(*press)
            }
            _ => Pressed::Stay,
        }
    }

    /// One of [`View::buttons`] was pressed.
    pub fn press(&mut self, press: Press) -> Pressed {
        let view = self.view();
        if !view.buttons().iter().any(|b| b.press == press && b.enabled) {
            return Pressed::Stay;
        }
        match press {
            Press::Close => return Pressed::Close,
            // Nothing is changed yet. Dropping the dialog stops it there.
            Press::Cancel if matches!(view.phase, Phase::Ask | Phase::Running { progress: Progress::Checking, .. }) => {
                return Pressed::Close;
            }
            Press::Cancel => {
                self.shared.lock().cancel.store(true, Ordering::SeqCst);
                self.shared.change(|view| {
                    if let Phase::Running { cancelled, .. } = &mut view.phase {
                        *cancelled = true;
                    }
                });
            }
            Press::OpenLink => {
                let link = view.link().and_then(ApprovalLink::to_open);
                return link.map_or(Pressed::Stay, |link| Pressed::Open(link.into()));
            }
            Press::Confirm | Press::TryAgain | Press::CheckAgain => {
                self.setup = None;
                self.shared.run(press == Press::CheckAgain);
            }
            Press::SetUp => {
                let Phase::Failed(Failed { setup: Some(kind), .. }) = view.phase else { return Pressed::Stay };
                let (spawn, changed) = (self.shared.spawn.clone(), self.shared.changed.clone());
                let host = &self.shared.host;
                self.setup = Some(HostSetup::start(self.installer.clone(), host, kind, spawn, changed));
            }
            Press::Setup(press) => {
                let Some(setup) = &self.setup else { return Pressed::Stay };
                return setup.press(press).map_or(Pressed::Stay, Pressed::Copy);
            }
        }
        Pressed::Stay
    }

    /// While a set up waits for the machine to be idle: look again when it's
    /// due. For a client's tick.
    pub fn tick(&self) {
        if let Some(setup) = &self.setup {
            setup.tick(std::time::Instant::now());
        }
    }

    /// Show `phase`, for a picture of it.
    #[doc(hidden)]
    pub fn stage(&self, phase: Phase) {
        self.shared.change(|view| view.phase = phase);
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tests;
