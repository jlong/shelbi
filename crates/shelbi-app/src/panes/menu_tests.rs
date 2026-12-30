use super::*;
use crate::overlay::palette::{Palette, PaletteStep};
use crate::overlay::palette_menu::{MenuRowView, MenuTarget};
use crate::panes::facts::menu_facts;
use crate::panes::launch::tests::env_with;
use crate::panes::RunnerKey;
use shelbi_core::RunnerKind;
use std::path::PathBuf;
use shelbi_state::keymap::{Key, KeyChord, Mods};
use shelbi_state::ToolChoice;

fn press(p: &mut Palette, key: Key) -> PaletteStep {
    let chord = KeyChord::new(key, Mods::NONE);
    let action = shelbi_state::keymap::validate_keymaps_yaml("", None).0.palette.dispatch(chord);
    p.handle_key(chord, action)
}

fn labels(p: &Palette) -> Vec<(String, Option<String>, bool)> {
    p.menu_view()
        .unwrap()
        .rows
        .into_iter()
        .map(|MenuRowView { label, detail, disabled, .. }| (label, detail, disabled))
        .collect()
}

fn dir() -> PathBuf {
    PathBuf::from("/Users/me/src/api")
}

#[test]
fn the_load_menu_names_the_resolved_editor() {
    let (mut env, _bin) = env_with(&["claude", "nvim"], true);
    env.editor_env = Some("nvim".into());
    let menu = load_menu(&menu_facts(&env), &dir(), Some(&env.home), None);
    assert_eq!(menu.title, "New pane");
    assert_eq!(menu.context.as_deref(), Some("~/src/api"));
    let top: Vec<(&str, Option<&str>, bool)> =
        menu.rows.iter().map(|r| (r.label.as_str(), r.detail.as_deref(), r.is_submenu())).collect();
    assert_eq!(
        top,
        [
            ("Shell", Some("zsh"), false),
            ("Editor", Some("Neovim"), false),
            ("Runner", None, true),
            ("Agent", None, true),
        ]
    );

    // Nothing set: Vim, and the row says it's the default.
    env.editor_env = None;
    let menu = load_menu(&menu_facts(&env), &dir(), Some(&env.home), None);
    assert_eq!(menu.rows[1].detail.as_deref(), Some("Vim (default)"));

    // An app can't run in a pane: the row names both.
    env.editor_setting = Some(ToolChoice::app("/Applications/Zed.app"));
    env.editor_env = Some("hx".into());
    let menu = load_menu(&menu_facts(&env), &dir(), Some(&env.home), None);
    assert_eq!(menu.rows[1].detail.as_deref(), Some("Helix (Zed opens in its own window)"));
    // A missing editor isn't dimmed here: the pane offers a shell instead.
    assert_eq!(menu.rows[1].disabled, None);
}

#[test]
fn the_runner_menu_lists_every_cli_then_the_projects_own_and_dims_the_missing() {
    let (env, _bin) = env_with(&["claude", "aider"], true);
    let mut p = Palette::for_menu(load_menu(&menu_facts(&env), &dir(), Some(&env.home), None));
    press(&mut p, Key::Down);
    press(&mut p, Key::Down);
    assert_eq!(press(&mut p, Key::Right), PaletteStep::Continue, "→ opens Runner");
    assert_eq!(p.menu_view().unwrap().breadcrumb(), "New pane › Runner");
    let missing = Some("not installed".to_string());
    assert_eq!(
        labels(&p),
        [
            ("Claude Code".to_string(), None, false),
            ("Codex".to_string(), missing.clone(), true),
            ("OpenCode".to_string(), missing.clone(), true),
            ("Grok".to_string(), missing.clone(), true),
            ("Antigravity".to_string(), missing.clone(), true),
            ("Pi".to_string(), missing, true),
            ("aider".to_string(), None, false),
        ]
    );

    // Return on a dimmed row says how to install it and keeps the menu.
    press(&mut p, Key::Down);
    assert_eq!(press(&mut p, Key::Enter), PaletteStep::Continue);
    let notice = p.menu_view().unwrap().notice.expect("the reason shows");
    assert!(notice.starts_with("`codex` isn't installed. Install Codex"), "{notice}");
    assert!(p.menu_open());
    // The next key clears it.
    press(&mut p, Key::Up);
    assert_eq!(p.menu_view().unwrap().notice, None);

    // An installed CLI loads.
    assert_eq!(
        press(&mut p, Key::Enter),
        PaletteStep::Pick(MenuAction::LoadPane(LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Claude))))
    );
}

#[test]
fn the_agent_menu_leaves_out_the_orchestrator_and_names_each_runner() {
    let (env, _bin) = env_with(&["claude"], true);
    let menu = load_menu(&menu_facts(&env), &dir(), Some(&env.home), None);
    let MenuTarget::Submenu(agents) = &menu.rows[3].target else {
        panic!("Agent opens a submenu");
    };
    let rows: Vec<(&str, Option<&str>, bool)> =
        agents.rows.iter().map(|r| (r.label.as_str(), r.detail.as_deref(), r.disabled.is_some())).collect();
    // qa runs on Codex (the project's `agents.qa.runner`), which isn't here.
    assert_eq!(rows, [("developer", Some("Claude Code"), false), ("qa", Some("Codex not installed"), true)]);
    assert!(agents.rows[1].disabled.as_deref().unwrap().contains("`codex` isn't installed"));
}

#[test]
fn the_shipped_agents_lead_the_agent_menu() {
    let agent = |name: &str| AgentFact { name: name.into(), runner: "Claude Code".into(), available: Availability::Ready };
    let agents = ["a-team", "custom", "developer", "qa"].map(agent);
    let names: Vec<&str> = ordered(&agents).into_iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["developer", "qa", "a-team", "custom"]);
}

#[test]
fn a_far_machine_without_the_shell_fact_still_builds_the_menu() {
    // A far Shelbi that predates `shell` answers without it.
    let (env, _bin) = env_with(&["claude"], true);
    let mut json = serde_json::to_value(menu_facts(&env)).unwrap();
    json.as_object_mut().unwrap().remove("shell");
    let facts: MenuFacts = serde_json::from_value(json).unwrap();
    assert_eq!(facts.shell, None);
    let menu = load_menu(&facts, &dir(), None, None);
    assert_eq!((menu.rows[0].label.as_str(), menu.rows[0].detail.as_deref()), ("Shell", None));
    assert_eq!(menu.context.as_deref(), Some("/Users/me/src/api"), "no home: the path as is");
}

#[test]
fn a_tab_with_no_project_dims_the_agent_row() {
    let (env, _bin) = env_with(&["claude"], false);
    let menu = load_menu(&menu_facts(&env), &dir(), Some(&env.home), None);
    let agent = &menu.rows[3];
    assert_eq!(agent.detail.as_deref(), Some("open a project tab to use its agents"));
    let mut p = Palette::for_menu(menu);
    for _ in 0..3 {
        press(&mut p, Key::Down);
    }
    assert_eq!(press(&mut p, Key::Right), PaletteStep::Continue);
    assert_eq!(p.menu_depth(), 1, "→ on a dimmed submenu stays put");
    press(&mut p, Key::Enter);
    assert_eq!(p.menu_view().unwrap().notice.as_deref(), Some("Open a project tab to use its agents."));
    assert_eq!(p.menu_depth(), 1);
}

#[test]
fn typing_filters_within_a_submenu() {
    let (env, _bin) = env_with(&["claude", "codex", "opencode"], true);
    let mut p = Palette::for_menu(load_menu(&menu_facts(&env), &dir(), Some(&env.home), None));
    // At the top, typing filters the top level.
    for c in "run".chars() {
        press(&mut p, Key::Char(c));
    }
    assert_eq!(labels(&p).len(), 1);
    assert_eq!(labels(&p)[0].0, "Runner");
    press(&mut p, Key::Enter);
    let view = p.menu_view().unwrap();
    assert_eq!(view.crumbs, ["New pane", "Runner"]);
    assert_eq!(view.query, "", "a submenu opens with its own empty query");

    for c in "co".chars() {
        press(&mut p, Key::Char(c));
    }
    let names: Vec<String> = labels(&p).into_iter().map(|r| r.0).collect();
    for name in ["Codex", "Claude Code", "OpenCode"] {
        assert!(names.contains(&name.to_string()), "{names:?}");
    }
    assert!(!names.contains(&"Pi".to_string()), "only this level's matches");
    assert!(!names.contains(&"Shell".to_string()), "nor the level above's");
    for c in "dex".chars() {
        press(&mut p, Key::Char(c));
    }
    assert_eq!(labels(&p).len(), 1);
    assert_eq!(
        press(&mut p, Key::Enter),
        PaletteStep::Pick(MenuAction::LoadPane(LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Codex))))
    );

    // Backspace edits the query; on an empty one it goes back a level,
    // where the level's own query is as it was left.
    let mut p = Palette::for_menu(load_menu(&menu_facts(&env), &dir(), Some(&env.home), None));
    press(&mut p, Key::Char('r'));
    press(&mut p, Key::Tab);
    assert_eq!(p.menu_depth(), 2, "Tab opens the submenu too");
    press(&mut p, Key::Char('x'));
    press(&mut p, Key::Backspace);
    assert_eq!(p.menu_depth(), 2);
    press(&mut p, Key::Backspace);
    assert_eq!(p.menu_depth(), 1);
    assert_eq!(p.menu_view().unwrap().query, "r");
}

#[test]
fn install_reasons_quote_the_prerequisites_command_when_there_is_one() {
    let codex = install_reason("codex", "Codex");
    assert!(codex.contains("install") && codex.contains("codex`"), "{codex}");
    assert_eq!(install_reason("grok", "Grok"), "`grok` isn't installed. Install Grok, then split again.");
}
