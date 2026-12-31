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
//!   "desktop_pages": { "issues": { "root": … }, "review:fix-login": { "root": … } },
//!   "tui": { … },
//!   "tui_pages": { … } }
//! ```
//!
//! A client has a layout per [`Page`]. The Orchestrator's is its own section
//! (`desktop`, `tui`), where the one layout a project had before pages was
//! kept, and the others are under `<client>_pages` by [`Page::key`]. So a
//! file from before pages opens with its layout on the Orchestrator, and a
//! Shelbi from before pages reads the Orchestrator's layout as the project's
//! and carries the other pages along untouched (it keeps every field it
//! doesn't know). That is why the version is still 1. A page this build
//! doesn't have is carried along the same way. An unsplit page isn't saved.
//!
//! It is its own file, not part of the desktop's window files, so a bad one
//! costs only that project's layouts: they open as one pane each, the file is
//! kept as `panes.json.bad`, and nothing else resets. A bad page costs only
//! that page. Writes are atomic (a temp file, then a rename), and a client's
//! write leaves the other client's layouts, and its own other pages',
//! exactly as it found them. A file from a newer Shelbi is left alone by both:
//! nothing of it shows, nothing is saved, and the user is told.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::layout::{Layout, LayoutError, Node, TabKind};
use super::pages::Page;
use super::{LaunchKind, PaneContent, PaneId, PaneLaunch, RunnerKey, SimPane, WorkspaceShell};
use crate::source::ProjectKey;

/// The format version this build writes and reads.
pub const VERSION: u64 = 1;

/// The layout file's name in a project's state directory.
pub const FILE_NAME: &str = "panes.json";

/// How long after a layout change the clients wait to write it.
pub const SAVE_DELAY: Duration = Duration::from_millis(500);

/// Which client's layouts in `panes.json`.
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

    /// Where its layouts of the pages other than the Orchestrator are.
    fn pages_key(self) -> &'static str {
        match self {
            Client::Desktop => "desktop_pages",
            Client::Tui => "tui_pages",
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
    /// A pane still choosing, or, with `simulator`, a simulator pane.
    ///
    /// A simulator pane is saved under this kind, not one of its own, so an
    /// older Shelbi keeps the page's layout: it can't read a kind it doesn't
    /// know, which costs it the whole page, but it reads this one and passes
    /// over the field it doesn't know. It shows a pane still choosing in its
    /// place, in the folder the simulator was split from.
    Choosing {
        dir: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        simulator: Option<SavedSimulator>,
    },
    Shell { dir: PathBuf },
    Editor { dir: PathBuf },
    Runner { dir: PathBuf, runner: RunnerKey },
    Agent { dir: PathBuf, agent: String },
    /// A kind of its own, not a Shell with a machine: a Shelbi from before
    /// it can't read its page, where it would take the shell for one of its
    /// own machine's.
    WorkspaceShell {
        dir: PathBuf,
        #[serde(flatten)]
        shell: WorkspaceShell,
    },
}

/// A simulator pane's own fields ([`SavedPane::Choosing`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedSimulator {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    pub device: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub os: String,
}

impl From<&PaneContent> for SavedPane {
    fn from(content: &PaneContent) -> Self {
        match content {
            PaneContent::Main => SavedPane::Main,
            PaneContent::Choosing { dir } => SavedPane::Choosing { dir: dir.clone(), simulator: None },
            PaneContent::Simulator(SimPane { id, machine, device, os, dir }) => SavedPane::Choosing {
                dir: dir.clone(),
                simulator: Some(SavedSimulator {
                    id: id.clone(),
                    machine: machine.clone(),
                    device: device.clone(),
                    os: os.clone(),
                }),
            },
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
                    LaunchKind::WorkspaceShell(shell) => SavedPane::WorkspaceShell {
                        dir,
                        shell: shell.clone(),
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
            SavedPane::Choosing { dir, simulator: None } => PaneContent::Choosing { dir },
            SavedPane::Choosing { dir, simulator: Some(SavedSimulator { id, machine, device, os }) } => {
                PaneContent::Simulator(SimPane { id, machine, device, os, dir })
            }
            SavedPane::Shell { dir } => session(LaunchKind::Shell, dir),
            SavedPane::Editor { dir } => session(LaunchKind::Editor, dir),
            SavedPane::Runner { dir, runner } => session(LaunchKind::Runner(runner), dir),
            SavedPane::Agent { dir, agent } => session(LaunchKind::Agent(agent), dir),
            SavedPane::WorkspaceShell { dir, shell } => session(LaunchKind::WorkspaceShell(shell), dir),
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
    /// The panes that are sessions, by id.
    pub fn sessions(&self) -> impl Iterator<Item = &PaneId> {
        let is_session = |pane: &SavedPane| !matches!(pane, SavedPane::Main | SavedPane::Choosing { .. });
        self.panes.iter().filter(move |(_, pane)| is_session(pane)).map(|(id, _)| id)
    }

    /// A shell tab's layout with only the sessions `kept` says, and its
    /// simulators. A pane still choosing runs nothing, and goes too. `None`
    /// when no session is left, or it doesn't restore.
    pub fn keeping(&self, kept: impl Fn(&PaneId) -> bool) -> Option<SavedLayout> {
        self.sessions().find(|id| kept(id))?;
        let mut layout = self.clone().restore(TabKind::Shell).ok()?;
        for (id, pane) in &self.panes {
            let stays = match pane {
                SavedPane::Choosing { simulator, .. } => simulator.is_some(),
                _ => kept(id),
            };
            if !stays {
                layout.close(id).ok()?;
            }
        }
        Some(layout.save())
    }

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
    /// Written by a newer Shelbi, which will read it again: neither a load
    /// nor a save touches it.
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

    /// `client`'s saved layouts, each an error when it doesn't read as one.
    /// A page this build doesn't have is left out.
    pub fn pages(&self, client: Client) -> BTreeMap<Page, Result<SavedLayout, String>> {
        let own = self.fields.get(client.key()).map(|raw| (Page::Orchestrator, raw));
        let others = self.fields.get(client.pages_key()).and_then(Value::as_object);
        let others = others.into_iter().flatten().filter_map(|(key, raw)| match Page::parse(key)? {
            // Its layout is the client's own section, never here.
            Page::Orchestrator => None,
            page => Some((page, raw)),
        });
        own.into_iter()
            .chain(others)
            .filter(|(_, raw)| !raw.is_null())
            .map(|(page, raw)| (page, SavedLayout::deserialize(raw).map_err(|e| e.to_string())))
            .collect()
    }

    /// Set `client`'s layout of `page`; `None` takes the page out.
    pub fn set_page(&mut self, client: Client, page: &Page, layout: Option<&SavedLayout>) {
        let value = layout.map(|l| serde_json::to_value(l).expect("a saved layout serializes"));
        if *page == Page::Orchestrator {
            match value {
                Some(value) => self.fields.insert(client.key().into(), value),
                None => self.fields.remove(client.key()),
            };
            return;
        }
        let key = client.pages_key();
        if !self.fields.get(key).is_some_and(Value::is_object) {
            if value.is_none() {
                return;
            }
            self.fields.insert(key.into(), Value::Object(Map::new()));
        }
        let Some(Value::Object(pages)) = self.fields.get_mut(key) else {
            return;
        };
        match value {
            Some(value) => pages.insert(page.key(), value),
            None => pages.remove(&page.key()),
        };
        if pages.is_empty() {
            self.fields.remove(key);
        }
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

/// A project's layouts as a client opens them.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Loaded {
    /// The layout of each page that has one saved. Any other page opens as
    /// its main pane alone ([`Layout::project`]).
    pub pages: BTreeMap<Page, Layout>,
    /// Why a saved layout wasn't used, when there was one and it was bad:
    /// for the client's log. `None` for a good file or no file.
    pub problem: Option<String>,
    /// What to tell the user: the layouts are a newer Shelbi's, so none show
    /// and none are saved.
    pub notice: Option<&'static str>,
}

/// [`Loaded::notice`] for a file from a newer Shelbi.
pub const NEWER_NOTICE: &str =
    "A newer Shelbi saved this project's split panes. Until you update, they don't show here and new splits aren't saved.";

impl Loaded {
    /// The layout `page` opens with.
    pub fn take(&mut self, page: &Page) -> Layout {
        self.pages.remove(page).unwrap_or_else(Layout::project)
    }
}

/// `client`'s layouts of the project whose layout file is `path`.
///
/// No file, or nothing in it for this client, is a project that was never
/// split. A bad file opens the same way and a bad page opens unsplit, and
/// the file is kept as `panes.json.bad`: a whole bad file is moved there (the
/// next save starts a fresh one), one with a bad page is copied there (every
/// other layout in it stays in place). A file from a newer Shelbi isn't bad:
/// it stays as it is, and the user is told ([`Loaded::notice`]).
///
/// A pane is on one page: should a hand edit have it on two, it stays on the
/// first and the other page counts as bad.
pub fn load(path: &Path, client: Client) -> Loaded {
    let nothing = |problem: Option<String>| Loaded {
        problem,
        ..Loaded::default()
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return nothing(None),
        Err(e) => return nothing(Some(format!("{}: {e}", path.display()))),
    };
    let file = match PanesFile::parse(&bytes) {
        Ok(file) => file,
        Err(problem) => {
            let newer = matches!(problem, FileProblem::Newer(_));
            if !newer {
                let _ = fs::rename(path, bad_path(path));
            }
            return Loaded {
                notice: newer.then_some(NEWER_NOTICE),
                ..nothing(Some(format!("{}: {problem}", path.display())))
            };
        }
    };
    let mut pages: BTreeMap<Page, Layout> = BTreeMap::new();
    let mut bad = Vec::new();
    for (page, saved) in file.pages(client) {
        let restored = saved.and_then(|saved| saved.restore(TabKind::Project).map_err(|e| e.to_string()));
        let twice = |layout: &Layout| {
            let on_another = |id: &PaneId| pages.values().any(|other| other.pane(id).is_some());
            layout.panes().map(|(id, _)| id).find(|id| on_another(id)).cloned()
        };
        match restored {
            Ok(layout) => match twice(&layout) {
                Some(id) => bad.push(format!("the {} layout of {page}: {id} is on another page", client.key())),
                None => {
                    pages.insert(page, layout);
                }
            },
            Err(why) => bad.push(format!("the {} layout of {page}: {why}", client.key())),
        }
    }
    if !bad.is_empty() {
        let _ = fs::copy(path, bad_path(path));
    }
    Loaded {
        pages,
        problem: (!bad.is_empty()).then(|| format!("{}: {}", path.display(), bad.join("; "))),
        notice: None,
    }
}

/// Save `client`'s layouts of `pages` of the project whose layout file is
/// `path`, in one atomic write (a pane moving between two pages is never on
/// neither), keeping every other layout in it as it is. An unsplit page is
/// taken out. A file this build can't read is started over, except one from
/// a newer Shelbi, which is left alone (an error).
pub fn save(path: &Path, client: Client, pages: &[(&Page, &Layout)]) -> shelbi_core::Result<()> {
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
    for (page, layout) in pages {
        let split = layout.len() > 1;
        file.set_page(client, page, split.then(|| layout.save()).as_ref());
    }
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
    use crate::panes::layout::LoadRefused;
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

    /// Two shell tabs' panes side by side, and what is left of a saved tab
    /// with some of its sessions gone.
    #[test]
    fn shell_tabs_join_and_keep_what_still_runs() {
        let shell = || Layout::shell_tab(PaneContent::Session(PaneLaunch { kind: LaunchKind::Shell, dir: "/src".into() }));
        let mut two = shell();
        let area = Rect::new(0, 0, 400, 120);
        let second = two.split(SplitDir::Right, "/src".into(), area, &Metrics::cells()).unwrap();
        two.load(&second, PaneLaunch { kind: LaunchKind::Shell, dir: "/src".into() }).unwrap();
        let first = two.leaves()[0].clone();
        let one = shell();
        let third = one.focused().clone();
        let joined = two.beside(one).unwrap();
        assert_eq!(joined.leaves(), [first.clone(), second.clone(), third.clone()]);
        assert_eq!(joined.focused(), &second, "the focus stays where it was");
        joined.check().unwrap();

        let saved = joined.save();
        assert_eq!(saved.sessions().count(), 3);
        let left = saved.keeping(|id| *id != second).unwrap();
        assert_eq!(left.clone().restore(TabKind::Shell).unwrap().leaves(), [first, third]);
        assert_eq!(left.keeping(|_| false), None, "no session left");
        // Sixteen is all one tab holds.
        let full = (1..16).try_fold(shell(), |tab, _| tab.beside(shell())).unwrap();
        assert!(full.beside(shell()).is_err());
    }

    impl SavedPane {
        fn kind_name(&self) -> &'static str {
            match self {
                SavedPane::Main => "main",
                SavedPane::Choosing { simulator: Some(_), .. } => "simulator",
                SavedPane::Choosing { .. } => "choosing",
                SavedPane::Shell { .. } => "shell",
                SavedPane::Editor { .. } => "editor",
                SavedPane::Runner { .. } => "runner",
                SavedPane::Agent { .. } => "agent",
                SavedPane::WorkspaceShell { .. } => "workspace_shell",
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
        save(&path, Client::Desktop, &[(&Page::Orchestrator, &layout)]).unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.problem, None);
        assert_eq!(loaded.pages[&Page::Orchestrator].save(), layout.save());
        // The TUI has none yet: one pane.
        let mut tui = load(&path, Client::Tui);
        assert_eq!(tui, Loaded::default());
        assert!(tui.take(&Page::Orchestrator).focused_content().is_main());

        // A shell tab's layout restores only as a shell tab.
        assert!(saved.restore(TabKind::Shell).is_err());
    }

    /// What a Shelbi from before simulator panes reads a pane as: its
    /// `SavedPane`, copied as it was.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum OlderPane {
        Main,
        Choosing { dir: PathBuf },
        Shell { dir: PathBuf },
    }

    #[derive(Debug, Deserialize)]
    struct OlderLayout {
        root: Node,
        panes: BTreeMap<PaneId, OlderPane>,
        focused: PaneId,
    }

    #[test]
    fn a_simulator_pane_comes_back_and_an_older_shelbi_keeps_its_page() {
        let mut layout = Layout::project();
        let area = Rect::new(0, 0, 400, 120);
        let shell = layout.split(SplitDir::Right, "/src/api".into(), area, &Metrics::cells()).unwrap();
        layout.load(&shell, PaneLaunch { kind: LaunchKind::Shell, dir: "/src/api".into() }).unwrap();
        let sim_id = layout.split(SplitDir::Down, "/src/web".into(), area, &Metrics::cells()).unwrap();
        let sim = SimPane { id: "s3".into(), machine: None, device: "iPhone 17".into(), os: "iOS 26.3".into(), dir: "/src/web".into() };
        layout.show_simulator(&sim_id, sim.clone()).unwrap();
        assert!(layout.pane(&sim_id).unwrap().is_simulator());

        let json = serde_json::to_string(&layout.save()).unwrap();
        let pane = r#"{"kind":"choosing","dir":"/src/web","simulator":{"id":"s3","device":"iPhone 17","os":"iOS 26.3"}}"#;
        assert!(json.contains(pane), "{json}");
        let back = serde_json::from_str::<SavedLayout>(&json).unwrap().restore(TabKind::Project).unwrap();
        assert_eq!(back.pane(&sim_id), Some(&PaneContent::Simulator(sim)));
        assert_eq!(back.save(), layout.save());

        // An older Shelbi reads the same page, all of it, with a pane still
        // choosing where the simulator was.
        let older: OlderLayout = serde_json::from_str(&json).unwrap();
        assert_eq!(&older.root, layout.root());
        assert_eq!(&older.focused, layout.focused());
        assert_eq!(older.panes[&sim_id], OlderPane::Choosing { dir: "/src/web".into() });
        assert_eq!(older.panes[&shell], OlderPane::Shell { dir: "/src/api".into() });
        assert_eq!(older.panes.len(), 3);

        // Only a pane choosing or showing a simulator takes one.
        let other = SimPane { id: "s4".into(), machine: Some("mac2".into()), device: "iPad".into(), os: String::new(), dir: "/".into() };
        assert_eq!(layout.show_simulator(&shell, other.clone()), Err(LoadRefused::NotChoosing));
        layout.show_simulator(&sim_id, other.clone()).unwrap();
        assert_eq!(layout.pane(&sim_id), Some(&PaneContent::Simulator(other)));
    }

    #[test]
    fn a_workspaces_shell_is_saved_with_its_machine() {
        for (machine, on) in [(None, ""), (Some("mac2"), r#","machine":"mac2""#)] {
            let shell = WorkspaceShell { workspace: "alpha".into(), machine: machine.map(String::from) };
            let launch = PaneLaunch { kind: LaunchKind::WorkspaceShell(shell), dir: "/srv/wt/alpha".into() };
            let mut layout = Layout::project();
            let id = layout
                .split(SplitDir::Right, launch.dir.clone(), Rect::new(0, 0, 400, 120), &Metrics::cells())
                .unwrap();
            layout.load(&id, launch.clone()).unwrap();
            let json = serde_json::to_string(&layout.save()).unwrap();
            let pane = format!(r#"{{"kind":"workspace_shell","dir":"/srv/wt/alpha","workspace":"alpha"{on}}}"#);
            assert!(json.contains(&pane), "{json}");
            let back = serde_json::from_str::<SavedLayout>(&json).unwrap().restore(TabKind::Project).unwrap();
            assert_eq!(back.pane(&id), Some(&PaneContent::Session(launch)));
            assert_eq!(back.pane(&id).unwrap().machine(), machine);
        }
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
        save(&path, Client::Desktop, &[(&Page::Orchestrator, &loaded_four_panes())]).unwrap();
        let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["tui"], serde_json::json!({ "future": true, "root": "aaaaaaaa" }));
        assert_eq!(value["extra"], serde_json::json!([1, 2]));
        assert_eq!(value["version"], 1);
        assert!(value["desktop"]["panes"].is_object());
    }

    /// Every pane id of `layout`, to tell two apart.
    fn ids(layout: &Layout) -> Vec<PaneId> {
        layout.leaves()
    }

    fn alpha() -> Page {
        Page::Workspace("alpha".into())
    }

    fn review() -> Page {
        Page::Review("fix-login".into())
    }

    #[test]
    fn each_page_keeps_its_own_layout_and_a_save_leaves_the_others_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let (chat, issues, ws) = (loaded_four_panes(), loaded_four_panes(), loaded_four_panes());
        save(&path, Client::Desktop, &[(&Page::Orchestrator, &chat), (&Page::Issues, &issues)]).unwrap();
        save(&path, Client::Desktop, &[(&alpha(), &ws)]).unwrap();
        save(&path, Client::Tui, &[(&Page::Issues, &loaded_four_panes())]).unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.problem, None);
        assert_eq!(loaded.pages.keys().cloned().collect::<Vec<_>>(), [Page::Orchestrator, Page::Issues, alpha()]);
        assert_eq!(ids(&loaded.pages[&Page::Orchestrator]), ids(&chat));
        assert_eq!(ids(&loaded.pages[&Page::Issues]), ids(&issues));
        assert_eq!(ids(&loaded.pages[&alpha()]), ids(&ws));

        // A page with no splits left goes from the file, and only it.
        save(&path, Client::Desktop, &[(&Page::Issues, &Layout::project())]).unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!(loaded.pages.keys().cloned().collect::<Vec<_>>(), [Page::Orchestrator, alpha()]);
        assert_eq!(load(&path, Client::Tui).pages.len(), 1, "the TUI's pages are its own");
    }

    #[test]
    fn a_file_from_before_pages_opens_on_the_orchestrator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        // As a Shelbi from before pages wrote it.
        let old = loaded_four_panes();
        let json = serde_json::json!({ "version": 1, "desktop": old.save(), "tui": null });
        fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
        let loaded = load(&path, Client::Desktop);
        assert_eq!((loaded.problem, loaded.pages.len()), (None, 1));
        assert_eq!(loaded.pages[&Page::Orchestrator].save(), old.save());
        assert_eq!(load(&path, Client::Tui), Loaded::default());
    }

    /// What a Shelbi from before pages does with this one's file: it reads
    /// version 1 and its own section as the project's one layout, and saves
    /// by replacing that section in the map it parsed.
    #[test]
    fn a_shelbi_from_before_pages_keeps_every_page_it_cant_show() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let (chat, issues, ws) = (loaded_four_panes(), loaded_four_panes(), loaded_four_panes());
        save(&path, Client::Desktop, &[(&Page::Orchestrator, &chat), (&Page::Issues, &issues), (&review(), &ws)]).unwrap();

        let mut fields: Map<String, Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(fields["version"], 1);
        let read = SavedLayout::deserialize(&fields["desktop"]).unwrap().restore(TabKind::Project).unwrap();
        assert_eq!(read.save(), chat.save(), "the Orchestrator's layout, whole");
        let changed = loaded_four_panes();
        fields.insert("desktop".into(), serde_json::to_value(changed.save()).unwrap());
        fs::write(&path, serde_json::to_vec_pretty(&fields).unwrap()).unwrap();

        let back = load(&path, Client::Desktop);
        assert_eq!(back.problem, None);
        assert_eq!(back.pages[&Page::Orchestrator].save(), changed.save());
        assert_eq!(ids(&back.pages[&Page::Issues]), ids(&issues));
        assert_eq!(ids(&back.pages[&review()]), ids(&ws));
    }

    #[test]
    fn a_page_from_a_later_shelbi_is_carried_along() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, r#"{"version":1,"desktop_pages":{"timeline":{"future":true}}}"#).unwrap();
        assert_eq!(load(&path, Client::Desktop), Loaded::default());
        save(&path, Client::Desktop, &[(&Page::Issues, &loaded_four_panes())]).unwrap();
        save(&path, Client::Desktop, &[(&Page::Issues, &Layout::project())]).unwrap();
        let value: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(value["desktop_pages"], serde_json::json!({ "timeline": { "future": true } }));
    }

    #[test]
    fn a_corrupt_layout_file_falls_back_to_one_pane() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let neighbour = dir.path().join("desktop-view.json");
        fs::write(&neighbour, b"{\"keep\":1}").unwrap();
        let chat = Page::Orchestrator;

        // Not JSON at all.
        fs::write(&path, b"{\"version\":1, \"desktop\": {").unwrap();
        let loaded = load(&path, Client::Desktop);
        assert!(loaded.pages.is_empty());
        assert!(loaded.problem.is_some());
        assert_eq!(loaded.notice, None);
        assert!(!path.exists(), "the bad file is moved aside");
        assert_eq!(fs::read(bad_path(&path)).unwrap(), b"{\"version\":1, \"desktop\": {");
        assert_eq!(fs::read(&neighbour).unwrap(), b"{\"keep\":1}", "nothing else resets");
        // The next save starts a fresh file.
        save(&path, Client::Desktop, &[(&chat, &loaded_four_panes())]).unwrap();
        assert_eq!(load(&path, Client::Desktop).problem, None);

        // One bad page: that page falls back, the file is copied aside, and
        // every other layout in it still restores.
        let good = loaded_four_panes();
        save(&path, Client::Tui, &[(&chat, &good)]).unwrap();
        save(&path, Client::Desktop, &[(&Page::Issues, &good)]).unwrap();
        let mut file = PanesFile::parse(&fs::read(&path).unwrap()).unwrap();
        let mut broken = loaded_four_panes().save();
        broken.focused = PaneId::parse("zzzzzzzz").unwrap();
        file.set_page(Client::Desktop, &chat, Some(&broken));
        file.set_page(Client::Desktop, &alpha(), Some(&broken));
        fs::write(&path, file.to_bytes()).unwrap();
        let desktop = load(&path, Client::Desktop);
        assert_eq!(desktop.pages.keys().collect::<Vec<_>>(), [&Page::Issues]);
        let problem = desktop.problem.unwrap();
        assert!(problem.contains("the Orchestrator") && problem.contains("workspace alpha"), "{problem}");
        assert_eq!(fs::read(bad_path(&path)).unwrap(), file.to_bytes());
        assert_eq!(load(&path, Client::Tui).pages[&chat].save(), good.save());

        // One pane on two pages: it shows on the first only.
        file.set_page(Client::Desktop, &chat, Some(&good.save()));
        file.set_page(Client::Desktop, &alpha(), None);
        fs::write(&path, file.to_bytes()).unwrap();
        let desktop = load(&path, Client::Desktop);
        assert_eq!(desktop.pages.keys().collect::<Vec<_>>(), [&chat]);
        assert!(desktop.problem.unwrap().contains("Issues"));
    }

    /// Opening a project reads its layouts before anything is saved, so a
    /// newer Shelbi's file has to survive both, in that order.
    #[test]
    fn a_file_from_a_newer_shelbi_is_left_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let newer = br#"{"version":9,"desktop":{}}"#;
        fs::write(&path, newer).unwrap();
        for client in [Client::Desktop, Client::Tui] {
            let loaded = load(&path, client);
            assert!(loaded.pages.is_empty());
            assert!(loaded.problem.unwrap().contains("version 9"));
            assert_eq!(loaded.notice, Some(NEWER_NOTICE));
            assert!(save(&path, client, &[(&Page::Orchestrator, &loaded_four_panes())]).is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), newer);
        let files: Vec<_> = fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(files, [FILE_NAME], "and nothing is put beside it");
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
