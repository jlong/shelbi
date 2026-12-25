//! Settings ▸ Keybindings on the Settings scaffold
//! (`docs:Plans/desktop-settings-redesign.md`, "Keybindings (Global)").
//!
//! ```text
//!  Global                                                              ⋯
//!  Keybindings                                            [Reset all]
//!
//!  [⌕ Search actions or shortcuts           ] [All contexts ⇅]   ← sticks
//!  ⚠ ⌘H won't reach Shelbi: macOS uses it for Hide Shelbi.          (callouts)
//!
//!  Global                                   Available throughout Shelbi
//!  ┌──────────────────────────────────────────────────────────────────┐
//!  │ Action ↑                                               Shortcuts │
//!  │ • Toggle sidebar                               [⌘B] [⌘\]   + ↺  │
//!  └──────────────────────────────────────────────────────────────────┘
//!  …one table per context, then App (built in, read-only)
//! ```
//!
//! One table per keymap context ([`shelbi_state::keymap::CONTEXTS`]), each a
//! section with the context's hint on its title row, then the app's fixed
//! shortcuts. A row is an action (a 6pt dot before it when customized) and
//! its chords as keycaps; clicking a keycap (or the row, for its first
//! chord) records a new chord for it. The + (another chord) and ↺ (back to
//! the built-in chords) are the row's hover actions. A held conflict is the
//! row's secondary line. The search and context row sticks under the top of
//! the main area once the header has scrolled away, the one sticky element
//! in Settings. "Open keys.yaml" is the header's ⋯ menu; Reset all is the
//! page's action.
//!
//! While capturing, a keystroke interceptor takes every key before the
//! window's own bindings and menus can (⌘ chords, Ctrl+P, Esc), so any chord
//! can be bound. A finished capture is written to `keys.yaml` as it is on
//! disk (`shelbi_state::keymap::edit`, comments kept) off the UI thread,
//! with the header's save indicator; once it lands, the page shows it and
//! [`KeybindingsEvent::Saved`] hands the window the merged keymaps, which it
//! takes for its keys and menus at once (other windows reread `keys.yaml`
//! when they come to the front, as for any edit to it). The state, the
//! filters and the capture rules are shared with the TUI
//! (`shelbi_app::settings::keybindings`); the tables, keycaps and callouts
//! are this client's.

use std::cell::Cell as StdCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    canvas, deferred, div, prelude::*, px, AnyElement, ClickEvent, Context, Div, Entity, EventEmitter, Focusable, MouseButton,
    MouseDownEvent, ScrollHandle, SharedString, Stateful, Subscription, Window,
};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use shelbi_app::settings::general::SaveStatus;
use shelbi_app::settings::keybindings::{self as shared, Change, Group, KeyOutcome, KeybindingsState, Row, Slot};
use shelbi_state::keymap::{Action, KeyChord, Keymaps, CONTEXTS};

use super::settings_ui::table::{self, Body, Cell, Column, Empty, Name, RowAction, TableEvent, TableState};
use super::settings_ui::{
    self as ui, callout, section, CalloutTone, SaveIndicator, PAGE_MAX_W, PAGE_PAD_X,
};
use crate::assets::{heroicon, icons};
use crate::elements::controls;
use crate::elements::placed::placed;
use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption};
use crate::keys::{chord_from_keystroke, keycap_keys, MAC};
use crate::menus::tree::{reserved_conflicts, ShortcutConflict};
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::{card, Theme};

/// The page's scroll (and its parts' debug selectors: `settings-keybindings-title`).
const PAGE: &str = "settings-keybindings";
/// The page's eyebrow: the bindings are the viewer's own, in every project.
const EYEBROW: &str = "Global";
const TITLE: &str = "Keybindings";
const SEARCH_PLACEHOLDER: &str = "Search actions or shortcuts";
const ALL_CONTEXTS: &str = "All contexts";
const RESET_ALL: &str = "Reset all";
const NOTHING_CUSTOMIZED: &str = "Nothing is customized";
const OPEN_KEYS: &str = "Open keys.yaml";
const APP_TITLE: &str = "App";
const APP_HINT: &str = "Built in, not set in keys.yaml";
const BUILT_IN: &str = "Built in";
const ADD_SHORTCUT: &str = "Add shortcut";
const RESET_TO_DEFAULT: &str = "Reset to default";
const NO_MATCH: &str = "No shortcuts match";
const NO_MATCH_HINT: &str = "Try another word or chord.";
const PRESS_KEYS: &str = "Press keys";

/// The tables' columns' keys and the App table's mode.
const ACTION_KEY: &str = "action";
const SHORTCUTS_KEY: &str = "shortcuts";
const APP: &str = "app";
/// The table drawn when nothing matches the search.
const EMPTY: &str = "empty";
/// The Shortcuts column: room for three chords' keycaps, or two and
/// "Press keys".
const SHORTCUTS_W: f32 = 240.0;
/// Between a row's keycaps (the chord recorder's).
const KEYCAP_GAP: f32 = 4.0;
/// The search row's height (a Base control) and the context Select's width.
const TOOLBAR_H: f32 = 32.0;
const CONTEXT_W: f32 = ui::control_w::SELECT;
/// Between the search and the context Select.
const TOOLBAR_GAP: f32 = 8.0;
/// The search row to the callouts under it, and between callouts.
const TOOLBAR_CALLOUT_GAP: f32 = 12.0;
/// Sections are 40 apart; the search row's block sits 32 above the first,
/// as the header does above a page's first section.
const TOOLBAR_SECTION_GAP: f32 = ui::HEADER_GAP;
/// The pinned search row's padding above and below, on the canvas.
const STICKY_PAD_Y: f32 = 12.0;
/// The ⋯ menu: 200 wide, 4 under its button.
const MENU_W: f32 = 200.0;
const MENU_GAP: f32 = 4.0;

/// What the page tells the settings view.
#[derive(Debug, Clone)]
pub enum KeybindingsEvent {
    /// `keys.yaml` was written, giving these merged keymaps: the window
    /// takes them at once.
    Saved(Box<Keymaps>),
    /// Esc in the empty search: hand the keys to the page itself.
    Leave,
}

/// What a callout under the search row offers.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fix {
    Nothing,
    /// Read `keys.yaml` again.
    Reread,
    /// The fix is in the file: Open keys.yaml.
    OpenFile,
    /// Write this change again.
    Resave(Change),
}

/// A read, write or open that failed: its first sentence, the error as the
/// detail, and what the callout offers.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Problem {
    message: String,
    detail: Option<String>,
    fix: Fix,
}

impl Problem {
    fn new(message: &str, detail: Option<String>, fix: Fix) -> Problem {
        Problem { message: message.to_string(), detail, fix }
    }

    /// A shared error line ("Couldn't read keys.yaml: {e}", "keys.yaml
    /// doesn't parse: {message}") as a callout: up to its first colon as
    /// the sentence, the rest as the detail.
    fn from_line(line: &str, fix: Fix) -> Problem {
        let (message, detail) = match line.split_once(": ") {
            Some((first, rest)) => (first.to_string(), Some(rest.to_string())),
            None => (line.to_string(), None),
        };
        let message = message.trim_end_matches('.').to_string() + ".";
        Problem { message, detail, fix }
    }
}

/// A `keys.yaml` binding macOS (or the desktop) takes first, as its
/// callout: it leads with the consequence and names the action by its
/// label.
fn reserved_message(conflict: &ShortcutConflict) -> (String, String) {
    let label = Action::all()
        .find(|a| a.mode() == conflict.mode && a.key_name() == conflict.action)
        .map_or_else(|| format!("{}.{}", conflict.mode, conflict.action), |a| a.label().to_string());
    (conflict.message(), format!("It's bound to {label}."))
}

/// The Keybindings page.
pub struct KeybindingsPage {
    state: KeybindingsState,
    search: Entity<InputState>,
    context: Entity<Select>,
    picker_open: bool,
    /// One table per context (by mode), the App table, and the no-match one.
    tables: HashMap<&'static str, Entity<TableState>>,
    save: Entity<SaveIndicator>,
    menu_open: bool,
    menu_anchor: style::Anchor,
    scroll: ScrollHandle,
    /// The search row's top in the page's content, as last painted: once
    /// the page scrolls past it the row pins to the top.
    toolbar_top: Rc<StdCell<Option<f32>>>,
    /// `keys.yaml` bindings macOS already owns.
    reserved: Vec<ShortcutConflict>,
    /// The last read or write that failed.
    problem: Option<Problem>,
    /// The last Open keys.yaml that failed.
    open_problem: Option<Problem>,
    _subscriptions: Vec<Subscription>,
}

impl KeybindingsPage {
    pub fn new(project: &str, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx));
        let context = cx.new(|cx| {
            let mut s = Select::new("keybindings-context", cx);
            let contexts = CONTEXTS.iter().map(|c| SelectOption::new(c.title)).collect();
            s.set_groups(
                vec![
                    SelectGroup::new(vec![SelectOption::new(ALL_CONTEXTS)]),
                    SelectGroup::new(contexts).rule_before(),
                ],
                cx,
            );
            s.set_search(Search::Never, "", cx);
            s.set_selected(Some(0), cx);
            s
        });
        let page = cx.entity().downgrade();
        let this_window = window.window_handle();
        let mut subscriptions = vec![
            cx.subscribe_in(&search, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event {
                    this.state.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            }),
            cx.subscribe(&context, |this, select, event: &SelectEvent, cx| match *event {
                SelectEvent::Picked(ix) => {
                    this.state.context = ix.checked_sub(1).and_then(|i| CONTEXTS.get(i)).map(|c| c.mode);
                    select.update(cx, |s, cx| s.set_selected(Some(ix), cx));
                    cx.notify();
                }
                SelectEvent::OpenChanged(open) => {
                    this.picker_open = open;
                    if open {
                        this.state.cancel();
                        this.menu_open = false;
                    }
                    cx.notify();
                }
            }),
            // Ahead of every binding and menu: a capture takes any chord.
            cx.intercept_keystrokes(move |event, window, cx| {
                if window.window_handle() != this_window {
                    return;
                }
                let Some(chord) = chord_from_keystroke(&event.keystroke) else {
                    return;
                };
                let taken = page
                    .update(cx, |page, cx| page.capture_key(chord, cx))
                    .unwrap_or(false);
                if taken {
                    cx.stop_propagation();
                }
            }),
        ];
        let mut tables = HashMap::new();
        let modes = CONTEXTS.iter().map(|c| c.mode).chain([APP, EMPTY]);
        for mode in modes {
            // `keybinding-sidebar-row-nav_up`, `keybinding-sidebar-add-nav_up`.
            let table = cx.new(|cx| TableState::new(format!("keybinding-{mode}"), cx));
            subscriptions.push(cx.subscribe(&table, move |this, _, event: &TableEvent, cx| {
                this.table_event(mode, event, cx)
            }));
            tables.insert(mode, table);
        }
        let mut page = KeybindingsPage {
            state: KeybindingsState::new(Some(project.to_string()), keycap_text),
            search,
            context,
            picker_open: false,
            tables,
            save: cx.new(SaveIndicator::new),
            menu_open: false,
            menu_anchor: Default::default(),
            scroll: ScrollHandle::new(),
            toolbar_top: Rc::new(StdCell::new(None)),
            reserved: Vec::new(),
            problem: None,
            open_problem: None,
            _subscriptions: subscriptions,
        };
        page.reserved = reserved_conflicts(page.state.keymaps());
        // A test's window never reads the real `~/.shelbi`.
        if !cfg!(test) {
            page.load(cx);
        }
        page
    }

    /// Read `keys.yaml` off the UI thread (after the shared loader's one-shot
    /// migrations, so the file is the one the TUI reads) and show it.
    pub fn load(&mut self, cx: &mut Context<Self>) {
        // `keys.yaml` is the viewer's own, so no project's bindings are read
        // here: the loader's migrations it runs first are the file's own.
        let read = cx.background_executor().spawn(async move { shared::read_keys(None) });
        cx.spawn(async move |this, cx| {
            let text = read.await;
            this.update(cx, |this, cx| {
                match text {
                    Ok(text) => this.show(text),
                    Err(e) => this.problem = Some(Problem::from_line(&e, Fix::Reread)),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Show `text` (a `keys.yaml`). One that doesn't parse is refused: the
    /// bindings on show (the window's) stay, and the page says why.
    fn show(&mut self, text: String) {
        self.problem = match self.state.load(text) {
            Ok(()) => None,
            Err(e) => Some(Problem::from_line(&e, Fix::OpenFile)),
        };
        self.reserved = reserved_conflicts(self.state.keymaps());
    }

    /// A key while capturing; whether it was the capture's.
    fn capture_key(&mut self, chord: KeyChord, cx: &mut Context<Self>) -> bool {
        let outcome = self.state.key(chord);
        self.settle(outcome, cx)
    }

    /// Whether a capture waits for a chord.
    pub fn capturing(&self) -> bool {
        self.state.capture().is_some()
    }

    /// Act on what a capture, reset or Reset all did; whether it was one.
    fn settle(&mut self, outcome: KeyOutcome, cx: &mut Context<Self>) -> bool {
        match outcome {
            KeyOutcome::Ignored => return false,
            KeyOutcome::Cancelled | KeyOutcome::Conflict | KeyOutcome::Waiting => {}
            KeyOutcome::Save(change) => self.write(change, cx),
            KeyOutcome::Failed(e) => self.problem = Some(Problem::from_line(&e, Fix::OpenFile)),
        }
        cx.notify();
        true
    }

    /// Write `change` to `keys.yaml` off the UI thread, the header saying
    /// so until it lands.
    fn write(&mut self, change: Change, cx: &mut Context<Self>) {
        self.set_save_status(SaveStatus::Saving, cx);
        // A test's window never writes the real `~/.shelbi`: it takes the
        // change as written onto the text on show.
        if cfg!(test) {
            let written = change
                .apply(self.state.text(), self.state.project())
                .map_err(|e| e.to_string());
            self.land(written, change, cx);
            return;
        }
        let project = self.state.project().map(str::to_string);
        let save = change.clone();
        let write = cx.background_executor().spawn(async move { save.save(project.as_deref()) });
        cx.spawn(async move |this, cx| {
            let written = write.await;
            this.update(cx, |this, cx| {
                this.land(written, change, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// A save landed: the page shows the file it wrote and the window takes
    /// its keymaps; a failed one leaves both as they were and offers to
    /// write it again.
    fn land(&mut self, written: Result<String, String>, change: Change, cx: &mut Context<Self>) {
        let wrote = written.is_ok();
        match self.state.saved(written) {
            Ok(()) => {
                self.problem = None;
                self.set_save_status(SaveStatus::Saved, cx);
                self.reserved = reserved_conflicts(self.state.keymaps());
                cx.emit(KeybindingsEvent::Saved(Box::new(self.state.keymaps().clone())));
            }
            // Written, but the file it left doesn't show.
            Err(e) if wrote => {
                self.set_save_status(SaveStatus::Failed(e.clone()), cx);
                self.problem = Some(Problem::from_line(&e, Fix::OpenFile));
            }
            Err(e) => {
                self.set_save_status(SaveStatus::Failed(e.clone()), cx);
                self.problem = Some(Problem::new("Couldn't save keys.yaml.", Some(e), Fix::Resave(change)));
            }
        }
    }

    fn set_save_status(&mut self, status: SaveStatus, cx: &mut Context<Self>) {
        self.save.update(cx, |s, cx| s.follow(&status, cx));
    }

    /// End an open capture (the page is leaving the screen).
    pub fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        if self.state.capture().is_some() || self.picker_open || self.menu_open {
            self.state.cancel();
            self.menu_open = false;
            self.context.update(cx, |s, cx| s.close(cx));
            cx.notify();
        }
    }

    fn start_capture(&mut self, action: Action, slot: Slot, cx: &mut Context<Self>) {
        self.menu_open = false;
        self.context.update(cx, |s, cx| s.close(cx));
        self.state.start_capture(action, slot);
        cx.notify();
    }

    /// What a context's table reported.
    fn table_event(&mut self, mode: &'static str, event: &TableEvent, cx: &mut Context<Self>) {
        let find = |id: &str| Action::all().find(|a| a.mode() == mode && a.key_name() == id);
        match event {
            // A row's click records a new chord for its first keycap.
            TableEvent::Open(id) => {
                if let Some(action) = find(id) {
                    let slot = self.state.row(action).shown().first().map_or(Slot::New, |(at, _)| Slot::Chord(*at));
                    self.start_capture(action, slot, cx);
                }
            }
            TableEvent::Action { row, action: "add" } => {
                if let Some(action) = find(row) {
                    self.start_capture(action, Slot::New, cx);
                }
            }
            TableEvent::Action { row, action: "reset" } => {
                if let Some(action) = find(row) {
                    let outcome = self.state.reset(action);
                    self.settle(outcome, cx);
                }
            }
            _ => {}
        }
    }

    fn reset_all(&mut self, cx: &mut Context<Self>) {
        let outcome = self.state.reset_all();
        self.settle(outcome, cx);
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Esc in the search: clear it, or, empty, leave it.
    fn escape_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.query.is_empty() {
            cx.emit(KeybindingsEvent::Leave);
        } else {
            self.clear_search(window, cx);
        }
        cx.notify();
    }

    /// Empty the search (every row shows again), leaving the keyboard where
    /// it is.
    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state.query.clear();
        self.search.update(cx, |s, cx| s.set_value("", window, cx));
        cx.notify();
    }

    /// Open `keys.yaml` in the default text editor, creating a commented stub
    /// first when there is none (an editor won't open a missing file).
    fn open_keys(&mut self, cx: &mut Context<Self>) {
        self.menu_open = false;
        let opened = cx.background_executor().spawn(async { open_keys_yaml() });
        cx.spawn(async move |this, cx| {
            let result = opened.await;
            this.update(cx, |this, cx| {
                this.open_problem = result.err();
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The header's ⋯ button and, while open, its menu: Open keys.yaml.
    fn render_menu(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let button = ui::menu_button("settings-keybindings-menu", self.menu_open, theme).on_click(cx.listener(
            |this, _: &ClickEvent, _, cx| {
                this.menu_open = !this.menu_open;
                this.state.cancel();
                cx.notify();
            },
        ));
        let menu = self.menu_open.then(|| {
            let item = style::menu_item("settings-open-keys", false, theme)
                .child(div().flex_1().min_w_0().truncate().child(OPEN_KEYS))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_keys(cx)));
            let panel = style::menu_panel("settings-keybindings-menu-panel", MENU_W, theme).child(item);
            deferred(
                placed(&self.menu_anchor, panel)
                    .gap(MENU_GAP)
                    .align_right()
                    .on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                        this.menu_open = false;
                        cx.notify();
                    })),
            )
            .with_priority(1)
        });
        div()
            .relative()
            .child(button)
            .child(style::anchor_probe(&self.menu_anchor))
            .children(menu)
            .into_any_element()
    }

    /// Reset all: the page's action, dimmed (with why) while nothing is
    /// customized.
    fn render_reset_all(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let content = || ButtonContent::label(RESET_ALL).left(icons::ARROW_UTURN_LEFT);
        if self.state.any_customized() {
            style::content_button("keybindings-reset-all", content(), ButtonKind::Secondary, ButtonSize::Small, false, theme)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_all(cx)))
                .into_any_element()
        } else {
            style::disabled_content_button("keybindings-reset-all", content(), ButtonKind::Secondary, ButtonSize::Small, theme)
                .tooltip(style::tooltip(NOTHING_CUSTOMIZED))
                .into_any_element()
        }
    }

    /// The search and the context Select.
    fn render_toolbar(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
        let empty = self.state.query.is_empty();
        let field = div()
            .debug_selector(|| "keybindings-search-field".into())
            .relative()
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .child(
                Input::new(&self.search)
                    .appearance(false)
                    .px(px(0.0))
                    .py(px(0.0))
                    .h_full()
                    .type_style(Type::Base),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .left_0()
                        .top_0()
                        .h_full()
                        .flex()
                        .items_center()
                        .text_color(theme.form_hint)
                        .child(SEARCH_PLACEHOLDER),
                )
            });
        let focus = self.search.read(cx).focus_handle(cx);
        let refocus = focus.clone();
        // The field treatment (Settings' text fields), the magnifying glass
        // leading and the clear button trailing while there's a query.
        let content = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_w_0()
            .h_full()
            .items_center()
            .gap(px(8.0))
            .child(heroicon(icons::MAGNIFYING_GLASS).size(px(16.0)).flex_none().text_color(theme.icon))
            .child(field)
            // The clear button keeps the keyboard in the field, for the
            // next search.
            .when(!empty, |d| {
                d.child(style::search_clear("keybindings-search-clear", theme).on_click(cx.listener(
                    move |this, _: &ClickEvent, window, cx| {
                        this.clear_search(window, cx);
                        window.focus(&refocus, cx);
                        cx.stop_propagation();
                    },
                )))
            });
        let search = div()
            .id("keybindings-search")
            .debug_selector(|| "keybindings-search".into())
            .flex()
            .flex_1()
            .min_w_0()
            .cursor_text()
            .child(controls::field(content, focused, theme).flex_1().min_w_0().w_full())
            .on_click(move |_, window, cx| window.focus(&focus, cx))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.escape_search(window, cx);
                cx.stop_propagation();
            }));
        let picker = div()
            .debug_selector(|| "keybindings-context".into())
            .flex_none()
            .w(px(CONTEXT_W))
            .child(self.context.clone());
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(TOOLBAR_GAP))
            .w_full()
            .h(px(TOOLBAR_H))
            .child(search)
            .child(picker)
    }

    /// The callouts under the search row: a failed read, write or open, and
    /// each binding macOS takes before Shelbi sees it.
    fn callouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        for (id, problem) in [("keybindings-error", &self.problem), ("keybindings-open-error", &self.open_problem)] {
            let Some(problem) = problem else { continue };
            let action = match &problem.fix {
                Fix::Nothing => None,
                Fix::Reread => Some(
                    style::button("keybindings-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.load(cx))),
                ),
                Fix::Resave(change) => {
                    let change = change.clone();
                    Some(
                        style::button("keybindings-retry", "Retry", ButtonKind::Secondary, ButtonSize::Small, false, theme)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.problem = None;
                                this.write(change.clone(), cx);
                                cx.notify();
                            })),
                    )
                }
                Fix::OpenFile => Some(
                    style::button("keybindings-error-open", OPEN_KEYS, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.open_keys(cx))),
                ),
            };
            let mut c = callout(id, CalloutTone::Error, problem.message.clone(), theme);
            if let Some(detail) = &problem.detail {
                c = c.detail(detail.clone());
            }
            if let Some(action) = action {
                c = c.action(action);
            }
            out.push(c.into_any_element());
        }
        for conflict in &self.reserved {
            let (message, detail) = reserved_message(conflict);
            let id = format!("settings-shortcut-conflict-{}-{}", conflict.mode, conflict.action);
            out.push(callout(id, CalloutTone::Warning, message, theme).detail(detail).into_any_element());
        }
        out
    }

    /// The search row's block: the row (or, pinned, the room it left) and
    /// the callouts under it. It measures where the row sits in the page,
    /// so the page knows when to pin it.
    fn render_toolbar_block(&self, pinned: bool, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let top = self.toolbar_top.clone();
        let scroll = self.scroll.clone();
        let probe = canvas(
            move |bounds, _, _| {
                let page = scroll.bounds();
                f32::from(bounds.origin.y - page.origin.y - scroll.offset().y)
            },
            move |_, y, window, cx| {
                let before = top.replace(Some(y));
                if before.is_none_or(|b| (b - y).abs() > 0.5) {
                    window.defer(cx, |window, _| window.refresh());
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        let slot = if pinned {
            div().h(px(TOOLBAR_H))
        } else {
            self.render_toolbar(theme, window, cx)
        };
        let callouts = self.callouts(theme, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(TOOLBAR_CALLOUT_GAP))
            // The page's sections are 40 apart; this block sits 32 above
            // the first.
            .mb(px(TOOLBAR_SECTION_GAP - ui::SECTION_GAP))
            .child(div().relative().w_full().child(slot).child(probe))
            .when(!callouts.is_empty(), |d| {
                d.child(
                    div()
                        .debug_selector(|| "keybindings-callouts".into())
                        .flex()
                        .flex_col()
                        .gap(px(ui::CALLOUT_GAP))
                        .children(callouts),
                )
            })
    }

    /// The search row pinned under the main area's top, on the canvas with
    /// a rule under it, lined up with the page's column.
    fn render_pinned(&self, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let opaque = theme.solid();
        div()
            .debug_selector(|| "keybindings-toolbar-pinned".into())
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .bg(opaque.canvas)
            .children(card::ground(theme))
            .occlude()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .justify_center()
                    .w_full()
                    .px(px(PAGE_PAD_X))
                    .py(px(STICKY_PAD_Y))
                    .child(div().w_full().max_w(px(PAGE_MAX_W)).child(self.render_toolbar(theme, window, cx))),
            )
            .child(div().h(px(1.0)).w_full().bg(theme.divider))
    }

    /// Context `group`'s section: its title, its hint on the title row, and
    /// its table.
    fn render_group(&self, group: &Group, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let context = group.context;
        let capture = self.state.capture();
        let rows = group
            .rows
            .iter()
            .map(|row| self.table_row(row, capture.filter(|c| c.action == row.action), theme, cx))
            .collect();
        section(format!("keybindings-group-{}", context.mode), theme)
            .title(context.title)
            .action(hint(context.hint, theme))
            .child(table::Table::new(&self.tables[context.mode], columns()).rows(rows))
            .into_any_element()
    }

    /// One action's row: its label (a dot when customized, the held
    /// conflict as its secondary line) and its keycaps.
    fn table_row(
        &self,
        row: &Row,
        capture: Option<shared::Capture>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> table::Row {
        let action = row.action;
        let id = format!("keybinding-{}-{}", action.mode(), action.key_name());
        let conflict = capture.and_then(|_| self.state.conflict());
        let capturing = |slot: Slot| capture.is_some_and(|c| c.slot == slot);

        let mut caps: Vec<AnyElement> = Vec::new();
        let mut summary: Vec<String> = Vec::new();
        for (at, chord) in row.shown() {
            let slot = Slot::Chord(at);
            let recording = capturing(slot);
            summary.push(if recording { PRESS_KEYS.to_string() } else { chord_label(&chord) });
            caps.push(
                keycap(format!("{id}-key-{at}"), Some(keycap_keys(&chord)), recording, theme)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_capture(action, slot, cx);
                    }))
                    .into_any_element(),
            );
        }
        if capturing(Slot::New) {
            summary.push(PRESS_KEYS.to_string());
            caps.push(keycap(format!("{id}-key-new"), None, true, theme).into_any_element());
        } else if row.chords.is_empty() {
            // An unbound action still offers a keycap to bind it.
            caps.push(
                keycap(format!("{id}-key-new"), None, false, theme)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.start_capture(action, Slot::New, cx);
                    }))
                    .into_any_element(),
            );
        }
        let keys = div()
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(KEYCAP_GAP))
            .children(caps)
            .when(conflict.is_some(), |d| {
                d.child(div().absolute().size_0().debug_selector(|| "keybindings-conflict".into()))
            });
        let summary = if summary.is_empty() { table::NONE.to_string() } else { summary.join(", ") };

        let mut name = Name::new(row.label).dot(row.customized);
        if let Some(c) = conflict {
            name = name.error(self.state.conflict_message(&c));
        }
        let mut actions = vec![RowAction::new(
            "add",
            icons::PLUS,
            ADD_SHORTCUT,
            table::action_label("Add shortcut for", row.label),
        )];
        if row.customized {
            actions.push(RowAction::new(
                "reset",
                icons::ARROW_UTURN_LEFT,
                RESET_TO_DEFAULT,
                table::action_label("Reset", row.label),
            ));
        }
        table::Row::new(
            action.key_name(),
            vec![Cell::Name(name), Cell::Element { element: keys.into_any_element(), text: summary.into() }],
        )
        .actions(actions)
    }

    /// The app's fixed shortcuts, read-only: built in, not in `keys.yaml`
    /// (its stub lists them). Shown under every context and while the
    /// search matches one; their keycaps take no click.
    fn render_app_shortcuts(&self, shortcuts: &[crate::keys::AppShortcut], theme: &Theme) -> AnyElement {
        let rows = shortcuts
            .iter()
            .enumerate()
            .map(|(ix, s)| {
                table::Row::new(
                    ix.to_string(),
                    vec![
                        Cell::Name(Name::new(s.label).badge(BUILT_IN)),
                        Cell::Keys(vec![shortcut_label(&s.keys).into()]),
                    ],
                )
                .inert()
            })
            .collect();
        section("keybindings-group-app", theme)
            .title(APP_TITLE)
            .action(hint(APP_HINT, theme))
            .child(table::Table::new(&self.tables[APP], columns()).rows(rows))
            .into_any_element()
    }

    /// The search matched nothing: the table frame with the empty state.
    fn render_no_match(&self) -> AnyElement {
        div()
            .debug_selector(|| "keybindings-no-match".into())
            .child(table::Table::new(&self.tables[EMPTY], columns()).body(Body::Empty(Empty {
                icon: icons::MAGNIFYING_GLASS,
                title: NO_MATCH.into(),
                hint: NO_MATCH_HINT.into(),
                action: None,
            })))
            .into_any_element()
    }
}

impl EventEmitter<KeybindingsEvent> for KeybindingsPage {}

impl Render for KeybindingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let groups = self.state.groups();
        // The app's fixed chords, under "All contexts" only.
        let app = if self.state.context.is_none() {
            matching_app_shortcuts(&self.state.query)
        } else {
            Vec::new()
        };
        // Pinned once the page has scrolled the row up to where the pinned
        // one sits, so it hands over without a jump.
        let scrolled = -f32::from(self.scroll.offset().y);
        let pinned = self.toolbar_top.get().is_some_and(|top| top > 0.0 && scrolled > top - STICKY_PAD_Y);

        let mut page = ui::page(PAGE, EYEBROW, TITLE, &theme)
            .action(self.render_reset_all(&theme, cx))
            .save_indicator(self.save.clone())
            .menu(self.render_menu(&theme, cx))
            .track_scroll(&self.scroll)
            .child(self.render_toolbar_block(pinned, &theme, window, cx));
        for group in &groups {
            page = page.child(self.render_group(group, &theme, cx));
        }
        if !app.is_empty() {
            page = page.child(self.render_app_shortcuts(&app, &theme));
        }
        if groups.is_empty() && app.is_empty() {
            page = page.child(self.render_no_match());
        }
        div()
            .id("keybindings")
            .debug_selector(|| "keybindings".into())
            .relative()
            .size_full()
            // A click off the keycaps ends a capture.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.state.capture().is_some() {
                        this.state.cancel();
                        cx.notify();
                    }
                }),
            )
            .child(page)
            .when(pinned, |d| d.child(self.render_pinned(&theme, window, cx)))
    }
}

/// The tables' columns: the action (sortable), then its shortcuts,
/// right-aligned.
fn columns() -> Vec<Column> {
    vec![
        Column::name(ACTION_KEY, "Action").sortable(),
        Column::fixed(SHORTCUTS_KEY, "Shortcuts", SHORTCUTS_W).right().wraps_as_control(),
    ]
}

/// A context's hint, right on its section's title row: `Small`, `muted`.
fn hint(text: &'static str, theme: &Theme) -> Div {
    div().type_style(Type::Small).text_color(theme.muted).whitespace_nowrap().child(text)
}

/// A chord's keycap (the chord recorder's): 24 tall, at least 32 wide, its
/// keys in `XSmallMedium` `muted`; "None" for an unbound action. Recording,
/// it reads "Press keys" and wears the focus ring.
fn keycap(id: String, keys: Option<Vec<String>>, recording: bool, theme: &Theme) -> Stateful<Div> {
    let selector = id.clone();
    let label = if recording {
        div().child(PRESS_KEYS).into_any_element()
    } else {
        match keys {
            Some(keys) => style::keycap_label(keys, theme)
                .type_style(Type::XSmallMedium)
                .text_color(theme.muted)
                .into_any_element(),
            None => div().child(table::NONE).into_any_element(),
        }
    };
    div()
        .id(SharedString::from(id))
        .debug_selector(move || selector)
        .relative()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .h(px(table::KEYCAP_H))
        .min_w(px(table::KEYCAP_MIN_W))
        .px(px(8.0))
        .rounded(px(4.0))
        .bg(theme.keycap)
        .shadow(vec![gpui::BoxShadow::new(px(0.0), px(1.0), theme.button_keycap_edge)])
        .type_style(Type::XSmallMedium)
        .text_color(theme.muted)
        .whitespace_nowrap()
        .cursor_pointer()
        // Keep a click on a keycap from ending the capture it starts.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(label)
        .when(recording, |d| d.children(style::focus_bands(4.0, theme)))
}

/// A chord as its keycap spells it (`⌃P`), for the shared search and the
/// conflict line.
fn keycap_text(chord: &KeyChord) -> String {
    keycap_keys(chord).concat()
}

/// A chord as one label (a read-only keycap, a narrow table's line): `⌃P`
/// on the Mac, `Ctrl+P` elsewhere.
fn chord_label(chord: &KeyChord) -> String {
    keycap_keys(chord).join(if MAC { "" } else { "+" })
}

/// A fixed shortcut's keys as one label ([`chord_label`], or `⌘⌘`).
fn shortcut_label(keys: &crate::keys::ShortcutKeys) -> String {
    keys.chord().map_or_else(|| crate::keys::DOUBLE_COMMAND.to_string(), chord_label)
}

/// Open `keys.yaml` in a text editor. A missing file is created first as the
/// shared stub plus this platform's list of the app's fixed shortcuts
/// ([`crate::keys::keys_stub_shortcuts`]): comments only, binding nothing.
fn open_keys_yaml() -> Result<(), Problem> {
    let path = shared::keys_yaml_path().ok_or_else(|| Problem::new("No Shelbi home directory.", None, Fix::Nothing))?;
    let create = |e: String| Problem::new("Couldn't create keys.yaml.", Some(e), Fix::Nothing);
    if !path.exists() {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| create(e.to_string()))?;
        }
        let stub = format!("{}{}", shared::KEYS_STUB, crate::keys::keys_stub_shortcuts());
        std::fs::write(&path, stub).map_err(|e| create(e.to_string()))?;
    }
    crate::platform::os::open_text(&path)
        .map_err(|e| Problem::new("Couldn't open keys.yaml in a text editor.", Some(e.to_string()), Fix::Nothing))
}

/// The app's fixed shortcuts ([`crate::keys::app_shortcuts`]) the search
/// `query` matches (by label or keycap), all of them for an empty one.
fn matching_app_shortcuts(query: &str) -> Vec<crate::keys::AppShortcut> {
    let query = query.trim().to_lowercase();
    crate::keys::app_shortcuts()
        .into_iter()
        .filter(|s| {
            query.is_empty()
                || s.label.to_lowercase().contains(&query)
                || s.keys.chord().map_or_else(|| shortcut_label(&s.keys), keycap_text).to_lowercase().contains(&query)
        })
        .collect()
}

#[cfg(feature = "visual-check")]
impl KeybindingsPage {
    /// Open a capture (`--visual-figma`'s capture states).
    pub(crate) fn offscreen_capture(&mut self, action: Action, slot: Slot, cx: &mut Context<Self>) {
        self.start_capture(action, slot, cx);
    }

    /// Press `chord` into the open capture.
    pub(crate) fn offscreen_key(&mut self, chord: &str, cx: &mut Context<Self>) {
        if let Ok(chord) = KeyChord::parse(chord) {
            self.capture_key(chord, cx);
        }
    }

    /// Type `query` into the search.
    pub(crate) fn offscreen_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_value(query.to_string(), window, cx));
        self.state.query = query.to_string();
        cx.notify();
    }

    /// Open the context picker.
    pub(crate) fn offscreen_open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.context.update(cx, |s, cx| s.open(window, cx));
        cx.notify();
    }

    /// Open the header's ⋯ menu.
    pub(crate) fn offscreen_open_menu(&mut self, cx: &mut Context<Self>) {
        self.menu_open = true;
        cx.notify();
    }

    /// Scroll the page down by `y` points (the pinned search row).
    pub(crate) fn offscreen_scroll(&mut self, y: f32, cx: &mut Context<Self>) {
        self.scroll.set_offset(gpui::point(px(0.0), px(-y)));
        cx.notify();
    }

    /// Show `text` as `keys.yaml`, without writing it.
    pub(crate) fn offscreen_show(&mut self, text: &str, cx: &mut Context<Self>) {
        self.show(text.to_string());
        cx.notify();
    }

    /// Show the save indicator's "Saved".
    pub(crate) fn offscreen_saved(&mut self, cx: &mut Context<Self>) {
        self.set_save_status(SaveStatus::Saving, cx);
        self.set_save_status(SaveStatus::Saved, cx);
    }
}

#[cfg(test)]
impl KeybindingsPage {
    pub(crate) fn state(&self) -> &KeybindingsState {
        &self.state
    }

    pub(crate) fn picker_open(&self) -> bool {
        self.picker_open
    }

    /// Whether the search field has the keyboard.
    pub(crate) fn search_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.search.read(cx).focus_handle(cx).is_focused(window)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shared_error_line_becomes_a_sentence_and_its_detail() {
        let p = Problem::from_line("Couldn't read keys.yaml: permission denied", Fix::Reread);
        assert_eq!(p.message, "Couldn't read keys.yaml.");
        assert_eq!(p.detail.as_deref(), Some("permission denied"));
        let p = Problem::from_line("keys.yaml doesn't parse: line 3: bad indent", Fix::OpenFile);
        assert_eq!(p.message, "keys.yaml doesn't parse.");
        assert_eq!(p.detail.as_deref(), Some("line 3: bad indent"), "only the first colon splits");
        let p = Problem::from_line("keys.yaml has `sidebar` that isn't a mapping", Fix::OpenFile);
        assert_eq!(p.message, "keys.yaml has `sidebar` that isn't a mapping.");
        assert_eq!(p.detail, None);
    }

    #[test]
    fn a_reserved_chord_leads_with_the_consequence_and_names_the_action() {
        let conflict = ShortcutConflict {
            mode: "global",
            action: "open_palette",
            chord: "⌘H".into(),
            reserved_by: "Hide Shelbi",
        };
        let (message, detail) = reserved_message(&conflict);
        let owner = if MAC { "macOS" } else { "the desktop" };
        assert_eq!(message, format!("⌘H won't reach Shelbi: {owner} uses it for Hide Shelbi."));
        let label = Action::all().find(|a| a.key_name() == "open_palette" && a.mode() == "global").unwrap().label();
        assert_eq!(detail, format!("It's bound to {label}."));
    }

    #[test]
    fn only_the_action_column_sorts() {
        let sortable: Vec<&str> = columns().iter().filter(|c| c.sortable).map(|c| c.heading).collect();
        assert_eq!(sortable, ["Action"]);
        assert_eq!(columns()[1].align, table::Align::Right, "keycaps sit right");
    }
}
