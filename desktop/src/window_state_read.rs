//! Reading the window slots a piece at a time, so one that doesn't read
//! costs only itself.
//!
//! The file may hold something this build can't read: a hand edit, or a pane
//! kind of a later Shelbi's. So each slot, each of its fields, and each tab
//! in it is read on its own ([`read`]). What doesn't read is left out, and
//! everything else comes back as it was. [`WindowSession::load`] keeps a
//! copy of the file first.
//!
//! A shell tab's sessions outlive the app, and only its saved tab leads back
//! to them. So a shell tab that doesn't read is put back together from what
//! does ([`rescue`]): its shells return in it, side by side when its layout is
//! what was wrong. Ending them instead could stop work still running in them
//! over a file the user never sees. Only a tab with no pane left to name is
//! left out whole.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{Map, Value};
use shelbi_app::panes::{Axis, Child, Node, PaneId, SavedLayout, SavedPane, TabKind, MAX_PANES};
use shelbi_app::source::ProjectKey;

use crate::window_state::{SavedMachineTabs, SavedShellTab, Slot, WindowSession};

/// This Mac's shell tabs in a slot, and the other machines'.
const SHELLS: &str = "shell_tabs";
const FAR_SHELLS: &str = "far_shell_tabs";

/// The session in `bytes`, and a line for each part of it that didn't read
/// (none for a good file).
pub(crate) fn read(bytes: &[u8]) -> (WindowSession, Vec<String>) {
    let nothing = |why: String| (WindowSession::default(), vec![why]);
    let mut file = match serde_json::from_slice(bytes) {
        Ok(Value::Object(file)) => file,
        Ok(_) => return nothing("not a JSON object".into()),
        Err(e) => return nothing(e.to_string()),
    };
    let slots = match file.remove("slots") {
        None => Vec::new(),
        Some(Value::Array(slots)) => slots,
        Some(_) => return nothing("its slots aren't a list".into()),
    };
    let mut reader = Reader {
        held: slots.iter().flat_map(held_panes).collect(),
        problems: Vec::new(),
    };
    // One that doesn't read keeps its place: the others are known by theirs.
    let slots = slots.into_iter().enumerate().map(|(at, raw)| reader.slot(at, raw)).collect();
    (WindowSession { slots }, reader.problems)
}

struct Reader {
    /// The panes a shell tab has: none is in two.
    held: HashSet<PaneId>,
    problems: Vec<String>,
}

impl Reader {
    fn slot(&mut self, at: usize, raw: Value) -> Slot {
        let Value::Object(fields) = raw else {
            self.problems.push(format!("window {at}: not a JSON object"));
            return Slot::default();
        };
        let mut good = Map::new();
        for (key, value) in fields {
            let what = format!("window {at}: {key}");
            let value = match (key.as_str(), value) {
                (SHELLS | FAR_SHELLS, Value::Array(tabs)) => self.shell_tabs(&what, tabs, key == FAR_SHELLS),
                ("tabs", tabs) => self.each::<ProjectKey>(&what, tabs),
                ("away", Value::Array(sets)) => {
                    let sets = sets.into_iter().map(|set| self.away_set(&what, set)).collect();
                    self.each::<SavedMachineTabs>(&what, Value::Array(sets))
                }
                (_, value) => value,
            };
            let field = Value::Object(Map::from_iter([(key.clone(), value)]));
            match Slot::deserialize(&field) {
                Ok(_) => good.extend(field.as_object().cloned().unwrap_or_default()),
                Err(e) => self.problems.push(format!("{what}: {e}")),
            }
        }
        Slot::deserialize(Value::Object(good)).unwrap_or_else(|e| {
            self.problems.push(format!("window {at}: {e}"));
            Slot::default()
        })
    }

    /// `list` with only the entries that read as a `T`.
    fn each<T: DeserializeOwned>(&mut self, what: &str, list: Value) -> Value {
        let Value::Array(mut list) = list else {
            return list;
        };
        list.retain(|raw| match T::deserialize(raw) {
            Ok(_) => true,
            Err(e) => {
                self.problems.push(format!("{what}: {e}"));
                false
            }
        });
        Value::Array(list)
    }

    /// Another machine's tab set with only the tabs that read. One whose
    /// machine doesn't is left whole, to be left out: its tabs aren't this
    /// Mac's.
    fn away_set(&mut self, what: &str, mut set: Value) -> Value {
        if let Some(tabs) = set.get_mut("tabs") {
            *tabs = self.each::<ProjectKey>(what, tabs.take());
        }
        if let Some(selected) = set.get_mut("selected") {
            if let Err(e) = Option::<ProjectKey>::deserialize(&*selected) {
                self.problems.push(format!("{what}: {e}"));
                *selected = Value::Null;
            }
        }
        set
    }

    fn shell_tabs(&mut self, what: &str, tabs: Vec<Value>, far: bool) -> Value {
        let mut good = Vec::new();
        for (at, raw) in tabs.into_iter().enumerate() {
            let Err(why) = check_shell_tab(&raw, far) else {
                good.push(raw);
                continue;
            };
            let rescued = self.rescue(at, &raw, far);
            let kept = if rescued.is_empty() { "left out" } else { "its shells kept" };
            self.problems.push(format!("{what} {at}: {why} ({kept})"));
            good.extend(rescued.iter().filter_map(|tab| serde_json::to_value(tab).ok()));
        }
        Value::Array(good)
    }

    /// What is left of shell tab `raw`, the `at`th of its list: the tab with
    /// each part of it that reads. When its layout is what doesn't, the
    /// panes it names are put side by side (in more tabs than one when one
    /// can't hold them all). None when it names no pane that ran a program,
    /// or doesn't say which machine a far one is on.
    fn rescue(&mut self, at: usize, raw: &Value, far: bool) -> Vec<SavedShellTab> {
        let set: Option<String> = part(raw, "set");
        if far && set.is_none() {
            return Vec::new();
        }
        let cwds: BTreeMap<PaneId, PathBuf> = raw
            .get("cwds")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .filter_map(|(id, dir)| Some((PaneId::parse(id)?, dir.as_str()?.into())))
            .collect();
        let there: BTreeSet<PaneId> = part(raw, "there").unwrap_or_default();
        let layouts = match read_layout(raw) {
            Ok(layout) => vec![layout],
            Err(_) => self.side_by_side(raw, &cwds),
        };
        let tab = |layout: SavedLayout| SavedShellTab {
            index: part(raw, "index").unwrap_or(at),
            label: part(raw, "label").unwrap_or_default(),
            named: part(raw, "named"),
            set: set.clone(),
            cwds: cwds.iter().filter(|(id, _)| layout.panes.contains_key(*id)).map(|(id, d)| (id.clone(), d.clone())).collect(),
            there: there.iter().filter(|id| layout.panes.contains_key(*id)).cloned().collect(),
            layout,
            selected: false,
        };
        let mut tabs: Vec<_> = layouts.into_iter().map(tab).collect();
        if let Some(first) = tabs.first_mut() {
            first.selected = part(raw, "selected").unwrap_or_default();
        }
        tabs
    }

    /// The panes `raw`'s layout names, in reading order, in one row. One
    /// whose kind doesn't read is a shell's: its session, if it still runs, is
    /// attached to by name, whatever it runs.
    fn side_by_side(&mut self, raw: &Value, cwds: &BTreeMap<PaneId, PathBuf>) -> Vec<SavedLayout> {
        let layout = raw.get("layout").unwrap_or(&Value::Null);
        let saved = layout.get("panes").and_then(Value::as_object);
        let mut ids = Vec::new();
        leaves(layout.get("root").unwrap_or(&Value::Null), &mut ids);
        ids.extend(saved.into_iter().flat_map(Map::keys).filter_map(|id| PaneId::parse(id)));
        ids.extend(cwds.keys().cloned());
        let mut panes = Vec::new();
        for id in ids {
            let raw = saved.and_then(|panes| panes.get(id.as_str()));
            let pane = match raw.map(SavedPane::deserialize) {
                // Neither has a session.
                Some(Ok(SavedPane::Main | SavedPane::Choosing { .. })) => continue,
                Some(Ok(pane)) => pane,
                _ => {
                    let dir = raw.and_then(|raw| part(raw, "dir")).or_else(|| cwds.get(&id).cloned());
                    SavedPane::Shell { dir: dir.or_else(shelbi_core::home_dir).unwrap_or_default() }
                }
            };
            if self.held.insert(id.clone()) {
                panes.push((id, pane));
            }
        }
        let focused: Option<PaneId> = part(layout, "focused");
        panes.chunks(MAX_PANES).map(|panes| row(panes, focused.as_ref())).collect()
    }
}

/// `panes` (at least one) side by side, as wide as each other.
fn row(panes: &[(PaneId, SavedPane)], focused: Option<&PaneId>) -> SavedLayout {
    let leaf = |id: &PaneId| Node::Leaf(id.clone());
    let first = &panes[0].0;
    let root = match panes {
        [_] => leaf(first),
        _ => Node::Split {
            axis: Axis::Row,
            children: panes.iter().map(|(id, _)| Child { node: leaf(id), weight: 1.0 }).collect(),
        },
    };
    let focused = focused.filter(|id| panes.iter().any(|(pane, _)| pane == *id)).unwrap_or(first).clone();
    SavedLayout { root, panes: panes.iter().cloned().collect(), focused, zoomed: None }
}

/// `raw`'s field `key`, when it reads.
fn part<T: DeserializeOwned>(raw: &Value, key: &str) -> Option<T> {
    T::deserialize(raw.get(key)?).ok()
}

/// The panes in the layout tree `node`, in reading order: those where this
/// build looks for them. A tree of another shape names none here, but the
/// layout's list of panes still does.
fn leaves(node: &Value, out: &mut Vec<PaneId>) {
    match node {
        Value::String(id) => out.extend(PaneId::parse(id)),
        node => {
            let children = node.get("children").and_then(Value::as_array).into_iter().flatten();
            children.filter_map(|child| child.get("node")).for_each(|node| leaves(node, out));
        }
    }
}

/// Shell tab `raw`'s layout, when a tab can have it.
fn read_layout(raw: &Value) -> Result<SavedLayout, String> {
    let layout = raw.get("layout").ok_or("no layout")?;
    let layout = SavedLayout::deserialize(layout).map_err(|e| e.to_string())?;
    layout.clone().restore(TabKind::Shell).map_err(|e| e.to_string())?;
    Ok(layout)
}

/// Whether `raw` is a shell tab this build can bring back whole.
fn check_shell_tab(raw: &Value, far: bool) -> Result<(), String> {
    read_layout(raw)?;
    let tab = SavedShellTab::deserialize(raw).map_err(|e| e.to_string())?;
    if far && tab.set.is_none() {
        return Err("it doesn't say which machine it is on".into());
    }
    Ok(())
}

/// The panes of slot `raw`'s shell tabs whose layouts read.
fn held_panes(raw: &Value) -> Vec<PaneId> {
    let tabs = [SHELLS, FAR_SHELLS].into_iter().filter_map(|list| raw.get(list)?.as_array()).flatten();
    tabs.filter_map(|tab| read_layout(tab).ok()).flat_map(|layout| layout.panes.into_keys()).collect()
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use serde_json::{json, Value};
    use shelbi_app::launch::desktop_windows::SESSION_FILE_NAME;
    use shelbi_app::panes::store::bad_path;
    use shelbi_app::panes::{PaneId, SavedPane, TabKind};
    use shelbi_app::source::ProjectKey;

    use super::read;
    use crate::window_state::{Slot, WindowSession};

    /// A folder of the test's own, removed when it drops.
    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Dir {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("shelbi-windows-{tag}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join(SESSION_FILE_NAME)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn id(text: &str) -> PaneId {
        PaneId::parse(text).unwrap()
    }

    /// Shell tab `label` at `index` with one Shell pane `pane`.
    fn shell(index: usize, label: &str, pane: &str) -> Value {
        json!({
            "index": index,
            "label": label,
            "layout": { "root": pane, "panes": { pane: { "kind": "shell", "dir": "/src" } }, "focused": pane, "zoomed": null },
            "cwds": { pane: "/src/api" },
        })
    }

    /// [`shell`], on devbox.
    fn far(index: usize, label: &str, pane: &str) -> Value {
        let mut tab = shell(index, label, pane);
        tab["set"] = json!("devbox");
        tab
    }

    /// Two windows, each with a frame, project tabs, shells here and on
    /// devbox, and tabs waiting on another machine.
    fn two_windows() -> Value {
        json!({ "slots": [
            {
                "project": "web", "open": true,
                "frame": { "x": 40.0, "y": 60.0, "width": 1280.0, "height": 820.0 },
                "sidebar_width": 33, "sidebar_collapsed": true, "task_pane_width": 812.0,
                "tabs": ["web", "api"],
                "away": [{ "host": "devbox", "tabs": [{ "host": "devbox", "name": "ops" }] }],
                "shell_tabs": [shell(1, "one", "aaaaaaaa"), shell(2, "two", "bbbbbbbb")],
                "far_shell_tabs": [far(0, "far one", "cccccccc"), far(1, "far two", "dddddddd")],
            },
            {
                "project": "docs", "open": true,
                "frame": { "x": 300.0, "y": 90.0, "width": 900.0, "height": 700.0 },
                "tabs": ["docs"],
                "shell_tabs": [shell(1, "three", "eeeeeeee")],
            },
        ]})
    }

    fn write(path: &Path, value: &Value) -> Vec<u8> {
        let bytes = serde_json::to_vec_pretty(value).unwrap();
        std::fs::write(path, &bytes).unwrap();
        bytes
    }

    fn labels(slot: &Slot) -> Vec<&str> {
        slot.state.all_shell_tabs().map(|t| t.label.as_str()).collect()
    }

    /// `slots` with every shell tab taken out: what the rest of them is.
    fn but_shells(session: &WindowSession) -> WindowSession {
        let mut session = session.clone();
        for slot in &mut session.slots {
            slot.state.set_shell_tabs(Vec::new());
        }
        session
    }

    /// The file as it was before any of it broke.
    fn whole() -> WindowSession {
        serde_json::from_value(two_windows()).unwrap()
    }

    /// What is wrong with a shell tab, and what makes it so.
    type Broken = (&'static str, fn(&mut Value));

    /// The ways a shell tab doesn't read.
    fn broken() -> [Broken; 4] {
        [
            ("a pane of a later kind", |tab| {
                let pane = tab["layout"]["focused"].as_str().unwrap().to_string();
                tab["layout"]["panes"][pane] = json!({ "kind": "hologram", "dir": "/src", "depth": 3 });
            }),
            ("a layout that doesn't hold together", |tab| tab["layout"]["focused"] = json!("zzzzzzzz")),
            ("a layout of another shape", |tab| tab["layout"]["root"] = json!({ "grid": [tab["layout"]["root"].clone()] })),
            ("no layout", |tab| {
                tab.as_object_mut().unwrap().remove("layout");
            }),
        ]
    }

    #[test]
    fn one_shell_tab_that_doesnt_read_costs_nothing_else() {
        for (what, break_it) in broken() {
            for list in ["shell_tabs", "far_shell_tabs"] {
                let dir = Dir::new("one-tab");
                let mut file = two_windows();
                break_it(&mut file["slots"][0][list][1]);
                let bytes = write(&dir.file(), &file);

                let session = WindowSession::load_from(&dir.file()).unwrap();
                let why = format!("{what} in {list}");
                assert_eq!(but_shells(&session), but_shells(&whole()), "{why}: windows, frames, sizes and project tabs");
                assert_eq!(session.slots[1], whole().slots[1], "{why}: the other window");
                let kept = |tab: &&str| labels(&session.slots[0]).contains(tab);
                let others = ["one", "two", "far one", "far two"];
                let lost = if list == "shell_tabs" { "two" } else { "far two" };
                assert!(others.iter().filter(|t| **t != lost).all(kept), "{why}: {:?}", labels(&session.slots[0]));
                assert_eq!(std::fs::read(bad_path(&dir.file())).unwrap(), bytes, "{why}: the file is kept");
                assert_eq!(std::fs::read(dir.file()).unwrap(), bytes, "{why}: and stays, until the next save");
            }
        }
    }

    /// The shells of a tab that doesn't read may still run: they come back,
    /// side by side in one tab at its place, on their own machine.
    #[test]
    fn the_shells_of_a_tab_that_doesnt_read_come_back() {
        for (what, break_it) in broken() {
            let dir = Dir::new("shells");
            let mut file = two_windows();
            break_it(&mut file["slots"][0]["shell_tabs"][1]);
            break_it(&mut file["slots"][0]["far_shell_tabs"][1]);
            write(&dir.file(), &file);
            let state = WindowSession::load_from(&dir.file()).unwrap().slots.remove(0).state;
            for (tabs, label, pane, set) in [
                (&state.shell_tabs, "two", "bbbbbbbb", None),
                (&state.far_shell_tabs, "far two", "dddddddd", Some("devbox")),
            ] {
                assert_eq!(tabs.len(), 2, "{what}");
                let tab = &tabs[1];
                assert_eq!((tab.label.as_str(), tab.set.as_deref()), (label, set), "{what}");
                assert_eq!(tab.cwds[&id(pane)], PathBuf::from("/src/api"), "{what}");
                let layout = tab.layout.clone().restore(TabKind::Shell).unwrap();
                assert_eq!(layout.leaves(), [id(pane)], "{what}");
            }
        }
    }

    #[test]
    fn a_split_that_doesnt_read_comes_back_as_a_row_in_reading_order() {
        let mut file = two_windows();
        file["slots"][0]["shell_tabs"][1] = json!({
            "index": 2, "label": "two", "selected": true,
            "layout": {
                "root": { "axis": "column", "children": [
                    { "node": "hhhhhhhh", "weight": 1.0 },
                    { "node": { "axis": "row", "children": [
                        { "node": "ffffffff", "weight": -1.0 },
                        { "node": "gggggggg", "weight": 1.0 },
                    ] }, "weight": 1.0 },
                ] },
                "panes": {
                    "ffffffff": { "kind": "editor", "dir": "/src/web" },
                    "gggggggg": { "kind": "choosing", "dir": "/src" },
                    "hhhhhhhh": { "kind": "hologram", "dir": "/src/ops" },
                    // The tab before it has this one.
                    "aaaaaaaa": { "kind": "shell", "dir": "/src" },
                },
                "focused": "ffffffff",
            },
            "cwds": { "ffffffff": 7, "not a pane": "/src" },
        });
        let (session, problems) = read(&serde_json::to_vec(&file).unwrap());
        assert_eq!(problems.len(), 1, "{problems:?}");
        let tabs = &session.slots[0].state.shell_tabs;
        assert_eq!(tabs[0], whole().slots[0].state.shell_tabs[0]);
        assert_eq!((tabs[1].index, tabs[1].selected, tabs[1].cwds.len()), (2, true, 0));
        let layout = &tabs[1].layout;
        assert_eq!(layout.clone().restore(TabKind::Shell).unwrap().leaves(), [id("hhhhhhhh"), id("ffffffff")]);
        assert_eq!(layout.focused, id("ffffffff"));
        assert_eq!(layout.panes[&id("ffffffff")], SavedPane::Editor { dir: "/src/web".into() });
        assert_eq!(layout.panes[&id("hhhhhhhh")], SavedPane::Shell { dir: "/src/ops".into() });
    }

    #[test]
    fn a_tab_whose_layout_reads_keeps_it() {
        let mut file = two_windows();
        file["slots"][0]["shell_tabs"][1]["label"] = json!(["two"]);
        let (session, problems) = read(&serde_json::to_vec(&file).unwrap());
        assert_eq!(problems.len(), 1);
        let (tab, was) = (&session.slots[0].state.shell_tabs[1], &whole().slots[0].state.shell_tabs[1]);
        assert_eq!((&tab.layout, &tab.cwds, tab.label.as_str()), (&was.layout, &was.cwds, ""));
    }

    /// Opened here, it would start a shell on the wrong machine.
    #[test]
    fn a_far_tab_that_doesnt_say_where_it_ran_is_left_out() {
        for set in [Value::Null, json!(7)] {
            let mut file = two_windows();
            file["slots"][0]["far_shell_tabs"][1]["set"] = set;
            let (session, problems) = read(&serde_json::to_vec(&file).unwrap());
            assert_eq!(problems.len(), 1);
            assert_eq!(labels(&session.slots[0]), ["one", "two", "far one"]);
        }
    }

    #[test]
    fn project_tabs_fields_and_windows_are_each_read_alone() {
        let mut file = two_windows();
        let slot = &mut file["slots"][0];
        slot["tabs"] = json!(["web", 7, "api"]);
        slot["away"] = json!([
            { "host": 7, "tabs": ["here"] },
            { "host": "devbox", "tabs": [{ "host": "devbox" }, { "host": "devbox", "name": "ops" }], "selected": 7 },
        ]);
        slot["display"] = json!("the big one");
        file["slots"].as_array_mut().unwrap().insert(1, json!("window"));
        let (session, problems) = read(&serde_json::to_vec(&file).unwrap());
        assert_eq!(problems.len(), 6, "{problems:?}");
        assert_eq!(session.slots[0], whole().slots[0]);
        assert_eq!(session.slots[1], Slot::default(), "it keeps its place");
        assert_eq!(session.slots[2], whole().slots[1]);
        assert_eq!(session.slots[0].state.tabs, [ProjectKey::local("web"), ProjectKey::local("api")]);
    }

    #[test]
    fn a_file_that_doesnt_read_at_all_is_kept() {
        for torn in ["{\"slots\": [{\"project\": \"web\"", "", "[]", r#"{"slots": 7}"#] {
            let dir = Dir::new("torn");
            std::fs::write(dir.file(), torn).unwrap();
            assert_eq!(WindowSession::load_from(&dir.file()), Some(WindowSession::default()), "{torn:?}");
            assert_eq!(std::fs::read_to_string(bad_path(&dir.file())).unwrap(), torn);
        }
        let dir = Dir::new("none");
        assert_eq!(WindowSession::load_from(&dir.file()), None, "no file yet");
        assert!(!bad_path(&dir.file()).exists());
    }

    /// A good file is read as it always was, one from 0.17.0 (no machines, no
    /// shell tabs) included, and no copy is made.
    #[test]
    fn a_good_file_loads_as_before() {
        let released = json!({ "slots": [
            {
                "project": "web", "open": true,
                "frame": { "x": 40.0, "y": 60.0, "width": 1280.5, "height": 820.0 },
                "display": { "uuid": "37D8832A-2D66-02CA-B9F7-8F30A301B230", "id": 2 },
                "sidebar_width": 33, "sidebar_collapsed": true, "task_pane_width": 812.0,
                "tabs": ["web", { "host": "devbox", "name": "api" }],
            },
            { "project": null, "open": false, "frame": null, "display": null,
              "sidebar_width": 28, "sidebar_collapsed": false, "task_pane_width": 640.0 },
        ]});
        for file in [released, two_windows(), json!({ "slots": [] }), json!({})] {
            let dir = Dir::new("good");
            write(&dir.file(), &file);
            let strict: WindowSession = serde_json::from_value(file).unwrap();
            assert_eq!(WindowSession::load_from(&dir.file()), Some(strict));
            assert!(!bad_path(&dir.file()).exists());
        }
    }
}
