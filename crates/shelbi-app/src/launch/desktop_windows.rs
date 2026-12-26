//! The part of the desktop app's window file that other programs read: which
//! project tabs each window has, on which machine.
//!
//! The app writes `~/.shelbi/desktop-windows.json` (its `window_state`
//! module, whose saved sets are this module's [`SavedMachineTabs`]). `shelbi
//! remote list --json` reads this machine's own tabs from it ([`own_tabs`]),
//! so a window on another machine shows this one's projects in the order they
//! have here, on the one selected here.

use std::path::Path;

use serde::{Deserialize, Serialize};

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
}

/// This machine's projects as its own desktop app has them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnTabs {
    /// The names of its windows' local tabs, one window after another. A
    /// window away on another machine counts too, by the set it left here.
    /// `None` without a desktop app, or when its file has no local tab or
    /// can't be read (a newer app's, say): only the order is lost.
    pub order: Option<Vec<String>>,
    /// The one selected: the first window's that has a project here selected.
    pub selected: Option<String>,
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
    for window in file.slots.iter().filter(|w| w.open) {
        let left_here = || window.away.iter().filter(|set| set.host.is_none());
        for key in window.tabs.iter().chain(left_here().flat_map(|set| &set.tabs)).filter(is_own) {
            if !names.contains(&key.name) {
                names.push(key.name.clone());
            }
        }
        let shown = window.project.iter().chain(left_here().filter_map(|set| set.selected.as_ref()));
        selected = selected.or_else(|| shown.into_iter().find(is_own).map(|key| key.name.clone()));
    }
    OwnTabs { order: (!names.is_empty()).then_some(names), selected }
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
}
