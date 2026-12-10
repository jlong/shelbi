//! The Navigation page's shared state (`nav-items-settings`): which views
//! the sidebar's project nav lists (`nav:` in the project YAML), one toggle
//! each, and their order (`nav_order:`, [`shelbi_core::NavConfig`]).
//!
//! ```text
//!  Navigation
//!  Choose which views show in the sidebar. Hidden views stay in the
//!  command palette.
//!
//!  ═ Orchestrator              [■■ on ]
//!  ═ Issues                    [■■ on ]
//!  ═ Jobs & Reminders          [ off  ]
//!  ═ Documentation             [■■ on ]
//!  ═ Changelog                 [■■ on ]
//! ```
//!
//! The rows are every view, shown or hidden, in the nav's order; a move
//! ([`NavigationForm::move_to`], a drag on the desktop or a key in either
//! client) saves at once, as a toggle does, and a hidden view keeps its
//! place.
//!
//! The setting lives in the project YAML beside `orchestrator.awareness:`,
//! so the page loads and saves it through the project's
//! [`WorkflowConfig`]: the same hash-checked, comment-preserving plan, sent
//! to the daemon that owns the project. A toggle saves at once, as the
//! Orchestrator page's radio does; until the write lands the toggle shows
//! the new state as pending, and a failed write puts it back and says why.
//! Once a save lands the client puts the new nav on its sidebar model
//! ([`crate::view::nav_items`]) so the sidebar changes without waiting for
//! the next refresh.
//!
//! Toolkit-free: the TUI's and the desktop app's Navigation pages both draw
//! [`NavigationForm`] with the labels here.

use shelbi_core::{NavConfig, NavView};
use shelbi_state::workflow_config::WorkflowConfig;

use crate::settings::store::{self, ConfigStore};

/// The page's line under its title.
pub const HELP: &str = "Choose which views show in the sidebar. Hidden views stay in the command palette.";

/// A view's toggle label.
pub fn view_label(view: NavView) -> &'static str {
    match view {
        NavView::Orchestrator => "Orchestrator",
        NavView::Issues => "Issues",
        NavView::JobsReminders => "Jobs & Reminders",
        NavView::Docs => "Documentation",
        NavView::Changelog => "Changelog",
    }
}

/// Where the last save stands: the General page's status, so the desktop's
/// save indicator follows it as it does General's.
pub use crate::settings::general::SaveStatus;

/// The Navigation page's state: the project's config as loaded and the
/// views being saved.
#[derive(Debug, Clone, Default)]
pub struct NavigationForm {
    /// The project's config as read; `None` until it is, or while it
    /// doesn't read (then nothing can be saved over it).
    config: Option<WorkflowConfig>,
    unreadable: Option<String>,
    /// The nav being written.
    pending: Option<NavConfig>,
    status: SaveStatus,
}

impl NavigationForm {
    /// The config was read: `Ok` with it, or why it doesn't read. Ignored
    /// while a save is in flight (its result is newer).
    pub fn load(&mut self, read: Result<WorkflowConfig, String>) {
        if self.pending.is_some() {
            return;
        }
        match read {
            Ok(config) => {
                self.config = Some(config);
                self.unreadable = None;
            }
            Err(e) => {
                self.config = None;
                self.unreadable = Some(e);
            }
        }
    }

    /// Forget everything (another project is shown). A save still in flight
    /// is the client's to drop by its ticket.
    pub fn reset(&mut self) {
        *self = NavigationForm::default();
    }

    /// Whether the config has been read (or failed to).
    pub fn loaded(&self) -> bool {
        self.config.is_some() || self.unreadable.is_some()
    }

    /// Whether the config read: the toggles have a setting to show.
    pub fn has_config(&self) -> bool {
        self.config.is_some()
    }

    /// Why the config doesn't read, if it doesn't.
    pub fn unreadable(&self) -> Option<&str> {
        self.unreadable.as_deref()
    }

    /// Whether a toggle takes a flip: the config read, and no save in
    /// flight.
    pub fn editable(&self) -> bool {
        self.config.is_some() && self.pending.is_none()
    }

    /// Whether a save is in flight.
    pub fn saving(&self) -> bool {
        self.pending.is_some()
    }

    /// The nav the page shows: the one being saved, else the file's.
    fn nav(&self) -> NavConfig {
        match (&self.pending, &self.config) {
            (Some(pending), _) => pending.clone(),
            (None, Some(config)) => config.nav_config().clone(),
            (None, None) => NavConfig::default(),
        }
    }

    /// The page's rows: every view, in the nav's order (the one being
    /// saved, else the file's).
    pub fn rows(&self) -> Vec<NavView> {
        self.nav().order()
    }

    /// The views the toggles show on, in the nav's order: the ones being
    /// saved, else the file's (the defaults with no `nav:` key).
    pub fn shown(&self) -> Vec<NavView> {
        self.nav().shown()
    }

    /// Whether `view`'s toggle is on.
    pub fn is_on(&self, view: NavView) -> bool {
        self.shown().contains(&view)
    }

    /// Flip `view`'s toggle: the config to save ([`save`]), or `None` when
    /// the form can't save.
    pub fn toggle(&mut self, view: NavView) -> Option<WorkflowConfig> {
        let on = !self.is_on(view);
        self.set(view, on)
    }

    /// Turn `view` on or off: the config to save, or `None` when it already
    /// is or the form can't save.
    pub fn set(&mut self, view: NavView, on: bool) -> Option<WorkflowConfig> {
        if !self.editable() || self.is_on(view) == on {
            return None;
        }
        let mut views = self.shown();
        if on {
            views.push(view);
        } else {
            views.retain(|v| *v != view);
        }
        let nav = self.nav().with_shown(views);
        self.propose(nav)
    }

    /// Move `view` `by` rows (negative: up), clamped to the ends: the
    /// config to save, or `None` when it doesn't move or the form can't
    /// save.
    pub fn move_by(&mut self, view: NavView, by: isize) -> Option<WorkflowConfig> {
        if !self.editable() {
            return None;
        }
        let nav = self.nav().moved(view, by)?;
        self.propose(nav)
    }

    /// Move `view` to row `to` (a drop): the config to save, or `None` as
    /// for [`move_by`](Self::move_by).
    pub fn move_to(&mut self, view: NavView, to: usize) -> Option<WorkflowConfig> {
        let from = self.rows().iter().position(|v| *v == view)?;
        self.move_by(view, to as isize - from as isize)
    }

    /// Save `nav`: the config to write, the form showing it pending.
    fn propose(&mut self, nav: NavConfig) -> Option<WorkflowConfig> {
        let next = self.config.as_ref()?.set_nav_config(nav.clone());
        self.pending = Some(nav);
        self.status = SaveStatus::Saving;
        Some(next)
    }

    /// The save landed: on success the form holds the config as now on
    /// disk; on failure the toggles and the order go back to the file's and
    /// the status says why.
    pub fn saved_result(&mut self, result: Result<WorkflowConfig, String>) {
        if self.pending.take().is_none() {
            return;
        }
        match result {
            Ok(config) => {
                self.config = Some(config);
                self.status = SaveStatus::Saved;
            }
            Err(e) => self.status = SaveStatus::Failed(e),
        }
    }

    pub fn status(&self) -> &SaveStatus {
        &self.status
    }

    /// The save's line on the page, if any (the TUI's; the desktop shows
    /// the header's save indicator, and a failure as a callout).
    pub fn status_message(&self) -> Option<String> {
        match &self.status {
            SaveStatus::Idle => None,
            SaveStatus::Saving => Some("Saving…".into()),
            SaveStatus::Saved => Some(match &self.config {
                Some(c) => format!("Saved to {}", crate::settings::summary::display_path(c.project_path())),
                None => "Saved".into(),
            }),
            SaveStatus::Failed(e) => Some(e.clone()),
        }
    }

    /// Forget the save line (a new visit to the page).
    pub fn clear_status(&mut self) {
        if self.pending.is_none() {
            self.status = SaveStatus::Idle;
        }
    }
}

/// Write `config` (from [`NavigationForm::toggle`] or a move) through `store` and read
/// it back. Blocking: run it off the UI thread.
pub fn save(store: &dyn ConfigStore, config: &WorkflowConfig) -> Result<WorkflowConfig, String> {
    store::save_workflows(store, config)
        .map(|saved| saved.config)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_labels_match_the_wireframe() {
        assert_eq!(
            NavigationForm::default().rows().into_iter().map(view_label).collect::<Vec<_>>(),
            ["Orchestrator", "Issues", "Jobs & Reminders", "Documentation", "Changelog"]
        );
        assert_eq!(
            HELP,
            "Choose which views show in the sidebar. Hidden views stay in the command palette."
        );
    }

    #[test]
    fn nothing_saves_before_the_config_reads() {
        let mut form = NavigationForm::default();
        assert!(!form.loaded());
        assert_eq!(form.shown(), NavView::DEFAULTS.to_vec());
        assert!(form.toggle(NavView::Docs).is_none());
        assert!(form.move_by(NavView::Docs, -1).is_none());
        form.load(Err("no project YAML".into()));
        assert_eq!(form.unreadable(), Some("no project YAML"));
        assert!(form.toggle(NavView::Docs).is_none());
        assert_eq!(form.status(), &SaveStatus::Idle);
    }

    #[test]
    fn toggling_saves_the_nav_to_the_project_yaml() {
        let lock = crate::test_env::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = crate::settings::agents::fixture::Home::new("nav", "nav-page", lock);
        let store = store::Disk::store("nav-page");
        let mut form = NavigationForm::default();
        form.load(store.workflows());
        assert!(form.editable());
        // The defaults: Orchestrator, Issues, Documentation, Changelog.
        assert_eq!(NavView::ALL.map(|v| form.is_on(v)), [true, true, false, true, true]);
        assert!(form.set(NavView::Issues, true).is_none(), "already on");

        let next = form.toggle(NavView::JobsReminders).expect("a change to save");
        assert!(form.is_on(NavView::JobsReminders), "pending shows at once");
        assert!(form.saving() && form.toggle(NavView::Docs).is_none(), "one save at a time");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.status(), &SaveStatus::Saved);
        assert!(form.status_message().unwrap().starts_with("Saved to "));
        assert_eq!(
            shelbi_state::workflow_config::project_nav("nav-page"),
            [NavView::Orchestrator, NavView::Issues, NavView::JobsReminders, NavView::Docs, NavView::Changelog],
            "the sidebar reads it in the fixed order"
        );

        // Off again, and the orchestrator too.
        let next = form.toggle(NavView::Orchestrator).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(
            shelbi_state::workflow_config::project_nav("nav-page"),
            [NavView::Issues, NavView::JobsReminders, NavView::Docs, NavView::Changelog]
        );

        // A reload (a new visit, a restart) reads the same.
        let mut again = NavigationForm::default();
        again.load(store.workflows());
        assert_eq!(NavView::ALL.map(|v| again.is_on(v)), [false, true, true, true, true]);

        // A failed write puts the toggle back on the file's.
        let _ = form.toggle(NavView::Docs).unwrap();
        assert!(!form.is_on(NavView::Docs), "pending: off");
        form.saved_result(Err("changed since it was loaded".into()));
        assert!(form.is_on(NavView::Docs));
        assert_eq!(form.status_message().as_deref(), Some("changed since it was loaded"));
        drop(home);
    }

    #[test]
    fn moving_a_row_saves_the_order_and_a_hidden_view_keeps_its_place() {
        let lock = crate::test_env::ENV_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = crate::settings::agents::fixture::Home::new("nav", "nav-order", lock);
        let store = store::Disk::store("nav-order");
        let mut form = NavigationForm::default();
        form.load(store.workflows());
        use NavView::*;
        assert_eq!(form.rows(), NavView::ALL);

        // Changelog dragged above Jobs & Reminders.
        let next = form.move_to(Changelog, 2).expect("a move to save");
        assert_eq!(form.rows(), [Orchestrator, Issues, Changelog, JobsReminders, Docs], "pending shows at once");
        assert!(form.move_by(Docs, -1).is_none(), "one save at a time");
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.status(), &SaveStatus::Saved);
        assert_eq!(shelbi_state::workflow_config::project_nav("nav-order"), [Orchestrator, Issues, Changelog, Docs]);
        assert!(form.move_to(Orchestrator, 0).is_none(), "already there");

        // Hide Issues, move Docs to the top, turn Issues back on: it comes
        // back after Orchestrator, where it was.
        let next = form.toggle(Issues).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        let next = form.move_by(Docs, -10).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        let next = form.toggle(Issues).unwrap();
        form.saved_result(save(store.as_ref(), &next));
        assert_eq!(form.rows(), [Docs, Orchestrator, Issues, Changelog, JobsReminders]);
        assert_eq!(shelbi_state::workflow_config::project_nav("nav-order"), [Docs, Orchestrator, Issues, Changelog]);

        // A reload reads the same order.
        let mut again = NavigationForm::default();
        again.load(store.workflows());
        assert_eq!(again.rows(), form.rows());

        // A failed move snaps back to the file's order.
        let _ = form.move_by(JobsReminders, -4).unwrap();
        assert_eq!(form.rows()[0], JobsReminders);
        form.saved_result(Err("changed since it was loaded".into()));
        assert_eq!(form.rows(), [Docs, Orchestrator, Issues, Changelog, JobsReminders]);
        assert_eq!(form.status_message().as_deref(), Some("changed since it was loaded"));
        drop(home);
    }
}
