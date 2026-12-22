//! Noticing that a workspace isn't being polled.
//!
//! A poll thread that is stuck can't say so, and neither can one whose machine
//! never answers: the workspace just goes on showing the last thing that was
//! known. So each thread leaves a mark here ([`Pulse`]) when it starts a poll
//! and when the poll hears from the workspace's machine, and someone else (the
//! daemon's own watch thread) calls [`check`] to find the ones that have been
//! at it for too long.
//!
//! Time a thread spends asleep between polls doesn't count, however long the
//! project's interval is. Neither does time a machine is known to be offline:
//! that is reported as what it is (`machine_watch`).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use shelbi_state::poll_stalls::{poll_stalls, save_poll_stalls, PollStall};

/// How long a workspace may go unpolled before it's reported. More than a poll
/// takes that waits out its limit on a dead connection more than once.
const LIMIT: Duration = Duration::from_secs(5 * 60);

/// Overrides [`LIMIT`], in milliseconds (tests).
const LIMIT_ENV: &str = "SHELBI_POLL_STALL_MS";

/// How long a workspace may go unpolled before [`check`] reports it.
pub fn limit() -> Duration {
    std::env::var(LIMIT_ENV).ok().and_then(|ms| ms.parse().ok()).map_or(LIMIT, Duration::from_millis)
}

#[derive(Default)]
struct State {
    machine: String,
    /// When the first poll began that hasn't heard from the machine yet.
    trying: Option<(Instant, DateTime<Utc>)>,
    /// Reported as stalled, since then, and not heard from since.
    reported: Option<DateTime<Utc>>,
    /// Heard from after it was reported.
    back: bool,
}

#[derive(Default)]
struct Watch {
    /// By project, then workspace.
    pulses: HashMap<String, BTreeMap<String, Arc<Mutex<State>>>>,
    /// What each project's record says, once this process has written it.
    saved: HashMap<String, BTreeMap<String, PollStall>>,
}

static WATCH: LazyLock<Mutex<Watch>> = LazyLock::new(Mutex::default);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

/// One poll thread's marks. Dropping it ends the watch on its workspace.
pub(crate) struct Pulse {
    project: String,
    workspace: String,
    state: Arc<Mutex<State>>,
}

impl Pulse {
    pub(crate) fn start(project: &str, workspace: &str) -> Self {
        // One that a daemon before this one reported is still out until it's
        // heard from, and then said to be back.
        let known = poll_stalls(project).remove(workspace);
        let state = Arc::new(Mutex::new(State {
            machine: known.as_ref().map(|k| k.machine.clone()).unwrap_or_default(),
            reported: known.map(|k| k.since),
            ..State::default()
        }));
        lock(&WATCH).pulses.entry(project.into()).or_default().insert(workspace.into(), state.clone());
        Self { project: project.into(), workspace: workspace.into(), state }
    }

    /// A poll starts, of a workspace on `machine`.
    pub(crate) fn trying(&self, machine: &str) {
        let mut state = lock(&self.state);
        if state.machine != machine {
            state.machine = machine.into();
        }
        state.trying.get_or_insert_with(|| (Instant::now(), Utc::now()));
    }

    /// The poll ended, having heard from the machine.
    pub(crate) fn heard(&self) {
        let mut state = lock(&self.state);
        state.trying = None;
        state.back = state.reported.is_some();
    }

    /// The machine is known to be offline, so nothing is asked of it.
    pub(crate) fn not_asking(&self) {
        lock(&self.state).trying = None;
    }
}

impl Drop for Pulse {
    fn drop(&mut self) {
        let mut watch = lock(&WATCH);
        let Some(pulses) = watch.pulses.get_mut(&self.project) else { return };
        // Not another thread's: the project may have been closed and opened
        // again while this one was stuck.
        if pulses.get(&self.workspace).is_some_and(|state| Arc::ptr_eq(state, &self.state)) {
            pulses.remove(&self.workspace);
        }
    }
}

/// Workspaces of one project on one machine that stopped being polled, or are
/// polled again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub project: String,
    pub machine: String,
    pub workspaces: Vec<String>,
    /// When the polls that got nowhere began. `None`: they are polled again.
    pub since: Option<DateTime<Utc>>,
}

/// What changed since the last call: each workspace that has gone unpolled for
/// `limit` is said once, and once more when it's back. Records the ones that
/// are out for everything that shows a workspace ([`poll_stalls`]).
///
/// It takes no lock a poll thread holds while it waits for anything.
pub fn check(limit: Duration) -> Vec<Change> {
    let mut watch = lock(&WATCH);
    let mut changes: BTreeMap<(String, String, bool), Change> = BTreeMap::new();
    let mut records: BTreeMap<String, BTreeMap<String, PollStall>> = BTreeMap::new();
    for project in watch.saved.keys() {
        records.insert(project.clone(), BTreeMap::new());
    }
    for (project, pulses) in &watch.pulses {
        let record = records.entry(project.clone()).or_default();
        for (workspace, state) in pulses {
            let mut state = lock(state);
            let mut change = |since: Option<DateTime<Utc>>, machine: &str| {
                let key = (project.clone(), machine.to_string(), since.is_some());
                let change = changes.entry(key).or_insert_with(|| Change {
                    project: project.clone(),
                    machine: machine.into(),
                    workspaces: Vec::new(),
                    since,
                });
                change.workspaces.push(workspace.clone());
                change.since = change.since.min(since);
            };
            if std::mem::take(&mut state.back) {
                state.reported = None;
                change(None, &state.machine);
            }
            if let (None, Some((began, since))) = (state.reported, state.trying) {
                if began.elapsed() >= limit {
                    state.reported = Some(since);
                    change(Some(since), &state.machine);
                }
            }
            if let Some(since) = state.reported {
                record.insert(workspace.clone(), PollStall { machine: state.machine.clone(), since });
            }
        }
    }
    for (project, record) in records {
        if watch.saved.get(&project) == Some(&record) {
            continue;
        }
        match save_poll_stalls(&project, &record) {
            Ok(()) => drop(watch.saved.insert(project, record)),
            Err(e) => tracing::warn!(%project, error = %e, "couldn't record which workspaces aren't polled"),
        }
    }
    changes.into_values().collect()
}

/// `project` closed: stop watching its workspaces, a stuck one's thread
/// included.
pub fn forget(project: &str) {
    let mut watch = lock(&WATCH);
    watch.pulses.remove(project);
    watch.saved.remove(project);
    if let Err(e) = save_poll_stalls(project, &BTreeMap::new()) {
        tracing::warn!(%project, error = %e, "couldn't clear which workspaces aren't polled");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Duration = Duration::ZERO;
    const LATER: Duration = Duration::from_secs(3600);

    /// The changes in `project`, which no other test uses.
    fn seen(project: &str, limit: Duration) -> Vec<(String, Vec<String>, bool)> {
        check(limit)
            .into_iter()
            .filter(|c| c.project == project)
            .map(|c| (c.machine, c.workspaces, c.since.is_some()))
            .collect()
    }

    fn stalled(project: &str) -> Vec<String> {
        poll_stalls(project).into_keys().collect()
    }

    #[test]
    fn a_stuck_poll_is_said_once_and_so_is_its_return() {
        let _home = crate::test_lock::isolated_home();
        let project = "watch-once";
        let (india, juliet, local) =
            (Pulse::start(project, "india"), Pulse::start(project, "juliet"), Pulse::start(project, "alpha"));
        india.trying("mac2");
        juliet.trying("mac2");
        local.trying("hub");
        local.heard();
        assert_eq!(seen(project, LATER), [], "they have time left");
        // One line for the machine, naming who is on it.
        let both = vec!["india".to_string(), "juliet".to_string()];
        assert_eq!(seen(project, NOW), [("mac2".to_string(), both.clone(), true)]);
        assert_eq!(stalled(project), both);
        assert_eq!(seen(project, NOW), [], "said already");

        // The next try hasn't got anywhere either.
        india.trying("mac2");
        assert_eq!(seen(project, NOW), []);
        india.heard();
        assert_eq!(seen(project, NOW), [("mac2".to_string(), vec!["india".to_string()], false)]);
        assert_eq!(stalled(project), ["juliet"]);

        // It can happen again.
        india.trying("mac2");
        assert_eq!(seen(project, NOW), [("mac2".to_string(), vec!["india".to_string()], true)]);
    }

    #[test]
    fn a_thread_that_sleeps_or_leaves_an_offline_machine_alone_is_not_stuck() {
        let _home = crate::test_lock::isolated_home();
        let project = "watch-quiet";
        let pulse = Pulse::start(project, "india");
        assert_eq!(seen(project, NOW), [], "it hasn't polled yet");
        pulse.trying("mac2");
        pulse.heard();
        assert_eq!(seen(project, NOW), []);
        pulse.trying("mac2");
        pulse.not_asking();
        assert_eq!(seen(project, NOW), []);

        // One already reported stays so while the machine is offline: nobody
        // knows better yet.
        pulse.trying("mac2");
        assert_eq!(seen(project, NOW).len(), 1);
        pulse.not_asking();
        assert_eq!(seen(project, NOW), []);
        assert_eq!(stalled(project), ["india"]);
    }

    #[test]
    fn one_reported_before_a_restart_is_said_to_be_back() {
        let _home = crate::test_lock::isolated_home();
        let project = "watch-restart";
        let since = Utc::now() - chrono::Duration::hours(3);
        let before = PollStall { machine: "mac2".into(), since };
        save_poll_stalls(project, &[("india".to_string(), before)].into()).unwrap();
        let pulse = Pulse::start(project, "india");
        pulse.trying("mac2");
        assert_eq!(seen(project, NOW), [], "said by the daemon before");
        assert_eq!(poll_stalls(project)["india"].since, since);
        pulse.heard();
        assert_eq!(seen(project, NOW), [("mac2".to_string(), vec!["india".to_string()], false)]);
        assert_eq!(stalled(project), [""; 0]);
    }

    #[test]
    fn a_closed_project_is_forgotten_even_with_a_thread_still_stuck() {
        let _home = crate::test_lock::isolated_home();
        let project = "watch-closed";
        let stuck = Pulse::start(project, "india");
        stuck.trying("mac2");
        assert_eq!(seen(project, NOW).len(), 1);
        forget(project);
        assert_eq!(stalled(project), [""; 0]);
        assert_eq!(seen(project, NOW), []);

        // Opened again, with a thread of its own. The old one's end isn't its.
        let fresh = Pulse::start(project, "india");
        drop(stuck);
        fresh.trying("mac2");
        assert_eq!(seen(project, NOW).len(), 1);
        drop(fresh);
        seen(project, NOW);
        assert_eq!(stalled(project), [""; 0], "a workspace that is gone isn't out");
    }
}
