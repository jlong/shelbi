//! Setting up a project's docs, as both clients show it (`docs-setup-progress`):
//! the steps, which one is running, whether it's slow, and where it failed.
//!
//! ```text
//!  Setting up your docs
//!
//!  ✓ Saved the project’s settings
//!  ◌ Checking GitHub for docs/planning…
//!    Create the docs branch
//!    Add starter files
//!
//!  This is taking longer than usual. It stops by itself after 2 minutes.
//! ```
//!
//! [`SetupProgress`] is the state. The Documentation pane's first run
//! ([`crate::docs_onboarding`]) and Settings ▸ Documentation
//! ([`crate::settings::docs`]) each hold one, so they read the same. The
//! first step, the save of the project's settings, is the client's own. The
//! rest are the hub's ([`DocsStatus::setup`]): a client asks where the hub is
//! every [`POLL`] while a setup runs ([`SetupProgress::poll_due`]) and never
//! guesses. An older hub names no steps, so its setup shows as one.
//!
//! A setup may be the hub's own (its clock retries a failed one, another
//! client asked for it, or this client did and then left the page): the first
//! status that says so starts one here, and shows the same steps.

use std::time::{Duration, Instant};

use crate::docs::{DocsReply, DocsSetup, DocsSetupLine, DocsStatus};
use crate::settings::machine_check::StageState;

/// Over the steps while they run.
pub const TITLE: &str = "Setting up your docs";
/// Over the steps once one failed.
pub const FAILED_TITLE: &str = "Couldn’t set up your docs";
/// A failed setup's buttons.
pub const TRY_AGAIN: &str = "Try Again";
pub const BACK: &str = "Back";

/// How often the hub is asked where its setup is.
pub const POLL: Duration = Duration::from_millis(500);
/// How long an answer may take before the hub is asked again.
const POLL_LOST: Duration = Duration::from_secs(10);
/// How long a step runs before it's called slow.
pub const SLOW_AFTER: Duration = Duration::from_secs(10);

/// The client's step: the `docs:` block's save.
const SAVING: &str = "Saving the project’s settings…";
const SAVED: &str = "Saved the project’s settings";
const SAVE_FAILED: &str = "Couldn’t save the project’s settings";
/// The hub's work as one step, while it hasn't said which it's on.
const HUB_RUNNING: &str = "Setting up the docs…";
const HUB_FAILED: &str = "Couldn’t set up the docs";
/// A setup that ended with no docs and no reason.
const NOT_SET_UP: &str = "The hub didn’t set the docs up.";

/// One step, as drawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub text: String,
    pub state: StageState,
    /// Why it failed, under it.
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Phase {
    /// The project's settings are being saved.
    Saving,
    /// This client asked the hub for the setup and waits for its answer.
    Asked,
    /// The hub is setting the docs up; a status says when it's over.
    Hub,
    /// The save failed, for this reason.
    SaveFailed(String),
    /// The hub's setup failed. The steps say where, unless the hub didn't:
    /// then this is all there is.
    HubFailed(String),
}

#[derive(Debug, Clone)]
struct Run {
    phase: Phase,
    /// This client pressed Set up docs.
    mine: bool,
    /// The hub's steps as last read, and when.
    setup: Option<DocsSetup>,
    read_at: Instant,
    /// When the client's own step began (the spinner's clock too).
    began: Instant,
}

/// How a status or an answer left the setup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Nothing ended.
    Unchanged,
    /// The docs are set up. `mine` when this client's Set up docs did it.
    SetUp { mine: bool },
    /// It failed ([`SetupProgress::steps`] says where).
    Failed,
}

/// Where a setup of the docs stands, or that none shows. See the module docs.
#[derive(Debug, Clone, Default)]
pub struct SetupProgress {
    run: Option<Run>,
    /// Back was pressed on a failure: it stays put away until another setup.
    dismissed: bool,
    /// When the hub was last asked, and whether it has answered.
    asked: Option<Instant>,
    answered: bool,
}

impl SetupProgress {
    /// Whether a setup shows: one that runs, or one that failed and hasn't
    /// been put away.
    pub fn shows(&self) -> bool {
        self.run.is_some()
    }

    /// Whether a setup runs.
    pub fn busy(&self) -> bool {
        self.run.as_ref().is_some_and(|r| matches!(r.phase, Phase::Saving | Phase::Asked | Phase::Hub))
    }

    /// Whether the setup that shows failed.
    pub fn failed(&self) -> bool {
        self.shows() && !self.busy()
    }

    /// Set up docs (or Try Again) was pressed: the settings are saved first
    /// (`saves`), or they already say what was chosen and the hub is asked.
    pub fn begin(&mut self, saves: bool) {
        let now = Instant::now();
        *self = SetupProgress {
            run: Some(Run {
                phase: if saves { Phase::Saving } else { Phase::Asked },
                mine: true,
                setup: None,
                read_at: now,
                began: now,
            }),
            ..SetupProgress::default()
        };
    }

    /// The settings are saved, and the hub is asked.
    pub fn saved(&mut self) {
        if let Some(run) = self.run.as_mut().filter(|r| r.phase == Phase::Saving) {
            run.phase = Phase::Asked;
        }
    }

    /// The settings didn't save, for `why`.
    pub fn save_failed(&mut self, why: &str) {
        if let Some(run) = self.run.as_mut().filter(|r| r.phase == Phase::Saving) {
            run.phase = Phase::SaveFailed(why.to_string());
        }
    }

    /// The hub answered this client's request for a setup.
    pub fn replied(&mut self, reply: &DocsReply) -> Outcome {
        match reply {
            DocsReply::Status(s) if s.set_up => self.end(),
            DocsReply::Status(s) if s.setting_up => {
                // It had already begun (another client, its own clock): a
                // status says how it ends.
                if let Some(run) = self.run.as_mut() {
                    run.phase = Phase::Hub;
                }
                self.read(s.setup.clone());
                Outcome::Unchanged
            }
            DocsReply::Status(s) => self.fail(s.setup_error.as_deref().unwrap_or(NOT_SET_UP), s.setup.clone()),
            DocsReply::Failed(f) => self.fail(&f.message, f.setup.clone()),
            other => self.fail(&format!("The hub answered something else ({other:?})."), None),
        }
    }

    /// The hub's status was read. `follow` when a setup this client didn't
    /// ask for, running or failed, should show here (not over a form someone
    /// is filling in).
    pub fn status(&mut self, status: &DocsStatus, follow: bool) -> Outcome {
        self.answered = true;
        let phase = self.run.as_ref().map(|r| r.phase.clone());
        if status.setting_up {
            match phase {
                // Another setup, on the settings as they were.
                Some(Phase::Saving) => {}
                Some(Phase::Asked | Phase::Hub) => self.read(status.setup.clone()),
                Some(Phase::SaveFailed(_) | Phase::HubFailed(_)) | None if follow => {
                    let now = Instant::now();
                    self.dismissed = false;
                    self.run = Some(Run {
                        phase: Phase::Hub,
                        mine: false,
                        setup: status.setup.clone(),
                        read_at: now,
                        began: now,
                    });
                }
                _ => {}
            }
            return Outcome::Unchanged;
        }
        match phase {
            // Read before the hub took this client's request: its answer to
            // that says how it went.
            Some(Phase::Saving | Phase::Asked) => Outcome::Unchanged,
            Some(_) if status.set_up => self.end(),
            Some(Phase::Hub) => match &status.setup_error {
                Some(why) => self.fail(why, status.setup.clone()),
                None if self.run.as_ref().is_some_and(|r| r.mine) => self.fail(NOT_SET_UP, None),
                // The hub gave it up without a word (it restarted).
                None => {
                    self.run = None;
                    Outcome::Unchanged
                }
            },
            None => match &status.setup_error {
                Some(why) if follow && !self.dismissed && !status.set_up => self.fail(why, status.setup.clone()),
                _ => Outcome::Unchanged,
            },
            Some(Phase::SaveFailed(_) | Phase::HubFailed(_)) => Outcome::Unchanged,
        }
    }

    /// The status couldn't be read.
    pub fn status_failed(&mut self) {
        self.answered = true;
    }

    /// Back on a failure: put it away.
    pub fn dismiss(&mut self) {
        if self.failed() {
            self.run = None;
            self.dismissed = true;
        }
    }

    fn read(&mut self, setup: Option<DocsSetup>) {
        if let (Some(run), Some(setup)) = (self.run.as_mut(), setup) {
            run.setup = Some(setup);
            run.read_at = Instant::now();
        }
    }

    fn end(&mut self) -> Outcome {
        let mine = self.run.take().is_some_and(|r| r.mine);
        Outcome::SetUp { mine }
    }

    fn fail(&mut self, why: &str, setup: Option<DocsSetup>) -> Outcome {
        let now = Instant::now();
        let mine = self.run.as_ref().is_some_and(|r| r.mine);
        self.run = Some(Run { phase: Phase::HubFailed(sentence(why)), mine, setup, read_at: now, began: now });
        Outcome::Failed
    }

    /// Whether to ask the hub where it is now. `true` counts as asking: the
    /// client reads the status and hands it to [`Self::status`] (or says
    /// [`Self::status_failed`]).
    pub fn poll_due(&mut self, now: Instant) -> bool {
        if !self.run.as_ref().is_some_and(|r| matches!(r.phase, Phase::Asked | Phase::Hub)) {
            return false;
        }
        let since = self.asked.map(|at| now.saturating_duration_since(at));
        let due = since.is_none_or(|s| if self.answered { s >= POLL } else { s >= POLL_LOST });
        if due {
            self.asked = Some(now);
            self.answered = false;
        }
        due
    }

    // --- what shows ---------------------------------------------------------

    /// The title over the steps.
    pub fn title(&self) -> &'static str {
        if self.failed() {
            FAILED_TITLE
        } else {
            TITLE
        }
    }

    /// The steps, in order.
    pub fn steps(&self) -> Vec<Step> {
        let Some(run) = &self.run else {
            return Vec::new();
        };
        let step = |text: &str, state, detail| Step { text: text.to_string(), state, detail };
        let mut out = match &run.phase {
            Phase::Saving => return vec![step(SAVING, StageState::Running, None)],
            Phase::SaveFailed(why) => {
                return vec![step(SAVE_FAILED, StageState::Failed, Some(sentence(why)))];
            }
            _ => vec![step(SAVED, StageState::Passed, None)],
        };
        let hub = run.setup.as_ref().map_or(&[][..], |s| &s.steps);
        out.extend(hub.iter().map(|l| step(&l.text, l.state, l.detail.clone())));
        if hub.is_empty() {
            out.push(match &run.phase {
                Phase::HubFailed(why) => step(HUB_FAILED, StageState::Failed, Some(why.clone())),
                _ => step(HUB_RUNNING, StageState::Running, None),
            });
        }
        out
    }

    /// The step running now, for a place with room for one line.
    pub fn current(&self) -> Option<String> {
        self.steps().into_iter().find(|s| s.state == StageState::Running).map(|s| s.text)
    }

    /// Under the steps once the one running has taken [`SLOW_AFTER`]: that
    /// it's slow, and when the hub stops it.
    pub fn slow_note(&self, now: Instant) -> Option<String> {
        const SLOW: &str = "This is taking longer than usual.";
        let run = self.run.as_ref().filter(|_| self.busy())?;
        let line: Option<(&DocsSetupLine, u64)> = run
            .setup
            .as_ref()
            .filter(|_| run.phase != Phase::Saving)
            .and_then(|s| s.steps.iter().find(|l| l.state == StageState::Running).map(|l| (l, s.running_ms)));
        let (running, limit) = match line {
            Some((line, ms)) => {
                (now.saturating_duration_since(run.read_at) + Duration::from_millis(ms), Some(line.limit_secs))
            }
            None => (now.saturating_duration_since(run.began), None),
        };
        if running < SLOW_AFTER {
            return None;
        }
        Some(match limit {
            Some(secs) => format!("{SLOW} It stops by itself after {}.", length(secs)),
            None => SLOW.to_string(),
        })
    }

    /// How long the setup has shown, for a spinner's frame.
    pub fn elapsed(&self, now: Instant) -> Duration {
        self.run.as_ref().map_or(Duration::ZERO, |r| now.saturating_duration_since(r.began))
    }
}

/// `secs` in words: whole minutes as minutes.
fn length(secs: u64) -> String {
    let (n, unit) = if secs >= 60 && secs.is_multiple_of(60) { (secs / 60, "minute") } else { (secs, "second") };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

/// `msg` as a sentence: its first letter capitalized.
fn sentence(msg: &str) -> String {
    let mut chars = msg.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

#[cfg(test)]
#[path = "docs_setup_tests.rs"]
mod tests;
