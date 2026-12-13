//! Saved layouts and the per-project `panes.json` (`Plans/split-panes.md`
//! 2.4).
//!
//! One file per project, in the project's client-side state directory
//! ([`ProjectKey::state_dir`]): `~/.shelbi/projects/<p>/panes.json` for a
//! local project, `~/.shelbi/remote/<host>/<p>/panes.json` for a remote one.
//! Each client keeps its own section, since the desktop and the TUI have
//! different sizes and would fight over every pane's PTY size:
//!
//! ```json
//! { "version": 1,
//!   "desktop": { "root": …, "panes": { "k3v7q2xa": { "kind": "shell", "dir": "/Users/j/src/api" } },
//!                "focused": "k3v7q2xa", "zoomed": null },
//!   "tui": { … } }
//! ```
//!
//! It is its own file, not part of the desktop's window files, so a bad one
//! costs only that project's layout: it opens as one pane, the file is kept
//! as `panes.json.bad`, and nothing else resets. Writes are atomic (a temp
//! file, then a rename), and a client's write leaves the other client's
//! section exactly as it found it.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::layout::{Layout, LayoutError, Node, TabKind};
use super::{LaunchKind, PaneContent, PaneId, PaneLaunch, RunnerKey};
use crate::source::ProjectKey;

/// The format version this build writes and reads.
pub const VERSION: u64 = 1;

/// The layout file's name in a project's state directory.
pub const FILE_NAME: &str = "panes.json";

/// How long after a layout change the clients wait to write it.
pub const SAVE_DELAY: Duration = Duration::from_millis(500);

/// Which client's section of `panes.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Client {
    Desktop,
    Tui,
}

impl Client {
    fn key(self) -> &'static str {
        match self {
            Client::Desktop => "desktop",
            Client::Tui => "tui",
        }
    }
}

/// A layout as it is saved: the tree, what each pane launched, focus and
/// zoom. Focus history isn't kept; it restarts at the focused pane. A
/// desktop shell tab's layout is saved in the window file in this same
/// shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedLayout {
    pub root: Node,
    pub panes: BTreeMap<PaneId, SavedPane>,
    pub focused: PaneId,
    #[serde(default)]
    pub zoomed: Option<PaneId>,
}

/// One pane as it is saved. A pane still choosing is saved as one, and
/// shows its load menu again when restored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SavedPane {
    Main,
    Choosing { dir: PathBuf },
    Shell { dir: PathBuf },
    Editor { dir: PathBuf },
    Runner { dir: PathBuf, runner: RunnerKey },
    Agent { dir: PathBuf, agent: String },
}

impl From<&PaneContent> for SavedPane {
    fn from(content: &PaneContent) -> Self {
        match content {
            PaneContent::Main => SavedPane::Main,
            PaneContent::Choosing { dir } => SavedPane::Choosing { dir: dir.clone() },
            PaneContent::Session(PaneLaunch { kind, dir }) => {
                let dir = dir.clone();
                match kind {
                    LaunchKind::Shell => SavedPane::Shell { dir },
                    LaunchKind::Editor => SavedPane::Editor { dir },
                    LaunchKind::Runner(runner) => SavedPane::Runner {
                        dir,
                        runner: runner.clone(),
                    },
                    LaunchKind::Agent(agent) => SavedPane::Agent {
                        dir,
                        agent: agent.clone(),
                    },
                }
            }
        }
    }
}

impl From<SavedPane> for PaneContent {
    fn from(saved: SavedPane) -> Self {
        let session = |kind, dir| PaneContent::Session(PaneLaunch { kind, dir });
        match saved {
            SavedPane::Main => PaneContent::Main,
            SavedPane::Choosing { dir } => PaneContent::Choosing { dir },
            SavedPane::Shell { dir } => session(LaunchKind::Shell, dir),
            SavedPane::Editor { dir } => session(LaunchKind::Editor, dir),
            SavedPane::Runner { dir, runner } => session(LaunchKind::Runner(runner), dir),
            SavedPane::Agent { dir, agent } => session(LaunchKind::Agent(agent), dir),
        }
    }
}

impl Layout {
    /// The layout as it is saved.
    pub fn save(&self) -> SavedLayout {
        SavedLayout {
            root: self.root().clone(),
            panes: self
                .panes()
                .map(|(id, content)| (id.clone(), SavedPane::from(content)))
                .collect(),
            focused: self.focused().clone(),
            zoomed: self.zoomed().cloned(),
        }
    }
}

impl SavedLayout {
    /// The layout back, for a tab of kind `tab`, when it holds every
    /// invariant ([`Layout::check`]): a saved layout from a hand edit or a
    /// bug is refused, never half-restored.
    pub fn restore(self, tab: TabKind) -> Result<Layout, LayoutError> {
        let panes = self
            .panes
            .into_iter()
            .map(|(id, pane)| (id, PaneContent::from(pane)))
            .collect();
        Layout::from_parts(tab, self.root, panes, self.focused, self.zoomed)
    }
}

/// Why a `panes.json` couldn't be read as a whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileProblem {
    /// Not JSON, not an object, or no version: set aside and started over.
    Corrupt(String),
    /// Written by a newer Shelbi. Set aside on load (this build can't read
    /// it), and never overwritten by a save.
    Newer(u64),
}

impl std::fmt::Display for FileProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FileProblem::Corrupt(why) => write!(f, "unreadable: {why}"),
            FileProblem::Newer(v) => write!(f, "version {v} is newer than this build reads ({VERSION})"),
        }
    }
}

/// The whole `panes.json`: its version and every section as raw JSON, so
/// a client's save keeps the other client's section byte for byte, even
/// one this build couldn't read.
#[derive(Debug, Clone, PartialEq)]
pub struct PanesFile {
    fields: Map<String, Value>,
}

impl Default for PanesFile {
    fn default() -> Self {
        let mut fields = Map::new();
        fields.insert("version".into(), Value::from(VERSION));
        Self { fields }
    }
}

impl PanesFile {
    pub fn parse(bytes: &[u8]) -> Result<Self, FileProblem> {
        let value: Value =
            serde_json::from_slice(bytes).map_err(|e| FileProblem::Corrupt(e.to_string()))?;
        let Value::Object(fields) = value else {
            return Err(FileProblem::Corrupt("not a JSON object".into()));
        };
        match fields.get("version").and_then(Value::as_u64) {
            Some(v) if v > VERSION => Err(FileProblem::Newer(v)),
            Some(v) if v >= 1 => Ok(Self { fields }),
            _ => Err(FileProblem::Corrupt("no version".into())),
        }
    }

    /// `client`'s saved layout: `None` when it has none, an error when its
    /// section doesn't read as one.
    pub fn section(&self, client: Client) -> Option<Result<SavedLayout, String>> {
        let raw = self.fields.get(client.key())?;
        if raw.is_null() {
            return None;
        }
        Some(SavedLayout::deserialize(raw).map_err(|e| e.to_string()))
    }

    pub fn set_section(&mut self, client: Client, layout: &SavedLayout) {
        let value = serde_json::to_value(layout).expect("a saved layout serializes");
        self.fields.insert(client.key().into(), value);
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut bytes =
            serde_json::to_vec_pretty(&self.fields).expect("a JSON map serializes");
        bytes.push(b'\n');
        bytes
    }
}

/// The layout file for project `key`, in its client-side state directory.
pub fn path_for(key: &ProjectKey) -> shelbi_core::Result<PathBuf> {
    Ok(key.state_dir()?.join(FILE_NAME))
}

/// Where a bad layout file is kept: `panes.json.bad` beside it.
pub fn bad_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bad");
    path.with_file_name(name)
}

/// A project's layout as a client opens it.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub layout: Layout,
    /// Why the saved layout wasn't used, when there was one and it was bad:
    /// for the client's log. `None` for a good file or no file.
    pub problem: Option<String>,
}

/// `client`'s layout of the project whose layout file is `path`.
///
/// No file, or no section for this client, is a project that was never
/// split: its main pane alone. A bad file or section opens the same way,
/// and is kept as `panes.json.bad`: a whole bad file is moved there (the
/// next save starts a fresh one), a bad section is copied there (the other
/// client's section stays in place).
pub fn load(path: &Path, client: Client) -> Loaded {
    let fresh = |problem: Option<String>| Loaded {
        layout: Layout::project(),
        problem,
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return fresh(None),
        Err(e) => return fresh(Some(format!("{}: {e}", path.display()))),
    };
    let file = match PanesFile::parse(&bytes) {
        Ok(file) => file,
        Err(problem) => {
            let _ = fs::rename(path, bad_path(path));
            return fresh(Some(format!("{}: {problem}", path.display())));
        }
    };
    let restored = match file.section(client) {
        None => return fresh(None),
        Some(section) => section.and_then(|saved| {
            saved
                .restore(TabKind::Project)
                .map_err(|e| e.to_string())
        }),
    };
    match restored {
        Ok(layout) => Loaded {
            layout,
            problem: None,
        },
        Err(why) => {
            let _ = fs::copy(path, bad_path(path));
            fresh(Some(format!(
                "{}: the {} layout: {why}",
                path.display(),
                client.key()
            )))
        }
    }
}

/// Save `client`'s `layout` of the project whose layout file is `path`,
/// atomically, keeping the other client's section as it is. A file this
/// build can't read is started over, except one from a newer Shelbi, which
/// is left alone (an error).
pub fn save(path: &Path, client: Client, layout: &Layout) -> shelbi_core::Result<()> {
    let mut file = match fs::read(path) {
        Ok(bytes) => match PanesFile::parse(&bytes) {
            Ok(file) => file,
            Err(FileProblem::Newer(v)) => {
                return Err(shelbi_core::Error::Other(format!(
                    "{}: {}",
                    path.display(),
                    FileProblem::Newer(v)
                )));
            }
            Err(FileProblem::Corrupt(_)) => PanesFile::default(),
        },
        Err(_) => PanesFile::default(),
    };
    file.set_section(client, &layout.save());
    shelbi_state::atomic_write(path, &file.to_bytes())
}

/// When to write a changed layout: [`SAVE_DELAY`] after the last change,
/// so a burst of resizes is one write. Each client holds one per project
/// and also writes once on quit ([`Self::flush`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SaveDebounce {
    due: Option<Instant>,
}

impl SaveDebounce {
    /// The layout changed at `now`: push the write back.
    pub fn changed(&mut self, now: Instant) {
        self.due = Some(now + SAVE_DELAY);
    }

    /// When the pending write is due, if one is pending.
    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    /// Whether to write now: true once when the delay has passed.
    pub fn take_due(&mut self, now: Instant) -> bool {
        match self.due {
            Some(due) if now >= due => {
                self.due = None;
                true
            }
            _ => false,
        }
    }

    /// Whether a write is pending at all (on quit: write it now).
    pub fn flush(&mut self) -> bool {
        self.due.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panes::layout::tests::four_panes;
    use crate::panes::layout::SplitDir;
    use crate::panes::{Metrics, Rect};
    use shelbi_core::RunnerKind;

    fn loaded_four_panes() -> Layout {
        let mut layout = four_panes();
        let leaves = layout.leaves();
        let kinds = [
            LaunchKind::Shell,
            LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Codex)),
            LaunchKind::Agent("developer".into()),
        ];
        for (id, kind) in leaves[1..].iter().zip(kinds) {
            layout
                .load(id, PaneLaunch { kind, dir: "/src/api".into() })
                .unwrap();
        }
        // One more, left choosing, and one generic runner.
        let id = layout
            .split(SplitDir::Right, "/src/web".into(), Rect::new(0, 0, 400, 120), &Metrics::cells())
            .unwrap();
        let editor = layout
            .split(SplitDir::Down, "/src/web".into(), Rect::new(0, 0, 400, 120), &Metrics::cells())
            .unwrap();
        layout
            .load(&editor, PaneLaunch { kind: LaunchKind::Editor, dir: "/src/web".into() })
            .unwrap();
        assert!(matches!(layout.pane(&id), Some(PaneContent::Choosing { .. })));
        layout.focus_pane(&leaves[2]);
        layout.zoom();
        layout
    }

    impl SavedPane {
        fn kind_name(&self) -> &'static str {
            match self {
                SavedPane::Main => "main",
                SavedPane::Choosing { .. } => "choosing",
                SavedPane::Shell { .. } => "shell",
                SavedPane::Editor { .. } => "editor",
                SavedPane::Runner { .. } => "runner",
                SavedPane::Agent { .. } => "agent",
            }
        }
    }

    #[test]
    fn saved_layouts_round_trip() {
        let layout = loaded_four_panes();
        let json = serde_json::to_string_pretty(&layout.save()).unwrap();
        let saved: SavedLayout = serde_json::from_str(&json).unwrap();
        let back = saved.clone().restore(TabKind::Project).unwrap();
        assert_eq!(back.save(), layout.save());
        assert_eq!(back.root(), layout.root());
        assert_eq!(back.focused(), layout.focused());
        assert_eq!(back.zoomed(), layout.zoomed());
        assert_eq!(back.recent()[0], *layout.focused(), "history restarts at focus");

        // The shape the plan documents.
        let value: Value = serde_json::from_str(&json).unwrap();
        let find = |kind: &str| {
            let (id, _) = layout
                .panes()
                .find(|(_, c)| SavedPane::from(*c).kind_name() == kind)
                .unwrap();
            value["panes"][id.as_str()].clone()
        };
        assert_eq!(find("shell"), serde_json::json!({ "kind": "shell", "dir": "/src/api" }));
        assert_eq!(find("runner")["runner"], serde_json::json!({ "cli": "codex" }));
        assert_eq!(find("agent")["agent"], "developer");
        assert_eq!(find("choosing")["dir"], "/src/web");
        assert_eq!(find("main"), serde_json::json!({ "kind": "main" }));
        assert_eq!(value["root"]["axis"], "row");

        // Through the file, per client.
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        save(&path, Client::Desktop, &layout).unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.problem, None);
        assert_eq!(loaded.layout.save(), layout.save());
        // The TUI has no section yet: one pane.
        let tui = load(&path, Client::Tui);
        assert_eq!(tui.problem, None);
        assert_eq!(tui.layout.len(), 1);
        assert!(tui.layout.focused_content().is_main());

        // A shell tab's layout restores only as a shell tab.
        assert!(saved.restore(TabKind::Shell).is_err());
    }

    #[test]
    fn a_save_keeps_the_other_clients_section() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        // A section from some other build, with a field this one doesn't
        // know: kept byte for byte.
        fs::write(
            &path,
            r#"{"version":1,"tui":{"future":true,"root":"aaaaaaaa"},"extra":[1,2]}"#,
        )
        .unwrap();
        save(&path, Client::Desktop, &loaded_four_panes()).unwrap();
        let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["tui"], serde_json::json!({ "future": true, "root": "aaaaaaaa" }));
        assert_eq!(value["extra"], serde_json::json!([1, 2]));
        assert_eq!(value["version"], 1);
        assert!(value["desktop"]["panes"].is_object());
    }

    #[test]
    fn a_corrupt_layout_file_falls_back_to_one_pane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let neighbour = dir.path().join("desktop-view.json");
        fs::write(&neighbour, b"{\"keep\":1}").unwrap();

        // Not JSON at all.
        fs::write(&path, b"{\"version\":1, \"desktop\": {").unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.layout.len(), 1);
        assert!(loaded.layout.focused_content().is_main());
        assert!(loaded.problem.is_some());
        assert!(!path.exists(), "the bad file is moved aside");
        assert_eq!(fs::read(bad_path(&path)).unwrap(), b"{\"version\":1, \"desktop\": {");
        assert_eq!(fs::read(&neighbour).unwrap(), b"{\"keep\":1}", "nothing else resets");
        // The next save starts a fresh file.
        save(&path, Client::Desktop, &Layout::project()).unwrap();
        assert_eq!(load(&path, Client::Desktop).problem, None);

        // A future version: set aside on load, and never overwritten.
        fs::write(&path, br#"{"version":9,"desktop":{}}"#).unwrap();
        assert!(save(&path, Client::Desktop, &Layout::project()).is_err());
        assert_eq!(fs::read(&path).unwrap(), br#"{"version":9,"desktop":{}}"#);
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.layout.len(), 1);
        assert!(loaded.problem.unwrap().contains("version 9"));
        assert_eq!(fs::read(bad_path(&path)).unwrap(), br#"{"version":9,"desktop":{}}"#);

        // One bad section: that client falls back, the file is copied
        // aside, and the other client's layout still restores.
        let good = loaded_four_panes();
        save(&path, Client::Tui, &good).unwrap();
        let mut file = PanesFile::parse(&fs::read(&path).unwrap()).unwrap();
        let mut broken = good.save();
        broken.focused = PaneId::parse("zzzzzzzz").unwrap();
        file.set_section(Client::Desktop, &broken);
        fs::write(&path, file.to_bytes()).unwrap();
        let desktop = load(&path, Client::Desktop);
        assert_eq!(desktop.layout.len(), 1);
        assert!(desktop.problem.unwrap().contains("desktop"));
        assert_eq!(fs::read(bad_path(&path)).unwrap(), file.to_bytes());
        assert_eq!(load(&path, Client::Tui).layout.save(), good.save());
    }

    #[test]
    fn a_layout_save_waits_for_the_changes_to_stop() {
        let start = Instant::now();
        let mut debounce = SaveDebounce::default();
        assert!(!debounce.take_due(start));
        debounce.changed(start);
        debounce.changed(start + Duration::from_millis(300));
        assert!(!debounce.take_due(start + Duration::from_millis(700)));
        assert_eq!(debounce.deadline(), Some(start + Duration::from_millis(800)));
        assert!(debounce.take_due(start + Duration::from_millis(800)));
        assert!(!debounce.take_due(start + Duration::from_millis(900)), "once");
        debounce.changed(start);
        assert!(debounce.flush());
        assert!(!debounce.flush());
    }
}
