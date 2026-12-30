//! A simulator's pill (`sim-pills`): the row of job pills along the bottom of
//! a pane also shows the simulators that belong to it, after the jobs.
//!
//! ```text
//! ╭─ alpha ───────────────────────────────────╮╭─ iPhone 17 ───────────╮
//! │  the session                              ││                       │
//! │                                           ││                       │
//! │ ( ● Desktop build )  ( ▯ iPhone 17 )      ││                       │
//! ╰───────────────────────────────────────────╯╰───────────────────────╯
//! ```
//!
//! Which pane a simulator is on goes by the rules a job's does
//! ([`super::pages::Page::sims`], [`super::pages::pane_sims`]). One started by
//! hand, from someone's own terminal, belongs to no pane: opened in a pane
//! from somewhere, it takes the pane it was opened from ([`adopt`]), so its
//! pill stays when its own pane closes. What a client does with a pill is
//! here too: a click ([`click`]) and the right-click menu ([`menu`]).

use shelbi_state::awareness::JobPlace;
use shelbi_state::simulators::Simulator;

use super::layout::Layout;
use super::pages::Page;
use super::{PaneContent, PaneId};
use crate::view::RunningSim;

/// The menu's rows.
pub const OPEN: &str = "Open";
pub const SCREENSHOT: &str = crate::sim_pane::SCREENSHOT;
pub const STOP: &str = "Stop";

/// The pane, in `layout` of `page`, that a simulator opened in another pane
/// was opened from: the one with the focus before, other than `showing`, the
/// pane it is opened in. Only a pane that has pills counts, which is the main
/// one or one with a session, and the main pane when no other does.
pub fn opener(layout: &Layout, showing: Option<&PaneId>) -> Option<PaneId> {
    let has_pills = |id: &PaneId| matches!(layout.pane(id), Some(PaneContent::Main | PaneContent::Session(_)));
    layout
        .recent()
        .iter()
        .filter(|id| Some(*id) != showing)
        .find(|id| has_pills(id))
        .or_else(|| layout.main_pane())
        .cloned()
}

/// What the store records for a simulator whose pill goes on `pane` of
/// `page`: the orchestrator for the Orchestrator's own pane, as a job started
/// there says, and the pane by its id otherwise.
pub fn place_of(page: &Page, layout: &Layout, pane: &PaneId) -> JobPlace {
    match layout.pane(pane) {
        Some(PaneContent::Main) if *page == Page::Orchestrator => JobPlace::Orchestrator,
        _ => JobPlace::Pane(pane.to_string()),
    }
}

/// [`place_of`] the [`opener`] of a simulator opened in `showing` (or split
/// beside the focused pane, with `None`). `None` in a shell tab, whose panes
/// are no project's.
pub fn opened_from(page: Option<&Page>, layout: &Layout, showing: Option<&PaneId>) -> Option<JobPlace> {
    let page = page?;
    let pane = opener(layout, showing)?;
    Some(place_of(page, layout, &pane))
}

/// Give `sim`, opened in a pane of `project` from `place`, its pill there,
/// unless it has one already: a worker's simulator is its worker's, and one
/// with a place keeps it while a pane of it is still `known` (in this
/// window). One of another project's has its pill there. Whether it changed.
pub fn adopt(sim: &mut Simulator, project: &str, place: JobPlace, known: &dyn Fn(&str) -> bool) -> bool {
    if sim.project != project || sim.started_by.is_some() {
        return false;
    }
    let has_one = match &sim.started_in {
        None => false,
        Some(JobPlace::Orchestrator) => true,
        Some(JobPlace::Pane(pane)) => known(pane),
    };
    if has_one || sim.started_in.as_ref() == Some(&place) {
        return false;
    }
    sim.started_in = Some(place);
    true
}

/// The pane of `layout` showing the simulator whose key is `key` (`s3`, or
/// `mac2:s3`).
pub fn showing(layout: &Layout, key: &str) -> Option<PaneId> {
    layout
        .panes()
        .find(|(_, content)| matches!(content, PaneContent::Simulator(sim) if sim.key() == key))
        .map(|(pane, _)| pane.clone())
}

/// What a click on a simulator's pill does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Click {
    /// It is open in this pane already: the pane takes the focus.
    Focus(PaneId),
    /// Open it in a new pane, to the right of the pill's.
    Open,
    /// It failed: say why.
    Why(String),
}

/// What a click on `sim`'s pill does, in the page's `layout` (`None` while
/// the page isn't split).
pub fn click(sim: &RunningSim, layout: Option<&Layout>) -> Click {
    if let Some(reason) = sim.failed() {
        return Click::Why(failed(sim, reason));
    }
    match layout.and_then(|layout| showing(layout, &sim.key())) {
        Some(pane) => Click::Focus(pane),
        None => Click::Open,
    }
}

fn failed(sim: &RunningSim, reason: &str) -> String {
    let reason = reason.trim().trim_end_matches('.');
    let on = sim.machine.as_deref().map(|m| format!(" on {m}")).unwrap_or_default();
    format!("{} ({}{on}) failed: {reason}. Stop it to clear it away.", sim.device, sim.id)
}

/// A row of a pill's menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuAction {
    Open,
    Screenshot,
    Stop,
}

impl MenuAction {
    pub fn label(self) -> &'static str {
        match self {
            MenuAction::Open => OPEN,
            MenuAction::Screenshot => SCREENSHOT,
            MenuAction::Stop => STOP,
        }
    }

    /// A stable name, for a selector.
    pub fn key(self) -> &'static str {
        match self {
            MenuAction::Open => "open",
            MenuAction::Screenshot => "screenshot",
            MenuAction::Stop => "stop",
        }
    }
}

/// A row of the menu, and why it is dimmed when it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    pub action: MenuAction,
    pub disabled: Option<String>,
}

/// The right-click menu of `sim`'s pill: Open, Take Screenshot and Stop. A
/// failed one only stops (which clears it away), and one still starting has
/// no screen to take.
pub fn menu(sim: &RunningSim) -> Vec<MenuRow> {
    let row = |action, disabled: Option<String>| MenuRow { action, disabled };
    let (open, screenshot) = match (&sim.state, sim.failed()) {
        (_, Some(reason)) => {
            let why = failed(sim, reason);
            (Some(why.clone()), Some(why))
        }
        (shelbi_state::simulators::SimState::Starting, _) => {
            (None, Some(format!("{} is still starting.", sim.device)))
        }
        _ => (None, None),
    };
    vec![row(MenuAction::Open, open), row(MenuAction::Screenshot, screenshot), row(MenuAction::Stop, None)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::layout::SplitDir;
    use crate::panes::solve::{Metrics, Rect};
    use crate::panes::{LaunchKind, PaneLaunch, SimPane};
    use chrono::Utc;
    use shelbi_state::awareness::JobStarter;
    use shelbi_state::simulators::{SimDevice, SimPlatform, SimState};

    fn metrics() -> Metrics<u16> {
        Metrics::cells()
    }

    fn area() -> Rect<u16> {
        Rect::new(0, 0, 400, 120)
    }

    /// The main pane, a shell split to its right, and a pane right of that.
    fn three() -> (Layout, PaneId, PaneId, PaneId) {
        let mut layout = Layout::project();
        let main = layout.main_pane().unwrap().clone();
        let shell = layout.split(SplitDir::Right, "/src".into(), area(), &metrics()).unwrap();
        layout.load(&shell, PaneLaunch { kind: LaunchKind::Shell, dir: "/src".into() }).unwrap();
        let third = layout.split(SplitDir::Right, "/src".into(), area(), &metrics()).unwrap();
        (layout, main, shell, third)
    }

    #[test]
    fn a_simulator_opened_in_a_split_is_from_the_pane_it_was_split_from() {
        let (mut layout, main, shell, third) = three();
        assert_eq!(opener(&layout, Some(&third)), Some(shell.clone()), "split from the shell");
        assert_eq!(opener(&layout, None), Some(shell.clone()), "a pane still choosing has no pills");
        layout.focus_pane(&main);
        assert_eq!(opener(&layout, Some(&third)), Some(main.clone()));
        let sim = SimPane { id: "s1".into(), machine: None, device: "iPhone 17".into(), os: String::new(), dir: "/src".into() };
        layout.show_simulator(&third, sim).unwrap();
        layout.focus_pane(&third);
        assert_eq!(opener(&layout, None), Some(main.clone()), "a simulator pane has no pills either");

        let orchestrator = Page::Orchestrator;
        assert_eq!(place_of(&orchestrator, &layout, &main), JobPlace::Orchestrator);
        assert_eq!(place_of(&orchestrator, &layout, &shell), JobPlace::Pane(shell.to_string()));
        let workspace = Page::Workspace("alpha".into());
        assert_eq!(place_of(&workspace, &layout, &main), JobPlace::Pane(main.to_string()), "a worker's page goes by its pane");
        assert_eq!(opened_from(None, &layout, None), None, "a shell tab's panes are nobody's");
        assert_eq!(showing(&layout, "s1"), Some(third));
        assert_eq!(showing(&layout, "s2"), None);
    }

    fn store_sim(by: Option<&str>, place: Option<JobPlace>) -> Simulator {
        Simulator {
            id: "s1".into(),
            project: "p".into(),
            machine: "local".into(),
            platform: SimPlatform::Ios,
            device: SimDevice { name: "iPhone 17".into(), ..Default::default() },
            made: None,
            boot: None,
            state: SimState::Running,
            stopping: false,
            started_by: by.map(|w| JobStarter { workspace: w.into(), agent: None, task: Some("t-1".into()) }),
            started_in: place,
            in_review: false,
            started_at: Utc::now(),
            launched_at: Utc::now(),
            relaunches: 0,
        }
    }

    #[test]
    fn only_a_simulator_with_no_pill_takes_the_pane_it_was_opened_from() {
        let to = JobPlace::Pane("k3v7q2xa".into());
        let known = |pane: &str| pane == "abcdefgh";
        let adopted = |mut sim: Simulator| adopt(&mut sim, "p", to.clone(), &known).then_some(sim.started_in);
        assert_eq!(adopted(store_sim(None, None)), Some(Some(to.clone())), "from someone's own terminal");
        let gone = JobPlace::Pane("zzzzzzzz".into());
        assert_eq!(adopted(store_sim(None, Some(gone))), Some(Some(to.clone())), "its pane was closed");
        assert_eq!(adopted(store_sim(None, Some(JobPlace::Pane("abcdefgh".into())))), None, "its pane is here");
        assert_eq!(adopted(store_sim(None, Some(JobPlace::Orchestrator))), None);
        assert_eq!(adopted(store_sim(Some("alpha"), None)), None, "a worker's stays its worker's");
        let mut other = store_sim(None, None);
        other.project = "q".into();
        assert!(!adopt(&mut other, "p", to, &known), "another project's");
    }

    fn pill(state: SimState) -> RunningSim {
        RunningSim {
            id: "s3".into(),
            machine: None,
            device: "iPhone 17".into(),
            os: "iOS 26.3".into(),
            state,
            started_by: None,
            started_in: Some(JobPlace::Orchestrator),
        }
    }

    #[test]
    fn a_click_focuses_its_pane_opens_it_or_says_why_it_failed() {
        let running = pill(SimState::Running);
        assert_eq!(click(&running, None), Click::Open, "a page that isn't split");
        let (mut layout, _, _, third) = three();
        assert_eq!(click(&running, Some(&layout)), Click::Open);
        let sim = SimPane { id: "s3".into(), machine: None, device: "iPhone 17".into(), os: String::new(), dir: "/src".into() };
        layout.show_simulator(&third, sim).unwrap();
        assert_eq!(click(&running, Some(&layout)), Click::Focus(third));
        let failed = pill(SimState::Failed { reason: "the device didn't boot.".into() });
        assert_eq!(
            click(&failed, Some(&layout)),
            Click::Why("iPhone 17 (s3) failed: the device didn't boot. Stop it to clear it away.".into())
        );
    }

    #[test]
    fn the_menu_dims_what_the_simulator_cant_do_now() {
        let dimmed = |sim: &RunningSim| -> Vec<(&str, bool)> {
            menu(sim).iter().map(|r| (r.action.label(), r.disabled.is_some())).collect()
        };
        assert_eq!(dimmed(&pill(SimState::Running)), [("Open", false), ("Take Screenshot", false), ("Stop", false)]);
        assert_eq!(dimmed(&pill(SimState::Starting)), [("Open", false), ("Take Screenshot", true), ("Stop", false)]);
        let failed = pill(SimState::Failed { reason: "no".into() });
        assert_eq!(dimmed(&failed), [("Open", true), ("Take Screenshot", true), ("Stop", false)]);
    }
}
