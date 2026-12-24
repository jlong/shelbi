//! The runner-agnostic **agent manifest** (`agents/<name>/agent.yaml`) and the
//! resolution chains that turn it — plus the consuming project's config — into
//! a concrete *(runner kind, model, reasoning effort, permission mode)* for a
//! dispatch.
//!
//! An agent (a role: a system prompt + skill set) declares its *recommended*
//! runner and per-runner model/effort here; the consuming project *overrides*
//! those recommendations. The asymmetry is deliberate and lives in the field
//! names: the agent side says `preferred_runner` (a recommendation), the
//! project side says `runner` (authoritative). See
//! `Plans/agent-manifest-model-configuration` in the Shelbi ContextStore space.
//!
//! This module holds only the *pure* pieces — the manifest shape, the
//! low/medium/high/max effort scale, the permission-mode clamp, and the two
//! precedence chains (runner kind; model/effort). Loading `agent.yaml` off disk
//! is `shelbi_state`'s job; turning the resolved model/effort into launch flags
//! is the runner adapter's (`shelbi_agent::RunnerAdapter`) — the same seam that
//! already owns `--permission-mode` / `--continue`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::{Project, RunnerKind, IssueLaunchConfig};

/// A coarse reasoning-effort dial that travels *with* a runner kind inside a
/// [`RunnerManifestConfig`]. Greenfield: there is no shared ordinal scale on the
/// wire — each adapter maps this to its runner's native knob (Claude `--effort`,
/// Codex `model_reasoning_effort`), so `Max` can land on the closest supported
/// tier where a runner has no exact match.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Max,
}

impl ReasoningEffort {
    /// The canonical lowercase token — matches the YAML wire form.
    pub fn as_str(self) -> &'static str {
        match self {
            ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High => "high",
            ReasoningEffort::Max => "max",
        }
    }
}

/// One runner kind's slice of an [`AgentManifest`]: the `model` and
/// `reasoning_effort` the agent *recommends* when it runs on that kind. Both are
/// optional and resolve field-by-field (a project may override just the model
/// and let effort fall through to this block).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunnerManifestConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
}

/// Compatibility hints an install/dispatch flow can enforce. Advisory in this
/// milestone (a uniform fleet is assumed — see the plan's §8); retained on the
/// wire so a future marketplace `shelbi agent add` can reject an incompatible
/// host up front.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRequires {
    /// Which runner kinds this agent can actually run on.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runner_kinds: Vec<RunnerKind>,
    /// A semver range the host `shelbi` must satisfy (e.g. `">=0.8"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelbi: Option<String>,
}

/// The runner-agnostic agent manifest parsed from `agents/<name>/agent.yaml`.
///
/// Multi-runner-first: `runners` is a per-kind map and `preferred_runner` names
/// which block is the default. Every value is a *recommendation* the consuming
/// project can override (see [`resolve_agent_launch`]). A missing manifest is
/// non-fatal — dispatch falls back to `Workspace.runner` — so every field but
/// `name` tolerates omission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentManifest {
    /// Package identity (stable across installs), independent of the install
    /// directory. The directory name remains how a *project* addresses the
    /// agent; `name` is how a *marketplace* would.
    pub name: String,
    /// Manifest version (semver). Advisory in this milestone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Human/marketplace-facing description. When present it is the preferred
    /// display label for the agent (falling back to the directory name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Which runner *kind* the agent recommends by default — names the default
    /// entry in `runners`. A recommendation only: the project decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_runner: Option<RunnerKind>,
    /// Per-runner-kind model/effort recommendations. Keyed by the canonical
    /// [`RunnerKind`] (`claude` / `codex` / `generic`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub runners: BTreeMap<RunnerKind, RunnerManifestConfig>,
    /// The permission posture the agent *requests* as a launch mode. Clamped to
    /// an explicit project ceiling and never escalated (see
    /// [`clamp_permission_mode`]). Optional and opt-in: an agent that omits it
    /// inherits the project ceiling (or, when that is unset too, defers to the
    /// user's own `permissions.defaultMode`).
    ///
    /// This is a *launch mode*, not a no-edit switch: `read-only` maps to
    /// claude's `default`, **not** `plan`, so it never disables tool use. To
    /// forbid edits, use a `permissions.deny` block on
    /// `Edit`/`Write`/`NotebookEdit` in the agent's `settings.json` instead —
    /// claude enforces that without blocking the read/exec tools an agent needs
    /// to do its job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions_mode: Option<String>,
    /// Compatibility hints (advisory this milestone).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<AgentRequires>,
}

impl AgentManifest {
    /// Parse a manifest from an `agent.yaml` string. The parsed manifest is
    /// [`validate`](Self::validate)d before it is returned, so a syntactically
    /// valid but semantically broken manifest (empty `name`, a
    /// `preferred_runner` the agent's own `requires.runner_kinds` excludes) is
    /// a hard error with a clear message rather than a silent
    /// wrong-runner/model dispatch.
    pub fn from_yaml_str(s: &str) -> crate::Result<Self> {
        let manifest: Self = yaml_serde::from_str(s)?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Semantic validation beyond serde's shape check. Returns a clear,
    /// actionable error (`crate::Error::Other`) for each way a manifest can be
    /// well-formed YAML yet wrong:
    ///
    /// - **empty `name`** — the manifest must carry a package identity; a blank
    ///   one would make the agent unaddressable in a marketplace and reads as a
    ///   copy/paste slip.
    /// - **`preferred_runner` the agent can't run** — when the manifest both
    ///   names a `preferred_runner` and declares `requires.runner_kinds`, the
    ///   preferred kind must appear in that compatibility list; recommending a
    ///   default the agent itself says it can't run is a contradiction the
    ///   resolver would otherwise honor blindly.
    pub fn validate(&self) -> crate::Result<()> {
        if self.name.trim().is_empty() {
            return Err(crate::Error::Other(
                "agent.yaml `name` must not be empty".to_string(),
            ));
        }
        if let (Some(preferred), Some(requires)) = (self.preferred_runner, &self.requires) {
            if !requires.runner_kinds.is_empty() && !requires.runner_kinds.contains(&preferred) {
                let allowed = requires
                    .runner_kinds
                    .iter()
                    .map(|k| k.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(crate::Error::Other(format!(
                    "agent.yaml `preferred_runner: {}` is not in `requires.runner_kinds` [{}] \
                     for agent `{}`",
                    preferred.as_str(),
                    allowed,
                    self.name,
                )));
            }
        }
        Ok(())
    }

    /// The preferred display label: the manifest `description` when set. The
    /// caller falls back to the directory name when this is `None` (the
    /// manifest is optional under the additive migration).
    pub fn display_label(&self) -> Option<&str> {
        self.description.as_deref()
    }
}

/// A permission mode expressed as a rank on a single tightest→loosest axis, so
/// two vocabularies compare cleanly: the plan's generic names (`auto-edit`,
/// `full-access`) and the Claude/shelbi names shelbi already emits (`plan`,
/// `default`, `auto`/`acceptEdits`, `bypassPermissions`). Higher rank = looser
/// (more capability). An unrecognized string ranks as `default` so a typo can
/// never silently *widen* the ceiling.
///
/// `read-only` is deliberately **not** ranked alongside `plan` any more: a
/// no-edit posture is no longer a launch mode (it maps to `default` as a
/// launch flag — see [`permission_flag_value`]) but a `permissions.deny` block
/// on `Edit`/`Write`/`NotebookEdit` in the agent's `settings.json`, which
/// Claude actually enforces. As a launch posture `read-only` therefore behaves
/// like `default`, so it ranks there.
fn permission_rank(mode: &str) -> u8 {
    known_permission_rank(mode).unwrap_or(1)
}

/// A permission mode's rank on the tightest→loosest axis: 0 `plan`,
/// 1 `default` (and `read-only`), 2 `auto`/`acceptEdits`, 3
/// `bypassPermissions`, with their aliases. An unrecognized mode ranks as
/// `default`, so a typo never widens anything. A runner adapter that maps
/// the ceiling onto its own rules (OpenCode) reads it from here.
pub fn permission_mode_rank(mode: &str) -> u8 {
    permission_rank(mode)
}

/// [`permission_rank`] for a mode Shelbi recognizes, `None` otherwise.
fn known_permission_rank(mode: &str) -> Option<u8> {
    Some(match mode.trim() {
        "plan" => 0,
        // `read-only`/`readonly` launch as `default` (their no-edit intent is
        // enforced by a deny block, not by disabling all tool use), so they
        // rank with `default` rather than with `plan`.
        "read-only" | "readonly" | "default" => 1,
        "auto" | "auto-edit" | "acceptEdits" | "acceptedits" => 2,
        "full-access" | "full" | "bypassPermissions" | "bypass" => 3,
        _ => return None,
    })
}

/// Whether `mode` is a `permissions_mode` value Shelbi understands: one of
/// [`PERMISSION_MODES`] or an alias of one (`read-only`, `full-access`, …).
/// Anything else would silently launch as `default`.
pub fn is_known_permission_mode(mode: &str) -> bool {
    known_permission_rank(mode).is_some()
}

/// The `permissions_mode` values a settings picker offers, tightest first:
/// the launch modes Shelbi passes to the runner as-is. Aliases
/// ([`is_known_permission_mode`]) stay valid in a hand-edited file.
pub const PERMISSION_MODES: &[&str] = &[
    "plan",
    "default",
    "auto",
    "acceptEdits",
    "bypassPermissions",
];

/// The [`ReasoningEffort`] levels `kind` can take, lowest first. Claude and
/// Codex take the whole scale (the adapter maps `max` to Codex's `xhigh`).
/// OpenCode takes any of them as the model's same-named variant, but only
/// where the chosen model reports that variant
/// ([`crate::efforts_for_variants`]), so its pickers narrow this to the
/// model's. A generic runner has no effort knob.
pub fn reasoning_efforts(kind: RunnerKind) -> &'static [ReasoningEffort] {
    match kind {
        RunnerKind::Claude
        | RunnerKind::Codex
        | RunnerKind::OpenCode
        | RunnerKind::Grok
        | RunnerKind::Antigravity
        | RunnerKind::Pi => &[
            ReasoningEffort::Low,
            ReasoningEffort::Medium,
            ReasoningEffort::High,
            ReasoningEffort::Max,
        ],
        RunnerKind::Generic => &[],
    }
}

/// `kind` takes a model Shelbi can set: every runner but a generic one.
/// OpenCode's `provider/model` ids depend on the user's providers, so it
/// takes one with no fixed [`model_suggestions`].
pub fn takes_model(kind: RunnerKind) -> bool {
    !matches!(kind, RunnerKind::Generic)
}

/// Shelbi can read the conversations `kind` saves, so a session taking over from
/// one on it needs no handoff. The adapters are in
/// `shelbi_orchestrator::session_history`.
pub fn conversation_readable(kind: RunnerKind) -> bool {
    matches!(kind, RunnerKind::Claude | RunnerKind::Codex | RunnerKind::OpenCode)
}

/// Suggested `runners.<kind>.model` values for a settings picker. A model is
/// free text passed to the runner's `--model`, so these are suggestions, not
/// a whitelist. OpenCode takes a `provider/model` id that depends on the
/// providers the user configured, so it has no fixed suggestions; a generic
/// runner takes no model Shelbi can drive.
pub fn model_suggestions(kind: RunnerKind) -> &'static [&'static str] {
    match kind {
        RunnerKind::Claude => &["opus", "sonnet", "haiku"],
        RunnerKind::Codex => &["gpt-5", "gpt-5-codex"],
        RunnerKind::OpenCode
        | RunnerKind::Grok
        | RunnerKind::Antigravity
        | RunnerKind::Pi
        | RunnerKind::Generic => &[],
    }
}

/// Translate a resolved (canonical) permission mode into the value shelbi hands
/// to the runner adapter. The two generic aliases the plan uses map onto the
/// Claude modes shelbi actually launches with; everything shelbi already emits
/// (`auto`, `default`, `plan`, `acceptEdits`, `bypassPermissions`) passes
/// through untouched so existing behavior is byte-for-byte preserved.
///
/// `read-only` maps to `default`, **not** `plan`: Claude's plan mode is "take
/// no action, write a plan, ask the human to approve it", which disables all
/// tool use — so an agent that must actually run install/build/serve commands
/// (the review loader) could never do its job. A no-edit posture belongs in a
/// `permissions.deny` block on `Edit`/`Write`/`NotebookEdit`, which Claude
/// enforces without blocking read/exec tools; as a *launch* mode `read-only`
/// therefore imposes nothing beyond claude's baseline.
fn permission_flag_value(mode: &str) -> String {
    match mode.trim() {
        "read-only" | "readonly" => "default".to_string(),
        "full-access" | "full" => "bypassPermissions".to_string(),
        other => other.to_string(),
    }
}

/// Resolve the effective permission mode as a **ceiling clamp**: unlike model
/// (taste), permissions is a security boundary, so an explicit project ceiling
/// always wins the *loosen* direction. The agent may request equal-or-tighter
/// and gets it; a request looser than the ceiling is clamped down to the
/// ceiling, never granted.
///
/// Both inputs are `Option`, and **`None` means "not configured"**, which is
/// distinct from any concrete mode:
///
/// - `ceiling = None`, `request = None` → `None`: nothing is configured
///   anywhere, so shelbi passes no flag and the launched agent runs under the
///   user's own `permissions.defaultMode`.
/// - `ceiling = None`, `request = Some(req)` → the agent's own request,
///   unclamped (no project ceiling exists to clamp against). An agent that
///   sets a posture is opting in; with no ceiling there is nothing to lower it
///   to.
/// - `ceiling = Some(c)`, `request = None` → the project ceiling verbatim.
/// - `ceiling = Some(c)`, `request = Some(req)` → the request when it is
///   equal-or-tighter than the ceiling, otherwise the ceiling.
///
/// A returned `Some` is already the runner-flag value; the launcher treats
/// both `None` and `Some("default")` as "pass nothing" (see
/// [`crate::with_permission_mode`]).
pub fn clamp_permission_mode(ceiling: Option<&str>, request: Option<&str>) -> Option<String> {
    match (ceiling, request) {
        (None, None) => None,
        (None, Some(req)) => Some(permission_flag_value(req)),
        (Some(c), None) => Some(permission_flag_value(c)),
        (Some(c), Some(req)) => {
            if permission_rank(req) <= permission_rank(c) {
                Some(permission_flag_value(req))
            } else {
                Some(permission_flag_value(c))
            }
        }
    }
}

/// The outcome of the two resolution chains for one dispatch: which runner
/// *kind* the agent runs on, the `model`/`effort` values for that kind, and the
/// clamped permission mode. Turning `kind` into a concrete [`AgentRunnerSpec`]
/// and `model`/`effort` into launch flags is the caller's job (it needs the
/// runner fleet and the adapter) — this struct is the pure decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedAgentLaunch {
    pub kind: RunnerKind,
    pub model: Option<String>,
    pub effort: Option<ReasoningEffort>,
    /// The clamped permission mode, or `None` when nothing was configured
    /// anywhere and shelbi should pass no `--permission-mode` (deferring to the
    /// user's own `permissions.defaultMode`). See [`clamp_permission_mode`].
    pub permission_mode: Option<String>,
}

/// Resolve runner kind + model + effort + permission mode for `agent_name`,
/// honoring the full precedence chain from the plan (§4). `manifest` is the
/// agent's parsed `agent.yaml`, or `None` when it ships none. `task_override`
/// is the per-task/per-status override (task frontmatter `launch:`), or `None`
/// when the task sets none — passing `None` resolves byte-identically to the
/// project/manifest chain alone.
///
/// **Runner kind** (highest→lowest): task/status `launch.runner` → project
/// `agents.<name>.runner` → `agent.yaml` `preferred_runner` → built-in default
/// (Claude).
///
/// **Model / effort** (highest→lowest, each field independent): task/status
/// `launch.{model,effort}` → project top-level
/// `runners.<kind>.{model,reasoning_effort}` → `agent.yaml`
/// `runners.<kind>.{model,reasoning_effort}` → built-in default (none). The
/// `<kind>` these resolve against is the runner kind resolved above, so a
/// task-level `launch.runner` also redirects which `runners.<kind>` block the
/// model/effort chains read.
///
/// **Permission mode**: a ceiling clamp, never an escalation. The request is
/// the task/status `launch.permission_mode` (winning over the manifest's
/// `permissions_mode`), and the project ceiling
/// (`workspace_permissions_mode`) clamps it downward (see
/// [`clamp_permission_mode`]) — a task override can only tighten, never widen.
/// When neither a request nor a project ceiling is set, the resolved mode is
/// `None`: shelbi passes no `--permission-mode` and the agent runs under the
/// user's own `permissions.defaultMode`.
pub fn resolve_agent_launch(
    project: &Project,
    agent_name: &str,
    manifest: Option<&AgentManifest>,
    task_override: Option<&IssueLaunchConfig>,
) -> ResolvedAgentLaunch {
    // --- runner kind chain -------------------------------------------------
    // task/status override sits at the top; the rest of the chain is
    // unchanged, so a `None` override falls straight through to it.
    let kind = task_override
        .and_then(|o| o.runner)
        .or_else(|| project.agents.get(agent_name).and_then(|a| a.runner))
        .or_else(|| manifest.and_then(|m| m.preferred_runner))
        .unwrap_or(RunnerKind::Claude);

    // --- model / effort chains (field-independent) -------------------------
    // The task override wins over the project's and manifest's per-kind blocks
    // for the resolved kind.
    let project_runner = project.runners.get(&kind);
    let manifest_runner = manifest.and_then(|m| m.runners.get(&kind));

    let model = task_override
        .and_then(|o| o.model.clone())
        .or_else(|| project_runner.and_then(|r| r.model.clone()))
        .or_else(|| manifest_runner.and_then(|r| r.model.clone()));
    let effort = task_override
        .and_then(|o| o.effort)
        .or_else(|| project_runner.and_then(|r| r.reasoning_effort))
        .or_else(|| manifest_runner.and_then(|r| r.reasoning_effort));

    // --- permission mode: project ceiling clamps the request down ----------
    // The task override's request wins over the manifest's, but both are only
    // ever *requests* — the project ceiling clamps either one down, so a task
    // can never escalate above it.
    let permission_request = task_override
        .and_then(|o| o.permission_mode.as_deref())
        .or_else(|| manifest.and_then(|m| m.permissions_mode.as_deref()));
    let permission_mode = clamp_permission_mode(
        project.workspace_permissions_mode.as_deref(),
        permission_request,
    );

    ResolvedAgentLaunch {
        kind,
        model,
        effort,
        permission_mode,
    }
}

/// The model the orchestrator launches with: the project's
/// `runners.<kind>.model`, else `agents/orchestrator/agent.yaml`'s
/// `runners.<kind>.model`, where `<kind>` is the kind of the runner
/// `orchestrator.runner` names (the orchestrator always launches on that
/// runner: unlike a dispatched agent, it has no runner-kind chain). `None`
/// when neither sets one, and then the launch passes no model at all. A
/// model the running session was switched onto
/// ([`OrchestratorSpec::session_model`](crate::OrchestratorSpec::session_model))
/// wins over both.
pub fn orchestrator_model(project: &Project, manifest: Option<&AgentManifest>) -> Option<String> {
    let kind = RunnerKind::detect(project.runner(&project.orchestrator.runner)?);
    if let Some(model) = &project.orchestrator.session_model {
        return Some(model.clone());
    }
    project
        .runners
        .get(&kind)
        .and_then(|r| r.model.clone())
        .or_else(|| manifest.and_then(|m| m.runners.get(&kind)).and_then(|r| r.model.clone()))
}

/// The reasoning effort the orchestrator launches with: the project's
/// `runners.<kind>.reasoning_effort`, else `agents/orchestrator/agent.yaml`'s
/// `runners.<kind>.reasoning_effort`, where `<kind>` is the kind of the runner
/// `orchestrator.runner` names. `None` when neither sets one.
pub fn orchestrator_reasoning_effort(
    project: &Project,
    manifest: Option<&AgentManifest>,
) -> Option<ReasoningEffort> {
    let kind = RunnerKind::detect(project.runner(&project.orchestrator.runner)?);
    project
        .runners
        .get(&kind)
        .and_then(|r| r.reasoning_effort)
        .or_else(|| {
            manifest
                .and_then(|m| m.runners.get(&kind))
                .and_then(|r| r.reasoning_effort)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{AgentRunnerSpec, ProjectAgentConfig, ProjectRunnerConfig};

    fn manifest_yaml() -> &'static str {
        r#"
name: adversarial-reviewer
version: 1.2.0
description: Adversarial code review before a human sees the branch
preferred_runner: claude
runners:
  claude:
    model: claude-opus-4-8
    reasoning_effort: high
  codex:
    model: gpt-5
    reasoning_effort: high
permissions_mode: read-only
requires:
  runner_kinds: [claude, codex]
  shelbi: ">=0.8"
"#
    }

    #[test]
    fn parses_multi_runner_manifest() {
        let m = AgentManifest::from_yaml_str(manifest_yaml()).unwrap();
        assert_eq!(m.name, "adversarial-reviewer");
        assert_eq!(m.version.as_deref(), Some("1.2.0"));
        assert_eq!(m.preferred_runner, Some(RunnerKind::Claude));
        assert_eq!(
            m.runners.get(&RunnerKind::Claude).unwrap().model.as_deref(),
            Some("claude-opus-4-8")
        );
        assert_eq!(
            m.runners.get(&RunnerKind::Codex).unwrap().reasoning_effort,
            Some(ReasoningEffort::High)
        );
        assert_eq!(m.permissions_mode.as_deref(), Some("read-only"));
        let req = m.requires.unwrap();
        assert_eq!(req.runner_kinds, vec![RunnerKind::Claude, RunnerKind::Codex]);
        assert_eq!(req.shelbi.as_deref(), Some(">=0.8"));
    }

    #[test]
    fn manifest_roundtrips_through_yaml() {
        let m = AgentManifest::from_yaml_str(manifest_yaml()).unwrap();
        let s = yaml_serde::to_string(&m).unwrap();
        let back = AgentManifest::from_yaml_str(&s).unwrap();
        assert_eq!(m, back);
    }

    #[test]
    fn minimal_manifest_only_needs_name() {
        let m = AgentManifest::from_yaml_str("name: bare\n").unwrap();
        assert_eq!(m.name, "bare");
        assert!(m.preferred_runner.is_none());
        assert!(m.runners.is_empty());
        assert!(m.permissions_mode.is_none());
    }

    #[test]
    fn validate_rejects_empty_name_and_incompatible_preferred_runner() {
        // Empty name → rejected at parse time.
        let err = AgentManifest::from_yaml_str("name: \"\"\n").unwrap_err();
        assert!(err.to_string().contains("`name` must not be empty"), "{err}");

        // preferred_runner outside requires.runner_kinds → rejected, and the
        // message names the offending kind and the allowed set.
        let err = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: codex\nrequires:\n  runner_kinds: [claude]\n",
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("preferred_runner: codex"), "{msg}");
        assert!(msg.contains("claude"), "{msg}");

        // preferred_runner IN requires.runner_kinds → accepted.
        assert!(AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: claude\nrequires:\n  runner_kinds: [claude, codex]\n",
        )
        .is_ok());

        // No requires block → preferred_runner is unconstrained.
        assert!(AgentManifest::from_yaml_str("name: r\npreferred_runner: codex\n").is_ok());
    }

    fn base_project() -> Project {
        Project::from_yaml_str(
            r#"
name: proj
repo: /tmp/proj
workspace_permissions_mode: auto
machines:
  - name: local
    kind: local
    work_dir: /tmp/proj
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces: []
"#,
        )
        .unwrap()
    }

    fn spec(command: &str) -> AgentRunnerSpec {
        AgentRunnerSpec {
            command: command.into(),
            flags: Vec::new(),
            prompt_injection: None,
            dialog_signatures: Vec::new(),
            integration: None,
        }
    }

    #[test]
    fn orchestrator_model_is_none_when_nothing_sets_one() {
        // The guard: no model anywhere launches exactly as before.
        let project = base_project();
        assert_eq!(orchestrator_model(&project, None), None);
        let bare = AgentManifest::from_yaml_str("name: orchestrator\npreferred_runner: claude\n").unwrap();
        assert_eq!(orchestrator_model(&project, Some(&bare)), None);
    }

    #[test]
    fn orchestrator_model_reads_the_manifest_under_the_project() {
        let mut project = base_project();
        let m = AgentManifest::from_yaml_str(
            "name: orchestrator\nrunners:\n  claude:\n    model: opus\n  codex:\n    model: gpt-5\n",
        )
        .unwrap();
        assert_eq!(orchestrator_model(&project, Some(&m)).as_deref(), Some("opus"));
        project.runners.insert(
            RunnerKind::Claude,
            ProjectRunnerConfig {
                spec: spec("claude"),
                model: Some("sonnet".into()),
                reasoning_effort: None,
            },
        );
        assert_eq!(orchestrator_model(&project, Some(&m)).as_deref(), Some("sonnet"), "the project's wins");
        // The kind is the orchestrator runner's, not the manifest's preference.
        project.runners.clear();
        project.agent_runners.insert("cx".into(), spec("codex"));
        project.orchestrator.runner = "cx".into();
        assert_eq!(orchestrator_model(&project, Some(&m)).as_deref(), Some("gpt-5"));
    }

    #[test]
    fn kind_falls_through_manifest_preferred_then_default() {
        let project = base_project();
        // No manifest, no project override → built-in Claude default.
        let r = resolve_agent_launch(&project, "review", None, None);
        assert_eq!(r.kind, RunnerKind::Claude);

        // Manifest recommends codex → honored when the project is silent.
        let m = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: codex\nrunners:\n  codex:\n    model: gpt-5\n",
        )
        .unwrap();
        let r = resolve_agent_launch(&project, "review", Some(&m), None);
        assert_eq!(r.kind, RunnerKind::Codex);
        assert_eq!(r.model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn project_agent_runner_overrides_manifest_preferred() {
        let mut project = base_project();
        project
            .agents
            .insert("review".into(), ProjectAgentConfig { runner: Some(RunnerKind::Codex) });
        let m = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: claude\nrunners:\n  codex:\n    model: gpt-5\n  claude:\n    model: claude-opus-4-8\n",
        )
        .unwrap();
        let r = resolve_agent_launch(&project, "review", Some(&m), None);
        // Project pins codex over the manifest's claude preference; the codex
        // block's model + effort travel together with the chosen kind.
        assert_eq!(r.kind, RunnerKind::Codex);
        assert_eq!(r.model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn project_runner_model_is_field_level_authoritative() {
        let mut project = base_project();
        // Project sets a house model on the claude kind but leaves effort unset.
        project.runners.insert(
            RunnerKind::Claude,
            ProjectRunnerConfig {
                spec: AgentRunnerSpec {
                    command: "claude".into(),
                    flags: vec![],
                    prompt_injection: None,
                    dialog_signatures: vec![],
                    integration: None,
                },
                model: Some("claude-sonnet-5".into()),
                reasoning_effort: None,
            },
        );
        let m = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-opus-4-8\n    reasoning_effort: high\n",
        )
        .unwrap();
        let r = resolve_agent_launch(&project, "review", Some(&m), None);
        // Model comes from the project (authoritative); effort falls through to
        // the manifest since the project omitted it.
        assert_eq!(r.model.as_deref(), Some("claude-sonnet-5"));
        assert_eq!(r.effort, Some(ReasoningEffort::High));
    }

    #[test]
    fn permission_mode_clamps_down_never_up() {
        // Ceiling `auto` (rank 2). An agent requesting the tighter `read-only`
        // gets it — and `read-only` now maps to claude's `default` (a no-edit
        // posture is enforced by a deny block, not by plan mode).
        assert_eq!(
            clamp_permission_mode(Some("auto"), Some("read-only")).as_deref(),
            Some("default")
        );
        // An agent requesting the looser `full-access` is clamped to the
        // ceiling, not granted. With `read-only` ceiling → `default` flag.
        assert_eq!(
            clamp_permission_mode(Some("read-only"), Some("full-access")).as_deref(),
            Some("default")
        );
        // Equal request is honored.
        assert_eq!(
            clamp_permission_mode(Some("auto"), Some("auto")).as_deref(),
            Some("auto")
        );
        // No request → the ceiling applies unchanged.
        assert_eq!(
            clamp_permission_mode(Some("auto"), None).as_deref(),
            Some("auto")
        );
        // Claude-vocabulary ceiling passes through untouched.
        assert_eq!(
            clamp_permission_mode(Some("acceptEdits"), Some("bypassPermissions")).as_deref(),
            Some("acceptEdits")
        );
    }

    #[test]
    fn picker_options_are_known_and_per_runner() {
        for mode in PERMISSION_MODES {
            assert!(is_known_permission_mode(mode), "{mode}");
        }
        for alias in ["read-only", "auto-edit", "full-access", " plan "] {
            assert!(is_known_permission_mode(alias), "{alias}");
        }
        assert!(!is_known_permission_mode("yolo"));
        assert!(!is_known_permission_mode(""));
        assert_eq!(model_suggestions(RunnerKind::Claude), &["opus", "sonnet", "haiku"]);
        assert!(!model_suggestions(RunnerKind::Codex).is_empty());
        assert!(model_suggestions(RunnerKind::Generic).is_empty());
        assert_eq!(reasoning_efforts(RunnerKind::Codex).len(), 4);
        assert_eq!(reasoning_efforts(RunnerKind::OpenCode).len(), 4);
        assert!(takes_model(RunnerKind::OpenCode) && !takes_model(RunnerKind::Generic));
        assert!(reasoning_efforts(RunnerKind::Generic).is_empty());
    }

    #[test]
    fn unset_permission_mode_defers() {
        // Nothing configured anywhere → no flag (defer to the user's
        // permissions.defaultMode).
        assert_eq!(clamp_permission_mode(None, None), None);
        // No ceiling but an agent opts into a posture → the agent's request,
        // unclamped (there is no ceiling to lower it to).
        assert_eq!(
            clamp_permission_mode(None, Some("acceptEdits")).as_deref(),
            Some("acceptEdits")
        );
        // `read-only` requested with no ceiling → maps to `default`, never
        // `plan`.
        assert_eq!(
            clamp_permission_mode(None, Some("read-only")).as_deref(),
            Some("default")
        );
    }

    #[test]
    fn read_only_and_plan_no_longer_alias() {
        // `plan` is the genuine, tightest launch mode; `read-only` launches as
        // `default` and its no-edit intent moves to a deny block.
        assert_eq!(permission_rank("plan"), 0);
        assert_eq!(permission_rank("read-only"), permission_rank("default"));
        assert_ne!(permission_rank("read-only"), permission_rank("plan"));
        assert_eq!(permission_flag_value("read-only"), "default");
        assert_eq!(permission_flag_value("plan"), "plan");
    }

    #[test]
    fn task_override_wins_over_project_and_manifest() {
        let mut project = base_project();
        // Project pins review onto codex, with a project-level codex model.
        project.agents.insert(
            "review".into(),
            ProjectAgentConfig {
                runner: Some(RunnerKind::Codex),
            },
        );
        project.runners.insert(
            RunnerKind::Codex,
            ProjectRunnerConfig {
                spec: AgentRunnerSpec {
                    command: "codex".into(),
                    flags: vec![],
                    prompt_injection: None,
                    dialog_signatures: vec![],
                    integration: None,
                },
                model: Some("gpt-5".into()),
                reasoning_effort: Some(ReasoningEffort::Medium),
            },
        );
        // Manifest recommends its own claude block too.
        let m = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-sonnet-5\n    reasoning_effort: low\n",
        )
        .unwrap();

        // Issue override forces claude + a specific model + effort — it sits at
        // the very top of every chain, so it beats both the project's codex pin
        // and the manifest's claude block.
        let over = IssueLaunchConfig {
            runner: Some(RunnerKind::Claude),
            model: Some("claude-opus-4-8".into()),
            effort: Some(ReasoningEffort::High),
            permission_mode: None,
        };
        let r = resolve_agent_launch(&project, "review", Some(&m), Some(&over));
        assert_eq!(r.kind, RunnerKind::Claude);
        assert_eq!(r.model.as_deref(), Some("claude-opus-4-8"));
        assert_eq!(r.effort, Some(ReasoningEffort::High));
    }

    #[test]
    fn task_override_runner_redirects_model_effort_kind() {
        let mut project = base_project();
        // Project has house model/effort for BOTH kinds. The task overrides only
        // the runner kind (to codex) and leaves model/effort unset, so they must
        // resolve against the *codex* block, not claude's.
        for (kind, cmd, model) in [
            (RunnerKind::Claude, "claude", "claude-sonnet-5"),
            (RunnerKind::Codex, "codex", "gpt-5"),
        ] {
            project.runners.insert(
                kind,
                ProjectRunnerConfig {
                    spec: AgentRunnerSpec {
                        command: cmd.into(),
                        flags: vec![],
                        prompt_injection: None,
                        dialog_signatures: vec![],
                        integration: None,
                    },
                    model: Some(model.into()),
                    reasoning_effort: Some(ReasoningEffort::High),
                },
            );
        }
        let over = IssueLaunchConfig {
            runner: Some(RunnerKind::Codex),
            model: None,
            effort: None,
            permission_mode: None,
        };
        let r = resolve_agent_launch(&project, "review", None, Some(&over));
        assert_eq!(r.kind, RunnerKind::Codex);
        // model/effort come from the codex block the override redirected to.
        assert_eq!(r.model.as_deref(), Some("gpt-5"));
        assert_eq!(r.effort, Some(ReasoningEffort::High));
    }

    #[test]
    fn absent_task_override_falls_through_unchanged() {
        // A `None` override must resolve byte-identically to the project /
        // manifest chain alone: same result with and without the tier.
        let mut project = base_project();
        project.agents.insert(
            "review".into(),
            ProjectAgentConfig {
                runner: Some(RunnerKind::Codex),
            },
        );
        let m = AgentManifest::from_yaml_str(
            "name: r\npreferred_runner: claude\nrunners:\n  codex:\n    model: gpt-5\n    reasoning_effort: high\npermissions_mode: read-only\n",
        )
        .unwrap();
        let without = resolve_agent_launch(&project, "review", Some(&m), None);
        let with_empty =
            resolve_agent_launch(&project, "review", Some(&m), Some(&IssueLaunchConfig::default()));
        assert_eq!(without, with_empty);
        assert_eq!(without.kind, RunnerKind::Codex);
        assert_eq!(without.model.as_deref(), Some("gpt-5"));
    }

    #[test]
    fn task_override_permission_request_clamps_to_ceiling() {
        // Project ceiling is `auto` (base_project default). A task requesting the
        // looser `full-access` is clamped down to the ceiling, never escalated.
        let project = base_project();
        assert_eq!(project.workspace_permissions_mode.as_deref(), Some("auto"));
        let escalate = IssueLaunchConfig {
            permission_mode: Some("full-access".into()),
            ..Default::default()
        };
        let r = resolve_agent_launch(&project, "review", None, Some(&escalate));
        assert_eq!(r.permission_mode.as_deref(), Some("auto"));

        // A tighter request (read-only) is honored, mapped to claude's `default`
        // (a no-edit posture is enforced by a deny block, not plan mode).
        let tighten = IssueLaunchConfig {
            permission_mode: Some("read-only".into()),
            ..Default::default()
        };
        let r = resolve_agent_launch(&project, "review", None, Some(&tighten));
        assert_eq!(r.permission_mode.as_deref(), Some("default"));

        // The task request wins over the manifest's: manifest asks read-only but
        // the task asks (and is granted) the equal-to-ceiling `auto`.
        let m = AgentManifest::from_yaml_str("name: r\npermissions_mode: read-only\n").unwrap();
        let task_auto = IssueLaunchConfig {
            permission_mode: Some("auto".into()),
            ..Default::default()
        };
        let r = resolve_agent_launch(&project, "review", Some(&m), Some(&task_auto));
        assert_eq!(r.permission_mode.as_deref(), Some("auto"));
    }

    #[test]
    fn unset_project_ceiling_defers_and_honors_agent_request() {
        // A project with no `workspace_permissions_mode` (the new default).
        let mut project = base_project();
        project.workspace_permissions_mode = None;

        // No agent request either → resolved mode is None (pass no flag).
        let r = resolve_agent_launch(&project, "review", None, None);
        assert_eq!(r.permission_mode, None);

        // An agent that opts into a posture is honored unclamped (no ceiling to
        // lower it to).
        let m = AgentManifest::from_yaml_str("name: r\npermissions_mode: acceptEdits\n").unwrap();
        let r = resolve_agent_launch(&project, "review", Some(&m), None);
        assert_eq!(r.permission_mode.as_deref(), Some("acceptEdits"));
    }
}
