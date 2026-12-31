use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Workspace / Session

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub name: String,
    #[serde(default)]
    pub projects: Vec<SessionProject>,
    #[serde(default)]
    pub startup: Vec<yaml_serde::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionProject {
    pub name: String,
    #[serde(default)]
    pub machines: Vec<String>,
}

// ---------------------------------------------------------------------------
// Project
//
// Fields are grouped into three buckets that determine which YAML file they
// belong to under [`ConfigMode::InRepo`]:
//
// * **Shared** — safe to commit to the project repo. In global mode these
//   sit alongside everything else in `~/.shelbi/projects/<name>.yaml`; in
//   in-repo mode they live in `<repo>/.shelbi/project.yaml`.
// * **User-local** — per-machine or per-developer state that must never be
//   committed. In global mode they share the same YAML as the shared
//   fields; in in-repo mode they move to `~/.shelbi/projects/<name>/local.yaml`.
// * **Runtime** — populated after the YAML is loaded (never serialized).
//
// The bucket lists in [`SHARED_PROJECT_FIELDS`] and [`LOCAL_PROJECT_FIELDS`]
// (below) drive the split-mode parse/serialize helpers on `Project`. Keep
// them in sync with the field order here.
//
// See `Plans/in-repo-vs-global-project-config.md`.

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Project {
    // --- shared -----------------------------------------------------------
    /// Machine-facing project **id**. Keys the on-disk folder
    /// (`~/.shelbi/projects/<id>/`), the settings file, the tmux session,
    /// the event-log `project=` field, `--project` / `$SHELBI_PROJECT`
    /// matching, and every state key. It is derived from the config file's
    /// basename at load time — `~/.shelbi/projects/shelbi.yaml` → `shelbi`
    /// — and is **never** read from a YAML key, so it is `#[serde(skip)]`.
    /// The loader ([`shelbi_state::load_project`]) fills it in and validates
    /// it with the id rules; a hand-built `Project` must set it explicitly.
    #[serde(skip)]
    pub name: String,
    /// Free-form human **label** for the project, read from the YAML `name:`
    /// key. Unlike the id it has no charset rules — uppercase, spaces, and
    /// punctuation are all fine. `None` when the YAML omits `name:`, in which
    /// case [`Project::display_label`] falls back to the id. Elided from the
    /// wire form when unset so a minimal project YAML round-trips cleanly.
    #[serde(rename = "name", default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Deprecated alias for [`label`](Self::label), read from the legacy
    /// `display_name:` key. Accepted for one release with a load-time
    /// deprecation warning and dropped in the next. When both it and `name`
    /// are present it *wins* as the label (it was explicitly the label under
    /// the old two-key shape). See [`Project::display_label`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default = "default_branch")]
    pub default_branch: String,
    /// Project-level default workflow for tasks that omit `workflow:`.
    /// When absent, Shelbi uses the built-in [`DEFAULT_WORKFLOW_NAME`]
    /// for backwards compatibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_workflow: Option<String>,
    /// Which YAML layout this project uses on disk. See [`ConfigMode`].
    /// `None` (the default) means [`ConfigMode::Global`] — the historical
    /// single-YAML shape — and is elided from the wire form so existing
    /// projects don't grow an extra key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_mode: Option<ConfigMode>,
    pub orchestrator: OrchestratorSpec,
    pub agent_runners: std::collections::BTreeMap<String, AgentRunnerSpec>,
    /// Optional GitHub repo URL (e.g. `git@github.com:owner/repo.git`)
    /// recorded by the project-setup wizard. Informational for now — the
    /// merge `--pr` flow still resolves the remote via local git config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_url: Option<String>,
    /// How often the orchestrator polls each workspace pane for state changes.
    #[serde(default = "default_workspace_poll_interval_secs")]
    pub workspace_poll_interval_secs: u64,
    /// How often the hub poller runs its GitHub-merge reconcile pass — the
    /// sweep that advances a review-category task straight to done when its
    /// PR was merged on GitHub out-of-band (skipping the local merge, which
    /// GitHub already did). Default 900s (15 min); this pass shells out to
    /// `gh` per in-review task, so it runs on its own slow clock, never the
    /// `workspace_poll_interval_secs` tick. Set to `0` to disable it. See
    /// [`Project::github_reconcile_interval`].
    #[serde(default = "default_github_reconcile_interval_secs")]
    pub github_reconcile_interval_secs: u64,
    /// Explicit project-wide permission ceiling for launched agents. When
    /// **unset** (`None`), shelbi passes no `--permission-mode` on the runner
    /// command line and renders no `defaultMode` into the workspace settings,
    /// so the launched agent runs under the user's own
    /// `~/.claude/settings.json` `permissions.defaultMode` — shelbi stops
    /// mediating a value nobody asked it to set. Set it only to impose a
    /// concrete ceiling: an explicitly-set value clamps every agent's
    /// requested `permissions_mode` downward (never up), and is passed on the
    /// CLI as the authoritative signal. See [`crate::clamp_permission_mode`]
    /// and [`crate::resolve_agent_launch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_permissions_mode: Option<String>,
    /// Optional override for the path to the per-project workspace settings
    /// template. When `None`, the default at
    /// `~/.shelbi/projects/<name>/workspace-settings.json.template` is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_settings_template: Option<PathBuf>,
    /// Zen Mode configuration: which checks to run, how long to wait on
    /// CI, and which paths require human review even in Zen Mode.
    #[serde(default)]
    pub zen: ZenConfig,
    /// Periodic heartbeat the hub-side poller writes into
    /// `~/.shelbi/events.log` so the orchestrator's `events tail --follow`
    /// watch has a guaranteed recurring trigger when the board is quiet. It is
    /// the single idle tick that also carries liveness — the standalone
    /// keepalive is retired. Default `60s` base backing off to a `5m` cap; set
    /// to `off` to disable. See [`HeartbeatConfig`].
    #[serde(default)]
    pub heartbeat: HeartbeatConfig,
    /// Hub disk-management knobs: the size cap on the hub checkout's shared
    /// Rust `target/` (above which a Zen probe clears it before building) and
    /// the free-space threshold below which the heartbeat and `shelbi status`
    /// warn. Both default to 20 GiB; absent on existing projects, which pick
    /// up the binary defaults with no YAML change. Elided from the wire form
    /// when it is the default so existing project YAMLs don't grow a key on
    /// round-trip. See [`DiskConfig`].
    #[serde(default, skip_serializing_if = "DiskConfig::is_default")]
    pub disk: DiskConfig,
    /// Project-level git config: where workspace branches are based and how
    /// `shelbi merge` (and Zen Mode's auto-merge path) integrates them
    /// back. `base_branch` falls back to [`Project::default_branch`] when
    /// unset, so existing project YAMLs keep working without a `git:`
    /// block. See [`GitConfig`] and [`Project::base_branch`] /
    /// [`Project::merge_strategy`].
    #[serde(default)]
    pub git: GitConfig,
    /// Review-panel config: today just the **View Diff** escape hatch
    /// ([`ReviewConfig::diff_command`]) for a diff tool that reviews a
    /// revision range instead of git's `--dir-diff` directory pair. Absent
    /// on existing projects, in which case View Diff keeps the default
    /// `git difftool -d -y` path. See [`ReviewConfig`] and
    /// [`Project::review_diff_command`].
    #[serde(default, skip_serializing_if = "ReviewConfig::is_default")]
    pub review: ReviewConfig,
    /// Config for the `shelbi __session` process (remove-tmux session backend).
    /// Today just the opt-in full raw output log
    /// ([`SessionConfig::raw_output_log`]). Absent on existing projects, in
    /// which case the raw log stays off. Elided from the wire form when it is
    /// the default so existing project YAMLs don't grow a key on round-trip.
    /// See [`SessionConfig`].
    #[serde(default, skip_serializing_if = "SessionConfig::is_default")]
    pub session: SessionConfig,
    /// Which board backend this project's issues live in. Absent ⇒
    /// [`IssueTrackerBackend::FileSystem`] (today's markdown-on-disk board),
    /// so every existing project keeps working untouched. Only
    /// `file_system` resolves to a live store today; the remote backends
    /// (`github` / `jira` / `linear`) parse and validate but resolve to a
    /// typed "not yet implemented". Elided from the wire form when it is the
    /// default so existing project YAMLs don't grow a key on round-trip. See
    /// [`IssueTrackerConfig`] and `Plans/pluggable-task-stores.md` §2 + D1.
    #[serde(default, skip_serializing_if = "IssueTrackerConfig::is_default")]
    pub issue_tracker: IssueTrackerConfig,
    /// The project's runner **fleet**, keyed by canonical [`RunnerKind`]: one
    /// entry per kind is the concrete launcher (the evolution of
    /// [`agent_runners`](Self::agent_runners)), optionally carrying a house
    /// `model` / `reasoning_effort` authoritative for every agent of that kind.
    /// Kind → concrete runner is a direct lookup (no indirection). Additive:
    /// empty on existing projects, which keep resolving through the legacy
    /// `agent_runners` bridge in [`Project::runner_for_kind`]. See
    /// [`crate::agent_manifest::resolve_agent_launch`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runners: BTreeMap<RunnerKind, ProjectRunnerConfig>,
    /// Per-agent project overrides, keyed by the agent's directory name. Today
    /// this carries only `runner:` — which runner *kind* the project pins that
    /// agent onto (authoritative over the manifest's `preferred_runner`). There
    /// is deliberately no per-agent model/effort block: per-agent
    /// differentiation comes from each agent's manifest, and a house model is
    /// set once at the kind level in [`runners`](Self::runners).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<String, ProjectAgentConfig>,
    /// What counts as a release: the git tags matching a glob, drawn as
    /// markers on the Changelog page's timeline. `None` (the default, and
    /// every new project's) means no releases; nothing guesses a pattern.
    /// A malformed block never fails the load: the Changelog page and
    /// `shelbi config lint` report it. See [`crate::releases`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub releases: Option<crate::releases::ReleasesConfig>,
    /// Where the project's docs live and whether the hub syncs it on its
    /// own. `None` (every existing project's) means no docs until one is
    /// asked for, which then gets the default `branch` mode. See
    /// [`crate::docs`]. Read from the legacy `wiki:` key too (the block's
    /// name before Documentation was called that), which the config upgrade
    /// renames to `docs:` on the hub's next boot.
    #[serde(default, alias = "wiki", skip_serializing_if = "Option::is_none")]
    pub docs: Option<crate::docs::DocsConfig>,
    /// Where the project's changelog is stored. `None` means no changelog
    /// until one is set up, except for a project that already has entries
    /// in its state folder, which counts as `state`. A block that doesn't
    /// parse reads as `None` (it never fails the load; `shelbi config lint`
    /// reports it). See [`crate::changelog`].
    #[serde(
        default,
        deserialize_with = "crate::changelog::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub changelog: Option<crate::changelog::ChangelogConfig>,
    /// The image the project's tab shows in the desktop app, and an optional
    /// one for dark mode. `None` means none was ever set; a removed one is
    /// [`crate::IconSetting::Removed`]. A value that isn't an icon reads as
    /// `None` (`shelbi config lint` reports it). See [`crate::icon`].
    #[serde(
        default,
        deserialize_with = "crate::icon::lenient",
        skip_serializing_if = "Option::is_none"
    )]
    pub icon: Option<crate::icon::IconSetting>,

    // --- user-local -------------------------------------------------------
    pub repo: String,
    pub machines: Vec<Machine>,
    #[serde(default)]
    pub editor: Option<String>,
    /// Fixed pool of workspace agents available to this project. Each owns a
    /// stable worktree on its machine; the orchestrator routes tasks to
    /// workspaces by name. See [`WorkspaceSpec`].
    ///
    /// Accepts the legacy `workers:` key as an alias for one release; new
    /// projects materialized by the wizard / `shelbi init` emit
    /// `workspaces:`. See `shelbi_state::load_project` for the
    /// one-shot deprecation warning that fires when the legacy key is read.
    #[serde(default, alias = "workers")]
    pub workspaces: Vec<WorkspaceSpec>,

    // --- runtime ----------------------------------------------------------
    /// Project-shape signals discovered at load time (Cargo workspace,
    /// Next.js, Docker, …). Populated by [`Project::detect_shapes`] when
    /// the project YAML is loaded; serialization is skipped so the on-disk
    /// form stays declarative. Drives the auto-extended danger-paths list
    /// in [`danger_paths_for_project`].
    #[serde(skip)]
    pub detected_shapes: Vec<ProjectShape>,
}

/// How this project's configuration is laid out on disk.
///
/// * [`ConfigMode::Global`] (the default and current behavior): everything
///   lives under `~/.shelbi/projects/<name>/`, with the project YAML at
///   `~/.shelbi/projects/<name>.yaml`.
/// * [`ConfigMode::InRepo`]: shared fields live in
///   `<repo>/.shelbi/project.yaml` (committed to git); user-local fields
///   live in `~/.shelbi/projects/<name>/local.yaml` (never committed).
///
/// The variant lives in whichever YAML the discovery code finds first, so
/// the value on `Project::config_mode` is really "the mode implied by the
/// file we loaded from" — see `Plans/in-repo-vs-global-project-config.md`
/// §Resolved decisions.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ConfigMode {
    #[default]
    Global,
    InRepo,
}

/// YAML keys that belong in the *shared* half of a split project config.
/// Matches the order of the shared fields on [`Project`].
pub const SHARED_PROJECT_FIELDS: &[&str] = &[
    "name",
    "display_name",
    "default_branch",
    "default_workflow",
    "config_mode",
    "orchestrator",
    "agent_runners",
    "github_url",
    "workspace_poll_interval_secs",
    "github_reconcile_interval_secs",
    "workspace_permissions_mode",
    "workspace_settings_template",
    "zen",
    "heartbeat",
    "disk",
    "git",
    "review",
    "session",
    "issue_tracker",
    "runners",
    "agents",
    "releases",
    "docs",
    "changelog",
    "icon",
    // The `docs:` block's legacy name, so a project YAML the config upgrade
    // hasn't renamed yet still routes it to the shared half.
    "wiki",
    // The sidebar's project nav (Settings ▸ Navigation, [`crate::NavView`]),
    // and the order its views draw in.
    ProjectTreeKey::Nav.as_str(),
    ProjectTreeKey::NavOrder.as_str(),
];

/// A top-level project-YAML key that isn't a [`Project`] field: whoever needs
/// it reads it off the file's YAML tree ([`ProjectTreeKey::get`]).
///
/// This is the one list of such keys. The code that reads and saves them and
/// `shelbi config lint` all go by it, since a parse into [`Project`] calls
/// every one of them unknown. A new key goes here, in its half of the split
/// ([`SHARED_PROJECT_FIELDS`] or [`LOCAL_PROJECT_FIELDS`]), and in the
/// linter's match over these, which checks its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectTreeKey {
    /// `nav:`, the views the sidebar shows ([`crate::NavConfig`]).
    Nav,
    /// `nav_order:`, the order it draws them in.
    NavOrder,
}

impl ProjectTreeKey {
    /// Every key.
    pub const ALL: [ProjectTreeKey; 2] = [ProjectTreeKey::Nav, ProjectTreeKey::NavOrder];

    /// The YAML spelling.
    pub const fn as_str(self) -> &'static str {
        match self {
            ProjectTreeKey::Nav => "nav",
            ProjectTreeKey::NavOrder => "nav_order",
        }
    }

    /// The key a YAML name names; `None` for anything else.
    pub fn parse(name: &str) -> Option<ProjectTreeKey> {
        ProjectTreeKey::ALL.into_iter().find(|key| key.as_str() == name)
    }

    /// The key's value in a project YAML's tree; `None` when the key is
    /// missing or null, which both mean unset.
    pub fn get(self, tree: &yaml_serde::Value) -> Option<&yaml_serde::Value> {
        debug_assert!(ProjectTreeKey::ALL.contains(&self), "{self:?} isn't in ProjectTreeKey::ALL");
        tree.get(self.as_str()).filter(|value| !value.is_null())
    }
}

/// YAML keys that belong in the *user-local* half of a split project
/// config. Includes the legacy `workers` alias so a misplaced legacy key
/// still routes to the right side of the split.
///
/// The user-local half may also say `git.host:`, and nothing else of the
/// `git:` block: where the repository is hosted as this machine worked it out
/// ([`local_git_host_only`]). The shared half's own `git.host:` wins over it.
pub const LOCAL_PROJECT_FIELDS: &[&str] = &["repo", "machines", "editor", "workspaces", "workers"];

/// One blocking-dialog signature: a substring that, when present in a
/// workspace pane's captured text, means the runner is frozen on an
/// interactive prompt (usage-limit, workspace-trust, permission-confirm, …)
/// that no hook or pane-title marker will ever clear on its own. The hub
/// poller matches these against its `tmux capture-pane` sample so a stall
/// surfaces as an event instead of sitting invisible behind a stale
/// `shelbi:working` title.
///
/// `kind` is the short token that lands in the emitted event
/// (`reason=dialog:<kind>`); `pattern` is matched case-insensitively as a
/// plain substring. Several signatures may share a `kind` (e.g. two
/// wordings of the same trust prompt).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DialogSignature {
    pub kind: String,
    pub pattern: String,
}

impl DialogSignature {
    pub fn new(kind: impl Into<String>, pattern: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            pattern: pattern.into(),
        }
    }
}

/// Built-in blocking-dialog signatures for a runner, keyed on the runner's
/// executable basename. Used when the runner declares no `dialog_signatures`
/// of its own, so the common cases work with zero config. Returns an empty
/// list for unknown runners — an unrecognized runner simply gets no dialog
/// detection until the user adds signatures in project.yaml.
///
/// The `claude` set covers the interactive dialogs seen to freeze a whole
/// board in practice: the first-run workspace-trust prompt, a tool-permission
/// confirm, and the interactive question/selection widget claude renders for
/// an `AskUserQuestion`-style prompt. That widget draws neither the idle input
/// box nor the busy spinner, so without a signature a worker that asks a
/// question in a headless workspace blocks silently forever while its pane
/// title still reads `shelbi:working` (observed live 2026-08-12: a slot sat on
/// a scope-question widget for ~42 minutes with nothing surfacing it). The
/// footer strings (`Enter to select`, `n to add notes`) are the widget's stable
/// chrome across single- vs multi-line prompt variants, and — like every other
/// signature here — the substring match is vetoed by an active input box / busy
/// footer, so a pane merely *showing* the words (editing this code, a diff,
/// chat about the feature) is never flagged.
///
/// The usage-limit stall is deliberately *not* a signature here. A plain
/// substring like "usage limit reached" matches any pane that merely mentions
/// the phrase — a worker editing usage-limit code, docs, or this very file —
/// and would falsely pause the workspace (observed in practice). It's instead
/// detected structurally by [`crate`]'s consumer via
/// `shelbi_orchestrator::ready::detect_usage_limit`, which anchors on claude's
/// actual modal chrome (the numbered `Stop and wait for limit to reset` menu
/// option) rather than a bare substring, and drives a first-class *paused*
/// workspace state (✋ badge) instead of a generic `blocked` advisory.
pub fn default_dialog_signatures(command: &str) -> Vec<DialogSignature> {
    match RunnerKind::from_command(command) {
        RunnerKind::Claude => vec![
            DialogSignature::new("trust", "Do you trust the files"),
            DialogSignature::new("trust", "trust this folder"),
            // The "Allow reads outside the working directories?" prompt a
            // resumed (or any) session raises on its first tool call that
            // reaches outside the worktree. Listed BEFORE the generic
            // `permission` confirm so the more specific `reads-outside` kind
            // wins the first-match scan even when this modal also shows an
            // `Enter to confirm` footer — that names the dialog in events.log
            // (`reason=dialog:reads-outside`) instead of a bare
            // `dialog:permission`, so the orchestrator knows exactly which hand
            // answer is needed. Not auto-answered by the readiness probe: unlike
            // trusting shelbi's own worktree, allowing reads *outside* it is a
            // real scope expansion that must stay a human/orchestrator call.
            DialogSignature::new("reads-outside", "reads outside the working director"),
            // One-time notices and settings choices Claude Code puts up on
            // its own (observed 2026-12-15: "Autocompact now defaults to 400k
            // tokens", Apply / Keep, Esc closes). Not permission prompts, so
            // the orchestrator may close them with Esc. Any other select
            // dialog that asks no permission question is reported as
            // `notice` too (`detect_blocking_dialog`); this names the one
            // seen even if its wording grows a question.
            DialogSignature::new("notice", "Autocompact now defaults"),
            // Claude Code's select-dialog footer. A tool-permission prompt
            // asks `Do you want to …?` above it; one that doesn't is a
            // notice (`detect_blocking_dialog` renames it).
            DialogSignature::new("permission", "Enter to confirm"),
            // Interactive question/selection widget (`AskUserQuestion`). Two
            // anchors so single- and multi-select variants both match: the
            // single-select footer's `Enter to select`, and the `n to add
            // notes` affordance present across variants. Listed after the
            // permission confirm: a multi-select widget that shows `Enter to
            // confirm` (and asks no permission question) falls through the
            // footer to this kind in `detect_blocking_dialog`. Detection order
            // is otherwise first-match, so the earlier trust / permission
            // kinds win when their wording is also present.
            DialogSignature::new("question", "Enter to select"),
            DialogSignature::new("question", "to add notes"),
        ],
        // OpenCode reports its own permission prompts and questions through
        // the Shelbi plugin (`shelbi:blocked`), so no screen scrape is needed.
        // Grok, Antigravity, Pi, and unrecognized runners have no Claude modal
        // scrape signatures.
        RunnerKind::Codex
        | RunnerKind::OpenCode
        | RunnerKind::Grok
        | RunnerKind::Antigravity
        | RunnerKind::Pi
        | RunnerKind::Generic => Vec::new(),
    }
}

pub fn default_prompt_injection(command: &str) -> PromptInjectionSpec {
    match RunnerKind::from_command(command) {
        RunnerKind::Claude | RunnerKind::Codex | RunnerKind::Grok | RunnerKind::Pi => {
            PromptInjectionSpec::positional_arg()
        }
        // OpenCode's positional argument is the project directory; its TUI
        // takes the first prompt as `--prompt <text>` and submits it itself.
        RunnerKind::OpenCode => PromptInjectionSpec::flag_value("--prompt"),
        // Antigravity (`agy`) uses `--prompt` / `-p` for non-interactive print
        // mode and `--prompt-interactive` / `-i` for an interactive initial
        // prompt.
        RunnerKind::Antigravity => PromptInjectionSpec::flag_value("--prompt-interactive"),
        // Among unrecognized runners, `aider` reads its prompt from a file;
        // every other runner gets the stdin default.
        RunnerKind::Generic => {
            let base = Path::new(command)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(command);
            match base {
                "aider" => PromptInjectionSpec::flag_file("--message-file"),
                _ => PromptInjectionSpec::stdin(),
            }
        }
    }
}

/// How often the hub poller emits a `project=<name> heartbeat` line into
/// `~/.shelbi/events.log`. The heartbeat is the orchestrator's fallback
/// trigger — `events tail --follow` may sit silent for hours on a quiet
/// board, and a recurring line guarantees the watch wakes up to check
/// active tasks even when no real transition has fired.
///
/// The cadence is **adaptive** (see the poller's `maybe_emit_heartbeat`):
/// [`interval`](HeartbeatConfig::interval) is the standard cadence used
/// whenever there's supervisable work in flight, and while the board is
/// quiescent the poller doubles the interval each idle tick up to
/// [`max`](HeartbeatConfig::max). This type just carries the two bounds; the
/// back-off state machine lives in the poller.
///
/// On disk the value is either a bare duration scalar (`heartbeat: 60s`,
/// interval-only with the default cap), the literal `off`, or a map that
/// sets both bounds (`heartbeat: { interval: 60s, max: 5m }`). Durations are
/// `45s` / `3m` / `1h`; bare integers are rejected — there's no implicit
/// unit. See `HEARTBEAT_DEFAULT` / `HEARTBEAT_MAX_DEFAULT` for the defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeartbeatConfig {
    /// Heartbeats disabled entirely.
    Off,
    /// Heartbeats enabled. `interval` is the standard cadence; `max` is the
    /// cap the interval backs off to (doubling each idle tick) while the
    /// board is quiescent. A `max <= interval` effectively pins the cadence
    /// at `interval` — no back-off.
    On { interval: Duration, max: Duration },
}

/// Default standard heartbeat cadence: 60 seconds. This single tick is both the
/// idle liveness signal and the reconcile/sweep trigger — with the standalone
/// keepalive retired, the absence of any stream line (a real event *or* a
/// heartbeat) past this interval plus a grace margin is what tells a consumer
/// the producing follower has died. 60s is frequent enough that a dead follower
/// is caught quickly, yet a busy board suppresses it entirely (a real event in
/// the interval stands in for it), so an active hub never pays the chatter.
pub const HEARTBEAT_DEFAULT: Duration = Duration::from_secs(60);

/// Default back-off cap: 5 minutes. On a fully quiescent board the interval
/// doubles each idle tick (60s → 2m → 4m → 5m) but never exceeds this, so a
/// quiet hub emits one line at most every 5 minutes while still sweeping for a
/// silently-stuck task — and worst-case dead-follower detection is ≈ the cap.
pub const HEARTBEAT_MAX_DEFAULT: Duration = Duration::from_secs(300);

impl Default for HeartbeatConfig {
    fn default() -> Self {
        HeartbeatConfig::On {
            interval: HEARTBEAT_DEFAULT,
            max: HEARTBEAT_MAX_DEFAULT,
        }
    }
}

impl HeartbeatConfig {
    /// Interval-only constructor: the standard cadence with the default
    /// back-off cap. The bare-scalar config form (`heartbeat: 3m`) and every
    /// call site that only cares about the base cadence build through here.
    pub fn every(interval: Duration) -> Self {
        HeartbeatConfig::On {
            interval,
            max: HEARTBEAT_MAX_DEFAULT,
        }
    }

    /// The standard cadence, or `None` if heartbeats are off.
    pub fn interval(&self) -> Option<Duration> {
        match self {
            HeartbeatConfig::Off => None,
            HeartbeatConfig::On { interval, .. } => Some(*interval),
        }
    }

    /// The back-off cap, or `None` if heartbeats are off. Clamped to be at
    /// least the standard interval, so a misconfigured `max < interval` can't
    /// make the poller's "double, capped at max" step hand back a cadence
    /// shorter than standard.
    pub fn max(&self) -> Option<Duration> {
        match self {
            HeartbeatConfig::Off => None,
            HeartbeatConfig::On { interval, max } => Some((*max).max(*interval)),
        }
    }
}

/// Render a duration in the compact `45s` / `3m` / `1h` form the config uses.
fn format_heartbeat_duration(d: Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 {
        return "0s".to_string();
    }
    if secs.is_multiple_of(3600) {
        format!("{}h", secs / 3600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Parse a bare duration token (`45s`, `3m`, `1h`). Rejects bare integers,
/// unknown units, and zero. Shared by the scalar and map config forms.
fn parse_heartbeat_duration(s: &str) -> std::result::Result<Duration, String> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("heartbeat: empty duration — use `45s`, `3m`, or `1h`".to_string());
    }
    // Require an explicit unit suffix. Without one we'd have to guess
    // (seconds? minutes?) and a bug like `heartbeat: 3` silently becoming
    // three-of-the-wrong-unit is exactly the foot-gun this type avoids.
    let last = trimmed.chars().last().unwrap();
    let (num_part, mult) = match last {
        's' | 'S' => (&trimmed[..trimmed.len() - last.len_utf8()], 1u64),
        'm' | 'M' => (&trimmed[..trimmed.len() - last.len_utf8()], 60u64),
        'h' | 'H' => (&trimmed[..trimmed.len() - last.len_utf8()], 3_600u64),
        _ => {
            return Err(format!(
                "heartbeat `{s}`: missing unit — use `s`, `m`, `h` (e.g. `45s`, `3m`, `1h`) or `off`"
            ));
        }
    };
    let n: u64 = num_part
        .trim()
        .parse()
        .map_err(|_| format!("heartbeat `{s}`: not a number followed by `s`/`m`/`h`"))?;
    if n == 0 {
        return Err(format!(
            "heartbeat `{s}`: zero interval — use `off` to disable"
        ));
    }
    let secs = n
        .checked_mul(mult)
        .ok_or_else(|| format!("heartbeat `{s}`: duration overflows"))?;
    Ok(Duration::from_secs(secs))
}

impl std::fmt::Display for HeartbeatConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HeartbeatConfig::Off => f.write_str("off"),
            HeartbeatConfig::On { interval, max } => {
                // Compact scalar when the cap is the default; otherwise show
                // both bounds so a log/CLI reader can see the back-off cap.
                if *max == HEARTBEAT_MAX_DEFAULT {
                    f.write_str(&format_heartbeat_duration(*interval))
                } else {
                    write!(
                        f,
                        "{} (max {})",
                        format_heartbeat_duration(*interval),
                        format_heartbeat_duration(*max)
                    )
                }
            }
        }
    }
}

impl std::str::FromStr for HeartbeatConfig {
    type Err = String;
    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return Err("heartbeat: empty string — use a duration like `3m` or `off`".to_string());
        }
        if trimmed.eq_ignore_ascii_case("off") {
            return Ok(HeartbeatConfig::Off);
        }
        Ok(HeartbeatConfig::every(parse_heartbeat_duration(trimmed)?))
    }
}

impl Serialize for HeartbeatConfig {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            HeartbeatConfig::Off => s.serialize_str("off"),
            HeartbeatConfig::On { interval, max } => {
                // Collapse to the bare-scalar form when the cap is the default
                // so existing `heartbeat: 3m` configs round-trip unchanged and
                // the common case stays a one-liner. A non-default cap forces
                // the explicit `{ interval, max }` map.
                if *max == HEARTBEAT_MAX_DEFAULT {
                    s.serialize_str(&format_heartbeat_duration(*interval))
                } else {
                    use serde::ser::SerializeMap;
                    let mut m = s.serialize_map(Some(2))?;
                    m.serialize_entry("interval", &format_heartbeat_duration(*interval))?;
                    m.serialize_entry("max", &format_heartbeat_duration(*max))?;
                    m.end()
                }
            }
        }
    }
}

impl<'de> Deserialize<'de> for HeartbeatConfig {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        // Accept both the bare scalar (`3m` / `off`) and the map form
        // (`{ interval: 60s, max: 5m }`). Every field of the map is optional
        // so a partial map fills the rest from defaults.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Scalar(String),
            Map {
                #[serde(default)]
                interval: Option<String>,
                #[serde(default)]
                max: Option<String>,
            },
        }
        use serde::de::Error as _;
        match Wire::deserialize(d)? {
            Wire::Scalar(s) => s.parse().map_err(D::Error::custom),
            Wire::Map { interval, max } => {
                // `interval: off` disables the heartbeat regardless of `max`.
                if interval
                    .as_deref()
                    .is_some_and(|iv| iv.trim().eq_ignore_ascii_case("off"))
                {
                    return Ok(HeartbeatConfig::Off);
                }
                let interval = match interval {
                    Some(iv) => parse_heartbeat_duration(&iv).map_err(D::Error::custom)?,
                    None => HEARTBEAT_DEFAULT,
                };
                let max = match max {
                    Some(mx) => parse_heartbeat_duration(&mx).map_err(D::Error::custom)?,
                    None => HEARTBEAT_MAX_DEFAULT,
                };
                Ok(HeartbeatConfig::On { interval, max })
            }
        }
    }
}

fn default_branch() -> String {
    "main".to_string()
}

// ---------------------------------------------------------------------------
// Git config (base branch + merge strategy)

/// Project-level git config: which branch to base feature branches on
/// and how to integrate them back. Stored under the `git:` key in the
/// project YAML; absent altogether on existing projects, in which case
/// every field falls back to its default.
///
/// `base_branch` is intentionally `Option` so old YAMLs that only carry
/// the top-level `default_branch:` keep working — the accessor
/// [`Project::base_branch`] resolves the effective value.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitConfig {
    /// Branch to base workspace branches on and target when merging. When
    /// `None`, callers fall back to [`Project::default_branch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// Full branch-name **template** for generated task branches — the
    /// preferred alternative to [`branch_prefix`]. When a task omits
    /// `branch:` frontmatter and this is set, the generated branch is this
    /// template rendered through `{{var}}` substitution (`{{github_user}}`,
    /// `{{id}}`, plus the task's frontmatter params) and then validated. So
    /// `branch: '{{github_user}}/{{id}}'` yields e.g. `jlong/fix-login`.
    ///
    /// Mutually exclusive with [`branch_prefix`]: a single `git:` block may
    /// declare one or the other, never both (enforced by
    /// [`GitConfig::validate_branch_exclusivity`]). Workflow-level `git:`
    /// blocks override the project block, as with every git field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Prefix for generated task branches — the secondary alternative to
    /// [`branch`]. When a task omits `branch:`, Shelbi cuts
    /// `<branch_prefix>/<task-id>`. Workflow-level `git:` blocks may
    /// override this field; when no config supplies it, the orchestrator
    /// falls back to the authenticated GitHub username.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_prefix: Option<String>,
    /// How `shelbi merge` (and Zen Mode's auto-merge path) integrates a
    /// workspace branch back into [`Project::base_branch`]. Default
    /// [`MergeStrategy::Squash`] preserves the historical behavior.
    #[serde(default)]
    pub merge_strategy: MergeStrategy,
    /// Where the project's repository is hosted, which decides whether
    /// merging goes through GitHub (`gh pr merge`, PRs opened at handoff, CI
    /// polled) or stays a plain git merge. `None` (the default, and what
    /// every existing project has) means auto: Shelbi reads the hub
    /// checkout's `origin` and calls the project on GitHub when it points at
    /// GitHub. Read from the project's `git:` block only; a workflow's
    /// `git:` block can't move a project off GitHub. `none` says the project
    /// has no repository at all, and is never the answer auto gives. See
    /// [`GitHost`] and [`Project::git_host`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<GitHost>,
}

/// Where a project's repository lives, as the `git.host` key in the project
/// YAML spells it. See [`GitConfig::host`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum GitHost {
    /// On GitHub: PRs at handoff, merges through `gh pr merge`, CI polled.
    Github,
    /// Not on GitHub (no remote, or a remote on another host): merges are
    /// plain git merges in the hub checkout, and nothing calls `gh`.
    Local,
    /// No Git: the project is a plain folder, on purpose. Nothing runs `git`
    /// in it, even when the folder sits inside some other repository. A
    /// Shelbi from before this value refuses to load the project, which is
    /// right: ignoring it would treat the folder as a GitHub project.
    #[serde(rename = "none")]
    NoGit,
}

impl GitHost {
    /// The YAML wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            GitHost::Github => "github",
            GitHost::Local => "local",
            GitHost::NoGit => "none",
        }
    }
}

impl GitConfig {
    /// Reject a `git:` block that declares **both** [`branch`](GitConfig::branch)
    /// and [`branch_prefix`](GitConfig::branch_prefix) — the two are mutually
    /// exclusive branch-naming strategies. `scope` names the offending
    /// workflow/project so the error points at the file to fix.
    pub fn validate_branch_exclusivity(&self, scope: &str) -> crate::Result<()> {
        if self.branch.is_some() && self.branch_prefix.is_some() {
            return Err(crate::Error::GitBranchConflict {
                scope: scope.to_string(),
            });
        }
        Ok(())
    }
}

/// Project-level review-panel config. Stored under the `review:` key in the
/// project YAML; absent altogether on existing projects, in which case every
/// field falls back to its default and the review sidebar's **View Diff**
/// keeps the historical `git difftool -d -y` behavior.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewConfig {
    /// Command template the review sidebar's **View Diff** runs *instead of*
    /// the default `git difftool -d -y <base> HEAD`.
    ///
    /// The default path uses git's dir-diff mode (`-d`), which invokes the
    /// configured `diff.tool` with **two directory paths**. A tool that
    /// instead reviews a **revision range** (e.g. `skim`, whose CLI is
    /// `skim <base> <head>`) cannot interpret those directories, so it
    /// renders nothing and leaks git warnings into the pane. Set this to the
    /// tool's revision-range invocation to bypass dir-diff entirely.
    ///
    /// Placeholders, substituted before the command is run:
    /// * `{worktree}` — the workspace worktree the diff is taken in (the
    ///   command is also run with that directory as its cwd),
    /// * `{base}` — `merge-base(base_branch, HEAD)`, the fork point, and
    /// * `{head}` — `HEAD`.
    ///
    /// `{base}` and `{head}` are exactly the range `shelbi diff` reports, so
    /// `skim {base} {head}` reviews the same changeset the default path does.
    /// When `None` (the common case) View Diff uses `git difftool -d -y`, so
    /// existing setups are unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_command: Option<String>,
}

impl ReviewConfig {
    /// Whether this block is entirely default (no fields set), so the
    /// serializer can elide the `review:` key on a project that never
    /// configured it and existing YAMLs round-trip without growing a key.
    pub fn is_default(&self) -> bool {
        *self == ReviewConfig::default()
    }
}

/// Project-level config for the `shelbi __session` process (the remove-tmux
/// session backend). Stored under the `session:` key in the project YAML;
/// absent altogether on existing projects, in which case every field falls
/// back to its default.
///
/// This block is **additive and backward-compatible**: a project YAML with no
/// `session:` key deserializes to [`SessionConfig::default`] (the raw log off),
/// so existing installs need no config-upgrade self-heal — there is no shipped
/// template to re-sync, only a new optional key a user opts into.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionConfig {
    /// Keep a **full raw output log** of every byte a session's child writes,
    /// at `~/.shelbi/sessions/<id>/raw.log`. Off by default: for full-screen
    /// agents the raw stream is mostly repaint noise and it captures anything
    /// pasted into the pane, so it is a deliberate per-project opt-in for
    /// debugging. The in-memory scrollback and the bounded recent-bytes ring
    /// are always kept regardless of this flag; only the unbounded on-disk log
    /// is gated here.
    #[serde(default)]
    pub raw_output_log: bool,
}

impl SessionConfig {
    /// Whether this block is entirely default, so the serializer can elide the
    /// `session:` key on a project that never configured it and existing YAMLs
    /// round-trip without growing a key.
    pub fn is_default(&self) -> bool {
        *self == SessionConfig::default()
    }
}

/// How a workspace branch is integrated back into the base branch. Maps
/// 1:1 onto `gh pr merge --{squash,merge,rebase}` and the equivalent
/// local `git merge` / `git rebase` invocations.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MergeStrategy {
    /// Collapse the branch into a single commit on the base branch.
    /// Default — matches the original hardcoded behavior of `shelbi
    /// merge` and Zen Mode's auto-merge.
    #[default]
    Squash,
    /// Standard three-way merge — preserves every commit on the branch
    /// plus a merge commit on top.
    Merge,
    /// Replay the branch's commits on top of the base branch (no merge
    /// commit).
    Rebase,
}

impl MergeStrategy {
    /// The `gh pr merge` flag corresponding to this strategy: `--squash`,
    /// `--merge`, or `--rebase`. The hyphen-prefixed form matches what
    /// the existing call sites pass to `gh`.
    pub fn gh_flag(self) -> &'static str {
        match self {
            MergeStrategy::Squash => "--squash",
            MergeStrategy::Merge => "--merge",
            MergeStrategy::Rebase => "--rebase",
        }
    }

    /// Short label for diagnostics — matches the YAML wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            MergeStrategy::Squash => "squash",
            MergeStrategy::Merge => "merge",
            MergeStrategy::Rebase => "rebase",
        }
    }
}

impl std::fmt::Display for MergeStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which board backend a project's issues live in. The wire form is the
/// snake-case variant name (`file_system` | `github` | `jira` | `linear`).
/// `file_system` (`shelbi_state::FileSystemStore`) and `github`
/// (`shelbi_state::github_store`) both resolve to a live store today; `jira`
/// and `linear` parse and validate but resolve to a typed "not yet
/// implemented".
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IssueTrackerBackend {
    /// Today's markdown-on-disk board under
    /// `~/.shelbi/projects/<name>/tasks/`. The default: an absent
    /// `issue_tracker` block resolves here, so existing projects keep working.
    #[default]
    FileSystem,
    /// GitHub issues in a single repo (`shelbi_state::github_store`). Live
    /// today. Selector: [`GithubConnection::repo`].
    Github,
    /// Jira issues in a project. Stub: parses and validates, not yet resolvable.
    Jira,
    /// Linear issues for a team, narrowed by optional filters. Selector:
    /// [`LinearConnection`]. The API client lives in
    /// `shelbi_state::linear_client`; the store is being built on top of it.
    Linear,
}

impl IssueTrackerBackend {
    /// True when this backend lives behind the network rather than on local
    /// disk.
    ///
    /// Callers use this to decide whether a read is cheap. A local board is a
    /// directory read and can be listed freely on a render or poll cadence; a
    /// remote board is a paginated API sweep and must be cached and refreshed
    /// off the caller's thread (see `shelbi_state::issue_cache`). Listed
    /// explicitly rather than as `!= FileSystem` so a future local backend has
    /// to make a deliberate choice here.
    pub fn is_remote(self) -> bool {
        match self {
            IssueTrackerBackend::FileSystem => false,
            IssueTrackerBackend::Github | IssueTrackerBackend::Jira | IssueTrackerBackend::Linear => {
                true
            }
        }
    }

    /// The snake-case wire token for this backend — matches the YAML form and
    /// the string interpolated into validation / resolution errors.
    pub fn as_str(self) -> &'static str {
        match self {
            IssueTrackerBackend::FileSystem => "file_system",
            IssueTrackerBackend::Github => "github",
            IssueTrackerBackend::Jira => "jira",
            IssueTrackerBackend::Linear => "linear",
        }
    }
}

impl std::fmt::Display for IssueTrackerBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// GitHub backend connection facts. Carries only the **non-secret** repo
/// selector — the auth token is resolved out-of-band (`gh` keychain / env),
/// never a field in any committed file. See `Plans/pluggable-task-stores.md`
/// §4 + D2.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubConnection {
    /// `owner/repo` — which repo the issues live in. Required whenever the
    /// GitHub backend is selected; validated by
    /// [`IssueTrackerConfig::validate`].
    #[serde(default)]
    pub repo: String,
    /// Board rules: which of the repo's issues are on the board
    /// ([`crate::matching`]). Empty (and omitted) means every open issue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::matching::BoardRule>,
}

impl GithubConnection {
    /// A connection to `repo` with no board rules.
    pub fn for_repo(repo: impl Into<String>) -> Self {
        GithubConnection { repo: repo.into(), rules: Vec::new() }
    }
}

/// Jira backend connection facts (stub). No secret ever.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct JiraConnection {
    /// Jira project key (e.g. `PROJ`) — which project the issues live in.
    #[serde(default)]
    pub project: String,
}

/// Linear backend connection facts: the **filters** that pick which Linear
/// issues a project sees. No secret ever (the API key is resolved out-of-band,
/// see `shelbi_state::linear_client`).
///
/// ```yaml
/// issue_tracker:
///   backend: linear
///   linear:
///     team: ENG          # required: team key, name, or id
///     project: Shelbi    # optional: project name or id
///     label: shelbi      # optional: label name or id
///     assignee: me       # optional: `me` | email | user id
/// ```
///
/// `team` scopes everything (Linear statuses are per team). The optional
/// filters narrow the board further and are applied to every issue Shelbi
/// creates, so a new card lands inside the same view. Each value is a
/// human-friendly reference matched case-insensitively against the Linear
/// object's key / name / id; `shelbi_state::linear_client::resolve_filters`
/// turns them into ids. A `team`-only block (the original stub shape) still
/// parses: the three filters default to unset.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinearConnection {
    /// Linear team key, name, or id (e.g. `ENG`). Required whenever the Linear
    /// backend is selected; validated by [`IssueTrackerConfig::validate`].
    #[serde(default)]
    pub team: String,
    /// Optional Linear project (name or id) the board is narrowed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Optional issue label (name or id) the board is narrowed to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional assignee the board is narrowed to: `me` (the API key's owner),
    /// an email address, or a Linear user id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Board rules: which of the team's issues are on the board
    /// ([`crate::matching`]). Empty (and omitted) means the legacy filters
    /// above, or every team issue when none is set; see
    /// [`LinearConnection::effective_rules`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<crate::matching::BoardRule>,
}

impl LinearConnection {
    /// A connection scoped to `team` with no optional filters.
    pub fn for_team(team: impl Into<String>) -> Self {
        LinearConnection {
            team: team.into(),
            ..Default::default()
        }
    }

    /// The trimmed team reference, `None` when blank.
    pub fn team_ref(&self) -> Option<&str> {
        non_blank(Some(&self.team))
    }

    /// The trimmed project filter, `None` when unset or blank.
    pub fn project_ref(&self) -> Option<&str> {
        non_blank(self.project.as_ref())
    }

    /// The trimmed label filter, `None` when unset or blank.
    pub fn label_ref(&self) -> Option<&str> {
        non_blank(self.label.as_ref())
    }

    /// The trimmed assignee filter, `None` when unset or blank.
    pub fn assignee_ref(&self) -> Option<&str> {
        non_blank(self.assignee.as_ref())
    }

    /// Whether any legacy filter (`project`, `label`, `assignee`) is set.
    pub fn has_legacy_filters(&self) -> bool {
        self.project_ref().is_some() || self.label_ref().is_some() || self.assignee_ref().is_some()
    }

    /// The rules that decide this team's board (plan D10):
    ///
    /// - no `rules` ⇒ the legacy filters as one rule named
    ///   [`LEGACY_LINEAR_RULE_NAME`](crate::matching::LEGACY_LINEAR_RULE_NAME),
    ///   or no rules (everything in the team) when none is set;
    /// - `rules` and legacy filters together ⇒ the filters
    ///   keep their old meaning, "narrow the board": they are ANDed into
    ///   every include rule, and added as their own rule when no include
    ///   rule is enabled.
    pub fn effective_rules(&self) -> Vec<crate::matching::BoardRule> {
        use crate::matching::{legacy_linear_rule, Condition};
        let Some(legacy) = legacy_linear_rule(self) else {
            return self.rules.clone();
        };
        if self.rules.is_empty() {
            return vec![legacy];
        }
        let mut rules: Vec<_> = self
            .rules
            .iter()
            .cloned()
            .map(|mut rule| {
                if !rule.exclude {
                    let own = std::mem::take(&mut rule.matcher);
                    rule.matcher = Condition::All(vec![legacy.matcher.clone(), own]);
                }
                rule
            })
            .collect();
        if !rules.iter().any(|r| r.is_active_include()) {
            rules.push(legacy);
        }
        rules
    }

    /// This team with `rules` as its whole board, the legacy filters gone:
    /// what an edit to the board's rules means. `rules` starts from
    /// [`effective_rules`](Self::effective_rules), which holds the filters.
    pub fn with_board_rules(&self, rules: Vec<crate::matching::BoardRule>) -> LinearConnection {
        LinearConnection { team: self.team.clone(), rules, ..Default::default() }
    }

    /// This connection with the legacy `project` / `label` / `assignee`
    /// filters as board rules: `rules` becomes
    /// [`effective_rules`](Self::effective_rules) and the legacy fields are
    /// cleared, so the board is exactly the same. `None` when no legacy
    /// filter is set. Shelbi 0.17 and earlier don't read `rules`, so a
    /// project's file is only written this way when the user edits its rules.
    pub fn with_legacy_as_rules(&self) -> Option<LinearConnection> {
        self.has_legacy_filters().then(|| self.with_board_rules(self.effective_rules()))
    }

    /// This connection as a new one is written: its `project` / `label` /
    /// `assignee` as one board rule named after them
    /// ([`starter_rule`](crate::matching::starter_rule)), never the legacy
    /// fields. With rules already there the filters narrow each, as
    /// [`with_legacy_as_rules`](Self::with_legacy_as_rules) does.
    pub fn with_filters_as_rules(&self) -> LinearConnection {
        if !self.rules.is_empty() {
            return self.with_legacy_as_rules().unwrap_or_else(|| self.clone());
        }
        let rule = crate::matching::starter_rule(self.project_ref(), self.label_ref(), self.assignee_ref());
        LinearConnection { team: self.team.clone(), rules: rule.into_iter().collect(), ..Default::default() }
    }
}

fn non_blank(value: Option<&String>) -> Option<&str> {
    value.map(|v| v.trim()).filter(|v| !v.is_empty())
}

/// A project's `issue_tracker` block: which board backend is live plus its
/// per-backend, non-secret connection facts. An absent block deserializes to
/// the default (`file_system`, no connections), so existing projects keep
/// working; that default is elided from the wire form via
/// [`IssueTrackerConfig::is_default`].
///
/// The per-backend connection structs are independent options rather than an
/// enum-tagged union so that a user can keep a `github:` block staged while the
/// backend is still `file_system`, and so a `parse → serialize` round-trip
/// never drops a connection block the user wrote. [`IssueTrackerConfig::validate`]
/// checks only the *selected* backend's requirements.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueTrackerConfig {
    /// The live backend. Absent ⇒ [`IssueTrackerBackend::FileSystem`].
    #[serde(default)]
    pub backend: IssueTrackerBackend,
    /// GitHub connection facts — required when `backend: github`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github: Option<GithubConnection>,
    /// Jira connection facts — required when `backend: jira`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jira: Option<JiraConnection>,
    /// Linear connection facts — required when `backend: linear`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linear: Option<LinearConnection>,
    /// How often (seconds) the hub daemon's board-index refresh loop re-reads
    /// this project's board from the backend and rewrites
    /// `<project_dir>/board-index.json`. Absent ⇒ [`DEFAULT_ISSUE_REFRESH_SECS`]
    /// (30s); a `0` is treated as absent so a typo can't spin the loop. Only
    /// meaningful for a remote backend — the daemon skips `file_system`, whose
    /// local read is free. This is the value the Phase 3 budget governor
    /// scales. See [`IssueTrackerConfig::refresh_interval_secs`]. Kept an
    /// `Option` (not a defaulted scalar) so an absent value leaves
    /// [`is_default`](Self::is_default) — and therefore the elided wire form —
    /// untouched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_secs: Option<u64>,
    /// Rate-limit budget governor thresholds (Phase 3 §1 of
    /// `Plans/github-issue-caching-and-rate-limits.md`). Every field defaults, so
    /// an untouched block is the shipped policy; only meaningful for a remote
    /// backend. Kept a defaulted value (not an `Option`) with a
    /// `skip_serializing_if` so an all-default block stays elided from the wire
    /// form and leaves [`is_default`](Self::is_default) untouched.
    #[serde(default, skip_serializing_if = "BudgetConfig::is_default")]
    pub budget: BudgetConfig,
    /// How agents treat the tracker's issues ([`AgentRules`]): whether Zen may
    /// promote them out of backlog, and whether only the user's own issues may
    /// be started. Absent ⇒ today's behavior (Zen may promote, assigned only),
    /// and an all-default block stays elided from the wire form. Only meaningful
    /// for a remote backend; the filesystem board ignores it.
    #[serde(default, skip_serializing_if = "AgentRules::is_default")]
    pub agent_rules: AgentRules,
}

/// The `issue_tracker.agent_rules` block: how agents handle the issues on a
/// remote tracker (the connection flow's "How should agents handle issues
/// created in <Tracker>?" step, and Settings ▸ Issues).
///
/// ```yaml
/// issue_tracker:
///   agent_rules:
///     require_review: true   # Zen never promotes a tracker issue out of backlog
///     assigned_only: false   # an unassigned issue can be started (and is assigned to you)
/// ```
///
/// Both are plain booleans whose absent value is the behavior Shelbi had before
/// they existed, so a project that never set them behaves exactly as before.
/// The filesystem board has no tracker and is unaffected by either.
///
/// These are the project's; a board rule can override either for the issues it
/// matches. Don't decide about an issue from these alone: ask
/// `shelbi_state::StartPolicy`, which knows what each one is under.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentRules {
    /// "Require review before work starts": Zen never promotes
    /// a tracker issue out of backlog (`shelbi zen scan` and the digest's
    /// `zen_eligible` skip them), so a human moves each one to a ready status
    /// first. A human promotion dispatches as normal. Absent ⇒ `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub require_review: bool,
    /// "Only issues assigned to me": only issues assigned to the
    /// connected account can be started or dispatched. Off, an **unassigned**
    /// issue can be started too, and starting it assigns it to the user (as
    /// `--take` does). A teammate's issue stays off limits either way.
    /// Absent ⇒ `true`.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub assigned_only: bool,
}

impl Default for AgentRules {
    fn default() -> Self {
        AgentRules { require_review: false, assigned_only: true }
    }
}

impl AgentRules {
    /// True when both rules are at their defaults (the block is elided).
    pub fn is_default(&self) -> bool {
        *self == AgentRules::default()
    }
}

pub(crate) fn default_true() -> bool {
    true
}

pub(crate) fn is_true(v: &bool) -> bool {
    *v
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Default GraphQL points above which the daemon uses its configured refresh
/// cadence unthrottled (plan §6 governor table, top band).
pub const DEFAULT_BUDGET_GRAPHQL_HIGH: u64 = 2_000;
/// Default GraphQL points at/above which the daemon slows to
/// [`DEFAULT_BUDGET_SLOW_REFRESH_SECS`] rather than pausing (plan §6, middle
/// band `500 – 2,000`).
pub const DEFAULT_BUDGET_GRAPHQL_MEDIUM: u64 = 500;
/// Default GraphQL points below which reads are served from cache with a warning
/// (plan §6, bottom band `< 100`); between this and
/// [`DEFAULT_BUDGET_GRAPHQL_MEDIUM`] the index refresh is paused until the reset
/// while user-initiated single fetches still run.
pub const DEFAULT_BUDGET_GRAPHQL_LOW: u64 = 100;
/// Default throttled refresh cadence (seconds) for the `500 – 2,000` band.
pub const DEFAULT_BUDGET_SLOW_REFRESH_SECS: u64 = 120;
/// Default REST reserve: below this many REST requests remaining a mutating call
/// is refused up front (naming the reset time) rather than failing on a 403 deep
/// inside a transition (plan §6 "REST reserve for writes").
pub const DEFAULT_BUDGET_REST_RESERVE: u64 = 100;

/// The `issue_tracker.budget` block: the rate-limit governor's thresholds. Every
/// field is an `Option` folding to a shipped default (the constants above), so a
/// user overrides only what they mean to and an absent block is the default
/// policy. See `Plans/github-issue-caching-and-rate-limits.md` §6.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BudgetConfig {
    /// GraphQL points above which the configured refresh cadence runs
    /// unthrottled. Default [`DEFAULT_BUDGET_GRAPHQL_HIGH`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_high: Option<u64>,
    /// GraphQL points down to which the daemon slows (rather than pauses) the
    /// index refresh. Default [`DEFAULT_BUDGET_GRAPHQL_MEDIUM`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_medium: Option<u64>,
    /// GraphQL points below which reads are served from cache with a warning.
    /// Default [`DEFAULT_BUDGET_GRAPHQL_LOW`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql_low: Option<u64>,
    /// Throttled refresh cadence (seconds) for the middle GraphQL band. Default
    /// [`DEFAULT_BUDGET_SLOW_REFRESH_SECS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow_refresh_secs: Option<u64>,
    /// REST requests-remaining reserve below which a mutating call is refused up
    /// front. Default [`DEFAULT_BUDGET_REST_RESERVE`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rest_reserve: Option<u64>,
}

impl BudgetConfig {
    /// True when every field is unset — the untouched default. Drives the
    /// `skip_serializing_if` that keeps an all-default block off the wire.
    pub fn is_default(&self) -> bool {
        *self == BudgetConfig::default()
    }

    /// GraphQL "high" threshold, defaulted.
    pub fn graphql_high(&self) -> u64 {
        self.graphql_high.unwrap_or(DEFAULT_BUDGET_GRAPHQL_HIGH)
    }

    /// GraphQL "medium" threshold, defaulted.
    pub fn graphql_medium(&self) -> u64 {
        self.graphql_medium.unwrap_or(DEFAULT_BUDGET_GRAPHQL_MEDIUM)
    }

    /// GraphQL "low" threshold, defaulted.
    pub fn graphql_low(&self) -> u64 {
        self.graphql_low.unwrap_or(DEFAULT_BUDGET_GRAPHQL_LOW)
    }

    /// Throttled refresh cadence (seconds), defaulted.
    pub fn slow_refresh_secs(&self) -> u64 {
        self.slow_refresh_secs
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_BUDGET_SLOW_REFRESH_SECS)
    }

    /// REST write reserve, defaulted.
    pub fn rest_reserve(&self) -> u64 {
        self.rest_reserve.unwrap_or(DEFAULT_BUDGET_REST_RESERVE)
    }
}

/// Default cadence (seconds) of the daemon's board-index refresh loop when a
/// project's `issue_tracker.refresh_secs` is unset. 30s balances a promptly
/// fresh board against the per-tick API cost; the Phase 3 governor scales the
/// live value up as the token budget tightens.
pub const DEFAULT_ISSUE_REFRESH_SECS: u64 = 30;

/// Default board-index refresh cadence (seconds) for a **Linear** project.
/// Linear's per-key budget is counted in requests and in query complexity,
/// and one board read (a 100-issue page with its state, assignee, labels and
/// Shelbi attachment) costs a few thousand complexity points, so a minute
/// keeps the daemon's steady-state reads well inside the hourly allowance
/// while Shelbi's own writes still show at once (they write through).
pub const DEFAULT_LINEAR_REFRESH_SECS: u64 = 60;

impl IssueTrackerConfig {
    /// True when this is the untouched default (`file_system`, no connection
    /// blocks). Drives `skip_serializing_if` on [`Project::issue_tracker`] so an
    /// absent block stays absent across a load → save round-trip.
    pub fn is_default(&self) -> bool {
        *self == IssueTrackerConfig::default()
    }

    /// The board-index refresh cadence in seconds: the configured
    /// `refresh_secs` when set to a positive value, else the backend's
    /// default ([`DEFAULT_LINEAR_REFRESH_SECS`] for Linear,
    /// [`DEFAULT_ISSUE_REFRESH_SECS`] otherwise). A `0` (or absent) folds to
    /// the default so a misconfiguration can never turn the daemon's tick into
    /// a busy loop.
    pub fn refresh_interval_secs(&self) -> u64 {
        let default = match self.backend {
            IssueTrackerBackend::Linear => DEFAULT_LINEAR_REFRESH_SECS,
            _ => DEFAULT_ISSUE_REFRESH_SECS,
        };
        self.refresh_secs.filter(|&s| s > 0).unwrap_or(default)
    }

    /// The external-tracker connection blocks present in this config, by
    /// their YAML key, in a fixed order (`github`, `jira`, `linear`).
    pub fn connection_blocks(&self) -> Vec<&'static str> {
        let mut blocks = Vec::new();
        if self.github.is_some() {
            blocks.push("github");
        }
        if self.jira.is_some() {
            blocks.push("jira");
        }
        if self.linear.is_some() {
            blocks.push("linear");
        }
        blocks
    }

    /// The board rules of the live backend's block, as written (empty for
    /// `file_system`, Jira, or a missing block).
    pub fn rules(&self) -> &[crate::matching::BoardRule] {
        match self.backend {
            IssueTrackerBackend::Github => self.github.as_ref().map_or(&[], |g| &g.rules),
            IssueTrackerBackend::Linear => self.linear.as_ref().map_or(&[], |l| &l.rules),
            IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => &[],
        }
    }

    /// Whether the live backend is Linear with any of its legacy filters set
    /// ([`LinearConnection::has_legacy_filters`]).
    pub fn has_legacy_filters(&self) -> bool {
        self.backend == IssueTrackerBackend::Linear
            && self.linear.as_ref().is_some_and(LinearConnection::has_legacy_filters)
    }

    /// The rules that decide the live backend's board: GitHub's as written,
    /// Linear's with the legacy filters folded in
    /// ([`LinearConnection::effective_rules`]). Empty means everything in
    /// scope.
    pub fn effective_rules(&self) -> Vec<crate::matching::BoardRule> {
        match self.backend {
            IssueTrackerBackend::Github => self.github.as_ref().map(|g| g.rules.clone()).unwrap_or_default(),
            IssueTrackerBackend::Linear => {
                self.linear.as_ref().map(LinearConnection::effective_rules).unwrap_or_default()
            }
            IssueTrackerBackend::FileSystem | IssueTrackerBackend::Jira => Vec::new(),
        }
    }

    /// The board-rule findings `config lint` can make without the tracker
    /// ([`crate::matching::validate_tracker_rules`]).
    pub fn rule_diagnostics(
        &self,
        workflows: Option<&[String]>,
        terminal_statuses: Option<&[String]>,
    ) -> Vec<crate::matching::RuleDiagnostic> {
        crate::matching::validate_tracker_rules(self, workflows, terminal_statuses)
    }

    /// Validate the config, naming the bad field in the error.
    ///
    /// **One external integration per project.** At most one connection block
    /// (`github:`, `jira:`, `linear:`) may be present, and when the backend is
    /// an external tracker the block present must be that backend's: a stray
    /// block is an error naming it. `file_system` may keep a single staged
    /// block (what `shelbi issue-store migrate --to <that backend>` reads), and that
    /// staged block is not validated.
    ///
    /// Then the **selected** backend's facts: GitHub requires a well-formed
    /// `owner/repo`, Linear a non-empty `team`, Jira a non-empty `project`.
    pub fn validate(&self) -> crate::Result<()> {
        let blocks = self.connection_blocks();
        if blocks.len() > 1 {
            let keep = match self.backend {
                IssueTrackerBackend::FileSystem => None,
                external => Some(external.as_str()),
            };
            let stray: Vec<String> = blocks
                .iter()
                .filter(|b| Some(**b) != keep)
                .map(|b| format!("`{b}:`"))
                .collect();
            let present: Vec<String> = blocks.iter().map(|b| format!("`{b}:`")).collect();
            return Err(crate::Error::InvalidIssueTracker(format!(
                "issue_tracker has {} blocks, but a project connects to only one \
                 external tracker; remove {}",
                present.join(" and "),
                stray.join(" and "),
            )));
        }
        if let Some(&block) = blocks.first() {
            let backend = self.backend;
            if backend != IssueTrackerBackend::FileSystem && block != backend.as_str() {
                return Err(crate::Error::InvalidIssueTracker(format!(
                    "issue_tracker.{block} is set but the backend is `{backend}`; \
                     remove the `{block}:` block (a project connects to only one \
                     external tracker)"
                )));
            }
        }
        match self.backend {
            IssueTrackerBackend::FileSystem => Ok(()),
            IssueTrackerBackend::Github => {
                let repo = self
                    .github
                    .as_ref()
                    .map(|g| g.repo.trim())
                    .filter(|r| !r.is_empty())
                    .ok_or_else(|| {
                        crate::Error::InvalidIssueTracker(
                            "issue_tracker.github.repo is required for the `github` \
                             backend (expected `owner/repo`)"
                                .to_string(),
                        )
                    })?;
                if !is_valid_owner_repo(repo) {
                    return Err(crate::Error::InvalidIssueTracker(format!(
                        "issue_tracker.github.repo `{repo}` is malformed \
                         (expected `owner/repo`)"
                    )));
                }
                Ok(())
            }
            IssueTrackerBackend::Jira => {
                require_selector(
                    self.jira.as_ref().map(|j| j.project.as_str()),
                    "issue_tracker.jira.project",
                    "jira",
                )
            }
            IssueTrackerBackend::Linear => match self.linear.as_ref().and_then(|l| l.team_ref()) {
                Some(_) => Ok(()),
                None => Err(crate::Error::InvalidIssueTracker(
                    "issue_tracker.linear.team is required for the `linear` backend \
                     (a team key, name, or id; `shelbi tracker linear teams` lists them)"
                        .to_string(),
                )),
            },
        }
    }
}

/// Shared helper for the selector-only backends: require a non-empty selector, naming
/// the field and backend in the error.
fn require_selector(
    value: Option<&str>,
    field: &str,
    backend: &str,
) -> crate::Result<()> {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        Some(_) => Ok(()),
        None => Err(crate::Error::InvalidIssueTracker(format!(
            "{field} is required for the `{backend}` backend"
        ))),
    }
}

/// A GitHub `owner/repo` slug: exactly one `/`, both halves non-empty and drawn
/// from the characters GitHub allows in owner and repo names
/// (`[A-Za-z0-9._-]`). Deliberately lenient on length so this never rejects a
/// valid repo; it exists to catch the obvious mistakes (missing slug, a bare
/// name, an embedded URL/space).
fn is_valid_owner_repo(s: &str) -> bool {
    let mut parts = s.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let ok = |seg: &str| {
        !seg.is_empty()
            && seg
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    };
    ok(owner) && ok(repo)
}

fn default_workspace_poll_interval_secs() -> u64 {
    5
}

/// Default cadence for the hub poller's GitHub-merge reconcile pass: 15
/// minutes. Deliberately coarse — the pass shells out to `gh` once per
/// in-review task, so it runs on its own slow clock (never the 5s
/// workspace-poll tick). `0` disables the pass entirely.
fn default_github_reconcile_interval_secs() -> u64 {
    900
}

impl Project {
    pub fn machine(&self, name: &str) -> Option<&Machine> {
        self.machines.iter().find(|m| m.name == name)
    }

    /// The GitHub-merge reconcile cadence, or `None` when the pass is
    /// disabled (`github_reconcile_interval_secs: 0`). The hub poller checks
    /// this each supervisor tick and skips the whole sweep when it is `None`,
    /// so a project can turn the `gh`-backed reconcile off without affecting
    /// any other polling.
    pub fn github_reconcile_interval(&self) -> Option<std::time::Duration> {
        (self.github_reconcile_interval_secs > 0)
            .then(|| std::time::Duration::from_secs(self.github_reconcile_interval_secs))
    }

    /// The label to show a human for this project. Precedence: the deprecated
    /// [`display_name`] alias when set (it was explicitly the label under the
    /// old shape), then the free-form [`label`] (the YAML `name:` key), then
    /// the slug [`name`] (the id) as a fallback. Every user-facing render
    /// (sidebar, command palette) goes through here, so a minimal project
    /// with no label reads as its id while one carrying a label shows it.
    ///
    /// [`display_name`]: Project::display_name
    /// [`label`]: Project::label
    /// [`name`]: Project::name
    pub fn display_label(&self) -> &str {
        self.display_name
            .as_deref()
            .or(self.label.as_deref())
            .unwrap_or(&self.name)
    }

    /// Effective base branch — `git.base_branch` when set, otherwise the
    /// top-level `default_branch`. Call this instead of reading
    /// `default_branch` directly so a project that adopts the `git:`
    /// block transparently overrides the older field.
    pub fn base_branch(&self) -> &str {
        self.git
            .base_branch
            .as_deref()
            .unwrap_or(&self.default_branch)
    }

    /// Configured merge strategy, defaulting to [`MergeStrategy::Squash`].
    pub fn merge_strategy(&self) -> MergeStrategy {
        self.git.merge_strategy
    }

    /// The project's explicit `git.host` setting, or `None` for auto-detect
    /// (the default). Resolving auto against the repository's remote is
    /// `shelbi_state::git_host`'s job, since it reads the hub checkout.
    pub fn git_host(&self) -> Option<GitHost> {
        self.git.host
    }

    /// Whether the project is a plain folder with no Git, which only its
    /// `git.host: none` says. A repository that's missing or can't be read is
    /// a problem (`shelbi_state::git_host`), never this.
    pub fn no_git(&self) -> bool {
        self.git.host == Some(GitHost::NoGit)
    }

    /// The workspace that works directly in a No Git project's folder, and so
    /// the only one that takes issues that change files: the first workspace
    /// on a local machine that isn't a review slot. `None` for a project with
    /// Git, whose workspaces are all worktrees, and for one with no such
    /// workspace. Every other workspace of a No Git project works in a scratch
    /// directory of its own (`shelbi_core::pool::WorkspaceDir`).
    pub fn folder_workspace(&self) -> Option<&WorkspaceSpec> {
        if !self.no_git() {
            return None;
        }
        self.workspaces.iter().find(|w| {
            self.machine(&w.machine).is_some_and(|m| m.host().is_local())
                && !self.effective_tags(w).contains(crate::pool::REVIEW_TAG)
        })
    }

    /// The review sidebar's **View Diff** override command, or `None` when
    /// unset — in which case View Diff uses `git difftool -d -y`. See
    /// [`ReviewConfig::diff_command`] for the placeholder contract.
    pub fn review_diff_command(&self) -> Option<&str> {
        self.review.diff_command.as_deref()
    }

    /// Workflow name used for tasks that omit `workflow:` in frontmatter.
    /// Keeps the historical `default` fallback when the project config
    /// does not declare `default_workflow:`.
    pub fn default_workflow_name(&self) -> &str {
        self.default_workflow
            .as_deref()
            .unwrap_or(DEFAULT_WORKFLOW_NAME)
    }

    pub fn runner(&self, name: &str) -> Option<&AgentRunnerSpec> {
        self.agent_runners.get(name)
    }

    /// The kind of runner the orchestrator launches on: its
    /// `agent_runners` entry's ([`RunnerKind::detect`]), else (a runner the
    /// project doesn't declare, which only an unvalidated fixture has) the
    /// name read as a command.
    pub fn orchestrator_runner_kind(&self) -> RunnerKind {
        let name = &self.orchestrator.runner;
        self.runner(name).map_or_else(|| RunnerKind::from_command(name), RunnerKind::detect)
    }

    /// The event system the orchestrator actually runs on: the configured
    /// `orchestrator.awareness`, except that a runner with no awareness
    /// delivery path runs the heartbeat ([`AwarenessMode::on_runner`]). Every
    /// runtime decision (the poller's heartbeat, the wake queue, the launch)
    /// reads this; Settings shows the configured value.
    pub fn orchestrator_awareness(&self) -> AwarenessMode {
        self.orchestrator.awareness.on_runner(self.orchestrator_runner_kind())
    }

    /// The concrete launcher for a runner **kind** — the single source of
    /// truth now that `Workspace.runner` is gone and agents own runner
    /// selection (see [`crate::agent_manifest::resolve_agent_launch`]).
    ///
    /// Resolution, highest-to-lowest, under the uniform-fleet assumption
    /// (every machine has every runner kind):
    ///
    /// 1. the project's top-level [`runners`](Self::runners) fleet entry for
    ///    the kind (the modern, kind-keyed declaration);
    /// 2. the legacy [`agent_runners`](Self::agent_runners) entry keyed by the
    ///    kind's canonical name (`claude` / `codex` / `generic`) — the bridge
    ///    that keeps projects predating the `runners:` fleet working with no
    ///    manual migration;
    /// 3. any `agent_runners` entry whose *detected* kind matches (a runner
    ///    registered under a non-canonical key, e.g. a wrapper binary pinned
    ///    with `integration:`).
    pub fn runner_for_kind(&self, kind: RunnerKind) -> Option<&AgentRunnerSpec> {
        if let Some(cfg) = self.runners.get(&kind) {
            return Some(&cfg.spec);
        }
        if let Some(spec) = self.agent_runners.get(kind.as_str()) {
            return Some(spec);
        }
        self.agent_runners
            .values()
            .find(|spec| RunnerKind::detect(spec) == kind)
    }

    /// The project's **baseline** runner: the concrete launcher the
    /// orchestrator itself runs on. This is what agent-less contexts — a bare
    /// sidebar-click pane, the hub poller's best-effort dialog / usage-limit
    /// detection, `shelbi send` to a workspace with no dispatched role — reason
    /// about now that a workspace carries no runner of its own. Under the
    /// uniform-fleet model it is a sound default for "what runner is (or would
    /// be) in this pane"; a dispatch with a known agent resolves precisely
    /// through [`crate::agent_manifest::resolve_agent_launch`] instead.
    pub fn default_runner_spec(&self) -> Option<&AgentRunnerSpec> {
        self.runner(&self.orchestrator.runner)
            .or_else(|| self.runner_for_kind(RunnerKind::Claude))
    }

    pub fn workspace(&self, name: &str) -> Option<&WorkspaceSpec> {
        self.workspaces.iter().find(|w| w.name == name)
    }

    /// A workspace's **effective tags**: the union of its own [`tags`] and
    /// the [`tags`] declared on its machine. This is the set every routing
    /// decision reasons about — a tag declared once on a machine applies to
    /// all of its slots. A workspace whose `machine` isn't declared (a
    /// config error caught by [`Project::validate_workspaces`]) contributes
    /// only its own tags.
    ///
    /// [`tags`]: WorkspaceSpec::tags
    pub fn effective_tags(&self, workspace: &WorkspaceSpec) -> BTreeSet<String> {
        let mut tags: BTreeSet<String> = workspace.tags.iter().cloned().collect();
        if let Some(m) = self.machine(&workspace.machine) {
            tags.extend(m.tags.iter().cloned());
        }
        tags
    }

    /// Workspaces whose [effective tags](Project::effective_tags) are a
    /// **superset** of `required` (set-AND), in declaration order. An empty
    /// `required` set matches every workspace — the historical "any free
    /// workspace" default. This is the generic tag-routing primitive that
    /// replaced the old role-specific `review_workspaces`/`dev_workspaces`
    /// queries: pass `{"review"}` for the review pool, or a status's
    /// required tag set for dispatch routing.
    pub fn workspaces_matching(&self, required: &BTreeSet<String>) -> Vec<&WorkspaceSpec> {
        self.workspaces
            .iter()
            .filter(|w| {
                let tags = self.effective_tags(w);
                required.iter().all(|r| tags.contains(r))
            })
            .collect()
    }

    /// The numeric slot for `workspace`, used as `$SLOT` by transition
    /// `run:` commands. Returns the explicit [`WorkspaceSpec::slot`] when
    /// set, otherwise the workspace's zero-based declaration-order index
    /// among the workspaces on its own machine. An unknown workspace (not
    /// declared on this project) resolves to `0`.
    pub fn workspace_slot(&self, workspace: &WorkspaceSpec) -> u32 {
        if let Some(slot) = workspace.slot {
            return slot;
        }
        self.workspaces
            .iter()
            .filter(|w| w.machine == workspace.machine)
            .position(|w| w.name == workspace.name)
            .unwrap_or(0) as u32
    }

    /// Inspect the filesystem at `root` (typically `self.repo`) and cache
    /// the recognized [`ProjectShape`]s on `self.detected_shapes`. Safe
    /// to call from `load_project`: any I/O error is treated as "no
    /// signal" rather than fatal.
    pub fn detect_shapes(&mut self, root: impl AsRef<Path>) {
        self.detected_shapes = detect_project_shapes(root.as_ref());
    }

    /// Cross-check that the orchestrator and every workspace reference
    /// declared runners, and that every workspace references a declared
    /// machine.
    ///
    /// Hard errors: an unknown machine or runner. Other conditions are soft
    /// and left to callers to warn about rather than fail the load.
    pub fn validate_workspaces(&self) -> crate::Result<()> {
        if let Some(name) = &self.default_workflow {
            validate_workflow_name(name)?;
        }
        self.git
            .validate_branch_exclusivity(&format!("project `{}`", self.name))?;
        if let Some(prefix) = &self.git.branch_prefix {
            validate_branch_prefix(prefix)?;
        }
        // A literal `git.branch` (no `{{var}}`) is validated eagerly; a
        // template is checked after rendering in the branch resolver.
        if let Some(branch) = &self.git.branch {
            if !branch.contains("{{") {
                validate_branch(branch)?;
            }
        }
        if self.runner(&self.orchestrator.runner).is_none() {
            return Err(crate::Error::UnknownRunner(
                self.orchestrator.runner.clone(),
            ));
        }
        for w in &self.workspaces {
            if self.machine(&w.machine).is_none() {
                return Err(crate::Error::UnknownMachine(w.machine.clone()));
            }
            // No per-workspace runner check: a workspace no longer selects a
            // runner. The dispatched agent owns runner resolution and the
            // project fleet supplies the concrete launcher
            // ([`Project::runner_for_kind`]); the orchestrator-runner check
            // above already guarantees at least one usable runner is declared.
        }
        Ok(())
    }

    /// Parse a `Project` from a single YAML — the [`ConfigMode::Global`]
    /// on-disk shape, matching the historical behavior of
    /// `yaml_serde::from_str::<Project>`.
    ///
    /// The split-mode counterpart is [`Project::from_split_yaml_str`].
    pub fn from_yaml_str(text: &str) -> crate::Result<Self> {
        Ok(yaml_serde::from_str(text)?)
    }

    /// Parse a `Project` from the two YAML halves of
    /// [`ConfigMode::InRepo`]: `shared_yaml` is the committed
    /// `<repo>/.shelbi/project.yaml`, `local_yaml` is the user-local
    /// `~/.shelbi/projects/<name>/local.yaml`. The halves are validated
    /// for correct key placement (a misplaced field produces
    /// [`crate::Error::MisplacedProjectField`]) and then merged into the
    /// same flat wire form the global-mode parser consumes.
    ///
    /// Duplicate keys — the same field name appearing in both halves —
    /// are rejected: which side wins is not a decision this layer should
    /// make, so the merge refuses instead of silently dropping one. The one
    /// exception is `git.host:` ([`LOCAL_PROJECT_FIELDS`]): what the team
    /// committed wins, and the user-local one fills in when it says nothing.
    pub fn from_split_yaml_str(shared_yaml: &str, local_yaml: &str) -> crate::Result<Self> {
        let shared_val: yaml_serde::Value = yaml_serde::from_str(shared_yaml)?;
        let local_val: yaml_serde::Value = yaml_serde::from_str(local_yaml)?;

        let shared_map = require_mapping(&shared_val, "shared")?;
        let local_map = require_mapping(&local_val, "user-local")?;

        check_field_placement(
            shared_map,
            "shared",
            SHARED_PROJECT_FIELDS,
            LOCAL_PROJECT_FIELDS,
            "user-local",
        )?;
        check_field_placement(
            local_map,
            USER_LOCAL,
            LOCAL_PROJECT_FIELDS,
            SHARED_PROJECT_FIELDS,
            "shared",
        )?;

        let mut merged = yaml_serde::Mapping::new();
        for (k, v) in shared_map {
            merged.insert(k.clone(), v.clone());
        }
        for (k, v) in local_map {
            if k.as_str() == Some(GIT_KEY) {
                fill_in_git_host(&mut merged, v);
                continue;
            }
            if merged.contains_key(k) {
                let name = k.as_str().unwrap_or("<non-string key>").to_string();
                return Err(crate::Error::Other(format!(
                    "project YAML key `{name}` appears in both the shared \
                     and user-local files; each key must live in exactly one"
                )));
            }
            merged.insert(k.clone(), v.clone());
        }
        Ok(yaml_serde::from_value(yaml_serde::Value::Mapping(merged))?)
    }

    /// Serialize the shared half of this project — the committed
    /// `<repo>/.shelbi/project.yaml` under [`ConfigMode::InRepo`].
    /// User-local and runtime fields are omitted.
    pub fn to_shared_yaml_string(&self) -> crate::Result<String> {
        let mut value = yaml_serde::to_value(self)?;
        retain_fields(&mut value, SHARED_PROJECT_FIELDS);
        Ok(yaml_serde::to_string(&value)?)
    }

    /// Serialize the user-local half of this project — the gitignored
    /// `~/.shelbi/projects/<name>/local.yaml` under
    /// [`ConfigMode::InRepo`]. Shared and runtime fields are omitted.
    pub fn to_local_yaml_string(&self) -> crate::Result<String> {
        let mut value = yaml_serde::to_value(self)?;
        retain_fields(&mut value, LOCAL_PROJECT_FIELDS);
        Ok(yaml_serde::to_string(&value)?)
    }
}

fn require_mapping<'a>(
    value: &'a yaml_serde::Value,
    file_kind: &'static str,
) -> crate::Result<&'a yaml_serde::Mapping> {
    value.as_mapping().ok_or_else(|| {
        crate::Error::Other(format!(
            "{file_kind} project YAML must be a mapping at the top level"
        ))
    })
}

/// What the split's user-local half is called in an error.
const USER_LOCAL: &str = "user-local";
const GIT_KEY: &str = "git";

/// Whether `git`, the `git:` block of a split project's user-local half, holds
/// only what it may there: `host:`. Everything else in the block is the
/// team's, and belongs in the shared half.
pub fn local_git_host_only(git: &yaml_serde::Value) -> bool {
    git.as_mapping()
        .is_some_and(|block| block.keys().all(|key| key.as_str() == Some("host")))
}

/// Add the user-local half's `git.host:` to `merged`, the shared half, unless
/// that says one itself.
fn fill_in_git_host(merged: &mut yaml_serde::Mapping, local_git: &yaml_serde::Value) {
    let Some(host) = local_git.get("host").filter(|host| !host.is_null()) else {
        return;
    };
    let block = merged
        .entry(GIT_KEY.into())
        .or_insert_with(|| yaml_serde::Value::Mapping(Default::default()));
    if block.is_null() {
        *block = yaml_serde::Value::Mapping(Default::default());
    }
    // A shared `git:` that isn't a mapping is left for the parser to refuse.
    if let Some(block) = block.as_mapping_mut() {
        if block.get("host").is_none_or(yaml_serde::Value::is_null) {
            block.insert("host".into(), host.clone());
        }
    }
}

fn check_field_placement(
    map: &yaml_serde::Mapping,
    found_in: &'static str,
    valid_here: &[&str],
    valid_elsewhere: &[&str],
    other_file: &'static str,
) -> crate::Result<()> {
    for (k, v) in map {
        let Some(name) = k.as_str() else { continue };
        if valid_here.contains(&name) {
            continue;
        }
        if found_in == USER_LOCAL && name == GIT_KEY && local_git_host_only(v) {
            continue;
        }
        if valid_elsewhere.contains(&name) {
            return Err(crate::Error::MisplacedProjectField {
                field: name.to_string(),
                found_in,
                expected_in: other_file,
            });
        }
        // Not recognized in either bucket — leave it to the flat Project
        // Deserialize to accept or reject, matching global-mode behavior.
    }
    Ok(())
}

fn retain_fields(value: &mut yaml_serde::Value, keep: &[&str]) {
    if let Some(map) = value.as_mapping_mut() {
        map.retain(|k, _| k.as_str().map(|s| keep.contains(&s)).unwrap_or(false));
    }
}

// ---------------------------------------------------------------------------
// Workspace (declared agent in project YAML)

/// A workspace is a long-lived slot on a machine: one stable worktree, one
/// tmux pane. Workspaces pick up tasks from the board and switch branches
/// between assignments (with cleared context). The worktree path is derived as
/// `<machine.work_dir>/.shelbi/wt/<workspace-name>` — not configurable yet.
///
/// A workspace does **not** select a runner. Runner/model/effort are resolved
/// per dispatch from the *agent* (role) that runs there
/// ([`crate::agent_manifest::resolve_agent_launch`]), and the project's fleet
/// supplies the concrete launcher ([`Project::runner_for_kind`]). The legacy
/// per-workspace `runner:` key is accepted-and-ignored on load for a clean
/// migration (see [`WorkspaceSpecRaw`]).
///
/// Deserializes through [`WorkspaceSpecRaw`] (`#[serde(from = …)]`) so the
/// wire form can (a) accept the scalar `tag:` / bare-string `tags:`
/// shorthands and (b) fold the **legacy** `role:` key into `tags` — a
/// `role: Review` (any case) config loads as `tags: [review]`, `role: Dev`
/// as no tags. `role` is read-only legacy input and is never written back
/// out (see [`WorkspaceSpecRaw`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WorkspaceSpecRaw")]
pub struct WorkspaceSpec {
    pub name: String,
    pub machine: String,
    /// Free-form capability tags for this slot. The workspace's *effective*
    /// tags are these unioned with its machine's tags — see
    /// [`Project::effective_tags`]. Used by tag-based routing (a status may
    /// require a tag set; dispatch/review-load pick a free workspace whose
    /// effective tags ⊇ the required set). Elided from the wire form when
    /// empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Explicit numeric slot for this workspace, used by transition `run:`
    /// commands as `$SLOT` (e.g. to derive a per-slot port). When unset,
    /// [`Project::workspace_slot`] falls back to the workspace's
    /// declaration-order index among its machine's workspaces. Elided from
    /// the wire form when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u32>,
}

/// Lenient wire shape for [`WorkspaceSpec`]. Carries the scalar `tag:`
/// alias / bare-string `tags:` shorthand and the read-only legacy `role:`
/// key, which [`From`] folds into the strict `tags` set. Never serialized —
/// `WorkspaceSpec` derives its own `Serialize` and emits only `tags`
/// (never `role`), so a loaded legacy config is rewritten in the new shape.
#[derive(Deserialize)]
struct WorkspaceSpecRaw {
    name: String,
    machine: String,
    /// **Retired selector.** A workspace no longer picks its own runner — the
    /// dispatched *agent* owns runner/model resolution
    /// ([`crate::agent_manifest::resolve_agent_launch`]) and the project's
    /// fleet supplies the concrete launcher ([`Project::runner_for_kind`]).
    /// The field is kept here, read-only and ignored, purely so an existing
    /// project YAML that still carries `runner:` on a workspace loads without a
    /// manual edit and is rewritten without it on the next save. It is never
    /// re-serialized ([`WorkspaceSpec`] has no such field).
    #[serde(default)]
    runner: Option<String>,
    #[serde(default, alias = "tag", deserialize_with = "de_string_or_seq")]
    tags: Vec<String>,
    #[serde(default)]
    slot: Option<u32>,
    /// Legacy `dev` / `review` role (any case). Read-only: mapped into
    /// `tags` and dropped. See the struct-level docs.
    #[serde(default)]
    role: Option<String>,
}

impl From<WorkspaceSpecRaw> for WorkspaceSpec {
    fn from(raw: WorkspaceSpecRaw) -> Self {
        let mut tags = raw.tags;
        // Legacy tolerance: `role: Review` (any case) ⇒ the `review` tag;
        // `role: Dev` ⇒ no tag. Anything else is ignored — the tag set is
        // the sole source of truth going forward.
        if let Some(role) = raw.role {
            if role.eq_ignore_ascii_case("review") && !tags.iter().any(|t| t == "review") {
                tags.push("review".to_string());
            }
        }
        // `raw.runner` is intentionally dropped — a workspace no longer selects
        // a runner (see the field docs on `WorkspaceSpecRaw`).
        let _ = raw.runner;
        WorkspaceSpec {
            name: raw.name,
            machine: raw.machine,
            tags,
            slot: raw.slot,
        }
    }
}

/// Deserialize a `Vec<String>` from either a bare string (`review` →
/// `[review]`) or a sequence (`[review, gpu]`). Shared by [`Machine`],
/// [`WorkspaceSpec`], and the workflow `Status` reference entry so the
/// scalar `tag:` / seq `tags:` shorthands parse uniformly.
pub(crate) fn de_string_or_seq<'de, D>(d: D) -> std::result::Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a string or a sequence of strings")
        }
        fn visit_str<E: serde::de::Error>(self, s: &str) -> std::result::Result<Vec<String>, E> {
            Ok(vec![s.to_string()])
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Vec<String>, A::Error> {
            let mut out = Vec::new();
            while let Some(s) = seq.next_element::<String>()? {
                out.push(s);
            }
            Ok(out)
        }
    }
    d.deserialize_any(V)
}

// ---------------------------------------------------------------------------
// Machine / Host

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Machine {
    pub name: String,
    pub kind: MachineKind,
    pub work_dir: PathBuf,
    /// SSH hostname, required when `kind = ssh`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// Free-form capability tags for this machine. Every workspace on the
    /// machine inherits these (see [`Project::effective_tags`]), so a tag
    /// declared here (e.g. `gpu`, `review`) applies to all of the machine's
    /// slots without repeating it per workspace. Accepts a scalar `tag:`
    /// alias and a bare-string value (`tags: review`) as shorthand for a
    /// one-element list. Elided from the wire form when empty so existing
    /// project YAMLs round-trip unchanged.
    #[serde(
        default,
        alias = "tag",
        deserialize_with = "de_string_or_seq",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tags: Vec<String>,
    /// Override for how the hub reverse-forwards its daemon socket to this
    /// machine. `None` (the default) means "auto": start with a Unix-socket
    /// forward and fall back to TCP loopback if the Unix landing socket turns
    /// out to be unusable (the Tailscale-SSH root-owned-socket wedge — see
    /// [`shelbi-ssh`]). `Some(Tcp)` skips detection and forwards over TCP
    /// loopback from the first attempt; `Some(Unix)` pins the Unix forward and
    /// disables the automatic fallback. Elided from the wire form when unset so
    /// existing project YAMLs round-trip unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forward: Option<ForwardMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MachineKind {
    Local,
    Ssh,
}

/// Live reachability of a remote machine, surfaced in the machines view next to
/// its `ssh <host>` label. Produced by the background prober
/// (`shelbi_orchestrator::machine::probe_reachability`); a local machine is always reachable and never
/// probed, so this only ever describes a remote.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reachability {
    /// Not probed yet (startup), or a probe is in flight — the initial state the
    /// view shows as "checking".
    #[default]
    Unknown,
    /// The last probe connected and the host answered.
    Reachable,
    /// The last probe failed; carries a short human reason (SSH timeout, auth
    /// failure, connection refused, …) so the view can show *why*.
    Unreachable {
        #[serde(default)]
        error: String,
        /// Set when Tailscale says the machine is offline, which is then why.
        /// Optional on the wire: a Shelbi from before it shows `error`, and an
        /// answer from one reads as `None`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offline: Option<MachineOffline>,
    },
}

impl Reachability {
    /// Unreachable because of `error`, with nothing known from Tailscale.
    pub fn unreachable(error: impl Into<String>) -> Reachability {
        Reachability::Unreachable {
            error: error.into(),
            offline: None,
        }
    }
}

/// A machine Tailscale says is offline. How to say it is
/// `shelbi_state::tailnet::Offline`'s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineOffline {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<DateTime<Utc>>,
    /// Its Tailscale key has expired.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub expired: bool,
}

/// How the hub exposes its daemon socket to a remote machine via SSH.
///
/// The hub carries a `-R` reverse forward on every outbound `ssh` so a
/// remote worker can write events back to hub's `hub.sock` over the
/// multiplexed channel. Two shapes exist:
///
/// - [`ForwardMode::Unix`] — `ssh -R <remote_sock>:<hub.sock>`. The default,
///   and the only mode plain OpenSSH needs: sshd binds the remote landing
///   socket as the login user, so the worker can connect to it.
/// - [`ForwardMode::Tcp`] — `ssh -R 127.0.0.1:<port>:<hub.sock>`. The fallback
///   for hosts reached via Tailscale SSH, where tailscaled (running as root)
///   binds the Unix landing socket `srw------- root root`, leaving it
///   unconnectable and unremovable by the login user. OpenSSH forwards a remote
///   TCP listener onto the local Unix socket just fine, and Tailscale SSH
///   handles TCP forwards without the ownership problem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardMode {
    Unix,
    Tcp,
}

impl Machine {
    /// Effective host abstraction for shelling out tmux/git/etc.
    pub fn host(&self) -> Host {
        match (&self.kind, &self.host) {
            (MachineKind::Local, _) => Host::Local,
            (MachineKind::Ssh, Some(h)) => Host::Ssh { host: h.clone() },
            (MachineKind::Ssh, None) => Host::Ssh {
                host: self.name.clone(),
            },
        }
    }
}

/// Where a command runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Host {
    Local,
    Ssh { host: String },
}

impl Host {
    pub fn is_local(&self) -> bool {
        matches!(self, Host::Local)
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self, Host::Ssh { .. })
    }
}

// ---------------------------------------------------------------------------
// Agent runner / orchestrator runner

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentRunnerSpec {
    /// Executable to invoke (e.g. "claude", "codex").
    pub command: String,
    /// Extra flags to append to every invocation.
    #[serde(default)]
    pub flags: Vec<String>,
    /// How Shelbi should deliver the per-task initial prompt to this runner.
    ///
    /// When omitted, Shelbi uses built-in defaults keyed on the executable
    /// basename: Claude and Codex receive a launch-time positional prompt,
    /// aider receives `--message-file <prompt-file>`, and unknown runners read
    /// the prompt on stdin. `paste` is reserved for genuinely REPL-only
    /// harnesses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_injection: Option<PromptInjectionSpec>,
    /// Blocking-dialog signatures for this runner. When empty, the poller
    /// falls back to [`default_dialog_signatures`] keyed on `command`, so
    /// the built-in per-runner set applies with no config. Populate this in
    /// project.yaml to teach the heartbeat about a new runner dialog without
    /// a rebuild.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dialog_signatures: Vec<DialogSignature>,
    /// Explicit runner-adapter selection. When set, this overrides the
    /// basename auto-detection so a wrapper executable (whose basename Shelbi
    /// wouldn't recognize) can still pin the Claude / Codex / generic contract.
    /// Absent (the default) means "detect from `command`" and is elided from
    /// the wire form, so existing runner specs round-trip byte-for-byte. See
    /// [`RunnerKind::detect`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration: Option<RunnerKind>,
}

/// Which built-in runner adapter drives a runner. Auto-detected from the
/// runner's executable basename, or pinned explicitly via the runner spec's
/// [`integration`](AgentRunnerSpec::integration) field.
///
/// This is the single classification that the launch-flag assembly, submit
/// profile, readiness probe, resume strategy, hook wiring, and capability
/// ladder all key off — every one of those decisions reasons about a
/// `RunnerKind` (in practice through `shelbi_agent::RunnerAdapter`) rather than
/// How a runner holds an agent to a no-edit posture. See
/// [`RunnerKind::edit_deny`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditDeny {
    /// The runner reads the agent's `settings.json` deny itself (Claude).
    AgentSettings,
    /// Shelbi adds what blocks the runner's edit tools to its launch
    /// (OpenCode, Pi, Grok, Antigravity).
    LaunchFlags,
    /// The runner has no reliable way to block edits while leaving the shell
    /// usable (Codex, whose only hard block is a read-only sandbox that also
    /// stops the shell writes a worker needs; a generic CLI). A no-edit agent
    /// still launches there, and Settings ▸ Agents says it isn't enforced.
    Unenforced,
}

/// re-deriving the basename itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunnerKind {
    Claude,
    Codex,
    OpenCode,
    Grok,
    Antigravity,
    Pi,
    Generic,
}

impl RunnerKind {
    /// Classify a runner purely by its executable basename — the historical
    /// auto-detection. Keyed off the path basename so `/usr/local/bin/claude`
    /// classifies the same as a bare `claude`.
    ///
    /// This is the **one** place the `claude` / `codex` basenames are matched;
    /// a grep-guard test keeps the comparison from spreading back out across
    /// the workspace.
    pub fn from_command(command: &str) -> Self {
        let path = Path::new(command);
        // On Windows the agent CLIs install as `claude.exe` or npm's
        // `claude.cmd` shim, so a launcher extension is looked through.
        let is_launcher_ext = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["exe", "cmd", "bat"].iter().any(|x| e.eq_ignore_ascii_case(x)));
        let name = if cfg!(windows) && is_launcher_ext { path.file_stem() } else { path.file_name() };
        match name.and_then(|s| s.to_str()) {
            Some("claude") => RunnerKind::Claude,
            Some("codex") => RunnerKind::Codex,
            Some("opencode") => RunnerKind::OpenCode,
            Some("grok") => RunnerKind::Grok,
            Some("agy" | "antigravity") => RunnerKind::Antigravity,
            Some("pi") => RunnerKind::Pi,
            _ => RunnerKind::Generic,
        }
    }

    /// Resolve the adapter kind for a runner spec: the explicit `integration:`
    /// field when set, otherwise basename auto-detection. The field is an
    /// override rather than a supplement, so a wrapper binary Shelbi wouldn't
    /// recognize by name still selects the intended contract.
    pub fn detect(spec: &AgentRunnerSpec) -> Self {
        spec.integration
            .unwrap_or_else(|| Self::from_command(&spec.command))
    }

    /// Whether an orchestrator on this runner hears the awareness system's
    /// (v2) events: Claude and OpenCode through Shelbi's plugin, Codex through
    /// its app-server bridge, and Grok through one Monitor on
    /// `shelbi orchestrator events stream` plus a Stop hook. Antigravity, Pi
    /// and custom runners have no delivery path, so they run the heartbeat
    /// (v1) whatever `orchestrator.awareness` says
    /// ([`AwarenessMode::on_runner`]).
    pub fn delivers_awareness(self) -> bool {
        matches!(
            self,
            RunnerKind::Claude | RunnerKind::Codex | RunnerKind::OpenCode | RunnerKind::Grok
        )
    }

    /// The lowercase wire / diagnostic token for this kind — matches the
    /// `integration:` YAML values.
    pub fn as_str(self) -> &'static str {
        match self {
            RunnerKind::Claude => "claude",
            RunnerKind::Codex => "codex",
            RunnerKind::OpenCode => "opencode",
            RunnerKind::Grok => "grok",
            RunnerKind::Antigravity => "antigravity",
            RunnerKind::Pi => "pi",
            RunnerKind::Generic => "generic",
        }
    }

    /// The default CLI executable name for this runner kind, or `None` for
    /// [`RunnerKind::Generic`] (whose command is user-defined). Differs from
    /// [`Self::as_str`] when the CLI binary name isn't the canonical runner id
    /// (Antigravity's binary is `agy`).
    pub fn default_command(self) -> Option<&'static str> {
        match self {
            RunnerKind::Claude => Some("claude"),
            RunnerKind::Codex => Some("codex"),
            RunnerKind::OpenCode => Some("opencode"),
            RunnerKind::Grok => Some("grok"),
            RunnerKind::Antigravity => Some("agy"),
            RunnerKind::Pi => Some("pi"),
            RunnerKind::Generic => None,
        }
    }

    /// How this runner holds an agent to a no-edit posture (an agent whose
    /// `settings.json` denies Claude's edit tools, such as the review agent).
    /// `shelbi_agent::with_edits_denied` adds the launch flags.
    pub fn edit_deny(self) -> EditDeny {
        match self {
            RunnerKind::Claude => EditDeny::AgentSettings,
            RunnerKind::OpenCode | RunnerKind::Pi | RunnerKind::Grok | RunnerKind::Antigravity => {
                EditDeny::LaunchFlags
            }
            RunnerKind::Codex | RunnerKind::Generic => EditDeny::Unenforced,
        }
    }

    /// The per-contract transport tiers Shelbi has with this runner. Purely
    /// descriptive (it feeds the integration-health surfacing, not the
    /// scheduler): Claude runs the verified tmux-submission + OSC-hook
    /// `conventional` contract on every axis; Codex matches it except that it
    /// has no verified hook push, so its message delivery falls to `degraded`
    /// polling; OpenCode's state reads are `degraded` (see its arm). A Grok
    /// orchestrator hears awareness events by running a Monitor the launch
    /// tells it to start, which is still launch-seeded rather than a push
    /// channel, so its event wake stays `degraded` beside Antigravity and Pi;
    /// workspace messages on all three stay polling. An unrecognized runner
    /// is `degraded` throughout.
    pub fn capabilities(self) -> crate::CapabilityLadder {
        use crate::IntegrationMode::{Conventional, Degraded};
        match self {
            RunnerKind::Claude => crate::CapabilityLadder {
                context_delivery: Conventional,
                event_wake: Conventional,
                state_observation: Conventional,
                message_delivery: Conventional,
                resume: Conventional,
            },
            RunnerKind::Codex => crate::CapabilityLadder {
                context_delivery: Conventional,
                event_wake: Conventional,
                state_observation: Conventional,
                message_delivery: Degraded,
                resume: Conventional,
            },
            // OpenCode's plugin writes the `shelbi:<state>` title markers,
            // pushes drained messages into the session and, in an
            // orchestrator, delivers board events through the same awareness
            // contract as Claude's plugin, so context, event wake, messages
            // and resume match Claude. State doesn't: Claude's usage-limit
            // detection doesn't read an OpenCode pane, so a limit-stalled
            // pane reads as idle rather than paused, and the orchestrator
            // pane has no markers.
            RunnerKind::OpenCode => crate::CapabilityLadder {
                context_delivery: Conventional,
                event_wake: Conventional,
                state_observation: Degraded,
                message_delivery: Conventional,
                resume: Conventional,
            },
            RunnerKind::Grok | RunnerKind::Antigravity | RunnerKind::Pi => crate::CapabilityLadder {
                context_delivery: Conventional,
                event_wake: Degraded,
                state_observation: Degraded,
                message_delivery: Degraded,
                resume: Conventional,
            },
            RunnerKind::Generic => crate::CapabilityLadder {
                context_delivery: Degraded,
                event_wake: Degraded,
                state_observation: Degraded,
                message_delivery: Degraded,
                resume: Degraded,
            },
        }
    }
}

impl AgentRunnerSpec {
    /// The blocking-dialog signatures to match this runner's pane against:
    /// the explicit `dialog_signatures` list when non-empty, otherwise the
    /// built-in per-runner defaults for `command`.
    pub fn effective_dialog_signatures(&self) -> Vec<DialogSignature> {
        if self.dialog_signatures.is_empty() {
            default_dialog_signatures(&self.command)
        } else {
            self.dialog_signatures.clone()
        }
    }

    pub fn effective_prompt_injection(&self) -> PromptInjectionSpec {
        if let Some(spec) = &self.prompt_injection {
            return spec.clone();
        }
        default_prompt_injection(&self.command)
    }
}

/// One entry in a project's top-level `runners:` fleet (keyed by
/// [`RunnerKind`]). Carries the concrete launcher — the same fields as
/// [`AgentRunnerSpec`], flattened so the YAML reads like today's
/// `agent_runners` entry (`command`, `flags`, …) — plus an optional house
/// `model` / `reasoning_effort` that, when set, is authoritative for **every**
/// agent of that kind (a field it omits falls through to the agent manifest).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectRunnerConfig {
    #[serde(flatten)]
    pub spec: AgentRunnerSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<crate::agent_manifest::ReasoningEffort>,
}

/// Per-agent project override (keyed by the agent's directory name in
/// [`Project::agents`]). Pins which runner *kind* the project runs that agent
/// on — authoritative over the manifest's `preferred_runner`. No `preferred_`
/// prefix: the agent recommends, the project decides.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectAgentConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerKind>,
}

/// The runner and model a new project's agents use by default, as the
/// new-project flow's "Agent defaults" step chooses them. The project
/// creation engine writes them into the new project's config
/// (`shelbi_orchestrator::project_create`); a create without the step (`shelbi
/// init`) writes the stock defaults, the same as [`AgentDefaults::default`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentDefaults {
    pub runner: RunnerKind,
    /// `None`: the runner's own default model (nothing is written).
    pub model: Option<String>,
}

impl Default for AgentDefaults {
    /// Claude Code on its default model.
    fn default() -> Self {
        AgentDefaults { runner: RunnerKind::Claude, model: None }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PromptInjectionSpec {
    pub kind: PromptInjectionKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flag: Option<String>,
}

impl PromptInjectionSpec {
    pub fn positional_arg() -> Self {
        Self {
            kind: PromptInjectionKind::PositionalArg,
            flag: None,
        }
    }

    pub fn flag_file(flag: impl Into<String>) -> Self {
        Self {
            kind: PromptInjectionKind::FlagFile,
            flag: Some(flag.into()),
        }
    }

    pub fn flag_value(flag: impl Into<String>) -> Self {
        Self {
            kind: PromptInjectionKind::FlagValue,
            flag: Some(flag.into()),
        }
    }

    pub fn stdin() -> Self {
        Self {
            kind: PromptInjectionKind::Stdin,
            flag: None,
        }
    }

    pub fn paste() -> Self {
        Self {
            kind: PromptInjectionKind::Paste,
            flag: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum PromptInjectionKind {
    PositionalArg,
    FlagFile,
    /// The prompt text itself as the value of a flag (`--prompt <text>`).
    FlagValue,
    Stdin,
    Paste,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestratorSpec {
    /// Name of an agent runner declared in `agent_runners`.
    pub runner: String,
    /// How events reach the orchestrator (`orchestrator.awareness`): the
    /// awareness system (the default) or the periodic heartbeat. Elided from
    /// the wire form when it is the default, so a project on the default
    /// carries no key and choosing the heartbeat writes
    /// `awareness: heartbeat`. See [`AwarenessMode`].
    #[serde(default, skip_serializing_if = "AwarenessMode::is_default")]
    pub awareness: AwarenessMode,
    /// The model the running orchestrator session was switched onto for that
    /// session only (`agent-provider-switcher`), over the configured chain
    /// ([`crate::orchestrator_model`]). Never read from or written to YAML:
    /// `shelbi_state` sets it, with [`runner`](Self::runner), on the copy of
    /// the project the orchestrator's launch reads.
    #[serde(skip)]
    pub session_model: Option<String>,
}

impl OrchestratorSpec {
    /// An orchestrator on `runner`, with every other setting at its default.
    pub fn new(runner: impl Into<String>) -> Self {
        OrchestratorSpec {
            runner: runner.into(),
            awareness: AwarenessMode::default(),
            session_model: None,
        }
    }
}

/// How the orchestrator learns that something happened
/// (`orchestrator.awareness` in the project YAML).
///
/// * [`AwarenessMode::Heartbeat`] (v1): the hub poller writes a periodic
///   `heartbeat` line ([`HeartbeatConfig`]) that wakes the orchestrator to
///   sweep the board even when nothing changed.
/// * [`AwarenessMode::Awareness`] (v2, the default): no periodic heartbeat. The board
///   digest a heartbeat carries is written only right after a board
///   transition, a reminder, a finished job or an overdue task, so a quiet
///   board stays quiet.
///
/// The orchestrator reads the mode at launch, so a change applies when it
/// restarts. A runner the awareness system can't deliver to (Grok,
/// Antigravity, Pi, a custom runner) runs the heartbeat whatever is
/// configured ([`Project::orchestrator_awareness`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AwarenessMode {
    /// The simple heartbeat system (v1).
    Heartbeat,
    /// The awareness system (v2), the default.
    #[default]
    Awareness,
}

impl AwarenessMode {
    /// Both modes, in the order Settings lists them.
    pub const ALL: [AwarenessMode; 2] = [AwarenessMode::Heartbeat, AwarenessMode::Awareness];

    pub fn is_default(&self) -> bool {
        *self == AwarenessMode::default()
    }

    /// The YAML spelling (`heartbeat` / `awareness`).
    pub fn as_str(self) -> &'static str {
        match self {
            AwarenessMode::Heartbeat => "heartbeat",
            AwarenessMode::Awareness => "awareness",
        }
    }

    /// The mode a YAML value names; `None` for anything else.
    pub fn parse(value: &str) -> Option<AwarenessMode> {
        AwarenessMode::ALL.into_iter().find(|m| m.as_str() == value)
    }

    /// The mode an orchestrator on a `kind` runner runs when this one is
    /// configured: the awareness system only where its events reach the
    /// runner ([`RunnerKind::delivers_awareness`]), the heartbeat otherwise,
    /// so a runner that can't hear v2 events keeps its periodic wake-up.
    pub fn on_runner(self, kind: RunnerKind) -> AwarenessMode {
        if kind.delivers_awareness() {
            self
        } else {
            AwarenessMode::Heartbeat
        }
    }
}

// ---------------------------------------------------------------------------
// Workspace / Agent state

/// Persistent state for a single workspace agent.
///
/// Serialized as YAML frontmatter on disk. The markdown body lives separately.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub project: String,
    pub machine: String,
    pub runner: String,
    pub branch: String,
    pub worktree: PathBuf,
    pub status: Status,
    pub created: DateTime<Utc>,
    pub updated: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Queued,
    Running,
    Waiting,
    Done,
    Error,
    Archived,
}

impl Status {
    pub fn glyph(self) -> &'static str {
        match self {
            Status::Queued => "○",
            Status::Running => "●",
            Status::Waiting => "◐",
            Status::Done => "✓",
            Status::Error => "✗",
            Status::Archived => "·",
        }
    }
}

// ---------------------------------------------------------------------------
// Tasks (Kanban board)

/// Where on the board a task lives: the stable **status id** of a status
/// declared in the project's `workflows/statuses.yaml`.
///
/// This is an *open* string id, not a closed enum — any declared status is
/// a valid position, including `canceled` / archived statuses and any
/// status a user adds later. The five historical columns (`backlog`,
/// `todo`, `in-progress`, `review`, `done`) are just the ids the default
/// workflow happens to ship; nothing in this type privileges them.
///
/// The id is stored in canonical **kebab-case** form (`in-progress`), the
/// same spelling `statuses.yaml` and workflow `id:` fields use — so
/// `workflow.status(col.as_str())` is the right lookup and two positions
/// compare equal iff they name the same status. [`Column::from_status_id`]
/// (and the serde `Deserialize` impl) normalize the handful of legacy /
/// friendly spellings (`in_progress`, `wip`, `to-do`, …) onto the
/// canonical id so an old task file keeps loading and comparisons stay
/// reliable.
///
/// On the wire we still emit the legacy snake_case spelling for the core
/// ids (`in_progress`, not `in-progress`) so an older shelbi binary keeps
/// parsing task files and events-log lines — see [`Column::wire_str`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Column(String);

impl Column {
    /// The canonical status ids of the five historical core columns plus
    /// the default workflow's terminal `canceled` lane, in board order.
    /// Used to order tasks for the CLI board render and to enumerate the
    /// stock columns; it is *not* an exhaustive set of valid positions.
    pub const CORE_IDS: [&'static str; 6] = [
        "backlog",
        "todo",
        "in-progress",
        "review",
        "done",
        "canceled",
    ];

    pub fn backlog() -> Self {
        Self("backlog".to_string())
    }
    pub fn todo() -> Self {
        Self("todo".to_string())
    }
    pub fn in_progress() -> Self {
        Self("in-progress".to_string())
    }
    pub fn review() -> Self {
        Self("review".to_string())
    }
    pub fn done() -> Self {
        Self("done".to_string())
    }
    pub fn canceled() -> Self {
        Self("canceled".to_string())
    }

    /// The stock board columns, in order — one [`Column`] per
    /// [`Column::CORE_IDS`] entry. Callers that need to iterate the
    /// historical column set (the CLI board render, ordering) use this;
    /// the TUI kanban enumerates `statuses.yaml` directly instead.
    pub fn core() -> Vec<Column> {
        Self::CORE_IDS
            .iter()
            .map(|id| Column(id.to_string()))
            .collect()
    }

    /// Build a position from a status id, normalizing the legacy /
    /// friendly spellings onto the canonical kebab-case id. Any string is
    /// accepted — validation that the id is actually *declared* in a
    /// workflow happens at the move layer, not here.
    pub fn from_status_id(id: impl AsRef<str>) -> Self {
        Self(normalize_status_id(id.as_ref()))
    }

    /// The canonical status id (kebab-case). This is the value to compare
    /// against `statuses.yaml` / workflow `id:` fields.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume `self`, yielding the owned canonical id.
    pub fn into_string(self) -> String {
        self.0
    }

    /// On-disk / events-log spelling. The core columns keep the legacy
    /// snake_case wire form (`in_progress`) the pre-workflow board wrote,
    /// so an older shelbi binary still parses the file; every other id
    /// (including custom and `canceled`) is emitted verbatim. Only
    /// `in-progress` actually differs from [`Column::as_str`].
    pub fn wire_str(&self) -> &str {
        match self.0.as_str() {
            "in-progress" => "in_progress",
            other => other,
        }
    }

    /// The PascalCase status *display name* for a core id, used as a
    /// last-resort label when the workflow/`statuses.yaml` isn't loaded.
    /// A custom id has no canonical display name here, so it falls back to
    /// its own id string.
    pub fn default_status_name(&self) -> &str {
        match self.0.as_str() {
            "backlog" => "Backlog",
            "todo" => "Todo",
            "in-progress" => "In Progress",
            "review" => "Review",
            "done" => "Done",
            "canceled" => "Canceled",
            other => other,
        }
    }

    /// The semantic [`crate::StatusCategory`] this position maps to under
    /// the canonical default workflow. Used by the events-log writer to
    /// fill the `from_category=`/`to_category=` fields and by display code
    /// for header colours.
    ///
    /// This is a best-effort mapping for the stock ids only — the
    /// authoritative category for a *custom* status lives in
    /// `statuses.yaml` and is resolved through the loaded [`crate::Workflow`]
    /// / [`crate::ProjectStatuses`] wherever the workflow is in hand. A
    /// custom id this function doesn't recognize falls back to
    /// [`crate::StatusCategory::Backlog`]; behaviour-driving code keys off
    /// the workflow-resolved category, never this fallback.
    pub fn category(&self) -> crate::StatusCategory {
        use crate::StatusCategory;
        match self.0.as_str() {
            "backlog" => StatusCategory::Backlog,
            "todo" => StatusCategory::Ready,
            "in-progress" => StatusCategory::Active,
            "review" => StatusCategory::Handoff,
            "done" => StatusCategory::Done,
            "canceled" => StatusCategory::Archived,
            _ => StatusCategory::Backlog,
        }
    }

    /// Sort key for board ordering: the index of this position among
    /// [`Column::CORE_IDS`], with any custom id sorting after the stock
    /// columns (ties broken by the caller, e.g. on priority then id).
    pub fn board_order(&self) -> usize {
        Self::CORE_IDS
            .iter()
            .position(|id| *id == self.0)
            .unwrap_or(Self::CORE_IDS.len())
    }
}

/// Normalize a status id: fold the legacy on-disk snake_case spellings and
/// a few friendly CLI aliases onto the canonical kebab-case ids the rest of
/// the system compares against. Unrecognized ids are returned trimmed but
/// otherwise verbatim — they're valid custom statuses, case preserved.
fn normalize_status_id(s: &str) -> String {
    let trimmed = s.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "backlog" => "backlog".to_string(),
        "todo" | "to_do" | "to-do" => "todo".to_string(),
        "in_progress" | "in-progress" | "inprogress" | "wip" => "in-progress".to_string(),
        "review" | "ready_for_review" | "ready-for-review" => "review".to_string(),
        "done" | "complete" | "completed" => "done".to_string(),
        "canceled" | "cancelled" => "canceled".to_string(),
        _ => trimmed.to_string(),
    }
}

impl std::fmt::Display for Column {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.wire_str())
    }
}

impl std::str::FromStr for Column {
    type Err = crate::Error;
    /// Infallible in practice: any string is a valid status id (legacy and
    /// friendly spellings are normalized; everything else is taken as a
    /// custom id). Kept as `FromStr` for the `str::parse` call sites and
    /// the back-compat events-log parser.
    fn from_str(s: &str) -> crate::Result<Self> {
        Ok(Column::from_status_id(s))
    }
}

impl serde::Serialize for Column {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        // Emit the legacy snake_case wire form for core ids so an older
        // binary keeps reading the `column:` field.
        s.serialize_str(self.wire_str())
    }
}

impl<'de> serde::Deserialize<'de> for Column {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(d)?;
        Ok(Column::from_status_id(raw))
    }
}

/// Where a pull request stands on its host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrState {
    Open,
    Merged,
    Closed,
}

impl PrState {
    pub fn label(self) -> &'static str {
        match self {
            PrState::Open => "open",
            PrState::Merged => "merged",
            PrState::Closed => "closed",
        }
    }
}

/// The CI result for a pull request's head.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PrCi {
    Pending,
    Passing,
    Failing,
}

impl PrCi {
    pub fn label(self) -> &'static str {
        match self {
            PrCi::Pending => "checks pending",
            PrCi::Passing => "checks passing",
            PrCi::Failing => "checks failing",
        }
    }
}

/// A task's pull request.
///
/// The durable record is [`number`](Self::number) and [`url`](Self::url):
/// written to the task's frontmatter (or a GitHub issue's metadata block) when
/// the PR is opened, and kept once the PR closes or merges.
/// [`state`](Self::state) and [`ci`](Self::ci) change too often to belong on
/// the task: they stay absent in what's stored, and a read fills them from the
/// hub's local PR status cache (`shelbi_state::pr_status`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssuePr {
    pub number: u64,
    /// `None` only for a hand-written `pr: <number>` until a read resolves it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<PrState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ci: Option<PrCi>,
}

impl IssuePr {
    /// The durable record of PR `number`.
    pub fn new(number: u64, url: Option<String>) -> IssuePr {
        IssuePr { number, url, state: None, ci: None }
    }

    /// `#2137`.
    pub fn number_label(&self) -> String {
        format!("#{}", self.number)
    }

    /// What's known about the PR beyond its number, as both clients word it:
    /// `open · checks passing`. Empty when nothing is.
    pub fn status_label(&self) -> String {
        [self.state.map(PrState::label), self.ci.map(PrCi::label)]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ")
    }
}

/// `pr:` as it may appear in a task: the record, a bare number (`pr: 2137`,
/// hand-written), or a pull-request URL. Anything else reads as no PR rather
/// than failing the parse: an unparseable task file would drop the card from
/// the board.
pub fn deserialize_issue_pr<'de, D>(d: D) -> std::result::Result<Option<IssuePr>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Number(u64),
        Text(String),
        Record(IssuePr),
        Other(serde::de::IgnoredAny),
    }
    Ok(match Option::<Raw>::deserialize(d)? {
        Some(Raw::Number(number)) if number > 0 => Some(IssuePr::new(number, None)),
        Some(Raw::Text(text)) => pr_number_from_url(&text).map(|n| IssuePr::new(n, Some(text.trim().to_string()))),
        Some(Raw::Record(record)) if record.number > 0 => Some(record),
        _ => None,
    })
}

/// The PR number in a pull-request URL (`https://host/o/r/pull/2137`).
pub fn pr_number_from_url(url: &str) -> Option<u64> {
    let url = url.trim();
    if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(char::is_whitespace) {
        return None;
    }
    let (_, tail) = url.rsplit_once("/pull/")?;
    tail.split(['/', '?', '#']).next()?.parse().ok().filter(|n| *n > 0)
}

/// One Kanban card. Position within a column is given by `priority`
/// (0 = top); the storage layer keeps these contiguous within each column.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub id: String,
    pub title: String,
    pub column: Column,
    pub priority: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assigned_to: Option<String>,
    /// Name of the workflow this task runs under, matching the filename
    /// (`workflows/<name>.yaml`) minus the extension. Absent means the
    /// task uses the project's default workflow — see
    /// [`Issue::workflow_or_default`] and [`DEFAULT_WORKFLOW_NAME`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// The git branch this task operates on. Two modes (`Plans/workflows.md`
    /// §12): omitted at creation means the orchestrator will cut
    /// `<prefix>/<task-id>` off the resolved base branch when the task moves
    /// to `InProgress` and write the name back here; pre-filled at creation
    /// means use that branch as-is (the *release task* pattern).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The pull request opened for this task's branch, recorded by the
    /// `open_pr` action. See [`IssuePr`].
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_issue_pr"
    )]
    pub pr: Option<IssuePr>,
    /// Other task ids this task depends on. A task is **blocked** (see
    /// [`Issue::is_blocked`]) when any of these are not yet in
    /// [`Column::done()`]. Stored as a list rather than a reverse `blocks`
    /// field so cycle detection and dep editing only touch one file.
    /// Cycles are rejected at save time by
    /// [`shelbi_state::validate_depends_on`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub depends_on: Vec<String>,
    /// Optional hint to the orchestrator: prefer assigning this task to a
    /// workspace on the named machine. Persisted only; enforcement (or
    /// override) is the orchestrator's choice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefers_machine: Option<String>,
    /// Per-task overrides for Zen Mode: opt-in/out of auto-promote and
    /// adjust the check set against the project default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zen: Option<IssueZenConfig>,
    /// Per-task launch overrides: the runner kind / model / effort /
    /// permission mode this task should launch with, sitting at the TOP of
    /// the agent-launch resolution chain (above the project config and the
    /// agent's `agent.yaml` manifest). Lives under `launch:` in the task
    /// frontmatter. `None` means "no task-level override — resolve from the
    /// project/manifest chain as usual." See [`IssueLaunchConfig`] and
    /// [`crate::resolve_agent_launch`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launch: Option<IssueLaunchConfig>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Free-form parameters carried at the top level of the task's
    /// frontmatter. Used by a workflow's `git:` block to resolve `{{var}}`
    /// placeholders at task-load time (`Plans/workflows.md` §12). Captured
    /// via `#[serde(flatten)]` so a task can declare `feature: auth-rewrite`
    /// directly alongside the structured fields, which is what the workflow
    /// docs and `feature-task` example assume.
    ///
    /// Anything that is not a typed Issue field lands here — and the value is
    /// kept as a raw [`yaml_serde::Value`], not narrowed to `String`. This
    /// is the task half of the forward-compat contract (see the module docs
    /// on `shelbi_state`): when a *newer* binary adds a typed scalar field
    /// (say `retries: 2`) and an *older* binary reads the file, that field
    /// flattens in here. A `String`-typed map would fail flatten-deserialize
    /// on the non-string value and make the whole task file unparseable — the
    /// card would silently vanish from the board and `renumber_column` would
    /// renumber around it. Holding `yaml_serde::Value` lets any unknown field
    /// survive a read-modify-write on the old binary untouched.
    ///
    /// `{{var}}` substitution is still string-only by design: [`param_str`]
    /// and [`string_params`] expose only the string-valued entries, so a
    /// `{{count}}` backed by `count: 3` reads as *unresolved* rather than
    /// silently coercing the number into a branch name.
    ///
    /// [`param_str`]: Issue::param_str
    /// [`string_params`]: Issue::string_params
    #[serde(flatten, default, skip_serializing_if = "BTreeMap::is_empty")]
    pub params: BTreeMap<String, yaml_serde::Value>,
}

impl Issue {
    /// The frontmatter keys [`Issue`]'s typed fields own. Every other key is a
    /// free-form [`params`](Issue::params) entry, so a param can't be named one
    /// of these: it would read back as the typed field.
    pub const FIELD_KEYS: &'static [&'static str] = &[
        "id",
        "title",
        "column",
        "priority",
        "assigned_to",
        "workflow",
        "branch",
        "pr",
        "depends_on",
        "prefers_machine",
        "zen",
        "launch",
        "created_at",
        "updated_at",
    ];

    /// True iff any id in `depends_on` is not yet `Done` in `columns`.
    /// IDs missing from `columns` are treated as not-done (which matches
    /// the project-wide validation that rejects unknown ids at save time
    /// — if a dep id is unknown here, the safer answer is still blocked).
    pub fn is_blocked(&self, columns: &std::collections::HashMap<String, Column>) -> bool {
        let done = Column::done();
        self.depends_on
            .iter()
            .any(|id| columns.get(id) != Some(&done))
    }

    /// Context-free fallback for legacy paths/tests: the explicit
    /// [`Issue::workflow`] field if set, otherwise [`DEFAULT_WORKFLOW_NAME`].
    /// Runtime callers with project context should prefer the project-aware
    /// resolver in `shelbi_state` so `default_workflow:` is honored.
    pub fn workflow_or_default(&self) -> &str {
        self.workflow.as_deref().unwrap_or(DEFAULT_WORKFLOW_NAME)
    }

    /// A local issue's place in a column it shares with tracker issues, in the
    /// tracker's rank space (plan `Plans/tracker-per-workflow.md` D7): sorting
    /// a merged column by rank, where a tracker issue's rank is its
    /// `priority`, gives the column's one order. Stored as the `rank:`
    /// frontmatter key, so it rides [`Issue::params`]; `None` when the issue
    /// was never ranked against tracker issues (every issue of a project with
    /// no tracker).
    pub fn rank(&self) -> Option<f64> {
        self.params.get(ISSUE_RANK_KEY).and_then(yaml_serde::Value::as_f64)
    }

    /// Set (or, with `None`, clear) [`Issue::rank`]. Returns whether it changed.
    pub fn set_rank(&mut self, rank: Option<f64>) -> bool {
        if self.rank() == rank {
            return false;
        }
        match rank {
            Some(r) => {
                self.params.insert(ISSUE_RANK_KEY.to_string(), yaml_serde::Value::from(r));
            }
            None => {
                self.params.remove(ISSUE_RANK_KEY);
            }
        }
        true
    }

    /// A single string-valued param, or `None` when the key is absent or
    /// its value isn't a YAML string. Use this for frontmatter fields that
    /// are contractually strings (`agent:`, `{{var}}` sources) — a
    /// non-string value from a newer binary reads as absent rather than
    /// panicking a `String`-typed lookup.
    pub fn param_str(&self, key: &str) -> Option<&str> {
        self.params.get(key).and_then(yaml_serde::Value::as_str)
    }

    /// The string-valued subset of [`Issue::params`], for `{{var}}`
    /// substitution. Non-string params (numbers, bools, mappings — which
    /// only arise from a newer binary's typed fields flattening in on an
    /// older binary, or a hand-authored non-string frontmatter value) are
    /// dropped: the substitution grammar is string-only, so those keys are
    /// simply not substitutable rather than being coerced.
    pub fn string_params(&self) -> BTreeMap<String, String> {
        self.params
            .iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
            .collect()
    }

    /// Post-deserialize lint of [`Issue::params`] — the flattened catch-all
    /// for extra frontmatter keys. Returns one [`ParamDiagnostic`] per
    /// suspect key (in the map's sorted-key order), or an empty vec when
    /// every param is a plausible free-form string.
    ///
    /// This is a *diagnostic* layered on top of a deliberately tolerant
    /// parse — it never mutates and never fails. [`Issue::params`] holds raw
    /// [`yaml_serde::Value`]s so a newer binary's typed field survives a
    /// read-modify-write on an older one (see the field docs and the
    /// `non_string_params_round_trip…` test); that tolerance is what lets a
    /// misspelled optional field (`asigned_to:`) slip in as an anonymous
    /// param instead of erroring, and a non-string extra ride along
    /// silently. `validate_params` recovers the lost signal *without*
    /// re-tightening the parse: it names the offending key so a typo or a
    /// stray numeric field is actionable, while the card still loads.
    ///
    /// Two problem classes, at most one diagnostic per key (typo wins,
    /// since the fix is more specific):
    ///
    /// * [`ParamDiagnostic::LikelyTypo`] — the key is within one edit of a
    ///   known optional field ([`KNOWN_OPTIONAL_TASK_FIELDS`]). Warning:
    ///   the value round-trips, but the field the author meant is unset.
    /// * [`ParamDiagnostic::NonStringValue`] — the value isn't a string, so
    ///   `{{var}}` substitution (string-only) can never use it. Error,
    ///   naming the key.
    pub fn validate_params(&self) -> Vec<ParamDiagnostic> {
        let mut out = Vec::new();
        for (key, value) in &self.params {
            if let Some(suggestion) = closest_optional_field(key) {
                out.push(ParamDiagnostic::LikelyTypo {
                    field: key.clone(),
                    suggestion,
                });
            } else if !value.is_string() && !(key == ISSUE_RANK_KEY && value.is_number()) {
                out.push(ParamDiagnostic::NonStringValue {
                    field: key.clone(),
                    kind: yaml_value_kind(value),
                });
            }
        }
        out
    }
}

/// The frontmatter key holding a local issue's merged-column rank
/// ([`Issue::rank`]). A number, so it is never a `{{var}}` source, and
/// [`Issue::validate_params`] doesn't report it.
pub const ISSUE_RANK_KEY: &str = "rank";

/// The tracker-metadata key a tracker issue carries once it was made local
/// (`Plans/tracker-per-workflow.md` U1): `moved: local`. Its tracker copy is
/// canceled (closed as not planned on GitHub) and kept off Shelbi's board,
/// so only the local issue shows. Never on a local issue.
pub const ISSUE_MOVED_KEY: &str = "moved";

/// The value of [`ISSUE_MOVED_KEY`] on a tracker issue made local.
pub const ISSUE_MOVED_LOCAL: &str = "local";

/// The *optional* typed fields on [`Issue`] that a hand-authored frontmatter
/// might misspell into an anonymous [`Issue::params`] entry.
/// [`Issue::validate_params`] warns when an extra key is a single edit away
/// from one of these — the `asigned_to:`-for-`assigned_to:` slip.
///
/// Only optional fields are listed. Required fields (`id`, `title`,
/// `column`, `priority`, the timestamps) are omitted on purpose: dropping
/// or misspelling one of those already makes deserialize fail loudly, so a
/// near-miss warning there would be redundant noise.
pub const KNOWN_OPTIONAL_TASK_FIELDS: &[&str] = &[
    "assigned_to",
    "branch",
    "workflow",
    "prefers_machine",
    "zen",
    "launch",
];

/// A post-deserialize problem [`Issue::validate_params`] found in a task's
/// flattened [`Issue::params`]. See that method for why the check is a
/// non-fatal diagnostic layered on a tolerant parse rather than a parse
/// error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamDiagnostic {
    /// An extra key one Levenshtein edit from a known optional field
    /// ([`KNOWN_OPTIONAL_TASK_FIELDS`]) — almost always a misspelling of
    /// it. Warning-severity: the value still round-trips as a free-form
    /// param, but the typed field the author meant stays unset.
    LikelyTypo {
        field: String,
        suggestion: &'static str,
    },
    /// An extra key whose value isn't a string. `{{var}}` substitution is
    /// string-only, so a numeric/boolean/collection param can never resolve
    /// a placeholder — it's either a hand-authored mistake or a
    /// forward-compat artifact from a newer binary. Error-severity, naming
    /// the key, without failing the whole task the way the old
    /// `String`-typed map did.
    NonStringValue { field: String, kind: &'static str },
}

impl ParamDiagnostic {
    /// The offending param key.
    pub fn field(&self) -> &str {
        match self {
            ParamDiagnostic::LikelyTypo { field, .. }
            | ParamDiagnostic::NonStringValue { field, .. } => field,
        }
    }

    /// Whether this is error-severity ([`ParamDiagnostic::NonStringValue`])
    /// as opposed to a warning ([`ParamDiagnostic::LikelyTypo`]).
    pub fn is_error(&self) -> bool {
        matches!(self, ParamDiagnostic::NonStringValue { .. })
    }
}

impl std::fmt::Display for ParamDiagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParamDiagnostic::LikelyTypo { field, suggestion } => write!(
                f,
                "warning: unknown task field `{field}` looks like a typo of \
                 `{suggestion}`; it was kept as a free-form param, so the \
                 `{suggestion}:` field is unset",
            ),
            ParamDiagnostic::NonStringValue { field, kind } => write!(
                f,
                "error: task param `{field}` has a non-string ({kind}) value; \
                 placeholder substitution is string-only, so this param is \
                 unusable — remove it, or quote the value if it's meant to be text",
            ),
        }
    }
}

/// The known optional field within Levenshtein distance 1 of `key`, if any.
/// An exact match can't reach here — a correctly-spelled field name
/// deserializes into its typed slot, never into `params` — so only genuine
/// near-misses (distance exactly 1) are reported.
fn closest_optional_field(key: &str) -> Option<&'static str> {
    KNOWN_OPTIONAL_TASK_FIELDS
        .iter()
        .copied()
        .find(|field| levenshtein(key, field) == 1)
}

/// The YAML type name of `value`, for a diagnostic that tells the user what
/// kind of non-string value they wrote.
fn yaml_value_kind(value: &yaml_serde::Value) -> &'static str {
    match value {
        yaml_serde::Value::Null => "null",
        yaml_serde::Value::Bool(_) => "boolean",
        yaml_serde::Value::Number(_) => "number",
        yaml_serde::Value::String(_) => "string",
        yaml_serde::Value::Sequence(_) => "sequence",
        yaml_serde::Value::Mapping(_) => "mapping",
        yaml_serde::Value::Tagged(_) => "tagged",
    }
}

/// Classic Levenshtein edit distance, used only to spot single-character
/// typos of the short ASCII field names in [`KNOWN_OPTIONAL_TASK_FIELDS`].
/// Compares `char`s (not bytes) so multi-byte input can't split a codepoint;
/// the O(m·n) table is negligible at these lengths.
fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0usize; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Name of the workflow used when a task's `workflow:` frontmatter field
/// is absent and the project declares no `default_workflow:`. Kept as the
/// built-in fallback for legacy projects created before the two-workflow
/// scaffold; fresh projects declare `default_workflow: task` explicitly and
/// ship [`TASK_WORKFLOW_NAME`], [`SUBTASK_WORKFLOW_NAME`] and
/// [`RESEARCH_WORKFLOW_NAME`] YAML files.
pub const DEFAULT_WORKFLOW_NAME: &str = "default";

/// Name of the default shipped workflow: normal branch work with a review
/// gate, squash-merged to the base branch. Scaffolded to `workflows/task.yaml`
/// and set as a fresh project's `default_workflow:`. See
/// [`crate::workflow::task_workflow`].
pub const TASK_WORKFLOW_NAME: &str = "task";

/// Name of the shipped subtask workflow: a piece of a parent `task`, done on
/// its own branch and squash-merged into the parent's branch (`task/{{task}}`)
/// with no PR and no review. Scaffolded to `workflows/subtask.yaml`. See
/// [`crate::workflow::subtask_workflow`].
pub const SUBTASK_WORKFLOW_NAME: &str = "subtask";

/// Name of the shipped research workflow: a question, an investigation or a
/// plan, handed off as a written result with no branch, commit or PR. Written
/// to `workflows/research.yaml` when a project is created, never into a project
/// that already exists. See [`crate::workflow::research_workflow`].
pub const RESEARCH_WORKFLOW_NAME: &str = "research";

/// Max byte length of a task id. GitHub caps ref names at 255 bytes; we leave
/// a small buffer so refs derived from the id plus a configured/user prefix
/// stay pushable in normal use.
pub const MAX_TASK_ID_LEN: usize = 233;

/// Same character set as agent ids (kebab/snake alphanumeric), plus a length
/// cap so the derived task branch stays pushable to GitHub.
pub fn validate_task_id(s: &str) -> crate::Result<()> {
    validate_agent_id(s)?;
    if s.len() > MAX_TASK_ID_LEN {
        return Err(crate::Error::IssueIdTooLong {
            id: s.to_string(),
            len: s.len(),
            max: MAX_TASK_ID_LEN,
        });
    }
    Ok(())
}

/// Validate the `workflow:` value on a task frontmatter. The string is
/// used as a filename component (`workflows/<name>.yaml`) so it follows
/// the same character set as agent and task ids.
pub fn validate_workflow_name(s: &str) -> crate::Result<()> {
    validate_agent_id(s)
}

/// Validate a task's `branch:` override. The value flows into `git checkout`
/// / `git worktree add` on a possibly-remote worker; the SSH transport
/// shell-escapes it (so it survives as one word), but escaping alone doesn't
/// stop git from reading a leading `-` as a flag (argument injection). So we
/// pin the value to the task-id character set plus `/` (branch names are
/// conventionally slash-namespaced, e.g. `user/<id>` or `feature/foo`):
/// ASCII alphanumerics, `-`, `_`, `/`, and a required alphanumeric first
/// character. That rejects `-`-leading flags, `..`, and every shell/dash
/// metacharacter before the value can reach git. Length is bounded by
/// [`MAX_TASK_ID_LEN`] plus a small slack for the namespace prefix so the
/// derived ref stays under GitHub's 255-byte cap.
pub fn validate_branch(s: &str) -> crate::Result<()> {
    let first_ok = s
        .chars()
        .next()
        .map(|c| c.is_ascii_alphanumeric())
        .unwrap_or(false);
    let chars_ok = s
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/'));
    if !first_ok
        || !chars_ok
        || s.len() > 255
        || s.contains("..")
        || s.contains("//")
        || s.ends_with('/')
    {
        return Err(crate::Error::InvalidBranch(s.to_string()));
    }
    Ok(())
}

/// Validate a configured/generated branch prefix before it is combined with
/// a task id. Prefixes share the branch character set, may be namespaced with
/// `/`, and must compose predictably as `<prefix>/<task-id>`.
pub fn validate_branch_prefix(s: &str) -> crate::Result<()> {
    if s.is_empty() || s.ends_with('/') {
        return Err(crate::Error::InvalidBranch(s.to_string()));
    }
    validate_branch(s)
}

/// Validate a project name used as a directory component under
/// `~/.shelbi/projects/<name>/`. This is the storage-layer chokepoint, so
/// it enforces two invariants:
///
/// 1. **Single path component** — the name must resolve to exactly one
///    *normal* path component (never empty, no separator, never `.`/`..`),
///    which closes the `../`-traversal hole at
///    (`shelbi_state::project_dir`).
/// 2. **Agent-id charset** — the name must also be a valid [`validate_agent_id`].
///    Dashboard setup derives an agent id from the project name (and the
///    loader re-validates the name as one), so a name that isn't a valid
///    agent id — e.g. `Shaft`, `My App`, `shelbi.rs` — would pass storage
///    but then crash at launch. Reusing [`validate_agent_id`] here keeps
///    the two rules from drifting apart. Callers feed this the *normalized*
///    name (see [`normalize_project_name`]), which always passes.
///
/// The agent-id charset already excludes `/` and `.`, so it subsumes the
/// single-component check for any accepted name; the explicit component
/// check is retained as defense-in-depth at the traversal chokepoint.
pub fn validate_project_name(s: &str) -> crate::Result<()> {
    use std::path::{Component, Path};
    let mut comps = Path::new(s).components();
    let single_component = matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(c)), None) if c.to_str() == Some(s)
    );
    if !single_component || validate_agent_id(s).is_err() {
        return Err(crate::Error::InvalidProjectName(s.to_string()));
    }
    Ok(())
}

/// Normalize a candidate project name into the agent-id charset so it can
/// safely become a filesystem path component *and* a derived agent id.
///
/// Project names default to a repo-folder basename, which routinely carries
/// uppercase letters, spaces, or dots (`Shaft`, `My App`, `shelbi.rs`) that
/// [`validate_agent_id`] — and therefore the dashboard setup that derives an
/// agent id from the name — rejects. Rather than hard-fail onboarding, we
/// slugify:
///   - lowercase;
///   - collapse any run of characters outside `[a-z0-9_-]` into a single `-`;
///   - trim leading/trailing `-`/`_` (which also strips any leading char
///     that would otherwise leave the id starting on a separator).
///
/// Returns the normalized name, or [`Error::InvalidProjectName`](crate::Error::InvalidProjectName)
/// when the input reduces to something empty or still invalid (e.g. a name
/// that was all punctuation) so the caller can surface a clear error with a
/// suggestion. Examples: `Shaft` → `shaft`, `My App` → `my-app`,
/// `shelbi.rs` → `shelbi-rs`.
pub fn normalize_project_name(input: &str) -> crate::Result<String> {
    let mut slug = String::with_capacity(input.len());
    let mut prev_dash = false;
    for c in input.chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            slug.push(c);
            prev_dash = false;
        } else if !prev_dash {
            slug.push('-');
            prev_dash = true;
        }
    }
    let normalized = slug.trim_matches(|c| c == '-' || c == '_').to_string();
    // A valid agent id starts with a lowercase letter or digit, which the
    // trim above guarantees for any non-empty result. Round-trip through the
    // real validator so `normalize` and `validate` can never disagree.
    validate_project_name(&normalized)
        .map_err(|_| crate::Error::InvalidProjectName(input.to_string()))?;
    Ok(normalized)
}

// ---------------------------------------------------------------------------
// Zen Mode

/// Project-level Zen Mode configuration. Stored under the `zen:` key in
/// the project YAML. Defaults are tuned for a small repo with a sane CI
/// pipeline — `checks.local` empty, 15-minute CI timeout, no extra
/// danger paths beyond the built-in list.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZenConfig {
    /// Local checks run before promotion (e.g. `cargo test`, `npm test`).
    #[serde(default)]
    pub checks: ZenChecks,
    /// How long Zen Mode will wait for CI to report a verdict before
    /// timing out the promotion. Serialized as a number of seconds.
    #[serde(default = "default_ci_timeout", with = "duration_secs")]
    pub ci_timeout: Duration,
    /// Glob patterns considered too sensitive to auto-promote. By default
    /// this *extends* the built-in list (see [`Project::builtin_danger_paths`]);
    /// projects can opt into a full override via the `override` variant.
    #[serde(default)]
    pub danger_paths: ZenDangerPaths,
}

impl Default for ZenConfig {
    fn default() -> Self {
        Self {
            checks: ZenChecks::default(),
            ci_timeout: default_ci_timeout(),
            danger_paths: ZenDangerPaths::default(),
        }
    }
}

/// Default CI wait: 15 minutes.
fn default_ci_timeout() -> Duration {
    Duration::from_secs(15 * 60)
}

/// One gibibyte, in bytes. Shelbi's disk accounting is done in bytes so the
/// `du`/`statvfs` numbers compare directly; the YAML knobs are in GiB because
/// that is the unit a human reasons about when sizing a `target/`.
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Default cap on the hub checkout's shared Rust `target/`, in GiB. A fresh
/// debug build of a medium Rust workspace is roughly 9 GiB; 20 GiB leaves
/// headroom for incremental growth while still bounding the unbounded
/// accumulation that fills the hub disk over a week of Zen runs.
pub const DEFAULT_DISK_TARGET_CAP_GIB: u64 = 20;

/// Default free-space threshold, in GiB, below which the heartbeat line and
/// `shelbi status` warn. A full data volume looks like a wedged hub (probes
/// hang, heartbeats stop), so the warning fires with enough headroom to act
/// before the volume actually fills.
pub const DEFAULT_DISK_LOW_FREE_GIB: u64 = 20;

/// Hub disk-management knobs, stored under the `disk:` key in the project YAML.
///
/// Both knobs are optional and fold to a shipped default (20 GiB) via the
/// accessor methods, so an existing project with no `disk:` block picks up the
/// defaults with no YAML change. A `0` is treated as "unset" and also folds to
/// the default rather than disabling the guard — a zero cap or zero threshold
/// would be the failure mode these exist to prevent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiskConfig {
    /// Size cap on the hub checkout's shared Rust `target/`, in GiB. Before a
    /// Zen probe builds, a `target/` larger than this is cleared first (unless
    /// anyone is building in it or running from it). `None`/`0` ⇒
    /// [`DEFAULT_DISK_TARGET_CAP_GIB`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_cap_gib: Option<u64>,
    /// Free-space threshold on the volume holding the project's `work_dir`, in
    /// GiB. When free space drops below this, the heartbeat line carries
    /// `disk_low=true` and `shelbi status` shows a warning. `None`/`0` ⇒
    /// [`DEFAULT_DISK_LOW_FREE_GIB`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_free_gib: Option<u64>,
}

impl DiskConfig {
    /// True when nothing is set, so the block can be elided from the wire form.
    pub fn is_default(&self) -> bool {
        *self == DiskConfig::default()
    }

    /// The configured `target/` size cap in bytes, folding an unset or zero
    /// knob to the shipped default.
    pub fn target_cap_bytes(&self) -> u64 {
        self.target_cap_gib
            .filter(|&g| g > 0)
            .unwrap_or(DEFAULT_DISK_TARGET_CAP_GIB)
            * GIB
    }

    /// The configured low-disk free-space threshold in bytes, folding an unset
    /// or zero knob to the shipped default.
    pub fn low_free_bytes(&self) -> u64 {
        self.low_free_gib
            .filter(|&g| g > 0)
            .unwrap_or(DEFAULT_DISK_LOW_FREE_GIB)
            * GIB
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ZenChecks {
    /// Shell commands run locally before the workspace hands off to CI.
    /// Each entry is a single command line, executed in the worktree
    /// root.
    #[serde(default)]
    pub local: Vec<String>,
}

/// How the project's `danger_paths` list interacts with the built-in
/// list. `Extend` (default) keeps the built-in patterns and adds the
/// user's; `Override` replaces them entirely. The wire format is a map
/// with a single `extend:` or `override:` key — we hand-roll it via
/// [`ZenDangerPathsRepr`] because yaml_serde's externally-tagged
/// default uses YAML tags (`!extend`), which are awkward to write in a
/// hand-edited project file. A bare sequence (`danger_paths: [..]`) is
/// also accepted as shorthand for `extend:` — see [`ZenDangerPathsWire`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ZenDangerPathsWire", into = "ZenDangerPathsRepr")]
pub enum ZenDangerPaths {
    Extend(Vec<String>),
    Override(Vec<String>),
}

impl Default for ZenDangerPaths {
    fn default() -> Self {
        ZenDangerPaths::Extend(Vec::new())
    }
}

/// Wire form for [`ZenDangerPaths`]: exactly one of `extend` / `override`
/// is set. Both being set, or neither, is a deserialization error.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ZenDangerPathsRepr {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extend: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "override")]
    override_: Option<Vec<String>>,
}

/// Deserialization-only wrapper that lets `danger_paths:` be written as
/// either the map form (`{ extend: [..] }` / `{ override: [..] }`) or a
/// bare sequence (`danger_paths: [".env"]`), the latter being shorthand
/// for `extend:`. Without this, the intuitive list form failed the whole
/// project load with a raw serde error.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ZenDangerPathsWire {
    /// Bare sequence — treated as `extend`.
    Bare(Vec<String>),
    /// Map form with a single `extend:` or `override:` key.
    Map(ZenDangerPathsRepr),
}

impl TryFrom<ZenDangerPathsWire> for ZenDangerPaths {
    type Error = &'static str;
    fn try_from(w: ZenDangerPathsWire) -> Result<Self, Self::Error> {
        match w {
            ZenDangerPathsWire::Bare(v) => Ok(ZenDangerPaths::Extend(v)),
            ZenDangerPathsWire::Map(r) => ZenDangerPaths::try_from(r),
        }
    }
}

impl TryFrom<ZenDangerPathsRepr> for ZenDangerPaths {
    type Error = &'static str;
    fn try_from(r: ZenDangerPathsRepr) -> Result<Self, Self::Error> {
        match (r.extend, r.override_) {
            (Some(_), Some(_)) => {
                Err("zen.danger_paths: set either `extend:` or `override:`, not both")
            }
            (Some(v), None) => Ok(ZenDangerPaths::Extend(v)),
            (None, Some(v)) => Ok(ZenDangerPaths::Override(v)),
            (None, None) => Ok(ZenDangerPaths::default()),
        }
    }
}

impl From<ZenDangerPaths> for ZenDangerPathsRepr {
    fn from(p: ZenDangerPaths) -> Self {
        match p {
            ZenDangerPaths::Extend(v) => Self {
                extend: Some(v),
                override_: None,
            },
            ZenDangerPaths::Override(v) => Self {
                extend: None,
                override_: Some(v),
            },
        }
    }
}

/// Built-in danger paths: always part of the resolved list when the
/// project uses the `extend` variant (the default). Patterns are glob
/// strings; matching is the caller's job.
pub const BUILTIN_DANGER_PATHS: &[&str] = &[
    ".github/workflows/**",
    "scripts/install.sh",
    "*.yaml",
    "*.yml",
    "LICENSE",
    "package-lock.json",
    "Cargo.lock",
];

/// Recognized project shapes. Each shape contributes a fixed set of
/// danger paths that get merged on top of [`BUILTIN_DANGER_PATHS`] when
/// the project uses the `extend` variant.
///
/// Detection is intentionally coarse: presence of a single sentinel
/// file. The goal is "good defaults for the common case", not exhaustive
/// classification — a project that wants finer control sets
/// `zen.danger_paths.override:`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectShape {
    /// `Cargo.toml` with a `[workspace]` section at the repo root.
    CargoWorkspace,
    /// `package.json` at the repo root (covers Next.js, plain Node,
    /// monorepos that hoist a root manifest).
    Node,
    /// `.github/` directory at the repo root.
    GitHub,
    /// `Dockerfile` or `compose.yaml` at the repo root.
    Docker,
    /// `shelbi.yaml` or `.shelbi/` directory at the repo root.
    Shelbi,
}

impl ProjectShape {
    /// Short human label, used by `shelbi zen status`.
    pub fn label(self) -> &'static str {
        match self {
            ProjectShape::CargoWorkspace => "cargo workspace",
            ProjectShape::Node => "node / next.js",
            ProjectShape::GitHub => "github",
            ProjectShape::Docker => "docker",
            ProjectShape::Shelbi => "shelbi",
        }
    }

    /// Danger paths contributed by this shape. Order is stable so the
    /// resolved list is deterministic.
    pub fn danger_paths(self) -> &'static [&'static str] {
        match self {
            ProjectShape::CargoWorkspace => &[
                "Cargo.toml",
                "Cargo.lock",
                "rust-toolchain.toml",
                ".cargo/config.toml",
            ],
            ProjectShape::Node => &[
                "package.json",
                "package-lock.json",
                "next.config.*",
                "vercel.json",
                ".npmrc",
            ],
            ProjectShape::GitHub => &[".github/CODEOWNERS", ".github/dependabot.yml"],
            ProjectShape::Docker => &["Dockerfile", "compose.yaml"],
            ProjectShape::Shelbi => &[".shelbi/**", "shelbi.yaml"],
        }
    }
}

/// Scan `root` for the project-shape signals listed on [`ProjectShape`].
/// Returns shapes in a stable order (Cargo → Node → GitHub → Docker →
/// Shelbi); duplicate shapes never appear. Missing or unreadable files
/// produce no signal — the function never errors.
pub fn detect_project_shapes(root: &Path) -> Vec<ProjectShape> {
    let mut out = Vec::new();

    if let Ok(s) = std::fs::read_to_string(root.join("Cargo.toml")) {
        if s.contains("[workspace]") {
            out.push(ProjectShape::CargoWorkspace);
        }
    }

    if root.join("package.json").is_file() {
        out.push(ProjectShape::Node);
    }

    if root.join(".github").is_dir() {
        out.push(ProjectShape::GitHub);
    }

    if root.join("Dockerfile").is_file() || root.join("compose.yaml").is_file() {
        out.push(ProjectShape::Docker);
    }

    if root.join("shelbi.yaml").is_file() || root.join(".shelbi").is_dir() {
        out.push(ProjectShape::Shelbi);
    }

    out
}

/// Per-task Zen Mode overrides. Lives under `zen:` in the task
/// frontmatter. Every field is optional so a task can adjust just one
/// dimension.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueZenConfig {
    /// Explicit opt-in/out of Zen Mode promotion for this task. `None`
    /// means "follow project default"; `Some(false)` is the canonical
    /// way to keep a sensitive task on the manual-review path even when
    /// the project is otherwise in Zen Mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Checks to run *in addition to* the project's `zen.checks.local`.
    /// Ignored when `checks_only` is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_additional: Vec<String>,
    /// Checks to run *instead of* the project's `zen.checks.local`.
    /// Takes precedence over `checks_additional`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks_only: Vec<String>,
}

/// Per-task launch overrides — the highest-precedence tier of the
/// agent-launch resolution chain, above the project config and the agent's
/// `agent.yaml` manifest. Lives under `launch:` in the task frontmatter.
/// Every field is optional so a task can override just one dimension (say,
/// bump only the model) and let the rest fall through to the project /
/// manifest / built-in default chain.
///
/// The runner-kind override (`runner`) selects which kind resolves; the
/// `model` / `effort` overrides then apply to *that* resolved kind. The
/// `permission_mode` field is a **request**, not an escalation: like the
/// manifest's, it is clamped to the project's `workspace_permissions_mode`
/// ceiling by [`crate::resolve_agent_launch`], so a task can only tighten
/// (or match) the project's permission mode, never loosen it.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct IssueLaunchConfig {
    /// Force this task onto a specific runner kind, overriding the project's
    /// `agents.<name>.runner` and the manifest's `preferred_runner`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<RunnerKind>,
    /// Model for the resolved kind, overriding the project's
    /// `runners.<kind>.model` and the manifest's `runners.<kind>.model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Reasoning effort for the resolved kind, overriding the project's and
    /// manifest's `runners.<kind>.reasoning_effort`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<crate::agent_manifest::ReasoningEffort>,
    /// Requested permission mode. Clamped to the project ceiling (never
    /// escalated) — see [`crate::clamp_permission_mode`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

/// Resolve the effective check list for a task: `checks_only` replaces
/// the project list, `checks_additional` extends it, and absent both the
/// project's `zen.checks.local` is returned verbatim.
///
/// This is the legacy (workflow-unaware) form. New call sites should
/// prefer [`checks_for_task_in_workflow`], which threads the task's
/// workflow into the resolution chain so a per-workflow `zen.checks`
/// override wins over the project-level default.
pub fn checks_for_task(project: &Project, task: &Issue) -> Vec<String> {
    checks_for_task_in_workflow(project, None, task)
}

/// Resolve the effective check list for `task` against `project`, with
/// an optional `workflow` whose per-workflow `zen.checks` override (if
/// set) supersedes `project.zen.checks`. Per-task overrides on the task
/// frontmatter (`zen.checks_only` / `checks_additional`) still win
/// against whichever layer supplied the workflow-level base list.
///
/// Resolution order from base to override:
///
/// 1. Project-level `zen.checks.local`.
/// 2. Per-workflow `WorkflowZenConfig::checks.local` (if set), replacing 1.
/// 3. Per-task `IssueZenConfig::checks_only` (if set), replacing 2.
/// 4. Otherwise per-task `IssueZenConfig::checks_additional` extending 2.
///
/// Pass `workflow: None` to skip the workflow layer entirely — the
/// helper still applies the project + per-task rules and matches the
/// legacy [`checks_for_task`] behavior.
pub fn checks_for_task_in_workflow(
    project: &Project,
    workflow: Option<&crate::Workflow>,
    task: &Issue,
) -> Vec<String> {
    let base = workflow
        .and_then(|w| w.zen.as_ref())
        .and_then(|z| z.checks.as_ref())
        .map(|c| c.local.clone())
        .unwrap_or_else(|| project.zen.checks.local.clone());
    match task.zen.as_ref() {
        Some(z) if !z.checks_only.is_empty() => z.checks_only.clone(),
        Some(z) if !z.checks_additional.is_empty() => {
            let mut out = base;
            out.extend(z.checks_additional.iter().cloned());
            out
        }
        _ => base,
    }
}

/// Resolve the effective Zen `ci_timeout` for `project` + an optional
/// `workflow`. The workflow's `zen.ci_timeout` override wins when set;
/// otherwise the project default applies.
pub fn ci_timeout_for_workflow(project: &Project, workflow: Option<&crate::Workflow>) -> Duration {
    workflow
        .and_then(|w| w.zen.as_ref())
        .and_then(|z| z.ci_timeout)
        .unwrap_or(project.zen.ci_timeout)
}

/// Resolve the effective danger-glob list for `project` + an optional
/// `workflow`. When the workflow declares `zen.danger_paths`, *that*
/// list owns the `extend` vs `override` decision — the workflow's
/// `extend` extends the project's resolved list, and `override`
/// replaces it outright. When the workflow has no `danger_paths`
/// override, falls back to [`danger_paths_for_project`].
///
/// This mirrors the project-level resolution rule one level out: the
/// per-workflow override is structurally the same shape as the
/// project-level config, so a workflow can shadow `extend`/`override`
/// independently.
pub fn danger_paths_for_workflow(
    project: &Project,
    workflow: Option<&crate::Workflow>,
) -> Vec<String> {
    let Some(wz) = workflow.and_then(|w| w.zen.as_ref()) else {
        return danger_paths_for_project(project);
    };
    let Some(custom) = wz.danger_paths.as_ref() else {
        return danger_paths_for_project(project);
    };
    match custom {
        ZenDangerPaths::Extend(extra) => {
            let mut out = danger_paths_for_project(project);
            out.extend(extra.iter().cloned());
            dedupe_preserve_order(out)
        }
        ZenDangerPaths::Override(custom) => custom.clone(),
    }
}

/// Resolve the effective danger-path list for a project.
///
/// In `Extend` mode (the default) the result is `builtin ++ detected ++
/// user-extend`, deduplicated while preserving first occurrence. The
/// `detected` segment comes from [`Project::detect_shapes`] and is empty
/// for any project whose YAML hasn't been loaded through `load_project`
/// (e.g. fixtures constructed inline in tests).
///
/// In `Override` mode the user's list wins outright — no builtins, no
/// detected paths. This is the escape hatch for projects with a
/// non-standard layout that the shape detector would mis-classify.
pub fn danger_paths_for_project(project: &Project) -> Vec<String> {
    match &project.zen.danger_paths {
        ZenDangerPaths::Extend(extra) => {
            let mut out: Vec<String> = BUILTIN_DANGER_PATHS.iter().map(|s| s.to_string()).collect();
            for shape in &project.detected_shapes {
                for p in shape.danger_paths() {
                    out.push((*p).to_string());
                }
            }
            out.extend(extra.iter().cloned());
            dedupe_preserve_order(out)
        }
        ZenDangerPaths::Override(custom) => custom.clone(),
    }
}

fn dedupe_preserve_order(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for s in items {
        if seen.insert(s.clone()) {
            out.push(s);
        }
    }
    out
}

/// Serde adapter that stores a `Duration` as an integer number of
/// seconds in YAML/JSON. Keeps the project YAML readable while letting
/// the in-memory type stay a `Duration`.
mod duration_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(d.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
        let secs = u64::deserialize(d)?;
        Ok(Duration::from_secs(secs))
    }
}

// ---------------------------------------------------------------------------
// Agent id validation

/// Validate an agent id: lowercase kebab-case alphanumerics,
/// hyphen/underscore-separated.
///
/// Uppercase is rejected — not merely conventional. Ids become
/// case-preserving filesystem paths (`<id>.md`) and git refs
/// (`<prefix>/<id>`), and macOS's default case-insensitive APFS/HFS+ and
/// git's `core.ignorecase=true` treat `Fix-Login` and `fix-login` as the
/// same path. Two ids differing only in case would silently overwrite one
/// another, so we pin the id to a single case at the validation
/// chokepoint. Also used for task ids, workflow names, and any other
/// identifier that maps to a path component.
pub fn validate_agent_id(s: &str) -> crate::Result<()> {
    if s.is_empty() {
        return Err(crate::Error::InvalidAgentId(s.to_string()));
    }
    let ok = s
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    let starts_ok = s
        .chars()
        .next()
        .map(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .unwrap_or(false);
    if !ok || !starts_ok {
        return Err(crate::Error::InvalidAgentId(s.to_string()));
    }
    Ok(())
}

#[cfg(test)]
mod pr_tests {
    use super::*;

    #[test]
    fn labels_read_as_both_clients_show_them() {
        let mut pr = IssuePr::new(2137, Some("https://h/o/r/pull/2137".into()));
        assert_eq!(pr.number_label(), "#2137");
        assert_eq!(pr.status_label(), "");
        pr.state = Some(PrState::Merged);
        assert_eq!(pr.status_label(), "merged");
        pr.ci = Some(PrCi::Passing);
        assert_eq!(pr.status_label(), "merged · checks passing");
        pr.state = None;
        pr.ci = Some(PrCi::Failing);
        assert_eq!(pr.status_label(), "checks failing");
    }

    #[test]
    fn a_pr_number_comes_only_from_a_pull_request_url() {
        assert_eq!(pr_number_from_url("https://github.com/o/r/pull/42"), Some(42));
        assert_eq!(pr_number_from_url("https://github.com/o/r/pull/42/files"), Some(42));
        assert_eq!(pr_number_from_url("https://github.com/o/r/pull/42#issuecomment-1"), Some(42));
        assert_eq!(pr_number_from_url("https://github.com/o/r/issues/42"), None);
        assert_eq!(pr_number_from_url("https://github.com/o/r/pull/x"), None);
        assert_eq!(pr_number_from_url("ftp://github.com/o/r/pull/42"), None);
        assert_eq!(pr_number_from_url("see https://github.com/o/r/pull/42"), None);
    }

    #[test]
    fn the_record_stores_only_what_is_set() {
        let yaml = yaml_serde::to_string(&IssuePr::new(7, Some("https://h/pull/7".into()))).unwrap();
        assert!(!yaml.contains("state") && !yaml.contains("ci"), "{yaml}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorkflowZenConfig;

    /// A new typed field has to join [`Issue::FIELD_KEYS`], or a `--param` could
    /// be named after it and read back as the field.
    #[test]
    fn field_keys_name_every_typed_issue_field() {
        let now = chrono::Utc::now();
        let issue = Issue {
            id: "t".into(),
            title: "t".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: Some("a".into()),
            workflow: Some("w".into()),
            branch: Some("b".into()),
            pr: Some(IssuePr::new(1, None)),
            depends_on: vec!["d".into()],
            prefers_machine: Some("m".into()),
            zen: Some(IssueZenConfig::default()),
            launch: Some(IssueLaunchConfig::default()),
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        };
        let value = yaml_serde::to_value(&issue).unwrap();
        let mut keys: Vec<&str> = value
            .as_mapping()
            .unwrap()
            .keys()
            .map(|k| k.as_str().unwrap())
            .collect();
        let mut expected = Issue::FIELD_KEYS.to_vec();
        keys.sort_unstable();
        expected.sort_unstable();
        assert_eq!(keys, expected);
    }



    #[test]
    fn agent_id_validation() {
        assert!(validate_agent_id("fix-login-bug").is_ok());
        assert!(validate_agent_id("fix_login_bug").is_ok());
        assert!(validate_agent_id("abc123").is_ok());
        assert!(validate_agent_id("").is_err());
        assert!(validate_agent_id("-leading-hyphen").is_err());
        assert!(validate_agent_id("has spaces").is_err());
        assert!(validate_agent_id("slash/in/id").is_err());
        // Uppercase is rejected: `Fix-Login` and `fix-login` would collide
        // on macOS's case-insensitive FS/git and silently overwrite.
        assert!(validate_agent_id("Fix-Login").is_err());
        assert!(validate_agent_id("fixLogin").is_err());
        assert!(validate_agent_id("ABC").is_err());
        // A leading digit is fine; a leading uppercase letter is not.
        assert!(validate_agent_id("1abc").is_ok());
        assert!(validate_agent_id("Abc").is_err());
    }

    #[test]
    fn task_id_rejects_uppercase() {
        // validate_task_id delegates to validate_agent_id, so the same
        // case rule guards the `<id>.md` file and generated task branch.
        assert!(validate_task_id("fix-login").is_ok());
        assert!(validate_task_id("Fix-Login").is_err());
    }

    #[test]
    fn branch_validation() {
        // Namespaced branches — the common shape — pass.
        assert!(validate_branch("shelbi/fix-login-bug").is_ok());
        assert!(validate_branch("feature/auth-rewrite").is_ok());
        assert!(validate_branch("main").is_ok());
        assert!(validate_branch("release_2").is_ok());

        // Empty and leading-`-` (git flag injection) are rejected.
        assert!(validate_branch("").is_err());
        assert!(validate_branch("-b").is_err());
        assert!(validate_branch("--upload-pack=touch /tmp/x").is_err());
        assert!(validate_branch("-leading").is_err());

        // A leading slash (no alphanumeric first char) is rejected too.
        assert!(validate_branch("/etc/passwd").is_err());

        // Shell metacharacters that would re-tokenize on the SSH wire.
        assert!(validate_branch("a b").is_err());
        assert!(validate_branch("a;rm -rf /").is_err());
        assert!(validate_branch("$(touch x)").is_err());
        assert!(validate_branch("a`id`").is_err());
        assert!(validate_branch("a&&b").is_err());
        // `.` is outside the charset, so `..` traversal-style refs are out.
        assert!(validate_branch("a..b").is_err());

        // Over the 255-byte ref cap.
        assert!(validate_branch(&"a".repeat(256)).is_err());
        assert!(validate_branch(&"a".repeat(255)).is_ok());
    }

    #[test]
    fn status_glyphs_unique() {
        let glyphs = [
            Status::Queued.glyph(),
            Status::Running.glyph(),
            Status::Waiting.glyph(),
            Status::Done.glyph(),
            Status::Error.glyph(),
            Status::Archived.glyph(),
        ];
        let unique: std::collections::HashSet<_> = glyphs.iter().collect();
        assert_eq!(unique.len(), glyphs.len());
    }



    #[test]
    fn column_serde_roundtrip() {
        for c in Column::core() {
            let y = yaml_serde::to_string(&c).unwrap();
            let back: Column = yaml_serde::from_str(&y).unwrap();
            assert_eq!(c, back);
        }
        // Wire format keeps the legacy snake_case form for the core ids so
        // an older binary still parses the `column:` field.
        assert_eq!(
            yaml_serde::to_string(&Column::in_progress())
                .unwrap()
                .trim(),
            "in_progress"
        );
        // A custom / archived status round-trips through its verbatim id.
        let canceled: Column =
            yaml_serde::from_str(&yaml_serde::to_string(&Column::canceled()).unwrap()).unwrap();
        assert_eq!(canceled, Column::canceled());
        assert_eq!(
            yaml_serde::to_string(&Column::canceled()).unwrap().trim(),
            "canceled"
        );
        // The legacy snake_case on-disk spelling still deserializes onto the
        // canonical kebab-case id, so old task files keep loading.
        assert_eq!(
            yaml_serde::from_str::<Column>("in_progress").unwrap(),
            Column::in_progress()
        );
    }

    #[test]
    fn column_from_str_friendly_aliases() {
        use std::str::FromStr;
        assert_eq!(Column::from_str("backlog").unwrap(), Column::backlog());
        assert_eq!(Column::from_str("to-do").unwrap(), Column::todo());
        assert_eq!(Column::from_str("WIP").unwrap(), Column::in_progress());
        assert_eq!(
            Column::from_str("in-progress").unwrap(),
            Column::in_progress()
        );
        assert_eq!(
            Column::from_str("ready-for-review").unwrap(),
            Column::review()
        );
        assert_eq!(Column::from_str("complete").unwrap(), Column::done());
        // Any other string is a valid custom status id, not an error — the
        // board no longer whitelists a fixed set of positions.
        assert_eq!(Column::from_str("qa").unwrap().as_str(), "qa");
        assert_eq!(Column::canceled().as_str(), "canceled");
    }

    #[test]
    fn column_category_maps_core_ids_including_canceled() {
        use crate::StatusCategory;
        assert_eq!(Column::backlog().category(), StatusCategory::Backlog);
        assert_eq!(Column::todo().category(), StatusCategory::Ready);
        assert_eq!(Column::in_progress().category(), StatusCategory::Active);
        assert_eq!(Column::review().category(), StatusCategory::Handoff);
        assert_eq!(Column::done().category(), StatusCategory::Done);
        assert_eq!(Column::canceled().category(), StatusCategory::Archived);
    }

    #[test]
    fn task_depends_on_defaults_to_empty_and_omits_in_serialization() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.depends_on.is_empty());
        let back = yaml_serde::to_string(&t).unwrap();
        assert!(!back.contains("depends_on"));
    }

    #[test]
    fn task_workflow_branch_depends_on_round_trip_together() {
        // The three frontmatter fields added in
        // `tasks-add-workflow-branch-depends-on-frontmatter-fields...`
        // round-trip together with their expected wire shape: a string,
        // a string, and a sequence of strings.
        let yaml = r#"
id: build-login
title: Build the login form
column: in_progress
priority: 0
workflow: feature-task
branch: feature/auth-rewrite
depends_on:
  - scaffold-auth
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(t.workflow.as_deref(), Some("feature-task"));
        assert_eq!(t.branch.as_deref(), Some("feature/auth-rewrite"));
        assert_eq!(t.depends_on, vec!["scaffold-auth".to_string()]);

        let back = yaml_serde::to_string(&t).unwrap();
        assert!(back.contains("workflow: feature-task"));
        assert!(back.contains("branch: feature/auth-rewrite"));
        assert!(back.contains("depends_on"));
        assert!(back.contains("- scaffold-auth"));

        // Stable second round-trip — no spurious normalization.
        let t2: Issue = yaml_serde::from_str(&back).unwrap();
        assert_eq!(yaml_serde::to_string(&t2).unwrap(), back);
    }

    #[test]
    fn task_workflow_defaults_to_none_and_omits_in_serialization() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.workflow.is_none());
        // Absent `workflow:` routes to the canonical default name; no
        // caller has to special-case `Option::None`.
        assert_eq!(t.workflow_or_default(), DEFAULT_WORKFLOW_NAME);
        let back = yaml_serde::to_string(&t).unwrap();
        assert!(!back.contains("workflow"));
    }

    #[test]
    fn task_workflow_or_default_prefers_explicit() {
        let mut t: Issue = yaml_serde::from_str(
            r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#,
        )
        .unwrap();
        assert_eq!(t.workflow_or_default(), DEFAULT_WORKFLOW_NAME);
        t.workflow = Some("design-review".into());
        assert_eq!(t.workflow_or_default(), "design-review");
    }

    #[test]
    fn task_branch_defaults_to_none_and_omits_in_serialization() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.branch.is_none());
        let back = yaml_serde::to_string(&t).unwrap();
        assert!(!back.contains("branch"));
    }

    #[test]
    fn workflow_name_validation_matches_id_rules() {
        // Same character class as task ids — workflow names are filename
        // components (`workflows/<name>.yaml`), so spaces and slashes are
        // rejected for the same reason.
        assert!(validate_workflow_name("default").is_ok());
        assert!(validate_workflow_name("feature-task").is_ok());
        assert!(validate_workflow_name("design_review").is_ok());
        assert!(validate_workflow_name("").is_err());
        assert!(validate_workflow_name("has spaces").is_err());
        assert!(validate_workflow_name("slash/in/name").is_err());
        assert!(validate_workflow_name("-leading-hyphen").is_err());
    }

    #[test]
    fn project_name_enforces_agent_id_charset_and_rejects_traversal() {
        // Security-critical: a name must be exactly one *normal* path
        // component so it can't escape `~/.shelbi/projects/`.
        assert!(validate_project_name("shelbi").is_ok());
        assert!(validate_project_name("my-app").is_ok());
        assert!(validate_project_name("my_app").is_ok());
        assert!(validate_project_name("app2").is_ok());
        // Now enforces the agent-id charset (the storage chokepoint must
        // match the derived agent id): uppercase and dots are rejected.
        assert!(validate_project_name("My.App").is_err());
        assert!(validate_project_name("Shaft").is_err());
        // Traversal / separators / specials are rejected.
        assert!(validate_project_name("").is_err());
        assert!(validate_project_name(".").is_err());
        assert!(validate_project_name("..").is_err());
        assert!(validate_project_name("../other").is_err());
        assert!(validate_project_name("a/b").is_err());
        assert!(validate_project_name("/abs").is_err());
        assert!(validate_project_name("nested/../escape").is_err());
    }

    #[test]
    fn normalize_project_name_slugifies_into_agent_id_charset() {
        // Uppercase folder basename → lowercase id (the reported bug).
        assert_eq!(normalize_project_name("Shaft").unwrap(), "shaft");
        // Spaces and dots collapse to a single `-`.
        assert_eq!(normalize_project_name("My App").unwrap(), "my-app");
        assert_eq!(normalize_project_name("shelbi.rs").unwrap(), "shelbi-rs");
        // A whole run of invalid chars collapses to a single `-`, and
        // leading/trailing separators are trimmed.
        assert_eq!(normalize_project_name("my...app").unwrap(), "my-app");
        assert_eq!(normalize_project_name("  Foo Bar!! ").unwrap(), "foo-bar");
        // Already-valid names are returned unchanged.
        assert_eq!(normalize_project_name("my-app").unwrap(), "my-app");
        assert_eq!(normalize_project_name("app_2").unwrap(), "app_2");
        // Every normalization output must itself pass validation.
        for input in ["Shaft", "My App", "shelbi.rs", "a.b.c"] {
            let out = normalize_project_name(input).unwrap();
            assert!(validate_project_name(&out).is_ok(), "`{out}` should validate");
        }
        // All-punctuation / empty inputs can't be normalized → clear error.
        assert!(normalize_project_name("").is_err());
        assert!(normalize_project_name("...").is_err());
        assert!(normalize_project_name("!@#$%").is_err());
    }

    #[test]
    fn display_label_prefers_display_name_then_label_then_id() {
        let base = "\
repo: /tmp/cs
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
";
        // No `name:` label at all: the id (filled by the loader, stubbed here)
        // is the label, and nothing extra is serialized.
        let mut minimal = Project::from_yaml_str(base).unwrap();
        assert_eq!(minimal.label, None);
        assert_eq!(minimal.display_name, None);
        minimal.name = "contextstore".to_string();
        assert_eq!(minimal.display_label(), "contextstore");
        let out = yaml_serde::to_string(&minimal).unwrap();
        assert!(
            !out.lines().any(|l| l.starts_with("name:")) && !out.contains("display_name"),
            "the machine id is never serialized and an unset label carries no top-level `name:`:\n{out}"
        );

        // The free-form `name:` key is the label; the id (from the filename)
        // is independent and stays the storage key.
        let labeled_yaml = format!("name: My Project\n{base}");
        let mut labeled = Project::from_yaml_str(&labeled_yaml).unwrap();
        labeled.name = "contextstore".to_string();
        assert_eq!(labeled.label.as_deref(), Some("My Project"));
        assert_eq!(labeled.display_label(), "My Project");
        assert!(yaml_serde::to_string(&labeled)
            .unwrap()
            .contains("name: My Project"));

        // The deprecated `display_name:` alias wins over `name` when both are
        // present (it was explicitly the label under the old two-key shape).
        let both_yaml = format!("name: My Project\ndisplay_name: The Real Label\n{base}");
        let mut both = Project::from_yaml_str(&both_yaml).unwrap();
        both.name = "contextstore".to_string();
        assert_eq!(both.label.as_deref(), Some("My Project"));
        assert_eq!(both.display_name.as_deref(), Some("The Real Label"));
        assert_eq!(both.display_label(), "The Real Label");
    }

    #[test]
    fn task_is_blocked_when_any_dep_not_done() {
        let now = chrono::Utc::now();
        let task = Issue {
            id: "a".into(),
            title: "A".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: vec!["b".into(), "c".into()],
            prefers_machine: None,
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        };
        let mut cols = std::collections::HashMap::new();
        cols.insert("b".to_string(), Column::done());
        cols.insert("c".to_string(), Column::in_progress());
        assert!(task.is_blocked(&cols));

        cols.insert("c".to_string(), Column::done());
        assert!(!task.is_blocked(&cols));

        // Unknown dep id is treated as not-done.
        cols.remove("c");
        assert!(task.is_blocked(&cols));
    }

    #[test]
    fn task_prefers_machine_round_trips() {
        let now = chrono::Utc::now();
        let task = Issue {
            id: "linux-probe".into(),
            title: "Tune the readiness probe".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: vec![],
            prefers_machine: Some("devbox".into()),
            zen: None,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        };
        let y = yaml_serde::to_string(&task).unwrap();
        assert!(y.contains("prefers_machine: devbox"));
        let back: Issue = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back.prefers_machine.as_deref(), Some("devbox"));
        // YAML representation is stable across a second round trip.
        let y2 = yaml_serde::to_string(&back).unwrap();
        assert_eq!(y, y2);
    }

    #[test]
    fn task_prefers_machine_defaults_to_none_and_omits_in_serialization() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.prefers_machine.is_none());
        let back = yaml_serde::to_string(&t).unwrap();
        assert!(!back.contains("prefers_machine"));
    }

    #[test]
    fn task_id_uses_same_rules_as_agent_id() {
        assert!(validate_task_id("fix-login").is_ok());
        assert!(validate_task_id("with spaces").is_err());
    }

    #[test]
    fn task_id_rejects_lengths_that_would_overflow_a_git_ref() {
        let at_limit = "a".repeat(MAX_TASK_ID_LEN);
        assert!(validate_task_id(&at_limit).is_ok());

        let one_over = "a".repeat(MAX_TASK_ID_LEN + 1);
        match validate_task_id(&one_over) {
            Err(crate::Error::IssueIdTooLong { len, max, .. }) => {
                assert_eq!(len, MAX_TASK_ID_LEN + 1);
                assert_eq!(max, MAX_TASK_ID_LEN);
            }
            other => panic!("expected IssueIdTooLong, got {other:?}"),
        }

        // Agent ids are unaffected — only the task wrapper enforces length.
        assert!(validate_agent_id(&"a".repeat(MAX_TASK_ID_LEN + 1)).is_ok());
    }

    #[test]
    fn task_params_capture_top_level_extra_keys() {
        // The `feature:` and `region:` keys are extra frontmatter fields
        // that the workflow's `git:` block references with `{{feature}}`
        // / `{{region}}`. They round-trip through serde flatten without
        // any special wrapper, matching the worked example in
        // `Plans/workflows.md` §12.
        let yaml = r#"
id: build-login-form
title: Build the login form
column: todo
priority: 0
workflow: feature-task
feature: auth-rewrite
region: us-east
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(t.param_str("feature"), Some("auth-rewrite"));
        assert_eq!(t.param_str("region"), Some("us-east"));
        // Structured fields aren't double-counted in params.
        assert!(!t.params.contains_key("id"));
        assert!(!t.params.contains_key("workflow"));

        let back = yaml_serde::to_string(&t).unwrap();
        assert!(back.contains("feature: auth-rewrite"), "out: {back}");
        assert!(back.contains("region: us-east"), "out: {back}");
    }

    #[test]
    fn non_string_params_round_trip_and_are_excluded_from_substitution() {
        // Forward-compat (Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/core-model.md F6): a *newer* binary adds
        // typed scalar fields; an *older* binary must still parse the whole
        // task (not drop the card) and preserve those fields verbatim on a
        // read-modify-write. A `String`-typed `params` would fail
        // flatten-deserialize on `retries: 2` and take the entire task file
        // down with it.
        let yaml = r#"
id: build-login-form
title: Build the login form
column: todo
priority: 0
feature: auth-rewrite
retries: 2
zen_optional: true
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        // The unknown non-string fields land in params as raw YAML values.
        assert_eq!(t.params.get("retries"), Some(&yaml_serde::Value::from(2)));
        assert_eq!(
            t.params.get("zen_optional"),
            Some(&yaml_serde::Value::from(true))
        );
        // Substitution stays string-only: `param_str` / `string_params`
        // expose the string field but not the number or bool.
        assert_eq!(t.param_str("feature"), Some("auth-rewrite"));
        assert_eq!(t.param_str("retries"), None);
        let sp = t.string_params();
        assert_eq!(sp.get("feature").map(String::as_str), Some("auth-rewrite"));
        assert!(!sp.contains_key("retries"));
        assert!(!sp.contains_key("zen_optional"));
        // The old binary rewrites the file: the newer fields survive with
        // their original YAML types, not stringified.
        let back = yaml_serde::to_string(&t).unwrap();
        let reparsed: Issue = yaml_serde::from_str(&back).unwrap();
        assert_eq!(
            reparsed.params.get("retries"),
            Some(&yaml_serde::Value::from(2))
        );
        assert_eq!(
            reparsed.params.get("zen_optional"),
            Some(&yaml_serde::Value::from(true))
        );
    }

    fn task_with_params(extra_yaml: &str) -> Issue {
        let yaml = format!(
            "id: t\ntitle: T\ncolumn: todo\npriority: 0\n\
             created_at: 2026-06-19T00:00:00Z\nupdated_at: 2026-06-19T00:00:00Z\n{extra_yaml}"
        );
        yaml_serde::from_str(&yaml).unwrap()
    }

    #[test]
    fn validate_params_flags_optional_field_typo() {
        // `asigned_to:` is one deletion from `assigned_to:`, so it slips into
        // params instead of setting the typed field. The lint names both the
        // offending key and the field the author meant.
        let t = task_with_params("asigned_to: alice\n");
        assert_eq!(t.param_str("asigned_to"), Some("alice"));
        assert!(t.assigned_to.is_none());
        let diags = t.validate_params();
        assert_eq!(
            diags,
            vec![ParamDiagnostic::LikelyTypo {
                field: "asigned_to".into(),
                suggestion: "assigned_to",
            }]
        );
        assert!(!diags[0].is_error());
        let msg = diags[0].to_string();
        assert!(msg.contains("assigned_to"), "msg: {msg}");
        assert!(msg.contains("asigned_to"), "msg: {msg}");
    }

    #[test]
    fn validate_params_catches_each_known_optional_field_typo() {
        // One representative single-edit typo per known field, so the field
        // list and the distance-1 matcher stay in sync.
        for (typo, field) in [
            ("asigned_to", "assigned_to"),
            ("branchh", "branch"),
            ("workflw", "workflow"),
            ("prefers_machin", "prefers_machine"),
            ("zn", "zen"),
        ] {
            let t = task_with_params(&format!("{typo}: v\n"));
            assert_eq!(
                t.validate_params(),
                vec![ParamDiagnostic::LikelyTypo {
                    field: typo.into(),
                    suggestion: field,
                }],
                "typo `{typo}` should suggest `{field}`"
            );
        }
    }

    #[test]
    fn validate_params_errors_on_numeric_extra_naming_the_field() {
        // A stray numeric extra can't drive `{{var}}` substitution. It still
        // parses (forward-compat), but the lint surfaces it as an error that
        // names the key rather than letting it vanish silently.
        let t = task_with_params("retries: 2\n");
        assert_eq!(t.params.get("retries"), Some(&yaml_serde::Value::from(2)));
        let diags = t.validate_params();
        assert_eq!(
            diags,
            vec![ParamDiagnostic::NonStringValue {
                field: "retries".into(),
                kind: "number",
            }]
        );
        assert!(diags[0].is_error());
        assert_eq!(diags[0].field(), "retries");
        assert!(diags[0].to_string().contains("retries"));
    }

    #[test]
    fn validate_params_reports_non_string_kinds() {
        let t = task_with_params("flag: true\ntags: [a, b]\n");
        let mut diags = t.validate_params();
        diags.sort_by(|a, b| a.field().cmp(b.field()));
        assert_eq!(
            diags,
            vec![
                ParamDiagnostic::NonStringValue {
                    field: "flag".into(),
                    kind: "boolean",
                },
                ParamDiagnostic::NonStringValue {
                    field: "tags".into(),
                    kind: "sequence",
                },
            ]
        );
    }

    #[test]
    fn validate_params_typo_takes_priority_over_value_kind() {
        // A key that is both a typo *and* non-string reports the typo — the
        // more specific, more actionable fix.
        let t = task_with_params("asigned_to: 5\n");
        assert_eq!(
            t.validate_params(),
            vec![ParamDiagnostic::LikelyTypo {
                field: "asigned_to".into(),
                suggestion: "assigned_to",
            }]
        );
    }

    #[test]
    fn validate_params_accepts_legitimate_string_params() {
        // The worked `{{feature}}`/`{{region}}` example: real free-form
        // string params that aren't near any field produce no diagnostics
        // and round-trip untouched.
        let t = task_with_params("feature: auth-rewrite\nregion: us-east\n");
        assert!(t.validate_params().is_empty());
        let reparsed: Issue = yaml_serde::from_str(&yaml_serde::to_string(&t).unwrap()).unwrap();
        assert_eq!(reparsed.param_str("feature"), Some("auth-rewrite"));
        assert_eq!(reparsed.param_str("region"), Some("us-east"));
        assert!(reparsed.validate_params().is_empty());
    }

    #[test]
    fn levenshtein_basic_distances() {
        assert_eq!(levenshtein("abc", "abc"), 0);
        assert_eq!(levenshtein("abc", "abd"), 1);
        assert_eq!(levenshtein("abc", "ac"), 1);
        assert_eq!(levenshtein("abc", "abcd"), 1);
        assert_eq!(levenshtein("kitten", "sitting"), 3);
        assert_eq!(levenshtein("", "abc"), 3);
    }

    #[test]
    fn task_params_default_to_empty_and_serialize_silently() {
        // No extra keys → `params` is empty → nothing extra on the wire.
        // The schema stays identical to existing tasks; only tasks that
        // opt into `{{var}}` parameterization carry extra frontmatter.
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.params.is_empty());
        let back = yaml_serde::to_string(&t).unwrap();
        // There's no good single token to grep for "params:" since it
        // would only appear if we'd nested under that key — instead
        // assert that the round-trip is stable.
        let t2: Issue = yaml_serde::from_str(&back).unwrap();
        assert!(t2.params.is_empty());
    }

    #[test]
    fn project_yaml_parses_top_level_runners_fleet_and_agent_pins() {
        // The evolving runner config: a top-level `runners:` map keyed by kind
        // (each carrying the concrete launcher + optional house model/effort)
        // plus an `agents:` block pinning a kind per agent. Additive — a project
        // without them (below) parses to empty maps.
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
runners:
  claude:
    command: claude
  codex:
    command: codex
    model: gpt-5
agents:
  orchestrator:
    runner: codex
  review:
    runner: claude
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        // Kind → concrete runner is a direct lookup; codex carries a house model.
        let codex = p.runners.get(&RunnerKind::Codex).unwrap();
        assert_eq!(codex.spec.command, "codex");
        assert_eq!(codex.model.as_deref(), Some("gpt-5"));
        assert!(p.runners.get(&RunnerKind::Claude).unwrap().model.is_none());
        // Per-agent pins.
        assert_eq!(
            p.agents.get("orchestrator").unwrap().runner,
            Some(RunnerKind::Codex)
        );
        assert_eq!(p.agents.get("review").unwrap().runner, Some(RunnerKind::Claude));

        // A project omitting both keys parses them as empty (no behavior change).
        let bare = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p2: Project = yaml_serde::from_str(bare).unwrap();
        assert!(p2.runners.is_empty());
        assert!(p2.agents.is_empty());
    }

    #[test]
    fn project_yaml_omits_new_workspace_keys_and_uses_defaults() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.workspace_poll_interval_secs, 5);
        // A project YAML that predates the reconcile pass defaults to 15 min.
        assert_eq!(p.github_reconcile_interval_secs, 900);
        assert_eq!(
            p.github_reconcile_interval(),
            Some(std::time::Duration::from_secs(900))
        );
        // Omitted → unset, so shelbi passes no `--permission-mode` and defers
        // to the user's own permissions.defaultMode.
        assert_eq!(p.workspace_permissions_mode, None);
        assert!(p.workspace_settings_template.is_none());
    }

    #[test]
    fn github_reconcile_interval_is_none_when_disabled() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
github_reconcile_interval_secs: 0
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.github_reconcile_interval_secs, 0);
        assert_eq!(
            p.github_reconcile_interval(),
            None,
            "a 0 interval disables the reconcile pass"
        );
    }

    #[test]
    fn project_yaml_tolerates_removed_legacy_key() {
        // A removed feature left a legacy block in some on-disk project
        // YAMLs. Loading such a config must not error — `Project` carries
        // no `deny_unknown_fields`, so serde silently drops keys the struct
        // no longer declares, and the key does not survive the round-trip.
        //
        // The key is assembled at compile time so this source file carries
        // no textual reference to the dropped feature.
        let legacy_key = concat!("context", "store_sync");
        let yaml = format!(
            r#"
name: p
repo: r
machines:
  - {{ name: hub, kind: local, work_dir: /tmp }}
orchestrator: {{ runner: claude }}
agent_runners:
  claude: {{ command: claude, flags: [] }}
{legacy_key}:
  - space: Shelbi
    path: ~/Documents/Legacy/shelbi
"#
        );
        let p: Project = yaml_serde::from_str(&yaml).unwrap();
        // The YAML `name:` deserializes into the display label; the id is
        // filename-derived and not present in a bare serde parse.
        assert_eq!(p.label.as_deref(), Some("p"));
        let back = yaml_serde::to_string(&p).unwrap();
        assert!(!back.contains(legacy_key));
    }

    #[test]
    fn project_yaml_round_trips_explicit_workspace_keys() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
workspace_poll_interval_secs: 12
workspace_permissions_mode: acceptEdits
workspace_settings_template: /etc/shelbi/p.json
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.workspace_poll_interval_secs, 12);
        assert_eq!(p.workspace_permissions_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(
            p.workspace_settings_template.as_deref(),
            Some(std::path::Path::new("/etc/shelbi/p.json"))
        );
    }

    #[test]
    fn workspaces_validate_against_machines_and_runners() {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let project = Project { session: Default::default(),
            name: "p".into(),
            label: None,
            display_name: None,
            repo: "r".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/tmp".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![WorkspaceSpec {
                name: "alice".into(),
                machine: "hub".into(),
                tags: Vec::new(),
                slot: None,
            }],
            workspace_poll_interval_secs: default_workspace_poll_interval_secs(),
            github_reconcile_interval_secs: default_github_reconcile_interval_secs(),
            workspace_permissions_mode: None,
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            git: GitConfig::default(),
            review: ReviewConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        };
        assert!(project.validate_workspaces().is_ok());

        let mut bad = project.clone();
        bad.workspaces.push(WorkspaceSpec {
            name: "bob".into(),
            machine: "ghost".into(),
            tags: Vec::new(),
            slot: None,
        });
        assert!(matches!(
            bad.validate_workspaces(),
            Err(crate::Error::UnknownMachine(_))
        ));

        // A workspace no longer selects a runner, so there is no per-workspace
        // UnknownRunner case anymore — only the orchestrator's runner is
        // validated against the fleet.
        let mut bad3 = project.clone();
        bad3.orchestrator.runner = "ghost".into();
        assert!(matches!(
            bad3.validate_workspaces(),
            Err(crate::Error::UnknownRunner(_))
        ));
    }

    #[test]
    fn project_yaml_validates_codex_orchestrator_runner() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: codex }
agent_runners:
  claude: { command: claude, flags: [] }
  codex:
    command: codex
    flags: []
workspaces:
  - { name: alice, machine: hub, runner: codex }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        p.validate_workspaces()
            .expect("codex orchestrator and workspace runner are declared");
    }

    // ---- Review workspaces -------------------------------------------------

    /// Build a project with two machines (`hub`, `devbox`) and the given
    /// workspaces, so review-workspace behavior can be exercised without
    /// spelling out every unrelated field at each call site.
    fn project_with_workspaces(workspaces: Vec<WorkspaceSpec>) -> Project {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        let machine = |name: &str| Machine {
            name: name.into(),
            kind: MachineKind::Local,
            work_dir: "/tmp".into(),
            host: None,
            tags: Vec::new(),
            forward: None,
        };
        Project { session: Default::default(),
            name: "p".into(),
            label: None,
            display_name: None,
            repo: "r".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![machine("hub"), machine("devbox")],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces,
            workspace_poll_interval_secs: default_workspace_poll_interval_secs(),
            github_reconcile_interval_secs: default_github_reconcile_interval_secs(),
            workspace_permissions_mode: None,
            workspace_settings_template: None,
            zen: ZenConfig::default(),
            heartbeat: HeartbeatConfig::default(),
            git: GitConfig::default(),
            review: ReviewConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        }
    }

    /// Build a workspace with the `review` tag when `review` is true, no
    /// tags otherwise. The tag-era stand-in for the old `role:` param.
    fn ws(name: &str, machine: &str, review: bool) -> WorkspaceSpec {
        WorkspaceSpec {
            name: name.into(),
            machine: machine.into(),
            tags: if review {
                vec!["review".to_string()]
            } else {
                Vec::new()
            },
            slot: None,
        }
    }

    #[test]
    fn workspace_tags_parse_scalar_seq_and_alias() {
        // No `tags:`/`tag:` key → empty.
        let plain: WorkspaceSpec =
            yaml_serde::from_str("{ name: alpha, machine: hub, runner: claude }").unwrap();
        assert!(plain.tags.is_empty());

        // Bare-string `tags: review` → one-element list (string-or-seq).
        let scalar: WorkspaceSpec =
            yaml_serde::from_str("{ name: r, machine: hub, runner: claude, tags: review }")
                .unwrap();
        assert_eq!(scalar.tags, vec!["review".to_string()]);

        // Scalar `tag:` alias for `tags:`.
        let alias: WorkspaceSpec =
            yaml_serde::from_str("{ name: r, machine: hub, runner: claude, tag: review }").unwrap();
        assert_eq!(alias.tags, vec!["review".to_string()]);

        // Sequence form.
        let seq: WorkspaceSpec =
            yaml_serde::from_str("{ name: r, machine: hub, runner: claude, tags: [review, gpu] }")
                .unwrap();
        assert_eq!(seq.tags, vec!["review".to_string(), "gpu".to_string()]);
    }

    #[test]
    fn machine_forward_override_parses_and_defaults_to_none() {
        // No `forward:` key → auto (None), and it round-trips out elided.
        let auto: Machine = yaml_serde::from_str(
            "{ name: devbox, kind: ssh, work_dir: /home/u, host: devbox }",
        )
        .unwrap();
        assert_eq!(auto.forward, None);
        let back = yaml_serde::to_string(&auto).unwrap();
        assert!(!back.contains("forward"), "None must not serialize: {back}");

        // `forward: tcp` pins the TCP loopback fallback explicitly.
        let tcp: Machine = yaml_serde::from_str(
            "{ name: devbox, kind: ssh, work_dir: /home/u, host: devbox, forward: tcp }",
        )
        .unwrap();
        assert_eq!(tcp.forward, Some(ForwardMode::Tcp));

        // `forward: unix` pins the Unix forward (disables auto-fallback).
        let unix: Machine = yaml_serde::from_str(
            "{ name: box, kind: ssh, work_dir: /home/u, host: box, forward: unix }",
        )
        .unwrap();
        assert_eq!(unix.forward, Some(ForwardMode::Unix));
    }

    #[test]
    fn legacy_role_folds_into_tags() {
        // `role: Review` (any case) is read-only legacy → the `review` tag.
        let rev: WorkspaceSpec =
            yaml_serde::from_str("{ name: review-1, machine: hub, runner: claude, role: Review }")
                .unwrap();
        assert_eq!(rev.tags, vec!["review".to_string()]);

        // `role: review` lowercase → same.
        let rev2: WorkspaceSpec =
            yaml_serde::from_str("{ name: review-1, machine: hub, runner: claude, role: review }")
                .unwrap();
        assert_eq!(rev2.tags, vec!["review".to_string()]);

        // `role: Dev` → no tags.
        let dev: WorkspaceSpec =
            yaml_serde::from_str("{ name: alpha, machine: hub, runner: claude, role: Dev }")
                .unwrap();
        assert!(dev.tags.is_empty());

        // `role` is never written back out — a loaded legacy config is
        // rewritten in the tag shape.
        let y = yaml_serde::to_string(&rev).unwrap();
        assert!(!y.contains("role"), "unexpected role key on the wire: {y}");
        assert!(y.contains("review"), "review tag should serialize: {y}");
    }

    #[test]
    fn legacy_workspace_runner_is_accepted_and_dropped() {
        // Migration tolerance: an existing project YAML that still carries the
        // retired per-workspace `runner:` selector loads without error and the
        // key is dropped — never re-serialized — so the next save rewrites the
        // workspace in the runner-less shape with no manual edit.
        let w: WorkspaceSpec =
            yaml_serde::from_str("{ name: dev, machine: hub, runner: codex }").unwrap();
        assert_eq!(w.name, "dev");
        assert_eq!(w.machine, "hub");
        let y = yaml_serde::to_string(&w).unwrap();
        assert!(!y.contains("runner"), "runner key must not round-trip: {y}");
    }

    #[test]
    fn runner_for_kind_bridges_legacy_agent_runners() {
        // With no top-level `runners:` fleet, a kind resolves through the
        // legacy `agent_runners` map keyed by the kind's canonical name — the
        // non-breaking bridge for projects that predate the fleet.
        let p = Project::from_yaml_str(
            "name: p\nrepo: r\nworkspace_permissions_mode: auto\n\
             machines:\n  - { name: hub, kind: local, work_dir: /tmp }\n\
             orchestrator:\n  runner: claude\n\
             agent_runners:\n  claude:\n    command: claude\n  codex:\n    command: codex\n\
             workspaces: []\n",
        )
        .unwrap();
        assert_eq!(
            p.runner_for_kind(RunnerKind::Claude).map(|r| r.command.as_str()),
            Some("claude")
        );
        assert_eq!(
            p.runner_for_kind(RunnerKind::Codex).map(|r| r.command.as_str()),
            Some("codex")
        );
        // The project baseline follows the orchestrator's declared runner.
        assert_eq!(
            p.default_runner_spec().map(|r| r.command.as_str()),
            Some("claude")
        );
    }

    #[test]
    fn tagless_workspace_is_elided_on_the_wire() {
        // A workspace with no tags must not grow a `tags:` key, so existing
        // YAMLs round-trip byte-identically.
        let dev = ws("alpha", "hub", false);
        let y = yaml_serde::to_string(&dev).unwrap();
        assert!(!y.contains("tags"), "unexpected tags key on the wire: {y}");
        assert!(!y.contains("slot"), "unexpected slot key on the wire: {y}");

        // A tagged workspace serializes its tags as a sequence.
        let rev = ws("review-1", "hub", true);
        let y = yaml_serde::to_string(&rev).unwrap();
        assert!(y.contains("review"), "missing review tag: {y}");
    }

    #[test]
    fn effective_tags_union_machine_and_workspace() {
        // Machine-level tags flow down to every workspace on the machine.
        let mut project =
            project_with_workspaces(vec![ws("alpha", "hub", false), ws("review-1", "hub", true)]);
        project.machines[0].tags = vec!["gpu".to_string()]; // hub

        let alpha = project.workspace("alpha").unwrap();
        let et = project.effective_tags(alpha);
        assert!(et.contains("gpu"), "machine tag inherited: {et:?}");
        assert!(!et.contains("review"));

        let review = project.workspace("review-1").unwrap();
        let et = project.effective_tags(review);
        assert!(et.contains("gpu"), "machine tag inherited: {et:?}");
        assert!(et.contains("review"), "own tag present: {et:?}");
    }

    #[test]
    fn workspaces_matching_is_a_superset_query() {
        let mut project = project_with_workspaces(vec![
            ws("alpha", "hub", false),
            ws("review-1", "hub", true),
            ws("beta", "devbox", false),
            ws("review-2", "devbox", true),
        ]);
        // Tag devbox itself `gpu` so its slots inherit it.
        project.machines[1].tags = vec!["gpu".to_string()]; // devbox

        // Empty required set → every workspace (the "any free" default).
        let all = project.workspaces_matching(&BTreeSet::new());
        assert_eq!(all.len(), 4);

        // `{review}` → the two review slots, declaration order.
        let review: BTreeSet<String> = std::iter::once("review".to_string()).collect();
        let names: Vec<&str> = project
            .workspaces_matching(&review)
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        assert_eq!(names, vec!["review-1", "review-2"]);

        // AND semantics: `{review, gpu}` → only the devbox review slot.
        let both: BTreeSet<String> = ["review".to_string(), "gpu".to_string()]
            .into_iter()
            .collect();
        let names: Vec<&str> = project
            .workspaces_matching(&both)
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        assert_eq!(names, vec!["review-2"]);
    }

    #[test]
    fn workspace_slot_defaults_to_declaration_order_per_machine() {
        let mut project = project_with_workspaces(vec![
            ws("a", "hub", false),
            ws("b", "hub", false),
            ws("c", "devbox", false),
        ]);
        // Unset slots → zero-based index among the machine's workspaces.
        assert_eq!(project.workspace_slot(project.workspace("a").unwrap()), 0);
        assert_eq!(project.workspace_slot(project.workspace("b").unwrap()), 1);
        assert_eq!(project.workspace_slot(project.workspace("c").unwrap()), 0);

        // An explicit slot wins over the positional default.
        project.workspaces[1].slot = Some(7);
        assert_eq!(project.workspace_slot(project.workspace("b").unwrap()), 7);
    }

    #[test]
    fn legacy_review_block_loads_without_error() {
        // A pre-Phase-2 project YAML still carrying a `review:` block loads
        // fine: the field is gone, so serde silently drops the unknown key
        // (no `deny_unknown_fields`).
        let yaml = r#"
name: p
default_branch: main
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners: { claude: { command: claude } }
review:
  base_port: 3000
  port_stride: 10
workspaces:
  - { name: alpha, machine: hub, runner: claude }
"#;
        let project = Project::from_yaml_str(yaml).expect("legacy review block ignored");
        assert_eq!(project.workspaces.len(), 1);
    }

    #[test]
    fn legacy_role_key_is_never_emitted_on_the_wire() {
        // The legacy `role:` key is folded into `tags` on read and never
        // serialized back out.
        let project = project_with_workspaces(vec![ws("alpha", "hub", false)]);
        let y = yaml_serde::to_string(&project).unwrap();
        assert!(!y.contains("role:"), "unexpected role key: {y}");
    }

    // ---- Zen Mode ----------------------------------------------------------

    fn project_with_zen(zen: ZenConfig) -> Project {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec![],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "p".into(),
            label: None,
            display_name: None,
            repo: "r".into(),
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: None,
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/tmp".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            editor: None,
            github_url: None,
            workspaces: vec![],
            workspace_poll_interval_secs: default_workspace_poll_interval_secs(),
            github_reconcile_interval_secs: default_github_reconcile_interval_secs(),
            workspace_permissions_mode: None,
            workspace_settings_template: None,
            zen,
            heartbeat: HeartbeatConfig::default(),
            git: GitConfig::default(),
            review: ReviewConfig::default(),
            runners: Default::default(),
            agents: Default::default(),
            issue_tracker: Default::default(),
            disk: DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: None,
        }
    }

    fn task_with_zen(zen: Option<IssueZenConfig>) -> Issue {
        let now = chrono::Utc::now();
        Issue {
            id: "t".into(),
            title: "T".into(),
            column: Column::todo(),
            priority: 0,
            assigned_to: None,
            workflow: None,
            branch: None,
            pr: None,
            depends_on: vec![],
            prefers_machine: None,
            zen,
            launch: None,
            created_at: now,
            updated_at: now,
            params: BTreeMap::new(),
        }
    }

    #[test]
    fn zen_config_defaults_match_spec() {
        let z = ZenConfig::default();
        assert!(z.checks.local.is_empty());
        assert_eq!(z.ci_timeout, Duration::from_secs(15 * 60));
        assert_eq!(z.danger_paths, ZenDangerPaths::Extend(vec![]));
    }

    #[test]
    fn project_yaml_omits_zen_and_uses_defaults() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.zen, ZenConfig::default());
    }

    #[test]
    fn disk_config_defaults_fold_to_20_gib() {
        let d = DiskConfig::default();
        assert!(d.is_default());
        assert_eq!(d.target_cap_bytes(), 20 * GIB);
        assert_eq!(d.low_free_bytes(), 20 * GIB);
    }

    #[test]
    fn disk_config_zero_folds_to_default() {
        // A zero knob is treated as "unset" rather than disabling the guard.
        let d = DiskConfig {
            target_cap_gib: Some(0),
            low_free_gib: Some(0),
        };
        assert_eq!(d.target_cap_bytes(), 20 * GIB);
        assert_eq!(d.low_free_bytes(), 20 * GIB);
    }

    #[test]
    fn project_yaml_omits_disk_and_uses_defaults() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert!(p.disk.is_default());
        assert_eq!(p.disk.target_cap_bytes(), 20 * GIB);
        assert_eq!(p.disk.low_free_bytes(), 20 * GIB);
    }

    #[test]
    fn project_yaml_parses_disk_block() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
disk:
  target_cap_gib: 40
  low_free_gib: 10
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.disk.target_cap_gib, Some(40));
        assert_eq!(p.disk.low_free_gib, Some(10));
        assert_eq!(p.disk.target_cap_bytes(), 40 * GIB);
        assert_eq!(p.disk.low_free_bytes(), 10 * GIB);
    }

    #[test]
    fn default_disk_config_is_elided_from_wire_form() {
        let p: Project = yaml_serde::from_str(
            "name: p\nrepo: r\nmachines:\n  - { name: hub, kind: local, work_dir: /tmp }\n\
             orchestrator: { runner: claude }\nagent_runners:\n  claude: { command: claude, flags: [] }\n",
        )
        .unwrap();
        let round = yaml_serde::to_string(&p).unwrap();
        assert!(
            !round.contains("disk:"),
            "a default disk block must not grow the wire form: {round}"
        );
    }

    #[test]
    fn project_yaml_parses_zen_block() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
zen:
  checks:
    local:
      - cargo test
      - cargo clippy
  ci_timeout: 600
  danger_paths:
    extend:
      - migrations/**
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.zen.checks.local, vec!["cargo test", "cargo clippy"]);
        assert_eq!(p.zen.ci_timeout, Duration::from_secs(600));
        assert_eq!(
            p.zen.danger_paths,
            ZenDangerPaths::Extend(vec!["migrations/**".into()])
        );
    }

    #[test]
    fn project_yaml_parses_override_danger_paths() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
zen:
  danger_paths:
    override:
      - "**/*"
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(
            p.zen.danger_paths,
            ZenDangerPaths::Override(vec!["**/*".into()])
        );
    }

    #[test]
    fn zen_config_yaml_round_trip() {
        let cfg = ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ci_timeout: Duration::from_secs(900),
            danger_paths: ZenDangerPaths::Extend(vec!["docs/**".into()]),
        };
        let y = yaml_serde::to_string(&cfg).unwrap();
        let back: ZenConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(cfg, back);
        // ci_timeout serializes as a plain integer (no struct form).
        assert!(y.contains("ci_timeout: 900"));
    }

    #[test]
    fn task_frontmatter_parses_zen_overrides() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
zen:
  enabled: false
  checks_only:
    - cargo test --doc
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        let z = t.zen.expect("zen block present");
        assert_eq!(z.enabled, Some(false));
        assert_eq!(z.checks_only, vec!["cargo test --doc"]);
        assert!(z.checks_additional.is_empty());
    }

    #[test]
    fn task_zen_round_trips_and_defaults_to_none() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.zen.is_none());
        let back = yaml_serde::to_string(&t).unwrap();
        assert!(!back.contains("zen"));
    }

    #[test]
    fn task_launch_override_parses_from_frontmatter_and_round_trips() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
launch:
  runner: codex
  model: gpt-5
  effort: high
  permission_mode: read-only
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        let over = t.launch.clone().expect("launch block parsed");
        assert_eq!(over.runner, Some(crate::RunnerKind::Codex));
        assert_eq!(over.model.as_deref(), Some("gpt-5"));
        assert_eq!(
            over.effort,
            Some(crate::agent_manifest::ReasoningEffort::High)
        );
        assert_eq!(over.permission_mode.as_deref(), Some("read-only"));
        // The override is a typed field, not a flattened param.
        assert!(!t.params.contains_key("launch"));
        // Round-trips through YAML unchanged.
        let back: Issue = yaml_serde::from_str(&yaml_serde::to_string(&t).unwrap()).unwrap();
        assert_eq!(back.launch, t.launch);
    }

    #[test]
    fn task_launch_absent_defaults_to_none_and_omitted_on_wire() {
        let yaml = r#"
id: a
title: A
column: todo
priority: 0
created_at: 2026-06-19T00:00:00Z
updated_at: 2026-06-19T00:00:00Z
"#;
        let t: Issue = yaml_serde::from_str(yaml).unwrap();
        assert!(t.launch.is_none());
        assert!(!yaml_serde::to_string(&t).unwrap().contains("launch"));
    }

    #[test]
    fn task_zen_config_round_trip() {
        let cfg = IssueZenConfig {
            enabled: Some(true),
            checks_additional: vec!["npm test".into()],
            checks_only: vec![],
        };
        let y = yaml_serde::to_string(&cfg).unwrap();
        let back: IssueZenConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(cfg, back);
        // Empty lists omitted on the wire.
        assert!(!y.contains("checks_only"));
    }

    #[test]
    fn checks_for_task_falls_back_to_project_when_no_overrides() {
        let p = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let t = task_with_zen(None);
        assert_eq!(checks_for_task(&p, &t), vec!["cargo test"]);
    }

    #[test]
    fn checks_for_task_extends_with_additional() {
        let p = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let t = task_with_zen(Some(IssueZenConfig {
            checks_additional: vec!["cargo clippy".into()],
            ..Default::default()
        }));
        assert_eq!(checks_for_task(&p, &t), vec!["cargo test", "cargo clippy"]);
    }

    #[test]
    fn checks_for_task_only_replaces_project_checks() {
        let p = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let t = task_with_zen(Some(IssueZenConfig {
            checks_only: vec!["cargo test --doc".into()],
            // `checks_only` wins even when both are set.
            checks_additional: vec!["never-run".into()],
            ..Default::default()
        }));
        assert_eq!(checks_for_task(&p, &t), vec!["cargo test --doc"]);
    }

    #[test]
    fn danger_paths_extend_appends_to_builtins() {
        let p = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Extend(vec!["secrets/**".into()]),
            ..Default::default()
        });
        let paths = danger_paths_for_project(&p);
        for builtin in BUILTIN_DANGER_PATHS {
            assert!(
                paths.iter().any(|p| p == builtin),
                "missing builtin {builtin}"
            );
        }
        assert!(paths.iter().any(|p| p == "secrets/**"));
    }

    #[test]
    fn danger_paths_override_drops_builtins() {
        let p = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Override(vec!["only/this".into()]),
            ..Default::default()
        });
        let paths = danger_paths_for_project(&p);
        assert_eq!(paths, vec!["only/this".to_string()]);
    }

    #[test]
    fn danger_paths_default_returns_just_builtins() {
        let p = project_with_zen(ZenConfig::default());
        let paths = danger_paths_for_project(&p);
        assert_eq!(paths.len(), BUILTIN_DANGER_PATHS.len());
        for (got, want) in paths.iter().zip(BUILTIN_DANGER_PATHS.iter()) {
            assert_eq!(got, want);
        }
    }

    // ---- ProjectShape detection -------------------------------------------

    fn fresh_tempdir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let p = std::env::temp_dir().join(format!("shelbi-shape-{tag}-{nanos}"));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn detect_cargo_workspace_requires_workspace_marker() {
        let root = fresh_tempdir("cargo-ws");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = [\"a\"]\n").unwrap();
        assert_eq!(
            detect_project_shapes(&root),
            vec![ProjectShape::CargoWorkspace]
        );
    }

    #[test]
    fn detect_cargo_single_crate_is_not_a_workspace() {
        let root = fresh_tempdir("cargo-crate");
        std::fs::write(root.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert!(detect_project_shapes(&root).is_empty());
    }

    #[test]
    fn detect_node_package() {
        let root = fresh_tempdir("node");
        std::fs::write(root.join("package.json"), "{}").unwrap();
        assert_eq!(detect_project_shapes(&root), vec![ProjectShape::Node]);
    }

    #[test]
    fn detect_github_dir() {
        let root = fresh_tempdir("gh");
        std::fs::create_dir_all(root.join(".github")).unwrap();
        assert_eq!(detect_project_shapes(&root), vec![ProjectShape::GitHub]);
    }

    #[test]
    fn detect_docker_dockerfile_or_compose() {
        let with_df = fresh_tempdir("df");
        std::fs::write(with_df.join("Dockerfile"), "FROM scratch\n").unwrap();
        assert_eq!(detect_project_shapes(&with_df), vec![ProjectShape::Docker]);

        let with_compose = fresh_tempdir("compose");
        std::fs::write(with_compose.join("compose.yaml"), "services: {}\n").unwrap();
        assert_eq!(
            detect_project_shapes(&with_compose),
            vec![ProjectShape::Docker]
        );
    }

    #[test]
    fn detect_shelbi_via_dir_or_yaml() {
        let with_dir = fresh_tempdir("shelbi-dir");
        std::fs::create_dir_all(with_dir.join(".shelbi")).unwrap();
        assert_eq!(detect_project_shapes(&with_dir), vec![ProjectShape::Shelbi]);

        let with_yaml = fresh_tempdir("shelbi-yaml");
        std::fs::write(with_yaml.join("shelbi.yaml"), "").unwrap();
        assert_eq!(
            detect_project_shapes(&with_yaml),
            vec![ProjectShape::Shelbi]
        );
    }

    #[test]
    fn detect_multiple_shapes_in_stable_order() {
        let root = fresh_tempdir("multi");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::create_dir_all(root.join(".github")).unwrap();
        std::fs::write(root.join("Dockerfile"), "FROM scratch\n").unwrap();
        std::fs::write(root.join("shelbi.yaml"), "").unwrap();
        assert_eq!(
            detect_project_shapes(&root),
            vec![
                ProjectShape::CargoWorkspace,
                ProjectShape::Node,
                ProjectShape::GitHub,
                ProjectShape::Docker,
                ProjectShape::Shelbi,
            ]
        );
    }

    #[test]
    fn detect_missing_root_is_empty_not_error() {
        let nowhere = std::env::temp_dir().join("shelbi-shape-nowhere-does-not-exist-12345");
        // Don't create it.
        assert!(detect_project_shapes(&nowhere).is_empty());
    }

    // ---- danger_paths_for_project + detected_shapes -----------------------

    #[test]
    fn danger_paths_extend_merges_detected_after_builtins() {
        let mut p = project_with_zen(ZenConfig::default());
        p.detected_shapes = vec![ProjectShape::CargoWorkspace];
        let paths = danger_paths_for_project(&p);

        // Builtins come first, in order.
        for (got, want) in paths.iter().zip(BUILTIN_DANGER_PATHS.iter()) {
            assert_eq!(got, want);
        }
        // Detected paths appear after — and Cargo.lock from the shape
        // dedupes against the builtin (which is also Cargo.lock).
        assert!(paths.iter().any(|p| p == "Cargo.toml"));
        assert!(paths.iter().any(|p| p == "rust-toolchain.toml"));
        assert!(paths.iter().any(|p| p == ".cargo/config.toml"));
        let cargo_lock_count = paths.iter().filter(|p| *p == "Cargo.lock").count();
        assert_eq!(cargo_lock_count, 1, "Cargo.lock must be deduplicated");
    }

    #[test]
    fn danger_paths_extend_keeps_builtin_detected_and_user_extras() {
        let mut p = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Extend(vec!["secrets/**".into()]),
            ..Default::default()
        });
        p.detected_shapes = vec![ProjectShape::Node];
        let paths = danger_paths_for_project(&p);
        assert!(paths.iter().any(|p| p == ".github/workflows/**")); // builtin
        assert!(paths.iter().any(|p| p == "vercel.json")); // detected
        assert!(paths.iter().any(|p| p == "secrets/**")); // user
    }

    #[test]
    fn danger_paths_override_drops_detected_shapes() {
        let mut p = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Override(vec!["only/this".into()]),
            ..Default::default()
        });
        p.detected_shapes = vec![ProjectShape::CargoWorkspace, ProjectShape::Node];
        let paths = danger_paths_for_project(&p);
        assert_eq!(paths, vec!["only/this".to_string()]);
    }

    #[test]
    fn project_detect_shapes_populates_field_from_repo() {
        let root = fresh_tempdir("project-detect");
        std::fs::write(root.join("Cargo.toml"), "[workspace]\nmembers = []\n").unwrap();
        let mut p = project_with_zen(ZenConfig::default());
        p.detect_shapes(&root);
        assert_eq!(p.detected_shapes, vec![ProjectShape::CargoWorkspace]);
    }

    // ---- HeartbeatConfig --------------------------------------------------

    #[test]
    fn heartbeat_config_default_is_one_minute_with_five_minute_cap() {
        assert_eq!(
            HeartbeatConfig::default(),
            HeartbeatConfig::On {
                interval: Duration::from_secs(60),
                max: Duration::from_secs(300),
            }
        );
        assert_eq!(
            HeartbeatConfig::default().interval(),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            HeartbeatConfig::default().max(),
            Some(Duration::from_secs(300))
        );
    }

    #[test]
    fn heartbeat_config_max_clamps_below_interval_up_to_interval() {
        // A misconfigured cap shorter than the standard interval must never
        // hand the poller a back-off target below standard.
        let cfg = HeartbeatConfig::On {
            interval: Duration::from_secs(180),
            max: Duration::from_secs(60),
        };
        assert_eq!(cfg.max(), Some(Duration::from_secs(180)));
    }

    #[test]
    fn heartbeat_config_parses_seconds_minutes_hours() {
        use std::str::FromStr;
        // The scalar form yields the default back-off cap.
        assert_eq!(
            HeartbeatConfig::from_str("45s").unwrap(),
            HeartbeatConfig::every(Duration::from_secs(45))
        );
        assert_eq!(
            HeartbeatConfig::from_str("3m").unwrap(),
            HeartbeatConfig::every(Duration::from_secs(180))
        );
        assert_eq!(
            HeartbeatConfig::from_str("1h").unwrap(),
            HeartbeatConfig::every(Duration::from_secs(3_600))
        );
        // Case-insensitive on both the unit and the `off` keyword so
        // hand-edited YAML doesn't surprise on capitalization.
        assert_eq!(
            HeartbeatConfig::from_str("2H").unwrap(),
            HeartbeatConfig::every(Duration::from_secs(7_200))
        );
        assert_eq!(
            HeartbeatConfig::from_str("OFF").unwrap(),
            HeartbeatConfig::Off
        );
        assert_eq!(
            HeartbeatConfig::from_str("off").unwrap(),
            HeartbeatConfig::Off
        );
    }

    #[test]
    fn heartbeat_config_rejects_bare_integers_and_unknown_units() {
        use std::str::FromStr;
        // No unit suffix — explicitly rejected so `heartbeat: 3`
        // doesn't silently become 3 of some default unit.
        assert!(HeartbeatConfig::from_str("3").is_err());
        assert!(HeartbeatConfig::from_str("180").is_err());
        // Unknown units.
        assert!(HeartbeatConfig::from_str("5x").is_err());
        assert!(HeartbeatConfig::from_str("1d").is_err()); // days unsupported
                                                           // Zero interval is a misuse; ask for `off` instead.
        assert!(HeartbeatConfig::from_str("0s").is_err());
        assert!(HeartbeatConfig::from_str("0m").is_err());
        // Empty.
        assert!(HeartbeatConfig::from_str("").is_err());
        assert!(HeartbeatConfig::from_str("   ").is_err());
    }

    #[test]
    fn heartbeat_config_serializes_as_compact_string() {
        // Default cap → collapses to the bare-scalar form (back-compat).
        let cfg = HeartbeatConfig::every(Duration::from_secs(180));
        let y = yaml_serde::to_string(&cfg).unwrap();
        assert!(y.contains("3m"), "got {y:?}");
        assert!(
            !y.contains("interval"),
            "default cap must stay a scalar: {y:?}"
        );
        let back: HeartbeatConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back, cfg);

        let cfg = HeartbeatConfig::Off;
        let y = yaml_serde::to_string(&cfg).unwrap();
        assert!(y.contains("off"), "got {y:?}");
        let back: HeartbeatConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back, cfg);

        // Non-round-number seconds stay in seconds.
        let cfg = HeartbeatConfig::every(Duration::from_secs(45));
        let y = yaml_serde::to_string(&cfg).unwrap();
        assert!(y.contains("45s"), "got {y:?}");
    }

    #[test]
    fn heartbeat_config_map_form_round_trips_both_bounds() {
        // A non-default cap forces the explicit map form on the wire and
        // round-trips both bounds.
        let cfg = HeartbeatConfig::On {
            interval: Duration::from_secs(120),
            max: Duration::from_secs(1_800),
        };
        let y = yaml_serde::to_string(&cfg).unwrap();
        assert!(
            y.contains("interval"),
            "non-default cap must emit a map: {y:?}"
        );
        assert!(y.contains("2m"), "got {y:?}");
        assert!(y.contains("30m"), "got {y:?}");
        let back: HeartbeatConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back, cfg);
    }

    #[test]
    fn heartbeat_config_map_form_fills_missing_fields_from_defaults() {
        // interval-only map → default cap.
        let cfg: HeartbeatConfig = yaml_serde::from_str("interval: 2m\n").unwrap();
        assert_eq!(
            cfg,
            HeartbeatConfig::On {
                interval: Duration::from_secs(120),
                max: HEARTBEAT_MAX_DEFAULT,
            }
        );
        // max-only map → default interval.
        let cfg: HeartbeatConfig = yaml_serde::from_str("max: 30m\n").unwrap();
        assert_eq!(
            cfg,
            HeartbeatConfig::On {
                interval: HEARTBEAT_DEFAULT,
                max: Duration::from_secs(1_800),
            }
        );
        // Both set.
        let cfg: HeartbeatConfig = yaml_serde::from_str("interval: 1m\nmax: 10m\n").unwrap();
        assert_eq!(
            cfg,
            HeartbeatConfig::On {
                interval: Duration::from_secs(60),
                max: Duration::from_secs(600),
            }
        );
        // `interval: off` inside the map disables regardless of `max`.
        let cfg: HeartbeatConfig = yaml_serde::from_str("interval: \"off\"\nmax: 30m\n").unwrap();
        assert_eq!(cfg, HeartbeatConfig::Off);
    }

    #[test]
    fn default_dialog_signatures_covers_claude_and_ignores_unknown() {
        // The `claude` runner ships built-in signatures for the interactive
        // dialogs that froze a whole board in the 2026-07-02 incident. The
        // usage-limit stall is intentionally absent — a bare substring would
        // false-positive on any pane that merely mentions the phrase, so it's
        // detected structurally (see `ready::detect_usage_limit`) instead.
        let sigs = default_dialog_signatures("claude");
        assert!(sigs.iter().any(|s| s.kind == "trust"));
        assert!(sigs.iter().any(|s| s.kind == "permission"));
        // The interactive question/selection widget (`AskUserQuestion`) ships a
        // signature too, so a worker asking a question in a headless workspace
        // surfaces as blocked instead of reading `working` forever.
        assert!(sigs.iter().any(|s| s.kind == "question"));
        assert!(
            !sigs.iter().any(|s| s.kind == "usage-limit"),
            "usage-limit must not be a naive substring signature"
        );

        // The "reads outside the working directories" prompt gets its own
        // named signature so a resumed session's out-of-worktree read surfaces
        // as `dialog:reads-outside`, not a generic `dialog:permission`.
        assert!(sigs.iter().any(|s| s.kind == "reads-outside"));

        // The permission confirm is listed before the question anchors; a
        // multi-select widget showing `Enter to confirm` falls through the
        // bare footer to `question` in `detect_blocking_dialog`.
        let permission_at = sigs.iter().position(|s| s.kind == "permission").unwrap();
        let question_at = sigs.iter().position(|s| s.kind == "question").unwrap();
        assert!(permission_at < question_at);

        // ...but `reads-outside` is listed BEFORE the generic permission confirm
        // so the more specific kind wins even when the modal also shows an
        // `Enter to confirm` footer.
        let reads_outside_at = sigs.iter().position(|s| s.kind == "reads-outside").unwrap();
        assert!(reads_outside_at < permission_at);
        // So is the named one-time notice (the autocompact choice).
        let notice_at = sigs.iter().position(|s| s.kind == "notice").unwrap();
        assert!(notice_at < permission_at);

        // A basename is used, so an absolute path to the same binary still
        // resolves the built-ins.
        assert_eq!(
            default_dialog_signatures("/usr/local/bin/claude").len(),
            sigs.len()
        );

        // Unknown runner → no built-ins (opt-in via config only).
        assert!(default_dialog_signatures("codex").is_empty());
    }

    #[test]
    fn effective_dialog_signatures_prefers_config_over_builtins() {
        // No explicit list → built-in claude defaults.
        let spec = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![],
            integration: None,
        };
        assert_eq!(
            spec.effective_dialog_signatures(),
            default_dialog_signatures("claude")
        );

        // Explicit list wins verbatim — this is the "extensible via config"
        // path, letting a project add a new runner dialog without a rebuild.
        let custom = DialogSignature::new("my-modal", "Please respond");
        let spec = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![custom.clone()],
            integration: None,
        };
        assert_eq!(spec.effective_dialog_signatures(), vec![custom]);
    }

    #[test]
    fn dialog_signatures_round_trip_through_yaml() {
        let spec = AgentRunnerSpec {
            command: "claude".into(),
            flags: vec![],
            prompt_injection: None,
            dialog_signatures: vec![DialogSignature::new("usage-limit", "Stop and wait")],
            integration: None,
        };
        let y = yaml_serde::to_string(&spec).unwrap();
        assert!(y.contains("dialog_signatures"), "got {y:?}");
        let back: AgentRunnerSpec = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back.dialog_signatures, spec.dialog_signatures);

        // Absent in YAML → empty (and elided on the way back out).
        let spec2: AgentRunnerSpec = yaml_serde::from_str("command: claude\nflags: []\n").unwrap();
        assert!(spec2.dialog_signatures.is_empty());
        let y2 = yaml_serde::to_string(&spec2).unwrap();
        assert!(
            !y2.contains("dialog_signatures"),
            "should be elided: {y2:?}"
        );
    }

    #[test]
    fn integration_field_is_backward_compatible_and_overrides_detection() {
        // Absent field: basename auto-detection, and the key is elided on the
        // way back out so existing runner specs round-trip byte-for-byte.
        let auto: AgentRunnerSpec = yaml_serde::from_str("command: codex\n").unwrap();
        assert_eq!(auto.integration, None);
        assert_eq!(RunnerKind::detect(&auto), RunnerKind::Codex);
        let y = yaml_serde::to_string(&auto).unwrap();
        assert!(!y.contains("integration"), "should be elided: {y:?}");

        // Explicit field overrides basename detection: a wrapper executable
        // whose basename Shelbi wouldn't recognize still selects the Claude
        // adapter.
        let pinned: AgentRunnerSpec =
            yaml_serde::from_str("command: my-claude-wrapper\nintegration: claude\n").unwrap();
        assert_eq!(pinned.integration, Some(RunnerKind::Claude));
        assert_eq!(RunnerKind::detect(&pinned), RunnerKind::Claude);
        // ...and it round-trips through YAML as the lowercase token.
        let y = yaml_serde::to_string(&pinned).unwrap();
        assert!(y.contains("integration: claude"), "got {y:?}");
        let back: AgentRunnerSpec = yaml_serde::from_str(&y).unwrap();
        assert_eq!(back.integration, Some(RunnerKind::Claude));

        // `opencode` is detected by basename (any path) and pinnable by name.
        let oc: AgentRunnerSpec = yaml_serde::from_str("command: /opt/homebrew/bin/opencode\n").unwrap();
        assert_eq!(RunnerKind::detect(&oc), RunnerKind::OpenCode);
        let pinned: AgentRunnerSpec =
            yaml_serde::from_str("command: oc-wrapper\nintegration: opencode\n").unwrap();
        assert_eq!(RunnerKind::detect(&pinned), RunnerKind::OpenCode);
        assert_eq!(RunnerKind::OpenCode.as_str(), "opencode");

        // The field can also force the generic contract onto a recognized
        // basename.
        let generic: AgentRunnerSpec =
            yaml_serde::from_str("command: claude\nintegration: generic\n").unwrap();
        assert_eq!(RunnerKind::detect(&generic), RunnerKind::Generic);
    }

    #[test]
    fn runner_kind_capabilities_match_the_documented_contract() {
        use crate::IntegrationMode::{Conventional, Degraded};
        assert_eq!(RunnerKind::Claude.capabilities().message_delivery, Conventional);
        assert_eq!(RunnerKind::Claude.capabilities().resume, Conventional);
        // Codex matches the conventional contract except message delivery,
        // which falls to degraded polling (no verified hook push).
        assert_eq!(RunnerKind::Codex.capabilities().context_delivery, Conventional);
        assert_eq!(RunnerKind::Codex.capabilities().message_delivery, Degraded);
        // OpenCode's plugin gives it Claude's message push and event wake,
        // but its state reads miss usage limits.
        let oc = RunnerKind::OpenCode.capabilities();
        assert_eq!(oc.context_delivery, Conventional);
        assert_eq!(oc.message_delivery, Conventional);
        assert_eq!(oc.resume, Conventional);
        assert_eq!(oc.event_wake, Conventional);
        assert_eq!(oc.state_observation, Degraded);
        // Generic runners are degraded on every axis.
        let g = RunnerKind::Generic.capabilities();
        assert_eq!(g.context_delivery, Degraded);
        assert_eq!(g.resume, Degraded);
    }

    #[test]
    fn prompt_injection_defaults_and_round_trips_through_yaml() {
        let claude: AgentRunnerSpec = yaml_serde::from_str("command: claude\n").unwrap();
        assert_eq!(
            claude.effective_prompt_injection(),
            PromptInjectionSpec::positional_arg()
        );
        let aider: AgentRunnerSpec = yaml_serde::from_str("command: aider\n").unwrap();
        assert_eq!(
            aider.effective_prompt_injection(),
            PromptInjectionSpec::flag_file("--message-file")
        );
        let unknown: AgentRunnerSpec = yaml_serde::from_str("command: custom-agent\n").unwrap();
        assert_eq!(
            unknown.effective_prompt_injection(),
            PromptInjectionSpec::stdin()
        );
        // OpenCode's positional argument is a directory, so its prompt rides
        // `--prompt <text>`; the kind round-trips as `flag-value`.
        let opencode: AgentRunnerSpec = yaml_serde::from_str("command: opencode\n").unwrap();
        assert_eq!(
            opencode.effective_prompt_injection(),
            PromptInjectionSpec::flag_value("--prompt")
        );
        let custom: AgentRunnerSpec = yaml_serde::from_str(
            "command: my-agent\nprompt_injection: { kind: flag-value, flag: --task }\n",
        )
        .unwrap();
        assert_eq!(
            custom.effective_prompt_injection(),
            PromptInjectionSpec::flag_value("--task")
        );

        let spec: AgentRunnerSpec =
            yaml_serde::from_str("command: repl-only\nprompt_injection: { kind: paste }\n")
                .unwrap();
        assert_eq!(
            spec.effective_prompt_injection(),
            PromptInjectionSpec::paste()
        );
        let y = yaml_serde::to_string(&spec).unwrap();
        assert!(y.contains("prompt_injection"), "got {y:?}");
    }

    #[test]
    fn project_yaml_omits_heartbeat_when_default() {
        // Older project YAMLs predate the field — `#[serde(default)]`
        // means parsing fills in the default and serialization should
        // emit the canonical string.
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.heartbeat, HeartbeatConfig::default());
    }

    #[test]
    fn project_yaml_parses_heartbeat_off_and_string_form() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
heartbeat: off
"#;
        // YAML interprets bare `off` as the boolean `false`. Quote it
        // explicitly when handing user-written configs — but the
        // wizard / serializer always writes the quoted form below.
        let yaml_quoted = yaml.replace("heartbeat: off", "heartbeat: \"off\"");
        let p: Project = yaml_serde::from_str(&yaml_quoted).unwrap();
        assert_eq!(p.heartbeat, HeartbeatConfig::Off);

        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
heartbeat: 90s
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.heartbeat, HeartbeatConfig::every(Duration::from_secs(90)));

        // Map form: both bounds set explicitly.
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
heartbeat: { interval: 5m, max: 30m }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(
            p.heartbeat,
            HeartbeatConfig::On {
                interval: Duration::from_secs(300),
                max: Duration::from_secs(1_800),
            }
        );
    }

    #[test]
    fn project_yaml_rejects_heartbeat_without_unit() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
heartbeat: 180
"#;
        // YAML parses `180` as an integer, not a string — so deserialization
        // fails at the type level (`expected String`). Quote it and we
        // get the explicit "missing unit" error.
        assert!(yaml_serde::from_str::<Project>(yaml).is_err());

        let yaml_quoted = yaml.replace("heartbeat: 180", "heartbeat: \"180\"");
        let err = yaml_serde::from_str::<Project>(&yaml_quoted)
            .expect_err("must reject unitless heartbeat");
        let msg = err.to_string();
        assert!(
            msg.contains("missing unit") || msg.contains("180"),
            "expected error to mention the missing unit, got: {msg}"
        );
    }

    // ---- Git config (base_branch, merge_strategy) -------------------------

    #[test]
    fn git_config_defaults_to_squash_and_no_base_branch_override() {
        let g = GitConfig::default();
        assert!(g.base_branch.is_none());
        assert!(g.branch_prefix.is_none());
        assert_eq!(g.merge_strategy, MergeStrategy::Squash);
    }

    #[test]
    fn merge_strategy_yaml_wire_form_is_snake_case() {
        assert_eq!(
            yaml_serde::to_string(&MergeStrategy::Squash)
                .unwrap()
                .trim(),
            "squash"
        );
        assert_eq!(
            yaml_serde::to_string(&MergeStrategy::Merge).unwrap().trim(),
            "merge"
        );
        assert_eq!(
            yaml_serde::to_string(&MergeStrategy::Rebase)
                .unwrap()
                .trim(),
            "rebase"
        );
        for s in [
            MergeStrategy::Squash,
            MergeStrategy::Merge,
            MergeStrategy::Rebase,
        ] {
            let y = yaml_serde::to_string(&s).unwrap();
            let back: MergeStrategy = yaml_serde::from_str(&y).unwrap();
            assert_eq!(s, back);
        }
    }

    #[test]
    fn merge_strategy_gh_flags_match_cli() {
        assert_eq!(MergeStrategy::Squash.gh_flag(), "--squash");
        assert_eq!(MergeStrategy::Merge.gh_flag(), "--merge");
        assert_eq!(MergeStrategy::Rebase.gh_flag(), "--rebase");
    }

    #[test]
    fn project_yaml_omits_git_block_and_uses_defaults() {
        // Pre-existing project YAMLs don't carry a `git:` block; the
        // accessors must fall back to `default_branch` and `Squash`.
        let yaml = r#"
name: p
repo: r
default_branch: develop
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.git, GitConfig::default());
        assert_eq!(p.base_branch(), "develop");
        assert_eq!(p.merge_strategy(), MergeStrategy::Squash);
    }

    #[test]
    fn project_yaml_parses_git_block() {
        let yaml = r#"
name: p
repo: r
default_branch: main
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
git:
  base_branch: trunk
  branch_prefix: team
  merge_strategy: rebase
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.git.base_branch.as_deref(), Some("trunk"));
        assert_eq!(p.git.branch_prefix.as_deref(), Some("team"));
        assert_eq!(p.git.merge_strategy, MergeStrategy::Rebase);
        // base_branch() prefers git.base_branch over default_branch when
        // both are present.
        assert_eq!(p.base_branch(), "trunk");
        assert_eq!(p.merge_strategy(), MergeStrategy::Rebase);
    }

    #[test]
    fn project_yaml_parses_partial_git_block_only_merge_strategy() {
        // A common shape: keep the historical default_branch, just opt
        // into a non-squash merge.
        let yaml = r#"
name: p
repo: r
default_branch: main
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
git:
  merge_strategy: merge
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert!(p.git.base_branch.is_none());
        assert_eq!(p.git.merge_strategy, MergeStrategy::Merge);
        assert_eq!(p.base_branch(), "main");
        assert_eq!(p.merge_strategy(), MergeStrategy::Merge);
    }

    #[test]
    fn git_block_round_trips_and_omits_unset_base_branch() {
        let cfg = GitConfig {
            base_branch: None,
            merge_strategy: MergeStrategy::Merge,
            ..Default::default()
        };
        let y = yaml_serde::to_string(&cfg).unwrap();
        // base_branch is None → must not surface on the wire.
        assert!(!y.contains("base_branch"), "got: {y}");
        assert!(y.contains("merge_strategy: merge"), "got: {y}");
        let back: GitConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(cfg, back);

        let cfg = GitConfig {
            base_branch: Some("trunk".into()),
            merge_strategy: MergeStrategy::Squash,
            ..Default::default()
        };
        let y = yaml_serde::to_string(&cfg).unwrap();
        assert!(y.contains("base_branch: trunk"), "got: {y}");
        let back: GitConfig = yaml_serde::from_str(&y).unwrap();
        assert_eq!(cfg, back);
    }

    #[test]
    fn project_yaml_parses_git_branch_template() {
        let yaml = r#"
name: p
repo: r
default_branch: main
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
git:
  branch: '{{github_user}}/{{id}}'
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.git.branch.as_deref(), Some("{{github_user}}/{{id}}"));
        assert_eq!(p.git.branch_prefix, None);
        // A templated branch validates (the `{{var}}` guard defers charset
        // checks to render time).
        p.validate_workspaces().expect("templated branch validates");
    }

    #[test]
    fn project_git_branch_and_branch_prefix_are_mutually_exclusive() {
        let yaml = r#"
name: p
repo: r
default_branch: main
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
git:
  branch: '{{github_user}}/{{id}}'
  branch_prefix: task
"#;
        let mut p: Project = yaml_serde::from_str(yaml).unwrap();
        // The id is stamped from the filename by the loader; simulate that.
        p.name = "p".to_string();
        let err = p
            .validate_workspaces()
            .expect_err("branch + branch_prefix must conflict");
        // The message names both keys and the offending project.
        let msg = err.to_string();
        assert!(msg.contains("git.branch"), "got: {msg}");
        assert!(msg.contains("git.branch_prefix"), "got: {msg}");
        assert!(msg.contains("project `p`"), "got: {msg}");
    }

    #[test]
    fn git_config_validate_branch_exclusivity_allows_one_key() {
        let branch_only = GitConfig {
            branch: Some("{{github_user}}/{{id}}".into()),
            ..Default::default()
        };
        assert!(branch_only.validate_branch_exclusivity("project `p`").is_ok());
        let prefix_only = GitConfig {
            branch_prefix: Some("task".into()),
            ..Default::default()
        };
        assert!(prefix_only.validate_branch_exclusivity("project `p`").is_ok());
        let neither = GitConfig::default();
        assert!(neither.validate_branch_exclusivity("project `p`").is_ok());
    }

    #[test]
    fn project_yaml_rejects_unknown_merge_strategy() {
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
git:
  merge_strategy: ff_only
"#;
        // `ff_only` isn't a known variant — serde must reject so a typo
        // doesn't silently fall back to `Squash`.
        assert!(yaml_serde::from_str::<Project>(yaml).is_err());
    }

    // ---- Per-workflow zen resolution helpers ------------------------------
    //
    // `checks_for_task_in_workflow`, `ci_timeout_for_workflow`,
    // `danger_paths_for_workflow` collapse the three-layer hierarchy
    // (project → workflow → task) into a single resolved value per call
    // site. The contract these tests pin down: workflow override wins
    // over project default; per-task override wins over both for the
    // check list; workflow-omitted resolution is identical to passing
    // `None`.

    fn workflow_with_zen(zen: WorkflowZenConfig) -> crate::Workflow {
        let mut wf = crate::default_workflow();
        wf.zen = Some(zen);
        wf
    }

    #[test]
    fn ci_timeout_for_workflow_uses_workflow_override_when_set() {
        let project = project_with_zen(ZenConfig::default());
        let wf = workflow_with_zen(WorkflowZenConfig {
            ci_timeout: Some(Duration::from_secs(60)),
            ..Default::default()
        });
        assert_eq!(
            ci_timeout_for_workflow(&project, Some(&wf)),
            Duration::from_secs(60)
        );
    }

    #[test]
    fn ci_timeout_for_workflow_falls_back_to_project_when_unset() {
        let project = project_with_zen(ZenConfig {
            ci_timeout: Duration::from_secs(1234),
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig::default());
        assert_eq!(
            ci_timeout_for_workflow(&project, Some(&wf)),
            Duration::from_secs(1234)
        );
        // None-workflow is the same as a workflow with no zen overrides.
        assert_eq!(
            ci_timeout_for_workflow(&project, None),
            Duration::from_secs(1234)
        );
    }

    #[test]
    fn danger_paths_for_workflow_extend_appends_to_resolved_project_list() {
        let project = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Extend(vec!["site/public/install.sh".into()]),
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig {
            danger_paths: Some(ZenDangerPaths::Extend(vec!["fixtures/**".into()])),
            ..Default::default()
        });
        let resolved = danger_paths_for_workflow(&project, Some(&wf));
        // Builtins still present + project extend + workflow extend, in
        // that order, with dedupe preserving first occurrence.
        assert!(resolved.iter().any(|p| p == ".github/workflows/**"));
        assert!(resolved.iter().any(|p| p == "site/public/install.sh"));
        assert!(resolved.iter().any(|p| p == "fixtures/**"));
    }

    #[test]
    fn danger_paths_for_workflow_override_replaces_everything() {
        // The project may have a wide list with builtins; an `override:`
        // at the workflow level wins outright.
        let project = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Extend(vec!["site/public/install.sh".into()]),
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig {
            danger_paths: Some(ZenDangerPaths::Override(vec!["config/**".into()])),
            ..Default::default()
        });
        let resolved = danger_paths_for_workflow(&project, Some(&wf));
        assert_eq!(resolved, vec!["config/**".to_string()]);
    }

    #[test]
    fn danger_paths_for_workflow_falls_back_when_workflow_lacks_override() {
        let project = project_with_zen(ZenConfig {
            danger_paths: ZenDangerPaths::Override(vec!["just/this".into()]),
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig::default());
        // Workflow has no danger_paths override → project's resolved list
        // wins. `Override` mode at the project level means the list IS
        // exactly the user's, no builtins.
        let resolved = danger_paths_for_workflow(&project, Some(&wf));
        assert_eq!(resolved, vec!["just/this".to_string()]);
        // None-workflow matches Some(workflow-with-no-override).
        assert_eq!(danger_paths_for_workflow(&project, None), resolved);
    }

    #[test]
    fn checks_for_task_in_workflow_uses_workflow_checks_when_set() {
        let project = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig {
            checks: Some(ZenChecks {
                local: vec!["pytest -q".into()],
            }),
            ..Default::default()
        });
        let task = task_with_zen(None);
        assert_eq!(
            checks_for_task_in_workflow(&project, Some(&wf), &task),
            vec!["pytest -q".to_string()]
        );
    }

    #[test]
    fn checks_for_task_only_replaces_workflow_base() {
        // `checks_only` on the task wins over both project AND workflow
        // base lists.
        let project = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig {
            checks: Some(ZenChecks {
                local: vec!["pytest -q".into()],
            }),
            ..Default::default()
        });
        let task = task_with_zen(Some(IssueZenConfig {
            enabled: None,
            checks_only: vec!["just this one".into()],
            checks_additional: vec![],
        }));
        assert_eq!(
            checks_for_task_in_workflow(&project, Some(&wf), &task),
            vec!["just this one".to_string()]
        );
    }

    #[test]
    fn checks_for_task_additional_extends_workflow_base() {
        let project = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into()],
            },
            ..Default::default()
        });
        let wf = workflow_with_zen(WorkflowZenConfig {
            checks: Some(ZenChecks {
                local: vec!["pytest -q".into()],
            }),
            ..Default::default()
        });
        let task = task_with_zen(Some(IssueZenConfig {
            enabled: None,
            checks_only: vec![],
            checks_additional: vec!["npm test".into()],
        }));
        assert_eq!(
            checks_for_task_in_workflow(&project, Some(&wf), &task),
            vec!["pytest -q".to_string(), "npm test".to_string()],
            "workflow checks form the base, per-task additional appended"
        );
    }

    #[test]
    fn checks_for_task_no_workflow_matches_legacy_helper() {
        // Passing `None` for the workflow must produce the exact same
        // list as the older `checks_for_task` helper — call sites that
        // haven't migrated yet need that invariant.
        let project = project_with_zen(ZenConfig {
            checks: ZenChecks {
                local: vec!["cargo test".into(), "cargo clippy".into()],
            },
            ..Default::default()
        });
        let task = task_with_zen(Some(IssueZenConfig {
            enabled: None,
            checks_additional: vec!["npm test".into()],
            checks_only: vec![],
        }));
        assert_eq!(
            checks_for_task_in_workflow(&project, None, &task),
            checks_for_task(&project, &task),
        );
    }

    // ---- Shared / user-local YAML split (in-repo config mode) -------------
    //
    // These tests pin down the contract for Phase 1 of the in-repo config
    // work: `Project` gains a set of parse/serialize helpers that split its
    // fields into a shared half (safe to commit) and a user-local half
    // (never committed), while the historical single-YAML shape used by
    // global mode keeps parsing unchanged. See
    // `Plans/in-repo-vs-global-project-config.md`.

    /// Fully-populated project fixture with something in every non-runtime
    /// field, so round-trip tests notice if a bucket loses a field.
    fn fully_populated_project() -> Project {
        let mut runners = std::collections::BTreeMap::new();
        runners.insert(
            "claude".to_string(),
            AgentRunnerSpec {
                command: "claude".into(),
                flags: vec!["--verbose".into()],
                prompt_injection: None,
                dialog_signatures: vec![],
                integration: None,
            },
        );
        Project { session: Default::default(),
            name: "shelbi".into(),
            label: Some("Shelbi".into()),
            display_name: None,
            default_branch: "main".into(),
            default_workflow: None,
            config_mode: Some(ConfigMode::InRepo),
            orchestrator: OrchestratorSpec::new("claude"),
            agent_runners: runners,
            github_url: Some("git@github.com:example/shelbi.git".into()),
            workspace_poll_interval_secs: 7,
            github_reconcile_interval_secs: 900,
            workspace_permissions_mode: Some("acceptEdits".into()),
            workspace_settings_template: Some(PathBuf::from("workspace-settings.json.template")),
            zen: ZenConfig {
                checks: ZenChecks {
                    local: vec!["cargo test".into()],
                },
                ci_timeout: Duration::from_secs(900),
                danger_paths: ZenDangerPaths::Extend(vec!["secrets/**".into()]),
            },
            heartbeat: HeartbeatConfig::every(Duration::from_secs(120)),
            git: GitConfig {
                base_branch: Some("trunk".into()),
                merge_strategy: MergeStrategy::Rebase,
                ..Default::default()
            },
            review: ReviewConfig::default(),
            issue_tracker: IssueTrackerConfig {
                backend: IssueTrackerBackend::Github,
                github: Some(GithubConnection {
                    repo: "example/shelbi".into(),
                    rules: Vec::new(),
                }),
                ..Default::default()
            },
            repo: "/home/dev/shelbi".into(),
            machines: vec![Machine {
                name: "hub".into(),
                kind: MachineKind::Local,
                work_dir: "/home/dev/shelbi".into(),
                host: None,
                tags: Vec::new(),
                forward: None,
            }],
            editor: Some("nvim".into()),
            workspaces: vec![WorkspaceSpec {
                name: "alpha".into(),
                machine: "hub".into(),
                tags: vec!["review".to_string()],
                slot: None,
            }],
            runners: Default::default(),
            agents: Default::default(),
            disk: DiskConfig::default(),
            detected_shapes: Vec::new(),
            releases: None,
            docs: None,
            changelog: None,
            icon: Some(crate::IconSetting::Icon(crate::ProjectIcon::new("icon.svg"))),
        }
    }

    #[test]
    fn config_mode_defaults_to_none_and_omits_in_serialization() {
        // Pre-split project YAMLs don't carry `config_mode:` — the flat
        // parser must accept them and re-serialize without leaking a
        // synthetic key. `None` is the on-disk shape for
        // [`ConfigMode::Global`].
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert!(p.config_mode.is_none());
        let back = yaml_serde::to_string(&p).unwrap();
        assert!(!back.contains("config_mode"), "got: {back}");
    }

    #[test]
    fn config_mode_parses_kebab_case_variants() {
        let yaml = r#"
name: p
repo: r
config_mode: in-repo
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let p: Project = yaml_serde::from_str(yaml).unwrap();
        assert_eq!(p.config_mode, Some(ConfigMode::InRepo));
        // Round-trip re-serializes back to the kebab-case form.
        let back = yaml_serde::to_string(&p).unwrap();
        assert!(back.contains("config_mode: in-repo"), "got: {back}");

        // `global` is the other explicit variant; the parser accepts it
        // even though it matches the default.
        let yaml_global = yaml.replace("in-repo", "global");
        let p: Project = yaml_serde::from_str(&yaml_global).unwrap();
        assert_eq!(p.config_mode, Some(ConfigMode::Global));
    }

    #[test]
    fn shared_and_local_field_lists_cover_every_non_runtime_field() {
        // If someone adds a field to `Project` and forgets to place it in
        // one of the two buckets, the split helpers will silently drop it
        // from the emitted YAML. Guard against that by serializing a
        // populated project and asserting every top-level key is either
        // shared, user-local, or the legacy `workers` alias (which is a
        // deserialization alias only — no serialize path emits it).
        let p = fully_populated_project();
        let value = yaml_serde::to_value(&p).unwrap();
        let map = value.as_mapping().expect("Project serializes as a map");
        for (k, _) in map {
            let key = k.as_str().expect("all Project keys are strings");
            let in_shared = SHARED_PROJECT_FIELDS.contains(&key);
            let in_local = LOCAL_PROJECT_FIELDS.contains(&key);
            assert!(
                in_shared || in_local,
                "field `{key}` is in `Project` but not in either bucket list"
            );
            assert!(
                !(in_shared && in_local),
                "field `{key}` is in BOTH bucket lists — pick one"
            );
        }
    }

    /// The YAML names `Project` deserializes (aliases included), as its
    /// `Deserialize` impl asks for them.
    fn project_field_names() -> &'static [&'static str] {
        struct AskedFor<'a>(&'a mut &'static [&'static str]);
        impl<'de> serde::Deserializer<'de> for AskedFor<'_> {
            type Error = serde::de::value::Error;
            fn deserialize_any<V: serde::de::Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
                Err(serde::de::Error::custom("not a struct"))
            }
            fn deserialize_struct<V: serde::de::Visitor<'de>>(
                self,
                _: &'static str,
                fields: &'static [&'static str],
                _: V,
            ) -> Result<V::Value, Self::Error> {
                *self.0 = fields;
                Err(serde::de::Error::custom("only the names are wanted"))
            }
            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string bytes byte_buf option unit
                unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
            }
        }
        let mut names: &'static [&'static str] = &[];
        Project::deserialize(AskedFor(&mut names)).unwrap_err();
        names
    }

    #[test]
    fn every_listed_key_is_a_project_field_or_a_tree_key_and_never_both() {
        // A key only the tree readers know must be a `ProjectTreeKey`, or
        // `shelbi config lint` calls it unknown.
        let fields = project_field_names();
        assert!(fields.contains(&"repo") && fields.contains(&"wiki"), "{fields:?}");
        let listed = || SHARED_PROJECT_FIELDS.iter().chain(LOCAL_PROJECT_FIELDS).copied();
        for key in listed() {
            assert_ne!(
                fields.contains(&key),
                ProjectTreeKey::parse(key).is_some(),
                "`{key}` must be a `Project` field or a `ProjectTreeKey`, and not both"
            );
        }
        for key in fields.iter().copied().chain(ProjectTreeKey::ALL.map(ProjectTreeKey::as_str)) {
            assert_eq!(listed().filter(|k| *k == key).count(), 1, "`{key}` must be in one half of the split");
        }
    }

    #[test]
    fn from_yaml_str_matches_direct_serde_deserialize() {
        // `Project::from_yaml_str` is the global-mode entry point and must
        // stay behavior-identical to the historical
        // `yaml_serde::from_str::<Project>` path.
        let yaml = r#"
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let via_helper = Project::from_yaml_str(yaml).unwrap();
        let via_serde: Project = yaml_serde::from_str(yaml).unwrap();
        // No PartialEq on Project — compare via a stable re-serialization.
        assert_eq!(
            yaml_serde::to_string(&via_helper).unwrap(),
            yaml_serde::to_string(&via_serde).unwrap()
        );
    }

    #[test]
    fn review_diff_command_parses_and_is_none_by_default() {
        let base = "\
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
";
        // Absent `review:` block ⇒ no override (default `git difftool -d`),
        // and the elided key never appears on the wire (`is_default`).
        let plain = Project::from_yaml_str(base).unwrap();
        assert_eq!(plain.review_diff_command(), None);
        assert!(
            !yaml_serde::to_string(&plain).unwrap().contains("review:"),
            "an unconfigured review block is elided from the wire form"
        );

        // A `review.diff_command` parses through to the accessor.
        let with_cmd = format!("{base}review:\n  diff_command: skim {{base}} {{head}}\n");
        let p = Project::from_yaml_str(&with_cmd).unwrap();
        assert_eq!(p.review_diff_command(), Some("skim {base} {head}"));
        assert!(
            yaml_serde::to_string(&p).unwrap().contains("diff_command:"),
            "a configured diff_command round-trips onto the wire"
        );
    }

    #[test]
    fn split_yaml_round_trips_populated_project() {
        // A populated Project → split YAMLs → re-merged Project must
        // stably re-emit the same split YAMLs (no field drift, no key
        // migration between halves).
        let p = fully_populated_project();
        let shared_1 = p.to_shared_yaml_string().unwrap();
        let local_1 = p.to_local_yaml_string().unwrap();

        let reparsed = Project::from_split_yaml_str(&shared_1, &local_1).unwrap();
        let shared_2 = reparsed.to_shared_yaml_string().unwrap();
        let local_2 = reparsed.to_local_yaml_string().unwrap();

        assert_eq!(shared_1, shared_2);
        assert_eq!(local_1, local_2);
    }

    #[test]
    fn split_yaml_shared_half_contains_only_shared_keys() {
        let p = fully_populated_project();
        let shared_yaml = p.to_shared_yaml_string().unwrap();
        let value: yaml_serde::Value = yaml_serde::from_str(&shared_yaml).unwrap();
        let map = value.as_mapping().unwrap();
        for (k, _) in map {
            let name = k.as_str().unwrap();
            assert!(
                SHARED_PROJECT_FIELDS.contains(&name),
                "shared YAML leaked `{name}` — should be user-local"
            );
        }
        // Sample assertions: the shared half must carry the fields the
        // task description explicitly enumerates.
        for expected in [
            "name",
            "default_branch",
            "orchestrator",
            "agent_runners",
            "zen",
            "git",
            "heartbeat",
            "config_mode",
        ] {
            assert!(
                map.contains_key(yaml_serde::Value::String(expected.into())),
                "shared YAML missing `{expected}`"
            );
        }
    }

    #[test]
    fn split_yaml_local_half_contains_only_user_local_keys() {
        let p = fully_populated_project();
        let local_yaml = p.to_local_yaml_string().unwrap();
        let value: yaml_serde::Value = yaml_serde::from_str(&local_yaml).unwrap();
        let map = value.as_mapping().unwrap();
        for (k, _) in map {
            let name = k.as_str().unwrap();
            assert!(
                LOCAL_PROJECT_FIELDS.contains(&name),
                "user-local YAML leaked `{name}` — should be shared"
            );
        }
        for expected in ["repo", "machines", "workspaces"] {
            assert!(
                map.contains_key(yaml_serde::Value::String(expected.into())),
                "user-local YAML missing `{expected}`"
            );
        }
    }

    #[test]
    fn split_yaml_matches_global_yaml_after_merge() {
        // Merging the two split halves must produce the same in-memory
        // Project as the equivalent single YAML would in global mode.
        let p = fully_populated_project();
        let global_yaml = yaml_serde::to_string(&p).unwrap();
        let shared_yaml = p.to_shared_yaml_string().unwrap();
        let local_yaml = p.to_local_yaml_string().unwrap();

        let from_global = Project::from_yaml_str(&global_yaml).unwrap();
        let from_split = Project::from_split_yaml_str(&shared_yaml, &local_yaml).unwrap();

        // Compare via a stable re-serialization to sidestep PartialEq.
        assert_eq!(
            yaml_serde::to_string(&from_global).unwrap(),
            yaml_serde::to_string(&from_split).unwrap()
        );
    }

    #[test]
    fn legacy_assistant_name_field_is_ignored_without_reemitting() {
        // The old configurable assistant/orchestrator display-name field was
        // removed from the schema. Existing configs that still carry it must
        // keep loading, but new serialized configs must not expose it.
        let global = r#"
name: p
assistant_name: Legacy Shelbi
repo: /tmp/p
machines:
  - { name: hub, kind: local, work_dir: /tmp/p }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let parsed = Project::from_yaml_str(global).unwrap();
        assert!(!yaml_serde::to_string(&parsed)
            .unwrap()
            .contains("assistant_name"));

        let shared = r#"
name: p
assistant_name: Legacy Shelbi
default_branch: main
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let local = r#"
repo: /tmp/p
machines:
  - { name: hub, kind: local, work_dir: /tmp/p }
"#;
        let parsed = Project::from_split_yaml_str(shared, local).unwrap();
        assert!(!parsed
            .to_shared_yaml_string()
            .unwrap()
            .contains("assistant_name"));
    }

    #[test]
    fn split_yaml_rejects_user_local_field_in_shared_file() {
        // A shared YAML that includes `machines:` (a user-local field)
        // must produce a targeted error pointing at the correct file —
        // not a silent misparse and not the generic "unknown field"
        // message from `deny_unknown_fields`.
        let shared = r#"
name: p
default_branch: main
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
machines:
  - { name: hub, kind: local, work_dir: /tmp }
"#;
        let local = r#"
repo: /tmp
"#;
        match Project::from_split_yaml_str(shared, local) {
            Err(crate::Error::MisplacedProjectField {
                field,
                found_in,
                expected_in,
            }) => {
                assert_eq!(field, "machines");
                assert_eq!(found_in, "shared");
                assert_eq!(expected_in, "user-local");
            }
            other => panic!("expected MisplacedProjectField, got {other:?}"),
        }
    }

    #[test]
    fn split_yaml_rejects_shared_field_in_user_local_file() {
        let shared = r#"
name: p
default_branch: main
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        // `zen:` is a shared field — declaring it in the user-local half
        // must fail with the pointer to the shared file.
        let local = r#"
repo: /tmp
machines:
  - { name: hub, kind: local, work_dir: /tmp }
zen:
  ci_timeout: 60
"#;
        match Project::from_split_yaml_str(shared, local) {
            Err(crate::Error::MisplacedProjectField {
                field,
                found_in,
                expected_in,
            }) => {
                assert_eq!(field, "zen");
                assert_eq!(found_in, "user-local");
                assert_eq!(expected_in, "shared");
            }
            other => panic!("expected MisplacedProjectField, got {other:?}"),
        }
    }

    #[test]
    fn the_local_half_may_say_only_where_the_repository_is_hosted() {
        const SHARED: &str = "config_mode: in-repo\norchestrator: { runner: claude }\n\
             agent_runners:\n  claude: { command: claude, flags: [] }\n";
        const LOCAL: &str = "repo: r\nmachines:\n  - { name: hub, kind: local, work_dir: /tmp }\n";
        let load = |shared: &str, local: &str| {
            Project::from_split_yaml_str(&format!("{SHARED}{shared}"), &format!("{LOCAL}{local}"))
        };
        let host = |shared: &str, local: &str| load(shared, local).unwrap().git_host();

        assert_eq!(host("", ""), None);
        assert_eq!(host("", "git: { host: github }\n"), Some(GitHost::Github));
        assert_eq!(host("git:\n", "git: { host: github }\n"), Some(GitHost::Github), "an empty shared block");
        assert_eq!(
            host("git: { host: local }\n", "git: { host: github }\n"),
            Some(GitHost::Local),
            "what the team committed wins"
        );
        // The rest of the shared block stays.
        let kept = load("git: { base_branch: trunk }\n", "git: { host: github }\n").unwrap();
        assert_eq!((kept.base_branch(), kept.git_host()), ("trunk", Some(GitHost::Github)));

        // Anything else of the block is the team's.
        for misplaced in ["git: { base_branch: trunk }\n", "git: { host: github, branch_prefix: me }\n", "git: github\n"] {
            assert!(
                matches!(load("", misplaced), Err(crate::Error::MisplacedProjectField { .. })),
                "{misplaced}"
            );
        }
    }

    #[test]
    fn split_yaml_rejects_duplicate_unknown_key_across_files() {
        // A key that appears on both sides is ambiguous — the merge
        // refuses rather than silently letting one side win. Bucket-known
        // fields can't collide (a shared field on the local side is
        // caught by the misplacement check first) so this defensive path
        // fires for unknown keys appearing in both files.
        let shared = r#"
name: p
default_branch: main
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
custom_ext: shared-side
"#;
        let local = r#"
repo: /tmp
machines:
  - { name: hub, kind: local, work_dir: /tmp }
custom_ext: local-side
"#;
        match Project::from_split_yaml_str(shared, local) {
            Err(crate::Error::Other(msg)) => {
                assert!(msg.contains("custom_ext"), "msg was: {msg}");
                assert!(msg.contains("both"), "msg was: {msg}");
            }
            other => panic!("expected the duplicate-key `Other` error, got {other:?}"),
        }
    }

    #[test]
    fn split_yaml_shared_missing_required_field_bubbles_up_deserialize_error() {
        // Merging still delegates to the flat Project deserializer for
        // the final assembly, so a required field missing from both
        // halves surfaces as the usual yaml error (not a placement
        // error). `name` is now an *optional* display label, so this uses
        // `orchestrator` — a genuinely required field — to document the seam.
        let shared = r#"
default_branch: main
agent_runners:
  claude: { command: claude, flags: [] }
"#;
        let local = r#"
repo: /tmp
machines:
  - { name: hub, kind: local, work_dir: /tmp }
"#;
        let err = Project::from_split_yaml_str(shared, local)
            .expect_err("`orchestrator` is required — merge must fail");
        let msg = err.to_string();
        assert!(msg.contains("orchestrator"), "err was: {msg}");
    }

    // -- issue_tracker config -------------------------------------------------

    fn project_with_issue_tracker_yaml(block: &str) -> Project {
        let yaml = format!(
            r#"
name: p
repo: r
machines:
  - {{ name: hub, kind: local, work_dir: /tmp }}
orchestrator: {{ runner: claude }}
agent_runners:
  claude: {{ command: claude, flags: [] }}
{block}"#
        );
        Project::from_yaml_str(&yaml).unwrap()
    }

    #[test]
    fn issue_tracker_absent_defaults_to_file_system_and_omits_key() {
        // An old project YAML with no `issue_tracker:` block parses to the
        // file_system default and must not grow the key on re-serialization.
        let p = project_with_issue_tracker_yaml("");
        assert_eq!(p.issue_tracker.backend, IssueTrackerBackend::FileSystem);
        assert!(p.issue_tracker.is_default());
        p.issue_tracker.validate().unwrap();

        let back = yaml_serde::to_string(&p).unwrap();
        assert!(!back.contains("issue_tracker"), "got: {back}");
    }

    #[test]
    fn session_config_absent_defaults_to_raw_log_off_and_omits_key() {
        // An old project YAML with no `session:` block parses to the default
        // (raw log off) and must not grow the key on re-serialization, so
        // existing installs need no migration.
        let p = project_with_issue_tracker_yaml("");
        assert!(!p.session.raw_output_log);
        assert!(p.session.is_default());
        let back = yaml_serde::to_string(&p).unwrap();
        assert!(!back.contains("session"), "got: {back}");
    }

    #[test]
    fn session_config_parses_the_per_project_raw_log_opt_in() {
        let p =
            project_with_issue_tracker_yaml("session:\n  raw_output_log: true\n");
        assert!(
            p.session.raw_output_log,
            "a project can enable the raw output log"
        );
        assert!(!p.session.is_default());
        // Round-trips: re-serializing keeps the opt-in.
        let back = yaml_serde::to_string(&p).unwrap();
        let reparsed = Project::from_yaml_str(&back).unwrap();
        assert!(reparsed.session.raw_output_log);
    }

    /// Read cost is what `is_remote` gates: a local board can be listed on a
    /// render cadence, a remote one must be cached. Pin the classification so a
    /// new backend cannot silently default into "cheap".
    #[test]
    fn is_remote_marks_every_network_backend_and_only_those() {
        assert!(!IssueTrackerBackend::FileSystem.is_remote());
        assert!(IssueTrackerBackend::Github.is_remote());
        assert!(IssueTrackerBackend::Jira.is_remote());
        assert!(IssueTrackerBackend::Linear.is_remote());
    }

    #[test]
    fn issue_tracker_parses_github_backend() {
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n",
        );
        assert_eq!(p.issue_tracker.backend, IssueTrackerBackend::Github);
        assert_eq!(
            p.issue_tracker.github.as_ref().unwrap().repo,
            "owner/repo"
        );
        p.issue_tracker.validate().unwrap();
    }

    #[test]
    fn issue_tracker_github_requires_repo() {
        // Backend selected but no github block at all.
        let p = project_with_issue_tracker_yaml("issue_tracker:\n  backend: github\n");
        let err = p.issue_tracker.validate().expect_err("repo missing");
        let msg = err.to_string();
        assert!(msg.contains("issue_tracker.github.repo"), "err was: {msg}");

        // Empty repo string is treated the same as missing.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: github\n  github:\n    repo: ''\n",
        );
        let err = p.issue_tracker.validate().expect_err("repo empty");
        assert!(
            err.to_string().contains("issue_tracker.github.repo"),
            "err was: {err}"
        );
    }

    #[test]
    fn issue_tracker_github_malformed_repo_errors_name_the_field() {
        for bad in ["not-a-slug", "owner/repo/extra", "owner/", "/repo", "a b/c"] {
            let p = project_with_issue_tracker_yaml(&format!(
                "issue_tracker:\n  backend: github\n  github:\n    repo: '{bad}'\n"
            ));
            let err = p
                .issue_tracker
                .validate()
                .expect_err(&format!("`{bad}` should be rejected"));
            assert!(
                err.to_string().contains("issue_tracker.github.repo"),
                "`{bad}` err was: {err}"
            );
        }
    }

    #[test]
    fn issue_tracker_jira_and_linear_stubs_validate_selectors() {
        // Selector present → validate ok (resolution unimplemented is a
        // separate, store-layer concern).
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: jira\n  jira:\n    project: PROJ\n",
        );
        p.issue_tracker.validate().unwrap();

        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n",
        );
        p.issue_tracker.validate().unwrap();

        // Missing selector names the field.
        let p = project_with_issue_tracker_yaml("issue_tracker:\n  backend: jira\n");
        assert!(p
            .issue_tracker
            .validate()
            .expect_err("jira selector required")
            .to_string()
            .contains("issue_tracker.jira.project"));

        let p = project_with_issue_tracker_yaml("issue_tracker:\n  backend: linear\n");
        assert!(p
            .issue_tracker
            .validate()
            .expect_err("linear selector required")
            .to_string()
            .contains("issue_tracker.linear.team"));
    }

    #[test]
    fn issue_tracker_file_system_ignores_staged_connection_blocks() {
        // A `github:` block staged alongside `backend: file_system` is not
        // validated and does not block resolution — and it round-trips.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: file_system\n  github:\n    repo: owner/repo\n",
        );
        p.issue_tracker.validate().unwrap();
        assert_eq!(
            p.issue_tracker.github.as_ref().unwrap().repo,
            "owner/repo"
        );
    }

    #[test]
    fn linear_parses_every_filter() {
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n    \
             project: \"Shelbi\"\n    label: shelbi\n    assignee: me\n",
        );
        p.issue_tracker.validate().unwrap();
        let l = p.issue_tracker.linear.as_ref().unwrap();
        assert_eq!(l.team_ref(), Some("ENG"));
        assert_eq!(l.project_ref(), Some("Shelbi"));
        assert_eq!(l.label_ref(), Some("shelbi"));
        assert_eq!(l.assignee_ref(), Some("me"));
    }

    #[test]
    fn linear_team_only_block_still_parses_and_round_trips_without_filters() {
        // The original stub shape: `team` alone, no optional filters.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: linear\n  linear:\n    team: ENG\n",
        );
        p.issue_tracker.validate().unwrap();
        let l = p.issue_tracker.linear.clone().unwrap();
        assert_eq!(l, LinearConnection::for_team("ENG"));
        assert_eq!((l.project_ref(), l.label_ref(), l.assignee_ref()), (None, None, None));
        // Unset filters stay off the wire.
        let yaml = yaml_serde::to_string(&p.issue_tracker).unwrap();
        assert!(!yaml.contains("project") && !yaml.contains("assignee"), "{yaml}");
    }

    #[test]
    fn linear_blank_team_or_filters_count_as_unset() {
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: linear\n  linear:\n    team: \"  \"\n    label: \"\"\n",
        );
        let err = p.issue_tracker.validate().expect_err("blank team").to_string();
        assert!(err.contains("issue_tracker.linear.team"), "{err}");
        assert_eq!(p.issue_tracker.linear.as_ref().unwrap().label_ref(), None);
    }

    #[test]
    fn github_and_linear_blocks_together_are_an_error_naming_the_stray_block() {
        let both = "  github:\n    repo: owner/repo\n  linear:\n    team: ENG\n";
        for (backend, stray) in [("github", "`linear:`"), ("linear", "`github:`")] {
            let p = project_with_issue_tracker_yaml(&format!(
                "issue_tracker:\n  backend: {backend}\n{both}"
            ));
            let err = p.issue_tracker.validate().expect_err("two trackers").to_string();
            assert!(err.contains(&format!("remove {stray}")), "{backend}: {err}");
            assert!(err.contains("only one"), "{err}");
        }
        // file_system may stage one block, never two.
        let p = project_with_issue_tracker_yaml(&format!(
            "issue_tracker:\n  backend: file_system\n{both}"
        ));
        let err = p.issue_tracker.validate().expect_err("two staged").to_string();
        assert!(err.contains("remove `github:` and `linear:`"), "{err}");
    }

    #[test]
    fn a_lone_block_for_another_tracker_is_stray() {
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: linear\n  github:\n    repo: owner/repo\n",
        );
        let err = p.issue_tracker.validate().expect_err("stray github").to_string();
        assert!(err.contains("issue_tracker.github is set but the backend is `linear`"), "{err}");

        // file_system keeps a staged linear block, like a staged github block.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: file_system\n  linear:\n    team: ENG\n",
        );
        p.issue_tracker.validate().unwrap();
    }

    #[test]
    fn issue_tracker_round_trips_without_dropping_fields() {
        // parse → serialize → parse must preserve backend + every connection
        // block, including one staged for a non-selected backend.
        let src = IssueTrackerConfig {
            backend: IssueTrackerBackend::Github,
            github: Some(GithubConnection {
                repo: "owner/repo".into(),
                rules: Vec::new(),
            }),
            jira: Some(JiraConnection {
                project: "PROJ".into(),
            }),
            linear: Some(LinearConnection {
                team: "ENG".into(),
                project: Some("Shelbi".into()),
                label: Some("shelbi".into()),
                assignee: Some("me".into()),
                rules: Vec::new(),
            }),
            refresh_secs: Some(45),
            budget: BudgetConfig {
                graphql_high: Some(3_000),
                slow_refresh_secs: Some(90),
                rest_reserve: Some(150),
                ..Default::default()
            },
            agent_rules: AgentRules { require_review: true, assigned_only: false },
        };
        let yaml = yaml_serde::to_string(&src).unwrap();
        let back: IssueTrackerConfig = yaml_serde::from_str(&yaml).unwrap();
        assert_eq!(src, back);
    }

    #[test]
    fn agent_rules_default_to_todays_behavior_and_round_trip() {
        // A block without `agent_rules:` is today's behavior: Zen may promote,
        // and only the user's own issues start. It stays off the wire.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n",
        );
        let rules = p.issue_tracker.agent_rules;
        assert!(!rules.require_review);
        assert!(rules.assigned_only);
        assert!(rules.is_default());
        let back = yaml_serde::to_string(&p).unwrap();
        assert!(!back.contains("agent_rules"), "got: {back}");

        // Each rule changed on its own writes only that key, and reads back.
        for (rules, key) in [
            (AgentRules { require_review: true, assigned_only: true }, "require_review: true"),
            (AgentRules { require_review: false, assigned_only: false }, "assigned_only: false"),
        ] {
            let cfg = IssueTrackerConfig { agent_rules: rules, ..p.issue_tracker.clone() };
            let yaml = yaml_serde::to_string(&cfg).unwrap();
            assert!(yaml.contains(key), "{yaml}");
            let other = if key.starts_with("require") { "assigned_only" } else { "require_review" };
            assert!(!yaml.contains(other), "only the changed rule is written: {yaml}");
            let back: IssueTrackerConfig = yaml_serde::from_str(&yaml).unwrap();
            assert_eq!(back.agent_rules, rules);
        }

        // A hand-written partial block keeps the other rule's default.
        let p = project_with_issue_tracker_yaml(
            "issue_tracker:\n  backend: github\n  github:\n    repo: owner/repo\n  agent_rules:\n    require_review: true\n",
        );
        assert_eq!(p.issue_tracker.agent_rules, AgentRules { require_review: true, assigned_only: true });
    }

    #[test]
    fn refresh_interval_folds_absent_and_zero_to_the_default() {
        // Absent ⇒ default; an explicit positive value wins; a 0 (a typo that
        // would otherwise spin the daemon tick) folds back to the default.
        let mut cfg = IssueTrackerConfig::default();
        assert_eq!(cfg.refresh_secs, None, "default leaves it unset");
        assert_eq!(cfg.refresh_interval_secs(), DEFAULT_ISSUE_REFRESH_SECS);
        cfg.refresh_secs = Some(90);
        assert_eq!(cfg.refresh_interval_secs(), 90);
        cfg.refresh_secs = Some(0);
        assert_eq!(cfg.refresh_interval_secs(), DEFAULT_ISSUE_REFRESH_SECS);
        // Linear has its own (slower) default; an explicit value still wins.
        cfg.backend = IssueTrackerBackend::Linear;
        assert_eq!(cfg.refresh_interval_secs(), DEFAULT_LINEAR_REFRESH_SECS);
        cfg.refresh_secs = Some(45);
        assert_eq!(cfg.refresh_interval_secs(), 45);
    }

    #[test]
    fn refresh_secs_absent_keeps_the_block_default_and_elided() {
        // Adding refresh_secs must not disturb the "absent block stays absent"
        // contract: a config with only a backend set (no refresh_secs) is still
        // is_default() when it is the file_system default, and a parsed config
        // that omits refresh_secs never materializes a non-None value that would
        // flip is_default().
        let parsed: IssueTrackerConfig = yaml_serde::from_str("backend: file_system").unwrap();
        assert!(
            parsed.is_default(),
            "an explicit file_system backend with no refresh_secs is still the default"
        );
        assert_eq!(parsed.refresh_secs, None);
    }

    #[test]
    fn the_awareness_system_is_the_default_and_round_trips_both_ways() {
        let base = "\
name: p
repo: r
machines:
  - { name: hub, kind: local, work_dir: /tmp }
orchestrator: { runner: claude }
agent_runners:
  claude: { command: claude, flags: [] }
";
        let plain = Project::from_yaml_str(base).unwrap();
        assert_eq!(plain.orchestrator.awareness, AwarenessMode::Awareness, "no key is the awareness system");
        assert!(AwarenessMode::Awareness.is_default());
        let wire = yaml_serde::to_string(&plain).unwrap();
        assert!(!wire.contains("awareness"), "the default is elided: {wire}");
        let back = Project::from_yaml_str(&wire).unwrap();
        assert_eq!(back.orchestrator.awareness, AwarenessMode::Awareness);

        let mut heartbeat = plain.clone();
        heartbeat.orchestrator.awareness = AwarenessMode::Heartbeat;
        let wire = yaml_serde::to_string(&heartbeat).unwrap();
        assert!(wire.contains("awareness: heartbeat"), "the heartbeat is written: {wire}");
        let back = Project::from_yaml_str(&wire).unwrap();
        assert_eq!(back.orchestrator.awareness, AwarenessMode::Heartbeat, "and survives a reload");

        // An explicit `awareness: awareness` still reads, and drops on the next write.
        let explicit = base.replace("{ runner: claude }", "{ runner: claude, awareness: awareness }");
        let p = Project::from_yaml_str(&explicit).unwrap();
        assert_eq!(p.orchestrator.awareness, AwarenessMode::Awareness);
        assert!(!yaml_serde::to_string(&p).unwrap().contains("awareness"));
    }

    #[test]
    fn a_runner_with_no_awareness_delivery_runs_the_heartbeat() {
        let yaml = |command: &str, awareness: &str| {
            format!(
                "name: p\nrepo: r\nmachines:\n  - {{ name: hub, kind: local, work_dir: /tmp }}\n\
                 orchestrator: {{ runner: orch{awareness} }}\n\
                 agent_runners:\n  orch: {{ command: {command}, flags: [] }}\n"
            )
        };
        for (command, kind, delivers) in [
            ("claude", RunnerKind::Claude, true),
            ("codex", RunnerKind::Codex, true),
            ("opencode", RunnerKind::OpenCode, true),
            ("grok", RunnerKind::Grok, true),
            ("agy", RunnerKind::Antigravity, false),
            ("pi", RunnerKind::Pi, false),
            ("my-agent", RunnerKind::Generic, false),
        ] {
            assert_eq!(kind.delivers_awareness(), delivers, "{command}");
            let unset = Project::from_yaml_str(&yaml(command, "")).unwrap();
            assert_eq!(unset.orchestrator_runner_kind(), kind, "{command}");
            assert_eq!(unset.orchestrator.awareness, AwarenessMode::Awareness, "{command}: configured");
            let expected = if delivers { AwarenessMode::Awareness } else { AwarenessMode::Heartbeat };
            assert_eq!(unset.orchestrator_awareness(), expected, "{command}: unset");
            let explicit = Project::from_yaml_str(&yaml(command, ", awareness: awareness")).unwrap();
            assert_eq!(explicit.orchestrator_awareness(), expected, "{command}: awareness");
            let v1 = Project::from_yaml_str(&yaml(command, ", awareness: heartbeat")).unwrap();
            assert_eq!(v1.orchestrator_awareness(), AwarenessMode::Heartbeat, "{command}: heartbeat");
        }

        // An `integration:` override decides, as it does for the launch.
        let wrapped = yaml("my-wrapper", "").replace("flags: [] }", "flags: [], integration: claude }");
        assert_eq!(Project::from_yaml_str(&wrapped).unwrap().orchestrator_awareness(), AwarenessMode::Awareness);
    }
}
