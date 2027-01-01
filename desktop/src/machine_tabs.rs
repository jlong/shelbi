//! A window is on one machine at a time, with a tab set per machine
//! (`ms-window-machine`, plan `Plans/desktop-machine-switcher.md` 2.3).
//!
//! The window's `tabs` are the set of the machine it is on; the sets of the
//! machines it isn't on wait in its [`Away`] map, each with the tab that was
//! selected there, so switching back lands where the user left. The toolkit-
//! free part lives here: parking and taking sets, what a machine's listing
//! says is open there ([`open_there`]), and the saved shape of the away sets
//! ([`crate::window_state::SavedMachineTabs`]).
//!
//! A shell tab and the New tab belong to the set they were opened in, and a
//! shell runs on that set's machine (`remote-shells`): it keeps running (its
//! `ShellTab` stays attached in the window) while the window is on another,
//! and comes back with its set.

use std::collections::BTreeMap;

use shelbi_app::launch::machines::MachineId;
use shelbi_app::launch::{RemoteListing, RemoteTab};

use crate::project_tabs::{is_project_tab, tab_id, tab_key, ProjectTabs};
use crate::window_state::SavedMachineTabs;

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
}

/// The sets of the machines a window isn't on, by machine.
pub type Away = BTreeMap<MachineId, MachineTabs>;

/// Park `set` in `away` under its machine (replacing any set there).
pub fn park(away: &mut Away, set: MachineTabs) {
    away.insert(set.machine().clone(), set);
}

/// The tabs open on a machine, from its `listing`, and the one selected
/// there: its app's, in its order, then the projects open there with no tab,
/// as listed. An older Shelbi's listing has its projects only.
pub fn open_there(listing: &RemoteListing) -> (Vec<RemoteTab>, Option<RemoteTab>) {
    let project = |name: &String| RemoteTab::Project(name.clone());
    let open: Vec<RemoteTab> = listing.projects.iter().filter(|p| p.open).map(|p| project(&p.name)).collect();
    let (theirs, selected) = match &listing.open_tabs {
        Some(tabs) => (tabs.clone(), listing.open_selected.clone()),
        None => {
            let order = listing.tab_order.iter().flatten().map(project).collect();
            (order, listing.selected_tab.as_ref().map(project))
        }
    };
    let mut tabs: Vec<RemoteTab> = Vec::new();
    for tab in theirs.into_iter().chain(open.iter().cloned()) {
        let is_open = matches!(tab, RemoteTab::Shell(_)) || open.contains(&tab);
        if is_open && !tabs.contains(&tab) {
            tabs.push(tab);
        }
    }
    let selected = selected.filter(|tab| tabs.contains(tab));
    (tabs, selected)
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
    use crate::project_tabs::NEW_TAB;
    use shelbi_app::source::ProjectKey;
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
            shells: Vec::new(),
            open_tabs: None,
            open_selected: None,
            native: None,
            features: None,
            binary: None,
        }
    }

    fn projects(names: &[&str]) -> Vec<RemoteTab> {
        names.iter().map(|n| RemoteTab::Project(n.to_string())).collect()
    }

    #[test]
    fn what_is_open_there_is_in_its_order_with_its_shells() {
        let shell = RemoteTab::Shell(shelbi_app::panes::PaneId::parse("aaaaaaaa").unwrap());
        let mut l = listing(&[("api", true), ("web", true), ("shut", false), ("docs", true)]);
        let [web, api, shut] = ["web", "api", "shut"].map(|n| RemoteTab::Project(n.into()));
        l.open_tabs = Some(vec![web.clone(), shell.clone(), shut.clone(), api.clone()]);
        l.open_selected = Some(shell.clone());
        // Open with no tab there: last. One that isn't open has none here.
        let (tabs, selected) = open_there(&l);
        assert_eq!(tabs, [web, shell.clone(), api, projects(&["docs"]).remove(0)]);
        assert_eq!(selected, Some(shell));
        l.open_selected = Some(shut);
        assert_eq!(open_there(&l).1, None);
    }

    #[test]
    fn an_older_listing_has_its_open_projects_in_the_order_it_gives() {
        let mut l = listing(&[("api", true), ("web", true), ("shut", false), ("docs", true)]);
        assert_eq!(open_there(&l), (projects(&["api", "web", "docs"]), None), "no order: as listed");
        l.tab_order = Some(["docs", "shut", "web"].map(String::from).to_vec());
        l.selected_tab = Some("web".into());
        let selected = projects(&["web"]).pop();
        assert_eq!(open_there(&l), (projects(&["docs", "web", "api"]), selected));
    }

    #[test]
    fn nothing_open_there_is_nothing() {
        let names: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
        let shut: Vec<(&str, bool)> = names.iter().map(|n| (n.as_str(), false)).collect();
        assert_eq!(open_there(&listing(&shut)), (Vec::new(), None));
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
