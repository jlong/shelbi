//! The order of a window's tabs on another machine (`remote-tab-order`).
//!
//! Two orders can say where a project's tab goes, and the first that names it
//! wins:
//!
//! 1. **The user's own** ([`Arrangements`]): what dragging a tab here last
//!    made of that machine's tabs. It is the machine's, not a window's, so it
//!    is still there for a new window, after a disconnect and after a quit.
//! 2. **The machine's**: how its own Shelbi app has its tabs, from its listing
//!    ([`shelbi_app::launch::RemoteListing::tab_order`]).
//!
//! A project neither names goes after those they do, where it would have been.
//!
//! A window puts its tabs in order once each time it arrives on a machine (or
//! as the machine connects, for one that waited there), and never moves them
//! after that. This Mac's own tabs follow neither.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::window_state::{load_json, write_json};

/// The arrangements, under the Shelbi home. Apart from the window slots,
/// which aren't written with Restore previous session on launch off.
pub const ARRANGEMENTS_FILE_NAME: &str = "desktop-tab-order.json";

/// How the user arranged each other machine's tabs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Arrangements {
    /// Project names by host, in order. A closed project keeps its place.
    machines: BTreeMap<String, Vec<String>>,
}

impl Arrangements {
    fn path() -> Option<PathBuf> {
        shelbi_state::shelbi_home().ok().map(|home| home.join(ARRANGEMENTS_FILE_NAME))
    }

    /// The saved arrangements; none for a missing or unreadable file.
    pub fn load() -> Arrangements {
        Self::path().map(|path| Self::load_from(&path)).unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Arrangements {
        load_json(path)
    }

    /// Save them. Blocking disk IO: call it off the UI thread.
    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path().ok_or_else(|| std::io::Error::other("no Shelbi home"))?)
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        write_json(path, self)
    }

    /// `host`'s projects as the user arranged them; empty when they haven't.
    pub fn of(&self, host: &str) -> &[String] {
        self.machines.get(host).map(Vec::as_slice).unwrap_or_default()
    }

    /// The user dragged `moved`'s tab, on `host`: see [`Dragged`].
    pub fn dragged(&mut self, host: &str, drag: Dragged) {
        let arranged = drag.arranged(self.of(host));
        self.machines.insert(host.to_string(), arranged);
    }
}

/// A tab dragged to a new place, by project name.
#[derive(Debug, Clone, Copy)]
pub struct Dragged<'a> {
    pub moved: &'a str,
    /// The window's projects, in the order the drop left them.
    pub shown: &'a [String],
    /// The machine's projects tabbed in other windows.
    pub elsewhere: &'a [String],
    /// The machine's own order.
    pub theirs: &'a [String],
}

impl Dragged<'_> {
    /// The machine's arrangement after this drag, `before` being the last one:
    /// the window's projects as it shows them, and every other one (closed, or
    /// in another window) still after the project it came after.
    fn arranged(&self, before: &[String]) -> Vec<String> {
        let mut known = before.to_vec();
        for name in self.shown.iter().chain(self.elsewhere) {
            if !known.contains(name) {
                known.push(name.clone());
            }
        }
        known.sort_by_key(|name| place(name, before, self.theirs));

        let mut arranged = self.shown.to_vec();
        // The moved tab holds no other's place: those after it stay behind.
        let mut previous: Option<&String> = None;
        for name in known.iter().filter(|name| *name != self.moved) {
            if !arranged.contains(name) {
                let after = previous.and_then(|p| arranged.iter().position(|n| n == p));
                arranged.insert(after.map_or(0, |at| at + 1), name.clone());
            }
            previous = Some(name);
        }
        arranged
    }
}

/// Where project `name` goes among its machine's tabs, to sort them by: by the
/// user's arrangement (`mine`), else the machine's own order (`theirs`), else
/// last (a stable sort leaves those as they were).
pub fn place(name: &str, mine: &[String], theirs: &[String]) -> (u8, usize) {
    let at = |order: &[String]| order.iter().position(|n| n == name);
    match (at(mine), at(theirs)) {
        (Some(at), _) => (0, at),
        (None, Some(at)) => (1, at),
        (None, None) => (2, 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(names: &str) -> Vec<String> {
        names.split_whitespace().map(String::from).collect()
    }

    fn sorted(tabs: &str, mine: &str, theirs: &str) -> Vec<String> {
        let (mut tabs, mine, theirs) = (names(tabs), names(mine), names(theirs));
        tabs.sort_by_key(|n| place(n, &mine, &theirs));
        tabs
    }

    fn after_drag(before: &str, moved: &str, shown: &str, elsewhere: &str, theirs: &str) -> Vec<String> {
        Dragged {
            moved,
            shown: &names(shown),
            elsewhere: &names(elsewhere),
            theirs: &names(theirs),
        }
        .arranged(&names(before))
    }

    #[test]
    fn mine_wins_then_the_machines_then_as_it_was() {
        assert_eq!(sorted("a b c d", "", ""), names("a b c d"));
        assert_eq!(sorted("a b c d", "", "c a"), names("c a b d"));
        assert_eq!(sorted("a b c d", "d a", "c a"), names("d a c b"));
        // Named, but with no tab: left out.
        assert_eq!(sorted("a b", "b x a", "y"), names("b a"));
    }

    #[test]
    fn a_first_drag_arranges_what_the_window_shows() {
        assert_eq!(after_drag("", "c", "c a b", "", "a b c"), names("c a b"));
        // Another window's tabs keep the machine's order around it.
        assert_eq!(after_drag("", "e", "e d", "a b c", "a b c d e"), names("a b c e d"));
        assert_eq!(after_drag("", "b", "b a c", "d e", "a b c d e"), names("b a c d e"));
    }

    #[test]
    fn a_closed_project_keeps_its_place_through_a_drag() {
        // x, closed, came after a.
        assert_eq!(after_drag("a x b c", "c", "c a b", "", ""), names("c a x b"));
        // The one before it is dragged away: it doesn't go along.
        assert_eq!(after_drag("a x b", "a", "b a", "", ""), names("x b a"));
        assert_eq!(after_drag("x y a b", "b", "b a", "", ""), names("x y b a"));
    }

    #[test]
    fn a_project_new_since_the_arrangement_joins_it_where_it_was_dropped() {
        assert_eq!(after_drag("b a", "n", "b n a", "", "a b n"), names("b n a"));
    }

    #[test]
    fn arrangements_are_per_machine_and_round_trip() {
        let dir = std::env::temp_dir().join(format!("shelbi-desktop-tab-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join(ARRANGEMENTS_FILE_NAME);
        assert_eq!(Arrangements::load_from(&path), Arrangements::default());
        let mut all = Arrangements::default();
        let shown = names("b a");
        all.dragged("devbox", Dragged { moved: "b", shown: &shown, elsewhere: &[], theirs: &[] });
        assert_eq!(all.of("devbox"), shown);
        assert!(all.of("mac2").is_empty());
        all.save_to(&path).unwrap();
        assert_eq!(Arrangements::load_from(&path), all);
        std::fs::write(&path, "{ torn").unwrap();
        assert_eq!(Arrangements::load_from(&path), Arrangements::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
