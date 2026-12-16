//! Changing how Shelbi signs in to a machine, between the user's SSH keys and
//! Tailscale SSH (`Plans/tailnet-machines.md`, section 10).
//!
//! **A machine's connection never changes under a running worker.** A change
//! drops the shared connection and the reverse forward, and a worker got the
//! address it reports to once, at launch. So everything here first makes sure
//! that the machine is idle and stays so ([`hold_idle`]): no workspace on it, in
//! any project, has an issue in progress, and none can be started, because
//! every workspace's dispatch lock is held until the change is done.
//!
//! - The user's choice for one machine ([`choose`]) is refused while it's busy.
//! - The global switch, and turning Tailscale off, are saved at once. [`settle`]
//!   brings each machine in line when it's idle. The daemon calls it, or with
//!   none running, the app ([`settle_without_daemon`]).
//! - A busy machine's connection is only given up when it already dropped and
//!   can't be opened again the same way.
//!
//! Turning the machine's own Tailscale SSH server on or off is in [`turn`].
//!
//! With no daemon no local project is open, so no worker is either, whatever
//! the boards say, and every change is made at once.

use std::time::Duration;

use shelbi_core::{Error, Host, Machine, Project, Result};
use shelbi_state::occupancy::{BoardOccupancy, SlotOccupancy};
use shelbi_state::tailnet::ssh::{self, Connection, Next, Use};
use shelbi_state::tailnet::{self, Refresh};
use shelbi_state::{BoardState, WorkspaceLock};

use crate::remote_session;

pub mod turn;

mod actions;
pub use actions::{actions, command_actions};

/// How long one attempt to open a dropped connection again may take.
const REOPEN_DEADLINE: Duration = Duration::from_secs(10);

// ===========================================================================
// Idle
// ===========================================================================

/// Whose workers a change cuts off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Only how this computer connects changes, so only its own.
    ThisHub,
    /// The machine itself changes (`tailscale set --ssh` there), which also
    /// drops the connection of any other hub that runs workers on it.
    Everyone,
}

/// Why a machine isn't idle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Busy {
    /// A worker runs `task` on `workspace`. No `task` when its session doesn't
    /// say, which only another hub's doesn't.
    Working { task: Option<String>, workspace: String },
    /// Something is being started on `workspace`.
    Starting { workspace: String },
    /// How it's connected to, or its own Tailscale SSH server, is being changed.
    Changing,
    /// Nobody could say.
    Unknown,
}

impl Busy {
    /// "fix-login is running on ohmacky (delta)".
    pub fn sentence(&self, machine: &str) -> String {
        match self {
            Busy::Working { task: Some(task), workspace } => format!("{task} is running on {machine} ({workspace})"),
            Busy::Working { task: None, workspace } => format!("A worker is running on {machine} ({workspace})"),
            Busy::Starting { workspace } => format!("{workspace} is starting on {machine}"),
            Busy::Changing => format!("Shelbi is already changing how it connects to {machine}"),
            Busy::Unknown => format!("Shelbi can't tell whether a worker is running on {machine}"),
        }
    }

    /// The refusal of what the user asked for: "fix-login is running on ohmacky
    /// (delta). Turn this on when it's done."
    pub fn refusal(&self, machine: &str, asked: &str) -> String {
        let when = if *self == Busy::Unknown { "once it's connected" } else { "when it's done" };
        format!("{}. {asked} {when}.", self.sentence(machine))
    }
}

/// A machine that has no worker and gets none while this is held.
#[must_use = "a dispatch can start as soon as this is dropped"]
pub struct Idle {
    _change: ssh::ChangeLock,
    _locks: Vec<WorkspaceLock>,
}

/// The machines of every project on this computer that are the one `host` is,
/// by that host or by another name of it.
fn declared(host: &str) -> Result<Vec<(String, Project, Vec<Machine>)>> {
    let is_it = |m: &&Machine| matches!(m.host(), Host::Ssh { host: other } if ssh::is_same_machine(host, &other));
    let projects = shelbi_state::registered_projects()?;
    let on_it = projects.into_iter().map(|(id, project)| {
        let machines = project.machines.iter().filter(is_it).cloned().collect();
        (id, project, machines)
    });
    Ok(on_it.filter(|(_, _, machines): &(_, _, Vec<_>)| !machines.is_empty()).collect())
}

/// Make sure no worker runs on the machine `host` is and that none starts, for
/// as long as the [`Idle`] is held. It never waits for a dispatch: one that is
/// starting makes the machine busy.
///
/// For [`Reach::Everyone`] it also asks the machine, and one that doesn't
/// answer isn't idle.
pub fn hold_idle(host: &str, reach: Reach) -> Result<std::result::Result<Idle, Busy>> {
    let has_daemon = shelbi_state::daemon_lock_held();
    hold(host, reach, has_daemon)
}

/// [`hold_idle`]. Without a daemon only a start that is under way counts, such
/// as that of a project that is just opening.
fn hold(host: &str, reach: Reach, has_daemon: bool) -> Result<std::result::Result<Idle, Busy>> {
    // Also for a machine no project uses, which has no workspace to lock.
    let Some(change) = ssh::try_lock_change(host)? else {
        return Ok(Err(Busy::Changing));
    };
    let declared = declared(host)?;

    // Every lock first, so that what the boards say stays true.
    let mut locks = Vec::new();
    for (id, project, machines) in &declared {
        for workspace in workspaces_on(project, machines) {
            match shelbi_state::try_lock_workspace(id, &workspace)? {
                Some(lock) => locks.push(lock),
                None => {
                    // It may be past starting: then say what is running.
                    let working = working_on(id, project, std::slice::from_ref(&workspace)).ok().flatten();
                    return Ok(Err(working.unwrap_or(Busy::Starting { workspace })));
                }
            }
        }
    }
    let mut unread = Vec::new();
    for (id, project, machines) in declared.iter().filter(|_| has_daemon) {
        match working_on(id, project, &workspaces_on(project, machines)) {
            Ok(None) => {}
            Ok(Some(busy)) => return Ok(Err(busy)),
            Err(_) => unread.push(id.as_str()),
        }
    }
    // A board that can't be read yet may hide a worker, and its session doesn't.
    if reach == Reach::Everyone || !unread.is_empty() {
        let Ok(workers) = remote_session::live_workers(&Host::Ssh { host: host.to_string() }) else {
            return Ok(Err(Busy::Unknown));
        };
        let counts = |w: &&remote_session::LiveWorker| reach == Reach::Everyone || unread.contains(&w.project.as_str());
        if let Some(worker) = workers.iter().find(counts) {
            let (task, workspace) = (worker.task.clone(), worker.workspace.clone());
            return Ok(Err(Busy::Working { task, workspace }));
        }
    }
    Ok(Ok(Idle { _change: change, _locks: locks }))
}

/// What runs on the machine `host` is, as far as this computer's boards say. It
/// takes no lock, so it never gets in a dispatch's way, and it may be out of
/// date: [`hold_idle`] is what decides.
pub fn working(host: &str) -> Option<Busy> {
    // Without one no local project is open ([`hold`]).
    if !shelbi_state::daemon_lock_held() {
        return None;
    }
    working_in(declared(host).ok()?)
}

fn working_in(declared: Vec<(String, Project, Vec<Machine>)>) -> Option<Busy> {
    declared.iter().find_map(|(id, project, machines)| {
        working_on(id, project, &workspaces_on(project, machines)).ok().flatten()
    })
}

/// The workspaces of `project` on `machines`.
fn workspaces_on(project: &Project, machines: &[Machine]) -> Vec<String> {
    let on_it = project.workspaces.iter().filter(|w| machines.iter().any(|m| m.name == w.machine));
    on_it.map(|w| w.name.clone()).collect()
}

/// The first of `workspaces` with a worker, from `project`'s board. `Err` when
/// that can't be read.
fn working_on(id: &str, project: &Project, workspaces: &[String]) -> Result<Option<Busy>> {
    if workspaces.is_empty() {
        return Ok(None);
    }
    let mut board = match shelbi_state::read_board_with_cfg(id, &project.issue_tracker)? {
        BoardState::Warm(board) | BoardState::Stale(board) => board,
        BoardState::Cold => return Err(Error::Other(format!("{id}'s board hasn't been read yet"))),
    };
    shelbi_state::fold_assignment_overlay(id, &project.issue_tracker, &mut board);
    let board = BoardOccupancy::from_board(project, board);
    Ok(workspaces.iter().find_map(|workspace| match board.of(workspace) {
        SlotOccupancy::Working { issue } | SlotOccupancy::Serving { issue } => {
            Some(Busy::Working { task: Some(issue.id), workspace: workspace.clone() })
        }
        _ => None,
    }))
}

// ===========================================================================
// Choosing
// ===========================================================================

/// Save the user's choice for `host`, the machine called `name` (`None`:
/// automatic). Refused while it's busy, in words for the user. The daemon then
/// acts on it, or with none running, this does.
pub fn choose(host: &str, name: &str, choice: Option<Use>) -> Result<()> {
    choose_over(&OverSsh, host, name, choice)
}

fn choose_over(over: &dyn Over, host: &str, name: &str, choice: Option<Use>) -> Result<()> {
    if ssh::choice(host) == choice {
        return Ok(());
    }
    let idle = match hold(host, Reach::ThisHub, over.has_daemon())? {
        Ok(idle) => idle,
        Err(busy) => {
            let asked = match choice {
                Some(Use::On) => "Turn this on",
                Some(Use::Off) => "Turn this off",
                None => "Change this",
            };
            return Err(Error::Other(busy.refusal(name, asked)));
        }
    };
    ssh::set_choice(host, choice)?;
    if !over.has_daemon() {
        switch(over, host, ssh::next(host), &idle)?;
    }
    Ok(())
}

// ===========================================================================
// Switching
// ===========================================================================

/// What [`settle`] did about a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Settled {
    /// There was nothing to do.
    AsItWas,
    /// It has work to do first. Try again later.
    Waiting(Busy),
    /// Connections now sign in the other way.
    Switched,
    /// Its connection dropped, couldn't be opened again the same way, and was
    /// replaced under running workers, and what they report to isn't there any
    /// more. They go on working.
    CutOff,
}

/// Bring how Shelbi connects to `host` in line with what is chosen and with
/// what Tailscale offers, if that can be done now. Blocks on `ssh` for as long
/// as it takes to open a connection, or to fail to. Only for the process that
/// answers for the connections: the daemon, or with none running, the app.
pub fn settle(host: &str) -> Result<Settled> {
    settle_over(&OverSsh, host)
}

/// [`settle`] every machine there is something to do about, for an app that
/// runs with no daemon to do it. Nothing with one.
pub fn settle_without_daemon() {
    if shelbi_state::daemon_lock_held() {
        return;
    }
    for host in ssh::unsettled() {
        if let Err(e) = settle(&host) {
            tracing::warn!("{host} couldn't be connected to the way the settings say: {e}");
        }
    }
}

/// [`settle`] `host` with Tailscale's latest status, before a terminal opens a
/// project on it. With no daemon nobody else does: the desktop app looks on a
/// timer of its own, and a terminal has none. Nothing with a daemon, or for
/// someone who never turned Tailscale SSH on. Blocks on `tailscale`.
pub fn settle_before_connecting(host: &str) {
    settle_first(&OverSsh, tailnet::refresh_if_due, host);
}

fn settle_first(over: &dyn Over, refresh: impl FnOnce() -> Result<Refresh>, host: &str) {
    let is_used = || {
        let is_on = shelbi_state::load_user_config().is_ok_and(|c| c.tailscale.ssh());
        is_on || !ssh::machines().is_empty()
    };
    if over.has_daemon() || !is_used() {
        return;
    }
    // An error here is no reason not to try: the connection says what is wrong.
    if let Err(e) = refresh().and_then(|_| settle_over(over, host)) {
        tracing::debug!("{host} couldn't be connected to the way the settings say: {e}");
    }
}

fn settle_over(over: &dyn Over, host: &str) -> Result<Settled> {
    let was_cut_off = ssh::machines().get(host).is_some_and(|m| m.cut_off);
    if ssh::next(host) == Next::Stay && !was_cut_off {
        return Ok(Settled::AsItWas);
    }
    let idle = match hold(host, Reach::ThisHub, over.has_daemon())? {
        Ok(idle) => idle,
        // Whoever is at it leaves the connection as it should be.
        Err(Busy::Changing) => return Ok(Settled::Waiting(Busy::Changing)),
        Err(busy) => return settle_busy(over, host, busy),
    };
    if was_cut_off {
        ssh::clear_cut_off(host)?;
    }
    // Asked again: the answer before the locks may be old.
    switch(over, host, ssh::next(host), &idle)
}

/// A machine with a worker keeps a connection that works, and one that can be
/// opened again as it was.
fn settle_busy(over: &dyn Over, host: &str, busy: Busy) -> Result<Settled> {
    let gives_up = ssh::next(host) == Next::Plain && ssh::in_force(host).is_tailscale();
    if !gives_up || over.is_open(host) || over.reopens(host) {
        return Ok(Settled::Waiting(busy));
    }
    if replace(over, host, &Connection::Plain, true)? {
        ssh::clear_cut_off(host)?;
        return Ok(Settled::Switched);
    }
    Ok(Settled::CutOff)
}

/// Do what is `next` on a machine that is held `_idle`.
fn switch(over: &dyn Over, host: &str, next: Next, _idle: &Idle) -> Result<Settled> {
    let to = match next {
        Next::Stay => return Ok(Settled::AsItWas),
        Next::Plain => Connection::Plain,
        Next::Tailscale(peer) => match ssh::host_name_for(&peer) {
            Some(host_name) => Connection::Tailscale { host_name },
            None => return Ok(Settled::AsItWas),
        },
    };
    replace(over, host, &to, false)?;
    Ok(Settled::Switched)
}

/// Connect to `host` as `to` says from now on. Whether workers that were
/// running there can still report back ([`Over::replaced`]).
fn replace(over: &dyn Over, host: &str, to: &Connection, cut_off: bool) -> Result<bool> {
    let before = ssh::in_force(host);
    // Not `info`: a command that changes it would print it.
    tracing::debug!(host, ?before, ?to, cut_off, "changing how Shelbi signs in");
    // First, so that nothing opens the old one again once it's closed.
    ssh::set_connection(host, to, cut_off)?;
    ssh::set_approval(host, None);
    remote_session::drop_relay(&Host::Ssh { host: host.to_string() });
    Ok(over.replaced(host, &before))
}

/// The shared connection itself. Tests have none.
trait Over {
    fn has_daemon(&self) -> bool;
    fn is_open(&self, host: &str) -> bool;
    /// Open it again the way it was. It counts as open while someone still has
    /// to approve it.
    fn reopens(&self, host: &str) -> bool;
    /// Close the one that signed in as `before`. With a daemon, also open the
    /// one in force now and check its reverse forward, so that the next dispatch
    /// finds both ready. Without, close the apps' own as well: their windows
    /// connect again.
    ///
    /// Whether the new one carries the reverse forward at the address the old
    /// one had, and it answers: a worker was given that address at launch.
    fn replaced(&self, host: &str, before: &Connection) -> bool;
}

struct OverSsh;

impl Over for OverSsh {
    fn has_daemon(&self) -> bool {
        shelbi_state::daemon_lock_held()
    }

    fn is_open(&self, host: &str) -> bool {
        shelbi_ssh::master_alive(host)
    }

    fn reopens(&self, host: &str) -> bool {
        let opened = shelbi_ssh::not_ready(&Host::Ssh { host: host.to_string() }, REOPEN_DEADLINE);
        matches!(opened, Ok(None)) || ssh::waiting_approval(host).is_some()
    }

    fn replaced(&self, host: &str, before: &Connection) -> bool {
        shelbi_ssh::close_shared(host, before);
        if !self.has_daemon() {
            shelbi_app::launch::ssh::close_shared(host, &shelbi_ssh::opts_for(before));
            return false;
        }
        ready_forward(host)
    }
}

/// Open the shared connection in force to `host` and check its reverse forward,
/// when a project uses the machine. Whether it's where it was, and answers.
fn ready_forward(host: &str) -> bool {
    let projects = declared(host).unwrap_or_default();
    let machines = projects.iter().flat_map(|(_, _, machines)| machines);
    // No project uses it: it's only this computer's recent machine.
    let Some(configured) = machines.map(|m| m.forward).reduce(|a, b| a.or(b)) else { return false };
    let was_at = shelbi_state::effective_forward(host, configured);
    if let Err(e) = shelbi_ssh::ensure_reverse_forward(&Host::Ssh { host: host.to_string() }, configured) {
        tracing::debug!("{host}'s new connection isn't ready: {e}");
        return false;
    }
    shelbi_state::effective_forward(host, configured) == was_at && shelbi_ssh::reverse_forward_works(host, configured)
}

#[cfg(test)]
mod tests;
