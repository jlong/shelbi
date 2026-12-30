//! The palette's menus: a list of choices the palette opens on in place of
//! the commands, with submenus (`Plans/split-panes.md`, section 4.1).
//!
//! A [`Menu`] is a title, rows and what Esc does at its top. A row runs a
//! [`MenuAction`], or opens a submenu ([`MenuTarget::Submenu`]), which the
//! palette pushes onto a stack: the breadcrumb names every level
//! ("New pane › Runner"). A row can be dimmed with the reason it can't run
//! ([`MenuRow::disabled`]); picking it shows the reason and keeps the menu
//! open. Typing filters the current level only.
//!
//! The keys ([`MenuStack::key`]): ↑/↓ move, Return (or a click) picks, → or
//! Tab open the selected row's submenu, ← or Backspace on an empty query go
//! back one level, and Esc goes back one level, or at the top runs the
//! menu's [`Menu::on_cancel`] (the load menu's Shell). A click outside the
//! palette runs it too ([`super::palette::Palette::cancel`]).
//!
//! The menu is toolkit-free: [`MenuView`] is what both clients draw, with
//! their existing palette pieces.

use shelbi_state::keymap::{Key, KeyChord, Mods, PaletteAction};

use super::{is_bare, typed_char};
use crate::panes::sim_menu::SimChoice;
use crate::panes::LaunchKind;

/// What a menu row does when it is picked. The palette hands it to the host
/// ([`super::palette::PaletteStep::Pick`]), which closes the palette and
/// carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    /// Load the pane the load menu was opened for with this.
    LoadPane(LaunchKind),
    /// Show a simulator in the pane the load menu was opened for, starting
    /// one first when it is a device's row.
    OpenSimulator(SimChoice),
    /// Stop this simulator (Simulators…' Stop).
    StopSimulator(crate::sim_remote::SimRef),
    /// Set simulator `id`'s text size (its pane's Text Size…).
    SimTextSize { id: String, size: shelbi_proto::sim::SimTextSize },
}

/// What Esc at a menu's top level (or a click outside the palette) does,
/// and the footer's word for it ("shell").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuCancel {
    pub label: String,
    pub action: MenuAction,
}

/// A menu: its title (a breadcrumb crumb), a dimmed context beside the
/// breadcrumb (the load menu's directory), its rows, and what Esc does at its
/// top. A submenu's own `on_cancel` is never used: Esc there goes back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Menu {
    pub title: String,
    pub context: Option<String>,
    pub rows: Vec<MenuRow>,
    /// `None`: Esc at the top closes the palette.
    pub on_cancel: Option<MenuCancel>,
}

/// One choice: its label, a dimmed detail at its right ("zsh", "Neovim",
/// "not installed"), and what it does. `disabled` is the reason it can't run
/// right now: the row is dimmed, and picking it shows the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    pub label: String,
    pub detail: Option<String>,
    pub disabled: Option<String>,
    pub target: MenuTarget,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuTarget {
    Action(MenuAction),
    Submenu(Menu),
}

impl MenuRow {
    /// A row that runs `action`.
    pub fn action(label: impl Into<String>, action: MenuAction) -> Self {
        Self { label: label.into(), detail: None, disabled: None, target: MenuTarget::Action(action) }
    }

    /// A row that opens `menu`.
    pub fn submenu(label: impl Into<String>, menu: Menu) -> Self {
        Self { label: label.into(), detail: None, disabled: None, target: MenuTarget::Submenu(menu) }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    /// Dim the row; picking it shows `reason`.
    pub fn disabled(mut self, reason: impl Into<String>) -> Self {
        self.disabled = Some(reason.into());
        self
    }

    pub fn is_submenu(&self) -> bool {
        matches!(self.target, MenuTarget::Submenu(_))
    }
}

/// A key in the footer's hints. Each client spells it its own way (the
/// desktop's `↵`, the TUI's `enter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HintKey {
    Enter,
    Right,
    Left,
    Esc,
}

/// One footer hint: a key and what it does ("open", "submenu", "shell").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuHint {
    pub key: HintKey,
    pub label: String,
}

/// A row as the clients draw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRowView {
    pub label: String,
    pub detail: Option<String>,
    /// It opens a submenu: the row ends in `›`.
    pub submenu: bool,
    /// Dimmed: it can't run right now.
    pub disabled: bool,
}

/// What both clients draw while a menu is open: the breadcrumb (with the
/// context at its right) in the filter row, the current level's filtered
/// rows, and a footer of hints (or, after a dimmed row was picked, its
/// reason in their place).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuView {
    /// Every level's title, outermost first: `["New pane", "Runner"]`.
    pub crumbs: Vec<String>,
    pub context: Option<String>,
    /// What's typed at this level.
    pub query: String,
    pub rows: Vec<MenuRowView>,
    /// The selected row, an index into `rows`; `None` when none match.
    pub selected: Option<usize>,
    /// Why the dimmed row just picked can't run.
    pub notice: Option<String>,
    pub hints: Vec<MenuHint>,
}

impl MenuView {
    /// The breadcrumb as one line: `New pane › Runner`.
    pub fn breadcrumb(&self) -> String {
        self.crumbs.join(" › ")
    }

    /// What the rows' band says when nothing matches the query.
    pub fn empty_label(&self) -> &'static str {
        if self.query.trim().is_empty() {
            "Nothing to choose here"
        } else {
            "No matches"
        }
    }
}

/// What a key or click on an open menu came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuStep {
    /// The menu stays open (moved, filtered, went in or back a level).
    Stay,
    /// Close the palette (Esc at the top of a menu with no `on_cancel`).
    Close,
    /// Close the palette and carry this out.
    Pick(MenuAction),
}

/// One open level: its menu, what's typed, and the selection among its
/// filtered rows.
#[derive(Debug, Clone)]
struct Level {
    menu: Menu,
    query: String,
    selected: usize,
}

impl Level {
    fn new(menu: Menu) -> Self {
        Self { menu, query: String::new(), selected: 0 }
    }

    /// The rows the query matches, as indices into `menu.rows`: every row,
    /// in order, for a blank query; else the fuzzy matches on the label,
    /// best first (ties keep the menu's order).
    fn visible(&self) -> Vec<usize> {
        if self.query.trim().is_empty() {
            return (0..self.menu.rows.len()).collect();
        }
        let mut scorer = shelbi_palette::Scorer::new(&self.query);
        let mut hits: Vec<(usize, u16)> = self
            .menu
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| scorer.score(&row.label).map(|s| (i, s)))
            .collect();
        hits.sort_by_key(|h| std::cmp::Reverse(h.1));
        hits.into_iter().map(|(i, _)| i).collect()
    }

    /// The selected row (an index into `menu.rows`), clamped to the rows
    /// that match.
    fn selected_row(&self) -> Option<usize> {
        let visible = self.visible();
        visible.get(self.selected.min(visible.len().saturating_sub(1))).copied()
    }
}

/// The open menu and its submenus, innermost last. The palette holds one
/// while a menu is open ([`super::palette::Palette::open_menu`]).
#[derive(Debug, Clone)]
pub struct MenuStack {
    levels: Vec<Level>,
    notice: Option<String>,
}

impl MenuStack {
    pub fn new(menu: Menu) -> Self {
        Self { levels: vec![Level::new(menu)], notice: None }
    }

    /// How many levels are open (1 at the top).
    pub fn depth(&self) -> usize {
        self.levels.len()
    }

    fn top(&self) -> &Level {
        self.levels.last().expect("a menu stack always has its root")
    }

    fn top_mut(&mut self) -> &mut Level {
        self.levels.last_mut().expect("a menu stack always has its root")
    }

    /// What the clients draw.
    pub fn view(&self) -> MenuView {
        let level = self.top();
        let visible = level.visible();
        let rows: Vec<MenuRowView> = visible
            .iter()
            .map(|&i| {
                let row = &level.menu.rows[i];
                MenuRowView {
                    label: row.label.clone(),
                    detail: row.detail.clone(),
                    submenu: row.is_submenu(),
                    disabled: row.disabled.is_some(),
                }
            })
            .collect();
        let selected = (!rows.is_empty()).then(|| level.selected.min(rows.len() - 1));
        MenuView {
            crumbs: self.levels.iter().map(|l| l.menu.title.clone()).collect(),
            context: self.levels[0].menu.context.clone(),
            query: level.query.clone(),
            selected,
            notice: self.notice.clone(),
            hints: self.hints(&rows),
            rows,
        }
    }

    /// The footer's hints for the current level.
    fn hints(&self, rows: &[MenuRowView]) -> Vec<MenuHint> {
        let hint = |key, label: &str| MenuHint { key, label: label.to_string() };
        let mut out = vec![hint(HintKey::Enter, "open")];
        if self.depth() > 1 {
            out.push(hint(HintKey::Left, "back"));
            out.push(hint(HintKey::Esc, "back"));
            return out;
        }
        if rows.iter().any(|r| r.submenu) {
            out.push(hint(HintKey::Right, "submenu"));
        }
        let esc = self.levels[0].menu.on_cancel.as_ref().map_or("close", |c| c.label.as_str());
        out.push(hint(HintKey::Esc, esc));
        out
    }

    /// Feed one key. `action` is the palette binding the host resolved
    /// (`keys.yaml`'s palette mode), as for the commands.
    pub fn key(&mut self, chord: KeyChord, action: Option<PaletteAction>) -> MenuStep {
        // A notice lasts until the next key.
        self.notice = None;
        if is_bare(&chord, Key::Right) || is_bare(&chord, Key::Tab) {
            return self.enter_selected();
        }
        if is_bare(&chord, Key::Left) {
            if self.top().query.is_empty() {
                self.back();
            }
            return MenuStep::Stay;
        }
        if chord.code == Key::BackTab || (chord.code == Key::Tab && chord.mods == Mods::SHIFT) {
            return MenuStep::Stay;
        }
        // Space always types, as in the commands.
        if chord.code == Key::Char(' ') && (chord.mods.is_empty() || chord.mods == Mods::SHIFT) {
            self.type_char(' ');
            return MenuStep::Stay;
        }
        match action {
            Some(PaletteAction::Close) => self.escape(),
            Some(PaletteAction::Activate) => match self.top().selected_row() {
                Some(row) => self.pick(row),
                None => MenuStep::Stay,
            },
            Some(PaletteAction::NavUp) => {
                let level = self.top_mut();
                level.selected = level.selected.saturating_sub(1);
                MenuStep::Stay
            }
            Some(PaletteAction::NavDown) => {
                let count = self.top().visible().len();
                let level = self.top_mut();
                if level.selected + 1 < count {
                    level.selected += 1;
                }
                MenuStep::Stay
            }
            Some(PaletteAction::Backspace) => {
                if self.top().query.is_empty() {
                    self.back();
                } else {
                    let level = self.top_mut();
                    level.query.pop();
                    level.selected = 0;
                }
                MenuStep::Stay
            }
            None => {
                if let Some(c) = typed_char(&chord) {
                    self.type_char(c);
                }
                MenuStep::Stay
            }
        }
    }

    /// Esc: back one level, or at the top the menu's cancel (closing the
    /// palette when it has none).
    pub fn escape(&mut self) -> MenuStep {
        if self.back() {
            return MenuStep::Stay;
        }
        self.cancel()
    }

    /// The whole menu was dismissed (a click outside the palette): its
    /// cancel at any depth.
    pub fn cancel(&mut self) -> MenuStep {
        match &self.levels[0].menu.on_cancel {
            Some(cancel) => MenuStep::Pick(cancel.action.clone()),
            None => MenuStep::Close,
        }
    }

    /// Back one level; false at the top.
    fn back(&mut self) -> bool {
        if self.levels.len() > 1 {
            self.levels.pop();
            true
        } else {
            false
        }
    }

    /// Back to the `level`-th crumb (0 is the top): a click on the
    /// breadcrumb. A crumb past the current level does nothing.
    pub fn back_to(&mut self, level: usize) -> MenuStep {
        self.notice = None;
        self.levels.truncate((level + 1).max(1));
        MenuStep::Stay
    }

    /// → or Tab: open the selected row's submenu, when it has one.
    fn enter_selected(&mut self) -> MenuStep {
        match self.top().selected_row() {
            Some(row) if self.top().menu.rows[row].is_submenu() => self.pick(row),
            _ => MenuStep::Stay,
        }
    }

    /// Pick row `row` (an index into the level's `menu.rows`): its reason
    /// when it's dimmed, its submenu, or its action.
    fn pick(&mut self, row: usize) -> MenuStep {
        let picked = &self.top().menu.rows[row];
        if let Some(reason) = &picked.disabled {
            self.notice = Some(reason.clone());
            return MenuStep::Stay;
        }
        match &picked.target {
            MenuTarget::Action(action) => MenuStep::Pick(action.clone()),
            MenuTarget::Submenu(menu) => {
                let level = Level::new(menu.clone());
                self.levels.push(level);
                MenuStep::Stay
            }
        }
    }

    /// A click on the `index`-th drawn row ([`MenuView::rows`]): select it
    /// and pick it, as Return does.
    pub fn click_row(&mut self, index: usize) -> MenuStep {
        self.notice = None;
        let Some(&row) = self.top().visible().get(index) else {
            return MenuStep::Stay;
        };
        self.top_mut().selected = index;
        self.pick(row)
    }

    /// The pointer moved onto the `index`-th drawn row: select it. Returns
    /// whether the selection changed.
    pub fn hover_row(&mut self, index: usize) -> bool {
        if index >= self.top().visible().len() {
            return false;
        }
        let level = self.top_mut();
        let changed = level.selected != index;
        level.selected = index;
        changed
    }

    fn type_char(&mut self, c: char) {
        let level = self.top_mut();
        level.query.push(c);
        level.selected = 0;
    }
}
