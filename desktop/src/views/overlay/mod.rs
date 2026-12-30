//! The overlay layer: the command palette, the four dialogs (error log,
//! review load, reject reason, Zen intro) and the Changelog's image lightbox
//! ([`lightbox`], desktop only). Add Project is its own window
//! (`views::add_project`).
//!
//! One overlay is open at a time, held by the window as an [`ActiveOverlay`]
//! and mirrored into its `ClientState` as a `shelbi_app::nav::Overlay`. Each
//! variant wraps the shared state machine from `shelbi_app::overlay`, the same
//! one the TUI drives, so keys mean the same thing in both clients; this crate
//! only paints them and turns what they resolve to ([`OverlayEvent`]) into
//! work. While an overlay is open it takes every key; Esc closes it and focus
//! returns where it was.
//!
//! [`ActiveOverlay`] and its key routing are toolkit-free (tested without a
//! window). [`render_layer`] draws the open overlay over a dimmed backdrop;
//! the per-overlay views live beside this file and in `views::palette`.

pub mod error_log;
pub mod lightbox;
pub mod review_confirm;
pub mod review_reject;
pub mod zen_intro;

use gpui::{div, prelude::*, px, AnyElement, Context, Hsla, MouseButton, ScrollHandle, Window};
use shelbi_app::nav;
use shelbi_app::overlay::error_log::{ErrorLogOutcome, Viewer};
use shelbi_app::overlay::palette::{Palette, PaletteStep, ProjectEntry};
use shelbi_app::overlay::palette_menu::MenuAction;
use shelbi_app::overlay::palette_search::PaletteSearch;
use shelbi_app::overlay::review_confirm::{self as confirm, Dialog, Slot};
use shelbi_app::overlay::review_reject::{self as reject, RejectPrompt};
use shelbi_app::overlay::zen_intro::{self as zen, IntroOutcome, IntroState};
use shelbi_palette::Entry;
use shelbi_state::keymap::{Key, KeyChord, Keymaps};

use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::Theme;
use crate::theme::style::{Type, Typography};

/// What the window should do after an overlay took input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlayEvent {
    /// Keep the overlay open.
    Stay,
    /// Close it; focus returns where it was.
    Close,
    /// Close it and focus the sidebar (the palette's Tab).
    FocusSidebar,
    /// The palette activated this entry: close, then run its command.
    RunEntry(Entry),
    /// The review-load dialog chose a slot.
    LoadReview { task_id: String, slot: String },
    /// A pending bump's dialog: stop the wait (or dismiss its failure).
    StopBump { task_id: String },
    /// A failed bump's dialog: dismiss it and pick a review workspace again.
    PickAgain { task_id: String },
    /// The reject prompt submitted a reason.
    Rejected { task_id: String, reason: String },
    /// The Zen intro resolved.
    ZenResult {
        project: String,
        confirmed: bool,
        dont_show_again: bool,
    },
    /// The error log's `c`: clear the project's on-disk log.
    ClearErrors { project: String },
    /// Put this text on the clipboard (the error log's copy).
    Copy(String),
    /// The load menu's pick (or its Esc, a Shell): close, then load the
    /// pane the menu was opened for with it.
    LoadPane(shelbi_app::panes::LaunchKind),
    /// Simulator › (the load menu's) or Simulators…' Open in Pane.
    OpenSimulator(shelbi_app::panes::sim_menu::SimChoice),
    /// Simulators…' Stop.
    StopSimulator(shelbi_app::sim_remote::SimRef),
    /// A simulator pane's Text Size….
    SimTextSize { id: String, size: shelbi_proto::sim::SimTextSize },
}

/// The open overlay and its state.
pub enum ActiveOverlay {
    Palette {
        palette: Palette,
        scroll: ScrollHandle,
    },
    /// `viewer` is `None` until the log has been read (off the UI thread).
    ErrorLog {
        project: String,
        viewer: Option<Viewer>,
        scroll: ScrollHandle,
    },
    ReviewConfirm { task_id: String, dialog: Dialog },
    /// `text` is where the last draw put the reason's text, for clicks.
    RejectReason {
        task_id: String,
        prompt: RejectPrompt,
        text: review_reject::TextBounds,
    },
    ZenIntro { project: String, state: IntroState },
    /// A Changelog image at its own size (or fit to the window), with the
    /// page's other images to step to.
    Lightbox(lightbox::Lightbox),
}

impl ActiveOverlay {
    /// The palette over `entries` and `projects`, typing searching the
    /// issues and Changelog entries `search` holds too.
    pub fn palette(entries: Vec<Entry>, projects: Vec<ProjectEntry>, search: PaletteSearch) -> Self {
        ActiveOverlay::Palette {
            // Tab crosses to the Projects column, as the frame's footer says
            // (the TUI's Tab still goes to the sidebar). While searching it
            // changes the filter instead, in both.
            palette: Palette::new(entries, projects)
                .tab_switches_columns()
                .with_search(search),
            scroll: ScrollHandle::new(),
        }
    }

    pub fn error_log(project: impl Into<String>) -> Self {
        ActiveOverlay::ErrorLog {
            project: project.into(),
            viewer: None,
            scroll: ScrollHandle::new(),
        }
    }

    /// The "Load for review" dialog over every review slot (a free one
    /// loads, an occupied one bumps); with none, the "No review workspace is
    /// configured." report the TUI shows.
    pub fn review_confirm(task_id: impl Into<String>, title: impl Into<String>, slots: Vec<Slot>) -> Self {
        ActiveOverlay::ReviewConfirm {
            task_id: task_id.into(),
            dialog: Dialog::new(title, slots),
        }
    }

    /// A pending (or failed) bump's dialog
    /// (`shelbi_app::review::bump_dialog`): Stop waiting / Keep waiting, or
    /// Pick again / Dismiss.
    pub fn review_bump(task_id: impl Into<String>, dialog: Dialog) -> Self {
        ActiveOverlay::ReviewConfirm {
            task_id: task_id.into(),
            dialog,
        }
    }

    /// The reject prompt, its text soft-wrapping as `wrap` measures
    /// ([`review_reject::wrap`]; `None` lays out a row per line).
    pub fn reject_reason(task_id: impl Into<String>, wrap: Option<reject::Wrap>) -> Self {
        let mut prompt = RejectPrompt::new();
        prompt.set_wrap(wrap);
        ActiveOverlay::RejectReason {
            task_id: task_id.into(),
            prompt,
            text: Default::default(),
        }
    }

    /// Start the open reject prompt on `task_id` from `reason`, unless something
    /// has been typed. Returns whether this is that prompt.
    pub fn fill_reject_reason(&mut self, task_id: &str, reason: &str) -> bool {
        match self {
            ActiveOverlay::RejectReason { task_id: open, prompt, .. } if open == task_id => {
                prompt.fill(reason);
                true
            }
            _ => false,
        }
    }

    pub fn zen_intro(project: impl Into<String>) -> Self {
        ActiveOverlay::ZenIntro {
            project: project.into(),
            state: IntroState::default(),
        }
    }

    /// The navigation model's name for this overlay.
    pub fn nav(&self) -> nav::Overlay {
        match self {
            ActiveOverlay::Palette { .. } => nav::Overlay::Palette,
            ActiveOverlay::ErrorLog { .. } => nav::Overlay::ErrorLog,
            ActiveOverlay::ReviewConfirm { task_id, .. } => nav::Overlay::ReviewConfirm {
                task_id: task_id.clone(),
            },
            ActiveOverlay::RejectReason { task_id, .. } => nav::Overlay::RejectReason {
                task_id: task_id.clone(),
            },
            ActiveOverlay::ZenIntro { .. } => nav::Overlay::ZenIntro,
            ActiveOverlay::Lightbox(_) => nav::Overlay::Lightbox,
        }
    }

    /// Whether a paste's line breaks are Enter (the reject prompt) rather
    /// than dropped.
    pub fn takes_newlines(&self) -> bool {
        matches!(self, ActiveOverlay::RejectReason { .. })
    }

    /// Feed one key. `keymaps` resolves the palette's bindings (and the chords
    /// that toggle it closed).
    pub fn handle_key(&mut self, chord: KeyChord, keymaps: &Keymaps) -> OverlayEvent {
        match self {
            ActiveOverlay::Palette { palette, scroll } => {
                // The chord that opened the palette closes it again (a
                // menu runs its cancel, as a click outside does).
                if crate::keys::opens_palette(keymaps, &chord) {
                    return palette_event(palette.cancel());
                }
                let action = keymaps.palette.dispatch(chord);
                let step = palette.handle_key(chord, action);
                let selected = match palette.menu_view() {
                    Some(menu) => menu.selected,
                    None => palette.selected_row(),
                };
                if let Some(row) = selected {
                    scroll.scroll_to_item(row);
                }
                palette_event(step)
            }
            ActiveOverlay::ErrorLog {
                project,
                viewer,
                scroll,
            } => match viewer {
                // Still reading: only Esc / q close.
                None => match chord.code {
                    Key::Esc | Key::Char('q') => OverlayEvent::Close,
                    _ => OverlayEvent::Stay,
                },
                Some(viewer) => {
                    // The wheel scrolls natively; start from where it left off.
                    let line = error_log::LINE_H;
                    viewer.set_scroll((-scroll.offset().y.as_f32() / line).round().max(0.0) as usize);
                    let outcome = viewer.handle_key(chord);
                    let max_lines = (scroll.max_offset().y.as_f32() / line).ceil().max(0.0) as usize;
                    viewer.clamp(max_lines, 0);
                    scroll.set_offset(gpui::point(px(0.0), px(-(viewer.scroll() as f32) * line)));
                    match outcome {
                        ErrorLogOutcome::Continue => OverlayEvent::Stay,
                        ErrorLogOutcome::Close => OverlayEvent::Close,
                        ErrorLogOutcome::Clear => OverlayEvent::ClearErrors {
                            project: project.clone(),
                        },
                    }
                }
            },
            ActiveOverlay::ReviewConfirm { task_id, dialog } => {
                confirm_event(task_id, dialog.handle_key(chord))
            }
            ActiveOverlay::RejectReason { task_id, prompt, .. } => {
                let step = prompt.handle_key(chord);
                reject_event(task_id, prompt, step)
            }
            ActiveOverlay::ZenIntro { project, state } => {
                let outcome = zen::step_intro(state, chord);
                zen_event(project, state, outcome)
            }
            ActiveOverlay::Lightbox(lightbox) => {
                if chord.code == Key::Esc {
                    return OverlayEvent::Close;
                }
                if let Some(by) = lightbox::step_for(&chord) {
                    lightbox.step(by);
                }
                OverlayEvent::Stay
            }
        }
    }

    /// How long the overlay takes to come in, and the curve it comes in
    /// on: the dialogs' slide-and-fade, or the lightbox's image growing
    /// from its place on the page.
    pub fn entrance(&self) -> (std::time::Duration, fn(f32) -> f32) {
        use crate::theme::motion;
        match self {
            ActiveOverlay::Lightbox(_) => (motion::LIGHTBOX_GROW, motion::ease_out_smooth),
            _ => (motion::DIALOG_IN, motion::ease_out_expo),
        }
    }

    /// Whether a click on the backdrop closes this overlay. The palette, the
    /// error log and the lightbox close; the dialogs that hold typed input or
    /// a pending decision ignore a stray click.
    pub fn closes_on_backdrop(&self) -> bool {
        matches!(
            self,
            ActiveOverlay::Palette { .. } | ActiveOverlay::ErrorLog { .. } | ActiveOverlay::Lightbox(_)
        )
    }
}

pub(crate) fn palette_event(step: PaletteStep) -> OverlayEvent {
    match step {
        PaletteStep::Continue => OverlayEvent::Stay,
        PaletteStep::Close => OverlayEvent::Close,
        PaletteStep::FocusSidebar => OverlayEvent::FocusSidebar,
        PaletteStep::Activate(entry) => OverlayEvent::RunEntry(entry),
        // Only the panes open a menu (the load menu after a split): the
        // window loads the pane it was opened for.
        PaletteStep::Pick(MenuAction::LoadPane(kind)) => OverlayEvent::LoadPane(kind),
        PaletteStep::Pick(MenuAction::OpenSimulator(choice)) => OverlayEvent::OpenSimulator(choice),
        PaletteStep::Pick(MenuAction::StopSimulator(id)) => OverlayEvent::StopSimulator(id),
        PaletteStep::Pick(MenuAction::SimTextSize { id, size }) => OverlayEvent::SimTextSize { id, size },
    }
}

pub(crate) fn confirm_event(task_id: &str, step: confirm::Step) -> OverlayEvent {
    match step {
        confirm::Step::Continue => OverlayEvent::Stay,
        confirm::Step::Done(confirm::Outcome::Cancel) => OverlayEvent::Close,
        confirm::Step::Done(confirm::Outcome::Load(slot)) => OverlayEvent::LoadReview {
            task_id: task_id.to_string(),
            slot,
        },
        confirm::Step::Done(confirm::Outcome::StopWaiting) => OverlayEvent::StopBump {
            task_id: task_id.to_string(),
        },
        confirm::Step::Done(confirm::Outcome::PickAgain) => OverlayEvent::PickAgain {
            task_id: task_id.to_string(),
        },
    }
}

pub(crate) fn reject_event(task_id: &str, prompt: &RejectPrompt, step: reject::Step) -> OverlayEvent {
    match step {
        reject::Step::Continue => OverlayEvent::Stay,
        reject::Step::Cancel => OverlayEvent::Close,
        reject::Step::Submit => OverlayEvent::Rejected {
            task_id: task_id.to_string(),
            reason: prompt.reason(),
        },
    }
}

pub(crate) fn zen_event(project: &str, state: &IntroState, outcome: IntroOutcome) -> OverlayEvent {
    match outcome {
        IntroOutcome::Continue => OverlayEvent::Stay,
        IntroOutcome::Cancelled | IntroOutcome::Confirmed => OverlayEvent::ZenResult {
            project: project.to_string(),
            confirmed: outcome == IntroOutcome::Confirmed,
            dont_show_again: state.dont_show_again,
        },
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/// The window an overlay is drawn into: it owns the [`ActiveOverlay`] and acts
/// on what it resolves to.
pub trait OverlayHost: 'static + Sized {
    fn overlay_mut(&mut self) -> Option<&mut ActiveOverlay>;
    fn overlay_event(&mut self, event: OverlayEvent, window: &mut Window, cx: &mut Context<Self>);
    /// A right-click on the lightbox's image at `at`: the image menu there,
    /// over the overlay, which stays open. A host with no menu ignores it.
    fn open_image_menu(
        &mut self,
        _source: shelbi_app::changelog::ImageSource,
        _at: gpui::Point<gpui::Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
    }
}

/// Run `f` on the open overlay, then hand what it resolved to the host. The
/// overlays' click handlers go through this.
pub fn with_overlay<H: OverlayHost>(
    host: &mut H,
    window: &mut Window,
    cx: &mut Context<H>,
    f: impl FnOnce(&mut ActiveOverlay) -> OverlayEvent,
) {
    let Some(overlay) = host.overlay_mut() else {
        return;
    };
    let event = f(overlay);
    host.overlay_event(event, window, cx);
    cx.notify();
}

/// The dimmed backdrop's color: the palette's scrim (Taskpage's slate-700
/// at partial strength; black-700 in dark), or the lightbox's much darker
/// one under an image.
fn backdrop(overlay: &ActiveOverlay, theme: &Theme) -> Hsla {
    match overlay {
        ActiveOverlay::Lightbox(_) => lightbox::scrim(),
        _ => theme.scrim,
    }
}

/// Draw `overlay` over the whole window: a dimmed backdrop that swallows the
/// mouse, with the overlay's panel on it. `size` is the window's size in
/// pixels, which the panels size themselves against (as the TUI's overlays
/// size against the terminal).
///
/// `entering` is the entrance's progress (0..=1, eased) while the overlay
/// slides in (Taskpage's slide-up-and-fade for the panel, a fade for the
/// scrim), `None` once it is in.
pub fn render_layer<H: OverlayHost>(
    overlay: &ActiveOverlay,
    size: gpui::Size<gpui::Pixels>,
    entering: Option<f32>,
    keymaps: &Keymaps,
    theme: &Theme,
    window: &mut Window,
    cx: &mut Context<H>,
) -> AnyElement {
    // Overlays are opaque over a translucent window, so they stay readable.
    let theme = &theme.opaque();
    let (panel, top_aligned) = match overlay {
        ActiveOverlay::Palette { palette, scroll } => (
            crate::views::palette::render(palette, scroll, size, keymaps, theme, cx),
            true,
        ),
        ActiveOverlay::ErrorLog { viewer, scroll, .. } => {
            (error_log::render(viewer.as_ref(), scroll, size, theme, cx), false)
        }
        ActiveOverlay::ReviewConfirm { dialog, .. } => {
            (review_confirm::render(dialog, theme, cx), false)
        }
        ActiveOverlay::RejectReason { prompt, text, .. } => {
            (review_reject::render(prompt, text, theme, cx), false)
        }
        ActiveOverlay::ZenIntro { state, .. } => (zen_intro::render(state, theme, cx), false),
        // It draws its own entrance (the image growing from the page) over
        // the whole window.
        ActiveOverlay::Lightbox(lightbox) => {
            (lightbox::render(lightbox, size, entering, theme, window, cx), false)
        }
    };
    let closes = overlay.closes_on_backdrop();
    let phase = entering.unwrap_or(1.0);
    let panel = if matches!(overlay, ActiveOverlay::Lightbox(_)) {
        panel
    } else {
        div()
            .relative()
            .top(px((1.0 - phase) * crate::theme::motion::SLIDE_PX))
            .opacity(phase)
            .child(panel)
            .into_any_element()
    };
    div()
        .id("overlay-layer")
        .debug_selector(|| "overlay-layer".into())
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .occlude()
        .bg(backdrop(overlay, theme).opacity(phase))
        .flex()
        .flex_col()
        .items_center()
        .when(top_aligned, |d| d.justify_start().pt(px(palette_top(size.height.as_f32()))))
        .when(!top_aligned, |d| d.justify_center())
        .font_family("Geist")
        .type_style(Type::Base)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this: &mut H, _, window, cx| {
                if closes {
                    // A menu runs its cancel (the load menu's Shell).
                    with_overlay(this, window, cx, |o| match o {
                        ActiveOverlay::Palette { palette, .. } => palette_event(palette.cancel()),
                        _ => OverlayEvent::Close,
                    });
                }
            }),
        )
        .child(panel)
        .into_any_element()
}

/// The palette's offset from the top of a window `window_h` tall: the
/// frame's 200pt, a fifth of the way down a shorter window, at least 40pt.
pub fn palette_top(window_h: f32) -> f32 {
    (window_h * 0.2).clamp(40.0, 200.0).round()
}

/// A panel: the overlay's raised surface (Taskpage's ring and shadow), that
/// stops clicks on it from reaching the backdrop.
pub fn panel(id: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    style::dialog(
        div()
            .id(id)
            .debug_selector(move || id.into())
            .flex()
            .flex_col()
            .overflow_hidden(),
        theme,
    )
    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// A dialog button: a Taskpage button of `kind`, wearing the focus ring
/// while it has the keyboard. A shared label's TUI brackets (`[ Load ]`)
/// are the terminal's button shape, so they're dropped here.
pub fn button(
    id: &'static str,
    label: &str,
    focused: bool,
    kind: ButtonKind,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    style::button(id, button_label(label), kind, ButtonSize::Base, focused, theme)
}

/// A shared button label without the TUI's brackets.
pub fn button_label(label: &str) -> String {
    label
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim()
        .to_string()
}

/// The panel's title line (the TUI's border title).
pub fn title(text: impl Into<gpui::SharedString>, theme: &Theme) -> gpui::Div {
    style::heading(text, theme).px_4().pt_4().pb_1()
}

/// The hint line at a panel's foot.
pub fn hint(text: impl Into<gpui::SharedString>, theme: &Theme) -> gpui::Div {
    div()
        .px_4()
        .pb_3()
        .pt_1()
        .type_style(Type::XSmall)
        .text_color(theme.muted)
        .child(text.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_palette::EntryKind;
    use shelbi_state::keymap::Mods;

    fn keymaps() -> Keymaps {
        shelbi_state::keymap::validate_keymaps_yaml("", None).0
    }

    fn chord(s: &str) -> KeyChord {
        KeyChord::parse(s).unwrap()
    }

    fn typed(o: &mut ActiveOverlay, text: &str) {
        for c in text.chars() {
            assert_eq!(
                o.handle_key(KeyChord::new(Key::Char(c), Mods::NONE), &keymaps()),
                OverlayEvent::Stay
            );
        }
    }

    fn entry(id: &str, label: &str) -> Entry {
        Entry {
            id: id.into(),
            label: label.into(),
            kind: EntryKind::Action,
            subtitle: None,
            shortcut: None,
            decoration: None,
            hidden_until_query: false,
        }
    }

    /// The load menu's shape, with fixed rows.
    pub(super) fn load_menu() -> shelbi_app::overlay::palette_menu::Menu {
        use shelbi_app::overlay::palette_menu::{Menu, MenuCancel, MenuRow};
        use shelbi_app::panes::{LaunchKind, RunnerKey};
        let load = MenuAction::LoadPane;
        let sub = |title: &str, rows| Menu { title: title.into(), context: None, rows, on_cancel: None };
        let runner = |kind| load(LaunchKind::Runner(RunnerKey::Cli(kind)));
        Menu {
            title: "New pane".into(),
            context: Some("~/src/shelbi".into()),
            rows: vec![
                MenuRow::action("Shell", load(LaunchKind::Shell)).with_detail("zsh"),
                MenuRow::action("Editor", load(LaunchKind::Editor)).with_detail("Neovim"),
                MenuRow::submenu(
                    "Runner",
                    sub(
                        "Runner",
                        vec![
                            MenuRow::action("Claude Code", runner(shelbi_core::RunnerKind::Claude)),
                            MenuRow::action("Grok", runner(shelbi_core::RunnerKind::Grok))
                                .with_detail("not installed")
                                .disabled("`grok` isn't installed. Install Grok, then split again."),
                        ],
                    ),
                ),
                MenuRow::submenu("Agent", sub("Agent", Vec::new())),
            ],
            on_cancel: Some(MenuCancel { label: "shell".into(), action: load(LaunchKind::Shell) }),
        }
    }

    pub(super) fn menu_overlay() -> ActiveOverlay {
        ActiveOverlay::Palette { palette: Palette::for_menu(load_menu()), scroll: ScrollHandle::new() }
    }

    fn depth(o: &ActiveOverlay) -> usize {
        match o {
            ActiveOverlay::Palette { palette, .. } => palette.menu_depth(),
            _ => 0,
        }
    }

    #[test]
    fn esc_in_the_load_menu_opens_a_shell() {
        // The pick closes the palette and goes to the pane.
        let mut o = menu_overlay();
        let ActiveOverlay::Palette { palette, .. } = &mut o else { unreachable!() };
        let esc = chord("esc");
        assert_eq!(
            palette.clone().handle_key(esc, keymaps().palette.dispatch(esc)),
            PaletteStep::Pick(MenuAction::LoadPane(shelbi_app::panes::LaunchKind::Shell))
        );
        assert_eq!(
            o.handle_key(esc, &keymaps()),
            OverlayEvent::LoadPane(shelbi_app::panes::LaunchKind::Shell)
        );
        // The palette's own chord runs the cancel too, from any depth.
        let mut o = menu_overlay();
        o.handle_key(chord("down"), &keymaps());
        o.handle_key(chord("down"), &keymaps());
        o.handle_key(chord("right"), &keymaps());
        assert_eq!(depth(&o), 2);
        let ActiveOverlay::Palette { palette, .. } = &mut o else { unreachable!() };
        assert_eq!(palette.cancel(), PaletteStep::Pick(MenuAction::LoadPane(shelbi_app::panes::LaunchKind::Shell)));
        assert_eq!(
            o.handle_key(crate::keys::palette_chord(), &keymaps()),
            OverlayEvent::LoadPane(shelbi_app::panes::LaunchKind::Shell)
        );
    }

    #[test]
    fn esc_in_a_submenu_goes_back_one_level() {
        let mut o = menu_overlay();
        o.handle_key(chord("down"), &keymaps());
        o.handle_key(chord("down"), &keymaps());
        assert_eq!(o.handle_key(chord("enter"), &keymaps()), OverlayEvent::Stay);
        assert_eq!(depth(&o), 2);
        assert_eq!(o.handle_key(chord("esc"), &keymaps()), OverlayEvent::Stay);
        assert_eq!(depth(&o), 1);
        // Typing filters the level; Tab opens a submenu rather than
        // leaving for the sidebar.
        typed(&mut o, "ag");
        assert_eq!(o.handle_key(chord("tab"), &keymaps()), OverlayEvent::Stay);
        assert_eq!(depth(&o), 2);
    }

    #[test]
    fn the_palette_runs_the_selected_entry_and_toggles_closed_on_its_chord() {
        let mut o = ActiveOverlay::palette(
            vec![entry("view:tasks", "Issues"), entry("action:error-log", "Open error log")],
            Vec::new(),
            Default::default(),
        );
        assert_eq!(o.nav(), nav::Overlay::Palette);
        typed(&mut o, "err");
        assert_eq!(
            o.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::RunEntry(entry("action:error-log", "Open error log"))
        );
        for close in ["esc", "ctrl-p", "ctrl-space"] {
            assert_eq!(o.handle_key(chord(close), &keymaps()), OverlayEvent::Close, "{close}");
        }
        // The platform's palette chord (⌘K, Ctrl+Shift+K on Linux).
        assert_eq!(o.handle_key(crate::keys::palette_chord(), &keymaps()), OverlayEvent::Close);
        // While searching, Tab changes the filter.
        assert_eq!(o.handle_key(chord("tab"), &keymaps()), OverlayEvent::Stay);
        let ActiveOverlay::Palette { palette, .. } = &o else { unreachable!() };
        assert_eq!(palette.filter(), shelbi_app::overlay::palette_search::SearchFilter::Issues);
        // No query, no Projects column: Tab hands focus to the sidebar.
        let mut idle = ActiveOverlay::palette(vec![entry("view:tasks", "Issues")], Vec::new(), Default::default());
        assert_eq!(idle.handle_key(chord("tab"), &keymaps()), OverlayEvent::FocusSidebar);
    }

    #[test]
    fn tab_crosses_into_the_projects_column_and_back() {
        let project = ProjectEntry {
            slug: "web".into(),
            label: "Web".into(),
            indicator: shelbi_app::overlay::palette::ProjectIndicator::Unloaded,
            current: false,
        };
        let mut o = ActiveOverlay::palette(vec![entry("view:tasks", "Issues")], vec![project], Default::default());
        assert_eq!(o.handle_key(chord("tab"), &keymaps()), OverlayEvent::Stay);
        let ActiveOverlay::Palette { palette, .. } = &o else { unreachable!() };
        assert_eq!(palette.project_selection(), Some(0));
        assert_eq!(
            o.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::RunEntry(entry("action:switch-project:web", "Web"))
        );
        o.handle_key(chord("tab"), &keymaps());
        let ActiveOverlay::Palette { palette, .. } = &o else { unreachable!() };
        assert_eq!(palette.project_selection(), None, "back on the commands");
    }

    #[test]
    fn the_error_log_waits_for_its_read_then_scrolls_and_clears() {
        let mut o = ActiveOverlay::error_log("alpha");
        assert_eq!(o.nav(), nav::Overlay::ErrorLog);
        assert_eq!(o.handle_key(chord("c"), &keymaps()), OverlayEvent::Stay, "nothing to clear yet");
        if let ActiveOverlay::ErrorLog { viewer, .. } = &mut o {
            *viewer = Some(Viewer::new(Vec::new()));
        }
        assert_eq!(o.handle_key(chord("j"), &keymaps()), OverlayEvent::Stay);
        assert_eq!(
            o.handle_key(chord("c"), &keymaps()),
            OverlayEvent::ClearErrors {
                project: "alpha".into()
            }
        );
        assert_eq!(o.handle_key(chord("q"), &keymaps()), OverlayEvent::Close);
        assert!(o.closes_on_backdrop());
    }

    #[test]
    fn the_review_dialog_loads_the_chosen_slot_or_bumps_or_stops_waiting() {
        let free = vec![Slot::free("review-1"), Slot::free("review-2")];
        let mut o = ActiveOverlay::review_confirm("T-1", "Fix it", free);
        assert_eq!(
            o.nav(),
            nav::Overlay::ReviewConfirm {
                task_id: "T-1".into()
            }
        );
        o.handle_key(chord("down"), &keymaps());
        assert_eq!(
            o.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::LoadReview {
                task_id: "T-1".into(),
                slot: "review-2".into()
            }
        );
        // A wait: Stop waiting is the first button.
        let mut wait = ActiveOverlay::review_bump("T-1", Dialog::waiting("Fix it", "Waiting for review…"));
        assert_eq!(wait.handle_key(chord("esc"), &keymaps()), OverlayEvent::Close);
        wait.handle_key(chord("left"), &keymaps());
        assert_eq!(
            wait.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::StopBump { task_id: "T-1".into() }
        );
        let mut failed = ActiveOverlay::review_bump("T-1", Dialog::failed("Fix it", "Couldn't load…"));
        assert_eq!(
            failed.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::PickAgain { task_id: "T-1".into() }
        );
        let none = ActiveOverlay::review_confirm("T-1", "Fix it", Vec::new());
        let mut none_keys = ActiveOverlay::review_confirm("T-1", "Fix it", Vec::new());
        assert_eq!(none_keys.handle_key(chord("x"), &keymaps()), OverlayEvent::Close);
        let ActiveOverlay::ReviewConfirm { dialog, .. } = &none else {
            unreachable!()
        };
        assert_eq!(dialog.empty_message(), confirm::NO_WORKSPACE);
        assert!(!none.closes_on_backdrop());
    }

    #[test]
    fn the_reject_prompt_submits_its_reason() {
        let mut o = ActiveOverlay::reject_reason("T-2", None);
        assert!(o.takes_newlines());
        typed(&mut o, "fails");
        o.handle_key(chord("enter"), &keymaps());
        typed(&mut o, "on CI");
        assert_eq!(
            o.handle_key(chord("ctrl-d"), &keymaps()),
            OverlayEvent::Rejected {
                task_id: "T-2".into(),
                reason: "fails\non CI".into()
            }
        );
        assert_eq!(o.handle_key(chord("esc"), &keymaps()), OverlayEvent::Close);
    }

    #[test]
    fn the_zen_intro_reports_its_answer_and_checkbox() {
        let mut o = ActiveOverlay::zen_intro("alpha");
        o.handle_key(chord("tab"), &keymaps());
        o.handle_key(chord("space"), &keymaps());
        o.handle_key(KeyChord::new(Key::BackTab, Mods::SHIFT), &keymaps());
        assert_eq!(
            o.handle_key(chord("enter"), &keymaps()),
            OverlayEvent::ZenResult {
                project: "alpha".into(),
                confirmed: true,
                dont_show_again: true
            }
        );
        assert_eq!(
            ActiveOverlay::zen_intro("alpha").handle_key(chord("esc"), &keymaps()),
            OverlayEvent::ZenResult {
                project: "alpha".into(),
                confirmed: false,
                dont_show_again: false
            }
        );
    }
}

/// The overlays rendered in a gpui test window.
#[cfg(test)]
mod render_tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use shelbi_app::command::{ProjectItem, ReviewItem};
    use shelbi_app::command_model::command_model_from;
    use shelbi_app::overlay::palette::ProjectIndicator;
    use shelbi_app::view::{NavItem, SidebarModel};
    use shelbi_app::{CommandRegistry, View};

    /// A window that draws only the overlay layer, recording what it resolves to.
    struct Fixture {
        overlay: Option<ActiveOverlay>,
        events: Vec<OverlayEvent>,
    }

    impl OverlayHost for Fixture {
        fn overlay_mut(&mut self) -> Option<&mut ActiveOverlay> {
            self.overlay.as_mut()
        }
        fn overlay_event(&mut self, event: OverlayEvent, _: &mut Window, _: &mut Context<Self>) {
            if event != OverlayEvent::Stay {
                self.events.push(event);
            }
        }
    }

    impl Render for Fixture {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::resolve(
                shelbi_state::ThemePreference::Dark,
                gpui::WindowAppearance::Dark,
            );
            let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
            let size = window.viewport_size();
            div()
                .relative()
                .size_full()
                .children(self.overlay.as_ref().map(|o| render_layer(o, size, None, &keymaps, &theme, window, cx)))
        }
    }

    fn open(cx: &mut TestAppContext, overlay: ActiveOverlay) -> (gpui::Entity<Fixture>, VisualTestContext) {
        let window = cx.update(|cx| {
            cx.open_window(
                gpui::WindowOptions {
                    window_bounds: Some(gpui::WindowBounds::Windowed(gpui::Bounds {
                        origin: gpui::point(px(0.0), px(0.0)),
                        size: gpui::size(px(1200.0), px(800.0)),
                    })),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| Fixture {
                        overlay: Some(overlay),
                        events: Vec::new(),
                    })
                },
            )
            .unwrap()
        });
        let mut vcx = VisualTestContext::from_window(window.into(), cx);
        let root = window.root(&mut vcx).unwrap();
        vcx.run_until_parked();
        (root, vcx)
    }

    /// The palette over a fixture state's registry entries.
    fn fixture_palette() -> ActiveOverlay {
        let mut sidebar = SidebarModel::skeleton("alpha");
        sidebar.board_loading = false;
        sidebar.nav = vec![
            NavItem {
                label: "Orchestrator".into(),
                view: View::Session("orch".into()),
            },
            NavItem {
                label: "Issues".into(),
                view: View::Issues,
            },
        ];
        let mut model = command_model_from(
            "alpha",
            &sidebar,
            false,
            vec![ProjectItem {
                slug: "beta".into(),
                label: "Beta".into(),
            }],
            Vec::new(),
        );
        model.reviews.push(ReviewItem {
            task_id: "T-9".into(),
            title: "Ship it".into(),
            subtitle: None,
            decoration: None,
        });
        let projects = vec![
            PaletteProject("alpha", "Alpha", ProjectIndicator::Working),
            PaletteProject("beta", "Beta", ProjectIndicator::Unloaded),
        ]
        .into_iter()
        .map(|PaletteProject(slug, label, indicator)| ProjectEntry {
            current: slug == "alpha",
            slug: slug.into(),
            label: label.into(),
            indicator,
        })
        .collect();
        ActiveOverlay::palette(
            crate::views::palette::present(CommandRegistry::new().entries(&model)),
            projects,
            Default::default(),
        )
    }

    struct PaletteProject(&'static str, &'static str, ProjectIndicator);

    #[gpui::test]
    fn the_palette_lists_the_registrys_entries_in_order(cx: &mut TestAppContext) {
        let (_, mut cx) = open(cx, fixture_palette());
        let ids = [
            "view:orch",
            "view:tasks",
            "view:machines",
            "action:toggle-zen",
            "action:error-log",
            "action:detach",
            "action:quit-project",
            "action:quit-shelbi",
        ];
        let mut last = None;
        for id in ids {
            let selector: &'static str = Box::leak(format!("palette-row-{id}").into_boxed_str());
            let bounds = cx
                .debug_bounds(selector)
                .unwrap_or_else(|| panic!("{id} is drawn"));
            if let Some(prev) = last {
                assert!(bounds.top() > prev, "{id} is below the row before it");
            }
            last = Some(bounds.top());
        }
        // Hidden-until-typed entries aren't drawn on a blank query.
        // The review rows, too: the frame's list is the commands alone.
        for hidden in ["action:switch-project:beta", "action:approve-review:T-9", "review:T-9"] {
            let selector: &'static str = Box::leak(format!("palette-row-{hidden}").into_boxed_str());
            assert!(cx.debug_bounds(selector).is_none(), "{hidden} waits for a query");
        }
        // The first row is selected; the Projects column and footer show.
        let first = cx.debug_bounds("palette-row-view:orch").unwrap();
        let selected = cx.debug_bounds("palette-selected").unwrap();
        assert!(
            selected.top() >= first.top() && selected.bottom() <= first.bottom(),
            "the selection marks the first row"
        );
        assert!(cx.debug_bounds("palette-project-Alpha").is_some());
        assert!(cx.debug_bounds("palette-project-Add project").is_some());
        assert!(cx.debug_bounds("palette-footer").is_some());
        // Top-aligned, not centered.
        let panel = cx.debug_bounds("palette").unwrap();
        let window_h = cx.update(|window, _| window.viewport_size().height.as_f32());
        assert_eq!(panel.top(), px(palette_top(window_h)));
    }

    #[gpui::test]
    fn no_match_sits_in_the_first_rows_slot(cx: &mut TestAppContext) {
        let mut palette = fixture_palette();
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        for c in "xyzzy".chars() {
            let chord = KeyChord::new(Key::Char(c), shelbi_state::keymap::Mods::NONE);
            assert_eq!(palette.handle_key(chord, &keymaps), OverlayEvent::Stay);
        }
        let (_, mut cx) = open(cx, palette);
        let filters = cx.debug_bounds("palette-filters").unwrap();
        let message = cx.debug_bounds("palette-no-match").unwrap();
        // Right under the filter row, as the first row would be; the
        // Projects column steps aside while searching.
        assert_eq!(message.top(), filters.bottom());
        assert_eq!(message.size.height, px(crate::views::palette::ROW_H));
        assert!(cx.debug_bounds("palette-projects").is_none());
    }

    #[gpui::test]
    fn clicking_a_palette_row_runs_it(cx: &mut TestAppContext) {
        let (root, mut cx) = open(cx, fixture_palette());
        let zen = cx.debug_bounds("palette-row-action:toggle-zen").unwrap();
        cx.simulate_click(zen.center(), Modifiers::none());
        let events = root.read_with(&cx, |f, _| f.events.clone());
        let [OverlayEvent::RunEntry(entry)] = events.as_slice() else {
            panic!("one run, got {events:?}");
        };
        assert_eq!(entry.id, "action:toggle-zen");
    }

    fn menu_depth(root: &gpui::Entity<Fixture>, cx: &VisualTestContext) -> usize {
        root.read_with(cx, |f, _| match &f.overlay {
            Some(ActiveOverlay::Palette { palette, .. }) => palette.menu_depth(),
            _ => 0,
        })
    }

    #[gpui::test]
    fn the_load_menu_draws_its_breadcrumb_rows_and_hints(cx: &mut TestAppContext) {
        let (_, mut cx) = open(cx, super::tests::menu_overlay());
        let panel = cx.debug_bounds("palette-menu").expect("the menu's panel");
        assert_eq!(panel.size.width, px(520.0), "narrower than the commands' 788pt");
        let query = cx.debug_bounds("palette-query").unwrap();
        let crumbs = cx.debug_bounds("palette-breadcrumb").unwrap();
        assert!(crumbs.top() >= query.bottom(), "the breadcrumb sits under the query line");
        assert!(cx.debug_bounds("palette-crumb-0").is_some());
        let context = cx.debug_bounds("palette-menu-context").unwrap();
        assert!(context.right() > cx.debug_bounds("palette-crumb-0").unwrap().right());
        let mut last = crumbs.bottom();
        for label in ["Shell", "Editor", "Runner", "Agent"] {
            let selector: &'static str = Box::leak(format!("palette-menu-row-{label}").into_boxed_str());
            let row = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{label} is drawn"));
            assert!(row.top() >= last, "{label} is below the row before it");
            last = row.top();
        }
        let shell = cx.debug_bounds("palette-menu-row-Shell").unwrap();
        assert!(shell.contains(&cx.debug_bounds("palette-selected").unwrap().center()));
        // Runner and Agent end in a chevron; Shell doesn't.
        let chevron = cx.debug_bounds("palette-menu-chevron").unwrap();
        assert!(chevron.top() >= cx.debug_bounds("palette-menu-row-Runner").unwrap().top());
        assert!(cx.debug_bounds("palette-footer").is_some());
        assert!(cx.debug_bounds("palette-projects").is_none());
    }

    #[gpui::test]
    fn the_mouse_walks_the_load_menu(cx: &mut TestAppContext) {
        let (root, mut cx) = open(cx, super::tests::menu_overlay());
        // A click on Runner opens it.
        let runner = cx.debug_bounds("palette-menu-row-Runner").unwrap();
        cx.simulate_click(runner.center(), Modifiers::none());
        assert_eq!(menu_depth(&root, &cx), 2);
        assert!(root.read_with(&cx, |f, _| f.events.is_empty()));
        // A dimmed row says why and the menu stays.
        let grok = cx.debug_bounds("palette-menu-row-Grok").unwrap();
        cx.simulate_click(grok.center(), Modifiers::none());
        assert!(cx.debug_bounds("palette-menu-notice").is_some());
        assert_eq!(menu_depth(&root, &cx), 2);
        // The first crumb goes back to the top.
        let crumb = cx.debug_bounds("palette-crumb-0").unwrap();
        cx.simulate_click(crumb.center(), Modifiers::none());
        assert_eq!(menu_depth(&root, &cx), 1);
        assert!(cx.debug_bounds("palette-menu-row-Shell").is_some());
        // A click on an action row picks it: the pane loads it.
        let editor = cx.debug_bounds("palette-menu-row-Editor").unwrap();
        cx.simulate_click(editor.center(), Modifiers::none());
        assert_eq!(
            root.read_with(&cx, |f, _| f.events.clone()),
            [OverlayEvent::LoadPane(shelbi_app::panes::LaunchKind::Editor)]
        );
    }

    #[gpui::test]
    fn the_backdrop_runs_the_menus_cancel(cx: &mut TestAppContext) {
        let (root, mut vcx) = open(cx, super::tests::menu_overlay());
        let runner = vcx.debug_bounds("palette-menu-row-Runner").unwrap();
        vcx.simulate_click(runner.center(), Modifiers::none());
        vcx.simulate_click(gpui::point(px(5.0), px(790.0)), Modifiers::none());
        // The menu's cancel: a Shell, as Esc at the top.
        assert_eq!(
            root.read_with(&vcx, |f, _| f.events.clone()),
            [OverlayEvent::LoadPane(shelbi_app::panes::LaunchKind::Shell)]
        );
    }

    #[gpui::test]
    fn the_backdrop_closes_the_palette_but_not_a_form(cx: &mut TestAppContext) {
        let (root, mut vcx) = open(cx, fixture_palette());
        vcx.simulate_click(gpui::point(px(5.0), px(790.0)), Modifiers::none());
        assert_eq!(root.read_with(&vcx, |f, _| f.events.clone()), [OverlayEvent::Close]);

        let (root, mut vcx) = open(cx, ActiveOverlay::reject_reason("T-1", None));
        vcx.simulate_click(gpui::point(px(5.0), px(790.0)), Modifiers::none());
        assert!(root.read_with(&vcx, |f, _| f.events.is_empty()), "a stray click keeps the reason");
    }

    /// The reject prompt's text and caret, read from the fixture.
    fn reject_text(root: &gpui::Entity<Fixture>, cx: &VisualTestContext) -> (String, (usize, usize), Vec<String>) {
        root.read_with(cx, |f, _| match &f.overlay {
            Some(ActiveOverlay::RejectReason { prompt, .. }) => {
                let t = prompt.text();
                let rows = t.layout().0.iter().map(|r| t.lines()[r.line][r.start..r.end].iter().collect()).collect();
                (prompt.reason(), t.cursor(), rows)
            }
            _ => panic!("the reject prompt is open"),
        })
    }

    #[gpui::test]
    fn a_long_reason_wraps_and_the_caret_keys_and_clicks_follow_its_rows(cx: &mut TestAppContext) {
        const LONG: &str = "Lots of little discrepancies. Logo is bigger than figma. Buttons along the top are wrong. \
            Fonts are off by a weight and the sidebar is two points too wide on every screen I checked.";
        let wrap = cx.update(|cx| review_reject::wrap(cx));
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        let mut overlay = ActiveOverlay::reject_reason("T-1", Some(wrap));
        for c in LONG.chars() {
            overlay.handle_key(KeyChord::new(Key::Char(c), shelbi_state::keymap::Mods::NONE), &keymaps);
        }
        let (root, mut vcx) = open(cx, overlay);
        let (reason, _, rows) = reject_text(&root, &vcx);
        assert_eq!(reason, LONG, "wrapping adds no newline");
        assert!(rows.len() >= 3, "the line wraps over several rows: {rows:?}");
        for row in &rows[..rows.len() - 1] {
            assert!(row.ends_with(' '), "rows break between words: {row:?}");
        }
        // Every row is drawn inside the text area, one under the other.
        let area = vcx.debug_bounds("reject-text").unwrap();
        let tops: Vec<gpui::Pixels> = (0..rows.len())
            .map(|v| {
                let sel: &'static str = Box::leak(format!("reject-line-{v}").into_boxed_str());
                vcx.debug_bounds(sel).unwrap_or_else(|| panic!("row {v} drawn")).top()
            })
            .collect();
        assert!(tops.windows(2).all(|w| w[1] > w[0]));
        assert!(*tops.last().unwrap() < area.bottom());
        // The caret ends the last row; ↑ takes it up one.
        let caret = vcx.debug_bounds("reject-caret").unwrap();
        assert_eq!(caret.top(), *tops.last().unwrap());
        assert!(caret.right() <= area.right(), "the caret shows inside the area");
        root.update(&mut vcx, |f, cx| {
            f.overlay.as_mut().unwrap().handle_key(KeyChord::new(Key::Up, shelbi_state::keymap::Mods::NONE), &keymaps);
            cx.notify();
        });
        vcx.run_until_parked();
        assert_eq!(vcx.debug_bounds("reject-caret").unwrap().top(), tops[tops.len() - 2]);
        assert_eq!(reject_text(&root, &vcx).1 .0, 0, "still the one line");
        // A click on the first row puts the caret there, near the click.
        let first = vcx.debug_bounds("reject-line-0").unwrap();
        vcx.simulate_click(gpui::point(first.left() + px(1.0), first.top() + px(4.0)), Modifiers::none());
        assert_eq!(reject_text(&root, &vcx).1, (0, 0));
        assert_eq!(vcx.debug_bounds("reject-caret").unwrap().top(), first.top());
        assert_eq!(reject_text(&root, &vcx).0, LONG);
    }

    #[gpui::test]
    fn each_dialog_draws_its_controls(cx: &mut TestAppContext) {
        let one_slot = vec![Slot::free("review")];
        let two_slots = vec![
            Slot::free("review-1"),
            Slot::free("review-2"),
        ];
        let cases: Vec<(ActiveOverlay, Vec<&'static str>)> = vec![
            (
                ActiveOverlay::review_confirm("T-1", "Fix it", one_slot),
                vec!["review-confirm", "review-confirm-message", "review-confirm-load", "review-confirm-cancel"],
            ),
            (
                ActiveOverlay::review_confirm("T-1", "Fix it", two_slots),
                vec!["review-confirm-slot-review-1", "review-confirm-slot-review-2", "review-confirm-load"],
            ),
            (
                ActiveOverlay::review_confirm("T-1", "Fix it", Vec::new()),
                vec!["review-confirm-message", "review-confirm-dismiss"],
            ),
            (
                ActiveOverlay::review_bump("T-1", Dialog::waiting("Fix it", "Waiting for review…")),
                vec!["review-confirm-message", "review-confirm-load", "review-confirm-cancel"],
            ),
            (
                ActiveOverlay::reject_reason("T-1", None),
                vec!["review-reject", "reject-text", "reject-caret", "reject-submit", "reject-cancel"],
            ),
            (
                ActiveOverlay::zen_intro("alpha"),
                vec!["zen-intro", "zen-checkbox", "zen-cancel", "zen-enable"],
            ),
            (ActiveOverlay::error_log("alpha"), vec!["error-log", "error-log-copy", "error-log-clear"]),
        ];
        for (overlay, selectors) in cases {
            let (_, mut vcx) = open(cx, overlay);
            for selector in selectors {
                assert!(vcx.debug_bounds(selector).is_some(), "{selector} is drawn");
            }
        }
    }

    #[gpui::test]
    fn the_error_log_marks_unread_rows(cx: &mut TestAppContext) {
        let mut overlay = ActiveOverlay::error_log("alpha");
        if let ActiveOverlay::ErrorLog { viewer, .. } = &mut overlay {
            let entry = |ts: &str, message: &str| shelbi_state::ErrorLogEntry {
                ts: ts.into(),
                message: message.into(),
                source: None,
            };
            *viewer = Some(Viewer::new(vec![
                (entry("2026-10-14T10:00:00Z", "newest"), true),
                (entry("2026-10-13T10:00:00Z", "older"), false),
            ]));
        }
        let (root, mut cx) = open(cx, overlay);
        assert!(cx.debug_bounds("error-log-row-0").is_some());
        assert!(cx.debug_bounds("error-log-unread-0").is_some());
        assert!(cx.debug_bounds("error-log-unread-1").is_none());
        let clear = cx.debug_bounds("error-log-clear").unwrap();
        cx.simulate_click(clear.center(), Modifiers::none());
        assert_eq!(
            root.read_with(&cx, |f, _| f.events.clone()),
            [OverlayEvent::ClearErrors {
                project: "alpha".into()
            }]
        );
    }

    /// The Zen intro's "Don't show this again" is the app's checkbox: a box
    /// that draws a mark when checked and the ring when focused, toggled by a
    /// click on the box or its label and by Space, and Enable Zen carries it.
    #[gpui::test]
    fn the_zen_intro_checkbox_draws_and_toggles(cx: &mut TestAppContext) {
        let (root, mut vcx) = open(cx, ActiveOverlay::zen_intro("alpha"));
        let drawn = |vcx: &mut VisualTestContext, selector: &'static str| vcx.debug_bounds(selector).is_some();
        // Unchecked, and Enable has focus: no mark, no ring.
        assert!(!drawn(&mut vcx, "zen-checkbox-mark"));
        assert!(!drawn(&mut vcx, "zen-checkbox-ring"));
        let row = vcx.debug_bounds("zen-checkbox").unwrap();
        let label = gpui::point(row.right() - px(4.0), row.center().y);
        let box_ = gpui::point(row.left() + px(9.0), row.center().y);

        // A click on the label checks it and focuses it.
        vcx.simulate_click(label, Modifiers::none());
        vcx.run_until_parked();
        assert!(drawn(&mut vcx, "zen-checkbox-mark"), "checked after a label click");
        assert!(drawn(&mut vcx, "zen-checkbox-ring"), "the ring follows focus");

        // Space toggles it while it has focus.
        let keymaps = shelbi_state::keymap::validate_keymaps_yaml("", None).0;
        root.update(&mut vcx, |f, cx| {
            f.overlay.as_mut().unwrap().handle_key(KeyChord::parse("space").unwrap(), &keymaps);
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(!drawn(&mut vcx, "zen-checkbox-mark"), "Space unchecks it");
        assert!(drawn(&mut vcx, "zen-checkbox-ring"));

        // A click on the box checks it again; Tab moves focus (and the ring) on.
        vcx.simulate_click(box_, Modifiers::none());
        vcx.run_until_parked();
        assert!(drawn(&mut vcx, "zen-checkbox-mark"), "checked after a box click");
        root.update(&mut vcx, |f, cx| {
            f.overlay.as_mut().unwrap().handle_key(KeyChord::parse("tab").unwrap(), &keymaps);
            cx.notify();
        });
        vcx.run_until_parked();
        assert!(!drawn(&mut vcx, "zen-checkbox-ring"), "Cancel has focus");
        assert!(drawn(&mut vcx, "zen-checkbox-mark"));

        let enable = vcx.debug_bounds("zen-enable").unwrap();
        vcx.simulate_click(enable.center(), Modifiers::none());
        assert_eq!(
            root.read_with(&vcx, |f, _| f.events.clone()),
            [OverlayEvent::ZenResult {
                project: "alpha".into(),
                confirmed: true,
                dont_show_again: true
            }]
        );
    }

    #[gpui::test]
    fn clicking_the_dialogs_buttons_resolves_them(cx: &mut TestAppContext) {
        let (root, mut vcx) = open(cx, ActiveOverlay::zen_intro("alpha"));
        let enable = vcx.debug_bounds("zen-enable").unwrap();
        vcx.simulate_click(enable.center(), Modifiers::none());
        assert_eq!(
            root.read_with(&vcx, |f, _| f.events.clone()),
            [OverlayEvent::ZenResult {
                project: "alpha".into(),
                confirmed: true,
                dont_show_again: false
            }]
        );

        let slots = vec![Slot::free("review")];
        let (root, mut vcx) = open(cx, ActiveOverlay::review_confirm("T-1", "Fix it", slots));
        let load = vcx.debug_bounds("review-confirm-load").unwrap();
        vcx.simulate_click(load.center(), Modifiers::none());
        assert_eq!(
            root.read_with(&vcx, |f, _| f.events.clone()),
            [OverlayEvent::LoadReview {
                task_id: "T-1".into(),
                slot: "review".into()
            }]
        );
    }
}
