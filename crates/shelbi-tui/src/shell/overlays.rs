//! The single-process TUI's in-process overlays (removing-tmux Phase 4d).
//!
//! The shell holds one [`ActiveOverlay`] at a time, feeds it keys/mouse from the
//! one event loop, draws it centered over the full window (sidebar + main area),
//! and acts on the [`OverlayEvent`] it yields. Each variant wraps a shared
//! overlay type from [`crate::overlay`],
//! so the in-process overlays and the legacy tmux popups run the exact same
//! rendering and decision logic.
//!
//! What this module owns: routing a key/click/draw to the active overlay,
//! building the palette's [`CommandModel`] from the shell's live sidebar model,
//! and opening each overlay. Turning an activated palette [`Entry`] into a
//! command effect, and running blocking effects off the UI thread, is the
//! shell's job (see [`super`]).

use crossterm::event::{KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::widgets::Clear;
use ratatui::Frame;

use std::path::Path;

use std::collections::HashMap;

use shelbi_core::Column;
use shelbi_palette::Entry;
use shelbi_state::keymap::{DisplayStyle, Keymaps, PopoverAction};
use shelbi_state::IssueFile;

use crate::overlay::palette::ProjectEntry;
use crate::overlay::{self, centered_pct, centered_rect};

/// What the shell should do after feeding input to the active overlay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayEvent {
    /// Keep the overlay open.
    Stay,
    /// Close the overlay; focus returns to the agent (the main terminal view).
    Close,
    /// Close the overlay and move focus to the sidebar (palette Tab).
    FocusSidebar,
    /// The palette activated this entry; the shell resolves it to an effect.
    RunEntry(Entry),
    /// The review-confirm dialog chose a slot to load the task onto.
    ReviewConfirmed { task_id: String, slot: String },
    /// The review-confirm / reject prompt was cancelled.
    ReviewCancelled,
    /// A pending bump's dialog: stop the wait (or dismiss its failure).
    ReviewStopWaiting { task_id: String },
    /// A failed bump's dialog: dismiss it and pick a review workspace again.
    ReviewPickAgain { task_id: String },
    /// The reject prompt submitted a reason for the task.
    Rejected { task_id: String, reason: String },
    /// The Zen intro resolved; the shell toggles Zen and/or persists the flag.
    ZenResult {
        project: String,
        confirmed: bool,
        dont_show_again: bool,
    },
    /// The Add-project form submitted these answers; the shell creates the
    /// project off-thread through the one creation engine. Boxed: the plan
    /// (which carries the whole `issue_tracker` block) dwarfs every other
    /// variant.
    AddProjectSubmit(Box<shelbi_app::new_project::NewProject>),
    /// The Add-project form was cancelled.
    AddProjectCancel,
    /// About Shelbi asked to open this page in the browser; it stays open.
    OpenUrl(String),
    /// Contact Us sent this: the shell posts it off the UI thread and hands
    /// the answer back to the dialog.
    FeedbackSend(shelbi_app::feedback::Submission),
    /// New task's Create Task: the shell runs the create off the UI thread
    /// and hands the answer back to the dialog.
    NewTaskCreate(shelbi_app::new_task::CreateRequest),
    /// About Shelbi's Acknowledgements link: the bundled software, in its
    /// place.
    OpenAcknowledgements,
    /// The launch screen asked for this (open a project, a dialog, leave).
    Launch(crate::launch::LaunchStep),
    /// Connect to Remote Session connected to this session.
    RemoteConnected(shelbi_app::launch::RemoteSession),
    /// Close All Other Projects was confirmed: close these projects.
    CloseOthersConfirmed(Vec<String>),
    /// Switch orchestrator provider landed: close the dialog and say this.
    OrchestratorSwitched(String),
    /// The load menu's pick, for the pane it was opened for.
    LoadPane(shelbi_app::panes::LaunchKind),
    /// Simulators…' Stop.
    StopSimulator(shelbi_app::sim_remote::SimRef),
    /// A result review's Accept (confirmed first when the result failed).
    ResultAccept { task_id: String },
    /// A result review's Send Back…: ask for the reason.
    ResultSendBack { task_id: String },
    /// A result review's Open Workspace: show this workspace.
    ResultOpenWorkspace(String),
    /// A No Git issue's Open Folder: show this folder in the file manager.
    ResultOpenFolder(String),
    /// A result's `docs:` link: the Documentation, at this path.
    OpenDocPath(String),
    /// A result's link that is neither a URL nor a doc: copy it.
    CopyText(String),
    /// A result review's More: the issue's description, in its place.
    ResultShowDescription,
}

/// The overlay currently drawn over the main area, with its runtime state.
pub enum ActiveOverlay {
    Palette(overlay::palette::Palette),
    ReviewConfirm {
        task_id: String,
        dialog: overlay::review_confirm::Dialog,
    },
    RejectReason {
        task_id: String,
        prompt: overlay::review_reject::RejectPrompt,
    },
    ErrorLog {
        project: String,
        viewer: overlay::error_log::Viewer,
    },
    ZenIntro {
        project: String,
        state: overlay::zen_intro::IntroState,
    },
    /// Close All Other Projects' one confirmation, for `closing` (the
    /// projects' ids, in order).
    CloseOthers {
        closing: Vec<String>,
        dialog: overlay::close_others::Dialog,
    },
    AddProject {
        form: Box<overlay::add_project::Form>,
    },
    /// About Shelbi (the palette's "About Shelbi", Settings ▸ General).
    About(overlay::about::About),
    /// Contact Us (boxed: its draft is the largest of the overlays').
    Feedback(Box<overlay::feedback::FeedbackDialog>),
    /// New task (the board's `n` and New issue chip, the palette's New
    /// Issue).
    NewTask(Box<overlay::new_task::NewTaskDialog>),
    /// Switch orchestrator provider (the palette's command), over the
    /// Orchestrator view.
    OrchestratorSwitch(Box<overlay::orchestrator_switch::SwitchDialog>),
    /// The launch screen (the palette's "Show Launch Screen"), over the
    /// whole window.
    Launch(Box<crate::launch::LaunchScreen>),
    /// Connect to Remote Session (the palette's, or the launch screen's
    /// Connect to remote).
    ConnectRemote(Box<crate::launch::ConnectDialog>),
    /// The full task-description popover, opened from the review panel's `More`
    /// link. Reuses the board's task-detail renderer
    /// ([`crate::kanban::render_task_popover_into`]) so the board and the review
    /// show the same box; it owns its own copy of the task so the review content
    /// session keeps running underneath.
    /// A result issue's review: the result card, where the diff would be
    /// (`Plans/standalone-project-workflows.md` §3).
    ResultReview(Box<overlay::result_review::ResultCard>),
    TaskDescription {
        /// Both the task and the keymaps are large; boxing them keeps the other
        /// `ActiveOverlay` variants from paying this variant's size. The keymaps
        /// render the footer's chord hints (the same ones the board popover
        /// shows); keys are dispatched through the shell's live keymaps instead.
        task: Box<IssueFile>,
        scroll: u16,
        keymaps: Box<Keymaps>,
        style: DisplayStyle,
    },
}

impl ActiveOverlay {
    /// Open the command palette over `entries`, with `projects` listed in the
    /// Projects column (empty hides the column), searching the issues and
    /// Changelog entries `search` holds too.
    pub fn palette(
        entries: Vec<Entry>,
        projects: Vec<ProjectEntry>,
        search: overlay::palette::PaletteSearch,
    ) -> Self {
        ActiveOverlay::Palette(overlay::palette::Palette::new(entries, projects).with_search(search))
    }

    /// Open the "Load for review" dialog for `task_id` over the given (free)
    /// slots. Enter on a queued review / the palette's load-review action opens
    /// this (`rt-tui-review-load-queued`); the review interface's reject path
    /// opens the sibling [`reject_reason`](Self::reject_reason).
    pub fn review_confirm(
        task_id: impl Into<String>,
        title: impl Into<String>,
        slots: Vec<overlay::review_confirm::Slot>,
    ) -> Self {
        ActiveOverlay::ReviewConfirm {
            task_id: task_id.into(),
            dialog: overlay::review_confirm::Dialog::new(title, slots),
        }
    }

    /// Open a pending (or failed) bump's dialog for `task_id`
    /// (`shelbi_app::review::bump_dialog`): Stop waiting / Keep waiting, or
    /// Pick again / Dismiss.
    pub fn review_bump(task_id: impl Into<String>, dialog: shelbi_app::overlay::review_confirm::Dialog) -> Self {
        ActiveOverlay::ReviewConfirm {
            task_id: task_id.into(),
            dialog: overlay::review_confirm::Dialog::from_shared(dialog),
        }
    }

    /// Open the reject-reason prompt for `task_id`. Opened by the review
    /// interface's reject action (`rt-tui-review`).
    pub fn reject_reason(task_id: impl Into<String>) -> Self {
        ActiveOverlay::RejectReason {
            task_id: task_id.into(),
            prompt: overlay::review_reject::RejectPrompt::new(),
        }
    }

    /// The reject prompt, starting from `reason`: the review's comments.
    pub fn reject_with(task_id: impl Into<String>, reason: &str) -> Self {
        ActiveOverlay::RejectReason {
            task_id: task_id.into(),
            prompt: overlay::review_reject::RejectPrompt::with_reason(reason),
        }
    }

    /// Open the error log for `project`. Snapshots the unread state, then marks
    /// the log read so the sidebar's unread button clears once this closes
    /// (same contract as the tmux popup). Best-effort: a read/mark failure
    /// degrades to an empty view.
    pub fn error_log(project: impl Into<String>) -> Self {
        let project = project.into();
        let rows = shelbi_state::read_errors_with_unread(&project).unwrap_or_default();
        let _ = shelbi_state::mark_errors_read(&project);
        ActiveOverlay::ErrorLog {
            project,
            viewer: overlay::error_log::Viewer::new(rows),
        }
    }

    /// Open the first-run Zen intro for `project`.
    pub fn zen_intro(project: impl Into<String>) -> Self {
        ActiveOverlay::ZenIntro {
            project: project.into(),
            state: overlay::zen_intro::IntroState::default(),
        }
    }

    /// Open the Add-project form, prefilling the repo path from `cwd`.
    /// Close All Other Projects' confirmation: `closing` as `(id, label)`,
    /// `keep` the label of the project that stays.
    pub fn close_others(keep: &str, closing: Vec<(String, String)>) -> Self {
        let labels: Vec<String> = closing.iter().map(|(_, label)| label.clone()).collect();
        ActiveOverlay::CloseOthers {
            closing: closing.into_iter().map(|(id, _)| id).collect(),
            dialog: overlay::close_others::Dialog::new(shelbi_app::close_others::confirmation(keep, &labels)),
        }
    }

    pub fn add_project(cwd: &Path) -> Self {
        ActiveOverlay::AddProject {
            form: Box::new(overlay::add_project::Form::new(cwd)),
        }
    }

    /// Open About Shelbi, drawing `desktop.app_icon`'s icon. `truecolor`
    /// draws it in 24-bit color, else in the xterm-256 palette.
    pub fn about(truecolor: bool) -> Self {
        ActiveOverlay::About(overlay::about::About::new(truecolor).with_icon(overlay::about::configured_icon()))
    }

    /// Open Contact Us from the name and email `remembered`; `emoji`: the
    /// terminal draws the megaphone.
    pub fn feedback(remembered: shelbi_app::feedback::Remembered, emoji: bool) -> Self {
        ActiveOverlay::Feedback(Box::new(overlay::feedback::FeedbackDialog::new(remembered, emoji)))
    }

    /// Open New task for `project` over its loaded `workflows`, on
    /// `default_workflow`.
    pub fn new_task(
        project: &str,
        workflows: &[shelbi_core::Workflow],
        default_workflow: &str,
        rules: Option<shelbi_core::matching::NewIssueOptions>,
    ) -> Self {
        ActiveOverlay::NewTask(Box::new(overlay::new_task::NewTaskDialog::with_rules(
            project,
            workflows,
            default_workflow,
            rules,
        )))
    }

    /// Open Switch orchestrator provider for `project`'s orchestrator.
    pub fn orchestrator_switch(project: &str) -> Self {
        ActiveOverlay::OrchestratorSwitch(Box::new(overlay::orchestrator_switch::SwitchDialog::new(project)))
    }

    /// Open Switch provider for `target`'s session in `project` (its
    /// provider chip).
    pub fn session_switch(project: &str, target: shelbi_app::orchestrator_switch::Target) -> Self {
        ActiveOverlay::OrchestratorSwitch(Box::new(overlay::orchestrator_switch::SwitchDialog::for_target(project, target)))
    }

    /// Open Connect to Remote Session, connecting through `remote` and
    /// remembering what connects in `recents`.
    pub fn connect_remote(
        remote: std::sync::Arc<dyn shelbi_app::launch::RemoteConnector>,
        recents: shelbi_app::launch::RecentRemotes,
        emoji: bool,
    ) -> Self {
        ActiveOverlay::ConnectRemote(Box::new(crate::launch::ConnectDialog::new(remote, recents, emoji)))
    }

    /// Bracketed paste into the overlay's text field, if one is being typed
    /// in: Contact Us's and Connect to Remote Session's host.
    pub fn paste(&mut self, text: &str) -> bool {
        match self {
            ActiveOverlay::Feedback(dialog) => dialog.paste(text),
            ActiveOverlay::NewTask(dialog) => dialog.paste(text),
            ActiveOverlay::OrchestratorSwitch(dialog) => dialog.paste(text),
            ActiveOverlay::ConnectRemote(dialog) => dialog.paste(text),
            _ => false,
        }
    }

    /// Open the task-description popover for `task` (the review panel's `More`).
    /// `keymaps` / `style` render the footer's chord hints the same way the
    /// board popover does.
    pub fn task_description(task: IssueFile, keymaps: Keymaps, style: DisplayStyle) -> Self {
        ActiveOverlay::TaskDescription {
            task: Box::new(task),
            scroll: 0,
            keymaps: Box::new(keymaps),
            style,
        }
    }

    /// Open the result card for `review`.
    pub fn result_review(review: shelbi_app::review::result::ResultReview) -> Self {
        ActiveOverlay::ResultReview(Box::new(overlay::result_review::ResultCard::new(review)))
    }

    /// The result card, when it is the overlay up.
    pub fn result_card_mut(&mut self) -> Option<&mut overlay::result_review::ResultCard> {
        match self {
            ActiveOverlay::ResultReview(card) => Some(card),
            _ => None,
        }
    }

    /// Replace the palette's entry list on a background refresh (no-op for the
    /// other overlays).
    pub fn refresh_palette(&mut self, entries: Vec<Entry>) {
        if let ActiveOverlay::Palette(p) = self {
            p.set_entries(entries);
        }
    }

    /// Feed one key press. `keymaps` resolves the palette-mode bindings; the
    /// other overlays ignore it.
    pub fn handle_key(&mut self, ev: KeyEvent, keymaps: &Keymaps) -> OverlayEvent {
        match self {
            ActiveOverlay::Palette(p) => {
                let action = crate::keymap::chord_from_event(ev)
                    .and_then(|c| keymaps.palette.dispatch(c));
                palette_event(p.handle_key(ev, action))
            }
            ActiveOverlay::ReviewConfirm { task_id, dialog } => {
                match dialog.handle_key(ev.code) {
                    overlay::review_confirm::Step::Continue => OverlayEvent::Stay,
                    overlay::review_confirm::Step::Done(outcome) => confirm_event(task_id, outcome),
                }
            }
            ActiveOverlay::RejectReason { task_id, prompt } => match prompt.handle_key(ev) {
                overlay::review_reject::Step::Continue => OverlayEvent::Stay,
                overlay::review_reject::Step::Submit => OverlayEvent::Rejected {
                    task_id: task_id.clone(),
                    reason: prompt.reason(),
                },
                overlay::review_reject::Step::Cancel => OverlayEvent::ReviewCancelled,
            },
            ActiveOverlay::ErrorLog { project, viewer } => match overlay::error_log::handle_key(viewer, ev) {
                overlay::error_log::ErrorLogOutcome::Continue => OverlayEvent::Stay,
                overlay::error_log::ErrorLogOutcome::Close => OverlayEvent::Close,
                overlay::error_log::ErrorLogOutcome::Clear => {
                    // Clear is a cheap local write; do it here and show the empty
                    // state at once. The shell recomputes the unread count on its
                    // next refresh.
                    let _ = shelbi_state::clear_errors(project);
                    viewer.clear();
                    OverlayEvent::Stay
                }
            },
            ActiveOverlay::ZenIntro { project, state } => {
                match overlay::zen_intro::step_intro(state, ev) {
                    overlay::zen_intro::IntroOutcome::Continue => OverlayEvent::Stay,
                    overlay::zen_intro::IntroOutcome::Cancelled => OverlayEvent::ZenResult {
                        project: project.clone(),
                        confirmed: false,
                        dont_show_again: state.dont_show_again,
                    },
                    overlay::zen_intro::IntroOutcome::Confirmed => OverlayEvent::ZenResult {
                        project: project.clone(),
                        confirmed: true,
                        dont_show_again: state.dont_show_again,
                    },
                }
            }
            ActiveOverlay::CloseOthers { closing, dialog } => close_others_event(closing, dialog.handle_key(ev)),
            ActiveOverlay::AddProject { form } => {
                let step = form.handle_key(ev);
                add_project_event(form, step)
            }
            ActiveOverlay::About(about) => about_event(about.handle_key(ev)),
            ActiveOverlay::Feedback(dialog) => feedback_event(dialog.handle_key(ev)),
            ActiveOverlay::NewTask(dialog) => new_task_event(dialog.handle_key(ev)),
            ActiveOverlay::OrchestratorSwitch(dialog) => switch_event(dialog.handle_key(ev)),
            ActiveOverlay::Launch(screen) => OverlayEvent::Launch(screen.handle_key(ev)),
            ActiveOverlay::ConnectRemote(dialog) => connect_event(dialog.handle_key(ev)),
            ActiveOverlay::ResultReview(card) => {
                let effect = card.handle_key(ev);
                result_event(card.review().task_id(), effect)
            }
            ActiveOverlay::TaskDescription { scroll, task, .. } => {
                // The popover is read-only here: Esc/q close it, j/k and the page
                // chords scroll the body. The board's move / open-workspace
                // chords (H/L/o, shown in the shared footer) have no target in a
                // review, so they're inert. Its pull request still opens.
                let action = crate::keymap::chord_from_event(ev)
                    .and_then(|c| keymaps.popover.dispatch(c));
                match action {
                    Some(PopoverAction::Close) => OverlayEvent::Close,
                    Some(PopoverAction::ScrollDown) => {
                        *scroll = scroll.saturating_add(1);
                        OverlayEvent::Stay
                    }
                    Some(PopoverAction::ScrollUp) => {
                        *scroll = scroll.saturating_sub(1);
                        OverlayEvent::Stay
                    }
                    Some(PopoverAction::PageDown) => {
                        *scroll = scroll.saturating_add(10);
                        OverlayEvent::Stay
                    }
                    Some(PopoverAction::PageUp) => {
                        *scroll = scroll.saturating_sub(10);
                        OverlayEvent::Stay
                    }
                    Some(PopoverAction::ScrollHome) => {
                        *scroll = 0;
                        OverlayEvent::Stay
                    }
                    Some(PopoverAction::OpenPr) => {
                        match shelbi_app::board::task_pr(&task.task).and_then(|pr| pr.url) {
                            Some(url) => OverlayEvent::OpenUrl(url),
                            None => OverlayEvent::Stay,
                        }
                    }
                    _ => OverlayEvent::Stay,
                }
            }
        }
    }

    /// Feed a mouse event. Only the clickable overlays (the palette, the
    /// review dialogs and the error log's wheel) care; everything else is ignored so a stray click
    /// doesn't leak to the agent underneath.
    pub fn handle_mouse(&mut self, m: MouseEvent, area: Rect) -> OverlayEvent {
        let rect = self.rect(area);
        match self {
            // Clicks run results (or close it from outside the panel), the
            // pointer hovers them, the wheel scrolls them.
            ActiveOverlay::Palette(p) => palette_event(p.handle_mouse(rect, m)),
            ActiveOverlay::ReviewConfirm { task_id, dialog } => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    match dialog.handle_click(rect, m.column, m.row) {
                        overlay::review_confirm::Step::Continue => OverlayEvent::Stay,
                        overlay::review_confirm::Step::Done(outcome) => {
                            confirm_event(task_id, outcome)
                        }
                    }
                } else {
                    OverlayEvent::Stay
                }
            }
            ActiveOverlay::RejectReason { task_id, prompt } => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    match prompt.handle_click(rect, m.column, m.row) {
                        overlay::review_reject::Step::Continue => OverlayEvent::Stay,
                        overlay::review_reject::Step::Submit => OverlayEvent::Rejected {
                            task_id: task_id.clone(),
                            reason: prompt.reason(),
                        },
                        overlay::review_reject::Step::Cancel => OverlayEvent::ReviewCancelled,
                    }
                } else {
                    OverlayEvent::Stay
                }
            }
            ActiveOverlay::CloseOthers { closing, dialog } => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    close_others_event(closing, dialog.handle_click(rect, m.column, m.row))
                } else {
                    OverlayEvent::Stay
                }
            }
            ActiveOverlay::ErrorLog { viewer, .. } => {
                match m.kind {
                    MouseEventKind::ScrollUp => viewer.scroll_up(1),
                    MouseEventKind::ScrollDown => viewer.scroll_down(1),
                    _ => {}
                }
                OverlayEvent::Stay
            }
            // Takes the full window: the panel centers itself in it.
            ActiveOverlay::About(about) => about_event(about.handle_mouse(m, area)),
            ActiveOverlay::Feedback(dialog) => {
                if m.kind == MouseEventKind::Down(MouseButton::Left) {
                    feedback_event(dialog.handle_click(m.column, m.row))
                } else {
                    OverlayEvent::Stay
                }
            }
            ActiveOverlay::NewTask(dialog) => match m.kind {
                MouseEventKind::Down(MouseButton::Left) => new_task_event(dialog.handle_click(m.column, m.row)),
                MouseEventKind::Moved => {
                    dialog.handle_hover(m.column, m.row);
                    OverlayEvent::Stay
                }
                _ => OverlayEvent::Stay,
            },
            ActiveOverlay::TaskDescription { scroll, .. } => {
                match m.kind {
                    MouseEventKind::ScrollUp => *scroll = scroll.saturating_sub(1),
                    MouseEventKind::ScrollDown => *scroll = scroll.saturating_add(1),
                    _ => {}
                }
                OverlayEvent::Stay
            }
            // Clicks press its buttons, open its pickers and choose their
            // rows.
            ActiveOverlay::OrchestratorSwitch(dialog) => switch_event(dialog.handle_mouse(m)),
            // Clicks press its buttons, open its pickers and choose their
            // rows, and pick a location.
            ActiveOverlay::AddProject { form } => {
                let step = form.handle_mouse(m);
                add_project_event(form, step)
            }
            // Both track the pointer themselves (their rows light under it).
            ActiveOverlay::Launch(screen) => OverlayEvent::Launch(screen.handle_mouse(m)),
            ActiveOverlay::ConnectRemote(dialog) => connect_event(dialog.handle_mouse(m)),
            ActiveOverlay::ResultReview(card) => {
                let effect = card.handle_mouse(m);
                result_event(card.review().task_id(), effect)
            }
            _ => OverlayEvent::Stay,
        }
    }

    /// The rect this overlay occupies within `area` — the full shell window
    /// (sidebar + main area), so a popover is centered across the whole window
    /// rather than off to the right in the main area. Most are centered with
    /// sizes mirroring the tmux popups' dimensions; the palette is the exception
    /// — it is top-aligned and sized to its content (still centered on the full
    /// width).
    fn rect(&self, area: Rect) -> Rect {
        match self {
            // Top-aligned and sized to its content: the palette owns its own
            // geometry so the panel grows and shrinks as the query filters.
            ActiveOverlay::Palette(p) => p.overlay_rect(area),
            ActiveOverlay::ErrorLog { .. } => centered_pct(area, 80, 60, 40, 8),
            ActiveOverlay::RejectReason { .. } => centered_rect(area, 70, 18),
            ActiveOverlay::ReviewConfirm { dialog, .. } => {
                // Height follows the slot count, like the tmux launcher.
                let h = (dialog_rows(dialog) + 6).max(9) as u16;
                centered_rect(area, 60, h)
            }
            ActiveOverlay::ZenIntro { .. } => centered_rect(area, 64, 16),
            ActiveOverlay::CloseOthers { .. } => centered_rect(area, 64, 9),
            // The form fills a generous share of the main area so long repo
            // paths and validation messages never truncate (the tmux dialog
            // filled the whole palette window for the same reason).
            ActiveOverlay::AddProject { .. } => centered_pct(area, 70, 60, 60, 26),
            // Sized to its content, and to the window when that's smaller.
            ActiveOverlay::About(about) => about.rect(area),
            // Centered and as tall as its content (the desktop's dialog).
            ActiveOverlay::Feedback(dialog) => dialog.rect(area),
            ActiveOverlay::NewTask(dialog) => dialog.rect(area),
            ActiveOverlay::OrchestratorSwitch(dialog) => dialog.rect(area),
            ActiveOverlay::ConnectRemote(dialog) => dialog.rect(area),
            // The whole window, as the launch screen is the whole terminal.
            ActiveOverlay::Launch(_) => area,
            // The same 80%×80% centered box the board's task popover uses, so
            // the review and the board show the task at the identical size.
            ActiveOverlay::TaskDescription { .. } => crate::kanban::popover_rect(area),
            // The board's popover size: the card reads like the task's.
            ActiveOverlay::ResultReview(_) => crate::kanban::popover_rect(area),
        }
    }

    /// Where the last draw put controls that aren't buttons but may share a
    /// button's fill (the feedback dialog's fields and kind in light): the
    /// pointer lifts none of them.
    pub fn not_buttons(&self) -> Vec<Rect> {
        match self {
            ActiveOverlay::Feedback(dialog) => dialog.not_buttons(),
            ActiveOverlay::NewTask(dialog) => dialog.not_buttons(),
            _ => Vec::new(),
        }
    }

    /// Draw the overlay over `area`. Takes `&mut self` because the error-log
    /// viewer clamps its scroll offset against the rendered line count at draw
    /// time.
    pub fn render(&mut self, f: &mut Frame, area: Rect) {
        let rect = self.rect(area);
        // Reset every cell in the overlay's rect to the default background
        // before the overlay paints. In the tmux runtime each overlay was its
        // own popup process with a fresh screen, so none of them clears first;
        // drawn in-process over a live view, any cell the overlay doesn't paint
        // (list-row padding, gaps between widgets) would otherwise show text
        // from the view underneath — and `List`'s full-width selection bar only
        // patches the *style* of those cells, so the underlying characters bled
        // into the palette's highlighted row. `Clear` empties the symbols and
        // resets the style (also undoing the shell's dim), giving each overlay
        // the clean, opaque backdrop it assumes.
        f.render_widget(Clear, rect);
        match self {
            ActiveOverlay::Palette(p) => p.render(f, rect),
            ActiveOverlay::ReviewConfirm { dialog, .. } => dialog.render(f, rect),
            ActiveOverlay::RejectReason { prompt, .. } => prompt.render(f, rect),
            ActiveOverlay::ErrorLog { viewer, .. } => overlay::error_log::render(f, rect, viewer),
            ActiveOverlay::ZenIntro { state, .. } => {
                overlay::zen_intro::render_intro(f, rect, state)
            }
            ActiveOverlay::CloseOthers { dialog, .. } => dialog.render(f, rect),
            ActiveOverlay::AddProject { form } => form.render(f, rect),
            ActiveOverlay::About(about) => about.render(f.buffer_mut(), area),
            ActiveOverlay::Feedback(dialog) => dialog.render(f, rect),
            ActiveOverlay::NewTask(dialog) => dialog.render(f, rect),
            ActiveOverlay::OrchestratorSwitch(dialog) => dialog.render(f, rect),
            ActiveOverlay::Launch(screen) => screen.render(f.buffer_mut(), rect),
            ActiveOverlay::ConnectRemote(dialog) => dialog.render(f, rect),
            ActiveOverlay::ResultReview(card) => card.render(f, rect),
            ActiveOverlay::TaskDescription {
                task,
                scroll,
                keymaps,
                style,
            } => {
                // One-entry column map (the task's own column) — enough for the
                // header's column label/colour; a review task's deps rarely show
                // and resolve to `[missing]` either way, exactly as the board
                // renders a dep it hasn't loaded.
                let columns: HashMap<String, Column> =
                    HashMap::from([(task.task.id.clone(), task.task.column.clone())]);
                crate::kanban::render_task_popover_into(
                    f,
                    rect,
                    Some(task.as_ref()),
                    None,
                    None,
                    None,
                    None,
                    &columns,
                    scroll,
                    keymaps.as_ref(),
                    *style,
                    None,
                );
            }
        }
    }
}

/// How many body rows the review-confirm dialog needs (picker: one per slot;
/// a pending bump: its wrapped sentence; confirm/informational: a fixed two).
fn dialog_rows(dialog: &overlay::review_confirm::Dialog) -> usize {
    if dialog.is_picker() {
        dialog.slot_count().max(2) + 1
    } else if let Some(message) = dialog.pending_message() {
        // The 60-column box less its border and padding.
        message.chars().count().div_ceil(52) + 1
    } else {
        2
    }
}

/// What a key or click on the add-project form means to the shell.
fn close_others_event(closing: &[String], step: overlay::close_others::Step) -> OverlayEvent {
    match step {
        overlay::close_others::Step::Continue => OverlayEvent::Stay,
        overlay::close_others::Step::Confirm => OverlayEvent::CloseOthersConfirmed(closing.to_vec()),
        overlay::close_others::Step::Cancel => OverlayEvent::Close,
    }
}

fn add_project_event(form: &overlay::add_project::Form, step: overlay::add_project::Step) -> OverlayEvent {
    use overlay::add_project::Step;
    match step {
        // Page 1's validation and the pickers' menus are the form's own.
        Step::Continue | Step::Validate | Step::Preflight(_) | Step::Menu(_) => OverlayEvent::Stay,
        Step::Cancel => OverlayEvent::AddProjectCancel,
        Step::Submit => match form.plan() {
            Some(plan) => OverlayEvent::AddProjectSubmit(Box::new(plan)),
            None => OverlayEvent::Stay,
        },
    }
}

fn about_event(step: overlay::about::Step) -> OverlayEvent {
    match step {
        overlay::about::Step::Stay => OverlayEvent::Stay,
        overlay::about::Step::Close => OverlayEvent::Close,
        overlay::about::Step::Open(url) => OverlayEvent::OpenUrl(url.to_string()),
        overlay::about::Step::Acknowledgements => OverlayEvent::OpenAcknowledgements,
    }
}

/// Connect to Remote Session's step as the shell's event.
pub(super) fn connect_event(step: crate::launch::ConnectStep) -> OverlayEvent {
    match step {
        crate::launch::ConnectStep::Stay => OverlayEvent::Stay,
        crate::launch::ConnectStep::Close => OverlayEvent::Close,
        crate::launch::ConnectStep::Connected(session) => OverlayEvent::RemoteConnected(session),
    }
}

fn new_task_event(step: overlay::new_task::Step) -> OverlayEvent {
    match step {
        overlay::new_task::Step::Stay => OverlayEvent::Stay,
        overlay::new_task::Step::Create(request) => OverlayEvent::NewTaskCreate(request),
        overlay::new_task::Step::Close => OverlayEvent::Close,
    }
}

fn switch_event(step: overlay::orchestrator_switch::Step) -> OverlayEvent {
    match step {
        overlay::orchestrator_switch::Step::Stay => OverlayEvent::Stay,
        overlay::orchestrator_switch::Step::Close => OverlayEvent::Close,
        overlay::orchestrator_switch::Step::Switched(line) => OverlayEvent::OrchestratorSwitched(line),
    }
}

fn feedback_event(step: overlay::feedback::Step) -> OverlayEvent {
    match step {
        overlay::feedback::Step::Stay => OverlayEvent::Stay,
        overlay::feedback::Step::Send(submission) => OverlayEvent::FeedbackSend(submission),
        overlay::feedback::Step::Close => OverlayEvent::Close,
    }
}


/// What a palette step asks of the shell.
/// The event a result card's `effect` asks the shell for.
fn result_event(task_id: &str, effect: shelbi_app::review::result::ResultEffect) -> OverlayEvent {
    use shelbi_app::review::result::{LinkTarget, ResultEffect};
    let task_id = task_id.to_string();
    match effect {
        ResultEffect::None => OverlayEvent::Stay,
        ResultEffect::Back => OverlayEvent::Close,
        ResultEffect::Accept => OverlayEvent::ResultAccept { task_id },
        ResultEffect::SendBack => OverlayEvent::ResultSendBack { task_id },
        ResultEffect::OpenWorkspace(name) => OverlayEvent::ResultOpenWorkspace(name),
        ResultEffect::OpenFolder(path) => OverlayEvent::ResultOpenFolder(path),
        ResultEffect::OpenLink(LinkTarget::Url(url)) => OverlayEvent::OpenUrl(url),
        ResultEffect::OpenLink(LinkTarget::Doc(path)) => OverlayEvent::OpenDocPath(path),
        ResultEffect::OpenLink(LinkTarget::Text(text)) => OverlayEvent::CopyText(text),
        ResultEffect::ShowDescription => OverlayEvent::ResultShowDescription,
    }
}

fn palette_event(step: overlay::palette::PaletteStep) -> OverlayEvent {
    use overlay::palette::{MenuAction, PaletteStep};
    match step {
        PaletteStep::Continue => OverlayEvent::Stay,
        PaletteStep::Close => OverlayEvent::Close,
        PaletteStep::FocusSidebar => OverlayEvent::FocusSidebar,
        PaletteStep::Activate(e) => OverlayEvent::RunEntry(e),
        // The load menu a split opened: the pane host loads the pick.
        PaletteStep::Pick(MenuAction::LoadPane(kind)) => OverlayEvent::LoadPane(kind),
        // The TUI's load menu has no Simulator › and Simulators… has no Open
        // in Pane here: the TUI doesn't draw simulators.
        PaletteStep::Pick(MenuAction::OpenSimulator(_) | MenuAction::SimTextSize { .. }) => OverlayEvent::Close,
        PaletteStep::Pick(MenuAction::StopSimulator(id)) => OverlayEvent::StopSimulator(id),
    }
}
fn confirm_event(task_id: &str, outcome: overlay::review_confirm::Outcome) -> OverlayEvent {
    match outcome {
        overlay::review_confirm::Outcome::Load(slot) => OverlayEvent::ReviewConfirmed {
            task_id: task_id.to_string(),
            slot,
        },
        overlay::review_confirm::Outcome::Cancel => OverlayEvent::ReviewCancelled,
        overlay::review_confirm::Outcome::StopWaiting => OverlayEvent::ReviewStopWaiting {
            task_id: task_id.to_string(),
        },
        overlay::review_confirm::Outcome::PickAgain => OverlayEvent::ReviewPickAgain {
            task_id: task_id.to_string(),
        },
    }
}

/// Build the palette's Projects column from the registered projects on disk
/// ([`shelbi_app::command_model::build_projects_column`]): the current project
/// leads; a loaded project gets a green `●`, breathing while one of its
/// workspaces is working, and a project that isn't loaded the gray ring.
pub fn build_projects_column(current: &str) -> Vec<ProjectEntry> {
    shelbi_app::command_model::build_projects_column(current)
}

/// Whether the first-run Zen intro should show before toggling Zen on for
/// `project` ([`shelbi_app::zen::should_show_intro`]).
pub fn should_show_zen_intro(project: &str) -> bool {
    shelbi_app::zen::should_show_intro(project)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::palette;
    use crossterm::event::{KeyCode, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::style::{Modifier, Style};
    use ratatui::Terminal;
    use shelbi_app::nav::View;
    use shelbi_app::view::{
        NavItem, ReviewRow, ReviewState, SidebarModel, WorkspaceBadge, WorkspaceRow,
    };

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    /// One of every [`ActiveOverlay`] variant, so the backdrop-clearing check
    /// covers them all. The palette carries a selectable entry so its
    /// highlighted row is exercised too.
    fn every_overlay() -> Vec<ActiveOverlay> {
        use shelbi_palette::{Entry, EntryKind};
        let entry = Entry {
            id: "view:tasks".into(),
            label: "Issues".into(),
            kind: EntryKind::Action,
            subtitle: None,
            shortcut: None,
            decoration: None,
            hidden_until_query: false,
        };
        vec![
            ActiveOverlay::palette(vec![entry], Vec::new(), Default::default()),
            ActiveOverlay::review_confirm(
                "T-1",
                "Fix the thing",
                vec![overlay::review_confirm::Slot::free("review-1")],
            ),
            ActiveOverlay::review_bump(
                "T-1",
                shelbi_app::overlay::review_confirm::Dialog::waiting("Fix the thing", "Waiting for review…"),
            ),
            ActiveOverlay::reject_reason("T-1"),
            ActiveOverlay::ErrorLog {
                project: "alpha".into(),
                viewer: overlay::error_log::Viewer::new(Vec::new()),
            },
            ActiveOverlay::ZenIntro {
                project: "alpha".into(),
                state: overlay::zen_intro::IntroState::default(),
            },
            ActiveOverlay::close_others("Alpha", vec![("beta".into(), "Beta".into())]),
            ActiveOverlay::add_project(Path::new("/tmp/alpha")),
            ActiveOverlay::about(true),
            ActiveOverlay::feedback(shelbi_app::feedback::Remembered::default(), true),
            ActiveOverlay::new_task("alpha", &[shelbi_core::task_workflow()], "task", None),
            ActiveOverlay::OrchestratorSwitch(Box::new(overlay::orchestrator_switch::SwitchDialog::unread("alpha"))),
            ActiveOverlay::task_description(
                sample_task(),
                keymaps(),
                shelbi_state::keymap::DisplayStyle::Linux,
            ),
            ActiveOverlay::connect_remote(
                std::sync::Arc::new(shelbi_app::launch::FakeRemote::new()),
                shelbi_app::launch::RecentRemotes::at("/tmp/shelbi-overlay-tests-recent.json"),
                false,
            ),
            ActiveOverlay::result_review(shelbi_app::review::result::ResultReview::new(
                shelbi_app::review::result::ResultInfo {
                    task_id: "t-1".into(),
                    title: "Deploy".into(),
                    ..Default::default()
                },
            )),
        ]
    }

    /// The launch screen: the whole window rather than a dialog, so it isn't
    /// one of [`every_overlay`]'s.
    fn launch_overlay() -> ActiveOverlay {
        let model = shelbi_app::launch::LaunchModel::default();
        ActiveOverlay::Launch(Box::new(crate::launch::LaunchScreen::new(
            model,
            std::sync::Arc::new(shelbi_app::launch::FakeDaemon::new()),
            None,
            shelbi_app::launch::RecentRemotes::at("/tmp/shelbi-overlay-tests-recent.json"),
            false,
        )))
    }

    #[test]
    fn the_launch_screen_covers_the_whole_window() {
        let mut ov = launch_overlay();
        assert_eq!(overlay_name(&ov), "launch-screen");
        let area = Rect::new(0, 0, 120, 40);
        assert_eq!(ov.rect(area), area);
        let (buf, rect) = draw_over_sentinel(&mut ov);
        for y in rect.top()..rect.bottom() {
            for x in rect.left()..rect.right() {
                assert_ne!(buf[(x, y)].symbol(), "X", "the view showed through at ({x},{y})");
            }
        }
    }

    /// A minimal review task for the description-popover overlay tests.
    fn sample_task() -> IssueFile {
        let ts = chrono::Utc::now();
        IssueFile {
            task: shelbi_core::Issue {
                id: "t-1".into(),
                title: "Cold-start cache".into(),
                column: shelbi_core::Column::review(),
                priority: 2,
                assigned_to: Some("charlie".into()),
                workflow: None,
                branch: Some("shelbi/cold-start-cache".into()),
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: ts,
                updated_at: ts,
                params: std::collections::BTreeMap::new(),
            },
            body: "## Summary\n\nWarm the application cache during startup.".into(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    /// Draw `ov` the way the shell does: the whole buffer is first filled with a
    /// recognizable sentinel character under the DIM modifier (mimicking the
    /// view and dimmed backdrop beneath an open overlay), then the overlay
    /// renders over it — all in one frame, so the prefill and the overlay share
    /// the one buffer. Returns the painted buffer and the overlay's rect.
    fn draw_over_sentinel(ov: &mut ActiveOverlay) -> (ratatui::buffer::Buffer, Rect) {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        let mut rect = Rect::default();
        term.draw(|f| {
            let area = f.area();
            {
                let buf = f.buffer_mut();
                for y in area.top()..area.bottom() {
                    for x in area.left()..area.right() {
                        if let Some(cell) = buf.cell_mut((x, y)) {
                            cell.set_char('X');
                            cell.set_style(Style::default().add_modifier(Modifier::DIM));
                        }
                    }
                }
            }
            rect = ov.rect(area);
            ov.render(f, area);
        })
        .unwrap();
        (term.backend().buffer().clone(), rect)
    }

    /// Every overlay centers on the full frame area it is handed (sidebar +
    /// main), not on just the main area — so a popover sits in the middle of the
    /// whole window. Horizontal centering holds for all of them; the centered
    /// (non-top-aligned) ones are vertically centered too, while the palette
    /// stays top-aligned.
    #[test]
    fn overlay_rects_center_on_the_full_frame_area() {
        // A wide frame where a main-area-only center would land well to the
        // right of the window center, so centering on the full area is the only
        // way this passes.
        let area = Rect::new(0, 0, 120, 40);
        let hcenter = area.x as i32 + area.width as i32 / 2;
        let vcenter = area.y as i32 + area.height as i32 / 2;
        for ov in every_overlay() {
            let is_palette = matches!(ov, ActiveOverlay::Palette(_));
            let r = ov.rect(area);
            let r_hcenter = r.x as i32 + r.width as i32 / 2;
            assert!(
                (r_hcenter - hcenter).abs() <= 1,
                "overlay not horizontally centered on the full area: rect={r:?}, area={area:?}"
            );
            if !is_palette {
                let r_vcenter = r.y as i32 + r.height as i32 / 2;
                assert!(
                    (r_vcenter - vcenter).abs() <= 1,
                    "overlay not vertically centered on the full area: rect={r:?}, area={area:?}"
                );
            } else {
                // The palette is top-aligned: it starts near the top, not the
                // vertical middle.
                assert!(
                    r.y < vcenter as u16,
                    "the palette should stay top-aligned: rect={r:?}"
                );
            }
        }
    }

    #[test]
    fn every_overlay_clears_the_view_underneath_its_rect() {
        for mut ov in every_overlay() {
            let (buf, rect) = draw_over_sentinel(&mut ov);
            for y in rect.top()..rect.bottom() {
                for x in rect.left()..rect.right() {
                    let cell = &buf[(x, y)];
                    assert_ne!(
                        cell.symbol(),
                        "X",
                        "underlying sentinel leaked through the overlay at ({x},{y})"
                    );
                    // The `Clear` must also drop the backdrop's DIM so the modal
                    // reads at full brightness within its rect.
                    assert!(
                        !cell.modifier.contains(Modifier::DIM),
                        "backdrop DIM leaked through the overlay at ({x},{y})"
                    );
                }
            }
        }
    }

    /// Every overlay's name, by an exhaustive match: a new variant fails to
    /// compile here until it's named, and [`every_overlay`] must then carry
    /// it for the border check below to pass.
    fn overlay_name(ov: &ActiveOverlay) -> &'static str {
        match ov {
            ActiveOverlay::Palette(_) => "palette",
            ActiveOverlay::ReviewConfirm { .. } => "review-confirm",
            ActiveOverlay::RejectReason { .. } => "reject-reason",
            ActiveOverlay::ErrorLog { .. } => "error-log",
            ActiveOverlay::ZenIntro { .. } => "zen-intro",
            ActiveOverlay::CloseOthers { .. } => "close-others",
            ActiveOverlay::AddProject { .. } => "add-project",
            ActiveOverlay::About(_) => "about",
            ActiveOverlay::Feedback(_) => "feedback",
            ActiveOverlay::NewTask(_) => "new-task",
            ActiveOverlay::OrchestratorSwitch(_) => "orchestrator-switch",
            ActiveOverlay::TaskDescription { .. } => "task-description",
            ActiveOverlay::ConnectRemote(_) => "connect-remote",
            ActiveOverlay::Launch(_) => "launch-screen",
            ActiveOverlay::ResultReview(_) => "result-review",
        }
    }

    /// Every modal wears the dialogs' one border (`overlay::dialog_frame`):
    /// the muted single line, at the window sizes the dialogs are fitted to.
    #[test]
    fn every_overlay_draws_the_shared_dialog_border() {
        let names: std::collections::BTreeSet<_> = every_overlay().iter().map(overlay_name).collect();
        // Every variant but the launch screen ([`launch_overlay`]).
        assert_eq!(names.len(), 14, "every variant is in every_overlay(): {names:?}");
        for (w, h) in [(100, 30), (60, 20), (120, 40)] {
            for mut ov in every_overlay() {
                let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
                let mut rect = Rect::default();
                term.draw(|f| {
                    rect = ov.rect(f.area());
                    ov.render(f, f.area());
                })
                .unwrap();
                let name = overlay_name(&ov);
                crate::overlay::assert_dialog_border(term.backend().buffer(), rect)
                    .unwrap_or_else(|e| panic!("{name} at {w}x{h}: {e}"));
            }
        }
    }

    #[test]
    fn palette_selected_row_highlight_holds_only_palette_text() {
        use shelbi_palette::{Entry, EntryKind};
        let entry = Entry {
            id: "action:quit".into(),
            label: "Quit Shelbi".into(),
            kind: EntryKind::Action,
            subtitle: None,
            shortcut: None,
            decoration: None,
            hidden_until_query: false,
        };
        let mut ov = ActiveOverlay::palette(vec![entry], Vec::new(), Default::default());
        let (buf, rect) = draw_over_sentinel(&mut ov);

        // Find the selected row: the one, inside the palette rect, whose cells
        // carry the selection bg.
        let mut found_row = false;
        for y in rect.top()..rect.bottom() {
            let selected_cells: Vec<u16> = (rect.left()..rect.right())
                .filter(|&x| buf[(x, y)].bg == palette().selection)
                .collect();
            if selected_cells.is_empty() {
                continue;
            }
            found_row = true;
            // The highlight bar spans the commands column edge to edge: with no
            // Projects column the commands column is the whole content area,
            // which is inset one cell for the border plus one column of padding
            // on each side (so content starts at rect.left()+2 and ends at
            // rect.right()-3). The report showed underlying error text bleeding
            // into the right of the selected row, so the bar must run the full
            // content width. Any interior cell without the bar is a wide-glyph
            // continuation cell (empty symbol), never a visible gap.
            let first = *selected_cells.first().unwrap();
            let last = *selected_cells.last().unwrap();
            assert_eq!(
                first,
                rect.left() + 2,
                "the selection bar must start at the content's left edge"
            );
            assert_eq!(
                last,
                rect.right() - 3,
                "the selection bar must reach the content's right edge, got {selected_cells:?}"
            );
            for x in first..=last {
                if buf[(x, y)].bg != palette().selection {
                    assert_eq!(
                        buf[(x, y)].symbol().trim(),
                        "",
                        "a visible gap in the selection bar at ({x},{y})"
                    );
                }
            }
            // No sentinel character survives anywhere in the highlighted row's
            // span inside the rect — only the palette's own text.
            for x in rect.left()..rect.right() {
                assert_ne!(
                    buf[(x, y)].symbol(),
                    "X",
                    "underlying text leaked into the palette's selected row at ({x},{y})"
                );
            }
            let row: String = (rect.left()..rect.right())
                .map(|x| buf[(x, y)].symbol().to_string())
                .collect();
            assert!(row.contains("Quit Shelbi"), "selected row text: {row:?}");
        }
        assert!(found_row, "the palette should render a selected row");
    }

    fn keymaps() -> Keymaps {
        shelbi_state::keymap::load_keymaps(None).0
    }

    #[test]
    fn review_confirm_returns_the_chosen_slot_as_a_value() {
        // A single-slot confirm: `l` loads onto that slot, and the event carries
        // the slot name back to the (future) review flow — no temp file.
        let mut ov = ActiveOverlay::review_confirm(
            "T-12",
            "Fix the thing",
            vec![overlay::review_confirm::Slot::free("review-1")],
        );
        let ev = ov.handle_key(key(KeyCode::Char('l')), &keymaps());
        assert_eq!(
            ev,
            OverlayEvent::ReviewConfirmed {
                task_id: "T-12".into(),
                slot: "review-1".into()
            }
        );
    }

    #[test]
    fn review_confirm_cancel_returns_a_cancel_value() {
        let mut ov = ActiveOverlay::review_confirm(
            "T-12",
            "Fix",
            vec![overlay::review_confirm::Slot::free("review-1")],
        );
        assert_eq!(
            ov.handle_key(key(KeyCode::Esc), &keymaps()),
            OverlayEvent::ReviewCancelled
        );
    }

    #[test]
    fn reject_reason_returns_the_typed_reason_as_a_value() {
        let mut ov = ActiveOverlay::reject_reason("T-7");
        // Type a reason, then Ctrl-D to submit.
        for c in "null deref".chars() {
            assert_eq!(ov.handle_key(key(KeyCode::Char(c)), &keymaps()), OverlayEvent::Stay);
        }
        let ev = ov.handle_key(
            KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
            &keymaps(),
        );
        assert_eq!(
            ev,
            OverlayEvent::Rejected {
                task_id: "T-7".into(),
                reason: "null deref".into()
            }
        );
    }

    #[test]
    fn reject_reason_cannot_submit_blank_and_cancels_on_esc() {
        let mut ov = ActiveOverlay::reject_reason("T-7");
        // Ctrl-D on an empty reason stays open.
        assert_eq!(
            ov.handle_key(
                KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL),
                &keymaps()
            ),
            OverlayEvent::Stay
        );
        assert_eq!(
            ov.handle_key(key(KeyCode::Esc), &keymaps()),
            OverlayEvent::ReviewCancelled
        );
    }

    #[test]
    fn task_description_popover_shows_the_body_title_and_footer() {
        // Reuses the board's task popover, so it carries the task title, the
        // metadata header, the markdown body, and the scroll/close footer.
        let mut ov = ActiveOverlay::task_description(
            sample_task(),
            keymaps(),
            shelbi_state::keymap::DisplayStyle::Linux,
        );
        let (buf, rect) = draw_over_sentinel(&mut ov);
        let text: String = (rect.top()..rect.bottom())
            .map(|y| {
                (rect.left()..rect.right())
                    .map(|x| buf[(x, y)].symbol().to_string())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Cold-start cache"), "title shown: {text}");
        assert!(text.contains("Warm the application cache"), "body shown: {text}");
        assert!(text.contains("id: t-1"), "metadata header shown: {text}");
        assert!(text.contains("scroll"), "footer hint shown: {text}");
    }

    #[test]
    fn task_description_popover_scrolls_with_jk_and_closes_on_esc() {
        let mut ov = ActiveOverlay::task_description(
            sample_task(),
            keymaps(),
            shelbi_state::keymap::DisplayStyle::Linux,
        );
        // j scrolls down (Stay), k scrolls back.
        assert_eq!(ov.handle_key(key(KeyCode::Char('j')), &keymaps()), OverlayEvent::Stay);
        if let ActiveOverlay::TaskDescription { scroll, .. } = &ov {
            assert_eq!(*scroll, 1, "j scrolled the body down one line");
        } else {
            panic!("expected the task-description overlay");
        }
        assert_eq!(ov.handle_key(key(KeyCode::Char('k')), &keymaps()), OverlayEvent::Stay);
        // Esc closes it (returning to the review panel underneath).
        assert_eq!(ov.handle_key(key(KeyCode::Esc), &keymaps()), OverlayEvent::Close);
    }

    #[test]
    fn palette_tab_focuses_sidebar_and_esc_closes() {
        let mut ov = ActiveOverlay::palette(Vec::new(), Vec::new(), Default::default());
        assert_eq!(
            ov.handle_key(key(KeyCode::Tab), &keymaps()),
            OverlayEvent::FocusSidebar
        );
        assert_eq!(
            ov.handle_key(key(KeyCode::Esc), &keymaps()),
            OverlayEvent::Close
        );
    }

    #[test]
    fn command_model_carries_views_workspaces_and_reviews() {
        let sidebar = SidebarModel {
            project_label: "alpha".into(),
            nav: vec![
                NavItem {
                    label: "Orchestrator".into(),
                    view: View::Session("orch".into()),
                },
                NavItem {
                    label: "Issues".into(),
                    view: View::Issues,
                },
            ],
            workspaces: vec![WorkspaceRow {
                name: "alpha-1".into(),
                machine: "hub".into(),
                is_remote: false,
                current_task: Some("T-1".into()),
                agent: Some("developer".into()),
                badge: WorkspaceBadge::Working,
                pause_reason: None,
                pause_detail: None,
                waiting_on: None,
            }],
            reviews: vec![ReviewRow {
                task_id: "T-9".into(),
                title: "Review me".into(),
                branch: "user/T-9".into(),
                location: None,
                workspace: None,
                state: ReviewState::Pending,
                number: None,
                pr: None,
                review_path: None,
                result: None,
            }],
            config_error: None,
            board_loading: false,
            board_failed: false,
            collapsed_machines: Default::default(),
            board_banner: None,
            daemon_version_line: None,
            daemon_version_mismatch: false,
            status_line: String::new(),
            zen_mode: shelbi_state::ZenModeState::On,
            unread_errors: 0,
            session_lost: None,
            orchestrator_status: None,
            active_jobs: 0,
            running_jobs: Vec::new(),
            running_sims: Vec::new(),
            review_bumps: Vec::new(),
        };
        let m = shelbi_app::command_model::command_model_from("alpha", &sidebar, false, Vec::new(), Vec::new());
        assert_eq!(m.project.as_deref(), Some("alpha"));
        assert!(m.zen_on);
        let view_ids: Vec<&str> = m.views.iter().map(|v| v.id.as_str()).collect();
        assert!(view_ids.contains(&"view:orch"));
        assert!(view_ids.contains(&"view:tasks"));
        // Machines is palette-only now: it isn't in the sidebar nav, but
        // `command_model_from` adds its command so Ctrl+P → Machines works.
        assert!(
            view_ids.contains(&"view:machines"),
            "Machines reachable from the palette, got: {view_ids:?}"
        );
        let machines = m
            .views
            .iter()
            .find(|v| v.id == "view:machines")
            .expect("machines command present");
        assert_eq!(machines.view, View::Machines);
        assert_eq!(machines.title, "Machines");
        assert_eq!(m.workspaces[0].name, "alpha-1");
        assert_eq!(m.reviews[0].task_id, "T-9");
    }

    /// Guard against a double entry should a future sidebar nav reintroduce a
    /// Machines row: the palette must still list exactly one Machines command.
    #[test]
    fn command_model_does_not_duplicate_machines_when_nav_has_it() {
        let sidebar = SidebarModel {
            project_label: "alpha".into(),
            nav: vec![
                NavItem {
                    label: "Issues".into(),
                    view: View::Issues,
                },
                NavItem {
                    label: "Machines".into(),
                    view: View::Machines,
                },
            ],
            workspaces: Vec::new(),
            reviews: Vec::new(),
            config_error: None,
            board_loading: false,
            board_failed: false,
            collapsed_machines: Default::default(),
            board_banner: None,
            daemon_version_line: None,
            daemon_version_mismatch: false,
            status_line: String::new(),
            zen_mode: shelbi_state::ZenModeState::Off,
            unread_errors: 0,
            session_lost: None,
            orchestrator_status: None,
            active_jobs: 0,
            running_jobs: Vec::new(),
            running_sims: Vec::new(),
            review_bumps: Vec::new(),
        };
        let m = shelbi_app::command_model::command_model_from("alpha", &sidebar, false, Vec::new(), Vec::new());
        let machines = m.views.iter().filter(|v| v.id == "view:machines").count();
        assert_eq!(machines, 1, "exactly one Machines command");
    }

    /// The "other clients attached" flag is threaded into the command model, so
    /// the registry offers "Detach Other Clients" only when another client is
    /// attached (and "Detach" always).
    #[test]
    fn command_model_threads_other_clients_flag_to_the_detach_commands() {
        use shelbi_app::command::CommandRegistry;
        let sidebar = SidebarModel {
            project_label: "alpha".into(),
            nav: vec![NavItem {
                label: "Issues".into(),
                view: View::Issues,
            }],
            workspaces: Vec::new(),
            reviews: Vec::new(),
            config_error: None,
            board_loading: false,
            board_failed: false,
            collapsed_machines: Default::default(),
            board_banner: None,
            daemon_version_line: None,
            daemon_version_mismatch: false,
            status_line: String::new(),
            zen_mode: shelbi_state::ZenModeState::Off,
            unread_errors: 0,
            session_lost: None,
            orchestrator_status: None,
            active_jobs: 0,
            running_jobs: Vec::new(),
            running_sims: Vec::new(),
            review_bumps: Vec::new(),
        };

        let ids = |others: bool| -> Vec<String> {
            let m = shelbi_app::command_model::command_model_from("alpha", &sidebar, others, Vec::new(), Vec::new());
            CommandRegistry::new()
                .entries(&m)
                .into_iter()
                .map(|e| e.id)
                .collect()
        };

        let solo = ids(false);
        assert!(solo.contains(&"action:detach".to_string()), "Detach always offered");
        assert!(
            !solo.contains(&"action:detach-others".to_string()),
            "Detach Other Clients hidden when this is the only client"
        );

        let shared = ids(true);
        assert!(shared.contains(&"action:detach".to_string()));
        assert!(
            shared.contains(&"action:detach-others".to_string()),
            "Detach Other Clients shown when another client is attached"
        );
    }
}
