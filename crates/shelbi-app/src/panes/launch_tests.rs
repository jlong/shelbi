use super::*;
use std::collections::BTreeMap;

use tempfile::TempDir;

const PROJECT_YAML: &str = "\
repo: /tmp/demo
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [--verbose] }
  aider: { command: aider, flags: [--no-auto-commits] }
agents:
  qa: { runner: codex }
runners:
  codex: { command: codex, model: gpt-5-codex }
";

/// Agents with fixed instructions and manifests.
struct FakeAgents(BTreeMap<String, String>);

impl AgentSource for FakeAgents {
    fn prompt(&self, agent: &str) -> Result<String, String> {
        self.0.get(agent).cloned().ok_or_else(|| format!("no agent {agent}"))
    }

    fn manifest(&self, _: &str) -> Result<Option<AgentManifest>, String> {
        Ok(None)
    }

    fn names(&self) -> Result<Vec<String>, String> {
        Ok(self.0.keys().cloned().collect())
    }
}

/// A login `PATH` of one folder holding `programs`, and a launch env over
/// it. The folder lives as long as the returned guard.
pub(in crate::panes) fn env_with(programs: &[&str], project: bool) -> (LaunchEnv, TempDir) {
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
            agents: Box::new(FakeAgents(BTreeMap::from([
                ("developer".to_string(), "# Developer\n\nWrite code.\n".to_string()),
                ("qa".to_string(), "# QA\n".to_string()),
            ]))),
            prompt_dir: PathBuf::from("/tmp/demo-panes"),
        }
    });
    let env = LaunchEnv {
        project,
        shell_argv: vec!["/bin/zsh".into(), "-l".into()],
        home: PathBuf::from("/Users/me"),
        editor_setting: None,
        editor_env: None,
        path_dirs: vec![bin.path().to_path_buf()],
    };
    (env, bin)
}

fn pane() -> PaneId {
    PaneId::parse("k3v7q2xa").unwrap()
}

fn launch(kind: LaunchKind) -> PaneLaunch {
    PaneLaunch { kind, dir: std::env::temp_dir() }
}

fn var<'a>(spawn: &'a PaneSpawn, key: &str) -> Option<&'a str> {
    spawn.env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[test]
fn a_shell_pane_runs_the_login_shell_with_its_pane_env() {
    let (env, _bin) = env_with(&[], true);
    let resolved = resolve(&env, &pane(), &launch(LaunchKind::Shell)).unwrap();
    let spawn = &resolved.spawn;
    assert_eq!(spawn.argv, ["/bin/zsh", "-l"]);
    assert_eq!(spawn.cwd, std::env::temp_dir());
    assert_eq!(var(spawn, "SHELBI_PANE"), Some("k3v7q2xa"));
    assert_eq!(var(spawn, "SHELBI_PROJECT"), Some("demo"));
    assert_eq!(var(spawn, "SHELBI_MANAGED_CONTEXT"), None, "the user's own shell has no commit guard");
    assert_eq!(spawn.pane.as_ref().map(|p| p.kind.as_str()), Some("shell"));
    assert!(resolved.files.is_empty());

    // A shell tab's pane has no project.
    let (env, _bin) = env_with(&[], false);
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Shell)).unwrap().spawn;
    assert_eq!(var(&spawn, "SHELBI_PROJECT"), None);
}

/// Its machine is part of what it is: here it runs only when that is here.
#[test]
fn a_workspaces_shell_never_runs_on_the_wrong_machine() {
    let (env, _bin) = env_with(&[], true);
    let shell = |machine: Option<&str>| {
        launch(LaunchKind::WorkspaceShell(crate::panes::WorkspaceShell {
            workspace: "alpha".into(),
            machine: machine.map(String::from),
        }))
    };
    let here = resolve(&env, &pane(), &shell(None)).unwrap();
    assert_eq!(here.spawn.argv, resolve(&env, &pane(), &launch(LaunchKind::Shell)).unwrap().spawn.argv);
    let refused = resolve(&env, &pane(), &shell(Some("mac2"))).unwrap_err();
    assert_eq!(refused, LaunchRefused::Elsewhere("mac2".into()));
}

#[test]
fn a_split_from_a_deleted_directory_opens_in_its_nearest_parent() {
    let root = tempfile::tempdir().unwrap();
    let api = root.path().join("src/api");
    std::fs::create_dir_all(&api).unwrap();
    let home = root.path().join("home");
    std::fs::create_dir_all(&home).unwrap();

    // There: as is.
    assert_eq!(existing_dir(&api, None, &home), ExistingDir { dir: api.clone(), missing: None });

    // Gone, two levels deep: the nearest parent that is still there.
    let gone = api.join("build/out");
    let place = existing_dir(&gone, None, &home);
    assert_eq!(place.dir, api);
    assert_eq!(place.missing.as_deref(), Some(gone.as_path()));
    assert_eq!(
        place.notice(root.path()).as_deref(),
        Some("shelbi: ~/src/api/build/out was deleted; starting in ~/src/api")
    );

    // Nothing but the filesystem root left: the project's checkout, then home.
    let nowhere = Path::new("/nonexistent-shelbi-dir/a/b");
    assert_eq!(existing_dir(nowhere, Some(&api), &home).dir, api);
    assert_eq!(existing_dir(nowhere, Some(Path::new("/nonexistent-checkout")), &home).dir, home);
    assert_eq!(existing_dir(nowhere, None, Path::new("/nonexistent-home")).dir, PathBuf::from("/"));

    // The pane says so on its first line, then runs what was picked.
    let (env, _bin) = env_with(&[], true);
    let spawn = resolve(&env, &pane(), &PaneLaunch { kind: LaunchKind::Shell, dir: gone.clone() })
        .unwrap()
        .spawn;
    assert_eq!(spawn.cwd, api);
    assert_eq!(&spawn.argv[..2], [sh().as_str(), "-c"]);
    assert!(spawn.argv[4].contains("was deleted"), "{:?}", spawn.argv);
    assert_eq!(&spawn.argv[5..], ["/bin/zsh", "-l"]);
    // The pane remembers the directory it asked for, for a relaunch.
    assert_eq!(spawn.pane.unwrap().dir, gone);
}

#[test]
fn no_editor_setting_runs_vim_and_says_so() {
    let plan = editor_plan(None, None);
    assert_eq!(plan.command, "vim");
    assert_eq!(plan.note, EditorNote::Default);
    assert_eq!(plan.detail(), "Vim (default)");

    // `$EDITOR` alone is a choice, not the default.
    let plan = editor_plan(None, Some("nvim"));
    assert_eq!((plan.command.as_str(), plan.detail()), ("nvim", "Neovim".to_string()));

    // Vim browses the folder it's given.
    let (env, _bin) = env_with(&["vim"], true);
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Editor)).unwrap().spawn;
    assert_eq!(spawn.argv, [sh().as_str(), "-c", "vim ."]);
    assert_eq!(spawn.pane.unwrap().kind, "editor");
}

#[test]
fn an_editor_app_falls_back_in_the_load_menu() {
    let zed = ToolChoice::app("/Applications/Zed.app");
    let plan = editor_plan(Some(&zed), Some("hx"));
    assert_eq!(plan.command, "hx");
    assert_eq!(plan.detail(), "Helix (Zed opens in its own window)");
    let plan = editor_plan(Some(&zed), None);
    assert_eq!(plan.detail(), "Vim (Zed opens in its own window)");

    // An `editor:` command wins over `$EDITOR`, and one that doesn't
    // browse folders starts empty.
    let nano = ToolChoice::from("nano");
    assert_eq!(editor_plan(Some(&nano), Some("hx")).command, "nano");
    let (mut env, _bin) = env_with(&["nano"], true);
    env.editor_setting = Some(nano);
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Editor)).unwrap().spawn;
    assert_eq!(spawn.argv, [sh().as_str(), "-c", "nano"]);
}

#[test]
fn a_missing_editor_offers_a_shell_instead() {
    // The resolve half: no spawn, and the reason names the program and
    // where it was set.
    let (mut env, _bin) = env_with(&["vim"], true);
    env.editor_setting = Some(ToolChoice::from("hx"));
    let refused = resolve(&env, &pane(), &launch(LaunchKind::Editor)).unwrap_err();
    assert_eq!(
        refused,
        LaunchRefused::NotInstalled { program: "hx".into(), from: EDITOR_SETTING.into() }
    );
    assert_eq!(refused.to_string(), "`hx` isn't installed (from Settings ▸ General)");
    // A shell always resolves, for Open Shell Here.
    assert!(resolve(&env, &pane(), &launch(LaunchKind::Shell)).is_ok());
}

#[test]
fn a_runner_not_on_path_is_dimmed_in_the_load_menu() {
    let (env, _bin) = env_with(&["claude"], true);
    let claude = RunnerKey::Cli(RunnerKind::Claude);
    let grok = RunnerKey::Cli(RunnerKind::Grok);
    assert_eq!(runner_availability(&env, &claude), Availability::Ready);
    assert_eq!(runner_availability(&env, &grok), Availability::Missing { program: "grok".into() });
    let refused = resolve(&env, &pane(), &launch(LaunchKind::Runner(grok))).unwrap_err();
    assert_eq!(refused, LaunchRefused::NotInstalled { program: "grok".into(), from: "Grok".into() });

    // What runs is the CLI as the project configures it, with no task
    // flags and no prompt.
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Runner(claude))).unwrap().spawn;
    assert_eq!(spawn.argv, [sh().as_str(), "-c", "claude --verbose"]);
    assert_eq!(spawn.pane.as_ref().unwrap().kind, "runner:claude");
    assert_eq!(var(&spawn, "SHELBI_MANAGED_CONTEXT"), None);

    // A generic runner goes by the project's name for it.
    let (env, _bin) = env_with(&["aider"], true);
    let aider = RunnerKey::Generic("aider".into());
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Runner(aider))).unwrap().spawn;
    assert_eq!(spawn.argv, [sh().as_str(), "-c", "aider --no-auto-commits"]);
    let gone = RunnerKey::Generic("gone".into());
    assert_eq!(runner_availability(&env, &gone), Availability::Missing { program: "gone".into() });
}

#[test]
fn an_agent_whose_runner_is_missing_is_dimmed() {
    // qa runs on Codex (the project's `agents.qa.runner`), which isn't here.
    let (env, _bin) = env_with(&["claude"], true);
    assert_eq!(agent_availability(&env, "developer"), Availability::Ready);
    assert_eq!(agent_availability(&env, "qa"), Availability::Missing { program: "codex".into() });
    let refused = resolve(&env, &pane(), &launch(LaunchKind::Agent("qa".into()))).unwrap_err();
    assert_eq!(refused, LaunchRefused::NotInstalled { program: "codex".into(), from: "Codex".into() });

    // A tab with no project has no agents.
    let (env, _bin) = env_with(&["claude"], false);
    assert_eq!(agent_availability(&env, "developer"), Availability::NoProject);
    assert_eq!(
        resolve(&env, &pane(), &launch(LaunchKind::Agent("developer".into()))),
        Err(LaunchRefused::NoProject)
    );
}

#[test]
fn an_agent_pane_gets_its_instructions_and_the_addendum() {
    let (env, _bin) = env_with(&["claude", "codex"], true);

    // Claude: the system prompt route.
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Agent("developer".into()))).unwrap().spawn;
    let line = &spawn.argv[2];
    assert!(line.starts_with("claude --verbose --append-system-prompt "), "{line}");
    assert!(line.contains("Write code."), "{line}");
    assert!(line.contains("not dispatched on a task"), "the addendum follows: {line}");
    assert_eq!(var(&spawn, "SHELBI_AGENT"), Some("developer"));
    assert_eq!(var(&spawn, "SHELBI_MANAGED_CONTEXT"), Some("1"), "held to the commit guard");
    assert_eq!(var(&spawn, "SHELBI_PANE"), Some("k3v7q2xa"));
    assert_eq!(var(&spawn, "SHELBI_WORKSPACE"), None, "no workspace, no task");
    assert_eq!(spawn.pane.unwrap().kind, "agent:developer");

    // Codex: the opening message, with the agent's model.
    let spawn = resolve(&env, &pane(), &launch(LaunchKind::Agent("qa".into()))).unwrap().spawn;
    let line = &spawn.argv[2];
    assert!(line.starts_with("codex $(codex --help "), "out of Codex's shared server: {line}");
    assert!(line.contains(" --model gpt-5-codex '# QA"), "{line}");
    assert!(line.contains(PANE_ADDENDUM), "{line}");
    assert!(!line.contains("--append-system-prompt"), "{line}");

    // The orchestrator never runs in a pane, and the menu leaves it out.
    assert_eq!(
        resolve(&env, &pane(), &launch(LaunchKind::Agent(ORCHESTRATOR_AGENT.into()))),
        Err(LaunchRefused::Orchestrator)
    );
    assert_eq!(
        pane_agents(["developer", "orchestrator", "qa"].map(String::from)),
        ["developer", "qa"]
    );
}

/// A client attached to a pane tells what it runs from the command it was
/// started with ([`shelbi_agent::runner_in_argv`]), whatever its directory
/// had it say first.
#[test]
fn a_panes_command_says_which_runner_it_is() {
    let (env, _bin) = env_with(&["claude", "codex", "opencode", "grok", "agy", "pi", "aider", "vim"], true);
    let gone = std::env::temp_dir().join("claude is gone");
    let runner = |kind: &LaunchKind, dir: PathBuf| {
        let spawn = resolve(&env, &pane(), &PaneLaunch { kind: kind.clone(), dir }).unwrap().spawn;
        shelbi_agent::runner_in_argv(&spawn.argv)
    };
    let cli = |kind| (LaunchKind::Runner(RunnerKey::Cli(kind)), Some(kind));
    for (kind, want) in [
        cli(RunnerKind::Claude),
        cli(RunnerKind::Codex),
        cli(RunnerKind::OpenCode),
        cli(RunnerKind::Grok),
        cli(RunnerKind::Antigravity),
        cli(RunnerKind::Pi),
        (LaunchKind::Runner(RunnerKey::Generic("aider".into())), None),
        (LaunchKind::Agent("developer".into()), Some(RunnerKind::Claude)),
        (LaunchKind::Agent("qa".into()), Some(RunnerKind::Codex)),
        (LaunchKind::Shell, None),
        (LaunchKind::Editor, None),
    ] {
        assert_eq!(runner(&kind, std::env::temp_dir()), want, "{kind:?}");
        assert_eq!(runner(&kind, gone.clone()), want, "{kind:?}, its directory gone");
    }
}

#[test]
fn a_runner_that_reads_a_file_gets_its_instructions_written() {
    let spec = AgentRunnerSpec {
        command: "aider".into(),
        flags: vec![],
        prompt_injection: None,
        dialog_signatures: vec![],
        integration: None,
    };
    let (line, file) = agent_line(&spec, "hello", Path::new("/tmp/demo-panes/k3v7q2xa.md"));
    assert_eq!(line, "aider --message-file /tmp/demo-panes/k3v7q2xa.md");
    assert_eq!(file, Some((PathBuf::from("/tmp/demo-panes/k3v7q2xa.md"), "hello".to_string())));

    // A stdin runner starts without them, and its first line says so.
    let spec = AgentRunnerSpec { command: "my-agent".into(), ..spec };
    let (line, file) = agent_line(&spec, "hello", Path::new("/tmp/x.md"));
    assert!(line.contains("takes no instructions at launch") && line.ends_with("; my-agent"), "{line}");
    assert_eq!(file, None);
}

#[test]
fn an_ended_card_names_what_the_pane_was() {
    let home = Path::new("/Users/me");
    let at = |kind| PaneLaunch { kind, dir: PathBuf::from("/Users/me/src/api") };
    assert_eq!(describe(&at(LaunchKind::Shell), home), "Shell in ~/src/api");
    assert_eq!(
        describe(&at(LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Claude))), home),
        "Claude Code in ~/src/api"
    );
    assert_eq!(describe(&at(LaunchKind::Agent("developer".into())), home), "developer agent");
}

#[test]
fn a_pane_is_announced_by_what_it_runs_where_and_its_state() {
    let home = Path::new("/Users/me");
    let at = |kind| PaneContent::Session(PaneLaunch { kind, dir: PathBuf::from("/Users/me/src/api") });
    let focused = SpokenState { focused: true, ..SpokenState::default() };
    assert_eq!(spoken(&at(LaunchKind::Shell), home, focused), "Shell, ~/src/api, focused");
    assert_eq!(spoken(&at(LaunchKind::Editor), home, SpokenState::default()), "Editor, ~/src/api");
    assert_eq!(
        spoken(&at(LaunchKind::Runner(RunnerKey::Cli(RunnerKind::Claude))), home, SpokenState::default()),
        "Claude Code, ~/src/api"
    );
    let ended = SpokenState { ended: true, ..SpokenState::default() };
    assert_eq!(spoken(&at(LaunchKind::Agent("developer".into())), home, ended), "developer agent, ~/src/api, ended");
    let all = SpokenState { focused: true, zoomed: true, ended: false };
    assert_eq!(spoken(&PaneContent::Main, home, all), "Project view, zoomed, focused");
    let choosing = PaneContent::Choosing { dir: PathBuf::from("/tmp") };
    assert_eq!(spoken(&choosing, home, focused), "New pane, choose what to run, focused");
}

/// The POSIX shell launch lines run under: `/bin/sh`, Git's `sh.exe` on Windows.
fn sh() -> String {
    shelbi_core::platform::posix_shell().to_string_lossy().into_owned()
}
