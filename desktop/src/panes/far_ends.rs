//! The far panes this Mac closed but couldn't end (`remote-shells`).
//!
//! Closing a pane on another machine ends its session there. When that
//! machine can't be reached the session goes on running, so it is written
//! down here first and struck off only once the far side says it's gone.
//! What is left is ended the next time Shelbi has that machine
//! ([`FarEnds::settle`]), in this run of the app or a later one: the list is
//! kept in [`FILE_NAME`] under the Shelbi home on this Mac.
//!
//! A pane's id is never used again once its pane is closed, so ending one
//! late can't end another pane.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gpui::{App, Global};
use serde::{Deserialize, Serialize};
use shelbi_app::panes::PaneId;
use shelbi_app::session::remote::{RemotePaneError, RemoteSessionConnector};

/// The list, under the Shelbi home.
pub const FILE_NAME: &str = "desktop-far-ends.json";

/// How long after a round that left something a machine is asked again.
const RETRY: Duration = Duration::from_secs(30);

/// One closed pane whose session may still run on its machine.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FarEnd {
    pub host: String,
    /// Its project there (empty for a shell tab's pane).
    #[serde(default)]
    pub project: String,
    pub id: PaneId,
}

#[derive(Default)]
struct State {
    owed: BTreeSet<FarEnd>,
    path: Option<PathBuf>,
    /// The machines being asked now, and when one may be asked again.
    asking: HashMap<String, Option<Instant>>,
}

/// The app's list. Clones share it.
#[derive(Clone, Default)]
pub struct FarEnds(Arc<Mutex<State>>);

impl Global for FarEnds {}

/// The app's list, read from its file the first time (when the app saves).
pub fn of(cx: &mut App) -> FarEnds {
    if let Some(ends) = cx.try_global::<FarEnds>() {
        return ends.clone();
    }
    let path = crate::app::persists(cx)
        .then(|| shelbi_state::shelbi_home().ok())
        .flatten()
        .map(|home| home.join(FILE_NAME));
    let ends = FarEnds::kept_in(path);
    cx.set_global(ends.clone());
    ends
}

/// What the user is told when what they closed on `host` couldn't be ended.
pub fn still_running(host: &str) -> String {
    let host = shelbi_app::remote_window::bare_host(host);
    format!("Can't reach {host}. What you closed keeps running there until Shelbi reconnects.")
}

impl FarEnds {
    /// The list kept at `path` (`None`: in memory only).
    pub fn kept_in(path: Option<PathBuf>) -> FarEnds {
        let owed = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        FarEnds(Arc::new(Mutex::new(State {
            owed,
            path,
            asking: HashMap::new(),
        })))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Write `ends` down. Blocking: a small file write.
    pub fn owe(&self, ends: impl IntoIterator<Item = FarEnd>) {
        let mut state = self.lock();
        let before = state.owed.len();
        state.owed.extend(ends);
        if state.owed.len() != before {
            state.save();
        }
    }

    fn paid(&self, end: &FarEnd) {
        let mut state = self.lock();
        if state.owed.remove(end) {
            state.save();
        }
    }

    /// The panes of `ends` are open again: they aren't to be ended.
    pub fn keep(&self, ends: &[FarEnd]) {
        for end in ends {
            self.paid(end);
        }
    }

    /// End pane `end` with `now`, written down until that worked. `Err` says
    /// it is still running there, for the user. Blocking.
    pub fn end(&self, end: &FarEnd, now: impl FnOnce() -> Result<(), RemotePaneError>) -> Result<(), String> {
        self.owe([end.clone()]);
        match now() {
            Ok(()) => {
                self.paid(end);
                Ok(())
            }
            Err(error) => {
                tracing::warn!(host = end.host, %error, "couldn't end a far pane's session: tried again on reconnect");
                Err(still_running(&end.host))
            }
        }
    }

    /// The machines with something left to end that may be asked at `now`.
    pub fn due(&self, now: Instant) -> BTreeSet<String> {
        let state = self.lock();
        let free = |host: &String| match state.asking.get(host) {
            None => true,
            Some(None) => false,
            Some(Some(after)) => now >= *after,
        };
        state.owed.iter().map(|e| e.host.clone()).filter(free).collect()
    }

    /// `host` is being asked (one round at a time).
    pub fn begin(&self, host: &str) {
        self.lock().asking.insert(host.to_string(), None);
    }

    /// End what is left on `host` over `sessions`, its connection, after
    /// [`Self::begin`]. Blocking.
    pub fn settle(&self, host: &str, sessions: &RemoteSessionConnector, now: Instant) {
        let ends: Vec<FarEnd> = self.lock().owed.iter().filter(|e| e.host == host).cloned().collect();
        for end in &ends {
            match sessions.end_pane(&end.project, &end.id) {
                Ok(()) => self.paid(end),
                Err(error) => {
                    tracing::warn!(host, %error, "a closed far pane still couldn't be ended");
                    if matches!(error, RemotePaneError::Unreachable(_)) {
                        break;
                    }
                }
            }
        }
        let mut state = self.lock();
        if state.owed.iter().any(|e| e.host == host) {
            state.asking.insert(host.to_string(), Some(now + RETRY));
        } else {
            state.asking.remove(host);
        }
    }

    /// What is left to end.
    #[cfg(test)]
    pub fn owed(&self) -> Vec<FarEnd> {
        self.lock().owed.iter().cloned().collect()
    }
}

impl State {
    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Err(error) = crate::window_state::write_json(path, &self.owed) {
            tracing::warn!(%error, "couldn't save the far panes left to end");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(host: &str, id: &str) -> FarEnd {
        FarEnd {
            host: host.into(),
            project: String::new(),
            id: serde_json::from_value(serde_json::json!(id)).unwrap(),
        }
    }

    #[test]
    fn a_far_pane_that_couldnt_be_ended_is_kept_until_it_is() {
        let dir = std::env::temp_dir().join(format!("shelbi-far-ends-{}", std::process::id()));
        let path = dir.join(FILE_NAME);
        let ends = FarEnds::kept_in(Some(path.clone()));
        let (a, b) = (end("jlong@devbox", "aaaaaaaa"), end("mac2", "bbbbbbbb"));

        // Ended at once: nothing is left.
        assert_eq!(ends.end(&a, || Ok(())), Ok(()));
        assert!(ends.owed().is_empty());

        // Out of reach: the user is told, and a later run still knows.
        let said = ends.end(&a, || Err(RemotePaneError::Unreachable("down".into())));
        assert_eq!(
            said,
            Err("Can't reach devbox. What you closed keeps running there until Shelbi reconnects.".into())
        );
        ends.owe([b.clone()]);
        let later = FarEnds::kept_in(Some(path));
        assert_eq!(later.owed(), [a.clone(), b]);

        // One round per machine at a time.
        let now = Instant::now();
        assert_eq!(later.due(now), BTreeSet::from(["jlong@devbox".to_string(), "mac2".into()]));
        later.begin("mac2");
        assert_eq!(later.due(now), BTreeSet::from(["jlong@devbox".to_string()]));
        let _ = std::fs::remove_dir_all(dir);
    }
}
