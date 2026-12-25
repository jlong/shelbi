//! The part of the desktop app's window file that other programs read: which
//! project tabs each window has, on which machine.
//!
//! The app writes `~/.shelbi/desktop-windows.json` (its `window_state`
//! module, whose saved sets are this module's [`SavedMachineTabs`]). `shelbi
//! remote list --json` reads this machine's own tab order from it
//! ([`own_tab_order`]), so a window on another machine shows this one's
//! projects in the order they have here.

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
    /// The tabs of the machine the window is on.
    tabs: Vec<ProjectKey>,
    /// Those of the machines it isn't on.
    away: Vec<SavedMachineTabs>,
}

/// The order this machine's projects have in its own desktop app: the names
/// of its windows' local tabs, one window after another. A window away on
/// another machine counts too, by the set it left here. `None` without a
/// desktop app, or when its file has no local tab or can't be read (a newer
/// app's, say): only the order is lost.
pub fn own_tab_order() -> Option<Vec<String>> {
    own_tab_order_in(&shelbi_state::shelbi_home().ok()?.join(SESSION_FILE_NAME))
}

/// [`own_tab_order`] from the file at `path`.
pub fn own_tab_order_in(path: &Path) -> Option<Vec<String>> {
    let file: WindowFile = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let mut names: Vec<String> = Vec::new();
    for window in file.slots.iter().filter(|w| w.open) {
        let away = window.away.iter().filter(|set| set.host.is_none()).flat_map(|set| &set.tabs);
        for key in window.tabs.iter().chain(away) {
            // A `/` starts the id of a tab that is no project's (a shell's).
            if key.is_local() && !key.name.starts_with('/') && !names.contains(&key.name) {
                names.push(key.name.clone());
            }
        }
    }
    (!names.is_empty()).then_some(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn order_of(file: &str) -> Option<Vec<String>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SESSION_FILE_NAME);
        std::fs::write(&path, file).unwrap();
        own_tab_order_in(&path)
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
        assert_eq!(own_tab_order_in(&dir.path().join(SESSION_FILE_NAME)), None, "no desktop app");
        assert_eq!(order_of("{ torn"), None);
        assert_eq!(order_of(r#"{"slots": {"a": 1}}"#), None, "a newer shape");
        assert_eq!(order_of(r#"{"windows": []}"#), None);
        assert_eq!(order_of(r#"{"slots": [{"open": true}]}"#), None);
    }
}
