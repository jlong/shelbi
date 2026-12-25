//! A window's project tabs (`project-tabs`): one per open project, in the
//! order they were opened, saved with the window's state so the order
//! survives a restart.
//!
//! The toolkit-free part: which projects have tabs and in what order. The
//! tab bar (`crate::views::tab_bar`) draws them and the window
//! (`crate::app`) acts on them.
//!
//! The open set is `shelbi_state::list_open_projects` (as of the catalog's
//! last refresh), which knows nothing of order: a tab already in the saved
//! order keeps its place, and a project newly found open goes at the end,
//! unless another window already has a tab for it (each window keeps its own
//! tabs: one torn off into a new window, or dragged to another, stays there).
//! The window's own project always has a tab, open on disk yet or not
//! (bringing it up is still on its way, or it waits on onboarding).
//!
//! Dragging a tab moves it ([`ProjectTabs::move_to`]), or into another
//! window ([`ProjectTabs::insert_at`] there); the order is saved the same
//! way, so ⌘1 to ⌘9 and the next launch follow it.
//!
//! A tab set is one machine's (`ms-window-machine`): a window is on one
//! machine at a time and keeps a set per machine (`crate::machine_tabs`). A
//! tab is named by its project's [`ProjectKey`] as a string ([`tab_id`]): the
//! bare name for a project here (`web`), `host:name` for one on another
//! machine (`devbox:web`), so a local `api` and `devbox:api` are two tabs. A
//! project id is lowercase `[a-z0-9_-]`, never a `:`, so [`tab_key`] reads
//! either back exactly. A set refuses a project tab of another machine
//! ([`ProjectTabs::belongs`]), so no window ever shows two machines' tabs.
//! The open set is this machine's: only this Mac's set follows it.
//!
//! A window may also hold one New tab ([`NEW_TAB`], `new-tab-launch`): the
//! `+` becomes it (`new-tab-plus-morph`), and it shows the launch screen
//! until a project takes its place ([`ProjectTabs::replace`]). It is always
//! the last tab, in the `+`'s slot: a project added while it is open goes
//! before it, and nothing moves a tab past it or moves it. The project tabs
//! before it are the bar's strip ([`ProjectTabs::strip`]), the ones a drag
//! reorders. It is no project: the open set never drops it, it is left out of
//! what is saved ([`ProjectTabs::projects`]), and nothing that closes
//! projects counts it.
//!
//! A shell tab (`desktop-open-shell`, [`shell_tab_id`]) is no project either:
//! a login shell the New tab's Open Shell opened in its place, on this set's
//! machine. Like the New tab it is no part of the saved project tabs (the
//! window's state keeps shells apart) and the open set never drops it, but it sits in the
//! strip like a project's tab. It lives in its window, so it is never dropped
//! into another ([`ProjectTabs::insert_at`]).

use shelbi_app::launch::machines::MachineId;
use shelbi_app::source::ProjectKey;

/// The New tab's id among the projects': a `/` never appears in a project
/// id (a file stem), so no project can be named this.
pub const NEW_TAB: &str = "/new-tab";

/// What every shell tab's id starts with (a `/`, so no project's).
pub const SHELL_TAB_PREFIX: &str = "/shell/";

/// The id of the window's `n`th shell tab.
pub fn shell_tab_id(n: u64) -> String {
    format!("{SHELL_TAB_PREFIX}{n}")
}

/// Whether tab `id` is a shell's.
pub fn is_shell_tab(id: &str) -> bool {
    id.starts_with(SHELL_TAB_PREFIX)
}

/// Whether tab `id` is a project's: neither the New tab nor a shell's (a
/// project id never starts with a `/`).
pub fn is_project_tab(id: &str) -> bool {
    !id.starts_with('/')
}

/// The tab id of `key`'s project: its name here, `host:name` on another
/// machine (the key's own string form, which notices use too).
pub fn tab_id(key: &ProjectKey) -> String {
    key.to_string()
}

/// The project a tab id names ([`tab_id`] read back): `host:name` is `name`
/// on `host` (a project id has no `:`; a host may), anything else is a
/// project here.
pub fn tab_key(id: &str) -> ProjectKey {
    match id.rsplit_once(':') {
        Some((host, name)) if !host.is_empty() && !name.is_empty() => ProjectKey::remote(host, name),
        _ => ProjectKey::local(id),
    }
}

/// Whether tab `id` is a project on another machine.
#[cfg(test)]
pub fn is_remote_id(id: &str) -> bool {
    !tab_key(id).is_local()
}

/// The machine project tab `id` is on (`None` for the New tab or a shell's,
/// which belong to whichever set holds them).
pub fn machine_of(id: &str) -> Option<MachineId> {
    is_project_tab(id).then(|| MachineId::from_host(tab_key(id).host()))
}

/// One machine's tabs, in order, by tab id ([`tab_id`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTabs {
    /// The machine the set is on: its every project tab is this machine's.
    machine: MachineId,
    order: Vec<String>,
}

impl Default for ProjectTabs {
    /// This Mac's set, empty.
    fn default() -> Self {
        ProjectTabs::empty_on(MachineId::Local)
    }
}

impl ProjectTabs {
    /// This Mac's tabs in a saved `order` (duplicates, empty names and other
    /// machines' projects dropped).
    #[cfg(test)]
    pub fn new(order: impl IntoIterator<Item = String>) -> ProjectTabs {
        ProjectTabs::on(MachineId::Local, order)
    }

    /// `machine`'s tabs in a saved `order` (duplicates, empty names and other
    /// machines' projects dropped).
    pub fn on(machine: MachineId, order: impl IntoIterator<Item = String>) -> ProjectTabs {
        let mut tabs = ProjectTabs::empty_on(machine);
        for name in order {
            tabs.insert(&name);
        }
        tabs
    }

    /// `machine`'s set, with no tab.
    pub fn empty_on(machine: MachineId) -> ProjectTabs {
        ProjectTabs {
            machine,
            order: Vec::new(),
        }
    }

    /// The machine the set is on.
    pub fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// Whether tab `id` may be in this set: the New tab and a shell's always
    /// (they belong to the set they were opened in), a project's only when
    /// it is on the set's machine.
    pub fn belongs(&self, id: &str) -> bool {
        machine_of(id).is_none_or(|m| m == self.machine)
    }

    /// Whether every project tab is on the set's machine (the invariant
    /// [`Self::insert`] and its kin keep).
    pub fn is_one_machine(&self) -> bool {
        self.order.iter().all(|id| self.belongs(id))
    }

    /// Whether the set has no tab at all.
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// The tabs' projects, in order.
    pub fn order(&self) -> &[String] {
        &self.order
    }

    /// The tabs before the New tab (all of them when there is none): the
    /// project tabs the bar draws before its `+` slot, and a drag reorders.
    pub fn strip(&self) -> &[String] {
        match self.order.last() {
            Some(last) if last == NEW_TAB => &self.order[..self.order.len() - 1],
            _ => &self.order,
        }
    }

    /// Where the tabs end for a project tab: before the New tab, if any.
    fn strip_len(&self) -> usize {
        self.strip().len()
    }

    /// The `n`th tab's project, counting from 1 (the ⌘N it answers to).
    pub fn nth(&self, n: usize) -> Option<&str> {
        n.checked_sub(1).and_then(|i| self.order.get(i)).map(String::as_str)
    }

    /// The tab after `from` (`forward`) or before it, in the order the bar
    /// shows them, wrapping at the ends: what Show Next Tab and Show
    /// Previous Tab select. `None` with one tab, or with `from` not in the
    /// set.
    pub fn step(&self, from: &str, forward: bool) -> Option<&str> {
        let at = self.order.iter().position(|p| p == from)?;
        let len = self.order.len();
        if len < 2 {
            return None;
        }
        let to = if forward { (at + 1) % len } else { (at + len - 1) % len };
        self.order.get(to).map(String::as_str)
    }

    /// The tabs' projects, in order, without the New tab or a shell's: what
    /// closing other projects counts.
    pub fn projects(&self) -> Vec<String> {
        self.order.iter().filter(|p| is_project_tab(p)).cloned().collect()
    }

    /// [`Self::projects`] as keys: what the window saves.
    pub fn keys(&self) -> Vec<ProjectKey> {
        self.order.iter().filter(|p| is_project_tab(p)).map(|p| tab_key(p)).collect()
    }

    /// `machine`'s tabs for saved `keys`, in order (another machine's
    /// dropped).
    pub fn from_keys<'a>(machine: MachineId, keys: impl IntoIterator<Item = &'a ProjectKey>) -> ProjectTabs {
        ProjectTabs::on(machine, keys.into_iter().map(tab_id))
    }

    /// Whether any tab is a project on `host`.
    pub fn has_host(&self, host: &str) -> bool {
        self.order.iter().any(|p| tab_key(p).host() == Some(host))
    }

    pub fn contains(&self, project: &str) -> bool {
        self.order.iter().any(|p| p == project)
    }

    /// Give `project` a tab, at the end (before the New tab, which stays
    /// last), unless it has one or is another machine's. Whether the tabs
    /// changed.
    pub fn insert(&mut self, project: &str) -> bool {
        if project.is_empty() || self.contains(project) || !self.belongs(project) {
            return false;
        }
        if project == NEW_TAB {
            self.order.push(project.to_string());
        } else {
            self.order.insert(self.strip_len(), project.to_string());
        }
        true
    }

    /// Give restored shell tab `id` its saved place, `index` (past the end
    /// means last, before the New tab), unless it has one. Whether the tabs
    /// changed.
    pub fn insert_shell_at(&mut self, id: &str, index: usize) -> bool {
        if !is_shell_tab(id) || self.contains(id) {
            return false;
        }
        self.order.insert(index.min(self.strip_len()), id.to_string());
        true
    }

    /// Give `project` a tab at `index` (past the end means last, before the
    /// New tab), unless it has one: a tab dropped in from another window
    /// (never the New tab or a shell's, which stay in theirs, nor another
    /// machine's project). Whether the tabs changed.
    pub fn insert_at(&mut self, project: &str, index: usize) -> bool {
        if project.is_empty() || !is_project_tab(project) || self.contains(project) || !self.belongs(project) {
            return false;
        }
        self.order.insert(index.min(self.strip_len()), project.to_string());
        true
    }

    /// Take `project`'s tab away. Whether it had one.
    pub fn remove(&mut self, project: &str) -> bool {
        let before = self.order.len();
        self.order.retain(|p| p != project);
        self.order.len() != before
    }

    /// `old`'s tab becomes `new`'s, in its place: the New tab a project was
    /// opened from (so the project's tab is the last, and the `+` comes back
    /// after it). When `new` has a tab already, `old`'s just goes. Another
    /// machine's `new` changes nothing. Whether the tabs changed.
    pub fn replace(&mut self, old: &str, new: &str) -> bool {
        if !self.belongs(new) {
            return false;
        }
        let Some(at) = self.order.iter().position(|p| p == old) else {
            return self.insert(new);
        };
        if new.is_empty() || self.contains(new) {
            self.order.remove(at);
        } else {
            self.order[at] = new.to_string();
        }
        true
    }

    /// Move `project`'s tab to `index` in the order (past the end means
    /// last, before the New tab), the other tabs keeping their relative
    /// order. Whether the tabs changed: not when `project` has no tab, is
    /// there already, or is the New tab (pinned last).
    pub fn move_to(&mut self, project: &str, index: usize) -> bool {
        let Some(from) = self.order.iter().position(|p| p == project).filter(|_| project != NEW_TAB) else {
            return false;
        };
        let to = index.min(self.strip_len() - 1);
        if to == from {
            return false;
        }
        let tab = self.order.remove(from);
        self.order.insert(to, tab);
        true
    }

    /// Put the project tabs in the order of their projects' `place`s (by
    /// name), those with the same one staying in theirs. The New tab and the
    /// shells' stay where they are among them. Whether the tabs changed.
    pub fn arrange<K: Ord>(&mut self, place: impl Fn(&str) -> K) -> bool {
        let before = self.projects();
        let mut projects = before.clone();
        projects.sort_by_key(|id| place(&tab_key(id).name));
        if projects == before {
            return false;
        }
        let slots = self.order.iter_mut().filter(|id| is_project_tab(id));
        for (slot, project) in slots.zip(projects) {
            *slot = project;
        }
        true
    }

    /// Where `project`'s tab lands when dropped in gap `slot` (0 before the
    /// first tab, `strip().len()` after the last), as a [`Self::move_to`]
    /// index. `None` when the drop would leave it where it is (the gaps on
    /// either side of it), or it has no tab in the strip.
    pub fn landing(&self, project: &str, slot: usize) -> Option<usize> {
        let from = self.strip().iter().position(|p| p == project)?;
        let slot = slot.min(self.strip_len());
        let to = if slot > from { slot - 1 } else { slot };
        (to != from).then_some(to)
    }

    /// The tab that takes over when `project`'s closes: its right neighbor,
    /// or its left one when it was last. `None` when it is the only tab, or
    /// has none.
    pub fn neighbor(&self, project: &str) -> Option<&str> {
        let at = self.order.iter().position(|p| p == project)?;
        self.order
            .get(at + 1)
            .or_else(|| at.checked_sub(1).and_then(|i| self.order.get(i)))
            .map(String::as_str)
    }

    /// Follow the open set: a tab whose project is no longer `open` goes,
    /// a project newly open gets a tab at the end (in `open`'s order) unless
    /// another window has one for it (`elsewhere`: a tab torn off into its
    /// own window, or moved to another, stays where it went), and
    /// `current` (the window's own project, `None` on the chooser) keeps or
    /// gets one either way. The New tab and a shell's are no projects: they
    /// stay. `open` is this Mac's open set: another machine's set doesn't
    /// follow it (only `current` is added there). With `open` unknown
    /// (`None`: a catalog not yet read) nothing goes, and only `current` is
    /// added. Whether the tabs changed. (The window holds tabs too:
    /// [`Self::reconcile_holding`].)
    #[cfg(test)]
    pub fn reconcile(&mut self, open: Option<&[String]>, current: Option<&str>, elsewhere: &[String]) -> bool {
        self.reconcile_holding(open, current, &[], elsewhere)
    }

    /// [`Self::reconcile`], keeping the tabs in `held` that are here though
    /// their project isn't `open`: ones the window is bringing up (the open
    /// record not written yet) or failed to bring up. It adds none.
    pub fn reconcile_holding(
        &mut self,
        open: Option<&[String]>,
        current: Option<&str>,
        held: &[String],
        elsewhere: &[String],
    ) -> bool {
        let before = self.order.clone();
        if let Some(open) = open.filter(|_| self.machine.is_local()) {
            self.order.retain(|p| {
                !is_project_tab(p)
                    || current == Some(p.as_str())
                    || held.contains(p)
                    || open.iter().any(|o| o == p)
            });
            for project in open.iter().filter(|p| !elsewhere.contains(p)) {
                self.insert(project);
            }
        }
        if let Some(current) = current {
            self.insert(current);
        }
        self.order != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs(names: &[&str]) -> ProjectTabs {
        ProjectTabs::new(names.iter().map(|n| n.to_string()))
    }

    fn open(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_saved_order_loads_without_duplicates() {
        let t = ProjectTabs::new(["web", "", "api", "web"].map(String::from));
        assert_eq!(t.order(), ["web", "api"]);
    }

    #[test]
    fn nth_counts_from_one() {
        let t = tabs(&["web", "api", "docs"]);
        assert_eq!(t.nth(1), Some("web"));
        assert_eq!(t.nth(3), Some("docs"));
        assert_eq!(t.nth(4), None);
        assert_eq!(t.nth(0), None);
    }

    #[test]
    fn a_step_walks_the_tabs_in_order_and_wraps_at_the_ends() {
        let shell = shell_tab_id(1);
        let mut t = tabs(&["web", "api"]);
        assert!(t.insert(&shell));
        assert!(t.insert("docs"));
        assert_eq!(t.order(), ["web", "api", shell.as_str(), "docs"]);
        // Next: project to project, into a shell's tab and out again.
        assert_eq!(t.step("web", true), Some("api"));
        assert_eq!(t.step("api", true), Some(shell.as_str()));
        assert_eq!(t.step(&shell, true), Some("docs"));
        // Previous, the other way.
        assert_eq!(t.step("docs", false), Some(shell.as_str()));
        assert_eq!(t.step("api", false), Some("web"));
        // The ends wrap.
        assert_eq!(t.step("docs", true), Some("web"));
        assert_eq!(t.step("web", false), Some("docs"));
        // A tab not in the set steps nowhere.
        assert_eq!(t.step("gone", true), None);
    }

    #[test]
    fn a_single_tab_steps_nowhere() {
        let t = tabs(&["web"]);
        assert_eq!(t.step("web", true), None);
        assert_eq!(t.step("web", false), None);
        assert_eq!(tabs(&[]).step("web", true), None);
    }

    #[test]
    fn a_new_project_goes_at_the_end() {
        let mut t = tabs(&["web", "api"]);
        assert!(t.insert("docs"));
        assert!(!t.insert("web"), "already there");
        assert_eq!(t.order(), ["web", "api", "docs"]);
    }

    #[test]
    fn closing_selects_the_right_neighbor_else_the_left() {
        let t = tabs(&["web", "api", "docs"]);
        assert_eq!(t.neighbor("web"), Some("api"));
        assert_eq!(t.neighbor("api"), Some("docs"));
        assert_eq!(t.neighbor("docs"), Some("api"), "the last tab falls back left");
        assert_eq!(tabs(&["web"]).neighbor("web"), None, "the only tab");
        assert_eq!(t.neighbor("gone"), None);
    }

    #[test]
    fn remove_drops_the_tab() {
        let mut t = tabs(&["web", "api"]);
        assert!(t.remove("web"));
        assert!(!t.remove("web"));
        assert_eq!(t.order(), ["api"]);
    }

    #[test]
    fn move_to_places_a_tab_and_keeps_the_others_in_order() {
        let mut t = tabs(&["web", "api", "docs", "site"]);
        assert!(t.move_to("docs", 0), "to the start");
        assert_eq!(t.order(), ["docs", "web", "api", "site"]);
        assert!(t.move_to("docs", 3), "to the end");
        assert_eq!(t.order(), ["web", "api", "site", "docs"]);
        assert!(t.move_to("web", 99), "past the end is last");
        assert_eq!(t.order(), ["api", "site", "docs", "web"]);
        assert!(t.move_to("web", 1), "into the middle");
        assert_eq!(t.order(), ["api", "web", "site", "docs"]);
        assert!(!t.move_to("web", 1), "its own position");
        assert!(!t.move_to("docs", 9), "last already");
        assert!(!t.move_to("gone", 0), "an unknown project");
        assert_eq!(t.order(), ["api", "web", "site", "docs"]);
        assert!(!ProjectTabs::default().move_to("web", 0), "no tabs");
    }

    #[test]
    fn arranging_moves_only_the_project_tabs() {
        let shell = shell_tab_id(1);
        let mut t = tabs(&["web", "api"]);
        t.insert(&shell);
        for id in ["docs", "site", NEW_TAB] {
            t.insert(id);
        }
        // docs, then web; the rest after them as they were.
        let place = |name: &str| ["docs", "web"].iter().position(|n| *n == name).unwrap_or(9);
        assert!(t.arrange(place));
        assert_eq!(t.order(), ["docs", "web", shell.as_str(), "api", "site", NEW_TAB]);
        assert!(!t.arrange(place), "in order already");
    }

    #[test]
    fn a_drop_gap_lands_before_the_tab_after_it() {
        let t = tabs(&["web", "api", "docs"]);
        // Gaps: 0 |web| 1 |api| 2 |docs| 3.
        assert_eq!(t.landing("docs", 0), Some(0), "before the first");
        assert_eq!(t.landing("docs", 1), Some(1), "between web and api");
        assert_eq!(t.landing("web", 2), Some(1), "past api, which steps left");
        assert_eq!(t.landing("web", 3), Some(2), "after the last");
        assert_eq!(t.landing("web", 9), Some(2), "past the end is the end");
        assert_eq!(t.landing("api", 1), None, "its own left gap");
        assert_eq!(t.landing("api", 2), None, "its own right gap");
        assert_eq!(t.landing("gone", 0), None);
        let mut moved = t.clone();
        assert!(moved.move_to("web", t.landing("web", 2).unwrap()));
        assert_eq!(moved.order(), ["api", "web", "docs"]);
    }

    #[test]
    fn reconcile_keeps_the_saved_order_and_appends_new_ones() {
        // `list_open_projects` is sorted by name; the tabs keep their own order.
        let mut t = tabs(&["web", "api"]);
        assert!(t.reconcile(Some(&open(&["api", "docs", "web"])), Some("web"), &[]));
        assert_eq!(t.order(), ["web", "api", "docs"]);
        assert!(!t.reconcile(Some(&open(&["api", "docs", "web"])), Some("web"), &[]), "settled");
    }

    #[test]
    fn reconcile_drops_closed_projects_but_never_the_current_one() {
        let mut t = tabs(&["web", "api", "docs"]);
        // `docs` was quit elsewhere; `web` (this window's) isn't recorded open
        // yet (its orchestrator is still coming up).
        assert!(t.reconcile(Some(&open(&["api"])), Some("web"), &[]));
        assert_eq!(t.order(), ["web", "api"]);
        // The chooser has no current project.
        assert!(t.reconcile(Some(&open(&[])), None, &[]));
        assert!(t.order().is_empty());
    }

    /// A tab the window holds (its project coming up, or failed to) stays
    /// off the open set; holding one it has no tab for adds none.
    #[test]
    fn a_held_tab_stays_though_its_project_is_not_open() {
        let mut t = tabs(&["web", "sprite", "api"]);
        let held = open(&["sprite", "docs"]);
        assert!(t.reconcile_holding(Some(&open(&["web"])), Some("web"), &held, &[]));
        assert_eq!(t.order(), ["web", "sprite"], "api closed, sprite held, no docs tab");
        assert!(t.reconcile_holding(Some(&open(&["web"])), Some("web"), &[], &[]));
        assert_eq!(t.order(), ["web"], "let go, it follows the open set");
    }

    #[test]
    fn a_project_with_a_tab_in_another_window_gets_none_here() {
        // `docs` was torn off into its own window: a refresh doesn't bring
        // its tab back here, and a project newly open goes to one window.
        let mut t = tabs(&["web", "api"]);
        let elsewhere = open(&["docs", "site"]);
        assert!(!t.reconcile(Some(&open(&["api", "docs", "web"])), Some("web"), &elsewhere));
        assert_eq!(t.order(), ["web", "api"]);
        assert!(t.reconcile(Some(&open(&["api", "docs", "new", "web"])), Some("web"), &elsewhere));
        assert_eq!(t.order(), ["web", "api", "new"]);
        // A tab it already has stays, though another window has one too.
        let mut t = tabs(&["web", "docs"]);
        assert!(!t.reconcile(Some(&open(&["docs", "web"])), Some("web"), &elsewhere));
        assert_eq!(t.order(), ["web", "docs"]);
    }

    #[test]
    fn insert_at_places_a_dropped_in_tab() {
        let mut t = tabs(&["web", "api"]);
        assert!(t.insert_at("docs", 1));
        assert_eq!(t.order(), ["web", "docs", "api"]);
        assert!(t.insert_at("site", 9), "past the end is last");
        assert!(!t.insert_at("web", 0), "it has one");
        assert_eq!(t.order(), ["web", "docs", "api", "site"]);
    }

    #[test]
    fn the_new_tab_is_no_project() {
        let mut t = tabs(&["web", "api", NEW_TAB]);
        assert_eq!(t.projects(), ["web", "api"], "left out of what is saved");
        // The open set never names it, and it stays all the same.
        assert!(!t.reconcile(Some(&open(&["api", "web"])), Some("web"), &[]));
        assert_eq!(t.order(), ["web", "api", NEW_TAB]);
        assert!(t.reconcile(Some(&open(&[])), None, &[]));
        assert_eq!(t.order(), [NEW_TAB]);
    }

    #[test]
    fn the_new_tab_stays_last() {
        // Opened with tabs, it goes at the end; projects opened after it go
        // before it, however they arrive.
        let mut t = tabs(&["web", NEW_TAB, "api"]);
        assert_eq!(t.order(), ["web", "api", NEW_TAB], "a saved order puts it last");
        assert_eq!(t.strip(), ["web", "api"]);
        assert!(t.insert("docs"));
        assert!(t.reconcile(Some(&open(&["api", "docs", "site", "web"])), Some("web"), &[]));
        assert!(t.insert_at("ops", 99), "dropped in past the end");
        assert_eq!(t.order(), ["web", "api", "docs", "site", "ops", NEW_TAB]);
        // Nothing moves it, or moves a tab past it.
        assert!(!t.move_to(NEW_TAB, 0));
        assert!(t.move_to("web", 99));
        assert_eq!(t.order(), ["api", "docs", "site", "ops", "web", NEW_TAB]);
        assert!(!t.insert_at(NEW_TAB, 0), "never dropped in");
        // Its gap is no drop gap: past the strip is the strip's end.
        assert_eq!(t.landing("api", 99), Some(4));
        assert_eq!(t.landing(NEW_TAB, 0), None);
        // ⌘N counts it, after the projects.
        assert_eq!(t.nth(6), Some(NEW_TAB));
        assert_eq!(tabs(&["web"]).strip(), ["web"], "no New tab: the strip is every tab");
    }

    #[test]
    fn a_project_takes_the_new_tabs_place() {
        let mut t = tabs(&["web", "api", NEW_TAB]);
        assert!(t.replace(NEW_TAB, "docs"));
        assert_eq!(t.order(), ["web", "api", "docs"], "in its place, the last");
        // A project with a tab already: the New tab just goes.
        let mut t = tabs(&["web", "api", NEW_TAB]);
        assert!(t.replace(NEW_TAB, "api"));
        assert_eq!(t.order(), ["web", "api"]);
        // No New tab: the project goes at the end.
        let mut t = tabs(&["web"]);
        assert!(t.replace(NEW_TAB, "api"));
        assert_eq!(t.order(), ["web", "api"]);
    }

    #[test]
    fn a_shell_tab_is_no_project() {
        let shell = shell_tab_id(1);
        assert!(is_shell_tab(&shell) && !is_project_tab(&shell));
        assert!(!is_shell_tab(NEW_TAB) && !is_project_tab(NEW_TAB));
        assert!(!is_shell_tab("web") && is_project_tab("web") && is_project_tab("devbox:api"));
        // It takes the New tab's place, in the strip, and stays there.
        let mut t = tabs(&["web", NEW_TAB]);
        assert!(t.replace(NEW_TAB, &shell));
        assert_eq!(t.order(), ["web", shell.as_str()]);
        assert!(t.insert(NEW_TAB));
        assert_eq!(t.strip(), ["web", shell.as_str()]);
        // Never saved, never dropped by the open set, never dropped in.
        assert_eq!(t.projects(), ["web"]);
        assert_eq!(t.keys(), [ProjectKey::local("web")]);
        assert!(!t.reconcile(Some(&open(&["web"])), Some("web"), &[]));
        assert!(t.reconcile(Some(&open(&[])), None, &[]));
        assert_eq!(t.order(), [shell.as_str(), NEW_TAB]);
        let mut other = tabs(&["api"]);
        assert!(!other.insert_at(&shell, 0));
        assert_eq!(other.order(), ["api"]);
    }

    #[test]
    fn a_tab_id_is_the_projects_key() {
        assert_eq!(tab_id(&ProjectKey::local("api")), "api");
        assert_eq!(tab_id(&ProjectKey::remote("devbox", "api")), "devbox:api");
        assert_eq!(tab_key("api"), ProjectKey::local("api"));
        assert_eq!(tab_key("devbox:api"), ProjectKey::remote("devbox", "api"));
        // A host may carry a user, or a `:` of its own; a project id never does.
        assert_eq!(tab_key("me@devbox:api"), ProjectKey::remote("me@devbox", "api"));
        assert_eq!(tab_key("[::1]:api"), ProjectKey::remote("[::1]", "api"));
        assert_eq!(tab_key(NEW_TAB), ProjectKey::local(NEW_TAB));
        assert!(is_remote_id("devbox:api"));
        assert!(!is_remote_id("api"));
    }

    fn devbox() -> MachineId {
        MachineId::Host("devbox".into())
    }

    #[test]
    fn a_set_holds_one_machines_projects_only() {
        // This Mac's set refuses devbox's `api` (a project of one name on
        // two machines is two projects, in two sets).
        let mut here = tabs(&["api"]);
        assert!(!here.insert("devbox:api"));
        assert!(!here.insert_at("devbox:api", 0));
        assert!(!here.replace("api", "devbox:api"));
        assert_eq!(here.order(), ["api"]);
        assert!(here.is_one_machine());
        // Devbox's set refuses this Mac's, and keeps the New tab and a shell.
        let mut far = ProjectTabs::on(devbox(), ["devbox:api", "api", "studio:web"].map(String::from));
        assert_eq!(far.order(), ["devbox:api"], "another machine's projects dropped on load");
        assert!(far.insert(NEW_TAB));
        assert!(far.insert(&shell_tab_id(4)));
        assert!(!far.insert("web"));
        assert!(far.insert("devbox:web"));
        assert_eq!(far.order(), ["devbox:api", &shell_tab_id(4), "devbox:web", NEW_TAB]);
        assert_eq!(far.keys(), [ProjectKey::remote("devbox", "api"), ProjectKey::remote("devbox", "web")]);
        assert!(far.has_host("devbox"));
        assert!(!far.has_host("studio"));
        assert_eq!(ProjectTabs::from_keys(devbox(), &far.keys()).order(), ["devbox:api", "devbox:web"]);
        assert_eq!(far.machine(), &devbox());
    }

    #[test]
    fn a_tab_names_its_machine() {
        assert_eq!(machine_of("api"), Some(MachineId::Local));
        assert_eq!(machine_of("devbox:api"), Some(devbox()));
        assert_eq!(machine_of(NEW_TAB), None);
        assert_eq!(machine_of(&shell_tab_id(1)), None);
    }

    #[test]
    fn only_this_macs_set_follows_the_open_set() {
        // Devbox's set: this Mac's open set doesn't apply; only `current`
        // is added.
        let mut t = ProjectTabs::on(devbox(), ["devbox:web", "devbox:docs"].map(String::from));
        assert!(!t.reconcile(Some(&open(&["web", "api"])), Some("devbox:web"), &[]));
        assert_eq!(t.order(), ["devbox:web", "devbox:docs"]);
        assert!(t.reconcile(Some(&open(&["web"])), Some("devbox:api"), &[]));
        assert_eq!(t.order(), ["devbox:web", "devbox:docs", "devbox:api"]);
    }

    #[test]
    fn an_unknown_open_set_only_adds_the_current_project() {
        let mut t = tabs(&["web", "api"]);
        assert!(t.reconcile(None, Some("docs"), &[]));
        assert_eq!(t.order(), ["web", "api", "docs"]);
        assert!(!t.reconcile(None, None, &[]));
    }
}
