//! The palette's menus: the stack, the breadcrumb, dimmed rows, Esc and the
//! mouse (`Plans/split-panes.md` section 4.1, failure catalog row 19).

use super::*;
use crate::overlay::palette_menu::{HintKey, Menu, MenuAction, MenuCancel, MenuRow};
use crate::overlay::test_keys::{ch, key};
use crate::panes::{LaunchKind, RunnerKey};
use shelbi_core::RunnerKind;

fn press(p: &mut Palette, chord: KeyChord) -> PaletteStep {
    let action = shelbi_state::keymap::validate_keymaps_yaml("", None).0.palette.dispatch(chord);
    p.handle_key(chord, action)
}

fn load(kind: LaunchKind) -> MenuAction {
    MenuAction::LoadPane(kind)
}

fn runner(kind: RunnerKind) -> MenuAction {
    load(LaunchKind::Runner(RunnerKey::Cli(kind)))
}

/// The load menu's shape, with fixed rows.
fn menu() -> Menu {
    let sub = |title: &str, rows| Menu { title: title.into(), context: None, rows, on_cancel: None };
    Menu {
        title: "New pane".into(),
        context: Some("~/src/api".into()),
        rows: vec![
            MenuRow::action("Shell", load(LaunchKind::Shell)).with_detail("zsh"),
            MenuRow::action("Editor", load(LaunchKind::Editor)).with_detail("Neovim"),
            MenuRow::submenu(
                "Runner",
                sub(
                    "Runner",
                    vec![
                        MenuRow::action("Claude Code", runner(RunnerKind::Claude)),
                        MenuRow::action("Grok", runner(RunnerKind::Grok))
                            .with_detail("not installed")
                            .disabled("Install Grok."),
                    ],
                ),
            ),
            MenuRow::submenu("Agent", sub("Agent", vec![MenuRow::action("developer", load(LaunchKind::Agent("developer".into())))])),
        ],
        on_cancel: Some(MenuCancel { label: "shell".into(), action: load(LaunchKind::Shell) }),
    }
}

fn opened() -> Palette {
    let mut p = Palette::new(vec![entry("view:tasks", "Issues")], Vec::new());
    p.open_menu(menu());
    p
}

fn entry(id: &str, label: &str) -> Entry {
    Entry {
        id: id.into(),
        label: label.into(),
        kind: shelbi_palette::EntryKind::Action,
        subtitle: None,
        shortcut: None,
        decoration: None,
        hidden_until_query: false,
    }
}

/// Into the Runner submenu by keys.
fn into_runner(p: &mut Palette) {
    press(p, key(Key::Down));
    press(p, key(Key::Down));
    assert_eq!(press(p, key(Key::Enter)), PaletteStep::Continue);
    assert_eq!(p.menu_depth(), 2);
}

#[test]
fn esc_in_the_load_menu_opens_a_shell() {
    let mut p = opened();
    assert_eq!(press(&mut p, key(Key::Esc)), PaletteStep::Pick(load(LaunchKind::Shell)));
    // The palette chord is Close too.
    let mut p = opened();
    let chord = KeyChord::new(Key::Char('p'), Mods::CONTROL);
    assert_eq!(press(&mut p, chord), PaletteStep::Pick(load(LaunchKind::Shell)));
    // A click outside the palette does the same, at any depth.
    let mut p = opened();
    into_runner(&mut p);
    assert_eq!(p.cancel(), PaletteStep::Pick(load(LaunchKind::Shell)));
    // A menu with no cancel just closes.
    let mut p = Palette::for_menu(Menu { on_cancel: None, ..menu() });
    assert_eq!(press(&mut p, key(Key::Esc)), PaletteStep::Close);
    assert_eq!(p.cancel(), PaletteStep::Close);
}

#[test]
fn esc_in_a_submenu_goes_back_one_level() {
    let mut p = opened();
    into_runner(&mut p);
    assert_eq!(press(&mut p, key(Key::Esc)), PaletteStep::Continue);
    assert_eq!(p.menu_depth(), 1);
    assert_eq!(p.menu_view().unwrap().selected, Some(2), "back on the row it opened");
    // ← on an empty query goes back too; with a query it doesn't.
    press(&mut p, key(Key::Right));
    press(&mut p, ch('g'));
    press(&mut p, key(Key::Left));
    assert_eq!(p.menu_depth(), 2);
    press(&mut p, key(Key::Backspace));
    press(&mut p, key(Key::Left));
    assert_eq!(p.menu_depth(), 1);
    // ← at the top does nothing.
    press(&mut p, key(Key::Left));
    assert_eq!(p.menu_depth(), 1);
    assert!(p.menu_open());
}

#[test]
fn the_breadcrumb_and_hints_follow_the_level() {
    let mut p = opened();
    let view = p.menu_view().unwrap();
    assert_eq!(view.breadcrumb(), "New pane");
    assert_eq!(view.context.as_deref(), Some("~/src/api"));
    let hints: Vec<(HintKey, &str)> = view.hints.iter().map(|h| (h.key, h.label.as_str())).collect();
    assert_eq!(hints, [(HintKey::Enter, "open"), (HintKey::Right, "submenu"), (HintKey::Esc, "shell")]);
    into_runner(&mut p);
    let view = p.menu_view().unwrap();
    assert_eq!(view.breadcrumb(), "New pane › Runner");
    assert_eq!(view.context.as_deref(), Some("~/src/api"), "the directory stays in view");
    let hints: Vec<(HintKey, &str)> = view.hints.iter().map(|h| (h.key, h.label.as_str())).collect();
    assert_eq!(hints, [(HintKey::Enter, "open"), (HintKey::Left, "back"), (HintKey::Esc, "back")]);
    assert!(view.rows[1].disabled && !view.rows[0].disabled);
    assert!(!view.rows[0].submenu);
}

#[test]
fn a_dimmed_row_says_why_and_the_menu_stays() {
    let mut p = opened();
    into_runner(&mut p);
    press(&mut p, key(Key::Down));
    assert_eq!(press(&mut p, key(Key::Enter)), PaletteStep::Continue);
    assert_eq!(p.menu_view().unwrap().notice.as_deref(), Some("Install Grok."));
    // So does a click on it.
    press(&mut p, key(Key::Up));
    assert_eq!(p.click_menu_row(1), PaletteStep::Continue);
    assert_eq!(p.menu_view().unwrap().notice.as_deref(), Some("Install Grok."));
    assert_eq!(p.menu_depth(), 2);
}

#[test]
fn the_mouse_walks_the_menu() {
    let mut p = opened();
    assert!(p.hover_menu_row(1));
    assert!(!p.hover_menu_row(1), "the same row again changes nothing");
    assert!(!p.hover_menu_row(9), "a row that's gone");
    assert_eq!(p.menu_view().unwrap().selected, Some(1));
    // Return carries on from the hovered row.
    assert_eq!(press(&mut p.clone(), key(Key::Enter)), PaletteStep::Pick(load(LaunchKind::Editor)));
    // A click on a submenu row opens it; one on an action picks it.
    assert_eq!(p.click_menu_row(3), PaletteStep::Continue);
    assert_eq!(p.menu_view().unwrap().crumbs, ["New pane", "Agent"]);
    // The breadcrumb's first crumb goes back to the top.
    assert_eq!(p.click_crumb(0), PaletteStep::Continue);
    assert_eq!(p.menu_depth(), 1);
    assert_eq!(p.click_menu_row(2), PaletteStep::Continue);
    assert_eq!(p.click_menu_row(0), PaletteStep::Pick(runner(RunnerKind::Claude)));
    assert_eq!(p.click_menu_row(7), PaletteStep::Continue, "out of range");
}

#[test]
fn arrows_stay_within_the_level_and_the_commands_are_untouched() {
    let mut p = opened();
    for _ in 0..9 {
        press(&mut p, key(Key::Down));
    }
    assert_eq!(p.menu_view().unwrap().selected, Some(3), "stops on the last row");
    press(&mut p, key(Key::Up));
    assert_eq!(p.menu_view().unwrap().selected, Some(2));
    // Tab doesn't leave for the sidebar while a menu is open.
    press(&mut p, key(Key::Up));
    assert_eq!(press(&mut p, key(Key::Tab)), PaletteStep::Continue);
    assert_eq!(p.menu_depth(), 1, "Tab on an action row does nothing");
    // Typing goes to the menu, not the command query.
    press(&mut p, ch('e'));
    assert_eq!(p.query(), "");
    assert_eq!(p.menu_view().unwrap().query, "e");
    // A query nothing matches leaves no selection.
    for c in "zzz".chars() {
        press(&mut p, ch(c));
    }
    let view = p.menu_view().unwrap();
    assert!(view.rows.is_empty());
    assert_eq!((view.selected, view.empty_label()), (None, "No matches"));
    assert_eq!(press(&mut p, key(Key::Enter)), PaletteStep::Continue);
    // A palette with no menu has no menu view.
    let plain = Palette::new(vec![entry("a", "Alpha")], Vec::new());
    assert!(!plain.menu_open() && plain.menu_view().is_none() && plain.menu_depth() == 0);
    assert_eq!(plain.clone().cancel(), PaletteStep::Close);
}
