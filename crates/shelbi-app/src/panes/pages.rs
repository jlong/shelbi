//! Which page a split belongs to (`Plans/split-panes.md` 2.1).
//!
//! In a project tab every item of the sidebar is a [`Page`] with a split
//! layout of its own: the Orchestrator, Issues, each workspace, each review.
//! A client shows one page's layout at a time and keeps the others, their
//! sessions running, for when the user comes back. Moving around inside a
//! page (another document, an open issue) stays on the page. Settings is no
//! page: it shows no splits.
//!
//! What the two clients share about it is here: a page's key and its form in
//! `panes.json` ([`Page::key`]), when a page is gone ([`Page::is_gone`]), and
//! what then becomes of its panes ([`leaving`], [`new_home`]). A desktop
//! shell tab has one layout and no pages.

use std::fmt;

use super::{PaneContent, MAX_PANES};
use crate::nav::View;
use crate::session::PaneActivity;
use crate::view::{RunningJob, SidebarModel};

/// The session name the orchestrator's chat is shown under ([`View::Session`]).
const ORCHESTRATOR_SESSION: &str = "orch";

/// One item of a project tab's sidebar, with a split layout of its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Page {
    /// The orchestrator's chat: where a layout from before pages opens, and
    /// where a gone page's running panes go.
    Orchestrator,
    Issues,
    Docs,
    Changelog,
    Activity,
    Machines,
    Jobs,
    Reminders,
    /// A workspace, by name.
    Workspace(String),
    /// A review or a result to accept, by its issue.
    Review(String),
}

/// The pages every project always has, in the order a gone page's panes look
/// for room in.
pub const PERMANENT: [Page; 8] = [
    Page::Orchestrator,
    Page::Issues,
    Page::Docs,
    Page::Changelog,
    Page::Activity,
    Page::Machines,
    Page::Jobs,
    Page::Reminders,
];

const WORKSPACE: &str = "workspace:";
const REVIEW: &str = "review:";

impl Page {
    /// The page `view` is on.
    pub fn of(view: &View) -> Page {
        match view {
            View::Issues => Page::Issues,
            View::Docs => Page::Docs,
            View::Changelog => Page::Changelog,
            View::Activity => Page::Activity,
            View::Machines => Page::Machines,
            View::Jobs => Page::Jobs,
            View::Reminders => Page::Reminders,
            View::Session(name) if name == ORCHESTRATOR_SESSION => Page::Orchestrator,
            View::Session(name) => Page::Workspace(name.clone()),
        }
    }

    /// The page's name in `panes.json`. [`Self::parse`] reads it back.
    pub fn key(&self) -> String {
        match self {
            Page::Orchestrator => "orchestrator".into(),
            Page::Issues => "issues".into(),
            Page::Docs => "docs".into(),
            Page::Changelog => "changelog".into(),
            Page::Activity => "activity".into(),
            Page::Machines => "machines".into(),
            Page::Jobs => "jobs".into(),
            Page::Reminders => "reminders".into(),
            Page::Workspace(name) => format!("{WORKSPACE}{name}"),
            Page::Review(issue) => format!("{REVIEW}{issue}"),
        }
    }

    /// The page named `key`: `None` for one this build doesn't have.
    pub fn parse(key: &str) -> Option<Page> {
        let named = |rest: &str| (!rest.is_empty()).then(|| rest.to_string());
        if let Some(name) = key.strip_prefix(WORKSPACE) {
            return named(name).map(Page::Workspace);
        }
        if let Some(issue) = key.strip_prefix(REVIEW) {
            return named(issue).map(Page::Review);
        }
        PERMANENT.into_iter().find(|page| page.key() == key)
    }

    /// Whether `model`, the project's sidebar as just read, no longer has
    /// this page: its issue left review, its workspace was removed. False
    /// while the model can't say ([`SidebarModel::knows_its_rows`]), and
    /// always for the pages every project has.
    pub fn is_gone(&self, model: &SidebarModel) -> bool {
        match self {
            Page::Workspace(name) => model.knows_its_rows() && !model.workspaces.iter().any(|w| w.name == *name),
            Page::Review(issue) => model.knows_its_rows() && !model.reviews.iter().any(|r| r.task_id == *issue),
            _ => false,
        }
    }

    /// The running jobs that belong to this page's main pane, oldest first,
    /// by `model`, the sidebar of the project the page is in: on the
    /// Orchestrator those no workspace started, on a workspace its own, and
    /// on a review those of the slot it is loaded on. Every other page has
    /// none. `model` holds one project's jobs, so a workspace of the same
    /// name elsewhere never comes into it.
    pub fn jobs<'a>(&self, model: &'a SidebarModel) -> Vec<&'a RunningJob> {
        let starter = match self {
            Page::Orchestrator => None,
            Page::Workspace(name) => Some(name.as_str()),
            Page::Review(issue) => {
                let slot = model.reviews.iter().find(|r| r.task_id == *issue).and_then(|r| r.workspace.as_deref());
                match slot {
                    Some(slot) => Some(slot),
                    None => return Vec::new(),
                }
            }
            _ => return Vec::new(),
        };
        model.running_jobs.iter().filter(|job| job.workspace.as_deref() == starter).collect()
    }
}

/// The page as a sentence names it: "the Orchestrator", "workspace alpha".
impl fmt::Display for Page {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Page::Orchestrator => f.write_str("the Orchestrator"),
            Page::Issues => f.write_str("Issues"),
            Page::Docs => f.write_str("the Documentation"),
            Page::Changelog => f.write_str("the Changelog"),
            Page::Activity => f.write_str("Activity"),
            Page::Machines => f.write_str("Machines"),
            Page::Jobs => f.write_str("Jobs"),
            Page::Reminders => f.write_str("Reminders"),
            Page::Workspace(name) => write!(f, "workspace {name}"),
            Page::Review(issue) => write!(f, "review {issue}"),
        }
    }
}

/// What becomes of a pane whose page is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Leaving {
    /// Nothing runs in it (it was still choosing, or shows how its program
    /// ended): it goes with its page.
    Drop,
    /// A shell sitting at its prompt: its session ends.
    Close,
    /// Something runs in it, or nobody can say: it moves to another page
    /// ([`new_home`]), its session untouched.
    Move,
}

/// What becomes of a pane showing `content` when its page is gone. `over`
/// says its program is known to have ended; `activity` is what its session
/// said it is doing ([`needs_asking`] says when to ask).
pub fn leaving(content: &PaneContent, over: bool, activity: PaneActivity) -> Leaving {
    match content {
        PaneContent::Main | PaneContent::Choosing { .. } => Leaving::Drop,
        PaneContent::Session(_) if over || activity == PaneActivity::Ended => Leaving::Drop,
        PaneContent::Session(launch) if launch.kind.is_shell() && activity == PaneActivity::AtPrompt => {
            Leaving::Close
        }
        PaneContent::Session(_) => Leaving::Move,
    }
}

/// Whether [`leaving`] depends on what the pane's session is doing: it is a
/// session pane, not known to be over.
pub fn needs_asking(content: &PaneContent, over: bool) -> bool {
    !over && content.is_session()
}

/// The page a gone page's pane moves to, given how many panes each page has:
/// the Orchestrator, or the next page every project has when it is full.
/// `None` when every one is full (the pane then stays where it is).
pub fn new_home(panes: &dyn Fn(&Page) -> usize) -> Option<Page> {
    PERMANENT.into_iter().find(|page| panes(page) < MAX_PANES)
}

/// The toast for the panes that moved when `from` went away: what each runs
/// (its [`crate::panes::launch::program_label`]) and the page it is on now.
/// `None` when none did.
pub fn moved_note(from: &Page, moved: &[(String, Page)]) -> Option<String> {
    let what = match moved {
        [] => return None,
        [(one, _)] => format!("{one} moved"),
        many => format!("{} panes moved", many.len()),
    };
    let mut to: Vec<String> = Vec::new();
    for (_, page) in moved {
        let page = page.to_string();
        if !to.contains(&page) {
            to.push(page);
        }
    }
    let to = to.join(" and ");
    let why = match from {
        Page::Review(issue) => format!("review {issue} closed while something ran in it"),
        Page::Workspace(name) => format!("workspace {name} was removed while something ran in it"),
        other => format!("{other} went away while something ran in it"),
    };
    Some(format!("{what} to {to}: {why}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::{LaunchKind, PaneLaunch};

    fn session(kind: LaunchKind) -> PaneContent {
        PaneContent::Session(PaneLaunch { kind, dir: "/src".into() })
    }

    #[test]
    fn every_view_is_on_a_page_and_every_page_key_reads_back() {
        assert_eq!(Page::of(&View::Session("orch".into())), Page::Orchestrator);
        assert_eq!(Page::of(&View::Session("alpha".into())), Page::Workspace("alpha".into()));
        assert_eq!(Page::of(&View::Issues), Page::Issues);
        assert_ne!(Page::Workspace("a".into()), Page::Workspace("b".into()));

        let named = [Page::Workspace("al:pha".into()), Page::Review("fix-login".into())];
        for page in PERMANENT.into_iter().chain(named) {
            assert_eq!(Page::parse(&page.key()), Some(page.clone()), "{page}");
        }
        for unknown in ["", "workspace:", "review:", "settings", "future-page"] {
            assert_eq!(Page::parse(unknown), None, "{unknown:?}");
        }
    }

    #[test]
    fn a_page_is_gone_only_when_a_good_read_no_longer_lists_it() {
        let review = Page::Review("t-1".into());
        let workspace = Page::Workspace("alpha".into());
        let mut model = SidebarModel::skeleton("p");
        let gone = |model: &SidebarModel| (review.is_gone(model), workspace.is_gone(model));
        assert_eq!(gone(&model), (false, false), "still loading");
        model.board_loading = false;
        assert_eq!(gone(&model), (true, true));
        assert!(PERMANENT.iter().all(|page| !page.is_gone(&model)));
        model.board_failed = true;
        assert_eq!(gone(&model), (false, false), "the board couldn't be read");
        model.board_failed = false;
        model.config_error = Some("bad yaml".into());
        assert_eq!(gone(&model), (false, false), "the config is broken");
    }

    #[test]
    fn a_running_job_is_on_the_page_of_whoever_started_it() {
        let job = |id: &str, by: Option<&str>| RunningJob {
            id: id.into(),
            label: format!("{id}'s"),
            workspace: by.map(str::to_string),
        };
        let review = |id: &str, slot: Option<&str>| crate::view::ReviewRow {
            task_id: id.into(),
            workspace: slot.map(str::to_string),
            ..Default::default()
        };
        let mut model = SidebarModel::skeleton("p");
        model.reviews = vec![review("t-1", Some("review-1")), review("t-2", None)];
        model.running_jobs = vec![
            job("j1", None),
            job("j2", Some("alpha")),
            job("j3", Some("review-1")),
            job("j4", Some("alpha")),
            job("j5", None),
        ];
        let ids = |page: Page| page.jobs(&model).into_iter().map(|j| j.id.as_str()).collect::<Vec<_>>();
        assert_eq!(ids(Page::Orchestrator), ["j1", "j5"]);
        assert_eq!(ids(Page::Workspace("alpha".into())), ["j2", "j4"]);
        assert!(ids(Page::Workspace("beta".into())).is_empty());
        assert_eq!(ids(Page::Review("t-1".into())), ["j3"], "the slot it is loaded on");
        assert!(ids(Page::Review("t-2".into())).is_empty(), "on no slot: not the orchestrator's");
        assert!(ids(Page::Review("gone".into())).is_empty());
        for page in PERMANENT.into_iter().filter(|page| *page != Page::Orchestrator) {
            assert!(ids(page.clone()).is_empty(), "{page}");
        }
    }

    #[test]
    fn only_a_shell_known_to_be_at_its_prompt_ends_with_its_page() {
        use PaneActivity::*;
        let shell = session(LaunchKind::Shell);
        assert_eq!(leaving(&shell, false, AtPrompt), Leaving::Close);
        assert_eq!(leaving(&shell, false, Running), Leaving::Move);
        assert_eq!(leaving(&shell, false, Unknown), Leaving::Move, "nobody can say: never ended");
        assert_eq!(leaving(&shell, false, Ended), Leaving::Drop);
        assert_eq!(leaving(&shell, true, Unknown), Leaving::Drop, "its card already says how it ended");
        for kind in [LaunchKind::Editor, LaunchKind::Agent("developer".into())] {
            assert_eq!(leaving(&session(kind), false, AtPrompt), Leaving::Move);
        }
        assert_eq!(leaving(&PaneContent::Choosing { dir: "/src".into() }, false, Unknown), Leaving::Drop);
        assert!(needs_asking(&shell, false) && !needs_asking(&shell, true));
        assert!(needs_asking(&session(LaunchKind::Editor), false), "it may have ended unseen");
        assert!(!needs_asking(&PaneContent::Main, false));
    }

    #[test]
    fn a_full_orchestrator_sends_panes_to_the_next_page() {
        assert_eq!(new_home(&|_| 1), Some(Page::Orchestrator));
        let full = |page: &Page| if *page == Page::Orchestrator { MAX_PANES } else { 1 };
        assert_eq!(new_home(&full), Some(Page::Issues));
        assert_eq!(new_home(&|_| MAX_PANES), None);
    }

    #[test]
    fn the_toast_says_what_moved_where_and_why() {
        let review = Page::Review("fix-login".into());
        assert_eq!(
            moved_note(&review, &[("Shell".into(), Page::Orchestrator)]).unwrap(),
            "Shell moved to the Orchestrator: review fix-login closed while something ran in it."
        );
        let workspace = Page::Workspace("alpha".into());
        assert_eq!(
            moved_note(&workspace, &[("Shell".into(), Page::Orchestrator), ("Codex".into(), Page::Issues)]).unwrap(),
            "2 panes moved to the Orchestrator and Issues: workspace alpha was removed while something ran in it."
        );
        assert_eq!(moved_note(&workspace, &[]), None);
    }
}
