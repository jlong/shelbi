//! What a session pane runs: the load menu's choice turned into a command,
//! a directory and an environment (`Plans/split-panes.md`, section 4).
//!
//! [`resolve`] is the one entry point. It takes a [`PaneLaunch`] (Shell,
//! Editor, Runner or Agent, and the directory the split asked for) and the
//! machine's facts ([`LaunchEnv`]), and gives back the [`PaneSpawn`] a
//! [`PaneConnector`](crate::session::PaneConnector) spawns, or the reason
//! it can't ([`LaunchRefused`]: a program that isn't installed, an agent in
//! a tab with no project). It reads no files and spawns nothing, so every
//! rule is unit-tested; [`LaunchEnv::live`] gathers the facts.
//!
//! - **Shell**: the login shell (`$SHELL -l`), as a shell tab runs it.
//! - **Editor**: the resolved editor ([`editor_plan`]): `editor:` when it
//!   is a command, then `$EDITOR`, then vim. An `editor:` app can't run in
//!   a pane, so it falls back the same way and the menu says so. Editors
//!   that browse a folder get `.`.
//! - **Runner**: the coding CLI as the project configures that runner, run
//!   interactively with none of Shelbi's task flags.
//! - **Agent**: the agent's resolved runner, model and effort, with its
//!   composed instructions plus [`PANE_ADDENDUM`], delivered through the
//!   runner's system prompt where it has one (Claude) and otherwise as the
//!   opening message. Agent panes are held to the main-branch commit
//!   guard (`SHELBI_MANAGED_CONTEXT`).
//!
//! Every pane gets `SHELBI_PANE`, and `SHELBI_PROJECT` when it has one.
//! A directory that no longer exists falls back to its nearest existing
//! parent ([`existing_dir`]), and the pane's first line says so.

use std::fmt;
use std::path::{Path, PathBuf};

use shelbi_agent::RunnerAdapter;
use shelbi_client::PaneMeta;
use shelbi_core::{AgentManifest, AgentRunnerSpec, Project, PromptInjectionKind, RunnerKind};
use shelbi_state::{EditorSource, ToolChoice};

use super::{LaunchKind, PaneContent, PaneId, PaneLaunch, RunnerKey};
use crate::session::PaneSpawn;

/// What an agent opened in a pane is told after its own instructions: it
/// works for the user in this session, not on a dispatched task.
pub const PANE_ADDENDUM: &str = "You were opened in a pane by the user, not dispatched on a task. \
There is no task id, ready marker or handoff. Take requests from the user in this session.";

/// The agent a pane never offers: a second orchestrator would answer to
/// nobody.
pub const ORCHESTRATOR_AGENT: &str = "orchestrator";

/// Where an editor's setting lives, for the "isn't installed" message.
pub const EDITOR_SETTING: &str = "Settings ▸ General";

/// Reads a project's agents: their composed instructions and manifests.
/// [`ProjectAgents`] reads them from the project's `agents/` folder.
pub trait AgentSource: Send + Sync {
    /// `_shared/preamble.md` plus the agent's `instructions.md`.
    fn prompt(&self, agent: &str) -> Result<String, String>;
    /// The agent's `agent.yaml`, when it has one.
    fn manifest(&self, agent: &str) -> Result<Option<AgentManifest>, String>;
    /// The project's agent names, sorted (the orchestrator among them).
    fn names(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
}

/// The [`AgentSource`] over a project's `agents/` folder.
pub struct ProjectAgents {
    pub project: String,
}

impl AgentSource for ProjectAgents {
    fn prompt(&self, agent: &str) -> Result<String, String> {
        shelbi_state::compose_agent_prompt(&self.project, agent).map_err(|e| e.to_string())
    }

    fn manifest(&self, agent: &str) -> Result<Option<AgentManifest>, String> {
        shelbi_state::load_agent_manifest(&self.project, agent).map_err(|e| e.to_string())
    }

    fn names(&self) -> Result<Vec<String>, String> {
        shelbi_state::list_agents(&self.project).map_err(|e| e.to_string())
    }
}

/// The project a pane belongs to, as [`resolve`] needs it.
pub struct ProjectEnv {
    /// The project's id.
    pub name: String,
    pub config: Project,
    /// Its checkout on this machine (its local machine's `work_dir`): where
    /// a pane falls back to when its directory is gone.
    pub checkout: Option<PathBuf>,
    pub agents: Box<dyn AgentSource>,
    /// Where an agent's instructions are written for a runner that reads
    /// them from a file (aider's `--message-file`).
    pub prompt_dir: PathBuf,
}

/// The facts a launch is resolved against.
pub struct LaunchEnv {
    /// The tab's project; `None` in a desktop shell tab.
    pub project: Option<ProjectEnv>,
    /// What a Shell pane runs: the login shell (`$SHELL -l`, else the
    /// platform's; on Windows the Default shell setting's, [`ShellSpec::argv`]).
    ///
    /// [`ShellSpec::argv`]: crate::launch::shell::ShellSpec::argv
    pub shell_argv: Vec<String>,
    /// The user's home folder.
    pub home: PathBuf,
    /// `config.yaml`'s `editor:`.
    pub editor_setting: Option<ToolChoice>,
    /// `$EDITOR`.
    pub editor_env: Option<String>,
    /// The login shell's `PATH`, where programs are looked for.
    pub path_dirs: Vec<PathBuf>,
}

impl LaunchEnv {
    /// This machine's facts, and `project`'s config and agents. Blocking:
    /// it reads the user and project config and captures the login `PATH`
    /// (cached per process).
    pub fn live(project: Option<&str>) -> Result<LaunchEnv, String> {
        let login = crate::launch::shell::ShellSpec::login();
        let project = match project.filter(|p| !p.is_empty()) {
            None => None,
            Some(name) => {
                let config = shelbi_state::load_project(name).map_err(|e| e.to_string())?;
                let checkout = crate::launch::shell::shell_dir(
                    &crate::launch::shell::ShellPlace::Project,
                    &config.machines,
                    &config.workspaces,
                )
                .ok()
                .flatten();
                let prompt_dir = shelbi_state::project_dir(name).map_err(|e| e.to_string())?.join("panes");
                Some(ProjectEnv {
                    name: name.to_string(),
                    config,
                    checkout,
                    agents: Box::new(ProjectAgents { project: name.to_string() }),
                    prompt_dir,
                })
            }
        };
        Ok(LaunchEnv {
            project,
            shell_argv: login.argv(),
            home: shelbi_core::home_dir().unwrap_or_else(|| PathBuf::from("/")),
            editor_setting: shelbi_state::load_user_config().ok().and_then(|c| c.editor),
            editor_env: std::env::var("EDITOR").ok(),
            path_dirs: shelbi_state::tools::login_path_dirs(),
        })
    }

    /// The tab's project config, when it has one.
    pub fn project_config(&self) -> Option<&Project> {
        self.project.as_ref().map(|p| &p.config)
    }

    /// Whether `program` (a bare name, or a path) can be run: on the login
    /// `PATH`, or an executable file where a path says.
    pub fn installed(&self, program: &str) -> bool {
        if program.contains('/') {
            return shelbi_state::tools::is_executable_file(Path::new(program));
        }
        shelbi_state::tools::find_on_path(program, &self.path_dirs).is_some()
    }
}

/// What a pane will run, ready to spawn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedLaunch {
    pub spawn: PaneSpawn,
    /// Files to write before spawning (`path`, `contents`): an agent's
    /// instructions for a runner that reads them from a file.
    pub files: Vec<(PathBuf, String)>,
}

impl ResolvedLaunch {
    /// Write [`Self::files`]. Blocking.
    pub fn write_files(&self) -> std::io::Result<()> {
        for (path, contents) in &self.files {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, contents)?;
        }
        Ok(())
    }
}

/// Why a launch can't start. It rides the relay's `pane` service when a far
/// machine refuses one.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchRefused {
    /// Its program isn't on the login `PATH`. `from` says where it came
    /// from: [`EDITOR_SETTING`] for an editor, the runner's name otherwise.
    NotInstalled { program: String, from: String },
    /// An Agent in a tab with no project (a desktop shell tab).
    NoProject,
    /// The orchestrator, which a pane never runs.
    Orchestrator,
    /// A generic runner the project doesn't configure (any more).
    UnknownRunner(String),
    /// The agent's instructions or manifest couldn't be read.
    Agent { agent: String, error: String },
    /// A shell that runs on another of the project's machines, asked of this
    /// one.
    Elsewhere(String),
}

impl fmt::Display for LaunchRefused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchRefused::NotInstalled { program, from } => write!(f, "`{program}` isn't installed (from {from})"),
            LaunchRefused::NoProject => f.write_str("Open a project tab to use its agents."),
            LaunchRefused::Orchestrator => f.write_str("The orchestrator can't run in a pane."),
            LaunchRefused::UnknownRunner(name) => write!(f, "This project has no runner named {name}."),
            LaunchRefused::Agent { agent, error } => write!(f, "Couldn't read the {agent} agent: {error}"),
            LaunchRefused::Elsewhere(machine) => write!(f, "This shell runs on {machine}, not here."),
        }
    }
}

/// Resolve `launch` for the pane `pane`. See the module docs.
pub fn resolve(env: &LaunchEnv, pane: &PaneId, launch: &PaneLaunch) -> Result<ResolvedLaunch, LaunchRefused> {
    let checkout = env.project.as_ref().and_then(|p| p.checkout.as_deref());
    let asked = under_home(&launch.dir, &env.home);
    let place = existing_dir(&asked, checkout, &env.home);
    let notice = place.notice(&env.home);

    let mut vars = vec![("SHELBI_PANE".to_string(), pane.to_string())];
    if let Some(project) = &env.project {
        vars.push(("SHELBI_PROJECT".to_string(), project.name.clone()));
    }
    let mut files = Vec::new();

    let argv = match &launch.kind {
        // Another machine's shell is never this machine's to start.
        LaunchKind::WorkspaceShell(shell) if shell.machine.is_some() => {
            return Err(LaunchRefused::Elsewhere(shell.machine.clone().unwrap_or_default()))
        }
        LaunchKind::Shell | LaunchKind::WorkspaceShell(_) => env.shell_argv.clone(),
        LaunchKind::Editor => {
            let plan = editor_plan(env.editor_setting.as_ref(), env.editor_env.as_deref());
            let program = program_of(&plan.command);
            if !env.installed(&program) {
                return Err(LaunchRefused::NotInstalled { program, from: EDITOR_SETTING.to_string() });
            }
            let line = if shelbi_state::tools::editor_opens_directory(&plan.command) {
                format!("{} .", plan.command)
            } else {
                plan.command.clone()
            };
            shell_line(line)
        }
        LaunchKind::Runner(key) => {
            let spec = runner_spec(env.project_config(), key)?;
            require_installed(env, &spec, &runner_name(key))?;
            shell_line(shelbi_agent::launch_command(&spec))
        }
        LaunchKind::Agent(agent) => {
            let project = env.project.as_ref().ok_or(LaunchRefused::NoProject)?;
            if agent == ORCHESTRATOR_AGENT {
                return Err(LaunchRefused::Orchestrator);
            }
            let refused = |error: String| LaunchRefused::Agent { agent: agent.clone(), error };
            let manifest = project.agents.manifest(agent).map_err(refused)?;
            let (kind, spec) = agent_runner(&project.config, agent, manifest.as_ref());
            require_installed(env, &spec, crate::settings::agents::runner_label(kind))?;
            let instructions = project.agents.prompt(agent).map_err(refused)?;
            let prompt = format!("{}\n\n{PANE_ADDENDUM}\n", instructions.trim_end());
            let prompt_file = project.prompt_dir.join(format!("{pane}.md"));
            let (line, file) = agent_line(&spec, &prompt, &prompt_file);
            files.extend(file);
            vars.push(("SHELBI_AGENT".to_string(), agent.clone()));
            vars.push(("SHELBI_MANAGED_CONTEXT".to_string(), "1".to_string()));
            shell_line(line)
        }
    };

    Ok(ResolvedLaunch {
        spawn: PaneSpawn {
            cwd: place.dir.clone(),
            argv: with_first_line(argv, notice),
            env: vars,
            pane: Some(PaneMeta { kind: launch.kind.token(), dir: asked }),
        },
        files,
    })
}

/// `line` run by the POSIX shell (`/bin/sh`; Git's `sh.exe` on Windows), so a configured command's quoting and an
/// OpenCode launch's leading variable work as they do for dispatch.
fn shell_line(line: String) -> Vec<String> {
    vec![sh(), "-c".to_string(), line]
}

/// The POSIX shell launch lines run under.
fn sh() -> String {
    shelbi_core::platform::posix_shell().to_string_lossy().into_owned()
}

/// `argv`, printing `line` first when there is one (the deleted-directory
/// notice), then running in its place.
fn with_first_line(argv: Vec<String>, line: Option<String>) -> Vec<String> {
    let Some(line) = line else { return argv };
    let mut out = vec![
        sh(),
        "-c".to_string(),
        r#"printf '%s\n' "$1"; shift; exec "$@""#.to_string(),
        "sh".to_string(),
        line,
    ];
    out.extend(argv);
    out
}

/// A command line's program: its first word.
pub(crate) fn program_of(command: &str) -> String {
    command.split_whitespace().next().unwrap_or("").to_string()
}

/// `spec`'s program must be installed; `from` names it if it isn't.
fn require_installed(env: &LaunchEnv, spec: &AgentRunnerSpec, from: &str) -> Result<(), LaunchRefused> {
    let program = program_of(&spec.command);
    if env.installed(&program) {
        Ok(())
    } else {
        Err(LaunchRefused::NotInstalled { program, from: from.to_string() })
    }
}

/// A runner spec with only a command (a kind the project doesn't
/// configure, run as its default CLI).
fn bare_spec(command: &str) -> AgentRunnerSpec {
    AgentRunnerSpec {
        command: command.to_string(),
        flags: Vec::new(),
        prompt_injection: None,
        dialog_signatures: Vec::new(),
        integration: None,
    }
}

/// The runner spec a Runner pane runs: the project's runner of that kind
/// (its command and flags), else the kind's default CLI; a generic runner
/// by the name the project gives it.
pub fn runner_spec(project: Option<&Project>, key: &RunnerKey) -> Result<AgentRunnerSpec, LaunchRefused> {
    match key {
        RunnerKey::Cli(kind) => project
            .and_then(|p| p.runner_for_kind(*kind))
            .cloned()
            .or_else(|| kind.default_command().map(bare_spec))
            .ok_or_else(|| LaunchRefused::UnknownRunner(kind.as_str().to_string())),
        RunnerKey::Generic(name) => project
            .and_then(|p| p.runner(name))
            .cloned()
            .ok_or_else(|| LaunchRefused::UnknownRunner(name.clone())),
    }
}

/// A Runner row's name: the CLI's ("Claude Code"), or a generic runner's
/// own.
pub fn runner_name(key: &RunnerKey) -> String {
    match key {
        RunnerKey::Cli(kind) => crate::settings::agents::runner_label(*kind).to_string(),
        RunnerKey::Generic(name) => name.clone(),
    }
}

/// The runner an agent launches on (`resolve_agent_launch`: the project's
/// `agents.<name>.runner`, else its `agent.yaml`'s `preferred_runner`,
/// else Claude), with its resolved model and effort as flags.
pub fn agent_runner(project: &Project, agent: &str, manifest: Option<&AgentManifest>) -> (RunnerKind, AgentRunnerSpec) {
    let resolved = shelbi_core::resolve_agent_launch(project, agent, manifest, None);
    let spec = project
        .runner_for_kind(resolved.kind)
        .cloned()
        .unwrap_or_else(|| bare_spec(resolved.kind.default_command().unwrap_or("claude")));
    let adapter = RunnerAdapter::for_spec(&spec);
    let spec = adapter.with_model(&spec, resolved.model.as_deref());
    let spec = adapter.with_reasoning_effort(&spec, resolved.effort);
    (resolved.kind, spec)
}

/// An agent's command line with its instructions delivered, and the file
/// they were written to when the runner reads them from one.
fn agent_line(spec: &AgentRunnerSpec, prompt: &str, prompt_file: &Path) -> (String, Option<(PathBuf, String)>) {
    let launch = shelbi_agent::launch_command(spec);
    let escaped = shelbi_agent::shell_escape(prompt);
    if RunnerAdapter::for_spec(spec).is_claude() {
        return (format!("{launch} --append-system-prompt {escaped}"), None);
    }
    let injection = spec
        .prompt_injection
        .clone()
        .unwrap_or_else(|| shelbi_core::default_prompt_injection(&spec.command));
    let flag = injection.flag.as_deref().map(shelbi_agent::shell_escape).unwrap_or_default();
    match injection.kind {
        PromptInjectionKind::PositionalArg => (format!("{launch} {escaped}"), None),
        PromptInjectionKind::FlagValue => (format!("{launch} {flag} {escaped}"), None),
        PromptInjectionKind::FlagFile => {
            let path = shelbi_agent::shell_escape(&prompt_file.to_string_lossy());
            (format!("{launch} {flag} {path}"), Some((prompt_file.to_path_buf(), prompt.to_string())))
        }
        // A runner that reads its first prompt from stdin, or only from a
        // paste, has no launch-time route the pane's terminal leaves free.
        // It starts without them, and says so.
        PromptInjectionKind::Stdin | PromptInjectionKind::Paste => {
            let note = shelbi_agent::shell_escape(&format!(
                "shelbi: {} takes no instructions at launch; this agent starts without them",
                program_of(&spec.command)
            ));
            (format!("printf '%s\\n' {note}; {launch}"), None)
        }
    }
}

/// What a pane's Editor runs ([`editor_plan`]), and what the menu row says
/// about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorPlan {
    /// The command line (it may carry flags: `emacs -nw`).
    pub command: String,
    /// The editor's name (`Neovim`).
    pub name: String,
    pub note: EditorNote,
}

/// Why the plan's editor is the one it is, when that needs saying.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorNote {
    /// `editor:` (or `$EDITOR`) names it.
    Chosen,
    /// Nothing is set: Shelbi's default.
    Default,
    /// `editor:` is an app, which opens in its own window: the pane runs
    /// the `$EDITOR` / vim fallback instead.
    InsteadOfApp { app: String },
}

impl EditorPlan {
    /// The load menu row's detail: `Neovim`, `Vim (default)`, `Vim (Zed
    /// opens in its own window)`.
    pub fn detail(&self) -> String {
        match &self.note {
            EditorNote::Chosen => self.name.clone(),
            EditorNote::Default => format!("{} (default)", self.name),
            EditorNote::InsteadOfApp { app } => format!("{} ({app} opens in its own window)", self.name),
        }
    }
}

/// What a pane's Editor runs, from `editor:` (`setting`) and `$EDITOR`
/// (`env`): the command `editor:` names, else `$EDITOR`, else vim. An app
/// can't run in a pane, so `editor:` set to one falls back past it, as
/// every pane editor does (`shelbi_state::resolve_editor`).
pub fn editor_plan(setting: Option<&ToolChoice>, env: Option<&str>) -> EditorPlan {
    let setting = setting.cloned().and_then(ToolChoice::normalized);
    let (command, note) = match setting {
        Some(ToolChoice::Command(command)) => (command, EditorNote::Chosen),
        other => {
            let (command, source) = shelbi_state::resolve_editor_source(None, env);
            let note = match (other, source) {
                (Some(ToolChoice::App { app }), _) => EditorNote::InsteadOfApp {
                    app: shelbi_state::tools::app_display_name(&app),
                },
                (_, EditorSource::Default) => EditorNote::Default,
                _ => EditorNote::Chosen,
            };
            (command, note)
        }
    };
    EditorPlan { name: shelbi_state::tools::command_display_name(&command), command, note }
}

/// Where a pane starts when the directory it asked for is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingDir {
    /// The directory it starts in.
    pub dir: PathBuf,
    /// The one it asked for, when that one is gone.
    pub missing: Option<PathBuf>,
}

impl ExistingDir {
    /// The pane's first line when its directory was gone:
    /// `shelbi: ~/src/api/build was deleted; starting in ~/src/api`.
    pub fn notice(&self, home: &Path) -> Option<String> {
        let missing = self.missing.as_ref()?;
        let tilde = |p: &Path| crate::add_project_wizard::tilde(p, Some(home));
        Some(format!("shelbi: {} was deleted; starting in {}", tilde(missing), tilde(&self.dir)))
    }
}

/// `dir` with a leading `~` as `home`. A client on another machine knows a
/// folder here as this machine's listing writes it (`~/src/api`), and
/// nothing past this reads a `~`.
pub fn under_home(dir: &Path, home: &Path) -> PathBuf {
    match dir.strip_prefix("~") {
        Ok(rest) if rest.as_os_str().is_empty() => home.to_path_buf(),
        Ok(rest) => home.join(rest),
        Err(_) => dir.to_path_buf(),
    }
}

/// `dir` if it is a directory; else its nearest existing parent (short of
/// the filesystem root); else the project's checkout; else `home`; else
/// `/` (catalog row 11).
pub fn existing_dir(dir: &Path, checkout: Option<&Path>, home: &Path) -> ExistingDir {
    if dir.is_dir() {
        return ExistingDir { dir: dir.to_path_buf(), missing: None };
    }
    let parent = dir.ancestors().skip(1).find(|p| p.parent().is_some() && p.is_dir());
    let fallback = parent
        .or_else(|| checkout.filter(|c| c.is_dir()))
        .or_else(|| Some(home).filter(|h| h.is_dir()))
        .unwrap_or(Path::new("/"));
    ExistingDir { dir: fallback.to_path_buf(), missing: Some(dir.to_path_buf()) }
}

/// What a session pane runs, in a word: `Shell`, `Claude Code`,
/// `developer agent`.
pub fn program_label(kind: &LaunchKind) -> String {
    match kind {
        LaunchKind::Shell | LaunchKind::WorkspaceShell(_) => "Shell".to_string(),
        LaunchKind::Editor => "Editor".to_string(),
        LaunchKind::Runner(key) => runner_name(key),
        LaunchKind::Agent(agent) => format!("{agent} agent"),
    }
}

/// What a session pane was, for its ended card: `Shell in ~/src/api`,
/// `Claude Code in ~/src/api`, `developer agent`.
pub fn describe(launch: &PaneLaunch, home: &Path) -> String {
    match &launch.kind {
        LaunchKind::Agent(_) => program_label(&launch.kind),
        kind => format!("{} in {}", program_label(kind), place_label(launch, home)),
    }
}

/// Where a session pane runs: its folder (`~/src/api`), and its machine when
/// that isn't the tab's (`/srv/api on mac2`). `home` is the tab's machine's,
/// so it shortens no other machine's folder.
fn place_label(launch: &PaneLaunch, home: &Path) -> String {
    match launch.kind.machine() {
        Some(machine) => format!("{} on {machine}", launch.dir.display()),
        None => crate::add_project_wizard::tilde(&launch.dir, Some(home)),
    }
}

/// How a pane is announced to a screen reader (VoiceOver on macOS, Orca on
/// Linux): what it runs, where, and its state, comma-separated, as in
/// "Shell, ~/src/api, focused" or "developer agent, ~/src/api, ended".
/// `running` is the program in front of a shell pane's shell, which its header
/// names in the shell's place.
pub fn spoken(content: &PaneContent, running: Option<&str>, home: &Path, state: SpokenState) -> String {
    let mut parts = match content {
        PaneContent::Main => vec!["Project view".to_string()],
        PaneContent::Choosing { .. } => vec!["New pane, choose what to run".to_string()],
        PaneContent::Simulator(sim) => vec![format!("{} simulator", sim.device)],
        PaneContent::Session(launch) => {
            let runs = running.map_or_else(|| program_label(&launch.kind), str::to_string);
            vec![runs, place_label(launch, home)]
        }
    };
    if state.ended {
        parts.push("ended".to_string());
    }
    if state.zoomed {
        parts.push("zoomed".to_string());
    }
    if state.focused {
        parts.push("focused".to_string());
    }
    parts.join(", ")
}

/// A pane's state, for [`spoken`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SpokenState {
    /// It has the keyboard.
    pub focused: bool,
    /// It fills the tab while the others are hidden.
    pub zoomed: bool,
    /// Its program ended and it shows its ended card.
    pub ended: bool,
}

/// Whether a Runner row can launch: its program is on the login `PATH`
/// (catalog row 17). The load menu dims a row that can't.
pub fn runner_availability(env: &LaunchEnv, key: &RunnerKey) -> Availability {
    match runner_spec(env.project_config(), key) {
        Ok(spec) => availability(env, &spec),
        Err(_) => Availability::Missing { program: runner_name(key) },
    }
}

/// Whether an Agent row can launch: its runner's program is on the login
/// `PATH` (catalog row 18).
pub fn agent_availability(env: &LaunchEnv, agent: &str) -> Availability {
    let Some(project) = &env.project else {
        return Availability::NoProject;
    };
    let manifest = project.agents.manifest(agent).ok().flatten();
    let (_, spec) = agent_runner(&project.config, agent, manifest.as_ref());
    availability(env, &spec)
}

fn availability(env: &LaunchEnv, spec: &AgentRunnerSpec) -> Availability {
    let program = program_of(&spec.command);
    if env.installed(&program) {
        Availability::Ready
    } else {
        Availability::Missing { program }
    }
}

/// Whether a load-menu row can launch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Ready,
    /// Its program isn't installed: the row is dimmed, "not installed".
    Missing { program: String },
    /// An Agent row in a tab with no project.
    NoProject,
}

/// The agents an Agent menu lists, from the project's agent names: every
/// one but the orchestrator, in order.
pub fn pane_agents(names: impl IntoIterator<Item = String>) -> Vec<String> {
    names.into_iter().filter(|n| n != ORCHESTRATOR_AGENT).collect()
}

impl LaunchKind {
    /// The token `meta.json` records and `shelbi session ls` shows:
    /// `shell`, `editor`, `runner:<runner>`, `agent:<agent>`.
    pub fn token(&self) -> String {
        match self {
            LaunchKind::Shell | LaunchKind::WorkspaceShell(_) => "shell".to_string(),
            LaunchKind::Editor => "editor".to_string(),
            LaunchKind::Runner(RunnerKey::Cli(kind)) => format!("runner:{}", kind.as_str()),
            LaunchKind::Runner(RunnerKey::Generic(name)) => format!("runner:{name}"),
            LaunchKind::Agent(agent) => format!("agent:{agent}"),
        }
    }
}

#[cfg(test)]
#[path = "launch_tests.rs"]
pub(super) mod tests;
