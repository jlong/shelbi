//! A window is on one machine at a time, with a tab set per machine
//! (`ms-window-machine`, plan `Plans/desktop-machine-switcher.md` 2.3).
//!
//! The window's `tabs` are the set of the machine it is on; the sets of the
//! machines it isn't on wait in its [`Away`] map, each with the tab that was
//! selected there, so switching back lands where the user left. The toolkit-
//! free part lives here: parking and taking sets, the set a machine shows on
//! its first visit, and the saved shape of the away sets
//! ([`crate::window_state::SavedMachineTabs`]).
//!
//! A shell tab and the New tab belong to the set they were opened in, and a
//! shell runs on that set's machine (`remote-shells`): it keeps running (its
//! `ShellTab` stays attached in the window) while the window is on another,
//! and comes back with its set.

use std::collections::BTreeMap;

use shelbi_app::launch::machines::MachineId;
use shelbi_app::launch::RemoteListing;
use shelbi_app::source::ProjectKey;

use crate::project_tabs::{is_project_tab, tab_id, tab_key, ProjectTabs, NEW_TAB};
use crate::tab_order;
use crate::window_state::SavedMachineTabs;

/// How many listed projects a first visit to a machine opens tabs for when
/// its listing marks none open (an older host, or nothing open there).
pub const FIRST_VISIT_MAX: usize = 8;

/// One machine's tab set while the window is elsewhere: its tabs and the
/// tab that was selected there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachineTabs {
    pub tabs: ProjectTabs,
    /// The selected tab's id (a project's, the New tab's, a shell's), if
    /// any tab was selected.
    pub selected: Option<String>,
}

impl MachineTabs {
    /// `tabs`, with `selected` selected (dropped unless it's one of them).
    pub fn new(tabs: ProjectTabs, selected: Option<String>) -> MachineTabs {
        let selected = selected.filter(|id| tabs.contains(id));
        MachineTabs { tabs, selected }
    }

    /// The machine the set is on.
    pub fn machine(&self) -> &MachineId {
        self.tabs.machine()
    }

    /// The tab to select on coming back: the one left selected, else the
    /// first.
    pub fn selection(&self) -> Option<&str> {
        self.selected
            .as_deref()
            .filter(|id| self.tabs.contains(id))
            .or_else(|| self.tabs.order().first().map(String::as_str))
    }

    /// Whether the set has no tab.
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }
}

/// The sets of the machines a window isn't on, by machine.
pub type Away = BTreeMap<MachineId, MachineTabs>;

/// Park `set` in `away` under its machine (replacing any set there).
pub fn park(away: &mut Away, set: MachineTabs) {
    away.insert(set.machine().clone(), set);
}

/// The tab set `machine` shows on a window's first visit, from its host's
/// `listing`: the projects the listing marks open there, but not those
/// tabbed in another window's set for the machine (`elsewhere`, tab ids:
/// two windows don't share a tab). A listing that marks none open (an older
/// host, or nothing open) gives the listed projects, in its order, up to
/// [`FIRST_VISIT_MAX`]. They are in the user's own order for the machine
/// (`mine`), else its app's ([`tab_order`]). Nothing left: the New tab. The
/// one selected in that app is selected, else the first.
pub fn first_visit(machine: &MachineId, listing: &RemoteListing, mine: &[String], elsewhere: &[String]) -> MachineTabs {
    let host = machine.host();
    let id = |name: &str| match host {
        Some(host) => tab_id(&ProjectKey::remote(host, name)),
        None => tab_id(&ProjectKey::local(name)),
    };
    let free = |name: &&str| !elsewhere.iter().any(|e| *e == id(name));
    let any_open = listing.projects.iter().any(|p| p.open);
    let mut names: Vec<&str> = listing
        .projects
        .iter()
        .filter(|p| p.open || !any_open)
        .map(|p| p.name.as_str())
        .filter(free)
        .collect();
    let theirs = listing.tab_order.as_deref().unwrap_or_default();
    names.sort_by_key(|name| tab_order::place(name, mine, theirs));
    if !any_open {
        names.truncate(FIRST_VISIT_MAX);
    }
    let mut tabs = ProjectTabs::on(machine.clone(), names.into_iter().map(id));
    if tabs.is_empty() {
        tabs.insert(NEW_TAB);
    }
    let there = listing.selected_tab.as_deref().map(id).filter(|id| tabs.contains(id));
    let selected = there.or_else(|| tabs.order().first().cloned());
    MachineTabs::new(tabs, selected)
}

/// The away sets as a window saves them: each machine's project tabs and
/// its selected project (the New tab and shell tabs are never saved). A set
/// with no project tab isn't saved.
pub fn to_saved(away: &Away) -> Vec<SavedMachineTabs> {
    away.values()
        .filter_map(|set| {
            let tabs = set.tabs.keys();
            if tabs.is_empty() {
                return None;
            }
            Some(SavedMachineTabs {
                host: set.machine().host().map(str::to_string),
                tabs,
                selected: set.selected.as_deref().filter(|id| is_project_tab(id)).map(tab_key),
            })
        })
        .collect()
}

/// The away sets a saved window had (`saved`), leaving out `current` (the
/// machine the window is on) and any set with no tab.
pub fn from_saved(saved: &[SavedMachineTabs], current: &MachineId) -> Away {
    let mut away = Away::new();
    for set in saved {
        let machine = MachineId::from_host(set.host.as_deref());
        if &machine == current {
            continue;
        }
        let tabs = ProjectTabs::from_keys(machine, &set.tabs);
        if tabs.is_empty() {
            continue;
        }
        park(&mut away, MachineTabs::new(tabs, set.selected.as_ref().map(tab_id)));
    }
    away
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_app::launch::ssh::RemoteProject;

    fn devbox() -> MachineId {
        MachineId::Host("devbox".into())
    }

    fn listing(projects: &[(&str, bool)]) -> RemoteListing {
        RemoteListing {
            protocol: 1,
            version: "0.0.0".into(),
            user: "jlong".into(),
            daemon_running: true,
            projects: projects
                .iter()
                .map(|(name, open)| RemoteProject {
                    name: name.to_string(),
                    label: None,
                    path: format!("~/{name}"),
                    open: *open,
                })
                .collect(),
            tab_order: None,
            selected_tab: None,
            native: None,
            binary: None,
        }
    }

    #[test]
    fn first_visit_takes_the_far_open_projects() {
        let l = listing(&[("api", true), ("web", false), ("docs", true)]);
        let set = first_visit(&devbox(), &l, &[], &[]);
        assert_eq!(set.tabs.order(), ["devbox:api", "devbox:docs"]);
        assert_eq!(set.selection(), Some("devbox:api"));
        // One tabbed in another window on devbox stays there.
        let set = first_visit(&devbox(), &l, &[], &["devbox:api".into(), "api".into()]);
        assert_eq!(set.tabs.order(), ["devbox:docs"]);
    }

    #[test]
    fn first_visit_takes_the_users_order_then_the_machines() {
        let names = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let mut l = listing(&[("api", true), ("web", true), ("shut", false), ("docs", true), ("new", true)]);
        l.tab_order = Some(names(&["docs", "shut", "web"]));
        let set = first_visit(&devbox(), &l, &[], &[]);
        // Open with no tab there: last, as listed.
        assert_eq!(set.tabs.order(), ["devbox:docs", "devbox:web", "devbox:api", "devbox:new"]);
        assert_eq!(set.selection(), Some("devbox:docs"));
        let set = first_visit(&devbox(), &l, &names(&["web", "shut", "api"]), &[]);
        assert_eq!(set.tabs.order(), ["devbox:web", "devbox:api", "devbox:docs", "devbox:new"]);
    }

    #[test]
    fn first_visit_selects_the_one_selected_there() {
        let mut l = listing(&[("api", true), ("shut", false), ("web", true)]);
        let mut selected = |name: &str, elsewhere: &[String]| {
            l.selected_tab = Some(name.into());
            first_visit(&devbox(), &l, &[], elsewhere).selected
        };
        assert_eq!(selected("web", &[]).as_deref(), Some("devbox:web"));
        assert_eq!(selected("shut", &[]).as_deref(), Some("devbox:api"), "it has no tab");
        assert_eq!(selected("web", &["devbox:web".into()]).as_deref(), Some("devbox:api"), "another window's");
    }

    #[test]
    fn first_visit_with_nothing_marked_open_takes_the_listed_projects_up_to_eight() {
        let names: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
        let projects: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), false)).collect();
        let set = first_visit(&devbox(), &listing(&projects), &[], &["devbox:p0".into()]);
        assert_eq!(set.tabs.order().len(), FIRST_VISIT_MAX);
        assert_eq!(set.tabs.order()[0], "devbox:p1", "the listing's order, minus the one elsewhere");
    }

    #[test]
    fn first_visit_with_nothing_to_show_is_the_new_tab() {
        let set = first_visit(&devbox(), &listing(&[]), &[], &[]);
        assert_eq!(set.tabs.order(), [NEW_TAB]);
        assert_eq!(set.selection(), Some(NEW_TAB));
        // Everything open is tabbed elsewhere.
        let set = first_visit(&devbox(), &listing(&[("api", true)]), &[], &["devbox:api".into()]);
        assert_eq!(set.tabs.order(), [NEW_TAB]);
    }

    #[test]
    fn the_selected_tab_is_kept_per_machine() {
        let mut away = Away::new();
        let here = ProjectTabs::new(["web", "api"].map(String::from));
        park(&mut away, MachineTabs::new(here, Some("api".into())));
        let far = ProjectTabs::on(devbox(), ["devbox:x", "devbox:y"].map(String::from));
        park(&mut away, MachineTabs::new(far, Some("devbox:y".into())));
        assert_eq!(away[&MachineId::Local].selection(), Some("api"));
        assert_eq!(away[&devbox()].selection(), Some("devbox:y"));
        // A selection that isn't one of the tabs falls back to the first.
        let set = MachineTabs::new(ProjectTabs::new(["web".to_string()]), Some("gone".into()));
        assert_eq!(set.selection(), Some("web"));
    }

    #[test]
    fn away_sets_round_trip_through_their_saved_shape() {
        let mut away = Away::new();
        let mut here = ProjectTabs::new(["web", "api"].map(String::from));
        here.insert(NEW_TAB);
        park(&mut away, MachineTabs::new(here, Some(NEW_TAB.into())));
        let far = ProjectTabs::on(devbox(), ["devbox:x", "devbox:y"].map(String::from));
        park(&mut away, MachineTabs::new(far, Some("devbox:y".into())));
        // Only a New tab: nothing to save.
        let mut empty = ProjectTabs::empty_on(MachineId::Host("mac2".into()));
        empty.insert(NEW_TAB);
        park(&mut away, MachineTabs::new(empty, None));

        let saved = to_saved(&away);
        assert_eq!(saved.len(), 2);
        assert_eq!(saved[0].host, None);
        assert_eq!(saved[0].tabs, [ProjectKey::local("web"), ProjectKey::local("api")]);
        assert_eq!(saved[0].selected, None, "the New tab isn't saved");
        assert_eq!(saved[1].selected, Some(ProjectKey::remote("devbox", "y")));

        let back = from_saved(&saved, &MachineId::Host("mac2".into()));
        assert_eq!(back[&MachineId::Local].tabs.order(), ["web", "api"]);
        assert_eq!(back[&devbox()].selection(), Some("devbox:y"));
        // The machine the window is on has no away set.
        assert!(!from_saved(&saved, &devbox()).contains_key(&devbox()));
    }
}
