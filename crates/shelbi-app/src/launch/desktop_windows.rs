//! The part of the desktop app's window file that other programs read: which
//! tabs each window has, on which machine.
//!
//! The app writes `~/.shelbi/desktop-windows.json` (its `window_state`
//! module, whose saved sets are this module's [`SavedMachineTabs`]). `shelbi
//! remote list --json` reads this machine's own tabs from it ([`own_tabs`]),
//! so a window on another machine shows this one's projects and shells in the
//! order they have here, on the one selected here.

use std::path::Path;

use serde::{Deserialize, Serialize};

use super::ssh::{RemoteShell, RemoteTab};
use crate::panes::SavedLayout;
use crate::source::ProjectKey;

/// The desktop app's window slots, under the Shelbi home.
pub const SESSION_FILE_NAME: &str = "desktop-windows.json";

/// One machine's tab set, saved for a window that isn't on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedMachineTabs {
    /// The machine: `None` is the one the app runs on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Its project tabs, in order.
    #[serde(default)]
    pub tabs: Vec<ProjectKey>,
    /// The project selected there, if a project was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<ProjectKey>,
}

/// What is read of the file: each slot's tabs, and nothing else in it.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WindowFile {
    slots: Vec<WindowTabs>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WindowTabs {
    /// Its window was open when the app last ran. A closed one's tabs went to
    /// the other windows, so what its slot still names is out of date.
    open: bool,
    /// The project it shows; `None` on a tab that is no project's.
    project: Option<ProjectKey>,
    /// The tabs of the machine the window is on.
    tabs: Vec<ProjectKey>,
    /// Those of the machines it isn't on.
    away: Vec<SavedMachineTabs>,
    /// This machine's shell tabs, each read by itself ([`OwnShell`]): one
    /// that doesn't read costs only that one.
    shell_tabs: Vec<serde_json::Value>,
}

/// A shell tab, as the app's `SavedShellTab` writes it.
#[derive(Debug, Deserialize)]
struct OwnShell {
    /// Its place among its set's tabs, shells included.
    index: usize,
    #[serde(default)]
    label: String,
    #[serde(default)]
    named: Option<bool>,
    /// Set in a file from before remote shells, for one opened in a window
    /// on a remote: it runs here all the same, with no place among the tabs.
    #[serde(default)]
    set: Option<String>,
    layout: SavedLayout,
    #[serde(default)]
    selected: bool,
}

impl OwnShell {
    /// It as the listing has it: named by the first session in its layout
    /// (`None`: it runs none).
    fn listed(self) -> Option<RemoteShell> {
        let session = self.layout.sessions().next()?.clone();
        Some(RemoteShell { session, label: self.label, named: self.named, layout: self.layout })
    }
}

/// This machine's projects and shells as its own desktop app has them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OwnTabs {
    /// The names of its windows' local tabs, one window after another. A
    /// window away on another machine counts too, by the set it left here.
    /// `None` without a desktop app, or when its file has no local tab or
    /// can't be read (a newer app's, say): only the order is lost.
    pub order: Option<Vec<String>>,
    /// The one selected: the first window's that has a project here selected.
    pub selected: Option<String>,
    /// The same tabs with the shells in their places between the projects.
    /// `None` when there is neither.
    pub tabs: Option<Vec<RemoteTab>>,
    /// The tab selected, a shell's too: the first window's that has one here
    /// selected.
    pub shown: Option<RemoteTab>,
    /// Those shells. Whether they still run isn't looked at.
    pub shells: Vec<RemoteShell>,
}

/// [`OwnTabs`] from the app's file.
pub fn own_tabs() -> OwnTabs {
    shelbi_state::shelbi_home().map(|home| own_tabs_in(&home.join(SESSION_FILE_NAME))).unwrap_or_default()
}

/// [`own_tabs`] from the file at `path`.
pub fn own_tabs_in(path: &Path) -> OwnTabs {
    let file = std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice::<WindowFile>(&bytes).ok());
    let file = file.unwrap_or_default();
    // A `/` starts the id of a tab that is no project's (a shell's).
    let is_own = |key: &&ProjectKey| key.is_local() && !key.name.starts_with('/');
    let mut names: Vec<String> = Vec::new();
    let mut selected = None;
    let mut tabs: Vec<RemoteTab> = Vec::new();
    let mut shown = None;
    let mut shells: Vec<RemoteShell> = Vec::new();
    for window in file.slots.into_iter().filter(|w| w.open) {
        let left_here = || window.away.iter().filter(|set| set.host.is_none());
        let mut own: Vec<String> = Vec::new();
        for key in window.tabs.iter().chain(left_here().flat_map(|set| &set.tabs)).filter(is_own) {
            if !own.contains(&key.name) {
                own.push(key.name.clone());
            }
        }
        let is_selected = window.project.iter().chain(left_here().filter_map(|set| set.selected.as_ref()));
        let project = is_selected.into_iter().find(is_own).map(|key| key.name.clone());

        // `None` holds the place of a shell that doesn't read, for those
        // after it.
        let mut places: Vec<Option<RemoteTab>> = own.iter().cloned().map(RemoteTab::Project).map(Some).collect();
        let mut shell_shown = None;
        for value in window.shell_tabs {
            let place = value.get("index").and_then(serde_json::Value::as_u64);
            let shell = serde_json::from_value::<OwnShell>(value).ok();
            let (index, is_shown) = match &shell {
                Some(shell) if shell.set.is_some() => (usize::MAX, false),
                Some(shell) => (shell.index, shell.selected),
                None => (place.map_or(usize::MAX, |at| at as usize), false),
            };
            let tab = shell.and_then(OwnShell::listed).filter(|s| !shells.iter().any(|had| had.session == s.session));
            let entry = tab.as_ref().map(|s| RemoteTab::Shell(s.session.clone()));
            if is_shown {
                shell_shown = shell_shown.or_else(|| entry.clone());
            }
            places.insert(index.min(places.len()), entry);
            shells.extend(tab);
        }
        for tab in places.into_iter().flatten() {
            if !tabs.contains(&tab) {
                tabs.push(tab);
            }
        }
        shown = shown.or(shell_shown).or_else(|| project.clone().map(RemoteTab::Project));
        selected = selected.or(project);
        for name in own {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    OwnTabs {
        order: (!names.is_empty()).then_some(names),
        selected,
        tabs: (!tabs.is_empty()).then_some(tabs),
        shown,
        shells,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs_of(file: &str) -> OwnTabs {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_FILE_NAME);
        std::fs::write(&path, file).unwrap();
        own_tabs_in(&path)
    }

    fn order_of(file: &str) -> Option<Vec<String>> {
        tabs_of(file).order
    }

    fn names(names: &[&str]) -> Option<Vec<String>> {
        Some(names.iter().map(|n| n.to_string()).collect())
    }

    #[test]
    fn every_open_windows_own_tabs_count_in_the_files_order() {
        let file = r#"{"slots": [
            {"project": "web", "open": true, "tabs": ["web", "api"], "sidebar_width": 30},
            {"open": false, "tabs": ["old", "docs"]},
            {"open": true, "tabs": ["docs", "web", "ops"]}
        ]}"#;
        assert_eq!(order_of(file), names(&["web", "api", "docs", "ops"]));
    }

    #[test]
    fn a_window_away_on_a_remote_counts_by_the_set_it_left_here() {
        let file = r#"{"slots": [
            {"open": true, "machine": "devbox",
             "tabs": [{"host": "devbox", "name": "far"}],
             "away": [
                {"host": "mac3", "tabs": [{"host": "mac3", "name": "other"}]},
                {"tabs": ["web", "api"], "selected": "api"}
             ]},
            {"open": true, "tabs": ["docs"]}
        ]}"#;
        assert_eq!(order_of(file), names(&["web", "api", "docs"]));
    }

    #[test]
    fn the_selected_one_is_the_first_windows_with_a_project_here() {
        let selected = |file: &str| tabs_of(file).selected;
        // A closed window's doesn't count, nor one on a New tab or a shell.
        let file = r#"{"slots": [
            {"project": "old", "open": false, "tabs": ["old"]},
            {"project": null, "open": true, "tabs": ["ops"]},
            {"project": "api", "open": true, "tabs": ["web", "api"]},
            {"project": "docs", "open": true, "tabs": ["docs"]}
        ]}"#;
        assert_eq!(selected(file).as_deref(), Some("api"));
        // Away on another machine: the one it left selected here.
        let file = r#"{"slots": [{"open": true, "machine": "devbox",
            "project": {"host": "devbox", "name": "far"}, "tabs": [{"host": "devbox", "name": "far"}],
            "away": [{"tabs": ["web", "api"], "selected": "api"}]}]}"#;
        assert_eq!(selected(file).as_deref(), Some("api"));
        assert_eq!(selected(r#"{"slots": [{"open": true, "tabs": ["web"]}]}"#), None);
    }

    /// Remote projects in a file from before machines, and shell tabs.
    #[test]
    fn only_this_machines_projects_count() {
        let file = r#"{"slots": [{"open": true,
            "tabs": ["web", {"host": "devbox", "name": "far"}, "/shell/1", "api"],
            "shell_tabs": [{"index": 0, "layout": {}}]}]}"#;
        assert_eq!(order_of(file), names(&["web", "api"]));
    }

    #[test]
    fn a_file_that_says_nothing_or_cant_be_read_costs_only_the_order() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(own_tabs_in(&dir.path().join(SESSION_FILE_NAME)), OwnTabs::default(), "no desktop app");
        assert_eq!(order_of("{ torn"), None);
        assert_eq!(order_of(r#"{"slots": {"a": 1}}"#), None, "a newer shape");
        assert_eq!(order_of(r#"{"windows": []}"#), None);
        assert_eq!(order_of(r#"{"slots": [{"open": true}]}"#), None);
    }

    /// A shell tab at `index` whose pane is `id`, as the app saves it.
    fn shell(index: usize, id: &str, rest: &str) -> String {
        format!(
            r#"{{"index": {index}, "label": "zsh", "named": false, {rest}
                "layout": {{"root": "{id}", "panes": {{"{id}": {{"kind": "shell", "dir": "/src"}}}}, "focused": "{id}"}}}}"#
        )
    }

    /// The combined order, a shell as `$` and its session.
    fn all(file: &str) -> (Vec<String>, Option<String>) {
        let say = |tab: &RemoteTab| match tab {
            RemoteTab::Project(name) => name.clone(),
            RemoteTab::Shell(session) => format!("${session}"),
        };
        let own = tabs_of(file);
        (own.tabs.iter().flatten().map(say).collect(), own.shown.as_ref().map(say))
    }

    #[test]
    fn shells_have_their_places_between_the_projects() {
        let file = format!(
            r#"{{"slots": [
                {{"open": true, "project": null, "tabs": ["web", "api"], "shell_tabs": [{}, {}]}},
                {{"open": false, "tabs": [], "shell_tabs": [{}]}},
                {{"open": true, "project": "docs", "tabs": ["docs"], "shell_tabs": [{}]}}
            ]}}"#,
            shell(1, "aaaaaaaa", ""),
            shell(3, "bbbbbbbb", r#""selected": true,"#),
            shell(0, "cccccccc", ""),
            shell(0, "dddddddd", ""),
        );
        let (tabs, shown) = all(&file);
        assert_eq!(tabs, ["web", "$aaaaaaaa", "api", "$bbbbbbbb", "$dddddddd", "docs"]);
        assert_eq!(shown.as_deref(), Some("$bbbbbbbb"));
        let own = tabs_of(&file);
        let sessions: Vec<&str> = own.shells.iter().map(|s| s.session.as_str()).collect();
        assert_eq!(sessions, ["aaaaaaaa", "bbbbbbbb", "dddddddd"]);
        assert_eq!((own.shells[0].label.as_str(), own.shells[0].named), ("zsh", Some(false)));
        // What an older client reads has the projects only.
        assert_eq!(own.order, names(&["web", "api", "docs"]));
        assert_eq!(own.selected.as_deref(), Some("docs"));
    }

    #[test]
    fn a_window_away_on_a_remote_leaves_its_shells_here_too() {
        let far = shell(0, "ffffffff", r#""set": "devbox","#);
        let file = format!(
            r#"{{"slots": [{{"open": true, "machine": "devbox",
                "project": {{"host": "devbox", "name": "far"}}, "tabs": [{{"host": "devbox", "name": "far"}}],
                "away": [{{"tabs": ["web", "api"], "selected": "api"}}],
                "shell_tabs": [{}], "far_shell_tabs": [{far}]}}]}}"#,
            shell(1, "aaaaaaaa", ""),
        );
        assert_eq!(all(&file), (vec!["web".into(), "$aaaaaaaa".into(), "api".into()], Some("api".into())));
    }

    #[test]
    fn a_shell_that_doesnt_read_costs_only_itself() {
        let file = format!(
            r#"{{"slots": [{{"open": true, "tabs": ["web", "api"],
                "shell_tabs": [{{"index": 0, "layout": {{"kind": "hologram"}}}}, {}]}}]}}"#,
            shell(2, "aaaaaaaa", ""),
        );
        assert_eq!(all(&file).0, ["web", "$aaaaaaaa", "api"], "the next one keeps its place");
        // Only a shell open: there is no order of projects to give.
        let own = tabs_of(&format!(r#"{{"slots": [{{"open": true, "shell_tabs": [{}]}}]}}"#, shell(0, "aaaaaaaa", "")));
        assert_eq!((own.order, own.tabs.map(|t| t.len())), (None, Some(1)));
        // A pane still choosing runs nothing.
        let choosing = shell(0, "aaaaaaaa", "").replace(r#""kind": "shell""#, r#""kind": "choosing""#);
        assert_eq!(tabs_of(&format!(r#"{{"slots": [{{"open": true, "shell_tabs": [{choosing}]}}]}}"#)), OwnTabs::default());
    }
}
