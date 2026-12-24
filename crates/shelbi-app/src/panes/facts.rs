//! What a machine's load menu offers (`Plans/split-panes.md`, sections 4.4
//! and 4.5): the editor a pane would run, the coding CLIs, and the
//! project's agents, each with whether it can launch there.
//!
//! [`menu_facts`] reads them from a [`LaunchEnv`], the same facts
//! [`super::launch::resolve`] launches from, so a row the menu offers is one
//! that resolves. For a tab on another machine the far relay's `pane`
//! service answers them with the far config ([`super::remote`]); a local tab
//! reads `LaunchEnv::live` here. The palette's load menu turns them into
//! rows.

use serde::{Deserialize, Serialize};
use shelbi_core::RunnerKind;

use super::launch::{
    agent_availability, agent_runner, editor_plan, pane_agents, program_of, runner_availability, runner_name,
    Availability, LaunchEnv,
};
use super::RunnerKey;

/// The load menu's facts on one machine. See the module docs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MenuFacts {
    /// Whether the tab has a project (Agent › is dimmed in a shell tab).
    pub has_project: bool,
    /// The login shell's name (`zsh`): the Shell row's detail. Optional on
    /// the wire, so a far Shelbi that predates it still answers (its Shell
    /// row then has no detail).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    pub editor: EditorFact,
    /// Runner ›: the CLIs Shelbi drives, then the project's generic runners.
    pub runners: Vec<RunnerFact>,
    /// Agent ›: the project's agents, the orchestrator left out.
    pub agents: Vec<AgentFact>,
}

/// The Editor row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorFact {
    /// Its detail: `Neovim`, `Vim (default)`, `Vim (Zed opens in its own
    /// window)` ([`super::launch::EditorPlan::detail`]).
    pub detail: String,
    pub available: Availability,
}

/// A Runner › row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerFact {
    /// What a Runner launch names.
    pub key: RunnerKey,
    /// Its label: `Claude Code`, or a generic runner's own name.
    pub name: String,
    pub available: Availability,
}

/// An Agent › row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentFact {
    /// The agent's name, which an Agent launch names.
    pub name: String,
    /// The runner it launches on (`Claude Code`): the row's detail.
    pub runner: String,
    pub available: Availability,
}

/// The CLIs Runner › offers by kind, in the picker's order: every kind but
/// `Generic`, which the project's own runners stand for.
pub fn runner_kinds() -> Vec<RunnerKind> {
    shelbi_state::agents_config::runner_options()
        .into_iter()
        .map(|r| r.kind)
        .filter(|k| *k != RunnerKind::Generic)
        .collect()
}

/// The load menu's facts from `env`. Reads nothing but what `env` holds
/// (its agent source reads the project's `agents/`).
pub fn menu_facts(env: &LaunchEnv) -> MenuFacts {
    let plan = editor_plan(env.editor_setting.as_ref(), env.editor_env.as_deref());
    let program = program_of(&plan.command);
    let editor = EditorFact {
        detail: plan.detail(),
        available: if env.installed(&program) {
            Availability::Ready
        } else {
            Availability::Missing { program }
        },
    };

    let mut keys: Vec<RunnerKey> = runner_kinds().into_iter().map(RunnerKey::Cli).collect();
    if let Some(config) = env.project_config() {
        keys.extend(
            config
                .agent_runners
                .iter()
                .filter(|(_, spec)| RunnerKind::detect(spec) == RunnerKind::Generic)
                .map(|(name, _)| RunnerKey::Generic(name.clone())),
        );
    }
    let runners = keys
        .into_iter()
        .map(|key| RunnerFact {
            name: runner_name(&key),
            available: runner_availability(env, &key),
            key,
        })
        .collect();

    let agents = match &env.project {
        None => Vec::new(),
        Some(project) => pane_agents(project.agents.names().unwrap_or_default())
            .into_iter()
            .map(|name| {
                let manifest = project.agents.manifest(&name).ok().flatten();
                let (kind, _) = agent_runner(&project.config, &name, manifest.as_ref());
                AgentFact {
                    runner: crate::settings::agents::runner_label(kind).to_string(),
                    available: agent_availability(env, &name),
                    name,
                }
            })
            .collect(),
    };

    let shell = env.shell_argv.first().map(std::path::Path::new).and_then(|s| s.file_name()).map(|n| n.to_string_lossy().into_owned());
    MenuFacts { has_project: env.project.is_some(), shell, editor, runners, agents }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use shelbi_core::{AgentManifest, Project};

    use super::*;
    use crate::panes::launch::{AgentSource, ProjectEnv};

    struct Agents;

    impl AgentSource for Agents {
        fn prompt(&self, _: &str) -> Result<String, String> {
            Ok(String::new())
        }
        fn manifest(&self, _: &str) -> Result<Option<AgentManifest>, String> {
            Ok(None)
        }
        fn names(&self) -> Result<Vec<String>, String> {
            Ok(vec!["developer".into(), "orchestrator".into(), "qa".into()])
        }
    }

    const PROJECT_YAML: &str = "\
repo: /tmp/demo
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude }
  aider: { command: aider }
agents:
  qa: { runner: codex }
";

    fn env_with(programs: &[&str], project: bool) -> (LaunchEnv, tempfile::TempDir) {
        let bin = tempfile::tempdir().unwrap();
        for program in programs {
            // Windows runs a file by its extension, not a mode bit.
            let name = if cfg!(windows) { format!("{program}.cmd") } else { program.to_string() };
            shelbi_state::test_support::write_executable(bin.path().join(name), "#!/bin/sh\n");
        }
        let project = project.then(|| {
            let mut config = Project::from_yaml_str(PROJECT_YAML).unwrap();
            config.name = "demo".into();
            ProjectEnv {
                name: "demo".into(),
                config,
                checkout: Some(PathBuf::from("/tmp")),
                agents: Box::new(Agents),
                prompt_dir: PathBuf::from("/tmp/demo-panes"),
            }
        });
        let env = LaunchEnv {
            project,
            shell_argv: vec!["/bin/sh".into(), "-l".into()],
            home: PathBuf::from("/tmp"),
            editor_setting: None,
            editor_env: None,
            path_dirs: vec![bin.path().to_path_buf()],
        };
        (env, bin)
    }

    #[test]
    fn the_menu_facts_say_what_runs_and_what_is_missing() {
        let (env, _bin) = env_with(&["claude", "vim"], true);
        let menu = menu_facts(&env);
        assert!(menu.has_project);
        assert_eq!(menu.editor.detail, "Vim (default)");
        assert_eq!(menu.editor.available, Availability::Ready);

        // The CLIs in picker order, then the project's generic runners.
        let names: Vec<&str> = menu.runners.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names.first(), Some(&"Claude Code"));
        assert_eq!(names.last(), Some(&"aider"));
        assert_eq!(menu.runners.last().unwrap().key, RunnerKey::Generic("aider".into()));
        assert_eq!(menu.runners[0].available, Availability::Ready);
        assert_eq!(
            menu.runners.last().unwrap().available,
            Availability::Missing { program: "aider".into() }
        );

        // Agents without the orchestrator, each with its runner.
        let agents: Vec<(&str, &str)> = menu.agents.iter().map(|a| (a.name.as_str(), a.runner.as_str())).collect();
        assert_eq!(agents, [("developer", "Claude Code"), ("qa", "Codex")]);
        assert_eq!(menu.agents[0].available, Availability::Ready);
        assert_eq!(menu.agents[1].available, Availability::Missing { program: "codex".into() });

        // A shell tab: no agents, no project runners, nothing installed.
        let (env, _bin) = env_with(&[], false);
        let menu = menu_facts(&env);
        assert!(!menu.has_project);
        assert!(menu.agents.is_empty());
        assert!(menu.runners.iter().all(|r| matches!(r.key, RunnerKey::Cli(_))));
        assert_eq!(menu.editor.available, Availability::Missing { program: "vim".into() });
    }
}
