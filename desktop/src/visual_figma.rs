//! `shelbi-desktop --visual-figma <dir> [--2x]` (feature `visual-check`):
//! every screen of John's Figma mockups (the frames listed in
//! `~/.shelbi/projects/shelbi/design-refs/desktop-figma/README.md`) rendered
//! offscreen through the real window shell, fed with the mockups' own
//! content, so `scripts/figma-diff.sh` can measure the styling against the
//! reference PNGs rather than the data.
//!
//! Like `--visual-views` it points `SHELBI_HOME` at a fresh short `/tmp`
//! directory (unsetting the hub and control socket variables so nothing
//! reaches a live hub, refusing every daemon start, and cleaned up however
//! the run ends: `visual_sandbox`) and writes the fixture project there: "My project",
//! its board, workspace statuses, machines and `events.log`. Like
//! `--visual-review` it builds the real [`ShelbiWindow`] over a fixture
//! sidebar, a fake daemon and fake sessions, whose terminals replay the
//! mockups' transcripts (redrawn at the pane's size, so their footers sit on
//! the last rows as in the mockups). The Activity clock is pinned and remote
//! hosts answer reachable without a probe, so nothing depends on the time of
//! day or the network.
//!
//! Each screen gets a fresh 1440x1024 window and is saved as
//! `<screen>-<theme>.png`, named as the reference PNGs are: orchestrator,
//! issues, task-pane (the In progress frame 2172:722) and task-pane-idle
//! (Ready to start, 2573:10737), activity, review, workspace, workspace-idle,
//! machines, the four Settings pages (settings-general,
//! settings-keybindings, settings-terminal, settings-workflows against
//! `workflows/1-index.png`, settings-workflow-builder{,-status,-drawing,
//! -new,-added} against `workflows/2-builder.png`, `3-…`, `5-…`, `6-…` and
//! `7-…`, and settings-workflow-form against
//! `workflows/4-workflow-form.png` in the frame's 1440x1283 window,
//! settings-project (its sidebar against the Navigation component's
//! State=Settings, 2252:27532) with state-project-errors (a refused
//! interval, a failed write's callout, the ⋯ menu open) and
//! state-project-code-host (its warning and Check Again), and
//! settings-orchestrator with state-orchestrator-restarting and
//! state-orchestrator-restart-failed (`SHELBI_VISUAL_ONLY=settings-project`
//! renders just those),
//! settings-agents against `agents/1-agents-index.png`,
//! settings-agent-details against `agents/2-agent-details.png`,
//! settings-workspaces against the Workspaces frame 2523:8879,
//! settings-machine-add and settings-machine-configure against the Add
//! machine and Configure machine frames 2526:9557 and 2528:9870, with
//! `state-machine-*` beside them, settings-workspaces-new and -edit against
//! 2528:9683 and 2526:9184) and
//! command-palette, plus the
//! palette states the
//! frame doesn't draw ([`PALETTE_STATES`], no reference: checked by eye),
//! the sidebar states no frame draws (`state-sidebar-*`: sections
//! collapsed, the project switcher open, Zen off, the sidebar hidden, a
//! workspace stopped at its weekly limit), the task pane's
//! (`state-task-pane-*`: its More menu, a long body scrolled, an empty body,
//! a fenced yaml block read and with the caret in it,
//! a task no longer on the board, another card picked beside it) and the task panels'
//! (`state-review-*`, `state-workspace-*`: More opening the task detail
//! over the screen, each view's ⌘N, Approve
//! and Reject hovered and pressed), and Machines' (`machines-unreachable`:
//! the remote down, its row selected; `machines-offline`: Tailscale says it's
//! offline; `machines-cut-off`: its workers can't report back;
//! `machines-idle-selected`, `machines-review-selected`, and
//! `activity-machine`, a machine's rows in the feed;
//! `SHELBI_VISUAL_ONLY=machines` renders just those), Settings' (`state-keybindings-*`: the bindings editor's capture,
//! conflict, search, picker and customized states; `state-workflow-form-*`:
//! the workflow editor edited, its leave prompt, and its form's foot;
//! `state-settings-scaffold*`: the Settings redesign's scaffold, every
//! piece in a main area 1160 and 660 wide, checked by eye against the spec;
//! `state-settings-{saving,saved,form-bar*,confirm*,form-dialog}`: its save
//! indicator, form bar and dialogs;
//! `state-settings-controls-*`: the redesign's control set, each control in
//! its states, and its Selects open (`SHELBI_VISUAL_ONLY=settings-controls`
//! renders just those);
//! `state-agents-*`: an agent's ⋮ menu, a reset waiting in the confirm
//! dialog, Duplicate's draft row, and the shared instructions' editor
//! (`SHELBI_VISUAL_ONLY=agents` renders just Agents and the agent editor); `state-agent-details-*`: the agent
//! editor edited with its ⋮ menu open, its Model picker, the Add skill
//! form, its leave prompt, a user agent with skills, and its Delete
//! confirm;
//! `state-workflow-builder-*`: the Builder fitted, zoomed out with the
//! keyboard's focus ring, a hot handle, an action row dragged and its
//! handle focused, and a 20-status workflow), the board toolbar's (`state-issues-unfiltered`: no
//! filter set; `state-issues-search`: `/` and a query typed, the cards
//! narrowed; `state-issues-workspace-open` / `-workflow-open`: a filter
//! chip's menu open; `state-issues-more-menu`: the header's ⋮ menu open
//! (2753:11687); `state-issues-collapsed`: Backlog collapsed as node
//! 2165:94 draws it, `-long` / `-cut` under a long status name, whole and
//! ellipsized), and the form components' sheets
//! (`components/<name>-<theme>.png`, against the components page's PNGs;
//! `button-sizes` has none: each Button size with each content mix, pixel
//! checked). `SHELBI_VISUAL_ONLY=buttons` renders just the components and
//! the Load for review dialog's focus states.
//! `about-<theme>.png` and `bundled-software-<theme>.png` are About Shelbi
//! and Acknowledgements at their frames' sizes (with `state-bundled-*`);
//! `SHELBI_VISUAL_ONLY=about` renders just those;
//! `SHELBI_VISUAL_ONLY=workspaces` renders just Settings ▸ Workspaces and its
//! machine dialogs.
//! `add-project-*-<theme>.png` are the Add Project wizard's screens 01, the
//! Agent defaults (`add-project-defaults`), 02,
//! 03 (`add-project-writing-config`, `-creating-agents`,
//! `-adding-workflows`) and 04 (`add-project-ready`) at 800 × 580;
//! `add-project-git-init`, `-git-without`, `-settings-without-git` and
//! `-ready-without-git` are a plain folder's choice about Git; `SHELBI_VISUAL_ONLY=add-project` renders
//! just those.
//! `launch-projects` and `launch-empty-<theme>.png` are the launch window
//! (900 × 620, Figma 2539:10949 and 2544:10318), and `connect-host`,
//! `connect-choose` (580 wide, 2539:10950 and 2539:10951) the Connect to
//! Remote Session dialog alone, with `connect-host-connecting`,
//! `-host-error`, `connect-choose-error` and `launch-connect` (the dialog
//! over the launch window) and `launch-offline` (two machines Tailscale says
//! are offline) checked by eye; it runs against the foundation's
//! `FakeRemote`. `SHELBI_VISUAL_ONLY=launch` renders just those.
//! `cli-check`, `cli-install` and `cli-ready-<theme>.png` are the first
//! launch's CLI setup screens before them; `SHELBI_VISUAL_ONLY=cli-setup`.
//! `prereq-checking`, `-missing`, `-fresh-mac`, `-locate`, `-ready` and
//! `-skip` are the startup requirements check's screens before those;
//! `SHELBI_VISUAL_ONLY=prereqs`.
//! `state-workflows-tracked`, `state-workflow-form-tracked` and
//! `state-issues-tracked{,-github}` are a tracker connected
//! (`Plans/tracker-per-workflow.md` D3, D16): the workflows list's Linear
//! column, the editor's Track in Linear switch with its note, and the board's
//! tracked cards (`SHELBI_VISUAL_ONLY=tracked`, with the issues frames).
//! `state-tab-slide-*` is the selected tab's pill on its way to another
//! project's tab and to the New tab (`SHELBI_VISUAL_ONLY=tab-slide`).
//! `state-changelog-video-*` is a video on the Changelog, really played
//! (`SHELBI_VISUAL_ONLY=changelog-video`).
//! `state-settings-focus-sidebar` and `-page` are General with the keyboard
//! on each side (`SHELBI_VISUAL_ONLY=settings-focus` renders just those).
//! `state-settings-narrow-<page>` is every Settings page in a 940pt window
//! (`SHELBI_VISUAL_ONLY=settings-narrow`), saved at that width; Terminal's
//! states are there too (`state-settings-narrow-terminal-scrolled`,
//! `-option`, with `SHELBI_VISUAL_ONLY=settings-terminal`), and again in the
//! narrowest window that keeps Terminal's two columns
//! (`state-settings-tightest-terminal`, `-scrolled`, `-option`).
//! `state-settings-tailscale{,-off,-not-running,-not-found}` are Settings ▸
//! General's Tailscale group, `-workspaces` the line that leads to it, and
//! `-no-project` Settings over the New tab
//! (`SHELBI_VISUAL_ONLY=settings-tailscale`). `state-settings-tailscale-ssh*`
//! are its machines' table and the Tailscale SSH dialog
//! (`SHELBI_VISUAL_ONLY=settings-tailscale-ssh`).
//! `SHELBI_VISUAL_ONLY=panels` renders just the Review and Workspace
//! screens and those states; `=settings` just Settings, its state and the
//! components; `=issues` just the board, its states and the task pane;
//! `=sidebar` just the sidebar's and the tab bar's states, the machine
//! switcher's among them (`state-switcher-rest`, `-open`, `-open-red`,
//! `-dot-<green|yellow|red>`, against 2952:13153, 2952:33504 and
//! 2952:26308). `jobs` and
//! `jobs-empty` are the Jobs screen with four running and four finished jobs
//! (two today, two the day before),
//! and with none, and `jobs-sheet` the running bundle job's sheet floating
//! over the cards (no frame; checked by eye against the task pane);
//! `=jobs` renders just those, and `job-pills*`, the running jobs along the
//! bottom of their panes.
//! `reminders`, `reminders-sheet`, `reminders-overdue`,
//! `reminders-repeating` and `reminders-empty` are the Reminders agenda with
//! five pending and four fired reminders, with a pending one's sheet open,
//! with two past their time, with a repeating one up next, and with none
//! (checked by eye); `=reminders` renders just those.
//! With `SHELBI_VISUAL_THEME` unset
//! it runs once per theme. Frames are saved at 1x (the references' scale),
//! downsampled from the window's backing scale; `--2x` opens each window on
//! a Retina display instead and keeps the native 2x frame for close
//! inspection. It prints one line per check and exits
//! non-zero if any failed.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Local;
use futures::channel::mpsc::{unbounded, UnboundedSender};
use gpui::{
    px, size, AnyWindowHandle, AppContext, Bounds, VisualTestAppContext, WindowBounds, WindowHandle, WindowKind,
    WindowOptions,
};
use shelbi_app::nav::View;
use shelbi_app::review::{ReviewInfo, ReviewTarget};
use shelbi_app::session::{self as app_session, ConnectFailure, IdleInfo, ReconnectPolicy, Relauncher, RetryPolicy, SessionRef};
use shelbi_app::view::{
    ReviewRow, ReviewState, SidebarModel, SidebarTarget, WorkspaceBadge, WorkspaceDetailsInfo, WorkspaceRow,
};
use shelbi_app::{ReviewSessionOp, WorkspaceSessionOp};
use shelbi_client::SessionEvent;
use shelbi_core::Column;
use shelbi_term::Size;

use crate::app::{HostCall, NativeViews, ShelbiWindow};
use crate::elements::terminal::session::{Connected, SessionIo};
use crate::views::diff_view::DiffDeps;
use crate::views::review::{ReviewDeps, ReviewOps};
use crate::views::session_view::{SessionConnector, SessionDeps};
use crate::views::workspace::{WorkspaceDeps, WorkspaceOps};
use crate::visual_fixtures::*;

/// `SHELBI_VISUAL_ONLY=panels` renders only the Review and Workspace
/// screens and their panels' states; `=settings` only Settings; `=issues`
/// only the board and the task pane; `=done-history` only the Done column when
/// its history can't be refreshed.
const ONLY_VAR: &str = "SHELBI_VISUAL_ONLY";

/// The narrow Settings frames' window (`state-settings-narrow-*`): a
/// window tiled at half a 1920pt screen.
const SETTINGS_NARROW_W: f32 = 940.0;
/// The narrowest window whose Settings ▸ Terminal keeps the preview beside
/// the sections (`settings_ui::aside_width`: a 1120pt main area beside the
/// 280pt Settings nav), for `state-settings-tightest-terminal*`.
const SETTINGS_TWO_COLUMN_MIN_W: f32 = 1400.0;
/// The reference PNGs' size, in points.
const WIDTH: u32 = 1440;
const HEIGHT: u32 = 1024;
/// The Workflow Form frame's height (2252:29281): its window is taller.
const FORM_HEIGHT: u32 = 1283;

/// An edit to the open workflow editor.
type EditFn = dyn Fn(
    &mut crate::views::workflow_editor::WorkflowEditor,
    &mut gpui::Window,
    &mut gpui::Context<crate::views::workflow_editor::WorkflowEditor>,
);

/// Every screen, named as its reference PNG.
pub const SCREENS: [&str; 13] = [
    "orchestrator",
    "issues",
    "task-pane",
    "task-pane-idle",
    "activity",
    "review",
    "workspace",
    "workspace-idle",
    "machines",
    "settings-general",
    "settings-keybindings",
    "settings-terminal",
    "command-palette",
];

/// What the palette's search finds for `zen` in the captures: five issues
/// (so All caps them with a "Show all" row) and two Changelog entries.
fn palette_search_corpus() -> shelbi_app::overlay::palette_search::SearchCorpus {
    use shelbi_app::overlay::palette_search::{IssueDoc, SearchCorpus};
    use shelbi_core::StatusCategory;
    let issue = |id: &str, title: &str, status: &str, category| IssueDoc::new(id, title, "", status, category);
    let issues = vec![
        issue("1931", "Zen Mode skips the review gate", "In Progress", StatusCategory::Active),
        issue("1944", "Zen intro copy reads like a warning", "Backlog", StatusCategory::Backlog),
        issue("1950", "Zen checks run on every workspace", "Review", StatusCategory::Handoff),
        issue("1957", "Show why Zen held a card back", "Todo", StatusCategory::Ready),
        issue("1960", "Zen auto-promote ignores assignees", "Done", StatusCategory::Done),
        issue("1962", "Faster board", "Done", StatusCategory::Done),
    ];
    let entry = |id: &str, title: &str, pr: u64, date: &str| {
        shelbi_app::changelog::ChangelogEntryView::new(
            shelbi_state::changelog::ChangelogEntry {
                id: id.into(),
                title: title.into(),
                date: chrono::DateTime::parse_from_rfc3339(date).unwrap(),
                author: "orchestrator".into(),
                issues: vec![],
                prs: vec![shelbi_state::changelog::PrRef::Number(pr)],
                urls: vec![],
                body: String::new(),
                attachments: vec![],
                path: Default::default(),
            },
            Some("jlong/shelbi"),
        )
    };
    let changelog = vec![
        entry("2026-10-28-zen-review-gate", "Zen Mode waits for review", 1958, "2026-10-28T14:30:00-07:00"),
        entry("2026-10-21-zen-intro", "A first-run Zen intro", 1902, "2026-10-21T09:00:00-07:00"),
    ];
    SearchCorpus::new(issues, changelog)
}

/// The palette states the frame doesn't draw: the keys typed into the open
/// palette, and the render's name (beside the screens, with no reference).
pub const PALETTE_STATES: [(&str, &str); 4] = [
    ("e r r", "command-palette-search"),
    ("x y z z y", "command-palette-no-match"),
    ("tab", "command-palette-projects"),
    ("tab down", "command-palette-project-selected"),
];

// ---- the form components ---------------------------------------------------

/// The components page's sheets, named as its PNGs, with their sizes: the
/// Button's states, every state of the Textbox and the Checkbox, a
/// Segmented Control, a Labeled Control and a Picker; plus the Button's
/// sizes and content mixes (`button-sizes`, pixel-checked) and a Checkbox
/// List (no PNG: checked by eye).
const COMPONENT_SHEETS: [(&str, f32, f32); 8] = [
    ("buttons", 580.0, 498.0),
    ("button-sizes", 1024.0, 744.0),
    ("textbox", 234.0, 210.0),
    ("checkbox", 126.0, 154.0),
    ("segmented-control", 167.0, 32.0),
    ("labeled-control", 400.0, 56.0),
    ("picker", 400.0, 32.0),
    ("checkbox-list", 200.0, 74.0),
];

/// The `buttons` sheet's rows, top to bottom: each kind label only at Base,
/// then the Review panel's Approve and Reject (Small, a left icon), the
/// task panels' Open (X-Small) and an issue detail action (X-Small, a left
/// icon and a Hotkey).
const BUTTON_SHEET_ROWS: [SheetButton; 10] = {
    use crate::theme::style::ButtonKind::*;
    use crate::theme::style::ButtonSize::*;
    [
        SheetButton(Primary, Base, SheetContent::Label("Button")),
        SheetButton(Success, Base, SheetContent::Label("Button")),
        SheetButton(Secondary, Base, SheetContent::Label("Button")),
        SheetButton(Danger, Base, SheetContent::Label("Button")),
        SheetButton(Select, Base, SheetContent::Label("Button")),
        SheetButton(Ghost, Base, SheetContent::Label("Button")),
        SheetButton(Success, Small, SheetContent::Left("Approve")),
        SheetButton(Danger, Small, SheetContent::Left("Reject")),
        SheetButton(Secondary, XSmall, SheetContent::Label("Open")),
        SheetButton(Secondary, XSmall, SheetContent::Hotkey("Move")),
    ]
};

/// The `buttons` sheet's columns, left to right: at rest, focused, focused
/// and hovered, focused and pressed, and disabled.
const BUTTON_SHEET_COLUMNS: [SheetState; 5] = [
    SheetState::Rest,
    SheetState::Focused,
    SheetState::FocusedHover,
    SheetState::FocusedActive,
    SheetState::Disabled,
];

/// A button on a sheet: its style, size and content.
#[derive(Debug, Clone, Copy)]
struct SheetButton(crate::theme::style::ButtonKind, crate::theme::style::ButtonSize, SheetContent);

/// A sheet button's content, with its label.
#[derive(Debug, Clone, Copy)]
enum SheetContent {
    Label(&'static str),
    Left(&'static str),
    Right(&'static str),
    Both(&'static str),
    /// A left icon, the label and a Hotkey (the issue detail's actions).
    Hotkey(&'static str),
    /// Both icons around the label and a Hotkey.
    All(&'static str),
}

impl SheetContent {
    /// Every mix the `button-sizes` sheet shows.
    const ALL: [SheetContent; 6] = [
        SheetContent::Label("Button"),
        SheetContent::Left("Button"),
        SheetContent::Right("Button"),
        SheetContent::Both("Button"),
        SheetContent::Hotkey("Button"),
        SheetContent::All("Button"),
    ];

    /// The component's content at `size`: X-Small takes the 18pt drawings.
    fn at(self, size: crate::theme::style::ButtonSize) -> crate::theme::style::ButtonContent {
        use crate::assets::icons;
        use crate::theme::style::{ButtonContent, ButtonSize};
        let (left, right) = match (size, self) {
            (ButtonSize::XSmall, _) => (icons::ARROW_LEFT_BUTTON, icons::ARROW_RIGHT_BUTTON),
            (_, SheetContent::Left("Approve")) => (icons::CHECK, crate::theme::style::DROPDOWN_CHEVRON),
            (_, SheetContent::Left("Reject")) => (icons::X_MARK, crate::theme::style::DROPDOWN_CHEVRON),
            _ => (icons::PLUS, crate::theme::style::DROPDOWN_CHEVRON),
        };
        match self {
            SheetContent::Label(l) => ButtonContent::label(l),
            SheetContent::Left(l) => ButtonContent::label(l).left(left),
            SheetContent::Right(l) => ButtonContent::label(l).right(right),
            SheetContent::Both(l) => ButtonContent::label(l).left(left).right(right),
            SheetContent::Hotkey(l) => ButtonContent::label(l).left(left).hotkey("H"),
            SheetContent::All(l) => ButtonContent::label(l).left(left).hotkey("⌘S").right(right),
        }
    }
}

/// A column of the `buttons` sheet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SheetState {
    Rest,
    Focused,
    FocusedHover,
    FocusedActive,
    Disabled,
}

impl SheetButton {
    fn kind(self) -> crate::theme::style::ButtonKind {
        self.0
    }

    fn height(self) -> f32 {
        self.1.height()
    }

    fn render(self, id: String, state: SheetState, theme: &crate::theme::Theme) -> gpui::AnyElement {
        use crate::theme::style;
        use gpui::IntoElement;
        let SheetButton(kind, size, content) = self;
        if state == SheetState::Disabled {
            style::disabled_content_button(id, content.at(size), kind, size, theme).into_any_element()
        } else {
            style::content_button(id, content.at(size), kind, size, state != SheetState::Rest, theme).into_any_element()
        }
    }
}

/// The `button-sizes` sheet's columns: the styles (Select is the Figma
/// Select flag), then Default disabled.
const SIZE_SHEET_COLUMNS: [(crate::theme::style::ButtonKind, bool); 6] = {
    use crate::theme::style::ButtonKind::*;
    [(Secondary, false), (Primary, false), (Success, false), (Danger, false), (Select, false), (Secondary, true)]
};

/// The `button-sizes` sheet's rows: each size (X-Small, Small, Base) with
/// each [`SheetContent::ALL`].
fn size_sheet_rows() -> Vec<SheetButton> {
    use crate::theme::style::ButtonSize;
    [ButtonSize::XSmall, ButtonSize::Small, ButtonSize::Base]
        .into_iter()
        .flat_map(|size| SheetContent::ALL.map(|c| SheetButton(crate::theme::style::ButtonKind::Secondary, size, c)))
        .collect()
}

fn size_sheet_x(j: usize) -> f32 {
    17.0 + 168.0 * j as f32
}

fn size_sheet_y(i: usize) -> f32 {
    17.0 + 40.0 * i as f32
}

/// The `buttons` sheet's column `j` left.
fn button_sheet_x(j: usize) -> f32 {
    17.0 + 112.0 * j as f32
}

/// The `buttons` sheet's row `i` top.
fn button_sheet_y(i: usize) -> f32 {
    17.0 + 48.0 * i as f32
}

/// The `buttons` sheet's button at row `i`, column `j`.
fn button_sheet_id(i: usize, j: usize) -> String {
    format!("sheet-button-{i}-{j}")
}

/// A window that draws only the overlay layer over the canvas: the
/// palette's menus (`palette-menu-*`), which only a pane host opens and the
/// shell has none yet.
struct MenuSheet(Option<crate::views::overlay::ActiveOverlay>);

impl crate::views::overlay::OverlayHost for MenuSheet {
    fn overlay_mut(&mut self) -> Option<&mut crate::views::overlay::ActiveOverlay> {
        self.0.as_mut()
    }
    fn overlay_event(&mut self, _: crate::views::overlay::OverlayEvent, _: &mut gpui::Window, _: &mut gpui::Context<Self>) {}
}

impl gpui::Render for MenuSheet {
    fn render(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{div, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        let size = window.viewport_size();
        let layer = self
            .0
            .as_ref()
            .map(|o| crate::views::overlay::render_layer(o, size, None, &keymaps, &theme, window, cx));
        div().relative().size_full().bg(theme.canvas).font_family("Geist").children(layer)
    }
}

/// A machine Tailscale last saw two hours ago.
fn offline_two_hours() -> shelbi_core::Reachability {
    shelbi_core::Reachability::Unreachable {
        error: "offline · last seen 2h ago".into(),
        offline: Some(shelbi_core::MachineOffline {
            last_seen: Some(chrono::Utc::now() - chrono::TimeDelta::hours(2)),
            expired: false,
        }),
    }
}

/// The load menu as a split on this machine would show it: zsh, Neovim,
/// Claude Code and Codex installed, Grok and Antigravity not; the shipped
/// agents, `adversarial` on Grok.
fn sample_load_menu() -> shelbi_app::overlay::palette_menu::Menu {
    use shelbi_app::panes::facts::{AgentFact, EditorFact, MenuFacts, RunnerFact};
    use shelbi_app::panes::launch::Availability;
    use shelbi_app::panes::menu::load_menu;
    use shelbi_app::panes::RunnerKey;
    use shelbi_core::RunnerKind;
    let missing = |p: &str| Availability::Missing { program: p.into() };
    let cli = |kind, name: &str, available| RunnerFact { key: RunnerKey::Cli(kind), name: name.into(), available };
    let agent = |name: &str, runner: &str, available| AgentFact { name: name.into(), runner: runner.into(), available };
    let facts = MenuFacts {
        has_project: true,
        shell: Some("zsh".into()),
        editor: EditorFact { detail: "Neovim".into(), available: Availability::Ready },
        runners: vec![
            cli(RunnerKind::Claude, "Claude Code", Availability::Ready),
            cli(RunnerKind::Codex, "Codex", Availability::Ready),
            cli(RunnerKind::OpenCode, "OpenCode", Availability::Ready),
            cli(RunnerKind::Grok, "Grok", missing("grok")),
            cli(RunnerKind::Antigravity, "Antigravity", missing("agy")),
            cli(RunnerKind::Pi, "Pi", Availability::Ready),
            RunnerFact { key: RunnerKey::Generic("aider".into()), name: "aider".into(), available: Availability::Ready },
        ],
        agents: vec![
            agent("adversarial", "Grok", missing("grok")),
            agent("developer", "Claude Code", Availability::Ready),
            agent("qa", "Codex", Availability::Ready),
            agent("review", "Claude Code", Availability::Ready),
            agent("security", "Claude Code", Availability::Ready),
        ],
    };
    let home = std::path::Path::new("/Users/me");
    load_menu(&facts, std::path::Path::new("/Users/me/src/shelbi"), Some(home), None)
}

/// One component sheet, by name.
struct Sheet(&'static str);

impl gpui::Render for Sheet {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::elements::controls;
        use gpui::{div, IntoElement, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let page = if theme.is_dark() {
            theme.canvas
        } else {
            gpui::rgb(0xf5f5f5).into()
        };
        // A variant at its sheet position (the sheet's 1px dashed edge, then
        // 16px).
        let at = |x: f32, y: f32, el: gpui::AnyElement| div().absolute().left(px(x)).top(px(y)).child(el);
        let text = |s: &'static str, placeholder: bool| {
            div()
                .text_color(if placeholder { theme.form_hint } else { theme.form_text })
                .child(s)
        };
        let textbox = |focused: bool, placeholder: bool| {
            controls::textbox(text("Textbox", placeholder), focused, &theme)
                .w(px(200.0))
                .into_any_element()
        };
        let checkbox = |selected: bool, focused: bool| {
            controls::checkbox("sheet-checkbox", "Checkbox", selected, focused, &theme).into_any_element()
        };
        let sheet = div().relative().size_full().bg(page);
        match self.0 {
            "buttons" => sheet.children(BUTTON_SHEET_ROWS.iter().enumerate().flat_map(|(i, row)| {
                BUTTON_SHEET_COLUMNS.iter().enumerate().map(move |(j, state)| {
                    at(button_sheet_x(j), button_sheet_y(i), row.render(button_sheet_id(i, j), *state, &theme))
                })
            })),
            "button-sizes" => sheet.children(size_sheet_rows().into_iter().enumerate().flat_map(|(i, row)| {
                SIZE_SHEET_COLUMNS.iter().enumerate().map(move |(j, &(kind, disabled))| {
                    let state = if disabled { SheetState::Disabled } else { SheetState::Rest };
                    let b = SheetButton(kind, row.1, row.2);
                    at(size_sheet_x(j), size_sheet_y(i), b.render(format!("size-button-{i}-{j}"), state, &theme))
                })
            })),
            "textbox" => sheet
                .child(at(17.0, 17.0, textbox(false, true)))
                .child(at(17.0, 65.0, textbox(true, true)))
                .child(at(17.0, 113.0, textbox(false, false)))
                .child(at(17.0, 161.0, textbox(true, false))),
            "checkbox" => sheet
                .child(at(17.0, 17.0, checkbox(false, false)))
                .child(at(17.0, 51.0, checkbox(false, true)))
                .child(at(17.0, 85.0, checkbox(true, false)))
                .child(at(17.0, 119.0, checkbox(true, true))),
            "segmented-control" => sheet.child(
                controls::segmented_track(&theme)
                    .child(controls::segment("sheet-item-1", "Item", false, true, &theme))
                    .child(controls::segment("sheet-item-2", "Item", false, true, &theme))
                    .child(controls::segment("sheet-item-3", "Item", false, true, &theme)),
            ),
            "labeled-control" => sheet.child(
                controls::labeled_control("Label", textbox(false, true), None, &theme)
                    .w(px(controls::CONTROL_W)),
            ),
            "picker" => sheet.child(controls::picker(
                controls::textbox(text("Textbox", true), false, &theme).flex_1(),
                controls::form_button("sheet-browse", "Browse", &theme),
            )),
            _ => sheet.child(
                controls::checkbox_list()
                    .w(px(200.0))
                    .child(checkbox(false, false))
                    .child(checkbox(false, false))
                    .child(checkbox(false, false)),
            ),
        }
    }
}

// ---- the Settings scaffold --------------------------------------------------

/// The `state-settings-scaffold*` frames: the Settings redesign's scaffold
/// (`views::settings_ui`) in a main area as wide as the default window's
/// (1160) or a 940pt window's (660), each piece over stand-in controls
/// (the redesign's own controls come with its Controls chunk). No Figma
/// frame: checked by eye against `Plans/desktop-settings-redesign.md`.
const SCAFFOLD_FRAMES: [(&str, ScaffoldFrame, f32, f32); 3] = [
    ("state-settings-scaffold", ScaffoldFrame::Rows, 1160.0, 1024.0),
    ("state-settings-scaffold-states", ScaffoldFrame::States, 1160.0, 1024.0),
    ("state-settings-scaffold-narrow", ScaffoldFrame::Rows, 660.0, 1024.0),
];

/// What a scaffold frame shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScaffoldFrame {
    /// The header with every action, the three callout tones, a card of
    /// inline rows (an error row and a disabled row among them) and a
    /// stacked row.
    Rows,
    /// The empty state, the skeleton, and a section with a footnote.
    States,
}

struct ScaffoldSheet(ScaffoldFrame);

impl gpui::Render for ScaffoldSheet {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::assets::{heroicon, icons};
        use crate::elements::controls;
        use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
        use crate::views::settings_ui::{self as ui, control_w, CalloutTone};
        use gpui::{div, IntoElement, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let small = |id: &'static str, label: &'static str, icon| {
            style::content_button(id, ButtonContent::label(label).left(icon), ButtonKind::Secondary, ButtonSize::Small, false, &theme)
        };
        let small_plain = |id: &'static str, label: &'static str| {
            style::button(id, label, ButtonKind::Secondary, ButtonSize::Small, false, &theme)
        };
        let value = |s: &'static str| div().flex_1().min_w_0().truncate().child(s);
        let select = |id: &'static str, label: &'static str| {
            style::content_button(
                id,
                ButtonContent::label(label).right(icons::CHEVRON_UP_DOWN),
                ButtonKind::Secondary,
                ButtonSize::Base,
                false,
                &theme,
            )
            .w(px(control_w::SELECT))
            .justify_between()
        };
        let body = match self.0 {
            ScaffoldFrame::Rows => {
                let saved = div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(4.0))
                    .type_style(Type::Small)
                    .text_color(theme.muted)
                    .child(heroicon(icons::CHECK).size(px(16.0)).text_color(theme.muted))
                    .child("Saved");
                let segments = controls::segmented_track(&theme)
                    .child(controls::segment("scaffold-auto", "Auto", true, true, &theme))
                    .child(controls::segment("scaffold-dark", "Dark", false, true, &theme))
                    .child(controls::segment("scaffold-light", "Light", false, true, &theme));
                ui::page("settings-scaffold", "My project", "Agents", &theme)
                    .action(small("settings-scaffold-new", "New agent", icons::PLUS))
                    .save_indicator(saved)
                    .menu(ui::menu_button("settings-scaffold-menu", false, &theme))
                    .callout(
                        ui::callout("settings-scaffold-error", CalloutTone::Error, "Couldn't save config.yaml.", &theme)
                            .detail("Permission denied (os error 13).")
                            .action(small_plain("settings-scaffold-retry", "Retry")),
                    )
                    .callout(
                        ui::callout("settings-scaffold-warning", CalloutTone::Warning, "Linear manages these statuses.", &theme)
                            .detail("Rename or reorder them in Linear. Shelbi follows on the next sync."),
                    )
                    .callout(
                        ui::callout("settings-scaffold-success", CalloutTone::Success, "Connected to Linear.", &theme)
                            .detail("Issues sync from the Acme workspace."),
                    )
                    .child(
                        ui::section("settings-scaffold-appearance", &theme)
                            .title("Appearance")
                            .description("How Shelbi looks on this Mac.")
                            .action(small_plain("settings-scaffold-reset", "Reset colors"))
                            .footnote("Changes apply to every open window.")
                            .child(
                                ui::card("settings-scaffold-card", &theme)
                                    .child(
                                        ui::row_inline("settings-scaffold-theme", "Theme", &theme)
                                            .description("Auto follows your system appearance.")
                                            .control(segments),
                                    )
                                    .child(
                                        ui::row_inline("settings-scaffold-editor", "Editor", &theme)
                                            .description("Opens files from the review panel.")
                                            .control(select("settings-scaffold-editor-select", "Zed")),
                                    )
                                    .child(
                                        ui::row_inline("settings-scaffold-poll", "Poll interval", &theme)
                                            .description("How long Shelbi waits between checks of each workspace.")
                                            .error(Some("Use 1 to 3600 seconds."))
                                            .control(
                                                controls::invalid_textbox(value("0"), false, &theme)
                                                    .w(px(control_w::NUMBER)),
                                            ),
                                    )
                                    .child(
                                        ui::row_inline("settings-scaffold-diff", "Diff tool", &theme)
                                            .description("Install a diff tool to choose one. Shelbi looks on your PATH.")
                                            .disabled(true)
                                            .control(select("settings-scaffold-diff-select", "None found")),
                                    )
                                    .child(
                                        ui::row_inline("settings-scaffold-branch", "Default branch", &theme)
                                            .control(
                                                controls::textbox(value("main"), false, &theme).w(px(control_w::TEXT)),
                                            ),
                                    ),
                            ),
                    )
                    .child(
                        ui::section("settings-scaffold-shared", &theme).title("Shared instructions").child(
                            ui::card("settings-scaffold-stacked-card", &theme).child(
                                ui::row_stacked("settings-scaffold-preamble", "Instructions", &theme)
                                    .description("Included before every agent's own instructions.")
                                    .control(
                                        controls::textarea_box(
                                            div().h(px(72.0)).child(
                                                "Follow the project's conventions. Run the fast checks before handing off.",
                                            ),
                                            false,
                                            &theme,
                                        )
                                        .w_full(),
                                    ),
                            ),
                        ),
                    )
                    .into_any_element()
            }
            ScaffoldFrame::States => ui::page("settings-scaffold", "Global", "Workspaces", &theme)
                .menu(ui::menu_button("settings-scaffold-menu", true, &theme))
                .child(
                    ui::section("settings-scaffold-empty", &theme)
                        .title("Workspaces")
                        .action(small("settings-scaffold-new", "New workspace", icons::PLUS))
                        .child(ui::card("settings-scaffold-empty-card", &theme).child(ui::empty_state(
                            "settings-scaffold-empty-state",
                            icons::FOLDER,
                            "No workspaces yet",
                            "Workspaces give each agent its own worktree.",
                            Some(small("settings-scaffold-empty-new", "New workspace", icons::PLUS).into_any_element()),
                            &theme,
                        ))),
                )
                .child(
                    ui::section("settings-scaffold-loading", &theme)
                        .title("Machines")
                        .description("Checked when the page opens.")
                        .footnote("Shown only once a read has taken 150ms.")
                        .child(ui::skeleton(&theme)),
                )
                .into_any_element(),
        };
        div().size_full().bg(theme.canvas).child(body)
    }
}

// ---- the Settings redesign's save feedback and dialogs ----------------------

/// The Settings redesign's save indicator, form bar and dialogs
/// (`views::settings_ui`, chunk 4), each over a page in a main area as wide
/// as the default window's (1160) or a 940pt window's (660). Fields are
/// stand-ins in the spec's field treatment (the real controls come with the
/// Controls chunk). No Figma frame: checked by eye against
/// `Plans/desktop-settings-redesign.md`.
const FEEDBACK_FRAMES: [(&str, FeedbackFrame, f32, f32); 8] = [
    ("state-settings-saving", FeedbackFrame::Saving, 1160.0, 1024.0),
    ("state-settings-saved", FeedbackFrame::Saved, 1160.0, 1024.0),
    ("state-settings-form-bar", FeedbackFrame::FormBar, 1160.0, 1024.0),
    ("state-settings-form-bar-refused", FeedbackFrame::FormBarRefused, 1160.0, 1024.0),
    ("state-settings-form-bar-narrow", FeedbackFrame::FormBarBusy, 660.0, 1024.0),
    ("state-settings-confirm", FeedbackFrame::Confirm, 1160.0, 1024.0),
    ("state-settings-confirm-refused", FeedbackFrame::ConfirmRefused, 1160.0, 1024.0),
    ("state-settings-form-dialog", FeedbackFrame::FormDialog, 1160.0, 1024.0),
];

/// What a feedback frame shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FeedbackFrame {
    /// General with a write in flight: "Saving…" in the header.
    Saving,
    /// General just after a write landed: "Saved".
    Saved,
    /// Issues with a draft: the form bar's Unsaved changes, Cancel, Connect.
    FormBar,
    /// The same after Connect was refused: Switch anyway left of them.
    FormBarRefused,
    /// Connect running ("Connecting…"), in a 940pt window's main area.
    FormBarBusy,
    /// Agents with Delete waiting to be confirmed.
    Confirm,
    /// Workspaces with Remove refused, its reason under the body.
    ConfirmRefused,
    /// Workspaces with a workspace's form dialog open.
    FormDialog,
}

struct FeedbackSheet(FeedbackFrame);

impl gpui::Render for FeedbackSheet {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::assets::icons;
        use crate::elements::controls;
        use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
        use crate::views::settings_ui::{self as ui, control_w, SaveShown};
        use gpui::{div, IntoElement, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let frame = self.0;
        // The spec's field treatment: the `toolbar` tint, a 1px
        // `input_border` edge, 6 corners.
        let field = |text: &'static str, placeholder: bool| {
            let dialog = theme.opaque();
            div()
                .flex()
                .flex_row()
                .items_center()
                .h(px(32.0))
                .px(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(dialog.input_border)
                .bg(dialog.toolbar)
                .type_style(Type::Base)
                .text_color(if placeholder { dialog.form_hint } else { dialog.form_text })
                .child(div().flex_1().min_w_0().truncate().child(text))
        };
        let select = |id: &'static str, label: &'static str| {
            style::content_button(
                id,
                ButtonContent::label(label).right(icons::CHEVRON_UP_DOWN),
                ButtonKind::Secondary,
                ButtonSize::Base,
                false,
                &theme,
            )
            .justify_between()
        };
        let small = |id: &'static str, label: &'static str, icon| {
            style::content_button(id, ButtonContent::label(label).left(icon), ButtonKind::Secondary, ButtonSize::Small, false, &theme)
        };
        let small_plain = |id: &'static str, label: &'static str| {
            style::button(id, label, ButtonKind::Secondary, ButtonSize::Small, false, &theme)
        };
        let menu = || ui::menu_button("settings-feedback-menu", false, &theme);

        let page = match frame {
            FeedbackFrame::Saving | FeedbackFrame::Saved => {
                let shown = if frame == FeedbackFrame::Saving { SaveShown::Saving } else { SaveShown::Saved };
                let segments = controls::segmented_track(&theme)
                    .child(controls::segment("feedback-auto", "Auto", false, true, &theme))
                    .child(controls::segment("feedback-dark", "Dark", true, true, &theme))
                    .child(controls::segment("feedback-light", "Light", false, true, &theme));
                ui::page("settings-feedback", "Global", "General", &theme)
                    .save_indicator(ui::save_indicator("settings-save-indicator", shown, &theme))
                    .menu(menu())
                    .child(
                        ui::section("settings-feedback-appearance", &theme).title("Appearance").child(
                            ui::card("settings-feedback-card", &theme)
                                .child(
                                    ui::row_inline("settings-feedback-theme", "Theme", &theme)
                                        .description("Auto follows your system appearance.")
                                        .control(segments),
                                )
                                .child(
                                    ui::row_inline("settings-feedback-editor", "Editor", &theme)
                                        .description("Opens files from the review panel.")
                                        .control(select("settings-feedback-editor-select", "Zed").w(px(control_w::SELECT))),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            FeedbackFrame::FormBar | FeedbackFrame::FormBarRefused | FeedbackFrame::FormBarBusy => {
                let rule = |id: &'static str, label: &'static str, description: &'static str, on: bool| {
                    ui::row_inline(id, label, &theme).description(description).control(controls::switch(format!("{id}-switch"), on, &theme))
                };
                let page = ui::page("settings-feedback", "My project", "Issues", &theme)
                    .action(small_plain("settings-feedback-guided", "Guided setup…"))
                    .menu(menu())
                    .child(
                        ui::section("settings-feedback-connection", &theme).title("Connection").child(
                            ui::card("settings-feedback-connection-card", &theme).child(
                                ui::row_inline("settings-feedback-repo", "Repository", &theme)
                                    .description("Needs the GitHub CLI (gh), signed in.")
                                    .control(field("jlong/shelbi", false).w(px(control_w::TEXT))),
                            ),
                        ),
                    )
                    .child(
                        ui::section("settings-feedback-rules", &theme).title("Agent rules").child(
                            ui::card("settings-feedback-rules-card", &theme)
                                .child(rule(
                                    "settings-feedback-review",
                                    "Require review before work starts",
                                    "Agents wait until someone moves an issue out of the backlog, even in Zen mode.",
                                    true,
                                ))
                                .child(rule(
                                    "settings-feedback-assigned",
                                    "Only issues assigned to me",
                                    "Agents start only issues assigned to @jlong.",
                                    false,
                                )),
                        ),
                    );
                let noop = |_: &gpui::ClickEvent, _: &mut gpui::Window, _: &mut gpui::App| {};
                let bar = ui::form_bar("settings-form-bar", "Connect", &theme)
                    .on_cancel(noop)
                    .on_action(noop)
                    .switch_anyway((frame == FeedbackFrame::FormBarRefused).then_some(noop))
                    .busy((frame == FeedbackFrame::FormBarBusy).then_some("Connecting…"));
                ui::with_form_bar(page, Some(bar)).into_any_element()
            }
            FeedbackFrame::Confirm => {
                let agent = |id: &'static str, name: &'static str, role: &'static str| {
                    ui::row_inline(id, name, &theme).description(role)
                };
                let page = ui::page("settings-feedback", "My project", "Agents", &theme)
                    .action(small("settings-feedback-new", "New agent", icons::PLUS))
                    .menu(menu())
                    .child(
                        ui::section("settings-feedback-agents", &theme).title("Agents").child(
                            ui::card("settings-feedback-agents-card", &theme)
                                .child(agent("settings-feedback-developer", "developer", "Implements a task on its branch."))
                                .child(agent("settings-feedback-reviewer", "reviewer", "Reviews a branch before it merges.")),
                        ),
                    );
                let dialog = ui::confirm_dialog(
                    "settings-confirm",
                    "Delete reviewer?",
                    "Its instructions and skills are deleted. This can't be undone.",
                    "Delete agent",
                    &theme,
                );
                div()
                    .relative()
                    .size_full()
                    .child(page)
                    .child(ui::scrim("settings-confirm-scrim", &theme).child(dialog))
                    .into_any_element()
            }
            FeedbackFrame::ConfirmRefused | FeedbackFrame::FormDialog => {
                let workspace = |id: &'static str, name: &'static str, machine: &'static str| {
                    ui::row_inline(id, name, &theme).description(machine)
                };
                let page = ui::page("settings-feedback", "My project", "Workspaces", &theme)
                    .action(small("settings-feedback-new", "New workspace", icons::PLUS))
                    .menu(menu())
                    .child(
                        ui::section("settings-feedback-workspaces", &theme).title("Workspaces").child(
                            ui::card("settings-feedback-workspaces-card", &theme)
                                .child(workspace("settings-feedback-alpha", "alpha", "This Mac"))
                                .child(workspace("settings-feedback-charlie", "charlie", "This Mac")),
                        ),
                    );
                let dialog = if frame == FeedbackFrame::ConfirmRefused {
                    ui::confirm_dialog(
                        "settings-confirm",
                        "Remove charlie?",
                        "Its session stops and its worktree at ~/Workspaces/shelbi/.shelbi/wt/charlie on this Mac is \
                         deleted. Branches stay in the repository.",
                        "Remove workspace",
                        &theme,
                    )
                    .error(Some("charlie is working on settings-redesign-c04. Finish or stop that task first; nothing was removed."))
                    .into_any_element()
                } else {
                    let remove = style::button(
                        "settings-form-dialog-remove",
                        "Remove workspace",
                        ButtonKind::Danger,
                        ButtonSize::Base,
                        false,
                        &theme.opaque(),
                    );
                    ui::form_dialog("settings-form-dialog", "Edit charlie", "Save changes", &theme)
                        .description("Where it runs and which work it gets.")
                        .destructive(remove)
                        .focus(Some(ui::DialogFocus::Confirm))
                        .child(ui::form_field("settings-form-dialog-name", "Name", &theme).control(field("charlie", false)))
                        .child(
                            ui::form_field("settings-form-dialog-machine", "Machine", &theme)
                                .control(select("settings-form-dialog-machine-select", "This Mac").w_full()),
                        )
                        .child(
                            ui::form_field("settings-form-dialog-tags", "Tags", &theme)
                                .helper("Workflows use tags to pick a workspace.")
                                .control(field("None", true)),
                        )
                        .child(
                            ui::form_field("settings-form-dialog-worktree", "Worktree", &theme)
                                .helper("Set by the machine's directory and the name.")
                                .control(field("~/Workspaces/shelbi/.shelbi/wt/charlie", false).opacity(0.5)),
                        )
                        .child(
                            ui::form_field("settings-form-dialog-slot", "Slot", &theme)
                                .helper("For per-workspace ports in workflows.")
                                .control(field("Automatic (2)", true).w(px(control_w::TEXT))),
                        )
                        .into_any_element()
                };
                div()
                    .relative()
                    .size_full()
                    .child(page)
                    .child(ui::scrim("settings-dialog-scrim", &theme).child(dialog))
                    .into_any_element()
            }
        };
        div().size_full().bg(theme.canvas).child(page)
    }
}

// ---- the Settings controls --------------------------------------------------

/// The `state-settings-controls*` frames: the Settings redesign's control
/// set (`elements::select`, `elements::option_list`, the Settings controls
/// in `elements::controls`) in a 1160pt main area, each control in its
/// states on the scaffold's rows. `-menus` opens Selects (groups with
/// headings, a rule and app icons; the font list with its search, each
/// family in its own face; a quiet Select in a table row). Hover is held
/// with [`crate::theme::motion::hold_pointer`] where a control fades its
/// fill; a group hover (a quiet Select's row, a switch's row) can't be
/// held offscreen. No Figma frame: checked by eye against
/// `Plans/desktop-settings-redesign.md`.
const CONTROLS_FRAMES: [(&str, ControlsFrame, f32, f32); 5] = [
    ("state-settings-controls-select", ControlsFrame::Selects, 1160.0, 1024.0),
    ("state-settings-controls-fields", ControlsFrame::Fields, 1160.0, 1024.0),
    ("state-settings-controls-paths", ControlsFrame::Paths, 1160.0, 1024.0),
    ("state-settings-controls-options", ControlsFrame::Options, 1160.0, 1024.0),
    ("state-settings-controls-menus", ControlsFrame::Menus, 1160.0, 1024.0),
];

/// What a controls frame shows (each fits a display: a taller offscreen
/// window is clamped to the screen).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlsFrame {
    /// The Select closed in each state, and the switch rows.
    Selects,
    /// Text fields (the field treatment), number fields and the stepper.
    Fields,
    /// Path fields, color fields and keycaps.
    Paths,
    /// Option lists, plain (focused, a card hovered), with icons, disabled.
    Options,
    /// Selects open.
    Menus,
}

/// The controls frame's view: its Selects (entities, as a page holds them)
/// and the option list's focus.
struct ControlsSheet {
    frame: ControlsFrame,
    selects: Vec<gpui::Entity<crate::elements::select::Select>>,
    list_focus: gpui::FocusHandle,
}

impl ControlsSheet {
    /// The Selects each frame draws: `(id, value, groups, configure)`.
    fn new(frame: ControlsFrame, cx: &mut gpui::Context<Self>) -> Self {
        use crate::assets::icons;
        use crate::elements::select::{Leading, Search, Select, SelectGroup, SelectOption, SelectWidth};
        let tools = || {
            vec![
                SelectGroup::new(vec![SelectOption::new("Default ($EDITOR or vim)").detail("nvim")]),
                SelectGroup::new(vec![
                    SelectOption::new("Neovim").detail("nvim"),
                    SelectOption::new("Helix").detail("hx"),
                ])
                .heading("Terminal"),
                SelectGroup::new(vec![
                    SelectOption::new("Zed").leading(Leading::Icon(icons::COMMAND_LINE)),
                    SelectOption::new("Visual Studio Code").leading(Leading::Loading),
                ])
                .heading("Applications"),
                SelectGroup::new(vec![SelectOption::new("Browse…"), SelectOption::new("Other command…")])
                    .rule_before()
                    .pinned(),
            ]
        };
        let fonts = || {
            let family = |f: &str| SelectOption::new(f.to_string()).family(f.to_string());
            vec![
                SelectGroup::new(vec![family("Source Code Pro"), family("Geist Mono")]),
                SelectGroup::new(["Menlo", "Monaco", "SF Mono", "Courier New", "Andale Mono"].map(family).to_vec())
                    .rule_before(),
            ]
        };
        let make = |cx: &mut gpui::Context<Self>, id: &'static str, f: &dyn Fn(&mut Select, &mut gpui::Context<Select>)| {
            cx.new(|cx| {
                let mut s = Select::new(id, cx);
                f(&mut s, cx);
                s
            })
        };
        let selects = match frame {
            ControlsFrame::Selects => vec![
                make(cx, "settings-controls-select-rest", &|s, cx| {
                    s.set_groups(tools(), cx);
                    s.set_selected(Some(3), cx);
                }),
                make(cx, "settings-controls-select-hover", &|s, cx| {
                    s.set_groups(tools(), cx);
                    s.set_selected(Some(1), cx);
                }),
                make(cx, "settings-controls-select-pending", &|s, cx| {
                    s.set_groups(tools(), cx);
                    s.set_selected(Some(2), cx);
                    s.set_pending(true, cx);
                }),
                make(cx, "settings-controls-select-disabled", &|s, cx| {
                    s.set_groups(tools(), cx);
                    s.set_placeholder("None found", cx);
                    s.set_enabled(false, cx);
                }),
                make(cx, "settings-controls-select-error", &|s, cx| {
                    s.set_groups(fonts(), cx);
                    s.set_value(Some(SelectOption::new("Berkeley Mono")), cx);
                    s.set_invalid(true, cx);
                }),
                make(cx, "settings-controls-select-placeholder", &|s, cx| {
                    s.set_groups(tools(), cx);
                }),
            ],
            ControlsFrame::Fields | ControlsFrame::Paths | ControlsFrame::Options => Vec::new(),
            ControlsFrame::Menus => vec![
                make(cx, "settings-controls-menu-tools", &|s, cx| {
                    s.set_groups(tools(), cx);
                    s.set_selected(Some(3), cx);
                    s.set_menu_width(320.0, cx);
                }),
                make(cx, "settings-controls-menu-font", &|s, cx| {
                    s.set_groups(fonts(), cx);
                    s.set_selected(Some(0), cx);
                    s.set_value(Some(SelectOption::new("Source Code Pro").family("Source Code Pro")), cx);
                    s.set_search(Search::Always, "Search fonts", cx);
                    s.set_note(Some("Finding installed fonts…".into()), cx);
                }),
                make(cx, "settings-controls-menu-quiet", &|s, cx| {
                    s.set_groups(vec![SelectGroup::new(
                        ["Backlog", "To do", "In progress", "Review", "Done"].map(SelectOption::new).to_vec(),
                    )],
                    cx);
                    s.set_selected(Some(2), cx);
                    s.set_quiet(Some("settings-controls-table-row-0".into()), cx);
                    s.set_width(SelectWidth::Fixed(160.0), cx);
                }),
                make(cx, "settings-controls-menu-quiet-rest", &|s, cx| {
                    s.set_groups(vec![SelectGroup::new(
                        ["Backlog", "To do", "In progress", "Review", "Done"].map(SelectOption::new).to_vec(),
                    )],
                    cx);
                    s.set_selected(Some(4), cx);
                    s.set_quiet(Some("settings-controls-table-row-1".into()), cx);
                    s.set_width(SelectWidth::Fixed(160.0), cx);
                }),
            ],
        };
        ControlsSheet { frame, selects, list_focus: cx.focus_handle() }
    }

    /// Open the menus (`-menus`), or focus the option list (the states).
    fn settle(&mut self, window: &mut gpui::Window, cx: &mut gpui::Context<Self>) {
        match self.frame {
            ControlsFrame::Options => window.focus(&self.list_focus, cx),
            ControlsFrame::Selects | ControlsFrame::Fields | ControlsFrame::Paths => {}
            ControlsFrame::Menus => {
                for select in self.selects.iter().take(3) {
                    select.update(cx, |s, cx| s.open(window, cx));
                }
            }
        }
    }
}

impl gpui::Render for ControlsSheet {
    fn render(&mut self, _: &mut gpui::Window, cx: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use crate::assets::icons;
        use crate::elements::controls;
        use crate::elements::option_list::{option_list, OptionItem};
        use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
        use crate::views::settings_ui::{self as ui, control_w};
        use gpui::{div, InteractiveElement, IntoElement, ParentElement, Styled};
        let theme = *cx.global::<crate::theme::Theme>();
        let text = |s: &'static str| div().flex_1().min_w_0().truncate().child(s);
        let hint = |s: &'static str| div().flex_1().min_w_0().truncate().text_color(theme.form_hint).child(s);
        let row = |id: &'static str, label: &'static str| ui::row_inline(id, label, &theme);
        let page = |title: &'static str| ui::page("settings-controls", "Global", title, &theme);
        let s = &self.selects;
        let body = match self.frame {
            ControlsFrame::Selects => {
                let switch_row = |id: &'static str, label: &'static str, on: bool, focused: bool, disabled: bool| {
                    let group: gpui::SharedString = id.into();
                    let description = if disabled {
                        "Allow notifications for Shelbi in System Settings first."
                    } else {
                        "Waiting for input or a permission."
                    };
                    // Inert here: the frame holds no focus for each row.
                    controls::toggle_row(
                        id,
                        &self.list_focus,
                        true,
                        row(id, label)
                            .description(description)
                            .disabled(disabled)
                            .control(controls::settings_switch(format!("{id}-switch"), on, focused, Some(group), &theme)),
                        |_, _| {},
                    )
                };
                page("Select and switch")
                    .child(
                        ui::section("settings-controls-selects", &theme).title("Select").child(
                            ui::card("settings-controls-selects-card", &theme)
                                .child(row("settings-controls-r-rest", "At rest").description("An app with its icon.").control(s[0].clone()))
                                .child(row("settings-controls-r-hover", "Hovered").control(s[1].clone()))
                                .child(
                                    row("settings-controls-r-pending", "Pending")
                                        .description("A pick on its way to disk.")
                                        .control(s[2].clone()),
                                )
                                .child(
                                    row("settings-controls-r-disabled", "Disabled")
                                        .description("Install a diff tool to choose one.")
                                        .control(s[3].clone()),
                                )
                                .child(
                                    row("settings-controls-r-error", "Error")
                                        .error(Some("Berkeley Mono isn't installed. Shelbi uses Source Code Pro."))
                                        .control(s[4].clone()),
                                )
                                .child(row("settings-controls-r-placeholder", "Placeholder").control(s[5].clone())),
                        ),
                    )
                    .child(
                        ui::section("settings-controls-switches", &theme)
                            .title("Switch")
                            .description("The whole row toggles, and Space toggles it from the keyboard.")
                            .child(
                                ui::card("settings-controls-switch-card", &theme)
                                    .child(switch_row("settings-controls-sw-on", "On", true, false, false))
                                    .child(switch_row("settings-controls-sw-off", "Off", false, false, false))
                                    .child(switch_row("settings-controls-sw-focus", "Focused", true, true, false))
                                    .child(switch_row("settings-controls-sw-disabled", "Disabled", false, false, true)),
                            ),
                    )
                    .into_any_element()
            }
            ControlsFrame::Fields => {
                let icon_button = |id: &'static str, icon| controls::form_icon_button(id, icon, false, &theme);
                let w = |d: gpui::Div| d.w(px(control_w::TEXT));
                page("Text and number fields")
                    .child(
                        ui::section("settings-controls-fields", &theme).title("Text field").child(
                            ui::card("settings-controls-fields-card", &theme)
                                .child(row("settings-controls-f-rest", "Text").control(w(controls::field(text("Fix the flaky test"), false, &theme))))
                                .child(row("settings-controls-f-hint", "Placeholder").control(w(controls::field(hint("Branch to cut from"), false, &theme))))
                                .child(row("settings-controls-f-focus", "Focused").control(w(controls::field(text("main"), true, &theme))))
                                .child(
                                    row("settings-controls-f-mono", "Code")
                                        .description("Branch names, owner/repo, IDs and commands are monospace.")
                                        .control(w(controls::field(controls::mono(text("jlong/settings-redesign")), false, &theme))),
                                )
                                .child(
                                    row("settings-controls-f-error", "Error")
                                        .error(Some("Use letters, digits and dashes."))
                                        .control(w(controls::invalid_field(controls::mono(text("in progress")), false, &theme))),
                                )
                                .child(
                                    ui::row_stacked("settings-controls-f-area", "Multi-line", &theme).control(
                                        controls::field_area(
                                            div()
                                                .px(px(8.0))
                                                .py(px(6.0))
                                                .h(px(72.0))
                                                .type_style(Type::Base)
                                                .text_color(theme.form_text)
                                                .child("Follow the project's conventions. Run the fast checks before handing off."),
                                            false,
                                            &theme,
                                        )
                                        .w_full(),
                                    ),
                                ),
                        ),
                    )
                    .child(
                        ui::section("settings-controls-numbers", &theme).title("Number field and stepper").child(
                            ui::card("settings-controls-numbers-card", &theme)
                                .child(
                                    row("settings-controls-n-rest", "Interval")
                                        .description("↑ and ↓ step by 1, with ⇧ by 10.")
                                        .control(controls::number_field(text("30"), "sec", false, false, &theme)),
                                )
                                .child(row("settings-controls-n-focus", "Focused").control(controls::number_field(text("30"), "sec", true, false, &theme)))
                                .child(
                                    row("settings-controls-n-error", "Error")
                                        .error(Some("Use 1 to 3600 seconds."))
                                        .control(controls::number_field(text("0"), "sec", false, true, &theme)),
                                )
                                .child(row("settings-controls-n-stepper", "Size").control(controls::stepper(
                                    controls::number_field(text("14"), "pt", false, false, &theme),
                                    icon_button("settings-controls-n-down", icons::MINUS),
                                    icon_button("settings-controls-n-up", icons::PLUS),
                                ))),
                        ),
                    )
                    .into_any_element()
            }
            ControlsFrame::Paths => {
                let path = "/Users/jlong/Workspaces/shelbi/.shelbi/wt/charlie/target/debug/shelbi";
                let color = |id: &'static str, hex: u32, text: &'static str, focused: bool, invalid: bool| {
                    controls::color_field(
                        id,
                        (!invalid).then(|| gpui::rgb(hex).into()),
                        text,
                        &self.list_focus,
                        focused,
                        invalid,
                        &theme,
                    )
                };
                page("Path, color and keys")
                    .child(
                        ui::section("settings-controls-paths", &theme).title("Path field").child(
                            ui::card("settings-controls-paths-card", &theme)
                                .child(
                                    row("settings-controls-p-found", "Found")
                                        .description("Found on your login PATH unless you choose one.")
                                        .control(controls::path_field("settings-controls-p-found-field", Some("/opt/homebrew/bin/shelbi".into()), &theme)),
                                )
                                .child(
                                    row("settings-controls-p-chosen", "Chosen")
                                        .description("Cut in the middle, the whole path in a tooltip.")
                                        .control(
                                            controls::path_field("settings-controls-p-chosen-field", Some(path.into()), &theme)
                                                .on_reset("Use the one found automatically", |_, _, _| {}),
                                        ),
                                )
                                .child(row("settings-controls-p-missing", "Not found").control(controls::path_field("settings-controls-p-missing-field", None, &theme)))
                                .child(
                                    row("settings-controls-p-disabled", "Disabled")
                                        .control(controls::path_field("settings-controls-p-disabled-field", Some(path.into()), &theme).disabled(true)),
                                ),
                        ),
                    )
                    .child(
                        ui::section("settings-controls-colors", &theme).title("Color field").child(
                            ui::card("settings-controls-colors-card", &theme)
                                .child(row("settings-controls-c-rest", "Red").control(color("settings-controls-c-rest-field", 0xe04f52, "#E04F52", false, false)))
                                .child(row("settings-controls-c-focus", "Focused").control(color("settings-controls-c-focus-field", 0x62cdf6, "#62CDF6", true, false)))
                                .child(
                                    row("settings-controls-c-error", "Error")
                                        .error(Some("Use six hex digits, like #E04F52."))
                                        .control(color("settings-controls-c-error-field", 0, "#E04F5", false, true)),
                                ),
                        ),
                    )
                    .child(
                        ui::section("settings-controls-keys", &theme).title("Keycaps").child(
                            ui::card("settings-controls-keys-card", &theme)
                                .child(
                                    row("settings-controls-k-chords", "Command palette").control(
                                        controls::keycaps()
                                            .child(controls::keycap("settings-controls-k-1", Some("⌘P"), false, &theme))
                                            .child(controls::keycap("settings-controls-k-2", Some("⌃⇧P"), false, &theme)),
                                    ),
                                )
                                .child(
                                    row("settings-controls-k-recording", "Recording")
                                        .control(controls::keycaps().child(controls::keycap("settings-controls-k-3", None, true, &theme))),
                                )
                                .child(
                                    row("settings-controls-k-none", "Unbound")
                                        .control(controls::keycaps().child(controls::keycap("settings-controls-k-4", None, false, &theme))),
                                ),
                        ),
                    )
                    .into_any_element()
            }
            ControlsFrame::Options => {
                let option = |label: &'static str, description: &'static str| OptionItem::new(label).description(description);
                page("Option list")
                    .child(
                        ui::section("settings-controls-options", &theme)
                            .title("Plain")
                            .description("Focused, so the picked card wears the ring. The middle card is hovered.")
                            .child(
                                option_list(
                                    "settings-controls-o-plain",
                                    vec![
                                        option("Claude Code", "Runs the orchestrator in Claude Code."),
                                        option("Codex", "Runs the orchestrator in Codex."),
                                        option("Other", "A command you give."),
                                    ],
                                    0,
                                    &theme,
                                )
                                .focus(&self.list_focus),
                            ),
                    )
                    .child(
                        ui::section("settings-controls-options-icons", &theme).title("With icons").child(option_list(
                            "settings-controls-o-icons",
                            vec![
                                OptionItem::new("GitHub").description("Issues on the repository.").icon(icons::GITHUB),
                                OptionItem::new("Linear").description("Issues in a Linear team.").icon(icons::LINEAR),
                                OptionItem::new("Local board").description("Issues as files in this project.").icon(icons::FOLDER),
                            ],
                            1,
                            &theme,
                        )),
                    )
                    .child(
                        ui::section("settings-controls-options-disabled", &theme).title("Disabled").child(
                            option_list(
                                "settings-controls-o-disabled",
                                vec![option("Git repository", "Docs live in the repository."), option("This Mac", "Docs live in Shelbi's home.")],
                                0,
                                &theme,
                            )
                            .disabled(true),
                        ),
                    )
                    .into_any_element()
            }
            ControlsFrame::Menus => {
                let table_row = |ix: usize, name: &'static str, select: gpui::AnyElement| {
                    let id = gpui::SharedString::from(format!("settings-controls-table-row-{ix}"));
                    div()
                        .id(id.clone())
                        .group(id)
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(16.0))
                        .h(px(44.0))
                        .px(px(16.0))
                        .child(div().w(px(200.0)).type_style(Type::BaseMedium).text_color(theme.text_loud).child(name))
                        .child(select)
                };
                let new_status = style::content_button(
                    "settings-controls-new",
                    ButtonContent::label("New status").left(icons::PLUS),
                    ButtonKind::Secondary,
                    ButtonSize::Small,
                    false,
                    &theme,
                );
                page("Select menus")
                    .child(
                        ui::section("settings-controls-menus", &theme).title("Open").child(
                            div()
                                .flex()
                                .flex_row()
                                .items_start()
                                .gap(px(40.0))
                                .h(px(380.0))
                                .child(div().w(px(360.0)).child(s[0].clone()))
                                .child(div().w(px(260.0)).child(s[1].clone())),
                        ),
                    )
                    .child(
                        ui::section("settings-controls-quiet", &theme)
                            .title("Quiet, in a table")
                            .description("No fill or chevron at rest; the full control while open.")
                            .action(new_status)
                            .child(
                                ui::card("settings-controls-table", &theme)
                                    .child(table_row(1, "At rest", s[3].clone().into_any_element()))
                                    .child(table_row(0, "Open", s[2].clone().into_any_element())),
                            ),
                    )
                    .into_any_element()
            }
        };
        div().size_full().bg(theme.canvas).child(body)
    }
}

impl Run {
    /// The Settings redesign's control set (`state-settings-controls*`, see
    /// [`CONTROLS_FRAMES`]), each frame in a window the main area's size.
    fn settings_controls(&mut self) {
        for (screen, frame, w, h) in CONTROLS_FRAMES {
            crate::theme::motion::reset_pointers();
            // Held hovered: a Select's trigger and an option card.
            crate::theme::motion::hold_pointer("settings-controls-select-hover-button", false);
            crate::theme::motion::hold_pointer("settings-controls-o-plain-1", false);
            let handle = self
                .cx
                .open_offscreen_window(size(px(w), px(h)), move |_, cx| cx.new(|cx| ControlsSheet::new(frame, cx)))
                .expect("open the offscreen window");
            handle
                .update(&mut self.cx, |sheet, window, cx| sheet.settle(window, cx))
                .expect("settle the sheet");
            let window: AnyWindowHandle = handle.into();
            for _ in 0..3 {
                self.cx.run_until_parked();
                self.cx
                    .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
            let image = self.cx.capture_screenshot(window).expect("render to image");
            let image = if self.native || image.width() == w as u32 {
                image
            } else {
                let height = image.height() * w as u32 / image.width();
                image::imageops::resize(&image, w as u32, height, image::imageops::FilterType::Triangle)
            };
            let path = self.out.join(format!("{screen}-{}.png", self.theme));
            image.save(&path).expect("save the frame");
            println!("saved {} ({}x{})", path.display(), image.width(), image.height());
            self.cx
                .update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            self.cx.run_until_parked();
        }
        crate::theme::motion::reset_pointers();
    }
}

// ---- sessions -------------------------------------------------------------

/// A terminal screen drawn for a size: `(cols, rows)` to the bytes a session
/// would have written.
type Screen = Arc<dyn Fn(u16, u16) -> String + Send + Sync>;

/// A fake session's input side: each resize the pane asks for becomes the
/// session's own resize, then the screen redrawn at that size.
struct ScreenIo {
    tx: UnboundedSender<SessionEvent>,
    screen: Screen,
    last: Mutex<Option<Size>>,
}

impl SessionIo for ScreenIo {
    fn input(&self, _bytes: Vec<u8>) {}
    fn paste(&self, _text: String, _bracketed: bool) {}
    fn resize(&self, size: Size) {
        let mut last = self.last.lock().unwrap();
        if *last == Some(size) {
            return;
        }
        *last = Some(size);
        let _ = self.tx.unbounded_send(SessionEvent::Resized {
            seq: 0,
            cols: size.cols,
            rows: size.rows,
        });
        let _ = self.tx.unbounded_send(SessionEvent::Output {
            seq: 0,
            data: redraw(&self.screen, size.cols, size.rows),
        });
    }
}

/// Clear the screen and scrollback, home the cursor, draw `screen`, hide
/// the cursor (the mockups draw none).
fn redraw(screen: &Screen, cols: u16, rows: u16) -> Vec<u8> {
    format!("\x1b[0m\x1b[H\x1b[2J\x1b[3J{}\x1b[?25l", screen(cols, rows)).into_bytes()
}

/// Sessions by discovery name: the idle ones answer idle, the rest attach
/// and draw their screen (an empty one when the mockups show none).
#[derive(Default)]
struct Sessions {
    idle: Vec<String>,
    screens: Vec<(String, Screen)>,
    /// A screen one scene draws in place of the fixture's (the task pane's
    /// alpha, mid-task).
    over: Mutex<Vec<(String, Screen)>>,
}

impl SessionConnector for Sessions {
    fn connect(&self, project: &str, target: &SessionRef, _retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        let name = app_session::discovery_name(project, target);
        if self.idle.contains(&name) {
            return Err(ConnectFailure::Idle(IdleInfo {
                name: target.workspace().unwrap_or_default().into(),
                machine: "hub".into(),
                branch: None,
            }));
        }
        let over = self.over.lock().unwrap().iter().find(|(n, _)| *n == name).map(|(_, s)| s.clone());
        let screen = over
            .or_else(|| self.screens.iter().find(|(n, _)| *n == name).map(|(_, s)| s.clone()))
            .unwrap_or_else(|| Arc::new(|_, _| String::new()));
        Ok(attach(name, screen))
    }
}

/// A fake session attached: `screen` drawn at its size, redrawn at each
/// size the pane asks for.
fn attach(name: String, screen: Screen) -> Connected {
    {
        let size = Size::new(120, 40);
        let (tx, rx) = unbounded();
        tx.unbounded_send(SessionEvent::Resync {
            seq: 0,
            replay: redraw(&screen, size.cols, size.rows),
        })
        .unwrap();
        Connected {
            link: Box::new(ScreenIo {
                tx,
                screen,
                last: Mutex::new(Some(size)),
            }),
            events: rx,
            size,
            name,
            cwd: None,
        }
    }
}

/// The split panes' facts and sessions: each pane a shell at its prompt
/// after a test run (`sp-desktop-panes`).
struct VisualPanes;

impl crate::panes::PaneEnv for VisualPanes {
    fn facts(&self, _project: &str) -> Result<crate::panes::PaneFacts, String> {
        use shelbi_app::panes::facts::{EditorFact, MenuFacts};
        Ok(crate::panes::PaneFacts {
            menu: MenuFacts {
                has_project: true,
                shell: Some("zsh".into()),
                editor: EditorFact {
                    detail: "Neovim".into(),
                    available: shelbi_app::panes::launch::Availability::Ready,
                },
                runners: Vec::new(),
                agents: Vec::new(),
            },
            home: "/Users/john".into(),
            checkout: Some("/Users/john/Workspaces/shelbi".into()),
        })
    }

    fn workspace_place(&self, _project: &str, ws: &str) -> Result<shelbi_app::panes::WorkspacePlace, String> {
        Ok(shelbi_app::panes::WorkspacePlace { dir: worktree(ws).into(), machine: None })
    }

    fn machine_host(&self, _project: &str, _machine: &str) -> Option<String> {
        None
    }

    fn link(
        &self,
        project: &str,
        id: &shelbi_app::panes::PaneId,
        launch: &shelbi_app::panes::PaneLaunch,
        _size: shelbi_app::session::GridSize,
        _spawn: bool,
    ) -> crate::panes::PaneLink {
        crate::panes::PaneLink {
            connector: Arc::new(ShellPane {
                name: app_session::pane_session_name(project, id),
                dir: launch.dir.to_string_lossy().into_owned(),
            }),
            end: Arc::new(|| Ok(())),
            end_in_background: false,
        }
    }

    fn probe(
        &self,
        _project: &str,
        _id: &shelbi_app::panes::PaneId,
        _on: Option<&str>,
    ) -> Result<crate::panes::store::Found, String> {
        Err("the visual check restores no panes".into())
    }

    fn activity(
        &self,
        _project: &str,
        _id: &shelbi_app::panes::PaneId,
        _on: Option<&str>,
    ) -> shelbi_app::session::PaneActivity {
        shelbi_app::session::PaneActivity::Unknown
    }

    fn layout_path(&self, _key: &shelbi_app::source::ProjectKey) -> Option<PathBuf> {
        None
    }
}

struct ShellPane {
    name: String,
    dir: String,
}

impl SessionConnector for ShellPane {
    fn connect(&self, _project: &str, _target: &SessionRef, _retry: RetryPolicy) -> Result<Connected, ConnectFailure> {
        // As a prompt says it (`~` for the home folder).
        let at = match self.dir.find("/Workspaces/") {
            Some(home) => format!("~{}", &self.dir[home..]),
            None => self.dir.clone(),
        };
        Ok(attach(self.name.clone(), Arc::new(move |_, _| shell_pane_screen(&at))))
    }
}

/// A shell pane: a test run finished, back at the prompt.
fn shell_pane_screen(at: &str) -> String {
    let prompt = paint(GREEN, &format!("{at} ❯"));
    lines(&[
        format!("{prompt} cargo test -p shelbi-app panes"),
        paint(DIM, "    Finished `test` profile in 4.21s"),
        "running 48 tests".into(),
        format!("test result: {}. 48 passed; 0 failed", paint(GREEN, "ok")),
        String::new(),
        prompt,
    ])
}

impl Relauncher for Sessions {
    fn relaunch(&self, _target: &SessionRef, _reopen: bool) -> Result<(), String> {
        Ok(())
    }
}

// ---- the daemon -----------------------------------------------------------

struct Ops;

/// A worktree under the mockups' checkout (`~/Workspaces/shelbi`), so the
/// panels abbreviate it as they do there.
fn worktree(name: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/Users/me".into());
    format!("{home}/Workspaces/shelbi/.shelbi/wt/{name}")
}

const UMBRELLA_TITLE: &str = "Desktop application (umbrella)";
const UMBRELLA_BODY: &str = "Build a native desktop client for Shelbi. This should share state with the TUI \
through a persistent daemon running in the background. Use Alacritty for the terminal. Use GPUI for the \
interface. Don’t stop until every view matches the TUI and the reviews pass.\n\n## Acceptance criteria\n\n\
- [x] Native sidebar and project navigation\n- [x] Terminal rendering, selection, search, and keyboard input\n\
- [x] Issues board and task details\n- [x] Workspace and review views with live sessions\n\
- [ ] Final visual review and packaging\n";

impl ReviewOps for Ops {
    fn resolve(&self, _project: &str, _task: &str) -> Result<ReviewTarget, String> {
        Ok(ReviewTarget::Serving(Box::new(review_info())))
    }
    fn session_op(&self, _project: &str, _task: &str, _op: ReviewSessionOp) -> Result<(), String> {
        Ok(())
    }
    fn open_url(&self, _url: &str) -> Result<(), String> {
        Ok(())
    }
    fn reveal(&self, _path: &str) -> Result<(), String> {
        Ok(())
    }

    fn shell_op(&self, _project: &str, _slot: &str, _op: shelbi_app::WorkspaceSessionOp) -> Result<(), String> {
        Ok(())
    }
}

impl WorkspaceOps for Ops {
    fn details(&self, _project: &str, workspace: &str) -> Result<WorkspaceDetailsInfo, String> {
        Ok(if workspace == "alpha" {
            WorkspaceDetailsInfo {
                remote_address: None,
                task: Some(("desktop-app".into(), UMBRELLA_TITLE.into())),
                body: UMBRELLA_BODY.into(),
                branch: Some("jlong/desktop-app".into()),
                worktree: worktree(workspace),
                editor_name: "Vi".into(),
                apps: Default::default(),
                pr: None,
            }
        } else {
            WorkspaceDetailsInfo {
                branch: Some("main".into()),
                worktree: worktree(workspace),
                editor_name: "Vi".into(),
                apps: Default::default(),
                ..WorkspaceDetailsInfo::default()
            }
        })
    }
    fn session_op(&self, _project: &str, _workspace: &str, _op: WorkspaceSessionOp) -> Result<(), String> {
        Ok(())
    }
    fn reveal(&self, _path: &str) -> Result<(), String> {
        Ok(())
    }
}

fn review_info() -> ReviewInfo {
    ReviewInfo {
        task_id: "desktop-app".into(),
        slot: "review".into(),
        title: UMBRELLA_TITLE.into(),
        body: UMBRELLA_BODY.into(),
        worktree: worktree("review"),
        editor_name: "Vi".into(),
        apps: Default::default(),
        review_url: Some("http://localhost:4101".into()),
        review_path: None,
        has_health_check: true,
        remote_machine: None,
        // State=Review's PR row: `PR #1234` and a green dot.
        pr: Some(shelbi_core::IssuePr {
            state: Some(shelbi_core::PrState::Open),
            ci: Some(shelbi_core::PrCi::Passing),
            ..shelbi_core::IssuePr::new(1234, Some("https://github.com/acme/shelbi/pull/1234".into()))
        }),
        branch: Some("jlong/desktop-app".into()),
    }
}

// ---- the sidebar ----------------------------------------------------------

fn review_row(id: &str, title: &str, branch: &str, state: ReviewState) -> ReviewRow {
    ReviewRow {
        task_id: id.into(),
        title: title.into(),
        branch: branch.into(),
        location: None,
        workspace: (state == ReviewState::Serving).then(|| "review".into()),
        state,
        // The mockups number every review #401.
        number: Some(401),
        pr: None,
        review_path: None,
        result: None,
    }
}

fn workspace_row(name: &str, task: Option<&str>, badge: WorkspaceBadge) -> WorkspaceRow {
    WorkspaceRow {
        name: name.into(),
        machine: "hub".into(),
        is_remote: false,
        current_task: task.map(str::to_string),
        agent: task.map(|_| "developer".into()),
        badge,
        pause_reason: None,
        pause_detail: None,
        waiting_on: None,
    }
}

/// The mockups' sidebar: one review ready, three queued, four workspaces,
/// Zen Mode on.
fn sidebar_model() -> SidebarModel {
    let mut m = SidebarModel::skeleton(PROJECT);
    m.project_label = "My project".into();
    m.reviews = vec![
        review_row("desktop-app", UMBRELLA_TITLE, "jlong/desktop-app", ReviewState::Serving),
        review_row("session-reconnect", "Session reconnect", "jlong/session-reconnect", ReviewState::Pending),
        review_row("fix-sidebar-collapse", "Fix sidebar collapse state", "jlong/fix-sidebar-collapse", ReviewState::Pending),
        review_row("session-reconnect-2", "Session reconnect", "jlong/session-reconnect", ReviewState::Pending),
    ];
    m.workspaces = vec![
        workspace_row("alpha", Some("desktop-app"), WorkspaceBadge::Working),
        workspace_row("bravo", None, WorkspaceBadge::Idle),
        workspace_row("charlie", Some("retry-agent"), WorkspaceBadge::AwaitingInput),
        workspace_row("delta", None, WorkspaceBadge::Idle),
    ];
    m.zen_mode = shelbi_state::ZenModeState::On;
    m.board_loading = false;
    m
}

/// The sidebar with alpha stopped at its weekly limit, its label as the
/// model draws it (`limit-row-hides-name`): at the default width the name
/// stays whole and the label gives way. echo-integration's long name
/// beside a runner's long pause reason checks the same for any label.
fn limit_reached_model() -> SidebarModel {
    let mut m = sidebar_model();
    let detail = shelbi_state::PauseDetail {
        limit: Some("weekly".into()),
        resets: Some("11pm (America/New_York)".into()),
        continues_automatically: true,
    };
    if let Some(row) = m.workspaces.iter_mut().find(|w| w.name == "alpha") {
        row.badge = WorkspaceBadge::LimitReached;
        row.pause_reason = Some(shelbi_app::view::limit_pause_label(&detail));
        row.pause_detail = Some(shelbi_app::view::limit_pause_sentence(&detail));
    }
    let mut paused = workspace_row("echo-integration", Some("retry-agent"), WorkspaceBadge::Paused);
    paused.pause_reason = Some("Unexpected provider state".into());
    m.workspaces.push(paused);
    m
}

/// The sidebar with its workspaces on two machines (Figma's Multiple frame,
/// 2679:36984): the hub's, and devbox's under a header of its own.
fn two_machines_model() -> SidebarModel {
    let mut m = sidebar_model();
    for name in ["echo", "foxtrot"] {
        let mut row = workspace_row(name, None, WorkspaceBadge::Idle);
        row.machine = "devbox".into();
        row.is_remote = true;
        m.workspaces.push(row);
    }
    m
}

/// The sidebar with charlie idle: the Workspace idle frame's charlie.
fn idle_charlie_model() -> SidebarModel {
    let mut m = sidebar_model();
    if let Some(row) = m.workspaces.iter_mut().find(|w| w.name == "charlie") {
        *row = workspace_row("charlie", None, WorkspaceBadge::Idle);
    }
    m
}

// ---- the terminals --------------------------------------------------------

const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const GREEN: &str = "\x1b[32m";
const RED: &str = "\x1b[31m";
const CYAN: &str = "\x1b[36m";
const OFF: &str = "\x1b[0m";

fn paint(sgr: &str, text: &str) -> String {
    format!("{sgr}{text}{OFF}")
}

/// `text` on row `row` (1-based; past the bottom clamps to the last row).
fn at_row(row: u16, text: &str) -> String {
    format!("\x1b[{row};1H\x1b[2K{text}")
}

/// `text` on row `row`, ending at the last column.
fn at_row_right(row: u16, cols: u16, text: &str) -> String {
    let col = cols.saturating_sub(text.chars().count() as u16) + 1;
    format!("\x1b[{row};{col}H{}", paint(DIM, text))
}

fn rule(width: u16) -> String {
    paint(DIM, &"─".repeat(width as usize))
}

fn lines(lines: &[String]) -> String {
    lines.join("\r\n")
}

/// The Orchestrator mockup: Codex's header box, the dispatch log, its
/// composer and footer on the last four rows.
fn orchestrator_screen(cols: u16, rows: u16) -> String {
    const INNER: usize = 55;
    let boxed = |text: &str, style: &str| {
        let pad = INNER.saturating_sub(text.chars().count() + 1);
        format!("{DIM}│{OFF} {}{}{DIM}│{OFF}", paint(style, text), " ".repeat(pad))
    };
    let body = lines(&[
        paint(DIM, &format!("╭{}╮", "─".repeat(INNER))),
        boxed(">_ OpenAI Codex", BOLD),
        boxed("model:     gpt-5.3-codex", ""),
        boxed("directory: ~/Workspaces/my-project", ""),
        boxed("", ""),
        paint(DIM, &format!("╰{}╯", "─".repeat(INNER))),
        String::new(),
        paint(BOLD, "› Take the next ready issues and get them moving."),
        String::new(),
        "• I’ll check the board and available workspaces, then dispatch the ready work.".into(),
        String::new(),
        "• Ran shelbi issue list --project shelbi".into(),
        paint(DIM, "  └ 3 ready issues · 2 available developer workspaces"),
        String::new(),
        "• Ran shelbi workspace list".into(),
        paint(DIM, "  └ alpha    hub    idle"),
        paint(DIM, "    bravo    hub    idle"),
        paint(DIM, "    charlie  hub    idle"),
        String::new(),
        "• Dispatched two issues:".into(),
        paint(GREEN, "  • alpha: Desktop application"),
        paint(GREEN, "  • bravo: Session reconnect"),
        String::new(),
        "  Both agents are running in isolated worktrees. I’ll follow their progress and".into(),
        "  bring completed work into review when it’s ready.".into(),
        String::new(),
        String::new(),
        paint(CYAN, "• alpha completed its work. The desktop application is ready for review."),
        paint(DIM, "  Open it from Ready for Review in the sidebar."),
    ]);
    let footer = [
        at_row(rows - 3, &rule(cols)),
        at_row(rows - 2, &paint(DIM, "› Ask Shelbi to do anything")),
        at_row(rows - 1, &rule(cols)),
        at_row(rows, &paint(DIM, "? for shortcuts")),
        at_row_right(rows, cols, "100% context left"),
    ];
    body + &footer.concat()
}

/// The Workspace mockup: alpha's agent adding project switching, still
/// working.
fn workspace_screen(_cols: u16, rows: u16) -> String {
    let bullet = |text: &str| format!("• {text}");
    let body = lines(&[
        paint(BOLD, "› Add project switching to the desktop app."),
        String::new(),
        bullet("I’ll inspect the project catalog and the window’s navigation flow."),
        String::new(),
        bullet("Explored"),
        paint(DIM, "  └ Read projects.rs, app.rs, sidebar.rs"),
        paint(DIM, "    Search SwitchTo in desktop/src"),
        String::new(),
        bullet("The project picker already knows about loaded and unloaded projects."),
        "  I’m wiring the selected project into the current window and preserving its".into(),
        "  sidebar state so the transition stays consistent.".into(),
        String::new(),
        bullet("Edited desktop/src/app.rs (+48 -12)"),
        paint(GREEN, "  + route the selected project through the existing window model"),
        paint(GREEN, "  + refresh the sidebar and reconnect the orchestrator session"),
        paint(RED, "  - always create a second project window"),
        String::new(),
        bullet("Running cargo test --manifest-path desktop/Cargo.toml"),
        paint(DIM, "  └ test projects::tests::switch_project ... ok"),
        paint(DIM, "    test app::tests::restores_sidebar_selection ... ok"),
    ]);
    body + &at_row(rows.saturating_sub(3), &paint(DIM, "• Working…  (esc to interrupt)"))
}

/// The Review mockup: Claude Code's verification of the umbrella.
fn reviewer_screen(cols: u16, rows: u16) -> String {
    let body = lines(&[
        paint(BOLD, "✻ Welcome to Claude Code"),
        String::new(),
        "❯ Review jlong/desktop-app against its acceptance criteria.".into(),
        String::new(),
        "● I’ve checked the desktop app and its shared state integration.".into(),
        String::new(),
        paint(BOLD, "  Verification"),
        paint(GREEN, "  ✓ Desktop build, tests, and clippy pass"),
        paint(GREEN, "  ✓ The main workspace checks pass"),
        paint(GREEN, "  ✓ Orchestrator, Issues, Activity, and Machines render correctly"),
        paint(GREEN, "  ✓ Workspace and review terminals attach and reconnect"),
        String::new(),
        "● The preview is running at http://localhost:4101.".into(),
        "  Open the browser to check the app, or View Diff to inspect the changes.".into(),
        String::new(),
        paint(CYAN, "  Ready for your review."),
    ]);
    let width = cols.min(102);
    let footer = [
        at_row(rows - 3, &rule(width)),
        at_row(rows - 2, "❯ "),
        at_row(rows - 1, &rule(width)),
        at_row(rows, &paint(DIM, "? for shortcuts")),
    ];
    body + &footer.concat()
}

fn sessions() -> Arc<Sessions> {
    let name = |s: &str| format!("{PROJECT}/{s}");
    Arc::new(Sessions {
        idle: vec![name("ws/charlie"), name("ws/bravo"), name("ws/delta")],
        screens: vec![
            (name("orch"), Arc::new(orchestrator_screen) as Screen),
            (name("ws/alpha"), Arc::new(workspace_screen)),
            (name("ws/review"), Arc::new(reviewer_screen)),
        ],
        over: Mutex::new(Vec::new()),
    })
}

/// The In progress task pane's agent (Figma 2570:10612, 2570:10623): the
/// request, the tool calls, the running status and the composer, as Claude
/// Code draws them. The frame's output is an example; this is the fake
/// session's screen, drawn by the real terminal.
fn pane_session_screen(_cols: u16, rows: u16) -> String {
    let body = lines(&[
        paint(BOLD, "❯ Keep the active workspace when reconnecting."),
        String::new(),
        paint(DIM, "● I’ll preserve the session and retry the attachment."),
        String::new(),
        paint(BOLD, "● Read(crates/shelbi-app/src/session/reconnect.rs)"),
        paint(DIM, "  ⎿  Read 148 lines"),
        paint(BOLD, "● Update(crates/shelbi-app/src/session/reconnect.rs)"),
        paint(GREEN, "  ⎿  Added 18 lines, removed 4 lines"),
        String::new(),
        paint(BOLD, "● Bash(cargo test -p shelbi-app reconnect)"),
        paint(DIM, "  ⎿  Running…"),
    ]);
    let footer = [
        at_row(rows - 1, &paint("\x1b[91m", "✻ Running tests…  32s  ·  esc to interrupt")),
        at_row(rows, &paint(DIM, "❯ Send a message…")),
    ];
    body + &footer.concat()
}

// ---- the run --------------------------------------------------------------

struct Run {
    cx: VisualTestAppContext,
    now: Rc<Cell<Instant>>,
    sessions: Arc<Sessions>,
    out: PathBuf,
    theme: &'static str,
    native: bool,
    /// `--2x` found no Retina display (said once; not looked for again).
    warned: bool,
    failures: usize,
    /// The sidebar model the next window opens with.
    sidebar: SidebarModel,
    /// The next window's height ([`HEIGHT`] but for the Workflow Form).
    height: u32,
}

/// Run it for `theme`, saving `<screen>-<theme>.png` under `out`; exits
/// non-zero if a check failed.
pub fn run(out: PathBuf, theme: &'static str, native: bool) -> ! {
    std::fs::create_dir_all(&out).expect("create the output directory");
    // Cleaned up however the run ends, its daemons stopped by its own pid
    // file (`visual_sandbox`).
    let sandbox = crate::visual_sandbox::Sandbox::create("shbfig");
    let home = sandbox.path().to_path_buf();
    let now = pinned_now();
    write_fixtures(&home, now);
    crate::views::activity::pin_clock(now);
    crate::views::machines::stub_reachability(shelbi_core::Reachability::Reachable);

    let platform = gpui_platform::current_platform(false);
    let mut cx = VisualTestAppContext::with_asset_source(platform, Arc::new(crate::assets::Assets));
    cx.update(|cx| {
        crate::visual_theme::install_theme(cx);
        crate::assets::load_fonts(cx);
        crate::elements::terminal::TerminalSettings::init(cx);
        cx.set_global(crate::panes::TestPanes(Arc::new(VisualPanes)));
        // No scene reads this machine's tailnet; the `*-tailnet*` ones stage it.
        cx.set_global(crate::platform::launch::StagedPeers(Arc::new(Vec::new)));
        let entry = |name: &str, label: &str| crate::projects::ProjectEntry {
            name: name.into(),
            label: label.into(),
        };
        cx.set_global(crate::projects::Catalog::with(
            vec![
                entry(PROJECT, "My project"),
                entry("shelbi", "Shelbi"),
                entry("contextstore", "ContextStore"),
                entry("32pixels", "32pixels"),
            ],
            Vec::new(),
        ));
    });
    let mut run = Run {
        cx,
        now: Rc::new(Cell::new(Instant::now())),
        sessions: sessions(),
        out,
        theme,
        native,
        warned: false,
        failures: 0,
        sidebar: sidebar_model(),
        height: HEIGHT,
    };
    run.all();
    drop(sandbox);
    println!(
        "\n{} check(s) failed; {theme} frames saved under {}",
        run.failures,
        run.out.display()
    );
    std::process::exit(if run.failures == 0 { 0 } else { 1 })
}

impl Run {
    /// A fresh window on the fixture project.
    fn open(&mut self) -> WindowHandle<ShelbiWindow> {
        // A pressed button in the last window must not stay pressed here.
        crate::theme::motion::reset_pointers();
        let retina = if self.native && !self.warned { self.open_on_retina() } else { None };
        if self.native && retina.is_none() && !self.warned {
            self.warned = true;
            println!("      --2x: no display draws at 2x; frames come at the main display's scale");
        }
        let handle = match retina {
            Some(handle) => handle,
            None => {
                let root = self.root();
                self.cx
                    .open_offscreen_window(size(px(WIDTH as f32), px(self.height as f32)), root)
                    .expect("open the offscreen window")
            }
        };
        self.settle(handle);
        handle
    }

    /// `--2x`: a window on the first display whose backing scale is 2 (it
    /// shows there while it renders, above other windows, without taking
    /// focus), or `None` when no display is Retina.
    fn open_on_retina(&mut self) -> Option<WindowHandle<ShelbiWindow>> {
        for display in self.cx.update(|cx| cx.displays()) {
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds {
                    origin: display.bounds().origin,
                    size: size(px(WIDTH as f32), px(self.height as f32)),
                })),
                display_id: Some(display.id()),
                kind: WindowKind::PopUp,
                focus: false,
                show: true,
                ..Default::default()
            };
            let root = self.root();
            let Ok(handle) = self.cx.update(|cx| cx.open_window(options, root)) else {
                continue;
            };
            let window: AnyWindowHandle = handle.into();
            // The backing scale lands with the first draw on its display.
            self.settle(handle);
            let scale = self.cx.update_window(window, |_, w, _| w.scale_factor()).unwrap_or(1.0);
            if scale >= 2.0 {
                return Some(handle);
            }
            let _ = self.cx.update_window(window, |_, w, _| w.remove_window());
        }
        None
    }

    /// The window's root: the real shell over the fixture sidebar, the fake
    /// daemon and sessions, on the run's clock.
    fn root(&self) -> impl FnOnce(&mut gpui::Window, &mut gpui::App) -> gpui::Entity<ShelbiWindow> + 'static {
        let sessions = self.sessions.clone();
        let now = self.now.clone();
        let model = self.sidebar.clone();
        move |window, cx| {
            let session_deps = {
                let sessions = sessions.clone();
                Rc::new(move || SessionDeps {
                    connector: sessions.clone(),
                    relauncher: sessions.clone(),
                    retry: RetryPolicy::default(),
                    reconnect: ReconnectPolicy::default(),
                    clock: Rc::new(Instant::now),
                })
            };
            let review = {
                let d = session_deps.clone();
                ReviewDeps {
                    ops: Arc::new(Ops),
                    sessions: Rc::new(move |_task| d()),
                    diff: DiffDeps::canned(crate::views::diff_view::canned::SAMPLE_PATCH, Arc::default()),
                }
            };
            let workspace = WorkspaceDeps {
                ops: Arc::new(Ops),
                sessions: session_deps.clone(),
                diff: DiffDeps::canned(crate::views::diff_view::canned::SAMPLE_PATCH, Arc::default()),
            };
            cx.new(|cx| {
                ShelbiWindow::figma(
                    PROJECT,
                    model,
                    review,
                    workspace,
                    session_deps,
                    Rc::new(move || now.get()),
                    window,
                    cx,
                )
            })
        }
    }

    fn perform(&mut self, handle: WindowHandle<ShelbiWindow>, call: HostCall) {
        handle
            .update(&mut self.cx, |w, window, cx| w.bench_perform(call, window, cx))
            .unwrap();
    }

    /// Show `view` as a click on its sidebar row does: the row selected,
    /// then the view.
    fn click(&mut self, handle: WindowHandle<ShelbiWindow>, view: View) {
        let target = match &view {
            View::Session(name) if name != "orch" => SidebarTarget::Workspace(name.clone()),
            _ => SidebarTarget::View(view.clone()),
        };
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_select_target(&target, cx))
            .unwrap();
        self.perform(handle, HostCall::ShowView(view));
    }

    /// Let background work land, move the transitions' clock past any slide
    /// or fade, and repaint.
    fn settle(&mut self, handle: WindowHandle<ShelbiWindow>) {
        let window: AnyWindowHandle = handle.into();
        for _ in 0..3 {
            for _ in 0..10 {
                self.cx.run_until_parked();
                std::thread::sleep(Duration::from_millis(10));
            }
            // The views' poll timers don't run under the offscreen
            // dispatcher: drain their reads by hand.
            let (issues, activity, machines) = self.views(handle);
            if let Some(v) = issues {
                v.update(&mut self.cx, |v, cx| v.poll(cx));
            }
            if let Some(v) = activity {
                v.update(&mut self.cx, |v, cx| v.poll(cx));
            }
            if let Some(v) = machines {
                v.update(&mut self.cx, |v, cx| v.poll(cx));
            }
            let changelog = handle.update(&mut self.cx, |w, _, _| w.offscreen_changelog()).unwrap();
            if let Some(v) = changelog {
                v.update(&mut self.cx, |v, cx| v.poll(cx));
            }
            let jobs = handle.update(&mut self.cx, |w, _, cx| w.offscreen_jobs(cx)).unwrap();
            if let Some(v) = jobs {
                v.update(&mut self.cx, |v, cx| v.panel().clone().update(cx, |p, cx| p.poll(cx)));
            }
            let job_panel = handle.update(&mut self.cx, |w, _, _| w.offscreen_job_panel()).unwrap();
            if let Some(p) = job_panel {
                p.update(&mut self.cx, |p, cx| p.poll(cx));
            }
            let reminders = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap();
            if let Some(v) = reminders {
                v.update(&mut self.cx, |v, cx| v.poll(cx));
            }
            // Settings ▸ Terminal's preview reports its new size after a
            // debounce (its first frame is drawn before the page knows its
            // width, beside the sections or over them): report it now.
            let settings = handle.update(&mut self.cx, |w, _, _| w.offscreen_settings()).unwrap();
            if let Some(v) = settings {
                let pane = v.read_with(&self.cx, |v, _| v.preview());
                pane.update(&mut self.cx, |p, _| p.offscreen_flush_resize());
            }
            self.now.set(self.now.get() + Duration::from_secs(1));
            self.cx
                .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
        self.cx.run_until_parked();
    }

    /// Settle until `done` or the deadline.
    fn wait(
        &mut self,
        handle: WindowHandle<ShelbiWindow>,
        deadline: Duration,
        mut done: impl FnMut(&mut VisualTestAppContext) -> bool,
    ) -> bool {
        let start = Instant::now();
        while start.elapsed() < deadline {
            self.settle(handle);
            if done(&mut self.cx) {
                return true;
            }
        }
        false
    }

    fn expect(&mut self, name: &str, ok: bool) {
        println!("{}  {name}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            self.failures += 1;
        }
    }

    /// Split panes (`sp-desktop-panes`; no Figma frame draws them yet, so
    /// checked by eye against the plan's wireframes, 9.1):
    ///
    /// - `panes-one`: the chat in a tab that split and closed back to one
    ///   pane, which must be `panes-unsplit`'s pixels exactly (checked; the
    ///   chat in a tab that never split, as `orchestrator` draws it);
    /// - `panes-load-menu`: just split, the load menu over the new pane;
    /// - `panes-choosing`: the menu gone, the pane's placeholder;
    /// - `panes-two`: a shell beside the chat, focused: it alone is on the
    ///   canvas;
    /// - `panes-three`: a second shell below it, focused, the first on the
    ///   sidebar's color with the chat;
    /// - `panes-zoomed`: that shell zoomed, its chip at its top right;
    /// - `panes-page-orchestrator`, `panes-page-issues`, `panes-page-back`:
    ///   the chat with a shell beside it, Issues without it, and the chat
    ///   again (`splits-per-page`);
    /// - `panes-workspace-idle`, `panes-workspace-shell`: an idle workspace's
    ///   page, and the shell its Shell button opens beside it.
    ///
    /// `SHELBI_VISUAL_ONLY=panes` renders just these.
    fn split_panes(&mut self, orch: &View) {
        use shelbi_app::panes::PaneCommand;
        use shelbi_app::panes::LaunchKind;
        // Each step settles, then reports the panes' terminals' new sizes
        // (debounced, and gpui timers don't fire offscreen) and settles
        // again, so each frame shows its terminals at their own size.
        let settle = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            run.settle(handle);
            handle
                .update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx))
                .unwrap();
            run.settle(handle);
        };
        let chord = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>, cmd: PaneCommand| {
            handle
                .update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx))
                .unwrap();
            settle(run, handle);
        };
        let load = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx))
                .unwrap();
            settle(run, handle);
        };

        // One pane: unchanged, pixel for pixel. `panes-unsplit` is the chat
        // as `orchestrator` draws it, rendered here so this scene checks
        // itself when run alone.
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        self.save(handle, "panes-unsplit");
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        chord(self, handle, PaneCommand::SplitRight);
        load(self, handle);
        chord(self, handle, PaneCommand::Close);
        self.save(handle, "panes-one");
        let same = |run: &Self| -> std::io::Result<bool> {
            let read = |screen: &str| std::fs::read(run.out.join(format!("{screen}-{}.png", run.theme)));
            Ok(read("panes-one")? == read("panes-unsplit")?)
        };
        let ok = matches!(same(self), Ok(true));
        self.expect("panes: a tab back to one pane draws as one that never split", ok);

        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        chord(self, handle, PaneCommand::SplitRight);
        self.capture(handle, "panes-load-menu");
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_close_overlay(window, cx))
            .unwrap();
        self.capture(handle, "panes-choosing");
        handle
            .update(&mut self.cx, |w, window, cx| {
                let at = w.pane_home().unwrap();
                let id = w.shown_panes().map(|s| s.layout().focused().clone()).unwrap();
                w.pane_open_menu(&at, &id, window, cx);
            })
            .unwrap();
        load(self, handle);
        self.capture(handle, "panes-two");
        chord(self, handle, PaneCommand::SplitDown);
        load(self, handle);
        self.capture(handle, "panes-three");
        let (count, on_shell) = handle
            .update(&mut self.cx, |w, _, _| {
                let set = w.shown_panes().unwrap();
                (set.layout().len(), set.layout().focused_content().is_session())
            })
            .unwrap();
        self.expect("panes: three panes, a shell focused", count == 3 && on_shell);
        chord(self, handle, PaneCommand::Zoom);
        self.save(handle, "panes-zoomed");

        // Each page has its own layout: the Orchestrator's split isn't on
        // Issues, and is there on the way back.
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        chord(self, handle, PaneCommand::SplitRight);
        load(self, handle);
        self.capture(handle, "panes-page-orchestrator");
        self.click(handle, View::Issues);
        settle(self, handle);
        self.capture(handle, "panes-page-issues");
        let shown = |run: &mut Self| handle.update(&mut run.cx, |w, _, _| w.shown_panes().map(|s| s.layout().len())).unwrap();
        let there = shown(self);
        self.click(handle, orch.clone());
        settle(self, handle);
        self.capture(handle, "panes-page-back");
        let back = shown(self);
        self.expect("panes: a split shows on its own page only", (there, back) == (None, Some(2)));

        let handle = self.open();
        self.click(handle, View::Session("bravo".into()));
        self.settle(handle);
        self.capture(handle, "panes-workspace-idle");
        handle.update(&mut self.cx, |w, window, cx| w.open_workspace_shell(window, cx)).unwrap();
        settle(self, handle);
        settle(self, handle);
        self.capture(handle, "panes-workspace-shell");
        let on_shell = handle
            .update(&mut self.cx, |w, _, _| w.shown_panes().is_some_and(|s| s.layout().focused_content().is_session()))
            .unwrap();
        self.expect("panes: an idle workspace's shell opens beside it, focused", on_shell);
        self.restored_panes(orch);
    }

    /// Open the focused pane's ⋮ menu, or close it.
    fn pane_menu(&mut self, handle: WindowHandle<ShelbiWindow>, open: bool) {
        handle
            .update(&mut self.cx, |w, window, cx| match open {
                true => w.offscreen_open_pane_menu(window, cx),
                false => w.close_pane_menu(cx),
            })
            .unwrap();
        self.settle(handle);
    }

    /// The header every pane has (`pane-headers`; Figma 2977:33621,
    /// 2980:34541 and 3004:36722, checked by eye beside the frames):
    ///
    /// - `headers-orchestrator`, `-orchestrator-focused` and
    ///   `-orchestrator-shell`: the chat alone, and beside a shell with
    ///   either focused; `-zoomed`, `-menu` and `-switch`: the shell zoomed,
    ///   its ⋮ menu, and the Switch provider panel under the name;
    /// - `headers-shell-tab`: a shell tab;
    /// - `headers-<page>` and `headers-<page>-shell` for each other page,
    ///   alone and beside a shell, and `headers-issues-narrow`: the board as
    ///   small as a pane goes.
    ///
    /// `SHELBI_VISUAL_ONLY=pane-headers` renders just these.
    fn pane_headers(&mut self, orch: &View) {
        use crate::views::docs::{fake::ask_of, fake::FakeHub, DocsPorts};
        use shelbi_app::panes::{Direction, LaunchKind, PaneCommand};
        use std::sync::{Arc, Mutex};
        let settle = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            run.settle(handle);
            handle.update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
            run.settle(handle);
        };
        let command = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>, cmd: PaneCommand| {
            handle.update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx)).unwrap();
            settle(run, handle);
        };
        let beside_a_shell = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            command(run, handle, PaneCommand::SplitRight);
            handle.update(&mut run.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
            settle(run, handle);
        };

        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_main(window, cx)).unwrap();
        settle(self, handle);
        self.capture(handle, "headers-orchestrator");
        beside_a_shell(self, handle);
        self.capture(handle, "headers-orchestrator-shell");
        self.pane_menu(handle, true);
        self.capture(handle, "headers-menu");
        self.pane_menu(handle, false);
        command(self, handle, PaneCommand::Zoom);
        self.capture(handle, "headers-zoomed");
        command(self, handle, PaneCommand::Zoom);
        command(self, handle, PaneCommand::Focus(Direction::Left));
        self.capture(handle, "headers-orchestrator-focused");
        handle.update(&mut self.cx, |w, window, cx| w.open_orchestrator_switch(window, cx)).unwrap();
        self.settle(handle);
        self.save(handle, "headers-switch");

        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        handle.update(&mut self.cx, |w, window, cx| w.open_shell(window, cx)).unwrap();
        settle(self, handle);
        self.save(handle, "headers-shell-tab");

        let hub = Arc::new(Mutex::new(FakeHub::sample()));
        self.cx.update(|cx| {
            cx.set_global(DocsPorts { ask: ask_of(&hub), store: shelbi_app::settings::store::Disk::store(PROJECT) })
        });
        let changelog = shelbi_state::changelog::changelog_dir(PROJECT).expect("the changelog directory");
        let _ = std::fs::remove_dir_all(&changelog);
        write_changelog_fixtures(pinned_now());
        let pages = [
            ("issues", View::Issues),
            ("changelog", View::Changelog),
            ("document", View::Docs),
            ("jobs", View::Jobs),
            ("activity", View::Activity),
            ("machines", View::Machines),
            ("workspace", View::Session("alpha".into())),
            ("workspace-idle", View::Session("bravo".into())),
        ];
        for (name, view) in pages {
            let handle = self.open();
            self.click(handle, view.clone());
            self.settle(handle);
            if view == View::Docs {
                let docs = handle.update(&mut self.cx, |w, _, _| w.offscreen_docs()).unwrap().expect("the Documentation");
                let loaded = self.wait(handle, Duration::from_secs(10), |cx| docs.read_with(cx, |v, _| v.tree().is_loaded()));
                self.expect("headers: the docs load", loaded);
                handle
                    .update(&mut self.cx, |_, window, cx| docs.update(cx, |v, cx| v.reveal("Plans/awareness-v2.md", window, cx)))
                    .unwrap();
                self.settle(handle);
                handle.update(&mut self.cx, |_, window, cx| docs.update(cx, |v, cx| v.focus_content(window, cx))).unwrap();
            } else {
                handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_main(window, cx)).unwrap();
            }
            settle(self, handle);
            self.capture(handle, &format!("headers-{name}"));
            beside_a_shell(self, handle);
            self.capture(handle, &format!("headers-{name}-shell"));
            if view == View::Issues {
                for _ in 0..40 {
                    handle
                        .update(&mut self.cx, |w, window, cx| w.run_pane_command(PaneCommand::Resize(Direction::Left), window, cx))
                        .unwrap();
                }
                settle(self, handle);
                self.capture(handle, "headers-issues-narrow");
            }
            self.cx.update_window(handle.into(), |_, window, _| window.remove_window()).unwrap();
            self.cx.run_until_parked();
        }
        let _ = std::fs::remove_dir_all(&changelog);
    }

    /// What the Diff pane compares with (`diff-base-dropdown`; no Figma frame
    /// draws it, so checked by eye): `diff-base` and `diff-base-open`, a
    /// workspace's diff with the menu closed and open; `diff-base-picked`,
    /// open again on another branch; `diff-base-typed`, a ref that isn't
    /// listed; `diff-commits-open`, the file list's menu; and
    /// `diff-base-narrow` and `-narrow-open`, beside a shell.
    ///
    /// `SHELBI_VISUAL_ONLY=diff-base` renders just these.
    fn diff_base(&mut self) {
        use shelbi_app::panes::{Direction, LaunchKind, PaneCommand};
        let handle = self.open();
        self.click(handle, View::Session("alpha".into()));
        self.settle(handle);
        let workspace = handle.update(&mut self.cx, |w, _, _| w.offscreen_workspace()).unwrap().expect("a workspace is up");
        workspace.update(&mut self.cx, |v, cx| v.offscreen_show_diff(cx));
        self.settle(handle);
        let diff = workspace.read_with(&self.cx, |v, _| v.diff_on_show().cloned()).expect("its diff is up");
        // The canned diff has no wake.
        let settle = |run: &mut Self| {
            for _ in 0..3 {
                run.settle(handle);
                diff.update(&mut run.cx, |d, cx| d.poll_now(cx));
            }
            run.settle(handle);
        };
        let keys = |run: &mut Self, keys: &str| {
            run.cx.simulate_keystrokes(handle.into(), keys);
            settle(run);
        };
        handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_main(window, cx)).unwrap();
        settle(self);
        self.capture(handle, "diff-base");
        keys(self, "g b");
        self.capture(handle, "diff-base-open");
        keys(self, "down enter");
        keys(self, "g b");
        self.capture(handle, "diff-base-picked");
        keys(self, "v 1 . 2");
        self.capture(handle, "diff-base-typed");
        keys(self, "escape");
        keys(self, "c");
        self.capture(handle, "diff-commits-open");
        keys(self, "escape");
        let command = |run: &mut Self, cmd| {
            handle.update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx)).unwrap();
            settle(run);
        };
        command(self, PaneCommand::SplitRight);
        handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        settle(self);
        for _ in 0..40 {
            command(self, PaneCommand::Resize(Direction::Left));
        }
        command(self, PaneCommand::Focus(Direction::Left));
        self.capture(handle, "diff-base-narrow");
        keys(self, "g b");
        self.save(handle, "diff-base-narrow-open");
    }

    /// A pane dragged by its header (`pane-header-drag`; no Figma frame draws
    /// it, so checked by eye): `drag-below`, a shell on its way under the
    /// chat; `drag-swap`, the chat over a shell's middle; `drag-nowhere`, the
    /// shell over its own place; `drag-dropped`, the first one let go of.
    ///
    /// `SHELBI_VISUAL_ONLY=pane-drag` renders just these.
    fn pane_drag(&mut self, orch: &View) {
        use gpui::{point, px, Modifiers, MouseButton};
        use shelbi_app::panes::{LaunchKind, PaneCommand};
        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_main(window, cx)).unwrap();
        for cmd in [PaneCommand::SplitRight, PaneCommand::SplitDown] {
            self.settle(handle);
            handle.update(&mut self.cx, |w, window, cx| w.run_pane_command(cmd, window, cx)).unwrap();
            self.settle(handle);
            handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        }
        self.settle(handle);
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
        self.slide_frames(handle, "", &[1000]);
        // The chat at the left, a shell over another at the right.
        let area = handle.update(&mut self.cx, |w, _, _| w.shown_panes().unwrap().area.unwrap()).unwrap();
        let at = |x: f32, y: f32| point(area.left() + area.size.width * x, area.top() + area.size.height * y);
        let header = |x: f32, y: f32| at(x, y) + point(px(0.0), px(26.0));
        let (chat, lower) = (header(0.3, 0.0), header(0.8, 0.51));
        let carry = |run: &mut Self, from, to| {
            run.cx.simulate_mouse_down(handle.into(), from, MouseButton::Left, Modifiers::none());
            run.slide_frames(handle, "", &[16]);
            run.cx.simulate_mouse_move(handle.into(), to, Some(MouseButton::Left), Modifiers::none());
            run.slide_frames(handle, "", &[1000]);
        };
        for (screen, from, to) in [
            ("drag-swap", chat, at(0.75, 0.25)),
            ("drag-nowhere", lower, at(0.75, 0.8)),
            ("drag-below", lower, at(0.2, 0.9)),
        ] {
            carry(self, from, to);
            self.capture_frame(handle, screen);
            if screen != "drag-below" {
                handle.update(&mut self.cx, |w, _, cx| w.offscreen_let_go_of_pane(cx)).unwrap();
            }
        }
        self.cx.simulate_mouse_up(handle.into(), at(0.2, 0.9), MouseButton::Left, Modifiers::none());
        self.settle(handle);
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
        self.slide_frames(handle, "", &[1000]);
        self.save(handle, "drag-dropped");
    }

    /// Renaming in place (`rename-shell-tabs`; no Figma frame draws it, so
    /// checked by eye):
    ///
    /// - `rename-shell-tab`, `rename-shell-menu`: a shell's tab with its name
    ///   in a field, and its menu;
    /// - `rename-project-tab`, `rename-project-menu`: a project's;
    /// - `rename-header`, `rename-header-nav`: the project's name in the
    ///   sidebar's header in a field, the chat or the nav focused before it.
    ///
    /// `SHELBI_VISUAL_ONLY=rename` renders just these.
    fn rename(&mut self, orch: &View) {
        use crate::views::name_field::NamePlace;
        use crate::views::sidebar::{SidebarEvent, SidebarHost};
        for shell in [true, false] {
            let handle = self.open();
            self.click(handle, orch.clone());
            self.settle(handle);
            if shell {
                handle
                    .update(&mut self.cx, |w, window, cx| w.open_shell(window, cx))
                    .unwrap();
                self.settle(handle);
            }
            let kind = if shell { "shell" } else { "project" };
            handle
                .update(&mut self.cx, |w, window, cx| {
                    let tab = w.offscreen_selected_tab();
                    w.offscreen_anchor_tab_menu(&tab);
                    w.sidebar_event(SidebarEvent::OpenTabMenu(tab, NamePlace::Tab), window, cx);
                    cx.notify();
                })
                .unwrap();
            self.capture(handle, &format!("rename-{kind}-menu"));
            // As the menu's Rename does.
            self.rename_in(handle, NamePlace::Tab);
            self.save(handle, &format!("rename-{kind}-tab"));
        }
        for (nav, screen) in [(false, "rename-header"), (true, "rename-header-nav")] {
            let handle = self.open();
            self.click(handle, orch.clone());
            self.settle(handle);
            if nav {
                handle
                    .update(&mut self.cx, |w, window, cx| w.offscreen_focus_nav(window, cx))
                    .unwrap();
                self.settle(handle);
            }
            self.rename_in(handle, NamePlace::Header);
            self.save(handle, screen);
        }
    }

    /// Edit the shown tab's name at `place`.
    fn rename_in(&mut self, handle: WindowHandle<ShelbiWindow>, place: crate::views::name_field::NamePlace) {
        let open = handle
            .update(&mut self.cx, |w, window, cx| {
                let tab = w.offscreen_selected_tab();
                w.begin_rename(&tab, place, window, cx);
                cx.notify();
                w.renaming()
            })
            .unwrap();
        self.expect("rename: the name is a field", open);
    }

    /// Which region has the dark background (`focus-background`; no Figma
    /// frame draws these, so checked by eye against the task's wireframes):
    ///
    /// - `focus-one`, `focus-one-nav`: the chat alone, it or the nav focused;
    /// - `focus-split-{main,shell,nav}`: the chat beside a shell, each with
    ///   the focus in turn;
    /// - `focus-split-three`: a third pane below the shell, focused;
    /// - `focus-board`, `focus-board-nav`: the board;
    /// - `focus-task-nav`: the task pane over it, the nav focused;
    /// - `focus-settings`: Settings as it opens (its sidebar takes the keys);
    /// - `focus-<view>-nav`: Activity, Machines and Jobs with the nav focused.
    ///
    /// `SHELBI_VISUAL_ONLY=focus` renders just these.
    fn focus_backgrounds(&mut self, orch: &View) {
        use shelbi_app::panes::{Direction, LaunchKind, PaneCommand};
        let settle = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            run.settle(handle);
            handle
                .update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx))
                .unwrap();
            run.settle(handle);
        };
        let pane = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>, cmd: PaneCommand| {
            handle
                .update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx))
                .unwrap();
            settle(run, handle);
        };
        let load = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx))
                .unwrap();
            settle(run, handle);
        };
        let nav = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_focus_nav(window, cx))
                .unwrap();
        };

        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        self.capture(handle, "focus-one");
        nav(self, handle);
        self.capture(handle, "focus-one-nav");
        // The sidebar slid out: the card reaches the window's margins.
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx))
            .unwrap();
        self.save(handle, "focus-one-hidden");

        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        pane(self, handle, PaneCommand::SplitRight);
        load(self, handle);
        self.capture(handle, "focus-split-shell");
        pane(self, handle, PaneCommand::Focus(Direction::Left));
        self.capture(handle, "focus-split-main");
        nav(self, handle);
        self.capture(handle, "focus-split-nav");
        pane(self, handle, PaneCommand::Focus(Direction::Right));
        pane(self, handle, PaneCommand::SplitDown);
        load(self, handle);
        self.save(handle, "focus-split-three");

        let handle = self.open();
        self.click(handle, View::Issues);
        self.wait_for_board(handle);
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().select(1, 0);
                cx.notify();
            });
        }
        self.capture(handle, "focus-board");
        nav(self, handle);
        self.capture(handle, "focus-board-nav");
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().open_detail("retry-agent");
                cx.notify();
            });
        }
        self.settle(handle);
        nav(self, handle);
        self.save(handle, "focus-task-nav");

        for (view, name) in [(View::Activity, "activity"), (View::Machines, "machines"), (View::Jobs, "jobs")] {
            let handle = self.open();
            self.click(handle, view);
            self.settle(handle);
            nav(self, handle);
            self.save(handle, &format!("focus-{name}-nav"));
        }
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| {
                w.offscreen_open_settings(crate::views::settings_nav::SettingsPage::General, window, cx)
            })
            .unwrap();
        self.save(handle, "focus-settings");
    }

    /// Bringing panes back (`sp-desktop-restore`; no Figma frame draws them
    /// yet, so checked by eye against the plan's wireframes, 9.1): a tab of
    /// the chat and two shells, as a restore can leave it.
    ///
    /// - `panes-reattaching`: the second shell still being looked for;
    /// - `panes-restore-quit`: both shells ended by Quit Project, their
    ///   cards under the Relaunch All band;
    /// - `panes-cant-attach`: one shell's session wouldn't take the attach
    ///   (Try Again, Relaunch, Close Pane), the other ended with status 1;
    /// - `shell-tab`: a shell tab, its one pane at the main area's insets;
    /// - `shell-tab-split`: that tab split, a second shell beside it.
    fn restored_panes(&mut self, orch: &View) {
        use shelbi_app::panes::PaneCommand;
        use crate::panes::set::Ended;
        use shelbi_app::panes::LaunchKind;
        let settle = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            run.settle(handle);
            handle
                .update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx))
                .unwrap();
            run.settle(handle);
        };
        let split = move |run: &mut Self, handle: WindowHandle<ShelbiWindow>, cmd: PaneCommand| {
            handle
                .update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx))
                .unwrap();
            settle(run, handle);
            handle
                .update(&mut run.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx))
                .unwrap();
            settle(run, handle);
        };
        let three = |run: &mut Self| {
            let handle = run.open();
            run.click(handle, orch.clone());
            run.settle(handle);
            split(run, handle, PaneCommand::SplitRight);
            split(run, handle, PaneCommand::SplitDown);
            handle
        };
        let quit = || Ended {
            how: "ended when the project was quit".into(),
            lines: vec!["~/Workspaces/shelbi ❯ cargo watch -x test".into(), "[Running 'cargo test']".into()],
            by_quit: true,
            cant_attach: false,
        };

        let handle = three(self);
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_restored_panes(Vec::new(), 1, cx))
            .unwrap();
        self.capture(handle, "panes-reattaching");

        let handle = three(self);
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_restored_panes(vec![Some(quit()), Some(quit())], 0, cx))
            .unwrap();
        self.capture(handle, "panes-restore-quit");

        let handle = three(self);
        let cards = vec![
            Some(Ended {
                how: "exited with status 1".into(),
                lines: vec!["error[E0433]: failed to resolve".into(), "error: could not compile `shelbi-app`".into()],
                by_quit: false,
                cant_attach: false,
            }),
            Some(Ended::cant_attach("its socket refused the connection")),
        ];
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_restored_panes(cards, 0, cx))
            .unwrap();
        self.capture(handle, "panes-cant-attach");

        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.open_shell(window, cx))
            .unwrap();
        settle(self, handle);
        self.capture(handle, "shell-tab");
        split(self, handle, PaneCommand::SplitRight);
        self.capture(handle, "shell-tab-split");
    }

    /// The program in front of a shell (`shell-app-titles`; no Figma frame
    /// draws it, so checked by eye): its name and mark lead its pane's header
    /// and its tab.
    ///
    /// - `shell-program-idle`: a shell at its prompt;
    /// - `shell-program-vim`: one running Vim;
    /// - `shell-program-split`: that one beside a focused one running Git;
    /// - `shell-program-ls`: the focused one running a program with no mark.
    ///
    /// `SHELBI_VISUAL_ONLY=shell-program` renders just these.
    fn shell_programs(&mut self) {
        use shelbi_app::panes::{LaunchKind, PaneCommand};
        let run = |run: &mut Self, handle: WindowHandle<ShelbiWindow>, name: &str| {
            let name = name.to_string();
            handle.update(&mut run.cx, |w, _, cx| w.offscreen_run_in_focused_pane(&name, cx)).unwrap();
        };
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| {
                w.open_new_tab(window, cx);
                w.offscreen_far_shell("zsh", "/Users/john", window, cx);
            })
            .unwrap();
        self.capture(handle, "shell-program-idle");
        run(self, handle, "vim");
        self.capture(handle, "shell-program-vim");
        handle.update(&mut self.cx, |w, window, cx| w.run_pane_command(PaneCommand::SplitRight, window, cx)).unwrap();
        self.settle(handle);
        handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        self.settle(handle);
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
        self.settle(handle);
        run(self, handle, "git");
        self.capture(handle, "shell-program-split");
        run(self, handle, "ls");
        self.save(handle, "shell-program-ls");
    }

    /// Shells on another machine (`remote-shells`; no Figma frame draws
    /// them, checked by eye against the plan's wireframe): the window on
    /// mac2, held green, nothing reaching it.
    ///
    /// - `remote-shell-new-tab`: its New tab, Open Shell naming mac2;
    /// - `remote-shell-tab`: a shell open there; `remote-shell-split`: that
    ///   tab split.
    ///
    /// `SHELBI_VISUAL_ONLY=remote-shell` renders just these.
    fn remote_shells(&mut self) {
        use crate::views::sidebar::SidebarHost;
        use shelbi_app::launch::machines::{Dot, MachineId};
        use shelbi_app::panes::{LaunchKind, PaneCommand};
        let _ = crate::app::THIS_MAC.set("mac1".into());
        self.cx.update(|cx| {
            let registry = crate::machine_registry::registry(cx);
            registry.update(cx, |r, cx| r.stage("mac2", Dot::Green, cx));
        });
        let settle = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            run.settle(handle);
            handle.update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
            run.settle(handle);
        };
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| {
                w.switch_machine(MachineId::Host("mac2".into()), window, cx);
                w.open_new_tab(window, cx);
            })
            .unwrap();
        self.capture(handle, "remote-shell-new-tab");
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_far_shell("zsh", "/Users/jlong", window, cx))
            .unwrap();
        settle(self, handle);
        self.capture(handle, "remote-shell-tab");
        handle
            .update(&mut self.cx, |w, window, cx| w.run_pane_command(PaneCommand::SplitRight, window, cx))
            .unwrap();
        settle(self, handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx))
            .unwrap();
        settle(self, handle);
        self.save(handle, "remote-shell-split");
        self.cx.update(|cx| {
            let registry = crate::machine_registry::registry(cx);
            registry.update(cx, |r, cx| r.stage("mac2", Dot::Hollow, cx));
        });
    }

    /// The palette's search (no Figma frame draws it; checked by eye): `zen`
    /// typed under each filter, Tab stepping along the filter row, as
    /// `palette-search-<filter>`. `SHELBI_VISUAL_ONLY=palette-search` renders
    /// just these.
    fn palette_search(&mut self) {
        let orch = View::Session("orch".into());
        for (tabs, screen) in [
            (0, "palette-search-all"),
            (1, "palette-search-issues"),
            (2, "palette-search-changelog"),
            (3, "palette-search-commands"),
        ] {
            let handle = self.open();
            self.click(handle, orch.clone());
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_overlay(None, window, cx);
                    w.offscreen_palette_corpus(palette_search_corpus());
                })
                .unwrap();
            self.settle(handle);
            let keys = std::iter::once("z e n").chain(std::iter::repeat_n("tab", tabs)).collect::<Vec<_>>().join(" ");
            self.cx.simulate_keystrokes(handle.into(), &keys);
            self.save(handle, screen);
        }
    }

    /// The palette's load menu (`sp-palette-menus`; no Figma frame draws it
    /// yet, checked by eye against the plan's 9.1 wireframes), over the
    /// canvas, after the keys of each state: `palette-menu` (as it opens),
    /// `palette-menu-runner`, `palette-menu-agent`, `palette-menu-notice` (a
    /// dimmed row picked) and `palette-menu-filter`.
    /// `SHELBI_VISUAL_ONLY=palette-menu` renders just these.
    fn palette_menu(&mut self) {
        use crate::views::overlay::ActiveOverlay;
        for (keys, screen) in [
            ("", "palette-menu"),
            ("down down right", "palette-menu-runner"),
            ("down down down right", "palette-menu-agent"),
            ("down down right down down down enter", "palette-menu-notice"),
            ("down down right c o", "palette-menu-filter"),
        ] {
            let handle = self
                .cx
                .open_offscreen_window(size(px(WIDTH as f32), px(self.height as f32)), |_, cx| {
                    cx.new(|_| {
                        MenuSheet(Some(ActiveOverlay::Palette {
                            palette: shelbi_app::overlay::palette::Palette::for_menu(sample_load_menu()),
                            scroll: gpui::ScrollHandle::new(),
                        }))
                    })
                })
                .expect("open the offscreen window");
            self.settle_sheet(handle.into());
            for key in keys.split_whitespace() {
                let chord = shelbi_state::keymap::KeyChord::parse(key).expect("a chord");
                let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
                handle
                    .update(&mut self.cx, |sheet, _, cx| {
                        if let Some(o) = sheet.0.as_mut() {
                            o.handle_key(chord, &keymaps);
                        }
                        cx.notify();
                    })
                    .unwrap();
            }
            self.settle_sheet(handle.into());
            self.write_sized(handle.into(), screen, WIDTH);
            let _ = self.cx.update_window(handle.into(), |_, window, _| window.remove_window());
        }
    }

    /// The palette open over `under`, with the frame's Projects column, after
    /// `keys` (gpui keystroke syntax; none for the frame's state), saved as
    /// `screen`.
    fn palette(&mut self, under: &View, keys: &str, screen: &str) {
        let handle = self.open();
        self.click(handle, under.clone());
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| {
                // The frame's Projects column: two open (Shelbi the current
                // one, with the check), one not. Nothing is at work, so both
                // open dots are solid.
                use shelbi_app::overlay::palette::{ProjectEntry, ProjectIndicator};
                let project = |slug: &str, label: &str, indicator, current| ProjectEntry {
                    slug: slug.into(),
                    label: label.into(),
                    indicator,
                    current,
                };
                w.offscreen_palette_projects(vec![
                    project("shelbi", "Shelbi", ProjectIndicator::LoadedIdle, true),
                    project("contextstore", "ContextStore", ProjectIndicator::LoadedIdle, false),
                    project("32pixels", "32pixels", ProjectIndicator::Unloaded, false),
                ]);
                w.offscreen_open_overlay(None, window, cx)
            })
            .unwrap();
        if !keys.is_empty() {
            self.settle(handle);
            self.cx.simulate_keystrokes(handle.into(), keys);
        }
        self.save(handle, screen);
    }

    /// Every Machines screen, then the feed's rows for a machine going
    /// offline and coming back (`activity-machine`, checked by eye).
    /// `SHELBI_VISUAL_ONLY=machines` renders just these.
    fn machines_screens(&mut self) {
        // Machines, the remote reachable. Its frame titles the two
        // in-progress tasks shorter than the Issues frame does: the mockups
        // disagree, so retitle them for this screen only.
        let titles: Vec<(&str, String)> = MACHINES_TITLES
            .iter()
            .map(|(id, title)| (*id, retitle(id, title)))
            .collect();
        self.machines("machines", shelbi_core::Reachability::Reachable, 0);
        // States the frame doesn't draw: the remote down (its row selected),
        // and an idle row and the review slot selected.
        let down = shelbi_core::Reachability::unreachable("ssh: connect to host gpu.lan port 22: Operation timed out");
        self.machines("machines-unreachable", down, 4);
        self.machines("machines-offline", offline_two_hours(), 4);
        // Its connection was replaced under a worker.
        use shelbi_state::tailnet::ssh;
        ssh::set_connection("gpu.lan", &ssh::Connection::Plain, true).unwrap();
        self.machines("machines-cut-off", shelbi_core::Reachability::Reachable, 4);
        ssh::clear_cut_off("gpu.lan").unwrap();
        self.machines("machines-idle-selected", shelbi_core::Reachability::Reachable, 2);
        self.machines("machines-review-selected", shelbi_core::Reachability::Reachable, 3);
        for (id, title) in &titles {
            retitle(id, title);
        }

        let log = shelbi_state::shelbi_home().unwrap().join("events.log");
        let events = std::fs::read_to_string(&log).unwrap();
        // The feed's clock is pinned just after the fixture's last event.
        let last = events.lines().last().and_then(|l| l.split(' ').next()).unwrap();
        let last = chrono::DateTime::parse_from_rfc3339(last).unwrap();
        let at = |secs: i64| (last + chrono::TimeDelta::seconds(secs)).to_rfc3339();
        let machine = format!(
            "{} project={PROJECT} machine=gpu state=offline source=tailscale workspaces=2 active=1\n\
             {} project={PROJECT} machine=gpu state=online source=tailscale\n",
            at(20),
            at(60),
        );
        std::fs::write(&log, format!("{events}{machine}")).unwrap();
        let handle = self.open();
        self.click(handle, View::Activity);
        let activity = self.views(handle).1.expect("the Activity view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| {
            activity.read_with(cx, |v, _| {
                let titles: Vec<String> = v.state().feed().rows().map(|r| v.state().line(r).title).collect();
                titles.iter().take(2).eq(["gpu is back", "gpu went offline · 1 issue in progress"])
            })
        });
        self.expect("activity-machine: the machine's two rows", loaded);
        self.save(handle, "activity-machine");
        std::fs::write(&log, events).unwrap();
    }

    /// The Machines view with every remote answering `reachability` and
    /// workspace row `selected` selected, saved as `screen`.
    fn machines(&mut self, screen: &str, reachability: shelbi_core::Reachability, selected: usize) {
        crate::views::machines::stub_reachability(reachability.clone());
        let handle = self.open();
        self.click(handle, View::Machines);
        let machines = self.views(handle).2.expect("the Machines view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| {
            machines.read_with(cx, |v, _| {
                v.state().model().workspace_count() == 5
                    && v.state().model().machines.get(1).is_some_and(|m| m.reachability == reachability)
            })
        });
        if let Some(e) = machines.read_with(&self.cx, |v, _| v.state().error().map(str::to_string)) {
            println!("      read error: {e}");
        }
        self.expect(&format!("{screen}: five workspaces, the gpu box {reachability:?}"), loaded);
        machines.update(&mut self.cx, |v, cx| {
            v.state_mut().select_row(selected);
            cx.notify();
        });
        self.save(handle, screen);
        crate::views::machines::stub_reachability(shelbi_core::Reachability::Reachable);
    }

    /// The Jobs screen (no Figma frame; checked by eye): `jobs` with a
    /// command job (its long command cut), a CI watch and a PR watch, newest
    /// first, then two finished jobs (one failed) under `Finished`, then
    /// `jobs-empty` once there are none. The store and the history are
    /// written straight into the fixture project, as `shelbi job` would.
    /// `SHELBI_VISUAL_ONLY=jobs` renders just these.
    fn jobs(&mut self) {
        use shelbi_state::awareness::{
            record_finished_jobs, update_awareness, Job, JobKind, JobRecord, JobStarter, JobStatus,
        };
        let now = pinned_now();
        let job = |id: &str, kind, target: &str, label: Option<&str>, mins: i64| Job {
            id: id.into(),
            kind,
            target: target.into(),
            label: label.map(str::to_string),
            started_at: now - chrono::Duration::minutes(mins),
            runner_pid: None,
            estimate: None,
            next_alert_at: None,
            started_by: None,
            started_in: None,
            remote: None,
        };
        let jobs = vec![
            job(
                "j7",
                JobKind::Command,
                "zsh -c /Users/jlong/Workspaces/shelbi/scripts/release/bundle.sh && open target/release/bundle/osx/Shelbi.app",
                Some("bundle desktop app"),
                4,
            ),
            job(
                "j6",
                JobKind::Command,
                "zsh -c 'cd /Users/jlong/Workspaces/shelbi/desktop && cargo clippy --all-targets -- -D warnings && cargo test'",
                Some("desktop checks project-tabs"),
                39,
            ),
            job("j5", JobKind::Ci, "d482e3fe5a1b2c3d4e5f60718293a4b5c6d7e8f9", None, 51),
            job("j4", JobKind::Pr, "2265", None, 62),
        ];
        // Estimates: the bundle a third of the way in, the checks past theirs
        // (an overdue bar), the rest with none. The bundle and the checks
        // were started by workers, the watches by the orchestrator.
        let mut jobs = jobs;
        jobs[0].set_estimate(std::time::Duration::from_secs(12 * 60));
        jobs[1].set_estimate(std::time::Duration::from_secs(30 * 60));
        let by = |ws: &str, task: &str| {
            Some(JobStarter { workspace: ws.into(), agent: Some("developer".into()), task: Some(task.into()) })
        };
        jobs[0].started_by = by("alpha", "desktop-bundle");
        jobs[1].started_by = by("charlie", "project-tabs");
        // What the two commands printed last (the watches print nothing).
        for (id, text) in [
            (
                "j7",
                "=== bundle desktop app\r\n   Compiling shelbi-desktop v0.42.0\r\n    Finished `release` profile [optimized] target(s) in 3m 41s\r\n    Bundling Shelbi.app\r\n",
            ),
            (
                "j6",
                "running 214 tests\ntest views::jobs::tests::the_sheet_slides_in_and_back_out ... ok\ntest views::tab_drag::tests::a_tab_dragged_past_the_last_drops_at_the_end has been running for over 60 seconds\n",
            ),
        ] {
            let log = shelbi_state::awareness::job_output_path(PROJECT, id).expect("the output path");
            std::fs::create_dir_all(log.parent().expect("the job dir")).expect("make the job dir");
            std::fs::write(&log, text).expect("write the fixture job output");
        }
        let set = |jobs: Vec<Job>| {
            update_awareness(PROJECT, |store| {
                store.jobs = jobs;
                Ok(())
            })
            .expect("write the fixture awareness store")
        };
        set(jobs);
        let record = |id: &str, kind, label: Option<&str>, target: &str, status, exit, ran: i64, mins: i64| JobRecord {
            exit_code: exit,
            ..JobRecord::finished(
                &job(id, kind, target, label, mins + ran),
                status,
                now - chrono::Duration::minutes(mins),
            )
        };
        let mut failed = record(
            "j3",
            JobKind::Command,
            Some("desktop tests"),
            "cargo test --workspace",
            JobStatus::Failed,
            Some(101),
            7,
            80,
        );
        failed.detail = Some("test result: FAILED. 812 passed; 1 failed; 0 ignored; finished in 41.07s".into());
        failed.started_by = by("bravo", "tab-drag");
        // A day back (the pinned clock is mid-afternoon, so a day earlier is
        // yesterday in any zone): a merged PR watch and a canceled build.
        let day = 24 * 60;
        record_finished_jobs(
            PROJECT,
            vec![
                record("j0", JobKind::Command, Some("release build"), "./scripts/release/build.sh", JobStatus::Canceled, None, 3, day + 40),
                record("j1", JobKind::Pr, None, "2251", JobStatus::Merged, None, 48, day + 20),
                failed,
                record("j2", JobKind::Command, Some("site build"), "npm run build", JobStatus::Ok, Some(0), 2, 95),
            ],
            now,
        )
        .expect("write the fixture job history");
        let handle = self.open();
        self.click(handle, View::Jobs);
        let jobs = handle.update(&mut self.cx, |w, _, cx| w.offscreen_jobs(cx)).unwrap().expect("the Jobs view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| jobs.read_with(cx, |v, cx| v.model(cx).rows().len() == 8));
        self.expect("jobs: the eight fixture jobs load", loaded);
        let ids: Vec<String> = jobs.read_with(&self.cx, |v, cx| v.model(cx).rows().iter().map(|r| r.id.clone()).collect());
        self.expect("jobs: running newest first, then finished", ids == ["j7", "j6", "j5", "j4", "j3", "j2", "j1", "j0"]);
        self.save(handle, "jobs");
        self.jobs_nav_count(4);

        self.job_pills();

        // The bundle job's sheet, floating over the cards: its properties
        // (an estimate bar a third full), its output so far, and Cancel.
        let handle = self.open();
        self.click(handle, View::Jobs);
        let jobs = handle.update(&mut self.cx, |w, _, cx| w.offscreen_jobs(cx)).unwrap().expect("the Jobs view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| jobs.read_with(cx, |v, cx| v.model(cx).rows().len() == 8));
        self.expect("jobs-sheet: the jobs load", loaded);
        handle
            .update(&mut self.cx, |_, _, cx| jobs.update(cx, |v, cx| v.offscreen_open("j7", cx)))
            .unwrap();
        let shown = self.wait(handle, Duration::from_secs(10), |cx| {
            jobs.read_with(cx, |v, cx| v.panel().read(cx).has_terminal())
        });
        self.expect("jobs-sheet: the sheet shows the job's output", shown);
        // The slide runs on the executor's clock, not the one `settle` moves.
        self.cx.advance_clock(crate::views::column_swap::SLIDE);
        self.settle(handle);
        self.save(handle, "jobs-sheet");

        set(Vec::new());
        let history = shelbi_state::awareness::job_history_path(PROJECT).expect("the history path");
        let _ = std::fs::remove_file(history);
        let handle = self.open();
        self.click(handle, View::Jobs);
        let jobs = handle.update(&mut self.cx, |w, _, cx| w.offscreen_jobs(cx)).unwrap().expect("the Jobs view");
        let empty = self.wait(handle, Duration::from_secs(10), |cx| {
            jobs.read_with(cx, |v, cx| *v.model(cx) == shelbi_app::jobs::JobsModel::Empty)
        });
        self.expect("jobs-empty: no jobs says so", empty);
        self.save(handle, "jobs-empty");
    }

    /// The running jobs along the bottom of the pane they belong to
    /// (`pane-job-pills`), and the simulators after them (`sim-pills`: one
    /// running, one starting, one failed): the orchestrator's (`job-pills`),
    /// its first simulator's menu (`job-pills-sim-menu`), beside a shell with
    /// a job and a simulator of its own (`job-pills-split`), in a main pane as
    /// narrow as it goes (`job-pills-narrow`), and charlie's
    /// (`job-pills-workspace`). A job's panel is open from its pill over the
    /// orchestrator (`job-panel`) and over that shell (`job-panel-split`).
    fn job_pills(&mut self) {
        use shelbi_app::panes::{Direction, LaunchKind, PaneCommand};
        use shelbi_app::view::{RunningJob, RunningSim};
        use shelbi_state::awareness::{JobPlace, JobStarter};
        use shelbi_state::simulators::SimState;
        let was = self.sidebar.running_jobs.clone();
        let sims_were = self.sidebar.running_sims.clone();
        let charlies = self.sidebar.workspaces.iter().find(|w| w.name == "charlie").and_then(|w| w.current_task.clone());
        let job = |id: &str, label: &str, by: Option<&str>| RunningJob {
            id: id.into(),
            label: label.into(),
            started_by: by.map(|ws| JobStarter { workspace: ws.into(), agent: None, task: charlies.clone() }),
            started_in: by.is_none().then_some(JobPlace::Orchestrator),
        };
        self.sidebar.running_jobs = vec![
            job("j4", "Desktop build", None),
            job("j5", "Watch CI", None),
            job("j6", "Every desktop test, in eight processes side by side", None),
            job("j7", "Desktop tests", Some("charlie")),
        ];
        let sim = |id: &str, device: &str, state: SimState, by: Option<&str>| RunningSim {
            id: id.into(),
            device: device.into(),
            os: "iOS 26.3".into(),
            state,
            started_by: by.map(|ws| JobStarter { workspace: ws.into(), agent: None, task: charlies.clone() }),
            started_in: by.is_none().then_some(JobPlace::Orchestrator),
            machine: None,
        };
        self.sidebar.running_sims = vec![
            sim("s1", "iPhone 17", SimState::Running, None),
            sim("s2", "iPad Air 11-inch (M3)", SimState::Starting, None),
            sim("s3", "iPhone 17 Pro", SimState::Failed { reason: "the device didn't boot".into() }, None),
            sim("s4", "iPhone 17", SimState::Running, Some("charlie")),
        ];
        let handle = self.open();
        self.click(handle, View::Session("orch".into()));
        handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_main(window, cx)).unwrap();
        self.settle(handle);
        self.capture(handle, "job-pills");
        let first = self.sidebar.running_sims[0].clone();
        handle
            .update(&mut self.cx, |w, _, cx| {
                w.open_sim_pill_menu(first, None, gpui::point(gpui::px(700.0), gpui::px(700.0)), cx);
            })
            .unwrap();
        self.capture(handle, "job-pills-sim-menu");
        handle.update(&mut self.cx, |w, _, cx| w.close_sim_pill_menu(cx)).unwrap();
        let stored = shelbi_state::awareness::read_awareness(PROJECT).expect("the fixture's jobs").jobs;
        self.job_panel(handle, "j4", "Desktop build");
        self.capture(handle, "job-panel");
        handle.update(&mut self.cx, |w, _, cx| w.drop_job_panel(cx)).unwrap();
        let command = |run: &mut Self, cmd: PaneCommand| {
            handle.update(&mut run.cx, |w, window, cx| w.run_pane_command(cmd, window, cx)).unwrap();
            run.settle(handle);
            handle.update(&mut run.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
            run.settle(handle);
        };
        command(self, PaneCommand::SplitRight);
        handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_pane_job("j8", "Pane tests", cx)).unwrap();
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_pane_sim("s5", "iPhone 16e", cx)).unwrap();
        self.settle(handle);
        self.capture(handle, "job-pills-split");
        self.job_panel(handle, "j8", "Pane tests");
        self.capture(handle, "job-panel-split");
        handle.update(&mut self.cx, |w, _, cx| w.drop_job_panel(cx)).unwrap();
        for _ in 0..12 {
            command(self, PaneCommand::Resize(Direction::Left));
        }
        self.save(handle, "job-pills-narrow");

        let handle = self.open();
        self.click(handle, View::Session("charlie".into()));
        self.settle(handle);
        self.save(handle, "job-pills-workspace");
        shelbi_state::awareness::update_awareness(PROJECT, |store| {
            store.jobs = stored;
            Ok(())
        })
        .expect("put the fixture's jobs back");
        self.sidebar.running_jobs = was;
        self.sidebar.running_sims = sims_were;
    }

    /// Click the pill of job `id`, which has printed a few lines: its panel is
    /// open over the pane the pill is on.
    fn job_panel(&mut self, handle: WindowHandle<ShelbiWindow>, id: &str, label: &str) {
        use shelbi_state::awareness::{job_output_path, update_awareness, Job, JobKind};
        let log = job_output_path(PROJECT, id).expect("the output path");
        std::fs::create_dir_all(log.parent().expect("the job dir")).expect("make the job dir");
        let printed = "   Compiling acme-web v0.4.0\r\n    Finished `test` profile in 48.21s\r\n     Running unittests src/main.rs\r\n\r\nrunning 214 tests\r\ntest views::orders::tests::a_filter_narrows_the_list ... \x1b[32mok\x1b[m\r\ntest views::orders::tests::an_empty_page_says_so ... \x1b[32mok\x1b[m\r\ntest views::cart::tests::the_total_follows_the_rows ... \x1b[32mok\x1b[m\r\n";
        std::fs::write(&log, printed).expect("write the job's output");
        let mut job = Job {
            id: id.into(),
            kind: JobKind::Command,
            target: "cargo test".into(),
            label: Some(label.into()),
            started_at: pinned_now() - chrono::Duration::minutes(4),
            runner_pid: None,
            estimate: None,
            next_alert_at: None,
            started_by: None,
            started_in: None,
            remote: None,
        };
        job.set_estimate(std::time::Duration::from_secs(12 * 60));
        update_awareness(PROJECT, |store| {
            store.jobs = vec![job];
            Ok(())
        })
        .expect("write the job");
        let pane = (id == "j8").then(|| {
            handle.update(&mut self.cx, |w, _, _| w.offscreen_focused_pane()).unwrap().expect("a split pane")
        });
        handle
            .update(&mut self.cx, |w, window, cx| w.job_pill_clicked(id, label, pane, window, cx))
            .unwrap();
        let panel = handle.update(&mut self.cx, |w, _, _| w.offscreen_job_panel()).unwrap().expect("the job's panel");
        let shown = self.wait(handle, Duration::from_secs(10), |cx| panel.read_with(cx, |p, _| p.has_terminal()));
        self.expect("job-panel: it shows the job's output", shown);
        // The slide runs on the executor's clock, not the one `settle` moves.
        self.cx.advance_clock(crate::views::column_swap::SLIDE);
        self.settle(handle);
    }

    /// The Jobs & Reminders nav row counting the `running` jobs the Jobs
    /// screen lists (`jobs-nav-count`): its row selected over the screen
    /// (`jobs-nav-count-selected`), the orchestrator's chat shown
    /// (`jobs-nav-count`), and at the narrowest sidebar (`jobs-nav-count-narrow`,
    /// `-narrow-selected`). The sidebar model is the fixture's, with the row
    /// turned on in the nav and the count the hub would read.
    fn jobs_nav_count(&mut self, running: usize) {
        let plain = self.sidebar.clone();
        self.sidebar.nav = shelbi_app::view::nav_items(&shelbi_core::NavView::ALL);
        self.sidebar.active_jobs = running;
        let narrow = shelbi_app::nav::SIDEBAR_MIN_COLS;
        for (name, view, width) in [
            ("jobs-nav-count-selected", View::Jobs, None),
            ("jobs-nav-count", View::Session("orch".into()), None),
            ("jobs-nav-count-narrow-selected", View::Jobs, Some(narrow)),
            ("jobs-nav-count-narrow", View::Session("orch".into()), Some(narrow)),
        ] {
            let handle = self.open();
            if let Some(cols) = width {
                handle.update(&mut self.cx, |w, _, cx| w.offscreen_sidebar_width(cols, cx)).unwrap();
            }
            self.click(handle, view);
            self.save(handle, name);
        }
        self.sidebar = plain;
    }

    /// The Documentation (no Figma frame; checked by eye), over a fake hub
    /// ([`crate::views::docs::fake::FakeHub`]): `docs` with the tree pushed
    /// into the column and a plan open beside it, and `docs-focused` with the
    /// document focused; `docs-menu` with a row's
    /// context menu; `docs-rename` renaming a document in place;
    /// `docs-undo` after a delete; `docs-history` with the open document's
    /// ⋯ ▸ Show History; `docs-changed` with the changed-elsewhere bar over
    /// an edited document; `docs-conflict-held` with a held document's bar
    /// and the footer's notice, and `docs-conflict` with its inspector;
    /// `docs-palette` with the palette finding
    /// documents; `docs-setup` for a project with no docs (its first run's
    /// intro) and `docs-setup-choose` its question; `docs-headings` with a
    /// document holding every heading level, and `docs-heading-menu` its
    /// format toolbar's Heading menu open on a heading; `docs-contents` with
    /// a longer document's table of contents and `docs-contents-heading` at
    /// one of its headings; `docs-blocks` with
    /// code, a table, a quote and a rule; `docs-images` with a
    /// document's images drawn in place (and a missing one's placeholder),
    /// and `docs-images-source` with the caret in a row of them.
    /// `SHELBI_VISUAL_ONLY=docs` renders just these.
    fn docs(&mut self) {
        use crate::views::docs::fake::{ask_of, FakeHub};
        use crate::views::docs::{MenuAction, DocsPorts};
        use std::sync::{Arc, Mutex};
        let hub = |set_up: bool| {
            let mut hub = FakeHub::sample();
            hub.entries.insert("Plans/docs.md".into(), (false, "Documentation".into(), "# Documentation\n".into()));
            hub.entries.insert("Research/implicit-state-machines.md".into(), (false, "Implicit state machines".into(), "# Implicit state machines\n".into()));
            hub.entries.get_mut("Plans/opencode-integration.md").unwrap().2 = "# OpenCode integration\n\n## Context\n\nOpenCode is a terminal coding agent. Shelbi runs it like Claude Code and Codex: in its own session, with the shared preamble and the project's skills.\n\n## Goals\n\n- [x] Launch OpenCode from a workspace\n- [ ] Awareness events from its plugin\n- [ ] Usage-limit detection\n\n## Decisions\n\n1. The config layer lives in `.shelbi/opencode/`.\n2. Models come from the user's own OpenCode config.\n".into();
            let ago = |mins: i64| (chrono::Utc::now() - chrono::Duration::minutes(mins)).to_rfc3339();
            let commit = |by, author: &str, mins, subject: &str, sha: &str| shelbi_app::docs::DocsCommit {
                sha: sha.into(),
                author: author.into(),
                date: ago(mins),
                subject: subject.into(),
                paths: vec!["Plans/opencode-integration.md".into()],
                by,
            };
            use shelbi_app::docs::Author;
            hub.commits.insert(
                "Plans/opencode-integration.md".into(),
                vec![
                    commit(Some(Author::Agent), "John Long", 2, "Update opencode-integration.md", "3f9c2e1a"),
                    commit(Some(Author::Person), "John Long", 95, "Update opencode-integration.md; Add docs.md", "a41b7d09"),
                    commit(None, "Jane Doe", 60 * 26, "Add opencode-integration.md", "0d2e88c4"),
                ],
            );
            if !set_up {
                hub.status = Some(shelbi_app::docs::DocsStatus::not_set_up());
            }
            Arc::new(Mutex::new(hub))
        };
        let ports = |hub: &Arc<Mutex<FakeHub>>| DocsPorts {
            ask: ask_of(hub),
            store: shelbi_app::settings::store::Disk::store(PROJECT),
        };
        let open_docs = |this: &mut Self, hub: &Arc<Mutex<FakeHub>>| {
            let ports = ports(hub);
            this.cx.update(|cx| cx.set_global(ports));
            let handle = this.open();
            this.click(handle, View::Docs);
            let docs = handle.update(&mut this.cx, |w, _, _| w.offscreen_docs()).unwrap().expect("the Documentation");
            let loaded = this.wait(handle, Duration::from_secs(10), |cx| docs.read_with(cx, |v, _| v.tree().is_loaded()));
            (handle, docs, loaded)
        };

        let h = hub(true);
        let (handle, docs, loaded) = open_docs(self, &h);
        self.expect("docs: the tree loads", loaded);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.reveal("Plans/Archive/old.md", window, cx);
                    v.reveal("Plans/opencode-integration.md", window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        self.capture(handle, "docs");
        // The document focused: on the canvas, as Issues is (`focus-board`).
        handle
            .update(&mut self.cx, |_, window, cx| {
                let editor = docs.read(cx).doc_editor().expect("the document is open");
                editor.update(cx, |e, cx| e.focus_at(false, window, cx))
            })
            .unwrap();
        self.save(handle, "docs-focused");

        // Find in it (`docs-find-in-page`): every match, the second current.
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/opencode-integration.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                let editor = docs.read(cx).doc_editor().expect("the document is open");
                editor.update(cx, |e, cx| e.focus_at(false, window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.cx.simulate_keystrokes(handle.into(), if crate::keys::MAC { "cmd-f" } else { "ctrl-f" });
        self.cx.simulate_keystrokes(handle.into(), "o p e n c o d e enter");
        self.settle(handle);
        self.save(handle, "docs-find");

        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.reveal("Plans/opencode-integration.md", window, cx);
                    v.open_menu(Some("Plans/awareness-v2.md".into()), gpui::point(px(150.0), px(170.0)), window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-menu");

        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.reveal("Plans/awareness-v2.md", window, cx);
                    v.open_menu(Some("Plans/awareness-v2.md".into()), gpui::point(px(150.0), px(170.0)), window, cx);
                    v.menu_action(MenuAction::Rename, window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-rename");

        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.delete("Plans/docs.md", window, cx));
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-undo");

        // The document's ⋯ ▸ Show History.
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.reveal("Plans/opencode-integration.md", window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.doc_action(crate::views::docs::doc::DocAction::ShowHistory, window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-history");

        // Edited here while an agent rewrote it: the changed-elsewhere bar.
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/opencode-integration.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.edit_for_visual("\nA note of mine.", window, cx));
            })
            .unwrap();
        self.settle(handle);
        h.lock().unwrap().entries.get_mut("Plans/opencode-integration.md").unwrap().2 =
            "# OpenCode integration\n\n## Context\n\nRewritten by an agent.\n".into();
        handle
            .update(&mut self.cx, |_, window, cx| {
                let wake = shelbi_app::docs_sub::DocsWake::Changed {
                    paths: vec!["Plans/opencode-integration.md".into()],
                    source: "agent".into(),
                    moves: Vec::new(),
                };
                docs.update(cx, |v, cx| v.woke(vec![wake], window, cx));
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-changed");

        // A document the sync couldn't merge: the notice and the bar, then
        // the inspector with one change chosen.
        let hc = hub(true);
        {
            let base = "# OpenCode integration\n\n## Context\n\nOpenCode is a terminal coding agent. Shelbi runs it like Claude Code and Codex.\n\n## Goals\n\n- [x] Launch OpenCode from a workspace\n- [ ] Awareness events from its plugin\n\n## Decisions\n\n1. The config layer lives in `.shelbi/opencode/`.\n2. Models come from the user's own OpenCode config.\n";
            let ours = base
                .replace("Shelbi runs it like Claude Code and Codex.", "Shelbi runs it like Claude Code and Codex, in its own session.")
                .replace("- [ ] Awareness events from its plugin\n", "- [x] Awareness events from its plugin\n- [ ] Usage-limit detection\n");
            let theirs = base
                .replace("Shelbi runs it like Claude Code and Codex.", "Shelbi runs it as it runs every agent: one session, the shared preamble.")
                .replace("2. Models come from the user's own OpenCode config.", "2. Models are picked per workspace.");
            hc.lock().unwrap().hold("Plans/opencode-integration.md", &ours, &theirs);
        }
        let (handle, docs, _) = open_docs(self, &hc);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/opencode-integration.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-conflict-held");
        let (handle, docs, _) = open_docs(self, &hc);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| {
                    v.reveal("Plans/opencode-integration.md", window, cx);
                    v.inspect("Plans/opencode-integration.md", window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, _, cx| {
                use shelbi_app::docs_conflict::Side;
                docs.update(cx, |v, cx| v.choose_for_visual(&[(0, Side::Theirs), (2, Side::Ours)], cx))
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-conflict");

        // The palette finds documents by title and text.
        let (handle, _, _) = open_docs(self, &h);
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(None, window, cx))
            .unwrap();
        self.settle(handle);
        self.cx.simulate_keystrokes(handle.into(), "o p e n c o d e");
        for _ in 0..4 {
            self.settle(handle);
        }
        self.save(handle, "docs-palette");

        let (handle, _, _) = open_docs(self, &hub(false));
        self.settle(handle);
        self.save(handle, "docs-setup");
        // Step 2: where the docs live.
        let (handle, docs, _) = open_docs(self, &hub(false));
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                let setup = docs.read(cx).onboarding();
                if let Some(setup) = setup {
                    setup.update(cx, |v, cx| v.get_started(window, cx));
                }
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-setup-choose");
        // Setting up: a slow first step, and one that failed.
        for (screen, status) in [("docs-setup-progress", setting_up_docs()), ("docs-setup-failed", docs_setup_failed())] {
            let h = hub(false);
            h.lock().unwrap().status = Some(status);
            let (handle, _, _) = open_docs(self, &h);
            self.settle(handle);
            self.save(handle, screen);
        }

        // Every heading level, each over a line of body text.
        let h = hub(true);
        h.lock().unwrap().entries.insert(
            "Plans/heading-levels.md".into(),
            (false, "Heading levels".into(), HEADING_LEVELS_DOC.into()),
        );
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/heading-levels.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-headings");
        // The format toolbar over the Section heading, its Heading menu open.
        let at = HEADING_LEVELS_DOC.find("## Section").expect("the section heading") + 3;
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/heading-levels.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                let editor = docs.read(cx).doc_editor().expect("the document is open");
                editor.update(cx, |e, cx| {
                    e.focus_at(false, window, cx);
                    e.model.select(at, at + "Section".len());
                    e.toggle_heading_menu(cx);
                })
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-heading-menu");

        // Enough headings that the table of contents is up, at the heading
        // one of its entries leads to.
        let h = hub(true);
        h.lock().unwrap().entries.insert(
            "Plans/remote-workspaces.md".into(),
            (false, "Remote workspaces".into(), contents_doc()),
        );
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/remote-workspaces.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.capture(handle, "docs-contents");
        handle
            .update(&mut self.cx, |_, window, cx| {
                let at = contents_doc().find("Remote hosts").expect("the heading");
                let editor = docs.read(cx).doc_editor().expect("the document is open");
                editor.update(cx, |e, cx| e.go_to(at, window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-contents-heading");

        // What has a fill or an edge of its own on the page.
        let h = hub(true);
        h.lock().unwrap().entries.insert("Plans/blocks.md".into(), (false, "Blocks".into(), BLOCKS_DOC.into()));
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| docs.update(cx, |v, cx| v.reveal("Plans/blocks.md", window, cx)))
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-blocks");
        // The caret in a cell of its table: the cell's ring and the table's
        // bar, then the table as Markdown.
        for (markdown, name) in [(false, "docs-table-cell"), (true, "docs-table-markdown")] {
            let (handle, docs, _) = open_docs(self, &h);
            handle
                .update(&mut self.cx, |_, window, cx| docs.update(cx, |v, cx| v.reveal("Plans/blocks.md", window, cx)))
                .unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    let editor = docs.read(cx).doc_editor().expect("the document is open");
                    editor.update(cx, |e, cx| {
                        let doc = e.model.doc();
                        let row = *doc.tables()[0].end();
                        let at = doc.rows[row].table().expect("a table's row").cells[0].lines.end;
                        e.focus_at(false, window, cx);
                        e.model.select(at, at);
                        if markdown {
                            e.model.show_table_source();
                        }
                        cx.notify();
                    })
                })
                .unwrap();
            self.settle(handle);
            self.settle(handle);
            self.save(handle, name);
        }

        // A document's images: a screenshot beside it wider than the column,
        // two small ones side by side, and a missing one as its alt text.
        let root = std::env::temp_dir().join(format!("shelbi-visual-docs-images-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Plans/assets")).expect("the images' folder");
        let wide = image::RgbaImage::from_fn(1600, 700, |x, y| {
            image::Rgba([(40 + x / 20) as u8, (90 + y / 10) as u8, 160, 255])
        });
        wide.save(root.join("Plans/assets/screenshot.png")).expect("the screenshot");
        for (name, color) in [("ok.png", [60, 170, 90, 255]), ("warn.png", [220, 160, 40, 255])] {
            image::RgbaImage::from_pixel(96, 32, image::Rgba(color)).save(root.join(name)).expect("a badge");
        }
        let h = hub(true);
        {
            let mut hub = h.lock().unwrap();
            hub.status.as_mut().expect("set up").root = root.display().to_string();
            hub.entries.insert("Plans/images.md".into(), (false, "Images".into(), IMAGES_DOC.into()));
        }
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/images.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        self.settle(handle);
        self.save(handle, "docs-images");
        // The caret in the badges' row: its source, to edit.
        let at = IMAGES_DOC.find("![Passing]").expect("the badges");
        let (handle, docs, _) = open_docs(self, &h);
        handle
            .update(&mut self.cx, |_, window, cx| {
                docs.update(cx, |v, cx| v.reveal("Plans/images.md", window, cx))
            })
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                let editor = docs.read(cx).doc_editor().expect("the document is open");
                editor.update(cx, |e, cx| {
                    e.focus_at(false, window, cx);
                    e.model.select(at, at);
                })
            })
            .unwrap();
        self.settle(handle);
        self.save(handle, "docs-images-source");
        let _ = std::fs::remove_dir_all(&root);
        self.cx.update(|cx| cx.remove_global::<DocsPorts>());
    }

    /// The Reminders screen (no Figma frame; checked by eye), pinned at 3 PM:
    /// `reminders` with five pending reminders (Next up in 12m, two more
    /// today, one of them repeating, one tomorrow, one later in the week)
    /// and four fired ones (two today, two yesterday); `reminders-sheet`
    /// with the devbox one's sheet open; `reminders-overdue` with two past
    /// their time that the hub hasn't fired (Next up and the Overdue group);
    /// `reminders-repeating` with a repeating reminder up next;
    /// `reminders-empty` once there are none. The store and the history are
    /// written straight into the fixture project, as `shelbi remind` and the
    /// hub would. `SHELBI_VISUAL_ONLY=reminders` renders just these.
    fn reminders(&mut self) {
        use shelbi_state::awareness::{record_fired_reminders, update_awareness, FiredReminder, Reminder};
        let now = pinned_now();
        let mins = chrono::Duration::minutes;
        // Due `due` minutes from now, set `set` minutes ago.
        let reminder = |id: &str, text: &str, due: i64, set: i64, every_mins: Option<u64>| Reminder {
            id: id.into(),
            due_at: now + mins(due),
            text: text.into(),
            created_at: now - mins(set),
            every: every_mins.map(|m| std::time::Duration::from_secs(m * 60)),
        };
        let set = |reminders: Vec<Reminder>| {
            update_awareness(PROJECT, |store| {
                store.reminders = reminders;
                Ok(())
            })
            .expect("write the fixture awareness store")
        };
        let history = shelbi_state::awareness::reminder_history_path(PROJECT).expect("the history path");
        let fired = |r: Reminder| {
            let at = r.due_at;
            FiredReminder::fired(&r, at)
        };
        let day = 24 * 60;
        set(vec![
            reminder("r7", "Check PR #2424 CI and merge if green", 12, 48, None),
            reminder("r9", "Look at the devbox relay before the release goes out to the Homebrew tap", 207, 120, None),
            reminder("r10", "Nightly: check stale branches", 150, 6 * 60, Some(day as u64)),
            reminder("r11", "Ping the Homebrew tap PR", 18 * 60, 30, None),
            reminder("r14", "Draft the v0.15 release notes", 3 * day - 5 * 60, 60, None),
        ]);
        record_fired_reminders(
            PROJECT,
            vec![
                fired(reminder("r6", "Re-check alpha's build job", -298, 400, None)),
                fired(reminder("r5", "Look at release v0.14 CI", -405, 500, None)),
                fired(reminder("r3", "Morning summary for the user", -920, 1000, None)),
                fired(reminder("r10", "Nightly: check stale branches", -(day - 150), 2 * day, Some(day as u64))),
            ],
            now,
        )
        .expect("write the fixture reminder history");
        let handle = self.open();
        self.click(handle, View::Reminders);
        let view = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap().expect("the Reminders view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| view.read_with(cx, |v, _| v.model().rows().len() == 9));
        self.expect("reminders: the nine fixture reminders load", loaded);
        let (next, days, fired_days) = view.read_with(&self.cx, |v, _| {
            let m = v.model();
            let labels = |d: Vec<(usize, String)>| d.into_iter().map(|(_, l)| l).collect::<Vec<_>>();
            (
                m.next_up().map(|r| r.id.clone()),
                labels(m.agenda_days(now, &Local)),
                labels(m.fired_days(now, &Local)),
            )
        });
        self.expect("reminders: the soonest is up next", next.as_deref() == Some("r7"));
        self.expect(
            "reminders: the rest by day",
            days.len() == 3 && days[0] == "Today" && days[1] == "Tomorrow",
        );
        self.expect("reminders: fired by day", fired_days == ["Today", "Yesterday"]);
        self.save(handle, "reminders");

        let handle = self.open();
        self.click(handle, View::Reminders);
        let view = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap().expect("the Reminders view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| view.read_with(cx, |v, _| v.model().rows().len() == 9));
        self.expect("reminders-sheet: the reminders load", loaded);
        view.update(&mut self.cx, |v, cx| v.open_sheet_for_check("r9", cx));
        self.settle(handle);
        // The pane's slide runs on the executor's clock, not the one `settle`
        // moves.
        self.cx.advance_clock(crate::views::column_swap::SLIDE);
        self.settle(handle);
        self.save(handle, "reminders-sheet");

        // Two past their time, not yet fired (a hub that was down).
        let _ = std::fs::remove_file(&history);
        set(vec![
            reminder("r21", "Re-run the flaky desktop tests on alpha", -18, 60, None),
            reminder("r22", "Ask the user about the devbox disk", -6, 90, None),
            reminder("r23", "Check the Linear import finished", 40, 20, None),
        ]);
        let handle = self.open();
        self.click(handle, View::Reminders);
        let view = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap().expect("the Reminders view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| view.read_with(cx, |v, _| v.model().rows().len() == 3));
        self.expect("reminders-overdue: the reminders load", loaded);
        let overdue = view.read_with(&self.cx, |v, _| v.model().next_up().is_some_and(|r| r.overdue(now)));
        self.expect("reminders-overdue: the one up next is overdue", overdue);
        self.save(handle, "reminders-overdue");

        // A repeating reminder up next.
        set(vec![
            reminder("r30", "Hourly: post a digest of the workers' progress for the user", 25, 35, Some(60)),
            reminder("r31", "Nightly: check stale branches", 150, 6 * 60, Some(day as u64)),
            reminder("r32", "Look at the devbox relay", 207, 120, None),
        ]);
        let handle = self.open();
        self.click(handle, View::Reminders);
        let view = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap().expect("the Reminders view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| view.read_with(cx, |v, _| v.model().rows().len() == 3));
        self.expect("reminders-repeating: the reminders load", loaded);
        let repeating = view.read_with(&self.cx, |v, _| v.model().next_up().is_some_and(|r| r.every.is_some()));
        self.expect("reminders-repeating: the one up next repeats", repeating);
        self.save(handle, "reminders-repeating");

        set(Vec::new());
        let handle = self.open();
        self.click(handle, View::Reminders);
        let view = handle.update(&mut self.cx, |w, _, cx| w.offscreen_reminders(cx)).unwrap().expect("the Reminders view");
        let empty = self.wait(handle, Duration::from_secs(10), |cx| {
            view.read_with(cx, |v, _| *v.model() == shelbi_app::reminders::RemindersModel::Empty)
        });
        self.expect("reminders-empty: no reminders says so", empty);
        self.save(handle, "reminders-empty");
    }

    /// Save the window as `<screen>-<theme>.png` and close it.
    fn save(&mut self, handle: WindowHandle<ShelbiWindow>, screen: &str) {
        self.capture(handle, screen);
        self.cx
            .update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
        self.cx.run_until_parked();
    }

    /// Save the window as `<screen>-<theme>.png` as it draws at the run's
    /// clock now (no settle: a transition stays where it is).
    fn capture_frame(&mut self, handle: WindowHandle<ShelbiWindow>, screen: &str) {
        let window: AnyWindowHandle = handle.into();
        self.cx
            .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
            .unwrap();
        self.write_capture(window, screen);
    }

    /// Save the window as `<screen>-<theme>.png`, keeping it open.
    fn capture(&mut self, handle: WindowHandle<ShelbiWindow>, screen: &str) {
        self.settle(handle);
        let window: AnyWindowHandle = handle.into();
        self.write_capture(window, screen);
    }

    fn write_capture(&mut self, window: AnyWindowHandle, screen: &str) {
        self.write_capture_at(window, screen, WIDTH);
    }

    /// [`Self::write_capture`] for a window `width` points wide.
    fn write_capture_at(&mut self, window: AnyWindowHandle, screen: &str, width: u32) {
        crate::visual_sandbox::panic_if_asked(screen);
        let image = self.cx.capture_screenshot(window).expect("render to image");
        // Down to 1x, keeping the aspect: a window taller than the display
        // (the Workflow Form's 1283pt on a laptop) comes back clamped to it.
        let image = if self.native || image.width() == width {
            image
        } else {
            let height = image.height() * width / image.width();
            image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
        };
        let path = self.out.join(format!("{screen}-{}.png", self.theme));
        image.save(&path).expect("save the frame");
        println!("saved {} ({}x{})", path.display(), image.width(), image.height());
    }

    fn settings(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        // Each page with the settings sidebar in the column (General is the
        // Settings frame, 2165:545).
        for (page, screen) in [
            (SettingsPage::General, "settings-general"),
            (SettingsPage::Terminal, "settings-terminal"),
        ] {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(page, window, cx))
                .unwrap();
            self.save(handle, screen);
        }
        self.settings_focus();
        self.settings_general_states();
        self.settings_tailscale();
        self.settings_tailscale_ssh();
        // The Shelbi CLI field is read-only (`dt-cli-path-readonly`): there
        // is no focused state to draw.
        self.settings_project();
        self.settings_terminal_states();
        self.settings_orchestrator();
        self.settings_issues();
        self.settings_docs();
        self.settings_workflows();
        self.settings_agents();
        self.settings_workspaces();
        self.settings_keybindings();
        self.settings_scaffold();
        self.settings_feedback();
        self.settings_table();
        self.settings_controls();
        self.settings_narrow();
        self.components();
    }

    /// `state-settings-focus-{sidebar,page}`: which side of Settings has the
    /// keyboard, on General. Checked by eye.
    fn settings_focus(&mut self) {
        for side in ["sidebar", "page"] {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(crate::views::settings_nav::SettingsPage::General, window, cx)
                })
                .unwrap();
            self.settle(handle);
            if side == "page" {
                handle.update(&mut self.cx, |w, window, cx| w.offscreen_focus_settings_page(window, cx)).unwrap();
            }
            self.save(handle, &format!("state-settings-focus-{side}"));
        }
    }

    /// `state-settings-narrow-<page>`: every Settings page in a 940pt
    /// window (a window tiled at half a 1920pt screen), its 580pt column
    /// under the table's 640pt wrap, so each table keeps its name and
    /// actions and wraps the rest under the name (the redesign's cross-page
    /// polish, settings-redesign c16). Saved at the window's own width;
    /// checked by eye. `SHELBI_VISUAL_ONLY=settings-narrow` renders just
    /// these.
    fn settings_narrow(&mut self) {
        use crate::views::settings_nav::PageLook;
        const NARROW_W: f32 = SETTINGS_NARROW_W;
        // Agents draws the shipped agents (`settings_agents`' fixture).
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let (had_agents, had_workflows) = (agents.exists(), workflows.exists());
        crate::views::agents_state::fixture::write(&project_dir, PROJECT);
        for page in shelbi_app::settings::pages() {
            crate::theme::motion::reset_pointers();
            let root = self.root();
            let handle = self
                .cx
                .open_offscreen_window(size(px(NARROW_W), px(self.height as f32)), root)
                .expect("open the offscreen window");
            handle.update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(page, window, cx)).unwrap();
            self.settle(handle);
            let name = page.selector().trim_start_matches("settings-nav-");
            let window: AnyWindowHandle = handle.into();
            self.write_capture_at(window, &format!("state-settings-narrow-{name}"), NARROW_W as u32);
            self.cx.update_window(window, |_, window, _| window.remove_window()).unwrap();
            self.cx.run_until_parked();
        }
        if !had_workflows {
            let _ = std::fs::remove_dir_all(&workflows);
        }
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
    }

    /// `state-settings-general-*`: Settings ▸ General on the redesign's
    /// scaffold (`Plans/desktop-settings-redesign.md`, "General (Global)")
    /// in its states: `-end` scrolled to its end (Notifications),
    /// `-menu` its header ⋯ open (Open config.yaml), `-command` the Editor's
    /// Other command… field open under its Select. Checked by eye against
    /// the plan's wireframe.
    fn settings_general_states(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        for screen in ["state-settings-general-end", "state-settings-general-menu", "state-settings-general-command"] {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::General, window, cx))
                .unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, window, cx| {
                    let Some(v) = w.offscreen_settings() else { return };
                    v.update(cx, |v, cx| match screen {
                        "state-settings-general-end" => v.offscreen_scroll_to_end(cx),
                        "state-settings-general-menu" => v.offscreen_open_general_menu(cx),
                        _ => v.begin_command(shelbi_app::settings::general::ToolSetting::Editor, window, cx),
                    });
                })
                .unwrap();
            self.settle(handle);
            self.settle(handle);
            self.save(handle, screen);
        }
    }

    /// `state-settings-tailscale-*`: General's Tailscale group (its end) for
    /// each thing a look can find, Settings ▸ Workspaces' line, and Settings
    /// with no project (over the New tab). Nothing here looks for the real
    /// one.
    fn settings_tailscale(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::tailscale::{Reading, Tailscale};
        for (screen, enabled, found, page) in [
            ("state-settings-tailscale", true, Tailscale::Running, SettingsPage::General),
            ("state-settings-tailscale-off", false, Tailscale::Installed, SettingsPage::General),
            ("state-settings-tailscale-not-running", true, Tailscale::NotRunning, SettingsPage::General),
            ("state-settings-tailscale-not-found", true, Tailscale::NotFound, SettingsPage::General),
            ("state-settings-tailscale-workspaces", true, Tailscale::Running, SettingsPage::Workspaces),
            ("state-settings-tailscale-no-project", true, Tailscale::Running, SettingsPage::General),
        ] {
            let handle = self.open();
            if screen.ends_with("no-project") {
                handle.update(&mut self.cx, |w, window, cx| w.offscreen_new_tab(window, cx)).unwrap();
                self.settle(handle);
            }
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(page, window, cx))
                .unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, window, cx| {
                    let Some(v) = w.offscreen_settings() else { return };
                    v.update(cx, |v, cx| {
                        let mut cfg = shelbi_state::UserConfig::default();
                        cfg.tailscale.set_enabled(enabled);
                        v.load_config(cfg, window, cx);
                        v.tailscale_read(Some(Reading { found, machines: Vec::new(), again: std::time::Duration::from_secs(20) }), cx);
                    });
                })
                .unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, _, cx| {
                    let Some(v) = w.offscreen_settings() else { return };
                    v.update(cx, |v, cx| v.offscreen_scroll_to_end(cx));
                })
                .unwrap();
            self.settle(handle);
            self.settle(handle);
            self.save(handle, screen);
        }
    }

    /// `state-settings-tailscale-ssh*`: the machines' table with a row in
    /// every state, a machine's menu, and the dialog as it asks, waits for the
    /// approval, shows the rule, and shows the steps by hand.
    fn settings_tailscale_ssh(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::tailscale::{Reading, Tailscale};
        use shelbi_app::settings::tailscale_ssh::test_support::{by_hand, every_row, refused};
        use shelbi_app::settings::tailscale_ssh::{Phase, Progress, Turn};
        let link = crate::links::staged_approval("https://login.tailscale.com/a/1a2b3c4d5e6f");
        let waits = Phase::Running { progress: Progress::NeedsApproval { link }, cancelled: false };
        for (screen, menu, phase) in [
            ("state-settings-tailscale-ssh", false, None),
            ("state-settings-tailscale-ssh-menu", true, None),
            ("state-settings-tailscale-ssh-ask", false, Some(Phase::Ask)),
            ("state-settings-tailscale-ssh-approval", false, Some(waits)),
            ("state-settings-tailscale-ssh-rule", false, Some(Phase::Failed(refused("ohmacky")))),
            ("state-settings-tailscale-ssh-steps", false, Some(Phase::Failed(by_hand("ohmacky")))),
            ("state-settings-tailscale-ssh-done", false, Some(Phase::Done)),
            ("state-settings-tailscale-ssh-narrow", false, None),
            ("state-settings-tailscale-ssh-narrow-steps", false, Some(Phase::Failed(by_hand("ohmacky")))),
        ] {
            let is_narrow = screen.contains("-narrow");
            let handle = match is_narrow {
                false => self.open(),
                true => {
                    crate::theme::motion::reset_pointers();
                    let root = self.root();
                    let size = size(px(SETTINGS_NARROW_W), px(self.height as f32));
                    self.cx.open_offscreen_window(size, root).expect("open the offscreen window")
                }
            };
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::General, window, cx))
                .unwrap();
            self.settle(handle);
            let settings = handle.update(&mut self.cx, |w, _, _| w.offscreen_settings()).unwrap().expect("Settings");
            handle
                .update(&mut self.cx, |_, window, cx| {
                    settings.update(cx, |v, cx| {
                        let mut cfg = shelbi_state::UserConfig::default();
                        cfg.tailscale.set_ssh(true);
                        v.load_config(cfg, window, cx);
                        let again = std::time::Duration::from_secs(20);
                        v.tailscale_read(Some(Reading { found: Tailscale::Running, machines: every_row(), again }), cx);
                    })
                })
                .unwrap();
            self.settle(handle);
            handle.update(&mut self.cx, |_, _, cx| settings.update(cx, |v, cx| v.offscreen_scroll_to_end(cx))).unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    settings.update(cx, |v, cx| {
                        if menu {
                            // The one that also turns off.
                            let select = v.ssh_select("n-ours").expect("its menu");
                            select.update(cx, |s, cx| s.open(window, cx));
                        }
                        if phase.is_some() {
                            v.ask_ssh("n-ohmacky", Turn::On, window, cx);
                        }
                    })
                })
                .unwrap();
            self.settle(handle);
            if let Some(phase) = phase {
                let dialog = handle.update(&mut self.cx, |w, _, cx| w.ssh_dialog(cx)).unwrap().expect("the dialog");
                handle.update(&mut self.cx, |_, _, cx| dialog.update(cx, |d, cx| d.stage(phase, cx))).unwrap();
                self.settle(handle);
            }
            if is_narrow {
                self.write_capture_at(handle.into(), screen, SETTINGS_NARROW_W as u32);
                self.cx.update_window(handle.into(), |_, window, _| window.remove_window()).unwrap();
                self.cx.run_until_parked();
                continue;
            }
            self.save(handle, screen);
        }
    }

    /// `state-settings-table` and `state-settings-table-variants`: the
    /// Settings table component (`views/settings_ui/table.rs`) on sheets of
    /// its own, before any page draws it. The first: every cell type, a
    /// sorted column, a hovered row (actions shown), the keyboard's row,
    /// then empty, loading and failed; the second: the narrow wrap (a menu
    /// held open), the reorder variant's handle and drop line, and the draft
    /// row with its error. `SHELBI_VISUAL_ONLY=settings-table` renders just
    /// these.
    fn settings_table(&mut self) {
        use crate::views::settings_ui::table::gallery::{hold_hover, Sheet, TableGallery, SHEET_H, SHEET_W};
        for (sheet, screen) in [
            (Sheet::Cells, "state-settings-table"),
            (Sheet::Variants, "state-settings-table-variants"),
        ] {
            crate::theme::motion::reset_pointers();
            hold_hover(sheet);
            let handle = self
                .cx
                .open_offscreen_window(size(px(SHEET_W), px(SHEET_H)), move |window, cx| {
                    cx.new(|cx| TableGallery::new(sheet, window, cx))
                })
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            self.write_sized(window, screen, SHEET_W as u32);
            self.cx
                .update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            self.cx.run_until_parked();
        }
        crate::theme::motion::reset_pointers();
    }

    /// Settings ▸ Project (`settings-redesign-c08`) on the Settings
    /// scaffold: the fixture project's YAML as the page first draws it
    /// (`settings-project`) and with icons (`settings-project-icons`,
    /// `state-project-icon-missing`, `state-settings-narrow-project-icons`),
    /// then a refused interval's error line, a failed write's callout and the header's ⋯ menu open
    /// (`state-project-errors`), and a code host that can't be used
    /// (`state-project-code-host`).
    fn settings_project(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::orchestrator::SaveStatus;
        use shelbi_app::settings::properties::Text;
        use shelbi_state::git_host::{Capabilities, Cause, Problem};
        let show = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Properties, window, cx))
                .unwrap();
            run.settle(handle);
            handle
        };
        let open = |run: &mut Self| {
            let handle = run.open();
            show(run, handle)
        };
        let page = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).properties()))
                .unwrap()
                .expect("Settings is open")
        };
        let code_host = |run: &mut Self, handle: WindowHandle<ShelbiWindow>, found: Capabilities| {
            let properties = page(run, handle);
            handle
                .update(&mut run.cx, |_, _, cx| properties.update(cx, |p, cx| p.offscreen_code_host(found, cx)))
                .unwrap();
            run.settle(handle);
        };
        let handle = open(self);
        code_host(self, handle, Capabilities::Github);
        let loaded = page(self, handle).read_with(&self.cx, |p, _| p.form().editable());
        self.expect("settings-project: the project's YAML reads", loaded);
        self.save(handle, "settings-project");

        // Its icons (`project-icons`): one for each mode, then one for both and
        // a dark one whose file has gone.
        let screens = [
            ("settings-project-icons", false, false),
            ("state-project-icon-missing", true, false),
            ("state-settings-narrow-project-icons", false, true),
        ];
        for (screen, gone, narrow) in screens {
            let handle = if narrow {
                let root = self.root();
                let sized = size(px(SETTINGS_NARROW_W), px(self.height as f32));
                let handle = self.cx.open_offscreen_window(sized, root).expect("open the offscreen window");
                show(self, handle)
            } else {
                open(self)
            };
            code_host(self, handle, Capabilities::Github);
            let properties = page(self, handle);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    let logo = |color: &str| {
                        format!("<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 32 32'><path d='M16 2 30 28H2z' fill='{color}'/></svg>")
                    };
                    let (light, dark) = (logo("#18181b"), logo("#fafafa"));
                    let key = properties.update(cx, |p, cx| {
                        p.offscreen_icons("site/public/images/icon.svg", "site/public/images/icon-dark.svg", cx)
                    });
                    let dark = (!gone).then_some(dark.as_bytes());
                    crate::project_icons::stage(&key, Some(light.as_bytes()), dark, window.scale_factor(), cx);
                    if gone {
                        crate::project_icons::stage_problem(&key, true, "The file is missing.", cx);
                    }
                })
                .unwrap();
            if narrow {
                self.settle(handle);
                self.write_capture_at(handle.into(), screen, SETTINGS_NARROW_W as u32);
                self.cx.update_window(handle.into(), |_, window, _| window.remove_window()).unwrap();
            } else {
                self.save(handle, screen);
            }
        }

        let handle = open(self);
        let problem = Problem { cause: Cause::NotSignedIn, folder: "/work/my-project".into(), on_github: true };
        code_host(self, handle, Capabilities::Problem(problem));
        self.save(handle, "state-project-code-host");

        let handle = open(self);
        code_host(self, handle, Capabilities::Github);
        let properties = page(self, handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                properties.update(cx, |p, cx| {
                    p.offscreen_enter(Text::PollInterval, "0", window, cx);
                    p.offscreen_failed("The project's YAML changed since it was loaded.", window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        let ok = properties.read_with(&self.cx, |p, _| {
            p.form().error(Text::PollInterval).is_some() && matches!(p.form().status(), SaveStatus::Failed(_))
        });
        self.expect("state-project-errors: the interval is refused and the write failed", ok);
        self.save(handle, "state-project-errors");
    }

    /// Settings ▸ Orchestrator (`settings-redesign-c08`): the fixture
    /// project's event delivery (Heartbeat), as the page first draws it,
    /// then mid-restart (the button's Restarting…) and after a failed one
    /// (its callout). `SHELBI_VISUAL_ONLY=settings-project` renders
    /// these with Project's.
    fn settings_orchestrator(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        // A frame's restart: none, still running, or finished with this.
        type Restart = Option<Option<Result<(), String>>>;
        let frames: [(&str, Restart); 3] = [
            ("settings-orchestrator", None),
            ("state-orchestrator-restarting", Some(None)),
            ("state-orchestrator-restart-failed", Some(Some(Err("the orchestrator didn't hand off within 60s".into())))),
        ];
        for (screen, restart) in frames {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Orchestrator, window, cx))
                .unwrap();
            self.settle(handle);
            if let Some(result) = restart {
                let page = handle
                    .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).orchestrator()))
                    .unwrap()
                    .expect("Settings is open");
                page.update(&mut self.cx, |p, cx| p.offscreen_restart(result, cx));
                self.settle(handle);
            }
            self.save(handle, screen);
        }
    }

    /// Settings ▸ Terminal's states (`settings-redesign-c06`; the page as it
    /// opens is `settings-terminal`): the sections scrolled beside the held
    /// preview with a customized color and one that isn't a color
    /// (`state-settings-terminal-scrolled`), and the Option key's Select open
    /// (`state-settings-terminal-option`, the Mac's). Each again in the
    /// narrow window, where the preview is held over the sections instead
    /// (`state-settings-narrow-terminal-scrolled`, `-option`; the page as it
    /// opens there is `settings_narrow`'s `state-settings-narrow-terminal`).
    /// And in the narrowest window that keeps two columns, with the page as
    /// it opens there (`state-settings-tightest-terminal`, `-scrolled`,
    /// `-option`). `SHELBI_VISUAL_ONLY=settings-terminal` renders these and
    /// that.
    fn settings_terminal_states(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        let screens: &[&str] = if crate::keys::MAC {
            &["state-settings-terminal-scrolled", "state-settings-terminal-option"]
        } else {
            &["state-settings-terminal-scrolled"]
        };
        // The 1440pt window, the narrowest that keeps two columns (its
        // page as it opens too), and the narrow one-column window.
        // A window's width and its frames' name prefix (`None`: the
        // 1440pt window, the frames as named), and its frames.
        type Frames<'a> = (Option<(f32, &'a str)>, &'a [&'a str]);
        let windows: [Frames; 3] = [
            (None, screens),
            (Some((SETTINGS_TWO_COLUMN_MIN_W, "state-settings-tightest-")), &["settings-terminal", screens[0], "state-settings-terminal-option"][..screens.len() + 1]),
            (Some((SETTINGS_NARROW_W, "state-settings-narrow-")), screens),
        ];
        for (width, screen) in windows.into_iter().flat_map(|(w, s)| s.iter().map(move |s| (w, *s))) {
            let handle = if let Some((w, _)) = width {
                crate::theme::motion::reset_pointers();
                let root = self.root();
                self.cx
                    .open_offscreen_window(size(px(w), px(self.height as f32)), root)
                    .expect("open the offscreen window")
            } else {
                self.open()
            };
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Terminal, window, cx))
                .unwrap();
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, window, cx| {
                    if let Some(v) = w.offscreen_settings() {
                        v.update(cx, |v, cx| match screen {
                            "settings-terminal" => {}
                            "state-settings-terminal-option" => v.offscreen_open_option_select(window, cx),
                            _ => v.offscreen_terminal_edited(window, cx),
                        });
                    }
                })
                .unwrap();
            self.settle(handle);
            self.settle(handle);
            if let Some((w, prefix)) = width {
                let window: AnyWindowHandle = handle.into();
                let name = format!("{prefix}{}", screen.trim_start_matches("state-settings-").trim_start_matches("settings-"));
                self.write_capture_at(window, &name, w as u32);
                self.cx.update_window(window, |_, window, _| window.remove_window()).unwrap();
                self.cx.run_until_parked();
            } else {
                self.save(handle, screen);
            }
        }
    }

    /// Settings ▸ Documentation (`settings-redesign-c10`), over the fixture
    /// project's YAML with a `docs:` block of the frame's own and a hub
    /// that answers with a fixed status: set up on its orphan branch and
    /// synced 2 minutes ago (`settings-docs`); a project with no docs yet
    /// (`settings-docs-setup`); a folder whose last sync failed, its pull
    /// request open and a refused folder typed (`settings-docs-folder`);
    /// Shelbi's folder, with no sync (`settings-docs-state`).
    /// `SHELBI_VISUAL_ONLY=settings-docs` renders just these.
    fn settings_docs(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::docs::{DocsReply, DocsStatus, SyncState};
        use shelbi_core::{DocsConfig, DocsSource, DocsSyncMode};
        let synced = (chrono::Utc::now() - chrono::Duration::minutes(2)).to_rfc3339();
        for screen in [
            "settings-docs",
            "settings-docs-setup",
            "settings-docs-setup-progress",
            "settings-docs-setup-failed",
            "settings-docs-folder",
            "settings-docs-state",
        ] {
            let (block, status) = match screen {
                "settings-docs-state" => (
                    Some(DocsConfig {
                        source: DocsSource::State,
                        ..DocsConfig::default()
                    }),
                    DocsStatus {
                        set_up: true,
                        state: SyncState::Synced,
                        source: "state".into(),
                        root: "/Users/jlong/.shelbi/projects/shelbi/docs-state".into(),
                        ..DocsStatus::not_set_up()
                    },
                ),
                "settings-docs" => (
                    Some(DocsConfig {
                        source: DocsSource::Branch,
                        branch: Some("docs/planning".into()),
                        path: None,
                        sync: DocsSyncMode::Auto,
                    }),
                    DocsStatus {
                        set_up: true,
                        state: SyncState::Synced,
                        auto: true,
                        source: "branch".into(),
                        branch: "docs/planning".into(),
                        root: "/Users/jlong/.shelbi/projects/shelbi/docs".into(),
                        last_synced: Some(synced.clone()),
                        ..DocsStatus::not_set_up()
                    },
                ),
                "settings-docs-setup" => (None, DocsStatus::not_set_up()),
                "settings-docs-setup-progress" => (None, setting_up_docs()),
                "settings-docs-setup-failed" => (None, docs_setup_failed()),
                _ => (
                    Some(DocsConfig {
                        source: DocsSource::Folder,
                        branch: None,
                        path: Some("docs".into()),
                        sync: DocsSyncMode::Manual,
                    }),
                    DocsStatus {
                        set_up: true,
                        state: SyncState::Error("git push was rejected (non-fast-forward)".into()),
                        auto: false,
                        source: "folder".into(),
                        root: "/Users/jlong/Workspaces/shelbi/docs".into(),
                        last_synced: Some(synced.clone()),
                        pull_request: Some("https://github.com/jlong/shelbi/pull/2531".into()),
                        ..DocsStatus::not_set_up()
                    },
                ),
            };
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Docs, window, cx))
                .unwrap();
            self.settle(handle);
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).docs()))
                .unwrap()
                .expect("Settings is open");
            let ask: shelbi_app::settings::docs::Ask = Arc::new(move |_| DocsReply::Status(status.clone()));
            handle
                .update(&mut self.cx, |_, window, cx| {
                    page.update(cx, |p, cx| p.offscreen_ports(block, ask, window, cx))
                })
                .unwrap();
            let loaded = self.wait(handle, Duration::from_secs(10), |cx| {
                page.read_with(cx, |p, _| p.form().config().is_some() && p.form().hub().is_some())
            });
            self.expect(&format!("{screen}: the config and the hub's status read"), loaded);
            if screen == "settings-docs-folder" {
                handle
                    .update(&mut self.cx, |_, window, cx| page.update(cx, |p, cx| p.offscreen_type("../out", window, cx)))
                    .unwrap();
                self.settle(handle);
            }
            self.save(handle, screen);
        }
    }

    /// Settings ▸ Issues (`settings-redesign-c09`): the local board as the
    /// fixture project reads (`settings-issues`), and a GitHub draft over
    /// it, the form bar showing (`settings-issues-github`). The Linear
    /// states are `linear_windows`' `settings-tracker-*`.
    /// `SHELBI_VISUAL_ONLY=settings-issues` renders these and those.
    fn settings_issues(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::add_project_wizard::Tracker;
        for screen in ["settings-issues", "settings-issues-github"] {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Issues, window, cx))
                .unwrap();
            self.settle(handle);
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).issues()))
                .unwrap()
                .expect("Settings is open");
            let section = page.read_with(&self.cx, |p, _| p.tracker());
            if screen == "settings-issues-github" {
                handle
                    .update(&mut self.cx, |_, window, cx| {
                        section.update(cx, |s, cx| {
                            s.set_service(shelbi_app::settings::tracker::TrackerService {
                                connect: Arc::new(|_| {
                                    Err(shelbi_app::tracker_connect::ConnectError::Failed("offscreen".into()))
                                }),
                                linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
                                github: Arc::new(shelbi_app::github_setup::fixture::answer),
                                sync_statuses: Arc::new(|| shelbi_app::tracker_connect::StatusSync::NotNeeded),
                                preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
                                local_issues: Arc::new(|| Ok(Default::default())),
                                move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
                                rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
                            });
                            s.select(Tracker::Github, window, cx);
                            s.offscreen_type_repo("jlong/shelbi", window, cx);
                        })
                    })
                    .unwrap();
                self.settle(handle);
            }
            let ok = section.read_with(&self.cx, |s, _| match screen {
                "settings-issues-github" => s.form().dirty(),
                _ => s.form().loaded() && s.form().tracker() == Tracker::FileSystem,
            });
            self.expect(&format!("{screen}: the section's state"), ok);
            self.save(handle, screen);
        }
        self.settings_board_rules();
    }

    /// Settings ▸ Issues' Board rules (`tmr-settings-desktop`) over a GitHub
    /// board holding the fixture's rules: the list (an exclude rule, one
    /// that is off, a broken one), the builder on an include rule and on an
    /// exclude rule, and a new rule's builder whose login can't read GitHub
    /// Projects (Grant access).
    fn settings_board_rules(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::board_rules::{fixture, Saved};
        /// A frame: its name, the builder it opens (the rule, exclude for a
        /// new one) and whether the login can read Projects.
        type Screen = (&'static str, Option<(Option<usize>, bool)>, bool);
        let screens: [Screen; 4] = [
            ("settings-issues-rules", None, true),
            ("settings-issues-rule-builder", Some((Some(0), false)), true),
            ("settings-issues-rule-exclude", Some((Some(3), false)), true),
            ("settings-issues-rule-grant", Some((None, false)), false),
        ];
        for (screen, open, granted) in screens {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Issues, window, cx))
                .unwrap();
            self.settle(handle);
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).issues()))
                .unwrap()
                .expect("Settings is open");
            let section = page.read_with(&self.cx, |p, _| p.tracker());
            let cfg = shelbi_core::IssueTrackerConfig {
                backend: shelbi_core::IssueTrackerBackend::Github,
                github: Some(shelbi_core::GithubConnection {
                    rules: fixture::rules(),
                    ..shelbi_core::GithubConnection::for_repo("jlong/shelbi")
                }),
                ..shelbi_core::IssueTrackerConfig::default()
            };
            handle
                .update(&mut self.cx, |_, window, cx| {
                    section.update(cx, |s, cx| {
                        s.set_service(shelbi_app::settings::tracker::TrackerService {
                            connect: Arc::new(|_| Err(shelbi_app::tracker_connect::ConnectError::Failed("offscreen".into()))),
                            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
                            github: Arc::new(shelbi_app::github_setup::fixture::answer),
                            sync_statuses: Arc::new(|| shelbi_app::tracker_connect::StatusSync::NotNeeded),
                            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
                            local_issues: Arc::new(|| Ok(Default::default())),
                            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
                            rules: Arc::new(move |req| {
                                fixture::answer_with(req, granted, &|_| {
                                    Ok(Saved { file: "my-project.yaml".into(), warnings: Vec::new() })
                                })
                            }),
                        });
                        s.load(&cfg, window, cx);
                    })
                })
                .unwrap();
            self.settle(handle);
            if let Some((index, exclude)) = open {
                handle
                    .update(&mut self.cx, |_, window, cx| section.update(cx, |s, cx| s.board_open(index, exclude, window, cx)))
                    .unwrap();
                self.settle(handle);
                self.settle(handle);
            } else {
                handle.update(&mut self.cx, |_, _, cx| section.update(cx, |s, cx| s.offscreen_scroll_to_board(cx))).unwrap();
                self.settle(handle);
            }
            let ok = section.read_with(&self.cx, |s, cx| {
                let counted = matches!(s.board_rules().counts(), shelbi_app::settings::board_rules::Counts::Loaded(_));
                match (open, s.rule_sheet()) {
                    (None, None) => counted && s.board_rules().rows().iter().any(|r| r.broken.is_some()),
                    (Some(_), Some(sheet)) => {
                        let b = sheet.read(cx).builder();
                        b.choices().loaded().is_some() && b.preview_lines().is_some() && b.offers_grant() == !granted
                    }
                    _ => false,
                }
            });
            self.expect(&format!("{screen}: the rules' state"), ok);
            self.save(handle, screen);
        }
    }

    /// Settings ▸ Workflows (the Index frame, 2301:5824, reference
    /// `workflows/1-index.png`) over the frame's workflows and statuses,
    /// written for this screen only: the other screens keep the built-in
    /// workflow.
    fn settings_workflows(&mut self) {
        self.settings_workflows_with(true);
    }

    /// [`Self::settings_workflows`]'s fixture around the page's frames
    /// ([`Self::workflows_page`]), and the editor's (`editors`).
    /// `SHELBI_VISUAL_ONLY=workflows` renders just the page's, and the
    /// managed catalog's ([`Self::settings_statuses_managed`]).
    fn settings_workflows_with(&mut self, editors: bool) {
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        crate::views::workflows_state::fixture::write(&project_dir);
        self.workflows_page();
        if editors {
            self.workflow_builder();
            self.workflow_form();
            self.workflows_tracked();
        }
        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
    }

    /// Settings ▸ Workflows' frames (settings-redesign c14), over the
    /// fixture's workflows: the page (`settings-workflows`), a workflow's ⋮
    /// (`state-workflows-menu`), the header's ⋯ (`state-workflows-page-menu`),
    /// the draft rows (`state-workflows-draft`, `state-statuses-draft`) and
    /// Delete workflow's confirm (`state-workflows-delete`).
    fn workflows_page(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        for screen in [
            "settings-workflows",
            "state-workflows-menu",
            "state-workflows-page-menu",
            "state-workflows-draft",
            "state-statuses-draft",
            "state-workflows-delete",
        ] {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(SettingsPage::Workflows, window, cx)
                })
                .unwrap();
            self.settle(handle);
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).workflows()))
                .unwrap()
                .expect("Settings is open");
            let loaded = page.read_with(&self.cx, |p, _| p.state().config().is_some());
            self.expect(&format!("{screen}: the workflows read"), loaded);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    page.update(cx, |p, cx| match screen {
                        "state-workflows-menu" => p.offscreen_open_menu("subtask", cx),
                        "state-workflows-page-menu" => p.offscreen_open_page_menu(cx),
                        "state-workflows-draft" => p.offscreen_draft(false, window, cx),
                        "state-statuses-draft" => p.offscreen_draft(true, window, cx),
                        "state-workflows-delete" => p.offscreen_confirm_delete("subtask", window, cx),
                        _ => {}
                    })
                })
                .unwrap();
            self.settle(handle);
            self.save(handle, screen);
        }
    }

    /// Just the workflow editor's frames (Builder and Form), over the same
    /// fixture Settings ▸ Workflows writes for them
    /// (`SHELBI_VISUAL_ONLY=workflow-editor`).
    fn workflow_editor_frames(&mut self) {
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        crate::views::workflows_state::fixture::write(&project_dir);
        self.workflow_builder();
        self.workflow_form();
        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
    }

    /// Switch orchestrator mid-run (no Figma frame; checked by eye): Codex
    /// chosen, the daemon writing the handoff. The progress line spins; the
    /// button is Switch without handoff, with no spinner of its own. Saved as
    /// `state-orchestrator-switch-running`.
    /// `SHELBI_VISUAL_ONLY=orchestrator-switch` renders just this.
    fn orchestrator_switch_running(&mut self, orch: &View) {
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.open_orchestrator_switch(window, cx))
            .unwrap();
        let panel = handle
            .update(&mut self.cx, |w, _, _| w.orchestrator_switch())
            .unwrap()
            .expect("the switch panel");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| panel.read_with(cx, |p, _| p.state().is_loaded()));
        self.expect("orchestrator-switch: the agents read", loaded);
        let running = panel.update(&mut self.cx, |p, cx| {
            let state = p.state_mut();
            let to = if state.current().is_some_and(|(r, _)| r == shelbi_core::RunnerKind::Codex) {
                shelbi_core::RunnerKind::Claude
            } else {
                shelbi_core::RunnerKind::Codex
            };
            state.select_runner(to);
            let begun = state.begin().is_some();
            state.progress(&shelbi_proto::control::SwitchPhase::Handoff.token());
            cx.notify();
            begun
        });
        self.expect("orchestrator-switch: a switch runs", running);
        self.save(handle, "state-orchestrator-switch-running");
        self.orchestrator_switch_out_of_usage(orch, true);
        self.orchestrator_switch_out_of_usage(orch, false);
    }

    /// The same panel for a session that is out of usage. When its conversation
    /// is `readable`, the body says that the new provider reads it
    /// (`switch-reads-history`, saved as `state-orchestrator-switch-reads`);
    /// otherwise the warning and Switch without handoff
    /// (`switch-without-handoff`, `state-orchestrator-switch-out-of-usage`).
    fn orchestrator_switch_out_of_usage(&mut self, orch: &View, readable: bool) {
        use shelbi_app::orchestrator_switch::{LimitFound, SessionCheck, SwitchReply};
        self.cx.update(|cx| {
            cx.set_global(crate::views::orchestrator_switch::SwitchAskerGlobal(Arc::new(move |_, _| {
                SwitchReply::Checked(SessionCheck {
                    limit: Some(LimitFound {
                        runner: "codex".into(),
                        limit: None,
                        resets: Some("11pm (America/New_York)".into()),
                    }),
                    conversation_readable: readable,
                    ..Default::default()
                })
            })))
        });
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.open_orchestrator_switch(window, cx))
            .unwrap();
        let panel = handle
            .update(&mut self.cx, |w, _, _| w.orchestrator_switch())
            .unwrap()
            .expect("the switch panel");
        let warned = self.wait(handle, Duration::from_secs(10), |cx| {
            panel.read_with(cx, |p, _| p.state().is_loaded() && p.state().warning().is_some() != readable)
        });
        self.expect("orchestrator-switch: the out-of-usage warning, or none", warned);
        panel.update(&mut self.cx, |p, cx| p.select_runner(shelbi_core::RunnerKind::Claude, cx));
        let name = if readable { "state-orchestrator-switch-reads" } else { "state-orchestrator-switch-out-of-usage" };
        self.save(handle, name);
    }

    /// The Orchestrator view's onboarding (`orch-onboarding`): the
    /// Welcome (2709:10719), Choose provider and model (2709:11068) and
    /// Review instructions (2709:11492) frames, over the fixture project's
    /// shipped orchestrator (Continue writes into the run's sandbox home).
    fn orchestrator_onboarding(&mut self, orch: &View) {
        use crate::views::onboarding::OnboardingView;
        type Step = dyn Fn(&mut OnboardingView, &mut gpui::Window, &mut gpui::Context<OnboardingView>);
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        crate::views::agents_state::fixture::write(&project_dir, PROJECT);
        let shot = |run: &mut Self, screen: &str, steps: &[&Step]| {
            let handle = run.open();
            run.click(handle, orch.clone());
            let view = handle.update(&mut run.cx, |w, window, cx| w.offscreen_onboarding(window, cx)).unwrap();
            run.settle(handle);
            for step in steps {
                handle.update(&mut run.cx, |_, window, cx| view.update(cx, |v, cx| step(v, window, cx))).unwrap();
                run.settle(handle);
            }
            run.save(handle, screen);
        };
        shot(self, "orchestrator-onboarding-1-welcome", &[]);
        // The fixture project runs Codex; the frames show Claude Code on
        // Opus, chosen here (nothing is written before Continue).
        let choose: &Step = &|v, window, cx| {
            v.get_started(window, cx);
            v.select_runner(shelbi_core::RunnerKind::Claude, cx);
            v.select_model(Some("opus".into()), cx);
        };
        shot(self, "orchestrator-onboarding-2-harness", &[choose]);
        shot(self, "orchestrator-onboarding-3-instructions", &[choose, &|v, window, cx| v.continue_(window, cx)]);
        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
    }

    /// Settings ▸ Agents (the Agents frame, 2377:41040, reference
    /// `agents/1-agents-index.png`) over the frame's agents
    /// (`agents_state::fixture`: the shipped six, the orchestrator and the
    /// review agent customized, the Workflows fixture assigning them), and
    /// its states no frame draws (`state-agents-*`, checked by eye): the
    /// orchestrator's ⋮ menu (Delete disabled, Reset offered), a reset
    /// waiting in the confirm dialog, Duplicate's draft row with the header
    /// saying Saved, and the shared instructions' editor. Since the
    /// Settings redesign the page is on its scaffold, so `settings-agents`
    /// no longer matches the Figma frame. Written for these screens only.
    fn settings_agents(&mut self) {
        use crate::views::agents_state::Confirm;
        use crate::views::settings_nav::SettingsPage;
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        crate::views::agents_state::fixture::write(&project_dir, PROJECT);
        let open = |run: &mut Self| {
            let handle = run.open();
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Agents, window, cx))
                .unwrap();
            run.settle(handle);
            handle
        };
        let page = |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
            handle
                .update(&mut run.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).agents()))
                .unwrap()
                .expect("Settings is open")
        };
        let handle = open(self);
        let loaded = page(self, handle).read_with(&self.cx, |p, _| p.state().agents().len());
        self.expect("settings-agents: the six shipped agents", loaded == 6);
        self.save(handle, "settings-agents");

        let handle = open(self);
        let agents_page = page(self, handle);
        agents_page.update(&mut self.cx, |p, cx| p.offscreen_open_menu("orchestrator", cx));
        self.save(handle, "state-agents-menu");

        let handle = open(self);
        let agents_page = page(self, handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                agents_page.update(cx, |p, cx| p.offscreen_ask(Confirm::Reset("orchestrator".into()), window, cx))
            })
            .unwrap();
        self.save(handle, "state-agents-confirm");

        // Duplicate's draft row at the table's top, the header saying Saved.
        let handle = open(self);
        let agents_page = page(self, handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                agents_page.update(cx, |p, cx| {
                    p.offscreen_draft(Some("developer"), window, cx);
                    p.offscreen_saved(cx);
                })
            })
            .unwrap();
        self.save(handle, "state-agents-draft");

        let handle = open(self);
        let agents_page = page(self, handle);
        handle
            .update(&mut self.cx, |_, window, cx| {
                agents_page.update(cx, |p, cx| p.offscreen_edit_shared(window, cx))
            })
            .unwrap();
        self.save(handle, "state-agents-shared-editor");

        self.agent_details();

        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
    }

    /// Settings ▸ Workspaces (the Workspaces frame, 2523:8879) over the
    /// fixture project's pool: four workspaces on the hub and one on the gpu
    /// box, which answers reachable. The frame's names, paths and slots are
    /// its own sample data; the layout and styling are what compare. Its
    /// states no frame draws (`state-workspaces-*`, checked by eye): the gpu
    /// box unreachable, a workspace's ⋮ menu, the header's ⋯ menu and the
    /// header's Saved. Since the Settings redesign the page follows
    /// `docs:Plans/desktop-settings-redesign.md`, not the Figma frame.
    ///
    /// Then its dialogs (`dt-workspace-settings-forms`): New workspace
    /// (2528:9683) and Edit workspace over alpha (2526:9184), and, checked by
    /// eye, New with the Machine picker open and the removal's confirmation.
    fn settings_workspaces(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::workspaces::{Intent, MachineStatus};
        let down = shelbi_core::Reachability::unreachable("ssh: connect to host gpu.lan port 22: Operation timed out");
        let up = || shelbi_core::Reachability::Reachable;
        for (screen, reachability, want, menu, dialog) in [
            ("settings-workspaces", up(), "Reachable", false, None),
            ("state-workspaces-unreachable", down, "Unreachable", false, None),
            ("state-workspaces-offline", offline_two_hours(), "Offline", false, None),
            ("state-workspaces-menu", up(), "Reachable", true, None),
            ("settings-workspaces-new", up(), "Reachable", false, Some(Intent::NewWorkspace)),
            ("settings-workspaces-edit", up(), "Reachable", false, Some(Intent::EditWorkspace("alpha".into()))),
            ("state-workspaces-new-picker", up(), "Reachable", true, Some(Intent::NewWorkspace)),
            ("state-workspaces-remove", up(), "Reachable", false, Some(Intent::RemoveWorkspace("alpha".into()))),
            // The header's ⋯ (Open the pool's file), and Saved after a
            // dialog's change (settings-redesign c13).
            ("state-workspaces-page-menu", up(), "Reachable", false, None),
            ("state-workspaces-saved", up(), "Reachable", false, None),
        ] {
            crate::views::machines::stub_reachability(reachability);
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(SettingsPage::Workspaces, window, cx)
                })
                .unwrap();
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).workspaces()))
                .unwrap()
                .expect("Settings is open");
            let ready = self.wait(handle, Duration::from_secs(10), |cx| {
                page.update(cx, |p, cx| {
                    p.take_probes(cx);
                    let state = p.state();
                    state.index().is_some_and(|i| {
                        i.workspaces.len() == 5
                            && i.machines.get(1).is_some_and(|m| {
                                let status = state.status(m);
                                status != MachineStatus::Checking && status.label() == want
                            })
                    })
                })
            });
            self.expect(&format!("{screen}: five workspaces, the gpu box {want}"), ready);
            match dialog {
                Some(intent) => {
                    handle
                        .update(&mut self.cx, |w, window, cx| w.offscreen_open_pool_form(intent, menu, window, cx))
                        .unwrap();
                    self.settle(handle);
                }
                None if menu => page.update(&mut self.cx, |p, cx| p.offscreen_open_menu("alpha", cx)),
                None if screen == "state-workspaces-page-menu" => {
                    page.update(&mut self.cx, |p, cx| p.offscreen_open_page_menu(cx))
                }
                None if screen == "state-workspaces-saved" => page.update(&mut self.cx, |p, cx| p.offscreen_saved(cx)),
                None => {}
            }
            self.save(handle, screen);
        }
        crate::views::machines::stub_reachability(shelbi_core::Reachability::Reachable);
        self.machine_forms();
    }

    /// Contact Us (`dt-feedback-dialog`) over the orchestrator, checked by
    /// eye (the Figma file has no frame for it): fresh (`state-feedback`,
    /// Name focused), the fields filled and a send refused
    /// (`state-feedback-error`, the 429), a send out
    /// (`state-feedback-sending`), and the thank-you
    /// (`state-feedback-thanks`). Its sends go to a fake endpoint.
    /// `SHELBI_VISUAL_ONLY=feedback` renders just these.
    fn feedback_states(&mut self) {
        use crate::platform::feedback::{Client, FeedbackGlobal, FeedbackService, HttpResponse, Os, SystemInfo};
        let orch = View::Session("orch".into());
        for (screen, status, sends) in [
            ("state-feedback", 200, false),
            ("state-feedback-error", 429, true),
            ("state-feedback-sending", 0, true),
            ("state-feedback-thanks", 200, true),
        ] {
            self.cx.update(|cx| {
                cx.set_global(FeedbackGlobal(FeedbackService {
                    client: Client::Desktop,
                    transport: std::sync::Arc::new(move |_: &str| {
                        Ok(HttpResponse {
                            status,
                            body: String::new(),
                        })
                    }),
                    system: std::sync::Arc::new(|| SystemInfo {
                        app_version: "0.0.0".into(),
                        os: Os::MacOs("15.0.0".into()),
                    }),
                    now: std::sync::Arc::new(|| "2026-10-27T12:00:00Z".into()),
                    remembered: None,
                }))
            });
            let handle = self.open();
            self.click(handle, orch.clone());
            self.settle(handle);
            let dialog = handle
                .update(&mut self.cx, |w, window, cx| {
                    w.open_feedback(window, cx);
                    w.offscreen_feedback()
                })
                .unwrap()
                .expect("Contact Us opened");
            if sends {
                handle
                    .update(&mut self.cx, |_, window, cx| {
                        dialog.update(cx, |d, cx| {
                            d.offscreen_fill(
                                "Ada Lovelace",
                                "ada@example.com",
                                "The board stops refreshing after the laptop sleeps.",
                                window,
                                cx,
                            );
                            // The sending frame holds the send out.
                            d.offscreen_send(status == 0, window, cx);
                        })
                    })
                    .unwrap();
            }
            self.settle(handle);
            self.save(handle, screen);
        }
        self.cx.update(|cx| cx.remove_global::<FeedbackGlobal>());
    }

    /// New task (`new-task-dialog`, Figma "New task · Dark" `2730:10845`)
    /// over the Issues board, filled as the frame shows it, the keyboard in
    /// Title (`state-new-task`); and with the write-up switched on
    /// (`state-new-task-write-up`, checked by eye).
    /// `SHELBI_VISUAL_ONLY=new-task` renders just these.
    fn new_task_states(&mut self) {
        for (screen, write_up) in [("state-new-task", false), ("state-new-task-write-up", true)] {
            let handle = self.open();
            self.click(handle, View::Issues);
            self.wait_for_board(handle);
            let dialog = handle
                .update(&mut self.cx, |w, window, cx| {
                    w.open_new_task(window, cx);
                    w.offscreen_new_task()
                })
                .unwrap()
                .expect("New task opened");
            handle
                .update(&mut self.cx, |_, window, cx| {
                    dialog.update(cx, |d, cx| {
                        d.offscreen_fill(
                            "Restore the last active project on launch",
                            "Reopen the project that was active when Shelbi last closed.\n\n\u{2022} Restore the last active project after restarting the app.\n\u{2022} Show the project picker if its directory is unavailable.",
                            window,
                            cx,
                        );
                        if write_up {
                            d.offscreen_write_up(cx);
                        }
                    })
                })
                .unwrap();
            self.settle(handle);
            self.save(handle, screen);
        }
    }

    /// Settings ▸ Workspaces' machine dialogs over the page: Add machine
    /// (Figma 2526:9557) with the frame's sample values typed, and Configure
    /// machine on the gpu box (2528:9870), each with a passing readiness
    /// check landed so the region draws as the frames do. Their states no
    /// frame draws (`state-machine-*`, checked by eye): a fresh Add machine
    /// (not checked yet), this Mac's form (no SSH), a check running, one that
    /// couldn't connect, one asking for the CLI, an install running and one
    /// that failed, and a directory that needs attention.
    fn machine_forms(&mut self) {
        use crate::views::machine_form_state::{samples, CheckOutcome, Field, ReadinessIntent};
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::settings::workspaces::Intent;
        type Step = (ReadinessIntent, Option<CheckOutcome>);
        let test = |outcome: Option<CheckOutcome>| vec![(ReadinessIntent::Test, outcome)];
        let ready = || test(Some(CheckOutcome::Checked(samples::ready())));
        let needs_cli = (ReadinessIntent::Test, Some(CheckOutcome::Checked(samples::needs_cli())));
        let typed: &[(Field, &str)] = &[
            (Field::Name, "Linux workstation"),
            (Field::Host, "linux-workstation"),
            (Field::WorkDir, "/home/me/my-project"),
            (Field::Tags, "linux, gpu"),
        ];
        // A shot: its name, the form, what's typed, the check landed.
        // A shot: its name, the form, what's typed, the checks run in turn.
        type Shot<'a> = (&'a str, Intent, &'a [(Field, &'a str)], Vec<Step>);
        let gpu = || Intent::ConfigureMachine("gpu".into());
        let shots: Vec<Shot> = vec![
            ("settings-machine-add", Intent::AddMachine, typed, ready()),
            ("settings-machine-configure", gpu(), &[], ready()),
            ("state-machine-add-empty", Intent::AddMachine, &[], vec![]),
            ("state-machine-add-tailnet", Intent::AddMachine, typed, vec![]),
            ("state-machine-add-tailnet-menu", Intent::AddMachine, &[], vec![]),
            ("state-machine-configure-local", Intent::ConfigureMachine("hub".into()), &[], vec![]),
            ("state-machine-checking", gpu(), &[], test(None)),
            (
                "state-machine-check-failed",
                gpu(),
                &[],
                test(Some(CheckOutcome::Checked(samples::unreachable()))),
            ),
            ("state-machine-needs-cli", gpu(), &[], vec![needs_cli.clone()]),
            (
                "state-machine-installing",
                gpu(),
                &[],
                vec![needs_cli.clone(), (ReadinessIntent::InstallCli, None)],
            ),
            (
                "state-machine-install-failed",
                gpu(),
                &[],
                vec![
                    needs_cli,
                    (
                        ReadinessIntent::InstallCli,
                        Some(shelbi_orchestrator::machine_readiness::install_outcome(
                            Err(shelbi_orchestrator::machine::SetupError::ReadOnlyHome(
                                "mkdir: /home/me/.shelbi: Read-only file system".into(),
                            )),
                            &shelbi_orchestrator::machine_readiness::ReadinessTarget {
                                host: "gpu.lan".into(),
                                work_dir: "/home/me/my-project".into(),
                            },
                        )),
                    ),
                ],
            ),
            (
                "state-machine-needs-attention",
                gpu(),
                &[],
                test(Some(CheckOutcome::Checked(samples::no_directory()))),
            ),
        ];
        for (screen, intent, typed, steps) in shots {
            let offers = screen.contains("-tailnet");
            self.stage_peers(if offers { tailnet_sample() } else { Vec::new() });
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(SettingsPage::Workspaces, window, cx)
                })
                .unwrap();
            let settings = handle
                .update(&mut self.cx, |w, _, _| w.offscreen_settings())
                .unwrap()
                .expect("Settings is open");
            let page = settings.read_with(&self.cx, |v, _| v.workspaces());
            let loaded = self.wait(handle, Duration::from_secs(10), |cx| {
                page.read_with(cx, |p, _| p.state().index().is_some_and(|i| i.machines.len() == 2))
            });
            self.expect(&format!("{screen}: the pool loaded"), loaded);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    settings.update(cx, |v, cx| v.open_pool_form(&intent, window, cx));
                    let form = settings.read(cx).machine_form().expect("the machine form opened");
                    form.update(cx, |f, cx| {
                        for (field, text) in typed {
                            f.type_into(*field, text, window, cx);
                        }
                        for (intent, outcome) in &steps {
                            f.offscreen_check(*intent, outcome.clone(), cx);
                        }
                    });
                })
                .unwrap();
            if offers {
                let offered = self.wait(handle, Duration::from_secs(10), |cx| {
                    let form = settings.read_with(cx, |v, _| v.machine_form()).expect("the machine form is open");
                    let menu = form.read_with(cx, |f, _| f.tailnet().cloned()).expect("Add machine has the menu");
                    menu.read_with(cx, |m, _| m.picker().is_offered())
                });
                self.expect(&format!("{screen}: the Tailnet button shows"), offered);
            }
            if screen.ends_with("-menu") {
                handle
                    .update(&mut self.cx, |_, _, cx| {
                        let form = settings.read(cx).machine_form().expect("the machine form is open");
                        let menu = form.read(cx).tailnet().cloned().expect("Add machine has the menu");
                        menu.update(cx, |m, cx| m.toggle(cx));
                    })
                    .unwrap();
            }
            self.save(handle, screen);
        }
        self.stage_peers(Vec::new());
    }

    /// The agent details editor (the Agent Details frame, 2405:6965,
    /// reference `agents/2-agent-details.png`) over the fixture's developer,
    /// and its states no frame draws (`state-agent-details-*`, checked by
    /// eye): an edit made with the ⋮ menu open, a picker open, the Add skill
    /// form, the leave prompt, and a user agent with skills and no
    /// assignments.
    fn agent_details(&mut self) {
        use crate::views::agent_editor::Menu;
        use crate::views::agent_editor_state::Change;
        type AgentFn = dyn Fn(
            &mut crate::views::agent_editor::AgentEditor,
            &mut gpui::Window,
            &mut gpui::Context<crate::views::agent_editor::AgentEditor>,
        );
        let open = |run: &mut Self, name: &str| {
            use crate::views::settings_nav::SettingsPage;
            let handle = run.open();
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Agents, window, cx))
                .unwrap();
            run.settle(handle);
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_edit_agent(name, window, cx))
                .unwrap();
            run.settle(handle);
            handle
        };
        let edit = |run: &mut Self, handle: WindowHandle<ShelbiWindow>, f: &AgentFn| {
            handle
                .update(&mut run.cx, |w, window, cx| {
                    let editor = w.offscreen_settings().and_then(|s| s.read(cx).agent_editor()).expect("the editor shows");
                    editor.update(cx, |e, cx| f(e, window, cx));
                })
                .unwrap();
            run.settle(handle);
        };

        let handle = open(self, "developer");
        let shown = handle
            .update(&mut self.cx, |w, _, cx| {
                w.offscreen_settings().and_then(|s| s.read(cx).agent_editor()).is_some_and(|e| e.read(cx).state().is_some())
            })
            .unwrap();
        self.expect("settings-agent-details: the developer opens", shown);
        self.save(handle, "settings-agent-details");

        let handle = open(self, "developer");
        edit(self, handle, &|e, window, cx| e.offscreen_focus_instructions(window, cx));
        self.save(handle, "state-agent-details-focused");

        let handle = open(self, "developer");
        edit(self, handle, &|e, window, cx| {
            e.make(Change::Permissions(Some("acceptEdits".into())), window, cx);
            e.offscreen_open_menu(Menu::More, window, cx);
        });
        self.save(handle, "state-agent-details-menu");

        let handle = open(self, "developer");
        edit(self, handle, &|e, window, cx| e.offscreen_open_menu(Menu::Model, window, cx));
        self.save(handle, "state-agent-details-model");

        let handle = open(self, "developer");
        edit(self, handle, &|e, window, cx| e.offscreen_add_skill("release-notes", "Write the release notes.", window, cx));
        self.save(handle, "state-agent-details-add-skill");

        let handle = open(self, "orchestrator");
        edit(self, handle, &|e, window, cx| {
            e.make(Change::Reset, window, cx);
            e.back(cx);
        });
        self.save(handle, "state-agent-details-leave");

        // A user agent: no badge, skills listed, no assignments, Delete
        // offered (and confirmed here).
        let config = shelbi_state::agents_config::AgentsConfig::load(PROJECT)
            .and_then(|c| c.create_agent("docs", Some("Keeps the docs current.")))
            .and_then(|c| {
                c.add_skill("docs", "changelog", "Update CHANGELOG.md for a merged change.", "")
                    .and_then(|c| c.add_skill("docs", "screenshots", "Retake the site's screenshots.", ""))
            })
            .and_then(|c| c.save());
        self.expect("state-agent-details-user: the agent is written", config.is_ok());
        let handle = open(self, "docs");
        self.save(handle, "state-agent-details-user");
        let handle = open(self, "docs");
        edit(self, handle, &|e, _, cx| e.offscreen_ask_delete(cx));
        self.save(handle, "state-agent-details-delete");
    }

    /// The workflow editor's Form (the Workflow Form frame, 2252:29281,
    /// reference `workflows/4-workflow-form.png`, 1283pt tall) over the
    /// fixture's Task, and its states no frame draws (`state-workflow-*`,
    /// checked by eye): an edit made (Discard shows, Save enabled), a
    /// transition's Details open with a refused timeout, the leave prompt,
    /// and the form's foot with Review running the branch.
    fn workflow_form(&mut self) {
        use crate::views::workflow_editor_state::{Change, ScriptForm};
        self.height = FORM_HEIGHT;
        let open = |run: &mut Run| {
            let handle = run.open_workflow_editor("task");
            run.edit_workflow(handle, &|e, window, cx| e.show_mode(crate::views::workflow_editor_state::Mode::Form, window, cx));
            handle
        };
        let edit = |run: &mut Run, handle: WindowHandle<ShelbiWindow>, f: &EditFn| run.edit_workflow(handle, f);

        let handle = open(self);
        let shown = handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_settings().is_some_and(|s| s.read(cx).editing()))
            .unwrap();
        self.expect("settings-workflow-form: the editor holds the window", shown);
        self.save(handle, "settings-workflow-form");

        // An owner changed, a refused timeout, Details and Run script open
        // under the Transitions table; then scrolled to that table.
        let edited: &EditFn = &|e, window, cx| {
            e.make(Change::Owner { id: "backlog".into(), owner: shelbi_core::Owner::Agent }, window, cx);
            e.make(
                Change::Script {
                    index: 0,
                    form: ScriptForm { ready_timeout: "soon".into(), ..ScriptForm::default() },
                },
                window,
                cx,
            );
            e.offscreen_open_details(1, window, cx);
            e.offscreen_open_script(0, window, cx);
        };
        let handle = open(self);
        edit(self, handle, edited);
        self.save(handle, "state-workflow-form-edited");
        let handle = open(self);
        edit(self, handle, edited);
        edit(self, handle, &|e, _, cx| {
            e.offscreen_scroll_to(871.0);
            cx.notify();
        });
        self.save(handle, "state-workflow-form-panels");

        let handle = open(self);
        edit(self, handle, &|e, window, cx| {
            e.make(Change::Description("Branch work, reviewed.".into()), window, cx);
            e.back(cx);
        });
        self.save(handle, "state-workflow-form-leave-prompt");

        // The form's foot: Git, Review running the branch, Automation and
        // Delete workflow.
        let handle = open(self);
        edit(self, handle, &|e, window, cx| {
            e.make(Change::ReviewMode(crate::views::workflow_editor_state::ReviewMode::Serve), window, cx);
            e.offscreen_scroll_to_bottom();
        });
        self.save(handle, "state-workflow-form-bottom");

        // Delete workflow asks first (Subtask: Task, the default, can't go).
        let handle = self.open_workflow_editor("subtask");
        self.edit_workflow(handle, &|e, window, cx| {
            e.show_mode(crate::views::workflow_editor_state::Mode::Form, window, cx);
            e.offscreen_ask_delete(window, cx);
        });
        self.save(handle, "state-workflow-form-delete-confirm");
        self.height = HEIGHT;
    }

    /// The fixture project with Linear connected and Subtask untracked
    /// (`Plans/tracker-per-workflow.md` [D3], checked by eye): the list's
    /// Linear column (`state-workflows-tracked`) and the editor's Track in
    /// Linear switch, off, with the note on Subtask's two open issues still
    /// in Linear and Move these 2 issues (`state-workflow-form-tracked`).
    fn workflows_tracked(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use crate::views::workflow_editor_state::{Mode, OpenIssue};
        let yaml_path = shelbi_state::projects_dir().unwrap().join(format!("{PROJECT}.yaml"));
        let yaml = std::fs::read_to_string(&yaml_path).expect("the project's YAML");
        std::fs::write(&yaml_path, format!("{yaml}issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n")).unwrap();
        let subtask_path = shelbi_state::workflows_dir(PROJECT).unwrap().join("subtask.yaml");
        let subtask = std::fs::read_to_string(&subtask_path).expect("the fixture's subtask");
        std::fs::write(&subtask_path, subtask.replacen("statuses:\n", "tracked: false\nstatuses:\n", 1)).unwrap();

        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Workflows, window, cx))
            .unwrap();
        self.settle(handle);
        self.save(handle, "state-workflows-tracked");

        let handle = self.open_workflow_editor("subtask");
        fn linear(n: u32) -> OpenIssue {
            OpenIssue {
                id: format!("eng-{n}"),
                workflow: "subtask".into(),
                status: "todo".into(),
                home: shelbi_state::IssueHome::Tracker {
                    backend: shelbi_core::IssueTrackerBackend::Linear,
                    identifier: Some(format!("ENG-{n}")),
                    url: None,
                    rank: None,
                },
            }
        }
        self.edit_workflow(handle, &|e, window, cx| {
            e.show_mode(Mode::Form, window, cx);
            e.set_open_issues(vec![linear(482), linear(490)], cx);
        });
        self.save(handle, "state-workflow-form-tracked");

        std::fs::write(&yaml_path, yaml).unwrap();
        std::fs::write(&subtask_path, subtask).unwrap();
    }

    /// A fresh window with Settings ▸ Workflows' workflow `name` open in the
    /// editor (on the Builder, where it opens).
    fn open_workflow_editor(&mut self, name: &str) -> WindowHandle<ShelbiWindow> {
        use crate::views::settings_nav::SettingsPage;
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Workflows, window, cx))
            .unwrap();
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_edit_workflow(name, window, cx))
            .unwrap();
        self.settle(handle);
        handle
    }

    /// Run `f` on the open workflow editor, then settle.
    fn edit_workflow(&mut self, handle: WindowHandle<ShelbiWindow>, f: &EditFn) {
        handle
            .update(&mut self.cx, |w, window, cx| {
                let editor = w.offscreen_settings().and_then(|s| s.read(cx).editor()).expect("the editor shows");
                editor.update(cx, |e, cx| f(e, window, cx));
            })
            .unwrap();
        self.settle(handle);
    }

    /// The workflow editor's Builder over the fixture's Task, in each
    /// Workflow Builder frame's state (references `workflows/2-builder.png`,
    /// `3-builder-status-selected.png`, `5-drawing-transition.png`,
    /// `6-new-transition.png`, `7-transition-added.png`), and the states no
    /// frame draws (`state-workflow-builder-*`, checked by eye): a
    /// transition opened from its status (its back button), a hovered handle
    /// past its node's edge, an action row dragged and its handle focused,
    /// fitted, zoomed
    /// out with the keyboard's focus ring, and a 20-status, 40-transition
    /// workflow.
    fn workflow_builder(&mut self) {
        use crate::views::workflow_builder_state::{NewTransition, Selection};
        use crate::views::workflow_graph::{Graph, Pt, Side};
        use gpui::{point, Modifiers, MouseButton};
        use shelbi_core::TransitionAction::{Merge, PushBranch};

        let handle = self.open_workflow_editor("task");
        let shown = handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_settings().is_some_and(|s| s.read(cx).editing()))
            .unwrap();
        self.expect("settings-workflow-builder: the editor opens on the Builder", shown);
        self.save(handle, "settings-workflow-builder");

        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            e.builder_mut().select_status("review");
            cx.notify();
        });
        self.save(handle, "settings-workflow-builder-status");

        // Dragging from In Progress's bottom handle, over Done's left side.
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            let s = e.state().expect("loaded");
            let g = Graph::of(s.workflow(), s.catalog());
            let from = g.rect("in-progress").unwrap().side(Side::Bottom);
            let to = g.rect("done").unwrap().side(Side::Left);
            let b = e.builder_mut();
            b.select_status("in-progress");
            b.begin_draw("in-progress", Some(Side::Bottom), Some(from));
            b.draw_to(to, &g);
            cx.notify();
        });
        self.save(handle, "settings-workflow-builder-drawing");

        fn new() -> NewTransition {
            NewTransition {
                from: "in-progress".into(),
                to: "done".into(),
                actions: vec![PushBranch, Merge],
            }
        }
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            e.builder_mut().selection = Some(Selection::New(new()));
            cx.notify();
        });
        self.save(handle, "settings-workflow-builder-new");

        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, window, cx| {
            e.builder_mut().selection = Some(Selection::New(new()));
            e.add_drawn_transition(window, cx);
        });
        let added = handle
            .update(&mut self.cx, |w, _, cx| {
                let editor = w.offscreen_settings().and_then(|s| s.read(cx).editor()).expect("the editor shows");
                let e = editor.read(cx);
                e.state().is_some_and(|s| s.transitions().len() == 5)
            })
            .unwrap();
        self.expect("settings-workflow-builder-added: the transition is in the draft", added);
        self.save(handle, "settings-workflow-builder-added");

        // New transition's first action row (its handle at frame 6's
        // 1123,426, 6pt lower under the taller title bar) dragged over the
        // second (y 468): the ghost at the
        // pointer, the row under it highlighted; and its handle clicked, the
        // focus ring on it (⌥↑ / ⌥↓ step it).
        let first = point(px(1123.0), px(432.0));
        let second = point(px(1123.0), px(468.0));
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            e.builder_mut().selection = Some(Selection::New(new()));
            cx.notify();
        });
        self.cx.simulate_mouse_move(handle.into(), first, None, Modifiers::none());
        self.cx.simulate_mouse_down(handle.into(), first, MouseButton::Left, Modifiers::none());
        self.cx.simulate_mouse_move(handle.into(), point(first.x, first.y + px(6.0)), Some(MouseButton::Left), Modifiers::none());
        self.cx.simulate_mouse_move(handle.into(), second, Some(MouseButton::Left), Modifiers::none());
        self.settle(handle);
        self.save(handle, "state-workflow-builder-action-drag");
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            e.builder_mut().selection = Some(Selection::New(new()));
            cx.notify();
        });
        self.cx.simulate_mouse_move(handle.into(), first, None, Modifiers::none());
        self.cx.simulate_mouse_down(handle.into(), first, MouseButton::Left, Modifiers::none());
        self.cx.simulate_mouse_up(handle.into(), first, MouseButton::Left, Modifiers::none());
        // Off the row, so the focus ring shows without the hover.
        self.cx.simulate_mouse_move(handle.into(), point(px(700.0), px(950.0)), None, Modifiers::none());
        self.settle(handle);
        self.save(handle, "state-workflow-builder-action-focused");

        // Review's Done transition, opened from its status: the back button.
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            let b = e.builder_mut();
            b.select_status("review");
            b.open_transition(1);
            cx.notify();
        });
        self.save(handle, "state-workflow-builder-back");

        // The pointer on In Progress's right handle, past the node's edge:
        // the handles still show, that one hot.
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| {
            let s = e.state().expect("loaded");
            let g = Graph::of(s.workflow(), s.catalog());
            let side = g.rect("in-progress").unwrap().side(Side::Right);
            let b = e.builder_mut();
            b.hover = Some("in-progress".into());
            b.hover_to(Pt::new(side.x + 4.0, side.y), &g, 1.0);
            cx.notify();
        });
        self.save(handle, "state-workflow-builder-handle-hot");

        // Fit, and 50% with the keyboard on Review.
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, _, cx| e.fit_canvas(cx));
        self.save(handle, "state-workflow-builder-fit");
        let handle = self.open_workflow_editor("task");
        self.edit_workflow(handle, &|e, window, cx| {
            e.zoom_canvas(0.5, cx);
            e.focus_canvas(window, cx);
            e.builder_mut().focus = Some("review".into());
        });
        self.save(handle, "state-workflow-builder-zoomed");

        // Twenty statuses and forty transitions, fitted.
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        std::fs::write(workflows.join("statuses.yaml"), crate::views::workflow_graph::big_fixture::statuses()).unwrap();
        std::fs::write(workflows.join("big.yaml"), crate::views::workflow_graph::big_fixture::workflow()).unwrap();
        let handle = self.open_workflow_editor("big");
        self.edit_workflow(handle, &|e, _, cx| e.fit_canvas(cx));
        self.save(handle, "state-workflow-builder-big");
        let _ = std::fs::remove_file(workflows.join("big.yaml"));
        std::fs::write(workflows.join("statuses.yaml"), crate::views::workflows_state::fixture::STATUSES).unwrap();
    }

    /// Settings ▸ Keybindings (`settings-keybindings`) and its states
    /// (`SHELBI_VISUAL_ONLY=keybindings` renders just these).
    fn settings_keybindings(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Keybindings, window, cx))
            .unwrap();
        self.save(handle, "settings-keybindings");
        self.keybindings_states();
    }

    /// The Keybindings page's states (`state-keybindings-*`, checked by eye
    /// against the redesign's spec): a keycap capturing, a capture adding a
    /// chord, a conflict held, the search, the context picker, customized
    /// bindings (Reset all enabled, the rows' dots and their hover actions),
    /// a binding macOS takes first (its callout), a `keys.yaml` that doesn't
    /// parse, a search matching nothing, the ⋯ menu, "Saved", and the page
    /// scrolled with its search row pinned.
    fn keybindings_states(&mut self) {
        use crate::views::keybindings::KeybindingsPage;
        use shelbi_app::settings::keybindings::Slot;
        use crate::views::settings_nav::SettingsPage;
        use gpui::{Context, Entity, Window};
        use shelbi_state::keymap::{Action, GlobalAction, SidebarAction};
        type Act = Box<dyn Fn(&mut KeybindingsPage, &mut Window, &mut Context<KeybindingsPage>)>;
        let nav_up = Action::Sidebar(SidebarAction::NavUp);
        let states: Vec<(&str, Act)> = vec![
            ("capture", Box::new(move |p, _, cx| p.offscreen_capture(nav_up, Slot::Chord(0), cx))),
            (
                "add",
                Box::new(|p, _, cx| p.offscreen_capture(Action::Global(GlobalAction::OpenPalette), Slot::New, cx)),
            ),
            (
                "conflict",
                Box::new(move |p, _, cx| {
                    p.offscreen_capture(nav_up, Slot::Chord(0), cx);
                    p.offscreen_key("r", cx);
                }),
            ),
            ("search", Box::new(|p, window, cx| p.offscreen_search("column", window, cx))),
            ("picker", Box::new(|p, window, cx| p.offscreen_open_picker(window, cx))),
            (
                "customized",
                Box::new(|p, _, cx| {
                    p.offscreen_show("defaults:\n  sidebar:\n    nav_up: [w, up]\n    refresh: []\n", cx)
                }),
            ),
            (
                "reserved",
                Box::new(|p, _, cx| p.offscreen_show("defaults:\n  global:\n    focus_sidebar: [super-h]\n", cx)),
            ),
            ("error", Box::new(|p, _, cx| p.offscreen_show("defaults: [unclosed\n", cx))),
            ("empty", Box::new(|p, window, cx| p.offscreen_search("zzzz", window, cx))),
            ("menu", Box::new(|p, _, cx| p.offscreen_open_menu(cx))),
            ("saved", Box::new(|p, _, cx| p.offscreen_saved(cx))),
            ("scrolled", Box::new(|p, _, cx| p.offscreen_scroll(420.0, cx))),
        ];
        for (name, act) in states {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(SettingsPage::Keybindings, window, cx)
                })
                .unwrap();
            // After the page has read `keys.yaml`, which would replace a
            // state set before it.
            self.settle(handle);
            handle
                .update(&mut self.cx, |w, window, cx| {
                    let page: Option<Entity<KeybindingsPage>> = w.offscreen_settings().map(|s| s.read(cx).keybindings());
                    if let Some(page) = page {
                        page.update(cx, |p, cx| act(p, window, cx));
                    }
                })
                .unwrap();
            self.save(handle, &format!("state-keybindings-{name}"));
        }
    }

    /// The form components as the Figma components page draws them, each
    /// at its variant sheet's size and positions:
    /// About Shelbi and Acknowledgements (`dt-about-bundled-software`), each
    /// in a window of its frame's size: `about` and `bundled-software`
    /// (Source Code Pro selected, as the frame draws it), plus the states
    /// no frame draws: `state-bundled-first` (as it opens, the first entry
    /// selected), `state-bundled-search` (`mit` typed), `state-bundled-crates`
    /// (the long tail's entry) and `state-bundled-no-match`. The frames are
    /// in `about/` as `about.png` and `bundled-software.png` (Dark only).
    fn about_windows(&mut self) {
        use crate::views::about::AboutView;
        use crate::views::bundled_software::{BundledSoftwareView, SIZE};

        let (w, h) = crate::views::about::SIZE;
        let handle = self
            .cx
            .open_offscreen_window(size(px(w), px(h)), |window, cx| cx.new(|cx| AboutView::new(window, cx)))
            .expect("open the offscreen window");
        self.settle_sheet(handle.into());
        self.write_sized(handle.into(), "about", w as u32);
        let _ = self.cx.update_window(handle.into(), |_, window, _| window.remove_window());

        let entries = crate::licenses::entries();
        let index = |name: &str| entries.iter().position(|e| e.name == name).expect("an entry");
        let states: [(&str, &str, Option<usize>); 5] = [
            ("bundled-software", "", Some(index("Source Code Pro"))),
            ("state-bundled-first", "", None),
            ("state-bundled-search", "mit", None),
            ("state-bundled-crates", "", Some(index("Rust crates"))),
            ("state-bundled-no-match", "zzzz", None),
        ];
        for (screen, query, select) in states {
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| BundledSoftwareView::new(window, cx))
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        if !query.is_empty() {
                            v.set_query(query, window, cx);
                        }
                        if let Some(ix) = select {
                            v.select(ix, cx);
                        }
                    })
                })
                .unwrap();
            // The license parses off the UI thread: draw until it has.
            self.settle_sheet(window);
            self.settle_sheet(window);
            if screen == "bundled-software" {
                let selected = view.read_with(&self.cx, |v, _| v.browser().selected());
                self.expect("bundled-software: Source Code Pro selected", selected == select);
            }
            if screen == "state-bundled-first" {
                let selected = view.read_with(&self.cx, |v, _| v.browser().selected());
                self.expect("bundled-software: opens on the first entry", selected == Some(0));
            }
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
    }

    /// The launch window and the Connect to Remote Session dialog
    /// (`launch-desktop`), over the frames' own rows, the dialog against a
    /// `FakeRemote` (nothing reads the disk or runs `ssh`).
    fn launch_windows(&mut self) {
        use crate::platform::launch::LaunchServices;
        use crate::views::connect_remote::{ConnectDialog, DIALOG_W};
        use crate::views::launch::{Deps, LaunchView, SIZE};
        use shelbi_app::launch::{FakeRemote, LaunchModel, LocalProject, RecentRemote, RecentRemotes, RemoteError, RemoteSession};

        let project = |label: &str, folder: &str| LocalProject {
            slug: folder.to_lowercase(),
            label: label.into(),
            path: format!("/Users/jlong/Workspaces/{folder}"),
            display_path: format!("~/Workspaces/{folder}"),
        };
        let remote = |label: &str, folder: &str| RecentRemote {
            session: RemoteSession {
                host: "devbox".into(),
                user: "jlong".into(),
                project: folder.to_lowercase(),
                label: Some(label.into()),
                path: format!("~/Workspaces/{folder}"),
            },
            last_connected: chrono::Utc::now(),
        };
        let listed = LaunchModel {
            projects: vec![
                project("Shelbi", "shelbi"),
                project("ContextStore", "ContextStore"),
                project("32pixels", "32pixels"),
            ],
            remotes: vec![remote("Shelbi", "shelbi"), remote("ContextStore", "ContextStore")],
            // The machine rows (`ms-new-tab-machines`): none held here, so
            // each is hollow with Connect.
            machines: [("devbox", 0), ("build-server", 1), ("win1", 3)]
                .into_iter()
                .map(|(host, days)| shelbi_app::launch::RecentMachine {
                    host: host.into(),
                    last_connected: chrono::Utc::now() - chrono::Duration::days(days) - chrono::Duration::hours(2),
                })
                .collect(),
        };
        let fake = FakeRemote::new()
            .with_host("build-server", "jlong", &[("Shelbi", "~/Workspaces/shelbi"), ("ContextStore", "~/Workspaces/ContextStore")])
            .with_failing_host(
                "devbox",
                RemoteError::Unreachable {
                    host: "devbox".into(),
                    reason: "ssh: Could not resolve hostname devbox".into(),
                },
            )
            .with_failing_host("gpu-box", RemoteError::NoShelbi { host: "gpu-box".into() })
            // Its terminal view opens one project, so there's one to choose.
            .with_far_version("build-server", "0.12.1", None)
            .failing_connect(RemoteError::Failed("Shelbi on build-server isn't running.".into()));
        self.cx.update(|cx| {
            cx.set_global(crate::platform::launch::HostInstall(Arc::new(
                shelbi_app::launch::setup::FakeInstaller::default()
                    .fails("The connection dropped. Try again, it’s safe to repeat."),
            )));
            cx.set_global(LaunchServices {
                remote: Arc::new(fake),
                recents: RecentRemotes::none(),
            })
        });

        // The window, each state.
        for (screen, model) in [
            ("launch-projects", listed.clone()),
            ("launch-empty", LaunchModel::default()),
            ("launch-connect", listed.clone()),
            // Tailscale says two of the machines are offline (`tn-switcher`):
            // devbox was tried and is red, win1 is only recent.
            ("launch-offline", listed.clone()),
            // The tailnet's other machines (`tn-picker-desktop`), with more
            // than show at first.
            ("launch-tailnet", LaunchModel { projects: vec![project("Shelbi", "shelbi")], remotes: Vec::new(), ..listed.clone() }),
        ] {
            self.stage_peers(if screen == "launch-tailnet" { tailnet_sample() } else { Vec::new() });
            let is_offline = screen == "launch-offline";
            self.cx.update(|cx| {
                use shelbi_app::launch::machines::Dot;
                let registry = crate::machine_registry::registry(cx);
                let file = is_offline.then(|| {
                    let now = chrono::Utc::now();
                    crate::machine_registry::staged_tailnet(&[("devbox", 2), ("win1", 72)], &["build-server"], now)
                });
                registry.update(cx, |r, cx| {
                    r.stage_tailnet(file, cx);
                    r.stage("devbox", if is_offline { Dot::Red } else { Dot::Hollow }, cx);
                });
            });
            let deps = Deps {
                load: Arc::new(move |_| model.clone()),
                daemon: Rc::new(|_| Arc::new(shelbi_app::launch::SharedDaemon)),
                open: Rc::new(|_, _| {}),
                add: Rc::new(|_| {}),
                remote: Rc::new(|_, _| {}),
                far: Rc::new(|_, _| {}),
                machine: Rc::new(|_, _| {}),
            };
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| cx.new(|cx| LaunchView::new(deps, window, cx)))
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            if screen == "launch-connect" {
                self.cx
                    .update_window(window, |_, window, cx| {
                        view.update(cx, |v, cx| v.open_connect(window, cx));
                        if let Some(d) = view.read(cx).dialog() {
                            d.update(cx, |d, cx| d.type_host("devbox", window, cx));
                        }
                    })
                    .unwrap();
                self.settle_sheet(window);
            }
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
        self.cx.update(|cx| {
            let registry = crate::machine_registry::registry(cx);
            registry.update(cx, |r, cx| {
                r.stage_tailnet(None, cx);
                r.stage("devbox", shelbi_app::launch::machines::Dot::Hollow, cx);
            });
        });

        // The dialog alone, at each frame's size.
        enum Then {
            Nothing,
            /// The Tailnet button, then its menu on the second machine.
            Tailnet,
            TailnetMenu,
            Connecting,
            Press,
            PressTwice,
        }
        let states = [
            ("connect-host", "devbox", 340.0, Then::Nothing),
            ("connect-host-connecting", "devbox", 340.0, Then::Connecting),
            // An error line grows the panel past the frame's height.
            ("connect-host-error", "devbox", 372.0, Then::Press),
            ("connect-choose", "build-server", 520.0, Then::Press),
            ("connect-choose-error", "build-server", 550.0, Then::PressTwice),
            // No frame draws these (`tn-setup-ui`): Install Shelbi offered,
            // and its checklist after a failure.
            ("state-connect-install-offered", "gpu-box", 372.0, Then::Press),
            ("state-connect-install-failed", "gpu-box", 372.0, Then::PressTwice),
            ("connect-host-tailnet", "devbox", 340.0, Then::Tailnet),
            ("connect-host-tailnet-menu", "", 500.0, Then::TailnetMenu),
        ];
        for (screen, host, height, then) in states {
            let offers = matches!(then, Then::Tailnet | Then::TailnetMenu);
            self.stage_peers(if offers { tailnet_sample() } else { Vec::new() });
            let handle = self
                .cx
                .open_offscreen_window(size(px(DIALOG_W), px(height)), |window, cx| cx.new(|cx| ConnectDialog::new(window, cx)))
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |d, cx| d.type_host(host, window, cx)))
                .unwrap();
            let enter = |this: &mut Self| {
                this.cx
                    .update_window(window, |_, window, cx| {
                        view.update(cx, |d, cx| {
                            d.key(shelbi_state::keymap::KeyChord::parse("enter").expect("a chord"), window, cx)
                        })
                    })
                    .unwrap();
                this.settle_sheet(window);
            };
            match then {
                Then::Nothing | Then::Tailnet => {}
                Then::TailnetMenu => {
                    self.settle_sheet(window);
                    self.cx
                        .update_window(window, |_, window, cx| {
                            view.update(cx, |d, cx| {
                                for key in ["tab", "down", "down"] {
                                    d.key(shelbi_state::keymap::KeyChord::parse(key).expect("a chord"), window, cx);
                                }
                            })
                        })
                        .unwrap();
                }
                Then::Connecting => {
                    self.cx
                        .update_window(window, |_, _, cx| view.update(cx, |d, cx| d.offscreen_connecting(cx)))
                        .unwrap();
                }
                Then::Press => enter(self),
                Then::PressTwice => {
                    enter(self);
                    enter(self);
                }
            }
            self.settle_sheet(window);
            self.write_sized(window, screen, DIALOG_W as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
        self.stage_peers(Vec::new());
    }

    /// What the pickers offer from here on.
    fn stage_peers(&mut self, peers: Vec<shelbi_app::launch::TailnetPeer>) {
        self.cx
            .update(|cx| cx.set_global(crate::platform::launch::StagedPeers(Arc::new(move || peers.clone()))));
    }

    /// The Add Project wizard (`dt-add-project-wizard`) in an 800 × 580
    /// window, over a canned folder check (nothing reads the disk): `add-
    /// project-folder` (no folder yet, Figma 2481:8574), `add-project-
    /// folder-selected` (`~/Projects/my-project`, a Git repository,
    /// 2481:8810), `add-project-defaults` (the Agent defaults, Claude Code on
    /// its default model, 2720:33054) and `add-project-settings-in-repo` /
    /// `-global` (each card selected, 2483:8653 / 2483:8897).
    /// Connect to an Issue tracker (`tracker-connect`, Figma 2753:11686):
    /// the chooser (2753:12002), the project already on GitHub, the
    /// Connected chooser after a card's Connect (2780:35199 / 2782:35298) and
    /// after Back from Choose project (Continue, Linear enabled again),
    /// Choose your GitHub / Linear project (2753:12004 / 2753:12006) and
    /// picked, Sign in to GitHub before `gh` is signed in, and Add API key
    /// (2887:14264) before a Linear key is stored.
    /// `SHELBI_VISUAL_ONLY=tracker-connect` renders just these.
    fn tracker_connect_windows(&mut self) {
        use crate::views::tracker_connect::{TrackerConnectView, SIZE};
        use shelbi_app::new_project::Tracker;
        use shelbi_app::source::{ProjectHandle, ProjectKey};
        use shelbi_app::tracker_connect::flow::Step;
        use shelbi_app::tracker_connect::StatusSync;
        use shelbi_core::{GithubConnection, IssueTrackerBackend, IssueTrackerConfig};

        let service = shelbi_app::settings::tracker::TrackerService {
            connect: Arc::new(|_| Err(shelbi_app::tracker_connect::ConnectError::Failed("offscreen".into()))),
            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            sync_statuses: Arc::new(|| StatusSync::NotNeeded),
            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
            local_issues: Arc::new(|| Ok(Default::default())),
            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
            rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        };
        let github = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection::for_repo("jlong/shelbi")),
            ..IssueTrackerConfig::default()
        };
        type Edit = fn(&mut shelbi_app::tracker_connect::flow::TrackerFlow);
        let none: Edit = |_| {};
        let repo: Edit = |f| f.set_repo("octocat/shelbi");
        let team: Edit = |f| f.linear_mut().select_team("ENG");
        // On from the Connected chooser at once (Return), not after its beat.
        fn on_from_chooser(f: &mut shelbi_app::tracker_connect::flow::TrackerFlow) {
            if f.step() == shelbi_app::tracker_connect::flow::Step::Chooser {
                f.advance();
            }
        }
        let on: Edit = on_from_chooser;
        let picked_repo: Edit = |f| {
            on_from_chooser(f);
            f.set_repo("octocat/shelbi");
        };
        let back: Edit = |f| {
            on_from_chooser(f);
            f.set_repo("octocat/shelbi");
            f.back();
        };
        let picked_team: Edit = |f| {
            on_from_chooser(f);
            f.linear_mut().select_team("ENG");
        };
        // Screen, the project's connection, the card connected, an edit, and
        // whether the machine is signed out of gh and Linear.
        let states: [(&str, IssueTrackerConfig, Option<Tracker>, Edit, bool); 11] = [
            ("tracker-select", IssueTrackerConfig::default(), None, none, false),
            ("tracker-connected", github, None, none, false),
            ("tracker-github-connected", IssueTrackerConfig::default(), Some(Tracker::Github), none, false),
            ("tracker-linear-connected", IssueTrackerConfig::default(), Some(Tracker::Linear), none, false),
            ("tracker-github-back", IssueTrackerConfig::default(), Some(Tracker::Github), back, false),
            ("tracker-github-choose", IssueTrackerConfig::default(), Some(Tracker::Github), on, false),
            ("tracker-github-picked", IssueTrackerConfig::default(), Some(Tracker::Github), picked_repo, false),
            ("tracker-github-signed-out", IssueTrackerConfig::default(), Some(Tracker::Github), none, true),
            ("tracker-linear-choose", IssueTrackerConfig::default(), Some(Tracker::Linear), on, false),
            ("tracker-linear-picked", IssueTrackerConfig::default(), Some(Tracker::Linear), picked_team, false),
            ("tracker-linear-api-key", IssueTrackerConfig::default(), Some(Tracker::Linear), none, true),
        ];
        for (screen, cfg, connect, edit, signed_out) in states {
            let mut service = service.clone();
            if signed_out {
                service.github = Arc::new(shelbi_app::github_setup::fixture::signed_out);
                service.linear = Arc::new(shelbi_app::linear_setup::fixture::no_key);
            }
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        let project = ProjectHandle::null(ProjectKey::local("my-project"));
                        TrackerConnectView::new(project, service, None, window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        v.loaded(Ok(cfg), window, cx);
                        if let Some(tracker) = connect {
                            v.edit_flow(|f| { f.connect(tracker); }, window, cx);
                        }
                    })
                })
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.edit_flow(edit, window, cx)))
                .unwrap();
            self.settle_sheet(window);
            self.settle_sheet(window);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }

        // The later steps (04-agent-rules, 06-review-import, 07-importing):
        // a choice made, then Continue pressed `steps` times, each answered.
        let mut writes = service.clone();
        writes.connect = Arc::new(|req| {
            Ok(shelbi_app::tracker_connect::Connected {
                backend: req.choice.backend(),
                previous: IssueTrackerBackend::FileSystem,
                file: "my-project.yaml".into(),
                summary: "the tracker".into(),
                statuses: if req.choice.backend() == IssueTrackerBackend::Linear {
                    StatusSync::Synced("6 statuses".into())
                } else {
                    StatusSync::NotNeeded
                },
            })
        });
        // The last field: the local board's issues (the move card's).
        let labelled: Edit = |f| {
            f.set_repo("octocat/shelbi");
            f.advance();
        };
        let later: [(&str, Tracker, Edit, usize, usize); 11] = [
            ("tracker-board-issues", Tracker::Github, repo, 1, 0),
            ("tracker-board-issues-linear", Tracker::Linear, team, 1, 0),
            ("tracker-board-issues-labelled", Tracker::Github, labelled, 0, 0),
            ("tracker-rules", Tracker::Linear, team, 2, 0),
            ("tracker-rules-github", Tracker::Github, repo, 2, 0),
            ("tracker-review", Tracker::Github, repo, 3, 0),
            ("tracker-review-linear", Tracker::Linear, team, 3, 0),
            ("tracker-importing", Tracker::Linear, team, 4, 0),
            ("tracker-review-move", Tracker::Linear, team, 3, 3),
            ("tracker-review-move-github", Tracker::Github, repo, 3, 3),
            ("tracker-importing-move", Tracker::Linear, team, 4, 3),
        ];
        for (screen, tracker, edit, steps, local) in later {
            let mut service = writes.clone();
            service.local_issues = Arc::new(move || Ok(shelbi_app::tracker_connect::LocalIssueCount::moving(local)));
            service.move_issues = Arc::new(move |_| {
                Ok(shelbi_app::tracker_connect::Moved {
                    moved: (0..local)
                        .map(|i| shelbi_app::tracker_connect::MovedIssue { id: format!("t{i}"), title: format!("Task {i}") })
                        .collect(),
                    already: 0,
                    comments: 0,
                    staying: 0,
                })
            });
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        let project = ProjectHandle::null(ProjectKey::local("my-project"));
                        TrackerConnectView::new(project, service, None, window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        v.loaded(Ok(IssueTrackerConfig::default()), window, cx);
                        v.edit_flow(|f| { f.connect(tracker); }, window, cx);
                    })
                })
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.edit_flow(on, window, cx)))
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.edit_flow(edit, window, cx)))
                .unwrap();
            self.settle_sheet(window);
            for _ in 0..steps {
                self.cx
                    .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.edit_flow(|f| { f.advance(); }, window, cx)))
                    .unwrap();
                self.settle_sheet(window);
                self.settle_sheet(window);
            }
            self.settle_sheet(window);
            if screen == "tracker-board-issues-labelled" {
                self.cx
                    .update_window(window, |_, window, cx| {
                        view.update(cx, |v, cx| v.edit_flow(|f| f.select_starter_label("bug"), window, cx))
                    })
                    .unwrap();
                self.settle_sheet(window);
            }
            let want = match steps {
                0 | 1 => Step::BoardIssues,
                2 => Step::AgentRules,
                3 => Step::ReviewImport,
                _ => Step::Importing,
            };
            let at = view.read_with(&self.cx, |v, _| v.flow().step());
            self.expect(&format!("{screen}: on {want:?} (on {at:?})"), at == want);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
    }

    /// OpenCode's pickers and Settings notes (`opencode-ui-detection`,
    /// checked by eye), over a stand-in for what OpenCode lists: the agent
    /// editor's Model menu, its Reasoning effort menu for a model with
    /// variants, the page for one without (no effort; the disclosure and
    /// the allow-all note), and the new-project Default model menu.
    /// `SHELBI_VISUAL_ONLY=opencode` renders just these.
    fn opencode(&mut self) {
        use crate::views::agent_editor::Menu;
        use crate::views::agent_editor_state::Change;
        use crate::views::settings_nav::SettingsPage;
        use shelbi_core::RunnerKind;
        shelbi_app::opencode_models::set_for_this_thread(Some(shelbi_app::opencode_models::listed(&[
            ("anthropic/claude-sonnet-5-5", &["low", "medium", "high", "max"]),
            ("opencode/big-pickle", &[]),
            ("opencode/deepseek-v4.1-flash-free", &["low", "high", "max"]),
            ("openai/gpt-5.5", &["minimal", "low", "medium", "high", "xhigh"]),
        ])));
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        crate::views::agents_state::fixture::write(&project_dir, PROJECT);
        // The fixture's project pins its shipped agents to Codex: a user
        // agent of its own runs on the runner it prefers.
        let made = shelbi_state::agents_config::AgentsConfig::load(PROJECT)
            .and_then(|c| c.create_agent("researcher", Some("Answers questions about the codebase.")))
            .and_then(|c| c.save());
        self.expect("state-opencode: the agent is written", made.is_ok());
        type Edit = dyn Fn(
            &mut crate::views::agent_editor::AgentEditor,
            &mut gpui::Window,
            &mut gpui::Context<crate::views::agent_editor::AgentEditor>,
        );
        let shot = |run: &mut Self, screen: &str, f: &Edit| {
            let handle = run.open();
            handle
                .update(&mut run.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Agents, window, cx))
                .unwrap();
            run.settle(handle);
            handle.update(&mut run.cx, |w, window, cx| w.offscreen_edit_agent("researcher", window, cx)).unwrap();
            run.settle(handle);
            handle
                .update(&mut run.cx, |w, window, cx| {
                    let editor = w.offscreen_settings().and_then(|s| s.read(cx).agent_editor()).expect("the editor shows");
                    editor.update(cx, |e, cx| {
                        e.make(Change::PreferredRunner(Some(RunnerKind::OpenCode)), window, cx);
                        f(e, window, cx);
                    });
                })
                .unwrap();
            run.settle(handle);
            run.save(handle, screen);
        };
        shot(self, "state-opencode-agent-models", &|e, window, cx| e.offscreen_open_menu(Menu::Model, window, cx));
        shot(self, "state-opencode-agent-effort", &|e, window, cx| {
            e.make(Change::Model(Some("opencode/deepseek-v4.1-flash-free".into())), window, cx);
            e.offscreen_open_menu(Menu::Effort, window, cx);
        });
        shot(self, "state-opencode-agent-disclosure", &|e, window, cx| {
            e.make(Change::Model(Some("opencode/big-pickle".into())), window, cx);
        });
        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }

        // The new-project wizard's Default model menu.
        use crate::views::add_project::{AddProjectView, Engine, SIZE};
        use shelbi_app::add_project_wizard::{FolderCheck, Focus, Origin, Repo};
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/Users/me"));
        let folder = home.join("Projects/my-project");
        let engine = Engine {
            check: Arc::new({
                let home = home.clone();
                move |_, root, _| {
                    let path = shelbi_orchestrator::project_create::absolutize(&home, Path::new(root.trim()));
                    FolderCheck {
                        in_repo_dir: path.join(".shelbi"),
                        global_dir: Some(home.join(".shelbi/projects/my-project")),
                        path,
                        name: Some("My project".into()),
                        slug: Some("my-project".into()),
                        repo: Some(Repo::Git),
                        problem: None,
                        facts: Default::default(),
                    }
                }
            }),
            first_commit: Arc::new(|_| Ok(Default::default())),
            count: Arc::new(|_| Some(42)),
            create: Arc::new(|_, _, _| Err(shelbi_orchestrator::project_create::AddProjectError::Failed("offscreen".into()))),
            refresh: Arc::new(|| {}),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
        };
        let handle = self
            .cx
            .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                cx.new(|cx| AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx))
            })
            .expect("open the offscreen window");
        let view = handle.entity(&self.cx).expect("the view");
        let window: AnyWindowHandle = handle.into();
        self.cx
            .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx)))
            .unwrap();
        self.settle_sheet(window);
        self.cx
            .update_window(window, |_, window, cx| {
                view.update(cx, |v, cx| {
                    v.click(Focus::Primary, window, cx);
                    v.offscreen_model_menu(RunnerKind::OpenCode, cx);
                })
            })
            .unwrap();
        self.settle_sheet(window);
        self.settle_sheet(window);
        self.write_sized(window, "state-opencode-default-model", SIZE.0 as u32);
        let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        shelbi_app::opencode_models::set_for_this_thread(None);
    }

    /// `SHELBI_VISUAL_ONLY=add-project` renders just these.
    fn add_project_windows(&mut self) {
        use crate::views::add_project::{AddProjectView, Engine, COUNT_DELAY, SIZE};
        use shelbi_app::add_project_wizard::{FolderCheck, Focus, GitSetup, Origin, Repo};
        use shelbi_core::ConfigMode;

        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/Users/me"));
        let folder = home.join("Projects/my-project");
        let engine = Engine {
            check: Arc::new({
                let home = home.clone();
                move |_, root, _| {
                    let path = shelbi_orchestrator::project_create::absolutize(&home, Path::new(root.trim()));
                    FolderCheck {
                        in_repo_dir: path.join(".shelbi"),
                        global_dir: Some(home.join(".shelbi/projects/my-project")),
                        path,
                        name: Some("My project".into()),
                        slug: Some("my-project".into()),
                        repo: Some(Repo::Git),
                        problem: None,
                        facts: Default::default(),
                    }
                }
            }),
            first_commit: Arc::new(|_| Ok(Default::default())),
            count: Arc::new(|_| Some(42)),
            create: Arc::new(|_, _, _| Err(shelbi_orchestrator::project_create::AddProjectError::Failed("offscreen".into()))),
            refresh: Arc::new(|| {}),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            linear: Arc::new(shelbi_app::linear_setup::fixture::answer),
        };
        // Each state: its name, Continues pressed, the card chosen, whether a
        // folder is picked.
        let states: [(&str, usize, Option<ConfigMode>, bool); 6] = [
            ("add-project-folder", 0, None, false),
            ("add-project-folder-selected", 0, None, true),
            ("add-project-defaults", 1, None, true),
            ("add-project-issues", 2, None, true),
            ("add-project-settings-in-repo", 3, Some(ConfigMode::InRepo), true),
            ("add-project-settings-global", 3, Some(ConfigMode::Global), true),
        ];
        for (screen, continues, mode, pick) in states {
            let engine = engine.clone();
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            if pick {
                self.cx
                    .update_window(window, |_, window, cx| {
                        view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx))
                    })
                    .unwrap();
                self.settle_sheet(window);
            }
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        for _ in 0..continues {
                            v.click(Focus::Primary, window, cx);
                        }
                        if let Some(mode) = mode {
                            v.click(Focus::Card(mode), window, cx);
                        }
                    })
                })
                .unwrap();
            self.settle_sheet(window);
            self.settle_sheet(window);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }

        // A folder that isn't a repository: the Git choice, each way, and the
        // settings of a project without Git.
        for (screen, choice, continues) in [
            ("add-project-git-init", GitSetup::Initialize, 0),
            ("add-project-git-without", GitSetup::Without, 0),
            ("add-project-settings-without-git", GitSetup::Without, 2),
        ] {
            let mut engine = engine.clone();
            let git = engine.check.clone();
            engine.check = Arc::new(move |cwd, root, name| FolderCheck { repo: Some(Repo::NotGit), ..git(cwd, root, name) });
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx)))
                .unwrap();
            // The count waits for the path to settle.
            self.settle_sheet(window);
            self.cx.advance_clock(COUNT_DELAY);
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        v.click(Focus::Git(choice), window, cx);
                        for _ in 0..continues {
                            v.click(Focus::Primary, window, cx);
                        }
                    })
                })
                .unwrap();
            self.settle_sheet(window);
            let counted = view.read_with(&self.cx, |v, _| v.wizard().git_lines(GitSetup::Initialize)[1].contains("42"));
            self.expect(&format!("{screen}: the files are counted"), counted);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }

        // A folder that isn't a repository, after Continue read what
        // initializing one would commit: files to agree to, and no identity.
        {
            use shelbi_app::first_commit::{FirstCommit, Identity, LargeFile, TopEntry};
            let entry = |name: &str, files| TopEntry { name: name.into(), files };
            let notes = FirstCommit {
                files: 12_474,
                secrets: vec![".env".into(), "certs/server.key".into()],
                large: vec![LargeFile { path: "media/intro.mov".into(), bytes: 1_610_612_736 }],
                top: vec![entry("node_modules", Some(12_431)), entry("src", Some(40)), entry("README.md", None)],
                ..FirstCommit::default()
            };
            let identity = Identity { name_missing: true, email_missing: true };
            let nameless = FirstCommit { files: 3, gitignore: true, identity, ..FirstCommit::default() };
            for (screen, found) in [("add-project-first-commit", notes), ("add-project-first-commit-identity", nameless)] {
                let mut engine = engine.clone();
                let git = engine.check.clone();
                engine.check = Arc::new(move |cwd, root, name| FolderCheck { repo: Some(Repo::NotGit), ..git(cwd, root, name) });
                engine.first_commit = Arc::new(move |_| Ok(found.clone()));
                let handle = self
                    .cx
                    .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                        cx.new(|cx| {
                            AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx)
                        })
                    })
                    .expect("open the offscreen window");
                let view = handle.entity(&self.cx).expect("the view");
                let window: AnyWindowHandle = handle.into();
                self.cx
                    .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx)))
                    .unwrap();
                self.settle_sheet(window);
                self.cx
                    .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.click(Focus::Primary, window, cx)))
                    .unwrap();
                self.settle_sheet(window);
                self.settle_sheet(window);
                self.write_sized(window, screen, SIZE.0 as u32);
                let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
            }
        }

        // The Issues step's sub-screens (`new-project-connect-screens`):
        // Connect to an issue tracker's screens inside the wizard. Each
        // state: its name, the Linear answerer, the row pressed, then how
        // many Continues (the chooser's after the Connected beat, then
        // Choose project's), and the edit before them.
        type Linear = fn(shelbi_app::linear_setup::LinearRequest) -> shelbi_app::linear_setup::LinearAnswer;
        type Edit = fn(&mut shelbi_app::tracker_connect::flow::TrackerFlow);
        use shelbi_app::add_project_wizard::Tracker;
        use shelbi_app::linear_setup::fixture as linear_fixture;
        use shelbi_app::tracker_connect::flow::Step as FlowStep;
        let none: Edit = |_| {};
        let repo: Edit = |f| f.github_mut().select_repo("acme/app");
        let team: Edit = |f| {
            f.linear_mut().select_team("ENG");
            f.linear_mut().select_filter(shelbi_app::linear_setup::Filter::Project, Some("Shelbi"));
        };
        let subs: [(&str, Linear, Tracker, Edit, usize, FlowStep); 7] = [
            ("add-project-issues-github-connected", linear_fixture::answer, Tracker::Github, none, 0, FlowStep::Chooser),
            ("add-project-issues-api-key", linear_fixture::no_key, Tracker::Linear, none, 0, FlowStep::Authorize),
            ("add-project-issues-github-choose", linear_fixture::answer, Tracker::Github, repo, 1, FlowStep::ChooseProject),
            ("add-project-issues-linear-choose", linear_fixture::answer, Tracker::Linear, team, 1, FlowStep::ChooseProject),
            ("add-project-issues-board", linear_fixture::answer, Tracker::Github, repo, 2, FlowStep::BoardIssues),
            ("add-project-issues-rules", linear_fixture::answer, Tracker::Github, repo, 3, FlowStep::AgentRules),
            ("add-project-issues-rules-linear", linear_fixture::answer, Tracker::Linear, team, 3, FlowStep::AgentRules),
        ];
        for (screen, linear, tracker, edit, continues, want) in subs {
            let mut engine = engine.clone();
            engine.linear = Arc::new(linear);
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx)))
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        v.click(Focus::Primary, window, cx);
                        v.click(Focus::Primary, window, cx);
                        v.click(Focus::Tracker(tracker), window, cx);
                    })
                })
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.edit_flow(edit, window, cx)))
                .unwrap();
            self.settle_sheet(window);
            for _ in 0..continues {
                self.cx
                    .update_window(window, |_, window, cx| view.update(cx, |v, cx| v.click(Focus::Primary, window, cx)))
                    .unwrap();
                self.settle_sheet(window);
                self.settle_sheet(window);
            }
            let at = view.read_with(&self.cx, |v, _| v.wizard().flow().step());
            self.expect(&format!("{screen}: on {want:?} (on {at:?})"), at == want);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }

        // Screen 03 (`dt-project-creation-checklist`): each stage running,
        // the ones before it checked (2484:8673, 2514:45915, 2514:45972);
        // `-failed` (no Figma frame) stopped in Creating agents. Screen 04
        // (`dt-wizard-workflow-summary`): `add-project-ready`, Figma's
        // 2484:8897 with a third card (Research), so each card's statuses
        // share its name's row; and with no frames `-ready-warned` (the commit
        // guard's disclosure under the cards), `-opening` (Okay pressed, the
        // project opening), `-open-failed` (the open failed, Okay to try
        // again) and `-ready-without-git` (a folder used without Git, whose
        // cards say nothing about merging). Reduce Motion holds the spinners at their drawn angle.
        use crate::views::add_project::Report;
        use shelbi_app::add_project_wizard::Stage;
        use shelbi_orchestrator::project_create::AddProjectError;
        // A frame's reports, and how the run ended (if it has).
        type Run = (Vec<Report>, Option<Result<String, AddProjectError>>);
        let up_to = |i: usize| {
            let mut reports = Vec::new();
            for stage in &Stage::ALL[..i] {
                reports.push(Report::Started(*stage));
                reports.push(Report::Finished(*stage));
            }
            reports
        };
        let running = |i: usize| -> Run {
            let mut reports = up_to(i);
            reports.push(Report::Started(Stage::ALL[i]));
            (reports, None)
        };
        let mut failed = running(1).0;
        failed.push(Report::Failed(
            Stage::Agents,
            "Permission denied (os error 13) writing ~/.shelbi/projects/my-project/agents".into(),
        ));
        let mut created = up_to(3);
        created.insert(
            0,
            Report::Warning(shelbi_orchestrator::githook::hub_branch_guard_disclosure(&home.join("Projects/my-project"))),
        );
        let ready = || -> Run { (up_to(3), Some(Ok("my-project".into()))) };
        // Okay pressed: `None` still opening, `Some` the open's failure.
        let open_failed: Option<Option<&str>> = Some(Some("Shelbi couldn’t open a window for “my-project”."));
        let without_git = "add-project-ready-without-git";
        let frames: [(&str, Run, Option<Option<&str>>); 9] = [
            ("add-project-writing-config", running(0), None),
            ("add-project-creating-agents", running(1), None),
            ("add-project-adding-workflows", running(2), None),
            ("add-project-failed", (failed, Some(Err(AddProjectError::Failed("failed".into())))), None),
            ("add-project-ready", ready(), None),
            ("add-project-ready-warned", (created, Some(Ok("my-project".into()))), None),
            ("add-project-opening", ready(), Some(None)),
            ("add-project-open-failed", ready(), open_failed),
            (without_git, ready(), None),
        ];
        self.cx.update(|cx| cx.set_reduce_motion(true));
        for (screen, (reports, result), open) in frames {
            let mut engine = engine.clone();
            if screen == without_git {
                let git = engine.check.clone();
                engine.check = Arc::new(move |cwd, root, name| FolderCheck { repo: Some(Repo::NotGit), ..git(cwd, root, name) });
            }
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        AddProjectView::new(Origin::Workspace, None, home.clone(), engine, Rc::new(|_, _, _| Ok(())), window, cx)
                    })
                })
                .expect("open the offscreen window");
            let view = handle.entity(&self.cx).expect("the view");
            let window: AnyWindowHandle = handle.into();
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| v.folder_picked(Some(&folder), window, cx))
                })
                .unwrap();
            self.settle_sheet(window);
            self.cx
                .update_window(window, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        if screen == without_git {
                            v.click(Focus::Git(GitSetup::Without), window, cx);
                        }
                        v.preview_creating(reports, result, window, cx)
                    })
                })
                .unwrap();
            if let Some(failure) = open {
                self.cx
                    .update_window(window, |_, window, cx| {
                        view.update(cx, |v, cx| v.preview_open(failure, window, cx))
                    })
                    .unwrap();
            }
            self.settle_sheet(window);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
        self.cx.update(crate::theme::motion::sync_reduce_motion);
    }

    /// Linear as a tracker (`linear-settings-ui`), over canned Linear answers
    /// (`shelbi_app::linear_setup::fixture`; nothing reads Linear): Settings ▸
    /// Issues on
    /// Linear (`settings-tracker-linear`), with no key
    /// (`settings-tracker-no-key`) and a switch refused because the board has
    /// issues (`settings-tracker-refused`); and Settings ▸ Workflows over a
    /// catalog Linear manages after a Sync now (`settings-statuses-managed`).
    /// `SHELBI_VISUAL_ONLY=linear` renders just these.
    fn linear_windows(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::add_project_wizard::Tracker;
        use shelbi_app::linear_setup::{fixture, LinearAnswer, LinearRequest};
        use shelbi_app::settings::tracker::TrackerService;
        use shelbi_app::tracker_connect::{ConnectError, StatusSync};
        use shelbi_core::IssueTrackerBackend;

        use crate::views::linear_fields::Msg;
        use shelbi_app::linear_setup::Filter;
        type Answer = fn(LinearRequest) -> LinearAnswer;
        let picks = [
            Msg::Team("ENG".into()),
            Msg::Filter(Filter::Project, "Shelbi".into()),
            Msg::Filter(Filter::Label, "shelbi".into()),
            Msg::Filter(Filter::Assignee, "me".into()),
        ];
        // Settings ▸ Issues' tracker section.
        let service = |linear: Answer, refuse: bool| TrackerService {
            connect: Arc::new(move |_| {
                if refuse {
                    Err(ConnectError::NotEmpty {
                        from: IssueTrackerBackend::FileSystem,
                        to: IssueTrackerBackend::Linear,
                        issues: 12,
                        message: "project `my-project` has 12 issues on the local file system; switching to Linear \
                                  (ENG) would leave them behind. Move them first with `shelbi issue-store migrate \
                                  --to linear`, or switch anyway."
                            .into(),
                    })
                } else {
                    Err(ConnectError::Failed("offscreen".into()))
                }
            }),
            linear: Arc::new(linear),
            github: Arc::new(shelbi_app::github_setup::fixture::answer),
            sync_statuses: Arc::new(|| StatusSync::NotNeeded),
            preview: Arc::new(shelbi_app::tracker_connect::fixture::answer),
            local_issues: Arc::new(|| Ok(Default::default())),
            move_issues: Arc::new(shelbi_app::tracker_connect::fixture::moved),
            rules: Arc::new(shelbi_app::settings::board_rules::fixture::answer),
        };
        let tracker_states: [(&str, Answer, bool, bool); 3] = [
            ("settings-tracker-linear", fixture::answer, true, false),
            ("settings-tracker-no-key", fixture::no_key, false, false),
            ("settings-tracker-refused", fixture::answer, true, true),
        ];
        for (screen, linear, pick, refuse) in tracker_states {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Issues, window, cx))
                .unwrap();
            self.settle(handle);
            let page = handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).issues()))
                .unwrap()
                .expect("Settings is open");
            let section = page.read_with(&self.cx, |p, _| p.tracker());
            let svc = service(linear, refuse);
            handle
                .update(&mut self.cx, |_, window, cx| {
                    section.update(cx, |s, cx| {
                        s.set_service(svc);
                        s.select(Tracker::Linear, window, cx);
                    })
                })
                .unwrap();
            self.settle(handle);
            if pick {
                for msg in picks.clone() {
                    handle
                        .update(&mut self.cx, |_, window, cx| section.update(cx, |s, cx| s.msg(msg, window, cx)))
                        .unwrap();
                    self.settle(handle);
                }
            }
            if refuse {
                handle
                    .update(&mut self.cx, |_, window, cx| section.update(cx, |s, cx| s.connect(false, window, cx)))
                    .unwrap();
                self.settle(handle);
            }
            let ok = section.read_with(&self.cx, |s, _| {
                let f = s.form();
                match screen {
                    "settings-tracker-no-key" => f.linear().needs_key(),
                    "settings-tracker-refused" => f.offers_force(),
                    _ => f.scope_line().is_some() && f.primary_enabled(),
                }
            });
            self.expect(&format!("{screen}: the section's state"), ok);
            // The Linear fields and the rules run past the window: the page's
            // end, its form bar pinned under it.
            handle
                .update(&mut self.cx, |_, _, cx| section.update(cx, |s, cx| s.offscreen_scroll_to_end(cx)))
                .unwrap();
            self.settle(handle);
            self.settle(handle);
            self.save(handle, screen);
        }

        self.settings_statuses_managed();
    }

    /// Settings ▸ Workflows over a catalog Linear manages, after a Sync now
    /// (`settings-statuses-managed`).
    fn settings_statuses_managed(&mut self) {
        use crate::views::settings_nav::SettingsPage;
        use shelbi_app::tracker_connect::StatusSync;
        let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
        let project_dir = workflows.parent().expect("the project directory").to_path_buf();
        let agents = project_dir.join("agents");
        let had_agents = agents.exists();
        let yaml = shelbi_state::projects_dir().expect("the projects directory").join(format!("{PROJECT}.yaml"));
        let before = std::fs::read_to_string(&yaml).ok();
        crate::views::workflows_state::fixture::write(&project_dir);
        std::fs::write(workflows.join("statuses.yaml"), crate::views::workflows_state::fixture::MANAGED_STATUSES)
            .expect("write the managed catalog");
        if let Some(text) = &before {
            std::fs::write(&yaml, format!("{text}issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n"))
                .expect("put the project on Linear");
        }
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_settings(SettingsPage::Workflows, window, cx))
            .unwrap();
        self.settle(handle);
        let page = handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_settings().map(|v| v.read(cx).workflows()))
            .unwrap()
            .expect("Settings is open");
        handle
            .update(&mut self.cx, |_, window, cx| {
                page.update(cx, |p, cx| {
                    p.set_sync(Arc::new(|| StatusSync::Synced("6 statuses from the Linear team".into())));
                    p.sync_now(window, cx);
                })
            })
            .unwrap();
        self.settle(handle);
        let managed = page.read_with(&self.cx, |p, _| p.state().read_only().is_some() && p.state().sync_note().is_some());
        self.expect("settings-statuses-managed: the banner and the sync's line", managed);
        self.save(handle, "settings-statuses-managed");
        let _ = std::fs::remove_dir_all(&workflows);
        if !had_agents {
            let _ = std::fs::remove_dir_all(&agents);
        }
        if let Some(text) = before {
            let _ = std::fs::write(&yaml, text);
        }
    }

    /// The first launch's CLI setup (`dt-wizard-cli-setup`) in the wizard's
    /// 800 × 580, over scripted bootstrap states (nothing runs): `cli-
    /// check` (looking for the CLI, Figma 2478:8507), `cli-install` (an
    /// install's checks, 2480:8522), `cli-ready` (2480:8577), and `cli-
    /// failed` (an offline install; no frame).
    /// `SHELBI_VISUAL_ONLY=cli-setup` renders just these.
    fn cli_setup_windows(&mut self) {
        use crate::platform::install::Step;
        use crate::platform::{BootstrapEvent, BootstrapState};
        use crate::views::add_project::SIZE;
        use crate::views::cli_setup::{CliSetupView, Deps};

        let screens: [(&str, Vec<BootstrapState>); 4] = [
            ("cli-check", vec![BootstrapState::FindingCli]),
            (
                "cli-install",
                vec![
                    BootstrapState::InstallingCli { step: Step::Installing },
                    BootstrapState::FindingCli,
                ],
            ),
            ("cli-ready", vec![BootstrapState::Ready(crate::app::inert_ready())]),
            // No frame: the offline install's failure screen, for a look.
            (
                "cli-failed",
                vec![BootstrapState::Failed(crate::platform::Failure::InstallFailed(
                    crate::platform::install::InstallError::new(
                        crate::platform::install::InstallErrorKind::Network,
                        "The CLI couldn't be downloaded from GitHub.",
                    )
                    .with_detail([
                        "https://github.com/jlong/shelbi/releases/download/v0.11.0/checksums.txt".to_string(),
                        "curl: (6) Could not resolve host: github.com".to_string(),
                    ]),
                ))],
            ),
        ];
        for (screen, states) in screens {
            let deps = Deps {
                start: Rc::new(move |_| {
                    let (tx, rx) = async_channel::unbounded();
                    for state in states.clone() {
                        let _ = tx.send_blocking(BootstrapEvent::State(state));
                    }
                    rx
                }),
                plan: Arc::new(Vec::new),
                next: Rc::new(|_, _, _| {}),
                dwell: Duration::from_secs(3600),
            };
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| CliSetupView::new(deps, window, cx))
                })
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
    }

    /// The startup requirements check (`prereq-check`) in the wizard's
    /// 800 × 580, over a fake machine (nothing runs): `prereq-checking`
    /// (Figma 2840:13076), `prereq-missing` (2840:13181), `prereq-fresh-mac`
    /// (2840:13378), `prereq-locate` (2840:13528), `prereq-ready`
    /// (2840:13657) and `prereq-skip` (2843:13163); then each tool missing:
    /// `prereq-no-agent` (Git and the GitHub CLI missing too, but optional),
    /// `prereq-optional` (the same once an agent is there),
    /// `prereq-no-git` and `prereq-no-gh` (opening a project that uses it).
    /// `SHELBI_VISUAL_ONLY=prereqs` renders just these.
    fn prereq_windows(&mut self) {
        use crate::views::add_project::SIZE;
        use crate::views::prereqs::{Deps, PrereqsView};
        use shelbi_app::prereqs::{CheckEvent, FakeProbe, Found, Binary, Needs, Platform, RowState, Tool, ToolPaths};

        const GIT: (&str, &str) = ("/usr/bin/git", "git version 2.39.5 (Apple Git-154)");
        const GH: (&str, &str) = ("/opt/homebrew/bin/gh", "gh version 2.62.0 (2024-11-14)");
        const CLAUDE: (&str, &str) = ("/Users/me/.local/bin/claude", "2.1.4 (Claude Code)");
        const BREW: (&str, &str) = ("/opt/homebrew/bin/brew", "Homebrew 4.4.6");
        type Edit = Box<dyn FnOnce(&mut shelbi_app::prereqs::Prereqs)>;
        let none = || -> Option<Edit> { None };
        let web = || Needs { git: Some("web".into()), github: Some("web".into()) };
        // Name, machine, a state the checks didn't reach, the skip
        // confirmation open, the Locate field's text.
        type Screen = (&'static str, FakeProbe, Option<Edit>, bool, Option<&'static str>);
        let screens: Vec<Screen> = vec![
            (
                "prereq-checking",
                FakeProbe::new(&[GIT, GH, CLAUDE, BREW]),
                Some(Box::new(|m| {
                    let run = m.begin_check();
                    let found = |binary, path: &str, v: &str| RowState::Found(Found {
                        binary,
                        path: path.into(),
                        version: Some(v.into()),
                        located: false,
                    });
                    for (tool, state) in [
                        (Tool::Git, found(Binary::Git, GIT.0, "2.39.5")),
                        (Tool::GithubCli, found(Binary::Gh, GH.0, "2.62.0")),
                        (Tool::Agent, RowState::Checking),
                    ] {
                        m.apply(CheckEvent { run, tool, state });
                    }
                })),
                false,
                None,
            ),
            ("prereq-missing", FakeProbe::new(&[GIT, BREW]).dir("/Users/me/.local/bin"), none(), false, None),
            ("prereq-fresh-mac", FakeProbe::new(&[]).dir("/usr/bin"), none(), false, None),
            (
                "prereq-locate",
                FakeProbe::new(&[GIT, CLAUDE, BREW]),
                Some(Box::new(|m| {
                    m.start_locate(Tool::GithubCli);
                    m.located(
                        Tool::GithubCli,
                        Ok(Found {
                            binary: Binary::Gh,
                            path: "/Users/me/.local/bin/gh".into(),
                            version: Some("2.62.0".into()),
                            located: true,
                        }),
                    );
                })),
                false,
                Some("~/.local/bin/gh"),
            ),
            ("prereq-ready", FakeProbe::new(&[GIT, ("/Users/me/.local/bin/gh", "gh version 2.62.0"), CLAUDE, BREW]), none(), false, None),
            ("prereq-skip", FakeProbe::new(&[GIT, BREW]), none(), true, None),
            ("prereq-no-agent", FakeProbe::new(&[BREW]), none(), false, None),
            ("prereq-optional", FakeProbe::new(&[CLAUDE, BREW]), none(), false, None),
            ("prereq-no-git", FakeProbe::new(&[GH, CLAUDE, BREW]), none(), false, None),
            ("prereq-no-gh", FakeProbe::new(&[GIT, CLAUDE, BREW]), none(), false, None),
        ];
        for (screen, probe, edit, skip, path) in screens {
            // The rest open a project on GitHub.
            let no_project = matches!(screen, "prereq-no-agent" | "prereq-optional");
            let needs = if no_project { Needs::default() } else { web() };
            let deps = Deps {
                probe: Arc::new(probe),
                located: Arc::new(ToolPaths::default),
                save: Arc::new(|_| Ok(())),
                done: Rc::new(|_, _, _, _| {}),
                home: Some("/Users/me".into()),
                platform: Platform::Mac,
            };
            let handle = self
                .cx
                .open_offscreen_window(size(px(SIZE.0), px(SIZE.1)), |window, cx| {
                    cx.new(|cx| {
                        let mut view = PrereqsView::new(deps, window, cx);
                        view.need(needs, cx);
                        view
                    })
                })
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            self.settle_sheet(window);
            if edit.is_some() || skip {
                let edit = edit.unwrap_or_else(|| Box::new(|_| {}));
                handle
                    .update(&mut self.cx, |v, window, cx| v.preview(edit, skip, path, window, cx))
                    .unwrap();
                self.settle_sheet(window);
            }
            self.write_sized(window, screen, SIZE.0 as u32);
            let _ = self.cx.update_window(window, |_, window, _| window.remove_window());
        }
    }

    /// Run and draw a window that isn't the shell a few times over.
    fn settle_sheet(&mut self, window: AnyWindowHandle) {
        for _ in 0..5 {
            self.cx.run_until_parked();
            std::thread::sleep(Duration::from_millis(20));
            self.cx
                .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                .unwrap();
        }
        self.cx.run_until_parked();
    }

    /// Save `window` as `<screen>-<theme>.png`, at 1x unless `--2x`.
    fn write_sized(&mut self, window: AnyWindowHandle, screen: &str, width: u32) {
        let image = self.cx.capture_screenshot(window).expect("render to image");
        let image = if self.native || image.width() == width {
            image
        } else {
            let height = image.height() * width / image.width();
            image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle)
        };
        let path = self.out.join(format!("{screen}-{}.png", self.theme));
        image.save(&path).expect("save the frame");
        println!("saved {} ({}x{})", path.display(), image.width(), image.height());
    }

    /// `components/<name>-<theme>.png`, beside the page's
    /// `components/<name>.png` (Light). Light sits on the page's `#f5f5f5`,
    /// Dark on the canvas.
    /// The Settings redesign's save indicator, form bar and dialogs (see
    /// [`FEEDBACK_FRAMES`]), each frame in a window the main area's size.
    fn settings_feedback(&mut self) {
        for (screen, frame, w, h) in FEEDBACK_FRAMES {
            crate::theme::motion::reset_pointers();
            let handle = self
                .cx
                .open_offscreen_window(size(px(w), px(h)), move |_, cx| cx.new(|_| FeedbackSheet(frame)))
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            for _ in 0..3 {
                self.cx.run_until_parked();
                self.cx
                    .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
            let image = self.cx.capture_screenshot(window).expect("render to image");
            let image = if self.native || image.width() == w as u32 {
                image
            } else {
                let height = image.height() * w as u32 / image.width();
                image::imageops::resize(&image, w as u32, height, image::imageops::FilterType::Triangle)
            };
            let path = self.out.join(format!("{screen}-{}.png", self.theme));
            image.save(&path).expect("save the frame");
            println!("saved {} ({}x{})", path.display(), image.width(), image.height());
            self.cx
                .update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            self.cx.run_until_parked();
        }
    }

    /// The Settings redesign's scaffold (`state-settings-scaffold*`, see
    /// [`SCAFFOLD_FRAMES`]), each frame in a window the main area's size.
    fn settings_scaffold(&mut self) {
        for (screen, frame, w, h) in SCAFFOLD_FRAMES {
            crate::theme::motion::reset_pointers();
            let handle = self
                .cx
                .open_offscreen_window(size(px(w), px(h)), move |_, cx| cx.new(|_| ScaffoldSheet(frame)))
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            for _ in 0..3 {
                self.cx.run_until_parked();
                self.cx
                    .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
            let image = self.cx.capture_screenshot(window).expect("render to image");
            let image = if self.native || image.width() == w as u32 {
                image
            } else {
                let height = image.height() * w as u32 / image.width();
                image::imageops::resize(&image, w as u32, height, image::imageops::FilterType::Triangle)
            };
            let path = self.out.join(format!("{screen}-{}.png", self.theme));
            image.save(&path).expect("save the frame");
            println!("saved {} ({}x{})", path.display(), image.width(), image.height());
            self.cx
                .update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            self.cx.run_until_parked();
        }
    }

    fn components(&mut self) {
        let dir = self.out.join("components");
        std::fs::create_dir_all(&dir).expect("create the components directory");
        for (name, w, h) in COMPONENT_SHEETS {
            crate::theme::motion::reset_pointers();
            if name == "buttons" {
                for i in 0..BUTTON_SHEET_ROWS.len() {
                    for (j, state) in BUTTON_SHEET_COLUMNS.iter().enumerate() {
                        match state {
                            SheetState::FocusedHover => crate::theme::motion::hold_pointer(button_sheet_id(i, j), false),
                            SheetState::FocusedActive => crate::theme::motion::hold_pointer(button_sheet_id(i, j), true),
                            _ => {}
                        }
                    }
                }
            }
            let handle = self
                .cx
                .open_offscreen_window(size(px(w), px(h)), |_, cx| cx.new(|_| Sheet(name)))
                .expect("open the offscreen window");
            let window: AnyWindowHandle = handle.into();
            for _ in 0..3 {
                self.cx.run_until_parked();
                self.cx
                    .update_window(window, |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
            let image = self.cx.capture_screenshot(window).expect("render to image");
            if name == "buttons" {
                // At the backing scale, before any downsampling blurs the
                // 1px ring into its neighbors.
                self.expect_button_focus(&image, image.width() as f32 / w);
            }
            if name == "button-sizes" {
                self.expect_button_sizes(&image, image.width() as f32 / w);
            }
            let image = if self.native || image.width() == w as u32 {
                image
            } else {
                image::imageops::resize(&image, w as u32, h as u32, image::imageops::FilterType::Triangle)
            };
            let path = dir.join(format!("{name}-{}.png", self.theme));
            image.save(&path).expect("save the sheet");
            println!("saved {} ({}x{})", path.display(), image.width(), image.height());
            self.cx
                .update_window(window, |_, window, _| window.remove_window())
                .unwrap();
            self.cx.run_until_parked();
        }
    }

    /// On the `buttons` sheet, every button's fill and focus against the
    /// theme's own colors, at mid-height: 3pt in from its left edge (fill,
    /// not label) its state's fill over the page, focused or not (hovered
    /// and pressed included), so focus never tints the inside; 0.5pt out
    /// the style's ring under its glow, and 3pt out the glow alone (Success
    /// green, Danger pink, the rest the default cyan); at rest and disabled,
    /// the page untouched outside it, and disabled the fill at 40%.
    fn expect_button_focus(&mut self, image: &image::RgbaImage, scale: f32) {
        use crate::theme::style::button_colors;
        use gpui::Hsla;
        let theme = self.cx.update(|cx| *cx.global::<crate::theme::Theme>());
        let pixel = |x: f32, y: f32| image.get_pixel((x * scale) as u32, (y * scale) as u32).0;
        let page = pixel(2.0, 2.0);
        // Straight alpha over an opaque color, as the renderer blends.
        let over = |c: Hsla, under: [u8; 4]| -> [u8; 4] {
            let c = c.to_rgb();
            let mix = |v: f32, u: u8| (v * 255.0 * c.a + f32::from(u) * (1.0 - c.a)).round() as u8;
            [mix(c.r, under[0]), mix(c.g, under[1]), mix(c.b, under[2]), 255]
        };
        let close = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
        let check = |run: &mut Self, what: String, got: [u8; 4], want: [u8; 4]| {
            run.expect(&format!("buttons: {what} (got {got:?}, want {want:?})"), close(got, want));
        };
        for (i, row) in BUTTON_SHEET_ROWS.iter().enumerate() {
            let c = button_colors(row.kind(), &theme);
            let y = button_sheet_y(i) + row.height() / 2.0;
            for (j, state) in BUTTON_SHEET_COLUMNS.iter().enumerate() {
                let x = button_sheet_x(j);
                let what = format!("{row:?} {state:?}");
                let fill = match state {
                    SheetState::Rest => c.fill,
                    // Ghost's Focus rests on its hover fill.
                    SheetState::Focused => c.focus_fill,
                    SheetState::FocusedHover => c.hover,
                    SheetState::FocusedActive => c.pressed,
                    SheetState::Disabled => c.fill.opacity(0.4),
                };
                check(self, format!("{what} fill"), pixel(x + 3.0, y), over(fill, page));
                match state {
                    SheetState::Rest | SheetState::Disabled => {
                        check(self, format!("{what} has no ring"), pixel(x - 0.5, y), page);
                        check(self, format!("{what} has no glow"), pixel(x - 3.0, y), page);
                    }
                    _ => {
                        let ring = over(c.focus.glow, over(c.focus.ring, page));
                        check(self, format!("{what} ring"), pixel(x - 0.5, y), ring);
                        check(self, format!("{what} glow"), pixel(x - 3.0, y), over(c.focus.glow, page));
                        check(self, format!("{what} glow ends at 4pt"), pixel(x - 4.5, y), page);
                    }
                }
            }
        }
    }

    /// On the `button-sizes` sheet, each button's height in pixels: 8pt in
    /// (past the corner, clear of the glyphs), its style's fill 1.5pt inside
    /// its top and bottom edges (40% for the disabled column) and the page
    /// 1.5pt outside them, so X-Small is 24 tall, Small 28 and Base 32
    /// whatever it holds.
    fn expect_button_sizes(&mut self, image: &image::RgbaImage, scale: f32) {
        use crate::theme::style::button_colors;
        let theme = self.cx.update(|cx| *cx.global::<crate::theme::Theme>());
        let pixel = |x: f32, y: f32| image.get_pixel((x * scale) as u32, (y * scale) as u32).0;
        let page = pixel(2.0, 2.0);
        let over = |c: gpui::Hsla, under: [u8; 4]| -> [u8; 4] {
            let c = c.to_rgb();
            let mix = |v: f32, u: u8| (v * 255.0 * c.a + f32::from(u) * (1.0 - c.a)).round() as u8;
            [mix(c.r, under[0]), mix(c.g, under[1]), mix(c.b, under[2]), 255]
        };
        let close = |a: [u8; 4], b: [u8; 4]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 3);
        for (i, row) in size_sheet_rows().into_iter().enumerate() {
            for (j, &(kind, disabled)) in SIZE_SHEET_COLUMNS.iter().enumerate() {
                let fill = button_colors(kind, &theme).fill;
                let fill = over(if disabled { fill.opacity(0.4) } else { fill }, page);
                let (x, top, h) = (size_sheet_x(j) + 8.0, size_sheet_y(i), row.height());
                let what = format!("button-sizes: {:?} {:?} {kind:?}{}", row.1, row.2, if disabled { " disabled" } else { "" });
                for (edge, y, want) in [
                    ("top inside", top + 1.5, fill),
                    ("bottom inside", top + h - 1.5, fill),
                    ("above", top - 1.5, page),
                    ("below", top + h + 1.5, page),
                ] {
                    let got = pixel(x, y);
                    self.expect(&format!("{what} {edge} (got {got:?}, want {want:?})"), close(got, want));
                }
            }
        }
    }

    /// The Load for review dialog (one free slot, the shape John's
    /// screenshot shows) with the keyboard on Load, as it opens, then on
    /// Cancel: the focused button keeps its own fill and label (Load the
    /// Primary style) and only gains the ring and glow.
    fn review_confirm_states(&mut self, under: &View) {
        use crate::views::overlay::ActiveOverlay;
        use shelbi_app::overlay::review_confirm::Slot;
        let slot = Slot::free("review");
        let title = "Adopt Command Grille as the Shelbi desktop app icon";
        for (tabs, screen) in [(0, "state-review-confirm-load-focused"), (1, "state-review-confirm-cancel-focused")] {
            let handle = self.open();
            self.click(handle, under.clone());
            self.settle(handle);
            let mut overlay = ActiveOverlay::review_confirm("dt-command-grille-icon", title, vec![slot.clone()]);
            if let ActiveOverlay::ReviewConfirm { dialog, .. } = &mut overlay {
                for _ in 0..tabs {
                    dialog.handle_key(shelbi_state::keymap::KeyChord::parse("tab").expect("a chord"));
                }
            }
            handle
                .update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(Some(overlay), window, cx))
                .unwrap();
            self.save(handle, screen);
        }
    }

    fn all(&mut self) {
        let orch = View::Session("orch".into());
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "panels") {
            // Just the task panels, for QA on them.
            self.review(&orch, "review", |_, _| {});
            self.workspace(&orch, "workspace", |_, _| {});
            self.panel_states(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "jobs") {
            self.jobs();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "machines") {
            self.machines_screens();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "reminders") {
            self.reminders();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "docs") {
            self.docs();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "sidebar") {
            // Just the sidebar's and the tab bar's states.
            self.sidebar_states(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "workflows") {
            self.settings_workflows_with(false);
            self.settings_statuses_managed();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-tailscale-ssh") {
            self.settings_tailscale_ssh();
            return;
        }
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-tailscale") {
            self.settings_tailscale();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-table") {
            self.settings_table();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-controls") {
            self.settings_controls();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "keybindings") {
            self.settings_keybindings();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings") {
            self.settings();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-focus") {
            self.settings_focus();
            return;
        }
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-narrow") {
            self.settings_narrow();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-terminal") {
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_open_settings(crate::views::settings_nav::SettingsPage::Terminal, window, cx)
                })
                .unwrap();
            self.save(handle, "settings-terminal");
            self.settings_terminal_states();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-project") {
            self.settings_project();
            self.settings_orchestrator();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "workflow-editor") {
            self.workflow_editor_frames();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-issues") {
            self.settings_issues();
            self.linear_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "settings-docs") {
            self.settings_docs();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "agents") {
            self.settings_agents();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "workspaces") {
            self.settings_workspaces();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "done-history") {
            self.done_history();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "issues") {
            self.issues();
            return;
        }

        // A tracker connected: the workflows list's column, the editor's
        // Track switch and the board's tracked cards (tpw-ui).
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "tracked") {
            let workflows = shelbi_state::workflows_dir(PROJECT).expect("the workflows directory");
            crate::views::workflows_state::fixture::write(workflows.parent().expect("the project directory"));
            self.workflows_tracked();
            let _ = std::fs::remove_dir_all(&workflows);
            self.issues();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "about") {
            self.about_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "opencode") {
            self.opencode();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "add-project") {
            self.add_project_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "tracker-connect") {
            self.tracker_connect_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "linear") {
            self.linear_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "feedback") {
            self.feedback_states();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "new-task") {
            self.new_task_states();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "changelog") {
            self.changelog();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "changelog-video") {
            self.changelog_video();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "tab-slide") {
            self.tab_slide();
            return;
        }
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "lightbox") {
            self.lightbox();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "palette-menu") {
            self.palette_menu();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "palette-search") {
            self.palette_search();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "launch") {
            self.launch_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "cli-setup") {
            self.cli_setup_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "prereqs") {
            self.prereq_windows();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "main") {
            // The main window's screens alone, for the contrast setting's
            // captures (`SHELBI_VISUAL_CONTRAST`).
            let handle = self.open();
            self.click(handle, orch.clone());
            self.settle(handle);
            self.save(handle, "orchestrator");
            self.workspace(&orch, "workspace", |_, _| {});
            self.issues();
            self.settings();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "onboarding") {
            self.orchestrator_onboarding(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "remote-shell") {
            self.remote_shells();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "shell-program") {
            self.shell_programs();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "rename") {
            self.rename(&orch);
            return;
        }
        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "panes") {
            self.split_panes(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "pane-headers") {
            self.pane_headers(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "diff-base") {
            self.diff_base();
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "pane-drag") {
            self.pane_drag(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "card-slide") {
            self.card_slide(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "focus") {
            self.focus_backgrounds(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "orchestrator-switch") {
            self.orchestrator_switch_running(&orch);
            return;
        }

        if std::env::var(ONLY_VAR).is_ok_and(|v| v == "buttons") {
            self.components();
            self.review_confirm_states(&orch);
            return;
        }

        // The orchestrator chat.
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        self.save(handle, "orchestrator");
        self.terminal_states(&orch);
        self.split_panes(&orch);
        self.pane_headers(&orch);
        self.diff_base();
        self.rename(&orch);
        self.shell_programs();
        self.remote_shells();
        self.focus_backgrounds(&orch);
        self.orchestrator_onboarding(&orch);

        self.issues();

        // The Activity feed, the review row selected.
        let handle = self.open();
        self.click(handle, View::Activity);
        let activity = self.views(handle).1.expect("the Activity view");
        let loaded = self.wait(handle, Duration::from_secs(10), |cx| {
            activity.read_with(cx, |v, _| v.state().feed().rows().count() >= 8)
        });
        self.expect("activity: the eight mockup events load", loaded);
        let verbs: Vec<String> = activity.read_with(&self.cx, |v, _| {
            v.state().feed().rows().map(|r| v.state().line(r).verb).collect()
        });
        println!("      rows: {verbs:?}");
        self.expect(
            "activity: the mockup's verbs, available and started included",
            verbs == ["merged", "promoted", "finished", "is building", "is building", "available", "finished", "started"],
        );
        self.expect(
            "activity: newest first, from the zen merge",
            verbs.first().map(String::as_str) == Some("merged"),
        );
        activity.update(&mut self.cx, |v, cx| {
            // Today, then its rows: the third row is the review's.
            v.state_mut().select_item(3);
            cx.notify();
        });
        self.save(handle, "activity");

        self.changelog();
        self.changelog_video();
        self.lightbox();

        self.review(&orch, "review", |_, _| {});
        self.workspace(&orch, "workspace", |_, _| {});
        self.panel_states(&orch);
        // The idle frame shows charlie idle (no task), while every other
        // frame's sidebar has it awaiting input on a task: the mockups
        // disagree, and an idle page belongs to a task-less workspace.
        self.sidebar = idle_charlie_model();
        let handle = self.open();
        self.click(handle, orch.clone());
        self.click(handle, View::Session("charlie".into()));
        let page = handle
            .update(&mut self.cx, |w, _, _| w.offscreen_column())
            .map(|f| f.workspace.is_none())
            .unwrap_or(false);
        self.expect("workspace-idle: the sidebar stays, no panel pushes in", page);
        self.save(handle, "workspace-idle");
        self.sidebar = sidebar_model();

        self.machines_screens();

        self.jobs();

        self.reminders();

        self.settings();

        // The palette over the orchestrator.
        self.palette(&orch, "", "command-palette");
        // The states the frame doesn't draw (no reference; checked by eye):
        // a query with matches, one with none, Tab into the Projects column,
        // and a project row selected there.
        for (keys, screen) in PALETTE_STATES {
            self.palette(&orch, keys, screen);
        }
        self.sidebar_states(&orch);
        self.review_confirm_states(&orch);
        self.about_windows();
        self.add_project_windows();
        self.cli_setup_windows();
        self.prereq_windows();
        self.feedback_states();
        self.new_task_states();
        self.launch_windows();

        let missing: Vec<&str> = SCREENS
            .iter()
            .copied()
            .filter(|s| !self.out.join(format!("{s}-{}.png", self.theme)).exists())
            .collect();
        self.expect(&format!("all {} screens saved", SCREENS.len()), missing.is_empty());
    }

    /// The Review panel in the sidebar's column, the reviewer beside it,
    /// saved as `screen` after `then` acts on the open window.
    fn review(&mut self, orch: &View, screen: &str, then: impl FnOnce(&mut Self, WindowHandle<ShelbiWindow>)) {
        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_review(review_info(), window, cx))
            .unwrap();
        self.settle(handle);
        let review = handle.update(&mut self.cx, |w, _, _| w.offscreen_review()).unwrap();
        self.expect(&format!("{screen}: the panel opens"), review.is_some());
        if let Some(review) = review {
            review.update(&mut self.cx, |v, cx| {
                v.update_row(Some(sidebar_model().reviews[0].clone()), cx)
            });
        }
        self.settle(handle);
        then(self, handle);
        self.save(handle, screen);
    }

    /// A working workspace, saved as `screen` after `then` acts on the
    /// open window.
    fn workspace(&mut self, orch: &View, screen: &str, then: impl FnOnce(&mut Self, WindowHandle<ShelbiWindow>)) {
        let handle = self.open();
        self.click(handle, orch.clone());
        self.click(handle, View::Session("alpha".into()));
        self.settle(handle);
        then(self, handle);
        self.save(handle, screen);
    }

    /// The task panels' states the frames don't draw
    /// (`state-{review,workspace}-<name>-<theme>.png`; no reference, checked
    /// by eye): the task detail More opens over the screen, each view picked
    /// with its ⌃N, and Approve and Reject hovered and pressed.
    fn panel_states(&mut self, orch: &View) {
        use gpui::{point, Modifiers, MouseButton};

        // Points inside the panels' controls, in the window (the column
        // starts 4pt under the 52pt tab bar, 8pt in): More at (26, 247),
        // Approve 91x28 at (20, 662), Reject 80x28 at (123, 662).
        let more = point(px(30.0), px(256.0));
        let approve = point(px(65.0), px(676.0));
        let reject = point(px(163.0), px(676.0));
        let click = |run: &mut Self, handle: WindowHandle<ShelbiWindow>, at| {
            run.cx.simulate_click(handle.into(), at, Modifiers::none());
            run.settle(handle);
        };
        // More, then the detail over the screen once the board has its issue.
        let more_detail = |screen: &'static str| {
            move |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
                click(run, handle, more);
                let over = handle.read_with(&run.cx, |w, cx| w.offscreen_detail_over(cx)).unwrap_or(false);
                run.expect(&format!("{screen}: More opens the task detail over the screen"), over);
                let board = run.views(handle).0;
                let loaded = run.wait(handle, Duration::from_secs(10), |cx| {
                    board.as_ref().is_some_and(|b| b.read_with(cx, |v, _| v.detail_loaded()))
                });
                run.expect(&format!("{screen}: the detail loads its issue"), loaded);
            }
        };
        let keys = |keys: &'static str| {
            move |run: &mut Self, handle: WindowHandle<ShelbiWindow>| {
                run.cx.simulate_keystrokes(handle.into(), keys);
                run.settle(handle);
            }
        };

        self.review(orch, "state-review-more", more_detail("state-review-more"));
        for n in 2..=5 {
            let chord: &'static str = ["", "", "ctrl-2", "ctrl-3", "ctrl-4", "ctrl-5"][n];
            self.review(orch, &format!("state-review-view-{n}"), keys(chord));
        }
        for (name, at) in [("approve", approve), ("reject", reject)] {
            self.review(orch, &format!("state-review-{name}-hover"), |run, handle| {
                run.cx.simulate_mouse_move(handle.into(), at, None, Modifiers::none());
                run.settle(handle);
            });
            self.review(orch, &format!("state-review-{name}-pressed"), |run, handle| {
                run.cx.simulate_mouse_move(handle.into(), at, None, Modifiers::none());
                run.cx.simulate_mouse_down(handle.into(), at, MouseButton::Left, Modifiers::none());
                run.settle(handle);
            });
        }

        // The workspace panel's worktree row is 8pt taller, so More is too.
        self.workspace(orch, "state-workspace-more", more_detail("state-workspace-more"));
        for n in 2..=4 {
            let chord: &'static str = ["", "", "ctrl-2", "ctrl-3", "ctrl-4"][n];
            self.workspace(orch, &format!("state-workspace-view-{n}"), keys(chord));
        }
    }

    /// The terminal states the frames don't draw, over the orchestrator
    /// chat: a selection, the find bar, "Jump to bottom", and the font a
    /// step bigger and smaller (`state-<name>-<theme>.png`; no reference to
    /// diff against, they are checked by eye).
    fn terminal_states(&mut self, orch: &View) {
        use crate::elements::terminal::{FontZoom, TerminalPane, TerminalSettings};
        use shelbi_term::selection::Point as GridPoint;

        let open = |run: &mut Self| -> (WindowHandle<ShelbiWindow>, Option<gpui::Entity<TerminalPane>>) {
            let handle = run.open();
            run.click(handle, orch.clone());
            run.settle(handle);
            let pane = handle.update(&mut run.cx, |w, _, cx| w.offscreen_chat_pane(cx)).unwrap();
            (handle, pane)
        };

        // "Both agents are running…" selected into the next line.
        let (handle, pane) = open(self);
        self.expect("states: the orchestrator's terminal attaches", pane.is_some());
        let Some(pane) = pane else { return };
        pane.update(&mut self.cx, |p, cx| {
            let view = p.terminal_view_mut();
            view.begin_selection(GridPoint::new(23, 2));
            view.update_selection(GridPoint::new(24, 30));
            cx.notify();
        });
        self.save(handle, "state-orchestrator-selection");

        // The find bar, its matches highlighted.
        let (handle, pane) = open(self);
        if let Some(pane) = pane {
            pane.update(&mut self.cx, |p, cx| p.offscreen_find("issues", cx));
        }
        self.save(handle, "state-orchestrator-find");

        // Scrolled back past new output: "Jump to bottom".
        let (handle, pane) = open(self);
        if let Some(pane) = pane {
            pane.update(&mut self.cx, |p, cx| {
                p.feed("\r\n".repeat(40).as_bytes(), cx);
                p.terminal_view_mut().scroll_up(40);
                cx.notify();
            });
        }
        self.save(handle, "state-orchestrator-jump");

        // ⌘+ twice and ⌘− twice: the grid keeps its inset at each size.
        for (name, step) in [("zoom-in", FontZoom::Bigger), ("zoom-out", FontZoom::Smaller)] {
            let (handle, pane) = open(self);
            self.cx.update(|cx| {
                TerminalSettings::zoom(step, cx);
                TerminalSettings::zoom(step, cx);
            });
            // The re-measured grid's size goes out after a debounce.
            self.settle(handle);
            if let Some(pane) = pane {
                pane.update(&mut self.cx, |p, _| p.offscreen_flush_resize());
            }
            self.save(handle, &format!("state-orchestrator-{name}"));
            self.cx.update(|cx| {
                TerminalSettings::zoom(FontZoom::ActualSize, cx);
            });
        }
    }

    /// The sidebar states the frames don't draw, over the orchestrator chat
    /// (`state-sidebar-<name>-<theme>.png`; no reference, checked by eye):
    /// the review sections collapsed, every section collapsed, Zen off, and
    /// the sidebar hidden.
    /// The machine switcher in the real shell (`ms-switcher-ui`), against
    /// 2952:33504 and 2952:26308: at rest on This Mac (`mac1`, as the
    /// mockups name it) with mac2 and devbox held
    /// (`state-switcher-rest`), its menu open (`state-switcher-open`; devbox
    /// red in `state-switcher-open-red`, as the component sheet has it; win1
    /// a recent, hollow), and the window on devbox for each dot the button
    /// shows (`state-switcher-dot-<green|yellow|red>`); the palette's machine
    /// rows (`state-switcher-palette`, `-palette-disconnect`). Nothing reaches a
    /// host: the registry holds each machine as staged. With Tailscale saying
    /// devbox and win1 are offline (`tn-switcher`): `state-switcher-open-offline`,
    /// `-palette-offline` and `-dot-offline`. The registry is let
    /// go after, so the frames that follow have no switcher.
    fn switcher_states(&mut self, orch: &View) {
        use crate::views::sidebar::SidebarHost;
        use shelbi_app::launch::machines::{Dot, MachineId};
        use shelbi_app::launch::RecentRemotes;
        let _ = crate::app::THIS_MAC.set("mac1".into());
        let file = std::env::temp_dir().join(format!("shelbi-visual-switcher-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&file);
        let store = RecentRemotes::at(&file);
        for (ix, host) in ["win1", "devbox", "mac2"].into_iter().enumerate() {
            let at = chrono::Utc::now() - chrono::Duration::minutes(10 - ix as i64);
            let _ = store.remember_machine(host, at);
        }
        let services = self.cx.update(|cx| crate::platform::launch::services(cx));
        self.cx.update(|cx| {
            cx.set_global(crate::platform::launch::LaunchServices {
                remote: services.remote.clone(),
                recents: RecentRemotes::at(&file),
            })
        });
        let stage = |this: &mut Self, devbox: Dot| {
            this.cx.update(|cx| {
                let registry = crate::machine_registry::registry(cx);
                registry.update(cx, |r, cx| {
                    r.stage("mac2", Dot::Green, cx);
                    r.stage("devbox", devbox, cx);
                })
            });
        };

        stage(self, Dot::Green);
        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
        self.save(handle, "state-switcher-rest");

        for (name, devbox) in [("open", Dot::Green), ("open-red", Dot::Red)] {
            stage(self, devbox);
            let handle = self.open();
            self.click(handle, orch.clone());
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.offscreen_sync_tabs(cx);
                    w.sidebar_event(crate::views::sidebar::SidebarEvent::ToggleMachineMenu, window, cx);
                })
                .unwrap();
            self.save(handle, &format!("state-switcher-{name}"));
        }

        // Tailscale says devbox and win1 are offline (`tn-switcher`): the open
        // menu, the palette, and the window on devbox. The frames above and
        // below are what everyone without Tailscale sees.
        let tailscale = |this: &mut Self, offline: &[(&str, i64)]| {
            let file = (!offline.is_empty())
                .then(|| crate::machine_registry::staged_tailnet(offline, &["mac2"], chrono::Utc::now()));
            this.cx.update(|cx| {
                let registry = crate::machine_registry::registry(cx);
                registry.update(cx, |r, cx| r.stage_tailnet(file, cx));
            });
        };
        tailscale(self, &[("devbox", 2), ("win1", 72)]);
        stage(self, Dot::Red);
        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, window, cx| {
                w.offscreen_sync_tabs(cx);
                w.sidebar_event(crate::views::sidebar::SidebarEvent::ToggleMachineMenu, window, cx);
            })
            .unwrap();
        self.save(handle, "state-switcher-open-offline");
        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
        self.settle(handle);
        handle.update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(None, window, cx)).unwrap();
        self.settle(handle);
        self.cx.simulate_keystrokes(handle.into(), "s w i t c h");
        self.save(handle, "state-switcher-palette-offline");
        let handle = self.open();
        handle
            .update(&mut self.cx, |w, window, cx| {
                w.switch_machine(MachineId::Host("devbox".into()), window, cx);
            })
            .unwrap();
        self.save(handle, "state-switcher-dot-offline");
        tailscale(self, &[]);

        // The palette's machine rows (`ms-command`): `switch` finds Switch
        // Machine… and Switch to each other machine, each with its dot (win1
        // a recent, hollow); `disc` the Disconnect rows of the held ones.
        for (keys, name) in [("s w i t c h", "palette"), ("d i s c", "palette-disconnect")] {
            stage(self, Dot::Red);
            let handle = self.open();
            self.click(handle, orch.clone());
            handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
            // A frame notes the switcher shows, so the palette lists them.
            self.settle(handle);
            handle.update(&mut self.cx, |w, window, cx| w.offscreen_open_overlay(None, window, cx)).unwrap();
            self.settle(handle);
            self.cx.simulate_keystrokes(handle.into(), keys);
            self.save(handle, &format!("state-switcher-{name}"));
        }

        for (name, dot) in [("green", Dot::Green), ("yellow", Dot::Yellow), ("red", Dot::Red)] {
            stage(self, dot);
            let handle = self.open();
            handle
                .update(&mut self.cx, |w, window, cx| {
                    w.switch_machine(MachineId::Host("devbox".into()), window, cx);
                })
                .unwrap();
            self.save(handle, &format!("state-switcher-dot-{name}"));
        }

        self.cx.update(|cx| {
            let registry = crate::machine_registry::registry(cx);
            registry.update(cx, |r, cx| {
                r.stage("mac2", Dot::Hollow, cx);
                r.stage("devbox", Dot::Hollow, cx);
            });
            cx.set_global(services);
        });
        let _ = std::fs::remove_file(&file);
    }

    fn sidebar_states(&mut self, orch: &View) {
        use crate::views::sidebar::Section;

        // A workspace stopped at its weekly limit, at the default sidebar
        // width: the raised hand, the whole name, the label shortened to
        // what fits (`state-sidebar-limit-reached`).
        self.sidebar = limit_reached_model();
        let handle = self.open();
        self.click(handle, orch.clone());
        self.save(handle, "state-sidebar-limit-reached");
        self.sidebar = sidebar_model();

        // Workspaces on two machines (`state-sidebar-machines`), against
        // 2679:36984, and at the narrowest width with a workspace's row
        // selected (`state-sidebar-machines-narrow`; no frame, checked by eye).
        self.sidebar = two_machines_model();
        let handle = self.open();
        self.click(handle, orch.clone());
        self.save(handle, "state-sidebar-machines");
        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, _, cx| {
                w.offscreen_sidebar_width(shelbi_app::nav::SIDEBAR_MIN_COLS, cx);
                w.offscreen_select_target(&SidebarTarget::Workspace("charlie".into()), cx);
            })
            .unwrap();
        self.save(handle, "state-sidebar-machines-narrow");
        self.sidebar = sidebar_model();

        for (name, sections) in [
            ("reviews-collapsed", &[Section::Ready, Section::Queued][..]),
            ("all-collapsed", &[Section::Ready, Section::Queued, Section::Workspaces][..]),
        ] {
            let handle = self.open();
            self.click(handle, orch.clone());
            handle
                .update(&mut self.cx, |w, _, cx| {
                    for section in sections {
                        w.offscreen_toggle_section(*section, cx);
                    }
                })
                .unwrap();
            self.save(handle, &format!("state-sidebar-{name}"));
        }

        // The Queued for review section folding closed, and back open, a
        // few frames in (`state-sidebar-fold-<closing|opening>-<ms>`).
        for (name, start_collapsed) in [("closing", false), ("opening", true)] {
            let handle = self.open();
            self.click(handle, orch.clone());
            if start_collapsed {
                handle
                    .update(&mut self.cx, |w, _, cx| w.offscreen_toggle_section(Section::Queued, cx))
                    .unwrap();
                self.settle(handle);
            }
            handle
                .update(&mut self.cx, |w, _, cx| w.offscreen_toggle_section(Section::Queued, cx))
                .unwrap();
            let start = self.now.get();
            for ms in [0, 40, 90, 220] {
                self.now.set(start + Duration::from_millis(ms));
                self.capture_frame(handle, &format!("state-sidebar-fold-{name}-{ms}"));
            }
            self.save(handle, &format!("state-sidebar-fold-{name}-settled"));
        }

        // The `+` tab's New tab (`new-tab-launch`): the launch screen
        // (Figma "Startup · Projects and remote sessions", 2539:10949)
        // under the tab bar, the frame's projects open but 32pixels, so the
        // open ones have tabs beside it.
        if let Some(catalog) = self.cx.update(|cx| cx.try_global::<crate::projects::Catalog>().cloned()) {
            catalog.set_open(&["shelbi", "contextstore"]);
        }
        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_new_tab(window, cx))
            .unwrap();
        self.cx.run_until_parked();
        self.save(handle, "state-new-tab");

        // The `+` turning into the New tab and back (`new-tab-plus-morph`;
        // no frame draws it, checked by eye): the `+` a quarter turn on its
        // way to the `×`, "New tab" sliding out, at points along the curve,
        // then the `×` turning back once the New tab closes.
        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
        self.settle(handle);
        let start = self.now.get();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_new_tab(window, cx))
            .unwrap();
        self.cx.run_until_parked();
        for ms in [0, 20, 60, 120, 240] {
            self.now.set(start + Duration::from_millis(ms));
            self.capture_frame(handle, &format!("state-plus-morph-open-{ms}"));
        }
        let start = self.now.get();
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_close_new_tab(window, cx))
            .unwrap();
        self.cx.run_until_parked();
        for ms in [0, 20, 60, 240] {
            self.now.set(start + Duration::from_millis(ms));
            self.capture_frame(handle, &format!("state-plus-morph-close-{ms}"));
        }

        // The lone `+` under the pointer (no frame draws it, checked by eye).
        crate::theme::motion::reset_pointers();
        crate::theme::motion::hold_pointer("tab-pill-new-tab", false);
        self.save(handle, "state-plus-hovered");
        crate::theme::motion::reset_pointers();

        // A tab in each loaded state (no frame draws it; checked by eye):
        // Shelbi has work in progress, its dot at the pulse's peak (Reduce
        // Motion holds the breath there, so the frame is stable), beside the
        // solid dots of the idle ContextStore and of the current project.
        let catalog = self.cx.update(|cx| cx.try_global::<crate::projects::Catalog>().cloned());
        if let Some(catalog) = &catalog {
            catalog.set_working(&["shelbi"]);
        }
        self.cx.update(|cx| cx.set_reduce_motion(true));
        let handle = self.open();
        self.click(handle, orch.clone());
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
        self.save(handle, "state-tabbar-working");

        // A tab whose project is quitting (`tab-closing-spinner`; no frame
        // draws it, checked by eye): ContextStore's close confirmed, its
        // spinner in the `×`'s slot and "Closing…" over its name, the
        // spinner held still by Reduce Motion so the frame is stable.
        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, _, cx| {
                w.offscreen_sync_tabs(cx);
                w.offscreen_mark_closing("contextstore", cx);
            })
            .unwrap();
        self.save(handle, "state-tabbar-closing");
        self.switcher_states(orch);
        self.cx.update(crate::theme::motion::sync_reduce_motion);
        if let Some(catalog) = &catalog {
            catalog.set_working(&[]);
        }

        self.sidebar.zen_mode = shelbi_state::ZenModeState::Off;
        let handle = self.open();
        self.click(handle, orch.clone());
        self.save(handle, "state-sidebar-zen-off");
        self.sidebar = sidebar_model();

        let handle = self.open();
        self.click(handle, orch.clone());
        handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_toggle_sidebar(cx))
            .unwrap();
        self.save(handle, "state-sidebar-hidden");
    }

    fn views(&mut self, handle: WindowHandle<ShelbiWindow>) -> NativeViews {
        handle.update(&mut self.cx, |w, _, _| w.offscreen_views()).unwrap()
    }

    fn column_counts(&mut self, handle: WindowHandle<ShelbiWindow>) -> Vec<usize> {
        let Some(board) = self.views(handle).0 else {
            return Vec::new();
        };
        board.update(&mut self.cx, |v, _| {
            v.state_mut().model().columns.iter().map(|c| c.cards.len()).collect()
        })
    }

    /// The board, a card selected, as the Issues frame shows it; the
    /// toolbar's undrawn states; then a card's detail over the board.
    /// The Changelog (checked by eye against "Changelog · Dark", whose
    /// "Timeline" frame draws the strip of ticks down the page's edge):
    /// `changelog-empty` before any entry, then `changelog` once the
    /// fixture's entries land (live, on the view's own refresh),
    /// `state-changelog-search` with a query typed (a release newer than
    /// both matches heads the strip, its name whole at the strip's top), and
    /// `state-changelog-next` after J twice (K brings it back). The project
    /// has a `releases:` block over a repository tagged between the
    /// fixture's entries, so the strip draws a release tick between them.
    /// Each release between entries also heads them in the column, a
    /// version header: the divider's rule across the column, then a tag in
    /// the strip's release color (the release's name in a shipping tag's
    /// outline, its 45° point, corners softened by small arcs, and hole on
    /// the left) with the day spelled out and muted beside it; two releases
    /// share one gap, so `changelog` shows a stacked pair under one rule.
    /// `state-changelog-strip` adds a long run of older entries, more
    /// ticks than the strip has room for, with a release every 5 of them,
    /// and reads partway down them, so the strip has slid up in step and a
    /// version header is in view, and `state-changelog-strip-hover`
    /// the same with the pointer on the entry beside a release, its ticks
    /// grown toward it and the release's name riding out with its tick.
    /// `SHELBI_VISUAL_ONLY=changelog`
    /// renders just these.
    fn changelog(&mut self) {
        let dir = shelbi_state::changelog::changelog_dir(PROJECT).expect("the changelog directory");
        let _ = std::fs::remove_dir_all(&dir);
        let yaml = shelbi_state::projects_dir().expect("the projects directory").join(format!("{PROJECT}.yaml"));
        let before = std::fs::read_to_string(&yaml).ok();
        if let Some(text) = &before {
            let repo = write_release_repo(&dir.with_file_name("release-repo"), pinned_now());
            let text = text.replacen("repo: ''\n", &format!("repo: {}\n", repo.display()), 1);
            std::fs::write(&yaml, format!("{text}releases:\n  tags: \"v*.*.*\"\n"))
                .expect("give the project releases");
        }
        self.changelog_pages();
        if let Some(text) = before {
            std::fs::write(&yaml, text).expect("restore the project");
        }
    }

    /// The selected tab's pill sliding to the tab picked (no Figma frame;
    /// checked by eye): `state-tab-slide-rest`, then to another project's tab
    /// at points along its spring (`-<ms>`) and landed (`-landed`), and to
    /// the New tab as the `+` turns into it (`state-tab-slide-new-tab-<ms>`).
    /// `SHELBI_VISUAL_ONLY=tab-slide` renders just these.
    fn tab_slide(&mut self) {
        if let Some(catalog) = self.cx.update(|cx| cx.try_global::<crate::projects::Catalog>().cloned()) {
            catalog.set_open(&[PROJECT, "shelbi", "contextstore", "32pixels"]);
        }
        let handle = self.open();
        self.click(handle, View::Session("orch".into()));
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_sync_tabs(cx)).unwrap();
        self.settle(handle);
        self.capture_frame(handle, "state-tab-slide-rest");
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_switch_to("32pixels", window, cx))
            .unwrap();
        self.slide_frames(handle, "state-tab-slide", &[0, 48, 96, 144, 192, 240, 288]);
        self.slide_frames(handle, "state-tab-slide-landed", &[1000]);
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_new_tab(window, cx))
            .unwrap();
        self.slide_frames(handle, "state-tab-slide-new-tab", &[0, 32, 64, 96, 128, 160]);
        self.slide_frames(handle, "state-tab-slide-new-tab-landed", &[1000]);
    }

    /// The card sliding to the region the focus went to (no Figma frame;
    /// checked by eye), each at points along its spring
    /// (`state-card-<move>-<ms>`): between the panes of a split, to the
    /// sidebar and back, a pane opened, closed and zoomed, and a page.
    /// `SHELBI_VISUAL_ONLY=card-slide` renders just these.
    fn card_slide(&mut self, orch: &View) {
        use shelbi_app::panes::{Direction, LaunchKind, PaneCommand};
        const AT: [u64; 8] = [0, 24, 48, 72, 96, 120, 144, 200];
        type Move<'a> = (&'a str, &'a dyn Fn(&mut ShelbiWindow, &mut gpui::Window, &mut gpui::Context<ShelbiWindow>));
        let handle = self.open();
        self.click(handle, orch.clone());
        self.settle(handle);
        let play = |run: &mut Self, moves: &[Move]| {
            for (name, go) in moves {
                handle.update(&mut run.cx, |w, window, cx| go(w, window, cx)).unwrap();
                run.slide_frames(handle, &format!("state-card-{name}"), &AT);
                run.slide_frames(handle, "", &[1000]);
            }
        };
        play(self, &[("open", &|w, window, cx| w.run_pane_command(PaneCommand::SplitRight, window, cx))]);
        handle.update(&mut self.cx, |w, window, cx| w.load_pane(LaunchKind::Shell, window, cx)).unwrap();
        self.slide_frames(handle, "", &[1000]);
        handle.update(&mut self.cx, |w, _, cx| w.offscreen_flush_pane_resizes(cx)).unwrap();
        self.slide_frames(handle, "", &[1000]);
        play(
            self,
            &[
                ("left", &|w, window, cx| w.run_pane_command(PaneCommand::Focus(Direction::Left), window, cx)),
                ("right", &|w, window, cx| w.run_pane_command(PaneCommand::Focus(Direction::Right), window, cx)),
                ("nav", &|w, window, cx| w.offscreen_focus_nav(window, cx)),
                ("main", &|w, window, cx| w.offscreen_focus_main(window, cx)),
                ("zoom", &|w, window, cx| w.run_pane_command(PaneCommand::Zoom, window, cx)),
                ("unzoom", &|w, window, cx| w.run_pane_command(PaneCommand::Zoom, window, cx)),
                ("close", &|w, window, cx| w.run_pane_command(PaneCommand::Close, window, cx)),
            ],
        );
        self.click(handle, View::Issues);
        self.wait_for_board(handle);
        self.slide_frames(handle, "", &[1000]);
        play(
            self,
            &[
                ("issues-nav", &|w, window, cx| w.offscreen_focus_nav(window, cx)),
                ("issues-main", &|w, window, cx| w.offscreen_focus_main(window, cx)),
            ],
        );
    }

    /// Draw `handle` at 60Hz from now, saving it `at` those milliseconds as
    /// `<screen>-<ms>` (a slide plays no more than a frame or so of itself
    /// between two draws). Only draws with no name for the screen.
    fn slide_frames(&mut self, handle: WindowHandle<ShelbiWindow>, screen: &str, at: &[u64]) {
        let start = self.now.get();
        for ms in (0..=at.last().copied().unwrap_or(0)).step_by(8) {
            self.now.set(start + Duration::from_millis(ms));
            self.cx.run_until_parked();
            if at.contains(&ms) && !screen.is_empty() {
                self.capture_frame(handle, &format!("{screen}-{ms}"));
            } else if ms % 16 == 0 {
                self.cx
                    .update_window(handle.into(), |_, window, cx| window.draw(cx).clear(cx))
                    .unwrap();
            }
        }
    }

    /// The Changelog's image lightbox (no Figma frame; checked by eye): a
    /// bright synthetic shot, bright at its top-left corner where the close
    /// button sits, fit to the window on the dark scrim. `state-lightbox`
    /// with a caption long enough to wrap to two lines and ellipsize,
    /// `state-lightbox-bare` with none. `SHELBI_VISUAL_ONLY=lightbox`
    /// renders just these.
    fn lightbox(&mut self) {
        use crate::views::overlay::lightbox::LightboxImage;
        use shelbi_app::changelog::ImageSource;

        let (w, h) = (1600u32, 1000u32);
        let shot = image::RgbaImage::from_fn(w, h, |x, y| {
            let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
            let v = |a: f32| (a.clamp(0.0, 1.0) * 255.0) as u8;
            image::Rgba([v(1.0 - 0.5 * fx), v(0.95 - 0.6 * fy), v(0.8 + 0.2 * fx * fy), 255])
        });
        let path = self.out.join("lightbox-shot.png");
        shot.save(&path).expect("write the lightbox's image");
        let captions = [
            (
                "state-lightbox",
                "The Issues board after the toolbar restyle: the ⋮ menu and the filter chips share the Figma \
                 Toolbar Button, and the board's columns keep their counts beside each status name, with the \
                 cards' estimates drawn as a bar along their foot. Right-click the image to save it, Esc or a \
                 click anywhere to close it, and h or l (or the arrow keys) to step to the page's other images, \
                 across galleries and entries alike",
            ),
            ("state-lightbox-bare", ""),
        ];
        for (screen, caption) in captions {
            let handle = self.open();
            self.click(handle, View::Changelog);
            let image = LightboxImage {
                source: ImageSource::File(path.clone()),
                width: w as f32,
                height: h as f32,
                caption: caption.into(),
            };
            handle
                .update(&mut self.cx, |w, window, cx| w.open_lightbox(crate::views::overlay::lightbox::Lightbox::single(image), window, cx))
                .unwrap();
            self.save(handle, screen);
        }
        let _ = std::fs::remove_file(&path);
    }

    /// A video on the Changelog (no Figma frame; checked by eye), read and
    /// played by AVFoundation itself, which needs the main thread no test
    /// has: `state-changelog-video-rest`, `-playing` with the pointer over it
    /// and `-watching` without, `-paused` partway, and `-under` the lightbox;
    /// then a drag along its bar, and its end. The clip is the tests', or the
    /// file `SHELBI_VISUAL_VIDEO` names (a few seconds or more).
    /// `SHELBI_VISUAL_ONLY=changelog-video` renders just these.
    fn changelog_video(&mut self) {
        use gpui::{point, px, Modifiers, MouseButton};
        use shelbi_state::changelog::{add_entry, attach_files, prepare_attachments, AttachAs, NewAttachment, NewEntry};
        let dir = shelbi_state::changelog::changelog_dir(PROJECT).expect("the changelog directory");
        let _ = std::fs::remove_dir_all(&dir);
        let source = std::env::var_os("SHELBI_VISUAL_VIDEO").map(PathBuf::from).unwrap_or_else(|| {
            let clip = self.out.join("clip.mp4");
            std::fs::write(&clip, include_bytes!("../tests/fixtures/clip.mp4")).expect("write the clip");
            clip
        });
        let entry = add_entry(
            PROJECT,
            NewEntry {
                title: "The highlight slides between panes".into(),
                date: pinned_now().fixed_offset(),
                author: "orchestrator".into(),
                issues: vec!["pane-focus-slide".into()],
                prs: vec![],
                urls: vec![],
                description: "Moving the focus slides the highlight to the pane it goes to.".into(),
            },
        )
        .expect("add the entry");
        let video = NewAttachment { source, attach_as: AttachAs::Video, alt: Some("The highlight sliding".into()) };
        attach_files(&entry, &prepare_attachments(&[video]).expect("a video")).expect("attach it");

        let handle = self.open();
        self.click(handle, View::Changelog);
        let page = handle.update(&mut self.cx, |w, _, _| w.offscreen_changelog()).unwrap().expect("the page");
        let videos = page.read_with(&self.cx, |p, _| p.videos().clone());
        let now = |cx: &VisualTestAppContext| videos.read_with(cx, |v, _| v.offscreen().pop());
        let ready = self.wait(handle, Duration::from_secs(20), |cx| now(cx).is_some_and(|v| v.ready));
        self.expect("changelog video: its first frame is read", ready);
        let Some(video) = now(&self.cx).filter(|_| ready) else {
            return;
        };
        self.settle(handle);
        self.capture_frame(handle, "state-changelog-video-rest");
        let at = now(&self.cx).map_or(video.at, |v| v.at);

        self.cx.simulate_click(handle.into(), at.center(), Modifiers::none());
        let partway = self.play_frames(handle, |cx| now(cx).is_some_and(|v| v.position > 0.3));
        self.expect("changelog video: a click plays it", partway);
        self.capture_frame(handle, "state-changelog-video-playing");
        let away = point(at.center().x, at.bottom() + px(120.0));
        self.cx.simulate_mouse_move(handle.into(), away, None, Modifiers::none());
        self.capture_frame(handle, "state-changelog-video-watching");
        self.cx.simulate_click(handle.into(), at.center(), Modifiers::none());
        self.cx.simulate_mouse_move(handle.into(), away, None, Modifiers::none());
        self.expect("changelog video: another pauses it", now(&self.cx).is_some_and(|v| v.open && !v.running));
        self.capture_frame(handle, "state-changelog-video-paused");
        let paused = now(&self.cx).map(|v| v.position);

        // Along the bar, which the time beside it leaves about two thirds of
        // the picture.
        let (from, to) = (at.left() + px(60.0), at.left() + at.size.width * 0.6);
        let y = at.bottom() - px(8.0 + 16.0);
        self.cx.simulate_mouse_down(handle.into(), point(from, y), MouseButton::Left, Modifiers::none());
        self.cx.simulate_mouse_move(handle.into(), point(to, y), Some(MouseButton::Left), Modifiers::none());
        self.cx.simulate_mouse_up(handle.into(), point(to, y), MouseButton::Left, Modifiers::none());
        let sought = now(&self.cx).map(|v| v.position);
        self.expect("changelog video: the bar seeks", sought.is_some() && sought != paused);
        let idle = self.play_frames(handle, |_| false);
        self.expect("changelog video: a seek while paused stays there", !idle && now(&self.cx).map(|v| v.position) == sought);
        self.capture_frame(handle, "state-changelog-video-sought");

        let shot = crate::views::overlay::lightbox::LightboxImage {
            source: shelbi_app::changelog::ImageSource::Missing("none.png".into()),
            width: 300.0,
            height: 200.0,
            caption: "A lightbox over the page".into(),
        };
        let shot = crate::views::overlay::lightbox::Lightbox::single(shot);
        handle.update(&mut self.cx, |w, window, cx| w.open_lightbox(shot, window, cx)).unwrap();
        self.settle(handle);
        self.capture_frame(handle, "state-changelog-video-under");
        self.cx.simulate_keystrokes(handle.into(), "escape");
        self.settle(handle);

        self.cx.simulate_click(handle.into(), at.center(), Modifiers::none());
        let ended = self.play_frames(handle, |cx| now(cx).is_some_and(|v| !v.open));
        self.expect("changelog video: its end goes back to its first frame", ended);
        self.capture_frame(handle, "state-changelog-video-ended");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Draw `handle` as the display would, the main run loop turning between
    /// frames, until `done` or no frame is asked for (30 seconds at most).
    /// Whether it was `done`.
    fn play_frames(&mut self, handle: WindowHandle<ShelbiWindow>, done: impl Fn(&VisualTestAppContext) -> bool) -> bool {
        use objc2_foundation::{NSDate, NSRunLoop};
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.008));
            self.cx.advance_clock(Duration::from_millis(8));
            self.cx.run_until_parked();
            let asked = self
                .cx
                .update_window(handle.into(), |_, window, cx| {
                    let asked = window.simulate_next_frame(cx);
                    window.draw(cx).clear(cx);
                    asked
                })
                .unwrap();
            if done(&self.cx) {
                return true;
            }
            if asked == 0 {
                return false;
            }
        }
        false
    }

    fn changelog_pages(&mut self) {
        let handle = self.open();
        self.click(handle, View::Changelog);
        let page = handle.update(&mut self.cx, |w, _, _| w.offscreen_changelog()).unwrap();
        let Some(page) = page else {
            return self.expect("changelog: the page opens", false);
        };
        let read = self.wait(handle, Duration::from_secs(10), |cx| {
            page.read_with(cx, |v, _| !v.model().is_loading())
        });
        self.expect("changelog: the first read lands, empty", read && page.read_with(&self.cx, |v, _| v.model().total() == 0));
        self.capture(handle, "changelog-empty");

        write_changelog_fixtures(pinned_now());
        let live = self.wait(handle, Duration::from_secs(10), |cx| {
            page.read_with(cx, |v, _| v.model().total() == CHANGELOG_FIXTURES.len())
        });
        self.expect("changelog: added entries appear live", live);
        let first = page.read_with(&self.cx, |v, _| v.model().visible().next().map(|e| e.title.clone()));
        self.expect(
            "changelog: newest first",
            first.as_deref() == Some(CHANGELOG_FIXTURES[0].0),
        );
        self.settle(handle);
        // Every entry ticked, newest first, each release between the
        // entries merged before and after it.
        let strip: Vec<String> = page.read_with(&self.cx, |v, _| {
            v.model()
                .strip()
                .iter()
                .map(|s| match s {
                    shelbi_app::changelog::StripSlot::Entry { ix, .. } => ix.to_string(),
                    shelbi_app::changelog::StripSlot::Release(r) => r.tag.clone(),
                })
                .collect()
        });
        self.expect(
            "changelog: the strip ticks each entry and each release between them",
            strip == ["0", "1", "v0.14.0", "2", "v0.13.3", "v0.13.2", "3", "v0.13.0", "4"],
        );
        self.capture(handle, "changelog");

        handle
            .update(&mut self.cx, |w, window, cx| {
                if let Some(page) = w.offscreen_changelog() {
                    page.update(cx, |v, cx| v.search_for("board", window, cx));
                }
            })
            .unwrap();
        self.settle(handle);
        let matched = page.read_with(&self.cx, |v, _| v.model().match_count());
        self.expect("changelog: the search narrows to two entries", matched == 2);
        // Three releases are newer than both matches, so one heads the
        // strip: its name, centered on the first tick, reaches above the
        // ticks' clip and still draws whole.
        let first = page.read_with(&self.cx, |v, _| v.first_release_name());
        self.expect(
            "changelog: a release at the strip's top draws its name whole",
            first == Some((true, true)),
        );
        self.save(handle, "state-changelog-search");

        let handle = self.open();
        self.click(handle, View::Changelog);
        self.settle(handle);
        handle
            .update(&mut self.cx, |w, window, cx| {
                if let Some(page) = w.offscreen_changelog() {
                    page.update(cx, |v, cx| {
                        v.press(crate::views::changelog::Nav::NextEntry, window, cx);
                        v.press(crate::views::changelog::Nav::NextEntry, window, cx);
                    });
                }
            })
            .unwrap();
        self.settle(handle);
        let top = handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_changelog().map(|p| p.read(cx).scroll_top()))
            .unwrap();
        // Five entries overflow the window by less than the first one's
        // height, so J stops at the end, inside it.
        self.expect(
            "changelog: J moves the view down",
            top.is_some_and(|t| t.item_ix >= 1 || t.offset_in_item > px(0.0)),
        );
        self.capture(handle, "state-changelog-next");
        handle
            .update(&mut self.cx, |w, window, cx| {
                if let Some(page) = w.offscreen_changelog() {
                    page.update(cx, |v, cx| {
                        for _ in 0..3 {
                            v.press(crate::views::changelog::Nav::PreviousEntry, window, cx);
                        }
                    });
                }
            })
            .unwrap();
        self.settle(handle);
        let top = handle
            .update(&mut self.cx, |w, _, cx| w.offscreen_changelog().map(|p| p.read(cx).scroll_top()))
            .unwrap();
        self.expect(
            "changelog: K comes back to the first entry",
            top.is_some_and(|t| t.item_ix == 0 && t.offset_in_item == px(0.0)),
        );

        // A long changelog: more ticks than the strip has room for, read
        // partway down. The extra entries go again after, so the pages
        // after this one see the fixture alone.
        let extra = write_long_changelog(pinned_now(), 120);
        let total = CHANGELOG_FIXTURES.len() + extra.len();
        // This window's page (the J/K steps opened a second window).
        let Some(page) = handle.update(&mut self.cx, |w, _, _| w.offscreen_changelog()).unwrap() else {
            return self.expect("changelog: the page opens", false);
        };
        let live = self.wait(handle, Duration::from_secs(10), |cx| {
            page.read_with(cx, |v, _| v.model().total() == total)
        });
        self.expect("changelog: the long run lands", live);
        self.expect(
            "changelog: the strip covers entries past the first page",
            page.read_with(&self.cx, |v, _| {
                v.model().visible().count() < total
                    && v.model().strip().len() == total + FIXTURE_RELEASES + LONG_RELEASES
            }),
        );
        handle
            .update(&mut self.cx, |w, window, cx| {
                if let Some(page) = w.offscreen_changelog() {
                    page.update(cx, |v, cx| {
                        for _ in 0..12 {
                            v.press(crate::views::changelog::Nav::PageDown, window, cx);
                        }
                    });
                }
            })
            .unwrap();
        self.settle(handle);
        self.expect(
            "changelog: a version header is in view among the long run",
            page.read_with(&self.cx, |v, _| v.versions_in_view() > 0),
        );
        self.capture(handle, "state-changelog-strip");
        // The pointer on a release's tick: it pulls out, its name riding
        // out with it, and no label shows (the name is beside the tick).
        use crate::views::changelog::HoverSlot;
        let release = page.read_with(&self.cx, |v, _| v.strip_hover_point(HoverSlot::Release));
        self.expect("changelog: a release is in the strip's room to point at", release.is_some());
        if let Some((at, _)) = release {
            self.cx.simulate_mouse_move(handle.into(), at, None, gpui::Modifiers::none());
            self.settle(handle);
            let named = page.read_with(&self.cx, |v, _| v.strip_label());
            self.expect("changelog: the label hides over a release", named.is_none());
        }
        // The pointer on the entry beside it: the ticks near it grow toward
        // it, the release's name still riding out with its tick, and the
        // label right of the strip names that entry.
        let entry = page.read_with(&self.cx, |v, _| v.strip_hover_point(HoverSlot::Entry));
        self.expect("changelog: the strip is drawn to point at", entry.is_some());
        if let Some((at, caption)) = entry {
            self.cx.simulate_mouse_move(handle.into(), at, None, gpui::Modifiers::none());
            self.settle(handle);
            let named = page.read_with(&self.cx, |v, _| v.strip_label());
            if named != caption {
                println!("      label: {named:?}, expected {caption:?}");
            }
            self.expect(
                "changelog: the label names the entry nearest the pointer",
                named.is_some() && named == caption,
            );
            self.capture(handle, "state-changelog-strip-hover");
        }
        for path in extra {
            let _ = std::fs::remove_file(path);
        }
        self.cx
            .update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
        self.cx.run_until_parked();
    }

    fn issues(&mut self) {
        let handle = self.open();
        self.click(handle, View::Issues);
        let loaded = self.wait_for_board(handle);
        self.expect("issues: the board loads the mockup's 19 open cards", loaded);
        let counts = self.column_counts(handle);
        println!("      columns: {counts:?}");
        self.expect(
            "issues: the column counts read 10 / 6 / 2 / 1",
            counts.iter().take(4).copied().eq([10, 6, 2, 1]),
        );
        self.capture(handle, "state-issues-unfiltered");
        self.frame_filter(handle);
        let filtered = self.column_counts(handle);
        self.expect(
            "issues: the task filter keeps every card",
            filtered.iter().take(4).copied().eq([10, 6, 2, 1]),
        );
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().select(1, 0);
                cx.notify();
            });
        }
        self.capture(handle, "issues");

        // Each filter chip with its menu open: the chip in the Select style
        // whether or not its filter is set (Workspace: unset; Workflow: set).
        for (screen, workspace) in [("state-issues-workspace-open", true), ("state-issues-workflow-open", false)] {
            if let (Some(board), _, _) = self.views(handle) {
                board.update(&mut self.cx, |v, cx| {
                    let state = v.state_mut();
                    if workspace {
                        state.open_workspace_dropdown();
                    } else {
                        state.open_workflow_dropdown();
                    }
                    cx.notify();
                });
            }
            self.capture(handle, screen);
            if let (Some(board), _, _) = self.views(handle) {
                board.update(&mut self.cx, |v, cx| {
                    v.state_mut().mode = crate::views::board_state::Mode::Board;
                    cx.notify();
                });
            }
        }

        // The header's ⋮ open, as a click opens it (no row lit): the page's
        // rows (node 2753:11687), then the pane's.
        self.pane_menu(handle, true);
        self.capture(handle, "state-issues-more-menu");
        self.pane_menu(handle, false);

        // Tracked cards (`Plans/tracker-per-workflow.md` [D16], U5, checked
        // by eye): the board's issues as Linear's (and, for the frame, two as
        // GitHub's) carry the tracker's mark and identifier; every fourth
        // stays local, drawn as before. Then the plain read again.
        for (screen, github) in [("state-issues-tracked", false), ("state-issues-tracked-github", true)] {
            if let (Some(board), _, _) = self.views(handle) {
                board.update(&mut self.cx, |v, cx| {
                    let mut read = shelbi_app::board::read_open_board(PROJECT);
                    if let shelbi_app::board::BoardOutcome::Warm { base_tasks, .. } = &mut read.board {
                        for (n, tf) in base_tasks.iter_mut().enumerate().filter(|(n, _)| n % 4 != 3) {
                            let (backend, identifier) = if github {
                                (shelbi_core::IssueTrackerBackend::Github, format!("#{}", 120 + n))
                            } else {
                                (shelbi_core::IssueTrackerBackend::Linear, format!("ENG-{}", 470 + n))
                            };
                            tf.home = shelbi_state::IssueHome::Tracker {
                                backend,
                                identifier: Some(identifier),
                                url: None,
                                rank: None,
                            };
                        }
                    }
                    v.state_mut().apply_reads(Some(read), None);
                    cx.notify();
                });
            }
            self.capture(handle, screen);
        }
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().apply_reads(Some(shelbi_app::board::read_open_board(PROJECT)), None);
                cx.notify();
            });
        }

        // `/`, then a query: the search narrows the cards as it is typed.
        self.cx.simulate_keystrokes(handle.into(), "/ t e r m i n a l");
        self.settle(handle);
        let counts = self.column_counts(handle);
        println!("      searched: {counts:?}");
        self.expect(
            "issues: `terminal` narrows the board to its two cards",
            counts.iter().sum::<usize>() == 2,
        );
        self.save(handle, "state-issues-search");

        // Backlog collapsed (node 2165:94), then under a long status name:
        // whole, and cut where the strip runs out.
        let handle = self.open();
        self.click(handle, View::Issues);
        self.wait_for_board(handle);
        self.frame_filter(handle);
        for (screen, label) in [
            ("state-issues-collapsed", None),
            ("state-issues-collapsed-long", Some("Waiting on product and design review")),
            (
                "state-issues-collapsed-cut",
                Some(
                    "Waiting on product, design, security, legal, localization, accessibility, \
                     performance, documentation, support, marketing and executive review before release",
                ),
            ),
        ] {
            if let (Some(board), _, _) = self.views(handle) {
                board.update(&mut self.cx, |v, cx| {
                    let state = v.state_mut();
                    if label.is_none() {
                        state.toggle_column(0);
                        state.select(1, 0);
                    }
                    if let Some(label) = label {
                        state.relabel_column(0, label);
                    }
                    cx.notify();
                });
            }
            self.capture(handle, screen);
        }
        self.cx
            .update_window(handle.into(), |_, window, _| window.remove_window())
            .unwrap();
        self.cx.run_until_parked();

        // A card's task pane over the board, in progress and ready to start.
        self.task_panes();

    }

    /// The Done column on a GitHub project whose history is 27 minutes old and
    /// whose `gh` fails every call (`state-issues-done-old`), then with nothing
    /// saved (`state-issues-done-failed`). The history is read through the real
    /// store; the open columns keep the fixture's cards.
    fn done_history(&mut self) {
        let home = shelbi_state::root().expect("the sandbox's root");
        let bin = home.join("no-gh");
        std::fs::create_dir_all(&bin).expect("the stub's directory");
        std::fs::write(bin.join("gh"), "#!/bin/sh\necho \"couldn't connect\" >&2\nexit 1\n").expect("write the stub");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).expect("chmod the stub");
        }
        let path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: an offscreen tool; nothing else here reads `PATH` meanwhile.
        unsafe { std::env::set_var("PATH", format!("{}:{path}", bin.display())) };

        // The open columns' cards, read while the project is still local.
        let open = || shelbi_app::board::read_open_board(PROJECT);
        let mut cards = vec![open(), open()];

        let yaml = home.join(format!("projects/{PROJECT}.yaml"));
        let local = std::fs::read_to_string(&yaml).expect("the fixture's project");
        std::fs::write(
            &yaml,
            format!("{local}\nissue_tracker:\n  backend: github\n  github:\n    repo: example/none\n"),
        )
        .expect("put the project on GitHub");
        let at = chrono::Utc::now();
        let issues = [
            "Remember the last open project",
            "Copy a block of terminal output",
            "Show a worker's branch on its card",
            "Stop the poller when the hub sleeps",
            "Group the activity feed by day",
        ]
        .into_iter()
        .enumerate()
        .map(|(n, title)| shelbi_state::IssueFile {
            task: serde_json::from_value(serde_json::json!({
                "id": format!("done-{n}"), "title": title, "column": "done", "priority": 0,
                "created_at": at, "updated_at": at
            }))
            .expect("an issue"),
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Tracker {
                backend: shelbi_core::IssueTrackerBackend::Github,
                identifier: Some(format!("#{}", 240 - n)),
                url: None,
                rank: None,
            },
        })
        .collect::<Vec<_>>();
        let saved = home.join(format!("projects/{PROJECT}/done-history.json"));
        let source = shelbi_orchestrator::source::local_handle(PROJECT);
        for (screen, history) in [("state-issues-done-old", true), ("state-issues-done-failed", false)] {
            if history {
                let page = serde_json::json!({
                    "fetched_at": (at - chrono::Duration::minutes(27)).to_rfc3339(),
                    "issues": issues,
                });
                std::fs::write(&saved, page.to_string()).expect("save the history");
            } else {
                let _ = std::fs::remove_file(&saved);
            }
            // Staged before the window opens, so it's the first page it reads.
            let handle = self.open();
            self.click(handle, View::Issues);
            let (Some(board), _, _) = self.views(handle) else { return };
            board.update(&mut self.cx, |v, _| v.stop_workers());
            // A refresh that failed behind the first read shows on a later one.
            let mut page = source.source.closed_page();
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(100));
                page = source.source.closed_page();
            }
            // What its workers were still reading lands before the scene's.
            self.settle(handle);
            let read = cards.pop().expect("a read per screen");
            board.update(&mut self.cx, |v, cx| {
                let state = v.state_mut();
                state.apply_reads(Some(read), Some(page));
                // Backlog and To do fold away, so Done fits in the window.
                state.toggle_column(0);
                state.toggle_column(1);
                state.select(2, 0);
                cx.notify();
            });
            self.save(handle, screen);
        }
        std::fs::write(&yaml, local).expect("put the project back");
    }

    /// Set the board's workflow filter to `task`, as the Issues frames'
    /// Header shows it (quietly: no status note in the footer).
    fn frame_filter(&mut self, handle: WindowHandle<ShelbiWindow>) {
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| v.restore_workflow_filter(Some("task".into()), cx));
        }
        self.settle(handle);
    }

    /// The task pane over the board, the Task pane frames' task open: in
    /// progress (2172:722, Backlog collapsed, its branch cut) and ready to
    /// start (2573:10737, in To Do, no branch yet), each with the frames'
    /// body. The In progress frame's live session is `dt-task-pane-session`'s,
    /// so the pane's details fill it here. Then the pane's states no
    /// frame draws (`state-task-pane-*`, checked by eye).
    fn task_panes(&mut self) {
        let (title, _) = TASK_PANE;
        save_pane_task(Column::in_progress(), true);
        // alpha works it, mid-task: the pane's live session.
        let alpha = format!("{PROJECT}/ws/alpha");
        *self.sessions.over.lock().unwrap() = vec![(alpha, Arc::new(pane_session_screen) as Screen)];
        if let Some(row) = self.sidebar.workspaces.iter_mut().find(|w| w.name == "alpha") {
            row.current_task = Some(IN_PROGRESS[0].0.into());
        }
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().toggle_column(0);
                cx.notify();
            });
        }
        let shown = self.pane_title(handle).as_deref() == Some(title);
        self.expect("task-pane: the pane shows the task", shown);
        let (board, _, _) = self.views(handle);
        let live = board.is_some_and(|b| b.read_with(&self.cx, |v, _| v.pane_session_view().is_some()));
        self.expect("task-pane: the pane shows alpha's live session", live);
        self.save(handle, "task-pane");
        self.sessions.over.lock().unwrap().clear();
        self.sidebar = sidebar_model();

        save_pane_task(Column::todo(), false);
        let handle = self.open_pane();
        self.save(handle, "task-pane-idle");

        // The More menu open.
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().toggle_pane_menu();
                cx.notify();
            });
        }
        self.save(handle, "state-task-pane-menu");

        // More ▸ Delete issue… chosen: its confirm, over the board and pane.
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                let state = v.state_mut();
                let delete = state.pane_actions().iter().position(|a| *a == crate::views::board_state::PaneAction::Delete);
                state.toggle_pane_menu();
                if let Some(ix) = delete {
                    state.choose_pane_action(ix);
                }
                cx.notify();
            });
        }
        let asked = self.views(handle).0.is_some_and(|b| b.update(&mut self.cx, |v, _| v.state_mut().delete_confirm().is_some()));
        self.expect("state-task-pane-delete: Delete asks first", asked);
        self.save(handle, "state-task-pane-delete");

        // Each property's picker open under its value, then the keyboard
        // on Workflow (Tab, Tab): the Ghost focus.
        for property in crate::views::board_state::Property::ALL {
            let handle = self.open_pane();
            if let (Some(board), _, _) = self.views(handle) {
                board.update(&mut self.cx, |v, cx| {
                    v.state_mut().toggle_property(property);
                    cx.notify();
                });
            }
            self.save(handle, &format!("state-task-pane-{}-picker", property.slug()));
        }
        let handle = self.open_pane();
        self.cx.simulate_keystrokes(handle.into(), "tab tab");
        self.save(handle, "state-task-pane-focus");

        // Dragged wide (as wide as the frame's main area lets it): the
        // properties in their column beside the title and body.
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| v.set_pane_width(904.0, cx));
        }
        self.settle(handle);
        let split = self.views(handle).0.is_some_and(|b| {
            b.read_with(&self.cx, |v, _| v.pane_layout() == crate::views::pane_width::PaneLayout::Split)
        });
        self.expect("state-task-pane-wide: the properties are beside the body", split);
        self.save(handle, "state-task-pane-wide");

        // Another card picked beside it: the one pane shows it, the board
        // as it was.
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().open_detail("retry-agent");
                cx.notify();
            });
        }
        let shown = self.pane_title(handle).as_deref() == Some("Retry failed agent starts");
        self.expect("state-task-pane-switched: the pane follows the card", shown);
        self.save(handle, "state-task-pane-switched");

        // A body four times the frame's, paged down.
        let (_, body) = TASK_PANE;
        save_task_body(&body.repeat(4));
        let handle = self.open_pane();
        self.cx.simulate_keystrokes(handle.into(), "pagedown");
        self.save(handle, "state-task-pane-scrolled");

        // In progress: the More menu's Delete dimmed (a workspace works it).
        save_pane_task(Column::in_progress(), true);
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().toggle_pane_menu();
                cx.notify();
            });
        }
        self.save(handle, "state-task-pane-menu-active");

        // No body at all.
        save_task_body("");
        let handle = self.open_pane();
        self.save(handle, "state-task-pane-empty");

        // A fenced yaml block, read: highlighted, its fences hidden. Then
        // with the caret in it: the fences shown to be edited.
        save_task_body(CODE_BODY);
        let handle = self.open_pane();
        self.save(handle, "state-task-pane-code");
        let handle = self.open_pane();
        let body = self.views(handle).0.and_then(|b| {
            b.read_with(&self.cx, |v, _| v.pane_editors.as_ref().map(|e| e.body.clone()))
        });
        if let Some(body) = body {
            let at = CODE_BODY.find("runs-on").unwrap_or(0);
            self.cx
                .update_window(handle.into(), |_, window, cx| {
                    body.update(cx, |b, cx| {
                        b.focus_at(false, window, cx);
                        b.model.move_to(at, false);
                        cx.notify();
                    })
                })
                .unwrap();
        }
        self.settle(handle);
        self.save(handle, "state-task-pane-code-editing");

        // A task the board doesn't have (deleted since it was opened).
        let handle = self.open_pane();
        if let (Some(board), _, _) = self.views(handle) {
            board.update(&mut self.cx, |v, cx| {
                v.state_mut().open_detail("deleted-task");
                cx.notify();
            });
        }
        self.save(handle, "state-task-pane-missing");

        // The fixture's own card back as the other screens draw it.
        let Card(id, title, body) = &IN_PROGRESS[0];
        save_task(id, title, body, Column::in_progress(), 1, Some("bravo"));
    }

    /// The board with the Task pane frames' task open in the pane.
    fn open_pane(&mut self) -> WindowHandle<ShelbiWindow> {
        let handle = self.open();
        self.click(handle, View::Issues);
        self.wait_for_board(handle);
        self.frame_filter(handle);
        handle
            .update(&mut self.cx, |w, window, cx| w.offscreen_open_task(IN_PROGRESS[0].0, window, cx))
            .unwrap();
        self.settle(handle);
        // The pane's slide runs on the executor's clock, not the one `settle`
        // moves.
        self.cx.advance_clock(crate::views::column_swap::SLIDE);
        self.settle(handle);
        handle
    }

    /// The title the open pane shows, once its task has loaded.
    fn pane_title(&mut self, handle: WindowHandle<ShelbiWindow>) -> Option<String> {
        let (board, _, _) = self.views(handle);
        board?.update(&mut self.cx, |v, _| v.detail_text()).map(|(_, title, _)| title)
    }

    fn wait_for_board(&mut self, handle: WindowHandle<ShelbiWindow>) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            self.settle(handle);
            if self.column_counts(handle).iter().take(4).sum::<usize>() >= 19 {
                return true;
            }
        }
        false
    }
}

/// A body holding a fenced yaml block (`state-task-pane-code`).
const CODE_BODY: &str = "Run the plugin's unit tests in CI:\n\n```yaml\nopencode-plugin:\n  runs-on: ubuntu-latest\n  \
timeout-minutes: 10 # node is quick\n  steps:\n    - uses: actions/checkout@v4\n    - run: npm test\n      \
working-directory: \"plugins/opencode\"\n```\n\nThen require the job on main.";

/// `docs-images`' document: images beside it, at the space's root, and
/// missing.
const IMAGES_DOC: &str = "# Images\n\nThe review screen, as it shipped:\n\n![The review screen](assets/screenshot.png)\n\n![Passing](ok.png) ![Pending](warn.png)\n\n![Architecture diagram](diagram.png) is still to come.\n";

/// The document `docs-blocks` opens: code, a table, a quote and a rule.
const BLOCKS_DOC: &str = "# Blocks\n\nA line with `inline code` and [a link](https://example.com).\n\n```rust\nfn main() {\n    println!(\"hello\");\n}\n```\n\n| Setting | Default |\n|---|---|\n| Contrast | 0 |\n| Opacity | 100 |\n\n> Quoted from the plan.\n\n---\n\n- [x] Done\n- [ ] To do\n";

/// `docs-headings`' document: every heading level, each over body text.
/// A plan with sections and subsections, a few paragraphs under each.
fn contents_doc() -> String {
    let mut text = "# Remote workspaces\n\nRun an agent on another machine as if it were here.\n".to_string();
    for heading in [
        "## Overview",
        "## Configuration",
        "### Remote hosts",
        "### SSH keys and the agent",
        "## Syncing the worktree",
        "### What is copied, and what the machine keeps between tasks",
        "#### Ignored files",
        "## Losing the connection",
        "## Open questions",
    ] {
        text += &format!("\n{heading}\n");
        for _ in 0..3 {
            text += "\nEach machine has a work folder of its own. Shelbi makes the worktree there, starts the agent in a session that outlives the connection, and shows it here.\n";
        }
    }
    text
}

const HEADING_LEVELS_DOC: &str = "# Heading levels\n\nEach level has its own size and weight, as ContextStore's editor sets them.\n\n## Section\n\nA section heading over a paragraph of body text.\n\n### Subsection\n\nBody text reads at the document's size, which the terminal font size sets.\n\n#### Detail\n\nA detail heading, a step above the body.\n\n##### Minor\n\nA minor heading, close to the body's size.\n\n###### Note\n\nThe smallest level, in the secondary text color.\n";

/// A tailnet with everything a row can say: tagged machines first, an SSH
/// alias, one the project has, one offline, and more than the New tab shows.
fn tailnet_sample() -> Vec<shelbi_app::launch::TailnetPeer> {
    use shelbi_app::launch::TailnetPeer;
    use shelbi_state::tailnet::PeerState;
    let peer = |name: &str, os: &str, host: &str| TailnetPeer {
        name: name.into(),
        os: os.into(),
        host: host.into(),
        state: PeerState::Online,
        ..Default::default()
    };
    vec![
        TailnetPeer { tagged: true, alias: true, ..peer("gpu-box", "linux", "jlong@gpu-box") },
        TailnetPeer { tagged: true, added: true, ..peer("ci-runner", "linux", "ci-runner") },
        TailnetPeer { alias: true, ..peer("mac2", "macOS", "mac2") },
        TailnetPeer {
            state: PeerState::Offline,
            last_seen: Some(chrono::Utc::now() - chrono::Duration::hours(2)),
            ..peer("ohmacky", "macOS", "ohmacky.tail0000.ts.net")
        },
        peer("pi", "linux", "pi.tail0000.ts.net"),
        peer("studio", "macOS", "studio.tail0000.ts.net"),
    ]
}

/// A hub 12 seconds into the first step of setting the docs up.
fn setting_up_docs() -> shelbi_app::docs::DocsStatus {
    use shelbi_app::settings::machine_check::StageState;
    let steps = [
        ("Checking GitHub for docs/planning…", StageState::Running),
        ("Create the docs branch", StageState::Waiting),
        ("Add starter files", StageState::Waiting),
    ];
    shelbi_app::docs::DocsStatus::in_setup().with_setup(Some(docs_setup(&steps, None)))
}

/// A hub whose setup of the docs didn't reach GitHub.
fn docs_setup_failed() -> shelbi_app::docs::DocsStatus {
    use shelbi_app::settings::machine_check::StageState;
    let why = "git fetch took longer than 120s";
    let steps = [("Couldn’t reach GitHub for docs/planning", StageState::Failed)];
    shelbi_app::docs::DocsStatus::setup_failed(why).with_setup(Some(docs_setup(&steps, Some(why))))
}

fn docs_setup(
    steps: &[(&str, shelbi_app::settings::machine_check::StageState)],
    detail: Option<&str>,
) -> shelbi_app::docs::DocsSetup {
    let line = |(text, state): &(&str, _)| shelbi_app::docs::DocsSetupLine {
        text: (*text).into(),
        state: *state,
        detail: detail.map(str::to_string),
        limit_secs: 120,
    };
    shelbi_app::docs::DocsSetup { steps: steps.iter().map(line).collect(), running_ms: 12_000 }
}
