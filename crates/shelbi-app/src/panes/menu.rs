//! The load menu a split opens the palette on (`Plans/split-panes.md`,
//! section 4.1): **Shell**, **Editor**, **Runner ›** and **Agent ›**, titled
//! "New pane" with the directory the pane will start in.
//!
//! [`load_menu`] turns a machine's [`MenuFacts`] into the palette's
//! [`Menu`]: [`super::facts::menu_facts`] reads them here for a local tab, and
//! the far relay's `pane` service answers them for a remote one
//! ([`super::remote`]), so both build the same rows.
//!
//! - **Shell** shows the login shell's name ("zsh").
//! - **Editor** shows the resolved editor ("Neovim", "Vim (default)", "Vim
//!   (Zed opens in its own window)"). It is never dimmed: a missing editor
//!   binary is the pane's to report, with a shell offered in its place
//!   (catalog row 16).
//! - **Runner ›** lists the coding CLIs Shelbi knows, then the project's
//!   generic runners. One that isn't on the login `PATH` is dimmed, "not
//!   installed", and picking it says how to install it (row 17).
//! - **Agent ›** lists the project's agents but the orchestrator, the
//!   shipped ones first, each with its runner; one whose runner is missing
//!   is dimmed with the runner named (row 18). In a tab with no project the
//!   whole row is dimmed.
//! - **Simulator ›** lists this machine's simulators ([`super::sim_menu`]), in
//!   a client that draws them.
//! - **Esc** at the top loads a Shell (open question 2).

use std::path::Path;

use super::facts::{AgentFact, MenuFacts, RunnerFact};
use super::sim_menu::SimMenuFacts;
use super::launch::{Availability, LaunchRefused};
use super::LaunchKind;
use crate::overlay::palette_menu::{Menu, MenuAction, MenuCancel, MenuRow};
use crate::prereqs::{Platform, Tool};

/// The load menu's title, the breadcrumb's first crumb.
pub const LOAD_MENU_TITLE: &str = "New pane";

/// The shipped agents, in the order the Agent menu lists them; the
/// project's own agents follow, in the order the facts give them.
const SHIPPED_ORDER: &[&str] = &["developer", "review", "qa", "security", "adversarial"];

/// `agents` with the shipped ones first, in their order, then the rest as
/// they came.
fn ordered(agents: &[AgentFact]) -> Vec<&AgentFact> {
    let rank = |a: &AgentFact| SHIPPED_ORDER.iter().position(|s| *s == a.name).unwrap_or(SHIPPED_ORDER.len());
    let mut out: Vec<&AgentFact> = agents.iter().collect();
    out.sort_by_key(|a| rank(a));
    out
}

/// The load menu for a pane starting in `dir` on the machine `facts`
/// describe; `home` is that machine's home, for `~` in the title. `sims` is
/// what Simulator › offers; `None` leaves the row out, for a client that
/// doesn't draw simulators (the TUI).
pub fn load_menu(facts: &MenuFacts, dir: &Path, home: Option<&Path>, sims: Option<&SimMenuFacts>) -> Menu {
    let load = |kind| MenuAction::LoadPane(kind);
    let mut shell = MenuRow::action("Shell", load(LaunchKind::Shell));
    if let Some(name) = &facts.shell {
        shell = shell.with_detail(name);
    }
    let editor = MenuRow::action("Editor", load(LaunchKind::Editor)).with_detail(&facts.editor.detail);
    let runner = MenuRow::submenu("Runner", runner_menu(&facts.runners));
    let agent = if facts.has_project {
        MenuRow::submenu("Agent", agent_menu(&facts.agents))
    } else {
        MenuRow::submenu("Agent", submenu("Agent", Vec::new()))
            .with_detail("open a project tab to use its agents")
            .disabled(LaunchRefused::NoProject.to_string())
    };
    Menu {
        title: LOAD_MENU_TITLE.to_string(),
        context: Some(crate::add_project_wizard::tilde(dir, home)),
        rows: [shell, editor, runner, agent].into_iter().chain(sims.map(SimMenuFacts::row)).collect(),
        on_cancel: Some(MenuCancel { label: "shell".to_string(), action: load(LaunchKind::Shell) }),
    }
}

fn submenu(title: &str, rows: Vec<MenuRow>) -> Menu {
    Menu { title: title.to_string(), context: None, rows, on_cancel: None }
}

fn runner_menu(runners: &[RunnerFact]) -> Menu {
    let rows = runners
        .iter()
        .map(|choice| {
            let row = MenuRow::action(&choice.name, MenuAction::LoadPane(LaunchKind::Runner(choice.key.clone())));
            match &choice.available {
                Availability::Ready => row,
                Availability::Missing { program } => row
                    .with_detail("not installed")
                    .disabled(install_reason(program, &choice.name)),
                Availability::NoProject => row.disabled(LaunchRefused::NoProject.to_string()),
            }
        })
        .collect();
    submenu("Runner", rows)
}

fn agent_menu(agents: &[AgentFact]) -> Menu {
    let rows = ordered(agents)
        .into_iter()
        .map(|choice| {
            let row = MenuRow::action(&choice.name, MenuAction::LoadPane(LaunchKind::Agent(choice.name.clone())));
            match &choice.available {
                Availability::Ready => row.with_detail(&choice.runner),
                Availability::Missing { program } => row
                    .with_detail(format!("{} not installed", choice.runner))
                    .disabled(install_reason(program, &choice.runner)),
                Availability::NoProject => row.disabled(LaunchRefused::NoProject.to_string()),
            }
        })
        .collect();
    submenu("Agent", rows)
}

/// What picking a dimmed row says: the program isn't installed, and how to
/// install it where Shelbi knows (the prerequisites screen's command).
pub fn install_reason(program: &str, name: &str) -> String {
    let command = Tool::Agent
        .install_commands(Platform::current())
        .into_iter()
        .find(|c| c.binary.command() == program)
        .map(|c| c.text);
    match command {
        Some(command) => format!("`{program}` isn't installed. Install {name} with `{command}`, then split again."),
        None => format!("`{program}` isn't installed. Install {name}, then split again."),
    }
}

#[cfg(test)]
#[path = "menu_tests.rs"]
mod tests;
