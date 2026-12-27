//! The view's two dropdowns: what the changes are compared with, in the
//! header, and which commits show, over the file list. Each is a [`Select`]
//! drawn as a header's button, its rows the shared picker's
//! ([`DiffState::base_items`](super::DiffState::base_items),
//! [`DiffState::commit_items`](super::DiffState::commit_items)).
//!
//! A key (`g b`, `c`) or a command opens the shared state's picker; the view
//! takes it out of the palette and opens the dropdown instead, so a click and
//! the keyboard get the same menu. The menu's search has the keyboard while it
//! is open, and the diff has it back however the menu closes.

use gpui::{prelude::*, Context, Entity, FocusHandle, SharedString, Subscription, Window};
use shelbi_app::diff::palette::{typed_base, PaletteItem, PaletteMode, PaletteTarget};

use super::{DiffEffect, DiffView};
use crate::elements::select::{Search, Select, SelectEvent, SelectGroup, SelectOption, TypedPick};

/// The least of a dropdown's button in a narrow pane: the start of its label
/// and the arrow, as the Issues header's chips.
const MIN_W: f32 = 44.0;
/// The least of a menu's width: a branch's or a commit's name, mostly whole.
const MENU_W: f32 = 340.0;

/// One of the dropdowns.
pub(super) struct Picker {
    pub(super) select: Entity<Select>,
    /// The button's label, as last set.
    label: String,
    /// The rows, as last set.
    rows: Vec<PaletteItem>,
    _events: [Subscription; 2],
}

impl Picker {
    fn new(which: PaletteMode, id: &'static str, search: &'static str, home: &FocusHandle, cx: &mut Context<DiffView>) -> Self {
        let select = cx.new(|cx| {
            let mut s = Select::new(id, cx);
            s.set_header(MIN_W, cx);
            s.set_home(home.clone(), cx);
            s.set_menu_width(MENU_W, cx);
            s.set_search(Search::Always, search, cx);
            s.set_placeholder("…", cx);
            s
        });
        let events = cx.subscribe(&select, move |this, _, event: &SelectEvent, cx| match event {
            SelectEvent::OpenChanged(true) => this.menu_opened(which, cx),
            SelectEvent::OpenChanged(false) => cx.notify(),
            SelectEvent::Picked(ix) => {
                let row = this.menus.of(which).rows.iter().filter(|r| r.target != PaletteTarget::Nothing).nth(*ix);
                if let Some(target) = row.map(|r| r.target.clone()) {
                    this.menu_picked(target, cx);
                }
            }
        });
        let typed = cx.subscribe(&select, |this, _, TypedPick(name): &TypedPick, cx| {
            this.menu_picked(PaletteTarget::Base(name.clone()), cx);
        });
        Picker { select, label: String::new(), rows: Vec::new(), _events: [events, typed] }
    }

    fn set_label(&mut self, label: String, cx: &mut Context<DiffView>) {
        if self.label != label {
            self.select.update(cx, |s, cx| s.set_value(Some(SelectOption::new(label.clone())), cx));
            self.label = label;
        }
    }

    /// List `rows`. One that only says something goes under the rest.
    fn set_rows(&mut self, rows: Vec<PaletteItem>, cx: &mut Context<DiffView>) {
        if self.rows == rows {
            return;
        }
        let (notes, options): (Vec<_>, Vec<_>) = rows.iter().partition(|r| r.target == PaletteTarget::Nothing);
        let current = options.iter().position(|r| r.marked);
        let note = notes.first().map(|r| SharedString::from(r.label.clone()));
        let options = options.into_iter().map(option).collect();
        self.select.update(cx, |s, cx| {
            s.set_groups(vec![SelectGroup::new(options)], cx);
            s.set_selected(current, cx);
            s.set_note(note, cx);
        });
        self.rows = rows;
    }
}

fn option(row: &PaletteItem) -> SelectOption {
    let option = SelectOption::new(row.label.clone());
    if row.detail.is_empty() {
        option
    } else {
        option.detail(row.detail.clone())
    }
}

/// Both of them.
pub(super) struct Menus {
    pub(super) bases: Picker,
    pub(super) commits: Picker,
}

impl Menus {
    /// Closing either gives the keyboard to `home`.
    pub(super) fn new(home: &FocusHandle, cx: &mut Context<DiffView>) -> Self {
        let bases = Picker::new(PaletteMode::Bases, "diff-base", "Search or type a ref", home, cx);
        bases.select.update(cx, |s, cx| s.set_typed(|name| option(&typed_base(name)), cx));
        let commits = Picker::new(PaletteMode::Commits, "diff-commits", "Search commits", home, cx);
        Menus { bases, commits }
    }

    fn of(&mut self, which: PaletteMode) -> &mut Picker {
        match which {
            PaletteMode::Commits => &mut self.commits,
            _ => &mut self.bases,
        }
    }

    fn selects(&self) -> [&Entity<Select>; 2] {
        [&self.bases.select, &self.commits.select]
    }

    /// Whether the keyboard is in one of them.
    pub(super) fn have_keys(&self, window: &Window, cx: &gpui::App) -> bool {
        self.selects().into_iter().any(|s| s.read(cx).has_keys(window, cx))
    }
}

impl DiffView {
    /// Open the dropdown for the picker a key or a command just opened.
    pub(super) fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(which) = self.session.state_mut().take_picker() else { return };
        let select = self.menus.of(which).select.clone();
        select.update(cx, |s, cx| s.open(window, cx));
    }

    /// A menu opened: its rows as they are now, the current one lit. The
    /// branches are read again, so one made since shows.
    fn menu_opened(&mut self, which: PaletteMode, cx: &mut Context<Self>) {
        if which == PaletteMode::Bases {
            let effects = self.session.state_mut().list_branches();
            let effects = self.session.carry_out(effects);
            self.client_effects(effects, cx);
        }
        self.fill_menu(which, cx);
        self.menus.of(which).select.update(cx, |s, cx| s.light_selected(cx));
        cx.notify();
    }

    fn fill_menu(&mut self, which: PaletteMode, cx: &mut Context<Self>) {
        let state = self.state();
        let rows = match which {
            PaletteMode::Commits => {
                let mut rows = state.commit_items();
                for row in &mut rows {
                    row.marked = matches!(&row.target, PaletteTarget::Scope(s) if *s == state.changeset().scope);
                }
                rows
            }
            _ => {
                let mut rows = state.base_items();
                for row in &mut rows {
                    if matches!(&row.target, PaletteTarget::Base(name) if state.base().is_default(name)) {
                        row.detail = "default".to_string();
                    }
                }
                rows
            }
        };
        self.menus.of(which).set_rows(rows, cx);
    }

    fn menu_picked(&mut self, target: PaletteTarget, cx: &mut Context<Self>) {
        let state = self.session.state_mut();
        let effects: Vec<DiffEffect> = match target {
            PaletteTarget::Base(name) => state.choose_base(&name),
            PaletteTarget::Scope(scope) => state.choose_scope(scope),
            _ => return,
        };
        let effects = self.session.carry_out(effects);
        self.client_effects(effects, cx);
        self.after_change();
        cx.notify();
    }

    /// Both dropdowns as the state has them, before a frame: the labels, an
    /// open one's rows, and one closed whose keyboard went elsewhere.
    pub(super) fn sync_menus(&mut self, window: &Window, cx: &mut Context<Self>) {
        let base = self.state().base_header();
        if !base.branch.is_empty() {
            self.menus.bases.set_label(base.label(), cx);
        }
        self.menus.bases.select.update(cx, |s, cx| s.set_busy(base.reading, cx));
        let commits = format!("Commits: {}", self.state().scope_label());
        self.menus.commits.set_label(commits, cx);
        for which in [PaletteMode::Bases, PaletteMode::Commits] {
            let select = self.menus.of(which).select.clone();
            if !select.read(cx).is_open() {
                continue;
            }
            if select.read(cx).has_keys(window, cx) {
                self.fill_menu(which, cx);
            } else {
                select.update(cx, |s, cx| s.close(cx));
            }
        }
    }
}
