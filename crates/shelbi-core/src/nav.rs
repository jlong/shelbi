//! The sidebar's project nav: which views it lists, and in what order
//! (Settings ▸ Navigation).
//!
//! Two keys in the project YAML hold it, both by the views' YAML names:
//!
//! ```yaml
//! nav: [orchestrator, issues, docs, changelog]
//! nav_order: [orchestrator, issues, changelog, jobs, docs]
//! ```
//!
//! - `nav:` lists the views shown. No `nav:` key is [`NavView::DEFAULTS`].
//!   The order it lists them in doesn't matter: `nav_order:` says that.
//! - `nav_order:` lists every view, shown and hidden, in the order the nav
//!   draws them, so a hidden view keeps its place and comes back to it when
//!   it is turned on again. No `nav_order:` key is the fixed
//!   [`NavView::ALL`] order, whichever views `nav:` turns on. A view the
//!   list leaves out (one a newer Shelbi added) goes after the ones it
//!   names, in the fixed order.
//!
//! A name this binary doesn't know is skipped in either list, and a name
//! listed twice counts once, so a file written by a newer Shelbi still
//! loads (`shelbi config lint` warns of the skipped name). A view left off the nav stays in the command palette.
//! [`NavConfig`] reads and orders the two.

use crate::ProjectTreeKey;

/// A view the sidebar's project nav can list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NavView {
    /// The orchestrator chat.
    Orchestrator,
    /// The issues board.
    Issues,
    /// The project's docs (the wiki).
    Docs,
    /// The changelog.
    Changelog,
    /// The segmented Jobs & Reminders screen.
    JobsReminders,
}

impl NavView {
    /// Every view, in the nav's fixed order.
    pub const ALL: [NavView; 5] = [
        NavView::Orchestrator,
        NavView::Issues,
        NavView::Docs,
        NavView::Changelog,
        NavView::JobsReminders,
    ];

    /// The views a project with no `nav:` key shows.
    pub const DEFAULTS: [NavView; 4] = [NavView::Orchestrator, NavView::Issues, NavView::Docs, NavView::Changelog];

    /// The YAML spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            NavView::Orchestrator => "orchestrator",
            NavView::Issues => "issues",
            NavView::JobsReminders => "jobs",
            NavView::Docs => "docs",
            NavView::Changelog => "changelog",
        }
    }

    /// The view a YAML name names; `None` for anything else.
    pub fn parse(value: &str) -> Option<NavView> {
        NavView::ALL.into_iter().find(|v| v.as_str() == value)
    }

    /// `views` in the nav's fixed order, each once.
    pub fn ordered(views: impl IntoIterator<Item = NavView>) -> Vec<NavView> {
        let set: std::collections::BTreeSet<NavView> = views.into_iter().collect();
        NavView::ALL.into_iter().filter(|v| set.contains(v)).collect()
    }

    /// Every view, in the order `order` names them (each once), then the
    /// ones it leaves out in the fixed order.
    pub fn complete_order(order: impl IntoIterator<Item = NavView>) -> Vec<NavView> {
        let mut out: Vec<NavView> = Vec::with_capacity(NavView::ALL.len());
        for v in order.into_iter().chain(NavView::ALL) {
            if !out.contains(&v) {
                out.push(v);
            }
        }
        out
    }
}

/// The nav's two project-YAML keys as read (`nav:`, `nav_order:`). See the
/// module docs for the format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavConfig {
    /// `nav:`: the views shown, in [`NavConfig::order`]. `None`: no key
    /// (the defaults).
    shown: Option<Vec<NavView>>,
    /// `nav_order:`: every view in the nav's order. `None`: no key (the
    /// fixed order).
    order: Option<Vec<NavView>>,
}

/// The known views a YAML list names, each once, in its order; `None` when
/// `key` is missing, null, or not a list.
fn list_in(tree: &yaml_serde::Value, key: ProjectTreeKey) -> Option<Vec<NavView>> {
    let list = key.get(tree)?.as_sequence()?;
    let mut out = Vec::new();
    for v in list.iter().filter_map(|v| v.as_str()).filter_map(NavView::parse) {
        if !out.contains(&v) {
            out.push(v);
        }
    }
    Some(out)
}

impl NavConfig {
    /// A config with these keys (`None`: the key is unset).
    pub fn new(shown: Option<Vec<NavView>>, order: Option<Vec<NavView>>) -> Self {
        let order = order.map(NavView::complete_order);
        let mut config = NavConfig { shown: None, order };
        config.shown = shown.map(|views| config.in_order(views));
        config
    }

    /// The nav's keys in a project YAML's tree. A `nav:` or `nav_order:`
    /// that isn't a list reads as unset.
    pub fn from_project_tree(tree: &yaml_serde::Value) -> Self {
        NavConfig::new(list_in(tree, ProjectTreeKey::Nav), list_in(tree, ProjectTreeKey::NavOrder))
    }

    /// `views` in this nav's order, each once.
    fn in_order(&self, views: impl IntoIterator<Item = NavView>) -> Vec<NavView> {
        let set: std::collections::BTreeSet<NavView> = views.into_iter().collect();
        self.order().into_iter().filter(|v| set.contains(v)).collect()
    }

    /// Every view, shown and hidden, in the nav's order (the Navigation
    /// page's rows).
    pub fn order(&self) -> Vec<NavView> {
        match &self.order {
            Some(order) => order.clone(),
            None => NavView::ALL.to_vec(),
        }
    }

    /// The views the sidebar lists, in the nav's order: the defaults when
    /// there's no `nav:` key.
    pub fn shown(&self) -> Vec<NavView> {
        match &self.shown {
            Some(views) => views.clone(),
            None => self.in_order(NavView::DEFAULTS),
        }
    }

    /// The `nav:` key's list (in the nav's order), `None` when unset.
    pub fn shown_key(&self) -> Option<&[NavView]> {
        self.shown.as_deref()
    }

    /// The `nav_order:` key's list (every view), `None` when unset.
    pub fn order_key(&self) -> Option<&[NavView]> {
        self.order.as_deref()
    }

    /// Show `views` (sets `nav:`); the order is kept.
    pub fn with_shown(&self, views: impl IntoIterator<Item = NavView>) -> Self {
        NavConfig::new(Some(views.into_iter().collect()), self.order.clone())
    }

    /// Draw the views in `order` (sets `nav_order:`); which are shown is
    /// kept.
    pub fn with_order(&self, order: impl IntoIterator<Item = NavView>) -> Self {
        NavConfig::new(self.shown.clone(), Some(order.into_iter().collect()))
    }

    /// Move `view` `by` places in the order (negative: up), clamped to the
    /// ends; `None` when it doesn't move.
    pub fn moved(&self, view: NavView, by: isize) -> Option<Self> {
        let mut order = self.order();
        let from = order.iter().position(|v| *v == view)?;
        let to = (from as isize + by).clamp(0, order.len() as isize - 1) as usize;
        if to == from {
            return None;
        }
        let v = order.remove(from);
        order.insert(to, v);
        Some(self.with_order(order))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(yaml: &str) -> yaml_serde::Value {
        yaml_serde::from_str(yaml).unwrap()
    }

    #[test]
    fn no_key_is_the_defaults() {
        for yaml in ["name: x\n", "nav:\n", "nav: issues\n"] {
            let nav = NavConfig::from_project_tree(&tree(yaml));
            assert_eq!(nav, NavConfig::default(), "{yaml}");
            assert_eq!(
                nav.shown(),
                vec![NavView::Orchestrator, NavView::Issues, NavView::Docs, NavView::Changelog]
            );
            assert_eq!(nav.order(), NavView::ALL.to_vec());
        }
    }

    #[test]
    fn without_nav_order_the_list_reads_in_the_fixed_order_and_skips_unknown_names() {
        let nav = NavConfig::from_project_tree(&tree("nav: [changelog, jobs, someday, orchestrator, jobs]\n"));
        assert_eq!(
            nav.shown(),
            vec![NavView::Orchestrator, NavView::Changelog, NavView::JobsReminders]
        );
        assert_eq!(nav.order_key(), None);
        let none = NavConfig::from_project_tree(&tree("nav: []\n"));
        assert_eq!(none.shown(), Vec::<NavView>::new());
        assert_eq!(none.shown_key(), Some(&[][..]));
    }

    #[test]
    fn nav_order_orders_shown_and_hidden_views() {
        let nav = NavConfig::from_project_tree(&tree(
            "nav: [orchestrator, changelog, issues]\nnav_order: [changelog, docs, someday, orchestrator, changelog, issues]\n",
        ));
        // Jobs, left out of `nav_order:`, goes last.
        assert_eq!(
            nav.order(),
            [NavView::Changelog, NavView::Docs, NavView::Orchestrator, NavView::Issues, NavView::JobsReminders]
        );
        assert_eq!(nav.shown(), [NavView::Changelog, NavView::Orchestrator, NavView::Issues]);
        // No `nav:`: the defaults, in the saved order.
        let defaults = NavConfig::from_project_tree(&tree("nav_order: [changelog, issues]\n"));
        assert_eq!(
            defaults.shown(),
            [NavView::Changelog, NavView::Issues, NavView::Orchestrator, NavView::Docs]
        );
        assert_eq!(defaults.shown_key(), None);
    }

    #[test]
    fn a_hidden_view_keeps_its_place() {
        let nav = NavConfig::default().with_order([
            NavView::Changelog,
            NavView::JobsReminders,
            NavView::Orchestrator,
            NavView::Issues,
            NavView::Docs,
        ]);
        let shown = nav.with_shown([NavView::Issues, NavView::Changelog]);
        assert_eq!(shown.shown(), [NavView::Changelog, NavView::Issues]);
        let jobs = shown.with_shown(shown.shown().into_iter().chain([NavView::JobsReminders]));
        assert_eq!(jobs.shown(), [NavView::Changelog, NavView::JobsReminders, NavView::Issues]);
        assert_eq!(jobs.order(), nav.order(), "toggling never reorders");
    }

    #[test]
    fn jobs_and_reminders_is_last_until_a_saved_order_moves_it() {
        use NavView::*;
        let on = NavConfig::from_project_tree(&tree("nav: [orchestrator, issues, jobs, docs, changelog]\n"));
        assert_eq!(on.shown(), [Orchestrator, Issues, Docs, Changelog, JobsReminders]);
        assert!(!NavConfig::default().shown().contains(&JobsReminders), "off by default");
        // The order every project had before stays where a project saved it.
        let saved = NavConfig::from_project_tree(&tree(
            "nav: [orchestrator, issues, jobs, docs, changelog]\nnav_order: [orchestrator, issues, jobs, docs, changelog]\n",
        ));
        assert_eq!(saved.shown(), [Orchestrator, Issues, JobsReminders, Docs, Changelog]);
        assert_eq!(saved.order(), saved.shown());
    }

    #[test]
    fn moving_a_view() {
        let nav = NavConfig::default();
        let down = nav.moved(NavView::Issues, 1).unwrap();
        assert_eq!(
            down.order(),
            [NavView::Orchestrator, NavView::Docs, NavView::Issues, NavView::Changelog, NavView::JobsReminders]
        );
        assert_eq!(
            down.shown(),
            [NavView::Orchestrator, NavView::Docs, NavView::Issues, NavView::Changelog]
        );
        assert_eq!(down.shown_key(), None, "a move leaves `nav:` unset");
        assert!(nav.moved(NavView::Orchestrator, -1).is_none(), "already first");
        assert!(nav.moved(NavView::JobsReminders, 3).is_none(), "already last");
        let first = nav.moved(NavView::Changelog, -10).unwrap();
        assert_eq!(first.order()[0], NavView::Changelog);
        assert_eq!(
            first.shown(),
            [NavView::Changelog, NavView::Orchestrator, NavView::Issues, NavView::Docs]
        );
    }

    #[test]
    fn names_round_trip() {
        for v in NavView::ALL {
            assert_eq!(NavView::parse(v.as_str()), Some(v));
        }
    }
}
