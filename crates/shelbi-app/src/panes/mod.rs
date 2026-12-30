//! Split panes: a page's layout tree, shared by the desktop app and the TUI.
//!
//! A page is a tree of panes, as in tmux, iTerm or Zellij. **Split Right**
//! puts a new pane beside the focused one and **Split Down** puts it below. A
//! project tab has a layout for each item of its sidebar ([`Page`]): the
//! chat, the board, each workspace, each review. The item's own view is one
//! special pane in its tree, the **main pane**; every other pane runs its own
//! daemon session. A desktop shell tab has one layout and no main pane.
//!
//! This module is the toolkit-free model the two clients render
//! (`Plans/split-panes.md`, section 2):
//!
//! - [`layout`]: the tree ([`Node`], [`Layout`]), its operations (split,
//!   close, focus, resize, swap, zoom, equalize, drag, land, load) and the
//!   invariants [`Layout::check`] asserts after each one.
//! - [`solve`]: where each pane and divider goes in an area, in points (the
//!   desktop) or in whole cells (the TUI), with minimum sizes and the
//!   squeezed fallback for a window too small for its layout.
//! - [`landing`]: where a pane dragged by its header would go
//!   ([`Layout::landing`]), which [`Layout::land`] does.
//! - [`pages`]: the page a layout belongs to ([`Page`]), when a page is gone,
//!   and what becomes of its panes then.
//! - [`store`]: [`SavedLayout`] and the per-project `panes.json` that keeps
//!   each client's layout of each page.
//! - [`launch`]: what a session pane runs ([`launch::resolve`]): the load
//!   menu's Shell, Editor, Runner or Agent turned into a command, directory
//!   and environment, with the installed checks the menu dims rows by.
//! - [`menu`]: the load menu a split opens the palette on ([`menu::load_menu`]):
//!   Shell, Editor, Runner ›, Agent › and Simulator ›.
//! - [`sim_menu`]: Simulator ›, this machine's simulators and devices
//!   ([`sim_menu::SimMenuFacts`]). A pane opened from it shows a simulator
//!   ([`PaneContent::Simulator`]), drawn by [`crate::sim_pane`].
//! - [`exit`]: what a pane does when its program ends ([`ExitRule`]): close,
//!   or keep its ended card.
//! - [`command`]: [`PaneCommand`], the registry's pane commands (Split Right,
//!   Close Pane, Focus Pane Left ...) with their ids, titles and gating.
//! - [`program`]: what a shell pane and its tab call the program in front of
//!   the shell, and the icon they give it.
//! - [`focus_keys`]: where Ctrl+H, J, K and L send the keyboard
//!   ([`focus_keys::step`]): a neighbor pane, the sidebar, nowhere, or on to
//!   the program.
//!
//! Nothing here spawns a session or draws. A pane's session is
//! [`crate::session::PaneConnector`]'s (`<project>/pane/<id>`, spawned by
//! the client); the two clients' pane hosts are later subtasks that build on
//! both.

pub mod command;
pub mod exit;
pub mod facts;
pub mod focus_keys;
pub mod landing;
pub mod launch;
pub mod layout;
pub mod remote;
pub mod menu;
pub mod sim_menu;
pub mod sim_pills;
pub mod pages;
pub mod program;
pub mod solve;
pub mod store;

use std::fmt;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use shelbi_core::RunnerKind;

pub use command::PaneCommand;
pub use exit::{closes_when_found_ended, ExitRule, QUICK_EXIT};
pub use landing::Landing;
pub use layout::{
    Arranged, Axis, Child, CloseRefused, Closed, Direction, Layout, LayoutError, LoadRefused, MoveRefused, Node,
    Place, SplitDir, SplitRefused, Step, TabKind,
};
pub use pages::Page;
pub use solve::{Divider, DividerPath, Metrics, Rect, Size, Solved, Unit, GAP_PT};
pub use store::{Client, Loaded, PanesFile, SaveDebounce, SavedLayout, SavedPane};

/// The most panes one page (or shell tab) holds (open question 10). Before this, the minimum
/// sizes refuse splits on most screens anyway; the cap protects the TUI's
/// pump loop and the number of session connections.
pub const MAX_PANES: usize = 16;

/// A pane's id: 8 characters of lowercase base32 (`a`-`z`, `2`-`7`), random
/// per split. It names the pane's session (`<project>/pane/<id>`), so it is
/// never reused while a session under that name is live ([`PaneId::roll`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PaneId(String);

/// The base32 alphabet (RFC 4648, lowercase) a [`PaneId`] is spelled in.
const ID_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
/// How many characters a [`PaneId`] has.
const ID_LEN: usize = 8;

impl PaneId {
    /// `text` as a pane id, when it is one: exactly 8 characters of the
    /// lowercase base32 alphabet. Anything else (a path separator, a dot) is
    /// refused, since the id goes into session names and file paths.
    pub fn parse(text: &str) -> Option<Self> {
        let valid = text.len() == ID_LEN && text.bytes().all(|b| ID_ALPHABET.contains(&b));
        valid.then(|| Self(text.to_string()))
    }

    /// The id spelled by the low 40 bits of `bits`.
    fn from_bits(bits: u64) -> Self {
        let id = (0..ID_LEN)
            .map(|i| ID_ALPHABET[((bits >> (5 * i)) & 31) as usize] as char)
            .collect();
        Self(id)
    }

    /// A fresh random id that `taken` doesn't claim.
    pub fn fresh(taken: &dyn Fn(&PaneId) -> bool) -> Self {
        Self::roll(&mut random_bits, taken)
    }

    /// An id from `source` that `taken` doesn't claim: a collision re-rolls.
    /// Each re-roll also adds its attempt number, so even a source that keeps
    /// repeating itself reaches a free id, as long as finitely many are taken.
    pub fn roll(source: &mut dyn FnMut() -> u64, taken: &dyn Fn(&PaneId) -> bool) -> Self {
        let mut attempt = 0u64;
        loop {
            let id = Self::from_bits(source().wrapping_add(attempt));
            if !taken(&id) {
                return id;
            }
            attempt += 1;
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PaneId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for PaneId {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::parse(&text).ok_or_else(|| format!("{text:?} isn't a pane id"))
    }
}

impl From<PaneId> for String {
    fn from(id: PaneId) -> Self {
        id.0
    }
}

/// 64 random bits from the standard library's per-process hash keys, mixed
/// with a counter and the clock, so no random-number crate is needed.
fn random_bits() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);

    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u64(SEQ.fetch_add(1, Ordering::Relaxed));
    hasher.write_u32(std::process::id());
    if let Ok(now) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
        hasher.write_u128(now.as_nanos());
    }
    hasher.finish()
}

/// What a pane shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneContent {
    /// The page's own view: the orchestrator chat, the board, a workspace, a
    /// review or the docs. A project's page has exactly one; a shell tab has
    /// none. It can't be closed.
    Main,
    /// Just split: the load menu hasn't been answered yet. `dir` is where
    /// what gets picked will start.
    Choosing { dir: PathBuf },
    /// A pane running its own session.
    Session(PaneLaunch),
    /// A pane showing one of this machine's simulators, live. It has no
    /// session: the simulator's own host (`shelbi-sim`) runs it, and closing
    /// the pane leaves it running.
    Simulator(SimPane),
}

impl PaneContent {
    /// Whether this is a pane with a session (not the main pane, not one
    /// still choosing).
    pub fn is_session(&self) -> bool {
        matches!(self, PaneContent::Session(_))
    }

    pub fn is_main(&self) -> bool {
        matches!(self, PaneContent::Main)
    }

    pub fn is_simulator(&self) -> bool {
        matches!(self, PaneContent::Simulator(_))
    }

    /// The project's machine its session runs on, when that isn't the one its
    /// tab is on ([`LaunchKind::machine`]).
    pub fn machine(&self) -> Option<&str> {
        match self {
            PaneContent::Session(launch) => launch.kind.machine(),
            PaneContent::Main | PaneContent::Choosing { .. } | PaneContent::Simulator(_) => None,
        }
    }

    /// The directory the pane starts (or started) in; `None` for the main
    /// pane, whose directory is whatever it shows.
    pub fn dir(&self) -> Option<&PathBuf> {
        match self {
            PaneContent::Main => None,
            PaneContent::Choosing { dir } => Some(dir),
            PaneContent::Session(launch) => Some(&launch.dir),
            PaneContent::Simulator(sim) => Some(&sim.dir),
        }
    }
}

/// What a simulator pane shows: one of the simulators Shelbi runs, by its id
/// in the store of the machine it runs on (`s3`), and the device it runs, to
/// offer starting another like it once that one has ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SimPane {
    /// The simulator's id in the store: `s3`.
    pub id: String,
    /// The project's machine it runs on, by its name in the project, when
    /// that isn't the project's hub (`sim-relay`): its picture comes through
    /// that machine's relay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
    /// The device's name: `iPhone 17`.
    pub device: String,
    /// Its system: `iOS 26.3`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub os: String,
    /// Where the pane was split from. Nothing runs there: it is kept so an
    /// older Shelbi, which reads the pane as one still choosing, offers its
    /// load menu in that folder ([`store::SavedPane::Choosing`]).
    pub dir: PathBuf,
}

impl SimPane {
    /// Which platform's device it shows, which its buttons and menus go by.
    pub fn platform(&self) -> shelbi_state::simulators::SimPlatform {
        shelbi_state::simulators::SimPlatform::of(&self.os)
    }

    /// What its pill and menus go by: `s3`, or `mac2:s3` on another machine
    /// ([`crate::sim_remote::key`]).
    pub fn key(&self) -> String {
        crate::sim_remote::key(self.machine.as_deref(), &self.id)
    }

    /// What `shelbi sim start` takes to start another like it: `iPhone 17
    /// (iOS 26.3)`.
    pub fn start_again(&self) -> String {
        if self.os.is_empty() {
            self.device.clone()
        } else {
            format!("{} ({})", self.device, self.os)
        }
    }
}

/// What a session pane launched, and where: enough to relaunch it and to
/// name it on an ended card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneLaunch {
    pub kind: LaunchKind,
    pub dir: PathBuf,
}

/// The load menu's choices (`Plans/split-panes.md` section 4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchKind {
    /// The user's login shell.
    Shell,
    /// The resolved editor (`editor:`, then `$EDITOR`, then vim).
    Editor,
    /// A coding CLI, run interactively with none of Shelbi's task flags.
    Runner(RunnerKey),
    /// One of the project's Shelbi agents, by name, with its instructions.
    Agent(String),
    /// The login shell a workspace's Shell button opens in its worktree. Not
    /// a load menu choice.
    WorkspaceShell(WorkspaceShell),
}

impl LaunchKind {
    /// Whether it is the user's login shell, however it was opened.
    pub fn is_shell(&self) -> bool {
        matches!(self, LaunchKind::Shell | LaunchKind::WorkspaceShell(_))
    }

    /// The project's machine it runs on, by name, when that isn't the one
    /// its tab is on.
    pub fn machine(&self) -> Option<&str> {
        match self {
            LaunchKind::WorkspaceShell(shell) => shell.machine.as_deref(),
            _ => None,
        }
    }
}

/// What a [`LaunchKind::WorkspaceShell`] is the shell of. Saved with its
/// pane, so the button still knows its shell after a restart. The machine is
/// kept apart from the workspace: a shell that moved to the Orchestrator when
/// its workspace was removed is still found where it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceShell {
    pub workspace: String,
    /// The machine the workspace is on, by its name in the project's config,
    /// when that isn't the one its tab is on. The shell runs there, or not at
    /// all: never on the tab's machine instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<String>,
}

/// Where a workspace is: its worktree, and its machine's name when that isn't
/// the machine that was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspacePlace {
    pub dir: PathBuf,
    pub machine: Option<String>,
}

impl WorkspacePlace {
    /// Workspace `name` of `project`, whose config is this machine's.
    pub fn of(project: &shelbi_core::Project, name: &str) -> Result<Self, String> {
        let ws = project.workspace(name).ok_or_else(|| format!("There's no workspace named {name}."))?;
        let machine = project
            .machine(&ws.machine)
            .ok_or_else(|| format!("{name}'s machine, {}, isn't set up.", ws.machine))?;
        Ok(WorkspacePlace {
            // A No Git project's folder workspace works in the folder.
            dir: shelbi_core::pool::workspace_dir(project, machine, ws).cwd().to_path_buf(),
            machine: (!machine.host().is_local()).then(|| machine.name.clone()),
        })
    }
}

/// Which coding CLI a Runner pane runs: one Shelbi knows by kind, or a
/// generic runner the project configures, by its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunnerKey {
    /// Claude Code, Codex, OpenCode, Grok, Antigravity or Pi.
    Cli(RunnerKind),
    /// A generic runner from the project's `runners:`, by name (aider).
    Generic(String),
}

/// What the command registry needs to know about the tab's panes
/// (`CommandModel::panes`): `None` there means the client shows something
/// that can't split (the New tab, the chooser, a machine screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaneModel {
    /// Whether another pane fits under [`MAX_PANES`]. The size check runs
    /// when the split does, against the area at that moment.
    pub can_split: bool,
    /// How many panes the tab has (1 when it isn't split).
    pub count: usize,
    /// Whether the focused pane runs a session: what Close Pane closes.
    pub focused_is_session: bool,
    /// Whether a pane is zoomed (Zoom Pane reads Unzoom Pane).
    pub zoomed: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn pane_ids_never_reuse_a_live_name() {
        // A source that keeps answering the same bits, as a clash would.
        let live = PaneId::from_bits(42);
        let mut repeats = || 42u64;
        let id = PaneId::roll(&mut repeats, &|id| *id == live);
        assert_ne!(id, live, "a collision re-rolls");

        // Every id already in use is skipped, whatever the source says.
        let mut taken = BTreeSet::new();
        for _ in 0..200 {
            let id = PaneId::roll(&mut repeats, &|id| taken.contains(id));
            assert!(taken.insert(id), "a live id came back");
        }

        // The real source spells valid ids.
        let id = PaneId::fresh(&|_| false);
        assert_eq!(PaneId::parse(id.as_str()), Some(id.clone()), "{id}");
    }

    #[test]
    fn a_workspace_is_placed_on_its_own_machine() {
        let project = shelbi_core::Project::from_yaml_str(
            "name: demo\nrepo: ''\ndefault_branch: main\norchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n    flags: []\n\
             machines:\n  - name: hub\n    kind: local\n    work_dir: /src/demo\n\
             \x20 - name: mac2\n    kind: ssh\n    host: mac2.local\n    work_dir: /srv/demo\n\
             workspaces:\n  - { name: alpha, machine: hub, runner: claude }\n\
             \x20 - { name: gamma, machine: mac2, runner: claude }\n",
        )
        .unwrap();
        let at = |name: &str| WorkspacePlace::of(&project, name);
        assert_eq!(at("alpha"), Ok(WorkspacePlace { dir: "/src/demo/.shelbi/wt/alpha".into(), machine: None }));
        assert_eq!(
            at("gamma"),
            Ok(WorkspacePlace { dir: "/srv/demo/.shelbi/wt/gamma".into(), machine: Some("mac2".into()) })
        );
        // As text: on Windows a `Path` equals the same one with backslashes,
        // but the far shell is given, and the pane shows, what it says.
        assert_eq!(at("gamma").unwrap().dir.to_str(), Some("/srv/demo/.shelbi/wt/gamma"));
        assert!(at("nope").unwrap_err().contains("nope"));
    }

    #[test]
    fn only_eight_base32_characters_parse_as_an_id() {
        assert!(PaneId::parse("k3v9q2xa").is_none(), "9 isn't base32");
        assert!(PaneId::parse("k3v7q2xa").is_some());
        assert!(PaneId::parse("k3v7q2x").is_none(), "too short");
        assert!(PaneId::parse("../../et").is_none());
        assert!(PaneId::parse("K3V7Q2XA").is_none(), "lowercase only");
        let parsed: Result<PaneId, _> = serde_json::from_str("\"a/b/c/de\"");
        assert!(parsed.is_err());
    }
}
