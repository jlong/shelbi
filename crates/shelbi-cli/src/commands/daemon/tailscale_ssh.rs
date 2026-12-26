//! The daemon's part in how Shelbi signs in to each machine: it brings a
//! machine in line with the settings once no worker runs there
//! ([`tailscale_ssh::settle`]), and says when a sign-in waits for someone.
//!
//! Only the daemon does this while it runs. A change closes the shared
//! connection and the workers' way back to the hub, so it must have one owner.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use shelbi_core::Result;
use shelbi_orchestrator::tailscale_ssh::{self, Settled};
use shelbi_state::tailnet::ssh;
use shelbi_state::MachineEvent;

use super::tailnet::tell_projects;

/// How soon to look again at a machine, such as one that had a worker.
const RETRY: Duration = Duration::from_secs(5);

/// How soon to try again after something went wrong.
const FAILED_RETRY: Duration = Duration::from_secs(30);

type Settle = Arc<dyn Fn(&str) -> Result<Settled> + Send + Sync>;

pub(super) struct Connections {
    settle: Settle,
    /// The machines being settled now (`None`), and when to look again at the
    /// others.
    due: Arc<Mutex<BTreeMap<String, Option<Instant>>>>,
    /// The machines whose sign-in waits for an approval, as already told. One
    /// stays here through every link it asks with until it's signed in.
    waiting: BTreeSet<String>,
}

impl Connections {
    pub(super) fn new() -> Connections {
        Connections::over(Arc::new(tailscale_ssh::settle))
    }

    fn over(settle: Settle) -> Connections {
        // What an earlier daemon already told isn't told again.
        let waiting = ssh::needing_approval().into_keys().collect();
        Connections { settle, due: Arc::default(), waiting }
    }

    /// Start on every machine there's something to do about, each on a thread
    /// of its own, since it can wait for `ssh`. Without Tailscale this looks at
    /// the times of three files that aren't there.
    pub(super) fn tick(&mut self, now: Instant) {
        for host in self.due_now(now) {
            self.start(host);
        }
        self.tell_approvals();
    }

    /// The machines to start on at `now`, marked as started.
    fn due_now(&self, now: Instant) -> Vec<String> {
        let unsettled = ssh::unsettled();
        let mut due = self.due.lock().unwrap_or_else(|e| e.into_inner());
        due.retain(|host, at| at.is_none() || unsettled.contains(host));
        let is_due = |host: &String| due.get(host).is_none_or(|at| at.is_some_and(|at| now >= at));
        let start: Vec<String> = unsettled.into_iter().filter(is_due).collect();
        due.extend(start.iter().map(|host| (host.clone(), None)));
        start
    }

    fn start(&self, host: String) {
        let (settle, due) = (self.settle.clone(), self.due.clone());
        let work = {
            let host = host.clone();
            move || {
                let again = after(&host, settle(&host));
                due.lock().unwrap_or_else(|e| e.into_inner()).insert(host, Some(Instant::now() + again));
            }
        };
        if let Err(e) = thread::Builder::new().name("shelbi-tailscale-ssh".into()).spawn(work) {
            tracing::debug!("{host}'s connection couldn't be looked at: {e}");
            self.due.lock().unwrap_or_else(|e| e.into_inner()).insert(host, Some(Instant::now() + FAILED_RETRY));
        }
    }

    fn tell_approvals(&mut self) {
        let now = ssh::needing_approval();
        for (host, link) in &now {
            if !self.waiting.contains(host) {
                tell_projects(host, |work| MachineEvent::NeedsApproval { link: link.to_string(), work: work() });
            }
        }
        self.waiting = now.into_keys().collect();
    }
}

/// Say what `settled` means for `host`, and how long to leave it alone.
fn after(host: &str, settled: Result<Settled>) -> Duration {
    match settled {
        Ok(Settled::Waiting(busy)) => {
            tracing::debug!("{host} keeps its connection for now: {}", busy.sentence(host));
            RETRY
        }
        Ok(Settled::CutOff) => {
            tell_projects(host, |work| MachineEvent::CutOff { work: work() });
            RETRY
        }
        Ok(Settled::Switched) => {
            tracing::info!("{host}: changed how Shelbi signs in, as the settings say");
            RETRY
        }
        Ok(Settled::AsItWas) => RETRY,
        Err(e) => {
            tracing::warn!("{host} couldn't be connected to the way the settings say: {e}");
            FAILED_RETRY
        }
    }
}

#[cfg(test)]
#[path = "tailscale_ssh_tests.rs"]
mod tests;
