//! The sidebar's project nav: which views it lists (Settings ▸ Navigation).
//!
//! The project YAML's `nav:` key lists the views shown, by their YAML
//! names:
//!
//! ```yaml
//! nav: [orchestrator, issues, changelog]
//! ```
//!
//! No `nav:` key is [`NavView::DEFAULTS`]. The nav always draws its views in
//! the fixed [`NavView::ALL`] order, whatever order the list names them in.
//! A name this binary doesn't know is skipped, so a file written by a newer
//! Shelbi still loads. A view left off the nav stays in the command palette.

/// A view the sidebar's project nav can list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NavView {
    /// The orchestrator chat.
    Orchestrator,
    /// The issues board.
    Issues,
    /// The segmented Jobs & Reminders screen.
    JobsReminders,
    /// The project's docs (the wiki).
    Docs,
    /// The changelog.
    Changelog,
}

impl NavView {
    /// Every view, in the nav's fixed order.
    pub const ALL: [NavView; 5] = [
        NavView::Orchestrator,
        NavView::Issues,
        NavView::JobsReminders,
        NavView::Docs,
        NavView::Changelog,
    ];

    /// The views a project with no `nav:` key shows.
    pub const DEFAULTS: [NavView; 3] = [NavView::Orchestrator, NavView::Issues, NavView::Changelog];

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

    /// The views a project YAML's tree lists under `nav:`, in the fixed
    /// order; `None` when it has no `nav:` key (or a null one), or one that
    /// isn't a list (the defaults apply).
    pub fn from_project_tree(tree: &yaml_serde::Value) -> Option<Vec<NavView>> {
        let list = tree.get("nav")?.as_sequence()?;
        Some(NavView::ordered(
            list.iter().filter_map(|v| v.as_str()).filter_map(NavView::parse),
        ))
    }

    /// The views shown for a project whose YAML lists `configured` (`None`:
    /// no `nav:` key).
    pub fn shown(configured: Option<&[NavView]>) -> Vec<NavView> {
        match configured {
            Some(views) => NavView::ordered(views.iter().copied()),
            None => NavView::DEFAULTS.to_vec(),
        }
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
        assert_eq!(NavView::from_project_tree(&tree("name: x\n")), None);
        assert_eq!(NavView::from_project_tree(&tree("nav:\n")), None);
        assert_eq!(
            NavView::shown(None),
            vec![NavView::Orchestrator, NavView::Issues, NavView::Changelog]
        );
    }

    #[test]
    fn the_list_reads_in_the_fixed_order_and_skips_unknown_names() {
        let got = NavView::from_project_tree(&tree(
            "nav: [changelog, jobs, someday, orchestrator, jobs]\n",
        ));
        assert_eq!(
            got,
            Some(vec![NavView::Orchestrator, NavView::JobsReminders, NavView::Changelog])
        );
        assert_eq!(NavView::from_project_tree(&tree("nav: []\n")), Some(vec![]));
        assert_eq!(NavView::shown(Some(&[])), Vec::<NavView>::new());
    }

    #[test]
    fn names_round_trip() {
        for v in NavView::ALL {
            assert_eq!(NavView::parse(v.as_str()), Some(v));
        }
    }
}
