//! Per-project agent workspaces — the `agents/<name>/` layout that
//! ships with every shelbi project.
//!
//! Each agent gets a stable directory name (the *agent name*) that later
//! integrations — the workflow YAML's `agent:` field, the
//! `shelbi agent` CLI, event-log lines — reference. The directory holds
//! the agent's `instructions.md` system prompt plus a `skills/` subdir
//! that the task-dispatch path mounts into `.claude/skills/`.
//!
//! Six agents ship with the binary:
//!
//! - **orchestrator** — the coordinator agent that runs in the
//!   dashboard's right pane. Its bundled prompt is the content
//!   previously embedded as `default_orchestrator.md.template`.
//! - **developer** — the worker agent handed individual tasks. Bundled
//!   prompt lives in `default_developer.md.template`.
//! - **review** — the loader agent for a review workspace: it installs,
//!   builds, and serves a branch so a human can run it, and does not
//!   modify code. Bundled prompt lives in `default_review.md.template`
//!   and it ships a `load-run-detection` skill.
//! - **qa** — verifies a finished change against its acceptance criteria
//!   and reports pass/fail. Bundled prompt in `default_qa.md.template`.
//! - **security** — defensive review of the diff for security issues.
//!   Bundled prompt in `default_security.md.template`.
//! - **adversarial** — tries to refute a change, hunting correctness bugs
//!   and unhandled cases. Bundled prompt in `default_adversarial.md.template`.
//!
//! The qa / security / adversarial trio are specialized *reviewers* that
//! scrutinize a diff — distinct from the `review` loader, which boots a
//! workspace server. Fresh setup materializes all defaults, while init and
//! reload use [`self_heal_default_agents`] so an existing project receives
//! provenance-aware upgrades. User edits to `instructions.md` are preserved
//! on self-heal. Runner-critical orchestrator sections are merged into
//! customized prompts when missing; otherwise a byte-compare against the
//! bundled default decides whether to fire the "you've customized this
//! agent" notice.

use std::fs;
use std::path::{Path, PathBuf};

use shelbi_core::{Error, Result, RunnerKind};

use crate::{
    agents_dir, atomic_write, ensure_dir, project_dir, read_state, update_state,
    DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE, DEFAULT_WORKSPACE_SETTINGS_TEMPLATE,
};

/// Stable identifier of the default orchestrator agent.
pub const ORCHESTRATOR_AGENT: &str = "orchestrator";

/// Stable identifier of the default developer agent.
pub const DEVELOPER_AGENT: &str = "developer";

/// Stable identifier of the default review agent — the loader that
/// prepares a branch on a review workspace so a human can run it. Unlike
/// the developer, it loads-and-serves and does not modify code.
pub const REVIEW_AGENT: &str = "review";

/// Stable identifier of the default QA agent — exercises a finished change
/// against its acceptance criteria and reports pass/fail. Verifies; does
/// not rewrite the feature.
pub const QA_AGENT: &str = "qa";

/// Stable identifier of the default security agent — defensive review of
/// the diff for injection, authz/authn gaps, secrets, unsafe
/// deserialization, path traversal, and supply-chain issues.
pub const SECURITY_AGENT: &str = "security";

/// Stable identifier of the default adversarial agent — tries to refute a
/// change by hunting correctness bugs and unhandled cases, defaulting to
/// skeptical.
pub const ADVERSARIAL_AGENT: &str = "adversarial";

/// Reserved subdirectory name under `agents/` that holds the per-project
/// shared preamble — project-wide context prepended to every agent's
/// `instructions.md` at dispatch time. NOT an agent itself; the
/// [`list_agents`] / `shelbi agent new` paths skip names starting with
/// `_` so this stays out of the agent list.
pub const SHARED_AGENT_DIR: &str = "_shared";

/// File name of the project-wide preamble that gets prepended to every
/// dispatched agent's `instructions.md`. Optional — absent file means
/// agents see their own instructions verbatim.
pub const SHARED_PREAMBLE_FILE: &str = "preamble.md";

/// File name of the orchestrator's one-shot state-transfer file, the one
/// handoff file a project has. It lives in the project's state root
/// (`~/.shelbi/projects/<name>/handoff.md`), is written by the outgoing
/// orchestrator whenever Shelbi stops it (Quit Shelbi, Quit Project,
/// `shelbi quit`, `shelbi reload`, Settings ▸ Restart orchestrator), and is
/// claimed by the launch that starts the next instance, then deleted. Not
/// persistent state: durable orchestrator state lives in `state.json`.
pub const HANDOFF_FILE: &str = "handoff.md";

/// Relative path (from the orchestrator's workdir) where its handoff
/// file lives. The orchestrator's workdir IS `~/.shelbi/projects/<name>/`
/// (see `ensure_dashboard`), so a CWD-relative `handoff.md` is the path the
/// running orchestrator sees in its filesystem.
pub const ORCHESTRATOR_HANDOFF_REL: &str = HANDOFF_FILE;

/// `~/.shelbi/projects/<project>/handoff-carryover.md`: handoff text Shelbi
/// itself writes for the next orchestrator, kept apart from `handoff.md`
/// because the outgoing orchestrator's own handoff request discards and
/// rewrites that file. A runner switch away from Codex puts the events the
/// previous orchestrator never confirmed here; the next launch's claim
/// ([`claim_orchestrator_handoff`]) appends it to the handoff and deletes it.
pub const ORCHESTRATOR_HANDOFF_CARRYOVER_REL: &str = "handoff-carryover.md";

/// Where the handoff lived before it moved to the state root: the request
/// poller and the launch claim used `agents/orchestrator/handoff.md` (claimed
/// as its `.claimed` sibling), and `shelbi status --handoff` read
/// `HANDOFF.md`. Only [`migrate_legacy_orchestrator_handoff`] reads these.
const LEGACY_ORCHESTRATOR_HANDOFF_REL: &str = "agents/orchestrator/handoff.md";
const LEGACY_HANDOFF_MD: &str = "HANDOFF.md";

/// The pre-rename hook-command path prefix a per-agent `settings.json`
/// written by an older shelbi still references (e.g.
/// `.shelbi/hooks/claude.pane-working`). Those scripts were renamed to the
/// runner-neutral `<name>.sh` form (`pane-working.sh`), so a settings file
/// carrying this marker points every hook at a file that no longer exists and
/// Claude Code fails each hook with `No such file or directory`. The current
/// template never emits it, so its presence is an unambiguous stale-shelbi
/// fingerprint — a safe signal to refresh the file to the current default
/// instead of deploying a dead block.
pub const STALE_HOOK_COMMAND_MARKER: &str = ".shelbi/hooks/claude.";

/// Bundled orchestrator `instructions.md` content. Source of truth for
/// both the agent workspace materialize/self-heal path and the legacy
/// `shelbi_orchestrator::DEFAULT_SYSTEM_PROMPT` re-export.
pub const DEFAULT_ORCHESTRATOR_INSTRUCTIONS: &str =
    include_str!("default_orchestrator.md.template");

/// Bundled developer `instructions.md` content.
pub const DEFAULT_DEVELOPER_INSTRUCTIONS: &str = include_str!("default_developer.md.template");

/// Bundled review `instructions.md` content — the loader charter.
pub const DEFAULT_REVIEW_INSTRUCTIONS: &str = include_str!("default_review.md.template");

/// Bundled QA `instructions.md` content — the verify-against-acceptance
/// -criteria charter.
pub const DEFAULT_QA_INSTRUCTIONS: &str = include_str!("default_qa.md.template");

/// Bundled security `instructions.md` content — the defensive-diff-review
/// charter.
pub const DEFAULT_SECURITY_INSTRUCTIONS: &str = include_str!("default_security.md.template");

/// Bundled adversarial `instructions.md` content — the refute-the-change
/// charter.
pub const DEFAULT_ADVERSARIAL_INSTRUCTIONS: &str = include_str!("default_adversarial.md.template");

/// Bundled default `agents/_shared/preamble.md` — the hub-safety rules every
/// agent on a live hub needs (no daemon/session stop from a worker pane, no
/// name-pattern kills, sandbox-root discipline for daemon tests). Scaffolded on
/// project creation; existing projects get it through the config-upgrade pass.
pub const DEFAULT_SHARED_PREAMBLE: &str = include_str!("default_shared_preamble.md.template");

/// Phrases that mark a shared preamble as already carrying the hub-safety
/// rules (case-insensitive). A preamble with none of them predates the shipped
/// default; the config-upgrade sniffer keys on this list, and a drift guard
/// keeps it in sync with [`DEFAULT_SHARED_PREAMBLE`].
pub const HUB_SAFETY_MARKERS: &[&str] = &["hub safety", "pkill"];

/// Outcome of [`scaffold_shared_preamble`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedPreambleOutcome {
    /// The file was missing and has just been written from the bundled default.
    Created,
    /// The file already existed and was left untouched.
    Unchanged,
}

/// Write the default `agents/_shared/preamble.md` when absent, preserving any
/// existing preamble byte-for-byte (the project owns it once it exists). Called
/// wherever a project is created, next to the `pr-template.md` scaffold.
pub fn scaffold_shared_preamble(project: &str) -> Result<SharedPreambleOutcome> {
    let path = agent_shared_preamble_path(project)?;
    if path.exists() {
        return Ok(SharedPreambleOutcome::Unchanged);
    }
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    crate::atomic_write(&path, DEFAULT_SHARED_PREAMBLE.as_bytes())?;
    Ok(SharedPreambleOutcome::Created)
}

/// Bundled body of the review agent's `load-run-detection` skill: the
/// auto-detect heuristics for booting an unknown project on `$PORT`.
/// Kept in the agent (Decision A in the review-workspaces plan) rather
/// than in Rust so per-repo detection stays flexible without schema churn.
pub const DEFAULT_REVIEW_LOAD_RUN_SKILL: &str = include_str!("skills/load_run_detection.SKILL.md");

/// Bundled orchestrator sections that are operational contracts with the
/// runner, not optional style guidance. Customized orchestrator prompts keep
/// their local edits, but `shelbi reload` appends these sections if missing.
const REQUIRED_ORCHESTRATOR_SECTION_HEADINGS: &[&str] = &["## Polling-only event drain"];

/// One bundled file under a default agent's `skills/` directory. `rel_path`
/// is relative to `<workspace>/skills/` and may include subdirectories
/// (Claude Code skills live in `<skill-name>/SKILL.md`); intermediate
/// directories are created on write.
pub struct BundledSkill {
    pub rel_path: &'static str,
    pub content: &'static str,
}

/// Skills shipped with the review agent. The load/run detection heuristics
/// live here (Decision A) so the auto-detect logic is the agent's, not
/// Rust's.
const REVIEW_SKILLS: &[BundledSkill] = &[BundledSkill {
    rel_path: "load-run-detection/SKILL.md",
    content: DEFAULT_REVIEW_LOAD_RUN_SKILL,
}];

/// One entry in [`DEFAULT_AGENTS`]: the agent name, its bundled
/// `instructions.md`, — for Claude-Code-based roles — the bundled
/// `settings.json` template that ships the message hooks plus the
/// pane-title hooks, and any bundled `skills/` files the role ships with.
/// `settings_template = None` means the role doesn't scaffold a per-role
/// settings.json (e.g. a future codex role); `skills = &[]` (the common
/// case) means the role ships an empty `skills/` directory.
pub struct BundledAgent {
    pub name: &'static str,
    /// One-line, human/marketplace-facing description. Rendered as the
    /// `description:` field of the scaffolded `agent.yaml` and used as the
    /// agent's display label (falling back to the directory name).
    pub description: &'static str,
    pub instructions: &'static str,
    pub settings_template: Option<&'static str>,
    pub skills: &'static [BundledSkill],
}

/// Defaults shipped with the binary, in declaration order. Iteration
/// order matches the order outcomes appear in
/// [`materialize_default_agents`] / [`self_heal_default_agents`] reports.
///
/// Every default agent currently runs on Claude Code, so each scaffolds an
/// `agents/<role>/settings.json` from the shared workspace-settings
/// template. The settings file is what Claude Code reads on session
/// start — its hooks tail the per-task message log
/// (`.shelbi/messages/<task>.log`) and inject any unread lines as a
/// system reminder on the agent's next turn (Phase 7 of the
/// worker↔orchestrator communication design).
pub const DEFAULT_AGENTS: &[BundledAgent] = &[
    BundledAgent {
        name: ORCHESTRATOR_AGENT,
        description: "Coordinates the board and dispatches tasks to worker agents",
        instructions: DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
        settings_template: Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        skills: &[],
    },
    BundledAgent {
        name: DEVELOPER_AGENT,
        description: "Implements a dispatched task on its own branch",
        instructions: DEFAULT_DEVELOPER_INSTRUCTIONS,
        settings_template: Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        skills: &[],
    },
    BundledAgent {
        name: REVIEW_AGENT,
        description: "Loads a finished branch for human review and runs it",
        instructions: DEFAULT_REVIEW_INSTRUCTIONS,
        // The review agent must not modify the code under review; its no-edit
        // posture lives in a `permissions.deny` block (not a launch mode that
        // disables all tool use — that would block its build/serve steps).
        settings_template: Some(DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE),
        skills: REVIEW_SKILLS,
    },
    BundledAgent {
        name: QA_AGENT,
        description: "Verifies a change against its acceptance criteria",
        instructions: DEFAULT_QA_INSTRUCTIONS,
        settings_template: Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        skills: &[],
    },
    BundledAgent {
        name: SECURITY_AGENT,
        description: "Reviews a diff for defensive security issues",
        instructions: DEFAULT_SECURITY_INSTRUCTIONS,
        settings_template: Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        skills: &[],
    },
    BundledAgent {
        name: ADVERSARIAL_AGENT,
        description: "Adversarial code review before a human sees the branch",
        instructions: DEFAULT_ADVERSARIAL_INSTRUCTIONS,
        settings_template: Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        skills: &[],
    },
];

/// Render the self-documenting `agent.yaml` manifest scaffolded for a default
/// agent. Following the project's scaffold convention (see
/// [`shelbi_core::scaffold`]), the **required identity** is active and every
/// optional knob ships as a commented, grounded example under a docs pointer —
/// opening the file is enough to see how to pin a model or tighten permissions.
///
/// Deliberately conservative: the active fields are only `name` /
/// `description` / `preferred_runner: claude` (all default agents run on Claude,
/// which is also the built-in default, so this is inert on behavior). `model`,
/// `reasoning_effort`, and `permissions_mode` ship **commented** so a
/// `shelbi reload` that drops this file into an existing project never silently
/// changes the model, effort, or permission posture a dispatch already used —
/// the migration stays non-breaking.
pub fn bundled_agent_manifest_yaml(agent: &BundledAgent) -> String {
    format!(
        "## Shelbi agent manifest — full reference: https://shelbi.dev/docs/configuration/agents\n\
         ## Runner-agnostic identity + recommended runner/model for this agent (role).\n\
         ## The consuming project overrides these via its top-level `runners:` fleet\n\
         ## and per-agent `agents.<name>.runner` pins; see the reference above.\n\
         name: {name}\n\
         description: {description}\n\
         ## Which runner KIND this agent recommends by default (claude | codex | generic).\n\
         ## A recommendation only — the project's `agents.<name>.runner` wins.\n\
         preferred_runner: claude\n\
         ## Per-runner-kind model + reasoning effort this agent recommends. Uncomment\n\
         ## and edit to pin a model; a field the project's `runners.<kind>` block sets\n\
         ## overrides it, a field it omits falls through to here. effort: low|medium|high|max.\n\
         # runners:\n\
         #   claude:\n\
         #     model: claude-opus-4-8\n\
         #     reasoning_effort: high\n\
         ## Optional launch permission posture this agent REQUESTS. Clamped DOWN to an\n\
         ## explicit project ceiling (workspace_permissions_mode), never escalated; omit it\n\
         ## to defer to the user's own ~/.claude permissions.defaultMode. Values:\n\
         ## plan | default | acceptEdits | bypassPermissions. This is a launch MODE, not a\n\
         ## no-edit switch: to forbid edits, add a permissions.deny block on Edit/Write/\n\
         ## NotebookEdit in this agent's settings.json (which Claude enforces) instead.\n\
         # permissions_mode: acceptEdits\n\
         ## Compatibility hints (advisory this milestone; enforced at install in a future\n\
         ## marketplace flow). runner_kinds lists the kinds this agent can run on.\n\
         # requires:\n\
         #   runner_kinds: [claude]\n\
         #   shelbi: \">=0.8\"\n",
        name = agent.name,
        description = agent.description,
    )
}

/// `~/.shelbi/projects/<project>/agents/<agent>/`. The directory name
/// IS the agent's stable identifier — that's what downstream callers
/// (workflow YAML, CLI subcommands, event log lines) reference.
pub fn agent_workspace_dir(project: &str, agent: &str) -> Result<PathBuf> {
    // `agents_dir` validates the project name; guard the agent name here so a
    // `..`/absolute/`a/b` agent can't escape the project's `agents/` dir
    // (Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/state-runtime.md F14).
    crate::ensure_flat_path_component("agent", agent)?;
    Ok(agents_dir(project)?.join(agent))
}

/// `<workspace>/instructions.md` — the agent's system prompt.
pub fn agent_instructions_path(project: &str, agent: &str) -> Result<PathBuf> {
    Ok(agent_workspace_dir(project, agent)?.join("instructions.md"))
}

/// `<workspace>/skills/` — auto-loaded into `.claude/skills/` by the
/// task-dispatch path (landed in a later subtask). Ships empty in v1.
pub fn agent_skills_dir(project: &str, agent: &str) -> Result<PathBuf> {
    Ok(agent_workspace_dir(project, agent)?.join("skills"))
}

/// `<workspace>/settings.json` — the Claude-Code settings template that
/// gets deployed to `<worktree>/.claude/settings.json` on each task
/// dispatch when an agent name is provided. Optional: roles that don't
/// ship a settings.json (e.g. future codex/aider roles) fall back to the
/// project-wide template.
pub fn agent_settings_path(project: &str, agent: &str) -> Result<PathBuf> {
    Ok(agent_workspace_dir(project, agent)?.join("settings.json"))
}

/// Read the per-role `agents/<role>/settings.json` if it exists. Returns
/// `None` for roles that don't ship a settings file (codex, aider) or
/// when a user has deleted the file — the caller falls back to the
/// project-wide workspace-settings template in that case.
pub fn load_agent_settings(project: &str, agent: &str) -> Result<Option<String>> {
    let path = agent_settings_path(project, agent)?;
    match fs::read_to_string(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(e)),
    }
}

/// `agents/<role>/agent.yaml` — the runner-agnostic agent manifest that
/// declares the agent's preferred runner, per-runner model/effort, permission
/// posture, and compatibility requirements. Sits alongside `instructions.md`,
/// `skills/`, and the Claude-only `settings.json`.
pub fn agent_manifest_path(project: &str, agent: &str) -> Result<PathBuf> {
    Ok(agent_workspace_dir(project, agent)?.join("agent.yaml"))
}

/// Load and parse `agents/<role>/agent.yaml` if it exists. A **missing**
/// manifest is non-fatal — `Ok(None)` — so dispatch falls back to
/// `Workspace.runner` under the additive migration. A *present but malformed*
/// manifest is a hard error (`Err`): silently ignoring a typo'd runner/model
/// would launch on the wrong model with no signal.
pub fn load_agent_manifest(
    project: &str,
    agent: &str,
) -> Result<Option<shelbi_core::AgentManifest>> {
    let path = agent_manifest_path(project, agent)?;
    match fs::read_to_string(&path) {
        Ok(s) => Ok(Some(shelbi_core::AgentManifest::from_yaml_str(&s)?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(e)),
    }
}

/// `~/.shelbi/projects/<project>/agents/_shared/preamble.md` — the
/// optional, per-project shared preamble that gets prepended to every
/// dispatched agent's `instructions.md`.
pub fn agent_shared_preamble_path(project: &str) -> Result<PathBuf> {
    Ok(agents_dir(project)?
        .join(SHARED_AGENT_DIR)
        .join(SHARED_PREAMBLE_FILE))
}

/// `~/.shelbi/projects/<project>/handoff.md`: the orchestrator's one-shot
/// state-transfer file. Written by the outgoing orchestrator whenever Shelbi
/// stops it and claimed by the launch that starts the next instance
/// ([`claim_orchestrator_handoff`]). Same path the orchestrator's instructions
/// reference, so the directory layout the running orchestrator sees agrees
/// with the path callers compute.
pub fn orchestrator_handoff_path(project: &str) -> Result<PathBuf> {
    // State path, NOT the mode-aware config root: the handoff is a transient
    // state-transfer artifact the running orchestrator writes CWD-relative to
    // its workdir, which is the project's *state* root (`project_dir`, see
    // `ensure_dashboard`). Keying it off `project_dir` keeps the reader and the
    // writer in agreement in both config modes.
    Ok(project_dir(project)?.join(ORCHESTRATOR_HANDOFF_REL))
}

/// A file named exactly `name` in `dir`, compared byte for byte. On a
/// case-insensitive filesystem (the macOS default) `dir/HANDOFF.md` also
/// resolves to `dir/handoff.md`, so `Path::exists` can't tell the legacy name
/// from the current one; the directory listing can.
fn exact_entry(dir: &Path, name: &str) -> Option<PathBuf> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(|entry| entry.ok())
        .find(|entry| entry.file_name() == name)
        .map(|entry| entry.path())
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok()?.modified().ok()
}

/// Move a handoff left at a pre-upgrade location into `handoff.md`, so nothing
/// in flight across the upgrade is lost. The candidates are
/// `agents/orchestrator/handoff.md`, its `.claimed` sibling (a launch that died
/// holding it), and the state root's `HANDOFF.md`. The newest file wins,
/// counting a `handoff.md` (or its claim) already in place; every losing legacy
/// file is deleted, so after one pass there is nothing left at the old
/// locations and later passes cost a few `stat`s. Returns the legacy file that
/// was moved into place, if one was.
///
/// Runs at the start of every claim and discard, so the first launch (or the
/// first handoff request) after the upgrade does it. This is the only reader of
/// the legacy locations.
pub fn migrate_legacy_orchestrator_handoff(project: &str) -> Result<Option<PathBuf>> {
    let dir = project_dir(project)?;
    let current = dir.join(HANDOFF_FILE);
    let legacy_live = dir.join(LEGACY_ORCHESTRATOR_HANDOFF_REL);
    let mut legacy: Vec<PathBuf> = [claimed_handoff_path(&legacy_live), legacy_live]
        .into_iter()
        .filter(|p| p.is_file())
        .collect();
    legacy.extend(exact_entry(&dir, LEGACY_HANDOFF_MD));
    if legacy.is_empty() {
        return Ok(None);
    }

    // What's already in place: `handoff.md` under its exact name (on a
    // case-insensitive filesystem a lone `HANDOFF.md` must not count as it),
    // or a claim of it.
    let in_place = [exact_entry(&dir, HANDOFF_FILE), Some(claimed_handoff_path(&current))]
        .into_iter()
        .flatten()
        .filter_map(|p| modified(&p))
        .max();
    // The newest legacy file; on a tie the one in place wins.
    let newest = legacy
        .iter()
        .filter_map(|p| modified(p).map(|m| (m, p.clone())))
        .max_by_key(|(m, _)| *m)
        .filter(|(m, _)| in_place.is_none_or(|placed| *m > placed))
        .map(|(_, p)| p);

    // The losers go first: on a case-insensitive filesystem a losing
    // `HANDOFF.md` is the very file the winner is about to be renamed onto.
    for stale in legacy.iter().filter(|p| Some(*p) != newest.as_ref()) {
        let _ = fs::remove_file(stale);
    }
    if let Some(from) = &newest {
        // A same-directory rename for `HANDOFF.md` (a case-only rename on a
        // case-insensitive filesystem), a cross-directory one otherwise; both
        // stay on the project's filesystem.
        fs::rename(from, &current).map_err(Error::Io)?;
        tracing::info!(
            project,
            from = %from.display(),
            to = %current.display(),
            "migrated a pre-upgrade orchestrator handoff",
        );
    }
    Ok(newest)
}

/// Where a launch holds the handoff it has claimed: the live file's sibling, so
/// the claim is a same-directory rename and the file is never missing from disk
/// between the claim and the launch's verdict.
fn claimed_handoff_path(handoff: &Path) -> PathBuf {
    let mut name = handoff.file_name().unwrap_or_default().to_os_string();
    name.push(".claimed");
    handoff.with_file_name(name)
}

/// A handoff one orchestrator launch has claimed. Its fate follows the launch:
/// [`commit`](Self::commit) deletes it once the new session is up, and
/// [`restore`](Self::restore) puts it back for the next attempt. Dropping an
/// unsettled claim restores it, so an early return or a panic in the launch
/// can't lose the handoff.
#[must_use = "dropping a claim restores the handoff; commit it once the launch is up"]
#[derive(Debug)]
pub struct OrchestratorHandoffClaim {
    project: String,
    path: PathBuf,
    claimed: PathBuf,
    contents: String,
    settled: bool,
}

impl OrchestratorHandoffClaim {
    /// The handoff text, opaque to Shelbi. Malformed or partial writes are
    /// passed through for the orchestrator to sanity-check when it ingests them.
    pub fn contents(&self) -> &str {
        &self.contents
    }

    /// The launch came up: the handoff has been delivered, so delete it. A
    /// failed delete is logged, not surfaced: the leftover degrades to a
    /// re-ingest on the next launch, which is recoverable, whereas failing a
    /// launch that already succeeded would not be.
    pub fn commit(mut self) {
        self.settled = true;
        if let Err(e) = fs::remove_file(&self.claimed) {
            tracing::warn!(
                project = %self.project,
                handoff = %self.claimed.display(),
                error = %e,
                "failed to delete claimed handoff after launch (will re-ingest on next start)",
            );
        }
    }

    /// The launch failed: hand the file back for the next attempt.
    pub fn restore(mut self) {
        self.put_back();
    }

    fn put_back(&mut self) {
        self.settled = true;
        // Nothing should write a new handoff while a launch holds the dashboard
        // lock, but if one did land it is the fresher state, so it wins.
        let result = if self.path.exists() {
            fs::remove_file(&self.claimed)
        } else {
            fs::rename(&self.claimed, &self.path)
        };
        if let Err(e) = result {
            tracing::warn!(
                project = %self.project,
                handoff = %self.claimed.display(),
                error = %e,
                "failed to restore claimed handoff (the next launch still recovers it)",
            );
        }
    }
}

impl Drop for OrchestratorHandoffClaim {
    fn drop(&mut self) {
        if !self.settled {
            self.put_back();
        }
    }
}

/// Claim the orchestrator's handoff for a launch by renaming it aside. Returns
/// `Ok(None)` when there is nothing to claim, the normal case on a clean start.
/// The caller holds the project's dashboard lock, so only one launch claims at a
/// time.
///
/// Only a launch may call this: an attach to a live orchestrator must leave the
/// file alone, because it may be the state the next instance is waiting for.
///
/// A claim left by a launcher that died before settling it is recovered here,
/// so a crash mid-launch doesn't lose the handoff. A `handoff.md` written since
/// then is fresher and replaces it.
pub fn claim_orchestrator_handoff(project: &str) -> Result<Option<OrchestratorHandoffClaim>> {
    migrate_legacy_handoff_best_effort(project);
    let path = orchestrator_handoff_path(project)?;
    let claimed = claimed_handoff_path(&path);
    // Fold Shelbi's own carryover in first, so it rides (and is restored with)
    // the same claim as the orchestrator's handoff.
    if let Err(e) = merge_handoff_carryover(project, &path, &claimed) {
        tracing::warn!(project, error = %e, "merging the handoff carryover failed; it stays for the next launch");
    }
    match fs::rename(&path, &claimed) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::Io(e)),
    }
    let mut claim = OrchestratorHandoffClaim {
        project: project.to_string(),
        path,
        claimed,
        contents: String::new(),
        settled: false,
    };
    match fs::read_to_string(&claim.claimed) {
        Ok(contents) => {
            claim.contents = contents;
            Ok(Some(claim))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            claim.settled = true;
            Ok(None)
        }
        // Dropping the claim puts the unreadable file back.
        Err(e) => Err(Error::Io(e)),
    }
}

/// `~/.shelbi/projects/<project>/handoff-carryover.md`
/// ([`ORCHESTRATOR_HANDOFF_CARRYOVER_REL`]).
pub fn orchestrator_handoff_carryover_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join(ORCHESTRATOR_HANDOFF_CARRYOVER_REL))
}

/// Append `section` to the handoff carryover the next orchestrator launch
/// splices into its prompt. Unlike `handoff.md`, nothing discards it before
/// that launch: a handoff request only ever clears the orchestrator's own file.
pub fn append_orchestrator_handoff_carryover(project: &str, section: &str) -> Result<()> {
    let path = orchestrator_handoff_carryover_path(project)?;
    let mut text = match fs::read_to_string(&path) {
        Ok(existing) => existing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Error::Io(e)),
    };
    if !text.is_empty() && !text.ends_with("\n\n") {
        text.push_str(if text.ends_with('\n') { "\n" } else { "\n\n" });
    }
    text.push_str(section.trim_end());
    text.push('\n');
    crate::atomic_write(&path, text.as_bytes())
}

/// Append the carryover to the handoff the launch is about to claim (the live
/// `handoff.md`, else a claim a crashed launcher left behind, else a new
/// `handoff.md`), then delete the carryover. The append lands before the
/// delete, so a crash in between repeats the section rather than losing it.
fn merge_handoff_carryover(project: &str, path: &Path, claimed: &Path) -> Result<()> {
    let carryover = orchestrator_handoff_carryover_path(project)?;
    let section = match fs::read_to_string(&carryover) {
        Ok(text) if !text.trim().is_empty() => text,
        Ok(_) => {
            let _ = fs::remove_file(&carryover);
            return Ok(());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(Error::Io(e)),
    };
    let target = if !path.exists() && claimed.exists() { claimed } else { path };
    let mut text = match fs::read_to_string(target) {
        Ok(existing) => existing,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(Error::Io(e)),
    };
    if !text.trim().is_empty() {
        text = format!("{}\n\n", text.trim_end());
    }
    text.push_str(section.trim_end());
    text.push('\n');
    crate::atomic_write(target, text.as_bytes())?;
    fs::remove_file(&carryover).map_err(Error::Io)
}

/// Remove any handoff on disk, live or claimed, so a poll for a fresh write can't
/// be satisfied by (and a later launch can't ingest) a leftover. Best-effort: a
/// failure degrades to a stale-handoff ingest, the documented fallback.
pub fn discard_orchestrator_handoff(project: &str) -> Result<()> {
    // Migrating first means a leftover at a legacy location is discarded too.
    migrate_legacy_handoff_best_effort(project);
    let path = orchestrator_handoff_path(project)?;
    let _ = fs::remove_file(claimed_handoff_path(&path));
    let _ = fs::remove_file(&path);
    Ok(())
}

/// [`migrate_legacy_orchestrator_handoff`], with a failure logged rather than
/// returned: the legacy file stays where it was for the next pass, and the
/// caller carries on with whatever `handoff.md` holds.
fn migrate_legacy_handoff_best_effort(project: &str) {
    if let Err(e) = migrate_legacy_orchestrator_handoff(project) {
        tracing::warn!(project, error = %e, "migrating a pre-upgrade orchestrator handoff failed");
    }
}

/// Read the per-project shared preamble if it exists, otherwise return
/// `None`. The preamble is optional — a missing file is a normal state
/// (not every project has shared context to inject), not an error.
pub fn load_shared_preamble(project: &str) -> Result<Option<String>> {
    let path = agent_shared_preamble_path(project)?;
    match fs::read_to_string(&path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::Io(e)),
    }
}

/// Build the system prompt for `agent` in `project` by composing
/// `agents/_shared/preamble.md` (if present) with the agent's own
/// `instructions.md`. The two halves are joined with a single blank line
/// so the agent's first H1 doesn't collide with the preamble's tail.
pub fn compose_agent_prompt(project: &str, agent: &str) -> Result<String> {
    let instructions_path = agent_instructions_path(project, agent)?;
    let instructions = fs::read_to_string(&instructions_path).map_err(|e| {
        Error::Other(format!(
            "agent `{agent}` instructions.md unreadable at {}: {e}",
            instructions_path.display(),
        ))
    })?;
    let preamble = load_shared_preamble(project)?;
    let composed = match preamble {
        Some(p) => {
            let mut out = String::with_capacity(p.len() + instructions.len() + 2);
            out.push_str(&p);
            if !p.ends_with('\n') {
                out.push('\n');
            }
            out.push('\n');
            out.push_str(&instructions);
            out
        }
        None => instructions,
    };
    Ok(composed)
}

/// Path to the legacy orchestrator `CLAUDE.md` file that pre-shelbi
/// versions wrote at `~/.shelbi/projects/<project>/CLAUDE.md`. Kept as a
/// helper so the migration-hint code path and a future cleanup utility
/// agree on the location.
pub fn legacy_claude_md_path(project: &str) -> Result<PathBuf> {
    Ok(project_dir(project)?.join("CLAUDE.md"))
}

/// Emit a one-time hint when a legacy `CLAUDE.md` is still present at
/// the project root. The orchestrator no longer reads it on dispatch —
/// this nudges the user toward `agents/_shared/preamble.md`
/// (project-wide) and `agents/orchestrator/instructions.md`
/// (orchestrator-specific overrides) and to delete `CLAUDE.md` once the
/// migration is done.
///
/// Idempotent: the per-project [`State::claude_md_migration_hinted`]
/// flag gates emission so multiple workspace dispatches inside the same
/// orchestrator session only see the hint once. Reset the flag with
/// [`reset_claude_md_migration_hint`] at orchestrator startup.
///
/// Routed through `tracing::warn!` (not `eprintln!`) so TUI subcommands
/// — which init tracing with a file writer at `~/.shelbi/logs/tui.log`
/// — keep the hint off the alt-screen pane. CLI invocations from a
/// real shell still surface it on stderr via the default writer.
///
/// Best-effort — IO failures from the state update are returned to the
/// caller so the spawn path can decide whether to bail or proceed. In
/// practice every caller treats the hint as advisory and uses `let _ = …`
/// to ignore the result.
pub fn maybe_emit_claude_md_migration_hint(project: &str) -> Result<()> {
    let path = legacy_claude_md_path(project)?;
    update_state(project, |state| {
        if state.claude_md_migration_hinted {
            return Ok(());
        }
        if !path.exists() {
            return Ok(());
        }
        tracing::warn!(
            project,
            claude_md = %path.display(),
            "shelbi: CLAUDE.md detected at {} but no longer read.\n  \
             → project-wide context belongs in agents/_shared/preamble.md\n  \
             → orchestrator-specific overrides belong in agents/orchestrator/instructions.md\n  \
             → remove CLAUDE.md when migration is complete.",
            path.display(),
        );
        state.claude_md_migration_hinted = true;
        Ok(())
    })
}

/// Clear the per-project "migration hint already fired" flag so the
/// next [`maybe_emit_claude_md_migration_hint`] call (in this
/// orchestrator session) re-checks the disk and emits if applicable.
/// Called from `__zen-orch-start` so each new orchestrator session
/// starts with a clean slate — the v1 deprecation guidepost should
/// surface once per session regardless of where the first dispatch
/// originates.
pub fn reset_claude_md_migration_hint(project: &str) -> Result<()> {
    update_state(project, |state| {
        state.claude_md_migration_hinted = false;
        Ok(())
    })
}

/// Names of every agent under `~/.shelbi/projects/<project>/agents/`,
/// sorted ascending. A "name" is the immediate child directory's basename;
/// non-directories (stray files in the agents/ dir) and hidden entries
/// (anything starting with `.`) are skipped. Returns an empty vec when
/// the agents directory doesn't exist yet — that's the legitimate state
/// for a fresh project that hasn't run `shelbi init --project`.
pub fn list_agents(project: &str) -> Result<Vec<String>> {
    let dir = agents_dir(project)?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry.map_err(Error::Io)?;
        if !entry.file_type().map_err(Error::Io)?.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        // `_shared` (the preamble dir mentioned in default_developer.md)
        // isn't an agent — skip it so it doesn't pollute `agent list`.
        if name.starts_with('_') {
            continue;
        }
        out.push(name.to_string());
    }
    out.sort();
    Ok(out)
}

/// Bundled `instructions.md` body for the named default agent, or `None`
/// if `name` isn't a shipped default. Used to decide whether the agent's
/// on-disk `instructions.md` is `CUSTOMIZED` for the `shelbi agent list`
/// report.
pub fn default_agent_body(name: &str) -> Option<&'static str> {
    DEFAULT_AGENTS
        .iter()
        .find(|a| a.name == name)
        .map(|a| a.instructions)
}

/// Bundled `settings.json` template for the named default agent, or
/// `None` if the role doesn't ship a settings file (or `name` isn't a
/// shipped default). Used by the deploy path's per-role-prefers-then-
/// project-wide fallback chain.
pub fn default_agent_settings(name: &str) -> Option<&'static str> {
    DEFAULT_AGENTS
        .iter()
        .find(|a| a.name == name)
        .and_then(|a| a.settings_template)
}

/// True iff `name` is a shipped default agent (any [`DEFAULT_AGENTS`]
/// entry). Convenience over [`default_agent_body`] for callers
/// that only care about presence, not the bundled body.
pub fn is_default_agent(name: &str) -> bool {
    default_agent_body(name).is_some()
}

/// Stable content hash of a default agent body, used as the *provenance*
/// fingerprint recorded in [`State::deployed_agent_defaults`] at deploy
/// time and compared against on-disk content later.
///
/// FNV-1a, 64-bit. Dependency-free and — being pure integer arithmetic —
/// stable across platforms and binary versions, which is all provenance
/// needs: the same bytes always fingerprint to the same digest, so a
/// later read can tell whether a file still equals the default that was
/// deployed. It is *not* cryptographic; a hostile actor could craft a
/// collision, but the failure mode (a crafted custom prompt reported as
/// "pristine", or — in self-heal — auto-upgraded) is cosmetic, and agent
/// prompts on a user's own machine aren't an adversarial input surface.
pub fn content_hash(body: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let mut h = OFFSET;
    for b in body.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(PRIME);
    }
    format!("{h:016x}")
}

/// Provenance-aware classification of a default agent's on-disk
/// `instructions.md`, distinguishing the three states a naive
/// byte-compare against the *currently compiled* default conflates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentDivergence {
    /// On-disk content equals the currently-compiled bundled default.
    /// Nothing to do — the agent is running the shipped prompt.
    PristineCurrent,
    /// On-disk content equals the default that was *deployed* (its
    /// recorded provenance hash) but no longer equals the current
    /// compiled default — a newer `shelbi` shipped a new default and the
    /// user never touched this file. Safe to auto-upgrade; must NOT be
    /// reported as a user customization.
    PristineStale,
    /// On-disk content differs from the deployed default's provenance
    /// hash — a genuine user edit. (Absent provenance, any content that
    /// doesn't match the current compiled default also lands here, which
    /// is the conservative pre-provenance byte-compare behavior.)
    Customized,
}

/// Classify `on_disk` against the default that was deployed
/// (`deployed_hash`, from [`State::deployed_agent_defaults`]) and the
/// `current_default` compiled into this binary. This is the shared
/// mechanism both the state-runtime self-heal path and the CLI
/// `shelbi agent list` "customized?" marker route through, so a compiled
/// default bump is interpreted identically on both surfaces.
///
/// The order matters: a file equal to the current default is
/// [`AgentDivergence::PristineCurrent`] regardless of provenance (so a
/// pre-provenance agent still reads correctly and gets its provenance
/// backfilled); only then does a recorded provenance hash distinguish
/// pristine-stale from customized.
pub fn classify_agent_divergence(
    deployed_hash: Option<&str>,
    current_default: &str,
    on_disk: &str,
) -> AgentDivergence {
    if on_disk == current_default {
        return AgentDivergence::PristineCurrent;
    }
    if let Some(deployed) = deployed_hash {
        if content_hash(on_disk) == deployed {
            return AgentDivergence::PristineStale;
        }
    }
    AgentDivergence::Customized
}

/// Read-only provenance classification of `agent`'s on-disk
/// `instructions.md` for `project`. `Ok(None)` when `agent` isn't a
/// shipped default (the "customized?" question doesn't apply). A missing
/// `instructions.md` for a shipped default reads as
/// [`AgentDivergence::Customized`] — it's divergent from the bundled body
/// for reporting purposes (self-heal recreates it on the next reload).
///
/// Consults [`State::deployed_agent_defaults`] so a compiled-default bump
/// doesn't misreport an untouched agent as customized. Read-only — unlike
/// [`self_heal_default_agents`] it neither rewrites files nor backfills
/// provenance; it's the query the CLI list marker uses.
pub fn agent_divergence(project: &str, agent: &str) -> Result<Option<AgentDivergence>> {
    let Some(default_body) = default_agent_body(agent) else {
        return Ok(None);
    };
    let path = agent_instructions_path(project, agent)?;
    let current = match fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Some(AgentDivergence::Customized));
        }
        Err(e) => return Err(Error::Io(e)),
    };
    let state = read_state(project)?;
    let deployed = state.deployed_agent_defaults.get(agent).map(String::as_str);
    Ok(Some(classify_agent_divergence(
        deployed,
        default_body,
        &current,
    )))
}

/// Count of `*.md` files immediately under `<workspace>/skills/`. Returns
/// 0 when the directory doesn't exist (an agent without a skills/ subdir
/// is treated as having zero skills, not as an error). Non-recursive —
/// only immediate children are counted.
pub fn count_agent_skills(project: &str, agent: &str) -> Result<usize> {
    let dir = agent_skills_dir(project, agent)?;
    if !dir.exists() {
        return Ok(0);
    }
    let mut n = 0;
    for entry in fs::read_dir(&dir)? {
        let entry = entry.map_err(Error::Io)?;
        if !entry.file_type().map_err(Error::Io)?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with('.') {
            continue;
        }
        if std::path::Path::new(name)
            .extension()
            .and_then(|e| e.to_str())
            == Some("md")
        {
            n += 1;
        }
    }
    Ok(n)
}

/// Per-agent result of a materialize / self-heal pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentMaterializeOutcome {
    /// The agent directory (or its `instructions.md`) was missing and
    /// has just been written from the bundled default.
    Created { agent: String },
    /// The agent directory exists and `instructions.md` matches the
    /// bundled default byte-for-byte. Nothing changed.
    Unchanged { agent: String },
    /// The agent directory exists and `instructions.md` matched the
    /// *deployed* default's provenance hash but not the current compiled
    /// default — an untouched file left stale by a `shelbi` upgrade. It
    /// was auto-upgraded to the current bundled default in place (the
    /// user never customized it, so there's nothing to preserve).
    Upgraded { agent: String },
    /// The agent directory exists and `instructions.md` differs from
    /// the bundled default. Preserved as-is. `first_notice` is `true`
    /// when this is the first self-heal pass to observe the current
    /// divergence — callers should surface a user-facing notice in
    /// that case and stay silent otherwise.
    Preserved { agent: String, first_notice: bool },
    /// A customized orchestrator prompt contained exact stock unpinned Zen
    /// PR command tokens. Those tokens were pinned atomically while every
    /// other byte of the user's policy was preserved.
    MigratedZenCommands { agent: String, first_notice: bool },
    /// The agent had user-customized `instructions.md`, but self-heal merged
    /// missing runner-critical sections from the bundled default without
    /// overwriting the rest of the file.
    RepairedRequiredSections {
        agent: String,
        sections: Vec<String>,
        first_notice: bool,
    },
}

impl AgentMaterializeOutcome {
    /// Agent name this outcome refers to.
    pub fn agent(&self) -> &str {
        match self {
            Self::Created { agent }
            | Self::Unchanged { agent }
            | Self::Upgraded { agent }
            | Self::Preserved { agent, .. }
            | Self::MigratedZenCommands { agent, .. }
            | Self::RepairedRequiredSections { agent, .. } => agent,
        }
    }
}

/// Create `agents/<role>/` for every [`DEFAULT_AGENTS`] entry
/// (orchestrator, developer, review, qa, security, adversarial) from the
/// bundled defaults for `project`. Each agent's directory is created only if missing —
/// existing directories are left untouched and reported as `Unchanged`
/// (this helper is conservative; self-heal does the SHA-compare).
///
/// Returns one outcome per default agent, in [`DEFAULT_AGENTS`] order.
pub fn materialize_default_agents(project: &str) -> Result<Vec<AgentMaterializeOutcome>> {
    let mut outcomes = Vec::with_capacity(DEFAULT_AGENTS.len());
    let mut created: Vec<&BundledAgent> = Vec::new();
    for agent in DEFAULT_AGENTS {
        let workspace = agent_workspace_dir(project, agent.name)?;
        if workspace.exists() {
            outcomes.push(AgentMaterializeOutcome::Unchanged {
                agent: agent.name.to_string(),
            });
            continue;
        }
        write_bundled_agent(project, agent)?;
        created.push(agent);
        outcomes.push(AgentMaterializeOutcome::Created {
            agent: agent.name.to_string(),
        });
    }
    // Record provenance for the agents we just deployed so a later
    // compiled-default bump can tell an untouched file (still matching the
    // hash recorded here) from a genuine user edit. Done in one locked
    // state write after the file IO.
    if !created.is_empty() {
        update_state(project, |state| {
            for agent in &created {
                state
                    .deployed_agent_defaults
                    .insert(agent.name.to_string(), content_hash(agent.instructions));
            }
            Ok(())
        })?;
    }
    Ok(outcomes)
}

/// `shelbi reload`'s self-heal pass. For each default agent:
///
/// - Missing directory → recreate from the bundled default (`Created`).
/// - `instructions.md` missing → drop the bundled default back in
///   (`Created`).
/// - `instructions.md` equals the current compiled default → `Unchanged`.
/// - `instructions.md` equals the *deployed* default's provenance hash
///   but not the current compiled default (an untouched file left stale
///   by a `shelbi` upgrade) → auto-upgraded in place to the current
///   default (`Upgraded`), NOT reported as a customization.
/// - `instructions.md` differs from the deployed provenance → a genuine
///   user edit; left alone (`Preserved`). The `first_notice` field is set
///   the first time the current divergent content is seen, tracked in
///   [`State::notified_diverged_agents`] so the user-facing notice fires
///   exactly once per divergence.
///
/// Every deploy / upgrade / pristine observation (re)records the agent's
/// provenance in [`State::deployed_agent_defaults`] so a later
/// compiled-default bump is classified against the default that was
/// actually on disk, not the currently-compiled one. This is what stops
/// an upgrade from flagging every untouched agent as customized.
///
/// Also ensures the `skills/` subdir exists for every default agent.
pub fn self_heal_default_agents(project: &str) -> Result<Vec<AgentMaterializeOutcome>> {
    self_heal_bundled_agents(project, None)
}

/// Apply the provenance-aware self-heal only to the orchestrator agent. Used
/// by targeted chat reloads so their safety migration is not coupled to IO or
/// upgrades in unrelated worker/reviewer agent workspaces.
pub fn self_heal_orchestrator_agent(project: &str) -> Result<AgentMaterializeOutcome> {
    self_heal_bundled_agents(project, Some(ORCHESTRATOR_AGENT))?
        .into_iter()
        .next()
        .ok_or_else(|| Error::Other("bundled orchestrator agent is missing".into()))
}

fn self_heal_bundled_agents(
    project: &str,
    only_agent: Option<&str>,
) -> Result<Vec<AgentMaterializeOutcome>> {
    // The whole pass runs inside one locked `update_state` so the
    // divergence bookkeeping can't lose a concurrent mutator's fields
    // (or vice versa). Self-heal runs only during setup/reload operations, so
    // holding the lock across the file IO is fine.
    update_state(project, |state| {
        let mut outcomes = Vec::with_capacity(DEFAULT_AGENTS.len());

        for agent in DEFAULT_AGENTS {
            if only_agent.is_some_and(|name| agent.name != name) {
                continue;
            }
            let workspace = agent_workspace_dir(project, agent.name)?;
            if !workspace.exists() {
                write_bundled_agent(project, agent)?;
                state.notified_diverged_agents.remove(agent.name);
                state
                    .deployed_agent_defaults
                    .insert(agent.name.to_string(), content_hash(agent.instructions));
                outcomes.push(AgentMaterializeOutcome::Created {
                    agent: agent.name.to_string(),
                });
                continue;
            }

            // Workspace exists. Ensure `skills/` is there before we judge
            // `instructions.md` — a half-materialized workspace from an
            // older shelbi version shouldn't be left without it.
            ensure_dir(&agent_skills_dir(project, agent.name)?)?;

            // Make sure the per-role `settings.json` is on disk before we
            // judge `instructions.md` divergence — a half-materialized
            // workspace from an older shelbi version (no settings file)
            // shouldn't be left without the message hooks.
            ensure_agent_settings_present(project, agent)?;

            // Same seam for the runner-agnostic `agent.yaml`: a workspace
            // materialized before the manifest shipped (or one whose manifest
            // was deleted) shouldn't be left without it. Existence-guarded and
            // additive — the bundled manifest ships model/effort commented, so
            // this never changes a dispatch's resolved runner/model.
            ensure_agent_manifest_present(project, agent)?;

            // Same seam for bundled skills: a workspace materialized before
            // this role shipped a skill (or one the user deleted) shouldn't
            // be left without it. Missing → drop the default back in;
            // present-and-edited → left alone (existence-guarded).
            ensure_agent_skills_present(project, agent)?;

            let path = agent_instructions_path(project, agent.name)?;
            let current = match fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    // Atomic (tmp + rename): a crash mid-write must never
                    // leave a truncated `instructions.md`, which the next
                    // self-heal pass would misclassify as a user
                    // customization and preserve forever (Shelbi ContextStore
                    // docs/planning:reviews/adversarial-2026-07/state-runtime.md F8).
                    atomic_write(&path, agent.instructions.as_bytes())?;
                    state.notified_diverged_agents.remove(agent.name);
                    state
                        .deployed_agent_defaults
                        .insert(agent.name.to_string(), content_hash(agent.instructions));
                    outcomes.push(AgentMaterializeOutcome::Created {
                        agent: agent.name.to_string(),
                    });
                    continue;
                }
                Err(e) => return Err(Error::Io(e)),
            };

            let deployed = state
                .deployed_agent_defaults
                .get(agent.name)
                .map(String::as_str);
            match classify_agent_divergence(deployed, agent.instructions, &current) {
                AgentDivergence::PristineCurrent => {
                    // Matches the current compiled default. Clear any stale
                    // notice latch and (re)record provenance — this backfills
                    // agents materialized by a pre-provenance binary.
                    state.notified_diverged_agents.remove(agent.name);
                    state
                        .deployed_agent_defaults
                        .insert(agent.name.to_string(), content_hash(agent.instructions));
                    outcomes.push(AgentMaterializeOutcome::Unchanged {
                        agent: agent.name.to_string(),
                    });
                }
                AgentDivergence::PristineStale => {
                    // Untouched since deploy, but the compiled default moved
                    // on. The user never customized it, so auto-upgrade to
                    // the new default in place and re-record provenance.
                    atomic_write(&path, agent.instructions.as_bytes())?;
                    state.notified_diverged_agents.remove(agent.name);
                    state
                        .deployed_agent_defaults
                        .insert(agent.name.to_string(), content_hash(agent.instructions));
                    outcomes.push(AgentMaterializeOutcome::Upgraded {
                        agent: agent.name.to_string(),
                    });
                }
                AgentDivergence::Customized => {
                    // Classify against the original bytes first so an
                    // untouched prompt still matching its deployed provenance
                    // takes the whole-file PristineStale upgrade above. Only
                    // genuinely customized prompts receive the surgical
                    // command-token migration.
                    let migrated = if agent.name == ORCHESTRATOR_AGENT {
                        crate::zenmode::migrate_legacy_zen_commands(&current)
                    } else {
                        None
                    };
                    let repair_input = migrated.as_deref().unwrap_or(&current);
                    let repair = repair_required_instruction_sections(
                        agent.name,
                        agent.instructions,
                        repair_input,
                    )?;
                    let first_notice = state
                        .notified_diverged_agents
                        .insert(agent.name.to_string());
                    if let Some(repair) = repair {
                        atomic_write(&path, repair.body.as_bytes())?;
                        outcomes.push(AgentMaterializeOutcome::RepairedRequiredSections {
                            agent: agent.name.to_string(),
                            sections: repair.sections,
                            first_notice,
                        });
                    } else if let Some(migrated) = migrated {
                        atomic_write(&path, migrated.as_bytes())?;
                        outcomes.push(AgentMaterializeOutcome::MigratedZenCommands {
                            agent: agent.name.to_string(),
                            first_notice,
                        });
                    } else {
                        // Genuine user edit — leave it untouched and keep the
                        // recorded provenance so reverting to the deployed
                        // default is recognized later. Fire the notice once.
                        outcomes.push(AgentMaterializeOutcome::Preserved {
                            agent: agent.name.to_string(),
                            first_notice,
                        });
                    }
                }
            }
        }

        Ok(outcomes)
    })
}

struct RequiredSectionRepair {
    body: String,
    sections: Vec<String>,
}

fn repair_required_instruction_sections(
    agent_name: &str,
    default_body: &str,
    current: &str,
) -> Result<Option<RequiredSectionRepair>> {
    if agent_name != ORCHESTRATOR_AGENT {
        return Ok(None);
    }

    let mut repaired = current.to_string();
    let mut added = Vec::new();
    for heading in REQUIRED_ORCHESTRATOR_SECTION_HEADINGS {
        if markdown_contains_heading(&repaired, heading) {
            continue;
        }
        // A section the bundled body keeps only for one awareness mode (the
        // drain is heartbeat-only) comes back with its whole marked group, so
        // the repaired copy still composes per mode instead of handing an
        // awareness (v2) orchestrator the heartbeat drain.
        let group = crate::awareness_variant_groups(default_body)
            .into_iter()
            .find(|group| markdown_contains_heading(&group.heartbeat, heading));
        let section = match group {
            Some(group) => group.text,
            None => extract_markdown_section(default_body, heading).ok_or_else(|| {
                Error::Other(format!(
                    "bundled orchestrator instructions missing required section `{heading}`"
                ))
            })?,
        };
        if !repaired.ends_with('\n') {
            repaired.push('\n');
        }
        repaired.push('\n');
        repaired.push_str(section.trim_end());
        repaired.push('\n');
        added.push((*heading).to_string());
    }

    if added.is_empty() {
        Ok(None)
    } else {
        Ok(Some(RequiredSectionRepair {
            body: repaired,
            sections: added,
        }))
    }
}

fn markdown_contains_heading(body: &str, heading: &str) -> bool {
    body.lines().any(|line| line.trim_end() == heading)
}

fn extract_markdown_section<'a>(body: &'a str, heading: &str) -> Option<&'a str> {
    let start = body.find(heading)?;
    if start > 0 && body.as_bytes().get(start - 1) != Some(&b'\n') {
        return None;
    }
    let after_heading = start + heading.len();
    if !matches!(
        body.as_bytes().get(after_heading),
        None | Some(b'\n' | b'\r')
    ) {
        return None;
    }

    let rest = &body[after_heading..];
    let end = rest
        .match_indices('\n')
        .skip(1)
        .find_map(|(idx, _)| {
            let line_start = after_heading + idx + 1;
            let line = body[line_start..]
                .split_once('\n')
                .map(|(line, _)| line)
                .unwrap_or(&body[line_start..]);
            line.starts_with("## ").then_some(line_start)
        })
        .unwrap_or(body.len());
    Some(&body[start..end])
}

/// Create `<workspace>/` and `<workspace>/skills/`, then write
/// `<workspace>/instructions.md` (and `<workspace>/settings.json` for
/// Claude-Code-based roles) from the bundled defaults. Used by both
/// materialize and self-heal whenever a default agent needs to be
/// (re)dropped onto disk in full.
fn write_bundled_agent(project: &str, agent: &BundledAgent) -> Result<()> {
    let workspace = agent_workspace_dir(project, agent.name)?;
    ensure_dir(&workspace)?;
    ensure_dir(&agent_skills_dir(project, agent.name)?)?;
    // Atomic (tmp + rename) so a crash mid-`shelbi init` can't leave a
    // truncated `instructions.md` that self-heal later preserves as a
    // "customization" (Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/state-runtime.md F8) — the agent would then dispatch with half a
    // prompt. `atomic_write` is the same sink `status.yaml`/`keys.yaml` use.
    atomic_write(
        &agent_instructions_path(project, agent.name)?,
        agent.instructions.as_bytes(),
    )?;
    if let Some(settings) = agent.settings_template {
        atomic_write(
            &agent_settings_path(project, agent.name)?,
            settings.as_bytes(),
        )?;
    }
    // The runner-agnostic `agent.yaml` manifest. Atomic for the same Shelbi
    // ContextStore docs/planning:reviews/adversarial-2026-07/state-runtime.md F8
    // reason as `instructions.md`.
    atomic_write(
        &agent_manifest_path(project, agent.name)?,
        bundled_agent_manifest_yaml(agent).as_bytes(),
    )?;
    for skill in agent.skills {
        write_bundled_skill(project, agent.name, skill)?;
    }
    Ok(())
}

/// Point the shipped agents of a project being created at `runner`: each
/// default agent whose `agent.yaml` is still exactly the shipped text gets
/// `preferred_runner: <runner>` in place of `claude`, so every agent the
/// project doesn't pin runs on the new-project flow's default runner. Any
/// other `agent.yaml` (edited, or missing) is left alone, so this never
/// rewrites a file a user wrote. Returns the agents it changed. Only the
/// project creation engine calls it, for a runner other than Claude Code.
pub fn recommend_runner_for_new_agents(project: &str, runner: RunnerKind) -> Result<Vec<String>> {
    let mut changed = Vec::new();
    if runner == RunnerKind::Claude {
        return Ok(changed);
    }
    for agent in DEFAULT_AGENTS {
        let path = agent_manifest_path(project, agent.name)?;
        let shipped = bundled_agent_manifest_yaml(agent);
        match fs::read_to_string(&path) {
            Ok(text) if text == shipped => {}
            _ => continue,
        }
        let from = "\npreferred_runner: claude\n";
        debug_assert_eq!(shipped.matches(from).count(), 1);
        let text = shipped.replacen(from, &format!("\npreferred_runner: {}\n", runner.as_str()), 1);
        atomic_write(&path, text.as_bytes())?;
        changed.push(agent.name.to_string());
    }
    Ok(changed)
}

/// Self-heal seam for the per-agent `agent.yaml` manifest. Existence-guarded,
/// exactly like the bundled skills and (in the missing case) the settings
/// file: a workspace materialized before this file shipped — or one whose
/// manifest a user deleted — gets the bundled default dropped back in; a
/// present manifest (current *or* a genuine user customization) is left
/// untouched. Because the bundled manifest ships model/effort/permissions
/// *commented*, dropping it into an existing project changes no dispatch's
/// resolved runner/model — the self-heal is purely additive.
fn ensure_agent_manifest_present(project: &str, agent: &BundledAgent) -> Result<()> {
    let path = agent_manifest_path(project, agent.name)?;
    if path.exists() {
        return Ok(());
    }
    atomic_write(&path, bundled_agent_manifest_yaml(agent).as_bytes())
}

/// Write one bundled skill file under `<workspace>/skills/`, creating any
/// intermediate directories (`<skill-name>/SKILL.md` needs `<skill-name>/`).
/// Overwrites unconditionally — used by [`write_bundled_agent`] when the
/// whole workspace is being (re)dropped; the self-heal path guards on
/// existence before calling this via [`ensure_agent_skills_present`].
fn write_bundled_skill(project: &str, agent: &str, skill: &BundledSkill) -> Result<()> {
    let path = agent_skills_dir(project, agent)?.join(skill.rel_path);
    if let Some(parent) = path.parent() {
        ensure_dir(parent)?;
    }
    // Atomic (tmp + rename) for the same Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/state-runtime.md F8 reason as `instructions.md`: a
    // crash mid-write must not leave a truncated skill that self-heal later
    // preserves as a "customization" — the same sink used elsewhere here.
    atomic_write(&path, skill.content.as_bytes())
}

/// Self-heal seam for the per-role `settings.json` — Claude Code reads
/// this file's hooks on every session start, so a stale shipped default
/// is a silent regression. Treat it the same way the project-wide
/// workspace-settings template is treated: missing → drop the bundled
/// default; present-and-divergent → leave the user's customization
/// alone. Returns silently for roles that don't ship a settings file.
///
/// One exception to "leave the user's file alone": a file that still
/// references the pre-rename hook script paths ([`STALE_HOOK_COMMAND_MARKER`])
/// is broken debris from an older shelbi — those files no longer exist on
/// disk, so every hook fails `No such file or directory`. The current
/// template never emits that marker, so it can only be stale-shelbi output,
/// never a live user customization; upgrade it in place to the current
/// default rather than preserve a dead block.
fn ensure_agent_settings_present(project: &str, agent: &BundledAgent) -> Result<()> {
    let Some(default) = agent.settings_template else {
        return Ok(());
    };
    let path = agent_settings_path(project, agent.name)?;
    match std::fs::read_to_string(&path) {
        // Present but referencing dead pre-rename hook paths → upgrade.
        Ok(existing) if existing.contains(STALE_HOOK_COMMAND_MARKER) => {}
        // Present and either current or a genuine (live-path) customization →
        // leave it alone.
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(Error::Io(e)),
    }
    // Atomic write — a torn `settings.json` from a mid-write crash would
    // drop the message hooks silently (Shelbi ContextStore
    // docs/planning:reviews/adversarial-2026-07/state-runtime.md F8).
    atomic_write(&path, default.as_bytes())
}

/// Self-heal seam for bundled `skills/` files. Claude Code loads whatever
/// is under `.claude/skills/` at session start, so a shipped skill that
/// went missing (older materialize, user deletion) is a silent capability
/// regression for that role. Treat each bundled skill like the settings
/// file: missing → drop the bundled default in; present → leave the user's
/// copy alone. Returns silently for roles that ship no skills.
fn ensure_agent_skills_present(project: &str, agent: &BundledAgent) -> Result<()> {
    for skill in agent.skills {
        let path = agent_skills_dir(project, agent.name)?.join(skill.rel_path);
        if path.exists() {
            continue;
        }
        write_bundled_skill(project, agent.name, skill)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::read_state;
    use crate::test_lock::LOCK;

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-agent-workspaces-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&p).unwrap();
        p
    }

    /// A missing `agent.yaml` is non-fatal — `Ok(None)` — so dispatch resolves
    /// from the built-in defaults. A present manifest parses; a malformed one is
    /// a hard error so a typo can't silently launch on the wrong model.
    #[test]
    fn load_agent_manifest_absent_present_and_malformed() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Absent → Ok(None).
        assert!(load_agent_manifest("p", "review").unwrap().is_none());

        // Present → parsed.
        let dir = home.join("projects/p/agents/review");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("agent.yaml"),
            "name: review\npreferred_runner: claude\nrunners:\n  claude:\n    model: claude-opus-4-8\n",
        )
        .unwrap();
        let m = load_agent_manifest("p", "review").unwrap().unwrap();
        assert_eq!(m.name, "review");
        assert_eq!(m.preferred_runner, Some(shelbi_core::RunnerKind::Claude));

        // Malformed (unknown runner kind key) → Err, not a silent None.
        fs::write(dir.join("agent.yaml"), "name: review\npreferred_runner: 42\n").unwrap();
        assert!(load_agent_manifest("p", "review").is_err());

        std::env::remove_var("SHELBI_HOME");
        let _ = fs::remove_dir_all(&home);
    }

    /// `shelbi init` happy path: both default agents land on disk with
    /// the bundled instructions and an empty `skills/` subdir.
    #[test]
    fn materialize_creates_both_default_agents_with_skills_dir() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let outcomes = materialize_default_agents("p").unwrap();
        assert_eq!(outcomes.len(), DEFAULT_AGENTS.len());
        for (i, name) in [
            ORCHESTRATOR_AGENT,
            DEVELOPER_AGENT,
            REVIEW_AGENT,
            QA_AGENT,
            SECURITY_AGENT,
            ADVERSARIAL_AGENT,
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(
                outcomes[i],
                AgentMaterializeOutcome::Created {
                    agent: (*name).to_string()
                }
            );
            let instructions = agent_instructions_path("p", name).unwrap();
            let skills = agent_skills_dir("p", name).unwrap();
            assert!(instructions.exists(), "{name}: instructions.md missing");
            assert!(skills.is_dir(), "{name}: skills/ missing");
        }
        // Orchestrator, developer, and the qa/security/adversarial reviewers
        // ship an empty skills/ dir; review ships its load-run-detection skill.
        for name in [
            ORCHESTRATOR_AGENT,
            DEVELOPER_AGENT,
            QA_AGENT,
            SECURITY_AGENT,
            ADVERSARIAL_AGENT,
        ] {
            let skills = agent_skills_dir("p", name).unwrap();
            assert_eq!(
                fs::read_dir(&skills).unwrap().count(),
                0,
                "{name}: skills/ should ship empty"
            );
        }
        assert!(
            agent_skills_dir("p", REVIEW_AGENT)
                .unwrap()
                .join("load-run-detection/SKILL.md")
                .is_file(),
            "review: load-run-detection skill should ship"
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap()).unwrap(),
            DEFAULT_ORCHESTRATOR_INSTRUCTIONS
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", DEVELOPER_AGENT).unwrap()).unwrap(),
            DEFAULT_DEVELOPER_INSTRUCTIONS
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", REVIEW_AGENT).unwrap()).unwrap(),
            DEFAULT_REVIEW_INSTRUCTIONS
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", QA_AGENT).unwrap()).unwrap(),
            DEFAULT_QA_INSTRUCTIONS
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", SECURITY_AGENT).unwrap()).unwrap(),
            DEFAULT_SECURITY_INSTRUCTIONS
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", ADVERSARIAL_AGENT).unwrap()).unwrap(),
            DEFAULT_ADVERSARIAL_INSTRUCTIONS
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi init` scaffolds a working `agent.yaml` for every default agent:
    /// present, parseable through the shipped [`shelbi_core::AgentManifest`]
    /// parser (which validates), carrying the agent's identity and the built-in
    /// `preferred_runner: claude`. The optional model/effort/permissions knobs
    /// ship commented, so `load_agent_manifest` reads them back as `None`.
    #[test]
    fn materialize_scaffolds_working_agent_manifests() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();

        for agent in DEFAULT_AGENTS {
            let path = agent_manifest_path("p", agent.name).unwrap();
            assert!(path.is_file(), "{}: agent.yaml missing", agent.name);

            // Parses through the real loader (hard-errors on a malformed
            // manifest), so a shipped default can never be broken YAML.
            let m = load_agent_manifest("p", agent.name)
                .unwrap()
                .unwrap_or_else(|| panic!("{}: manifest should load", agent.name));
            assert_eq!(m.name, agent.name);
            assert_eq!(m.description.as_deref(), Some(agent.description));
            assert_eq!(m.preferred_runner, Some(shelbi_core::RunnerKind::Claude));
            // Model / effort / permissions ship commented → resolve to None, so
            // dropping the manifest into an existing project is behavior-inert.
            assert!(m.runners.is_empty(), "{}: model must ship commented", agent.name);
            assert!(
                m.permissions_mode.is_none(),
                "{}: permissions must ship commented",
                agent.name
            );
        }

        std::env::remove_var("SHELBI_HOME");
    }

    /// Self-heal is existence-guarded for the manifest: a workspace missing its
    /// `agent.yaml` (materialized before the file shipped, or the user deleted
    /// it) gets the bundled default dropped back in; a user-customized manifest
    /// is preserved untouched.
    #[test]
    fn self_heal_restores_missing_manifest_and_preserves_edits() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();

        // Delete the developer manifest and hand-edit the review one.
        let dev_manifest = agent_manifest_path("p", DEVELOPER_AGENT).unwrap();
        fs::remove_file(&dev_manifest).unwrap();
        let review_manifest = agent_manifest_path("p", REVIEW_AGENT).unwrap();
        let custom = "name: review\ndescription: my custom reviewer\npreferred_runner: claude\n";
        fs::write(&review_manifest, custom).unwrap();

        self_heal_default_agents("p").unwrap();

        // Missing → restored from the bundled default.
        assert!(dev_manifest.is_file(), "developer manifest should be restored");
        assert_eq!(
            fs::read_to_string(&dev_manifest).unwrap(),
            bundled_agent_manifest_yaml(&DEFAULT_AGENTS[1]),
        );
        // Customized → preserved untouched.
        assert_eq!(fs::read_to_string(&review_manifest).unwrap(), custom);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn orchestrator_only_self_heal_does_not_touch_other_agent_workspaces() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let developer_instructions = agent_instructions_path("p", DEVELOPER_AGENT).unwrap();
        let developer_settings = agent_settings_path("p", DEVELOPER_AGENT).unwrap();
        let custom = "# Custom developer\n\nKeep this exactly.\n";
        fs::write(&developer_instructions, custom).unwrap();
        fs::remove_file(&developer_settings).unwrap();

        let outcome = self_heal_orchestrator_agent("p").unwrap();
        assert_eq!(
            outcome,
            AgentMaterializeOutcome::Unchanged {
                agent: ORCHESTRATOR_AGENT.to_string(),
            }
        );
        assert_eq!(fs::read_to_string(&developer_instructions).unwrap(), custom);
        assert!(
            !developer_settings.exists(),
            "targeted orchestrator healing must not repair unrelated agents"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// Conservative materialization is idempotent and does not stomp a
    /// user's edits when called on an already-materialized project.
    #[test]
    fn materialize_is_idempotent_and_does_not_overwrite_existing_workspace() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom = "# my custom prompt\n";
        fs::write(
            agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap(),
            custom,
        )
        .unwrap();

        let outcomes = materialize_default_agents("p").unwrap();
        assert_eq!(
            outcomes,
            vec![
                AgentMaterializeOutcome::Unchanged {
                    agent: ORCHESTRATOR_AGENT.to_string()
                },
                AgentMaterializeOutcome::Unchanged {
                    agent: DEVELOPER_AGENT.to_string()
                },
                AgentMaterializeOutcome::Unchanged {
                    agent: REVIEW_AGENT.to_string()
                },
                AgentMaterializeOutcome::Unchanged {
                    agent: QA_AGENT.to_string()
                },
                AgentMaterializeOutcome::Unchanged {
                    agent: SECURITY_AGENT.to_string()
                },
                AgentMaterializeOutcome::Unchanged {
                    agent: ADVERSARIAL_AGENT.to_string()
                },
            ]
        );
        // Custom edit survived.
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap()).unwrap(),
            custom
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// The shared provenance classifier is the whole fix in miniature:
    /// against the default that was *deployed* (not the currently-compiled
    /// one), an untouched-but-stale file reads pristine and a genuine edit
    /// reads customized — including an edit that lands on some *other*
    /// default's bytes.
    #[test]
    fn classify_distinguishes_stale_from_customized() {
        let v1 = "# default v1\n";
        let v2 = "# default v2\n";
        let deployed = content_hash(v1);

        // On-disk equals the current compiled default → pristine-current,
        // regardless of what was deployed.
        assert_eq!(
            classify_agent_divergence(Some(&deployed), v2, v2),
            AgentDivergence::PristineCurrent,
        );
        // Untouched since deploy but the compiled default bumped v1→v2 →
        // pristine-stale (the upgrade false-positive the byte-compare hit).
        assert_eq!(
            classify_agent_divergence(Some(&deployed), v2, v1),
            AgentDivergence::PristineStale,
        );
        // A genuine edit that differs from the deployed default → customized.
        assert_eq!(
            classify_agent_divergence(Some(&deployed), v2, "# my own\n"),
            AgentDivergence::Customized,
        );
        // An edit that happens to match some *older* default (neither the
        // deployed nor the current one) is still a real edit → customized
        // (the byte-compare false-negative).
        assert_eq!(
            classify_agent_divergence(Some(&deployed), v2, "# default v0\n"),
            AgentDivergence::Customized,
        );
        // No provenance recorded yet (pre-provenance binary) → fall back to
        // a byte-compare against the current default.
        assert_eq!(
            classify_agent_divergence(None, v2, v2),
            AgentDivergence::PristineCurrent,
        );
        assert_eq!(
            classify_agent_divergence(None, v2, v1),
            AgentDivergence::Customized,
        );
    }

    /// Materialize records each deployed default's provenance hash so a
    /// later compiled-default bump has a baseline to compare against.
    #[test]
    fn materialize_records_deployed_provenance() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let state = read_state("p").unwrap();
        for agent in DEFAULT_AGENTS {
            assert_eq!(
                state
                    .deployed_agent_defaults
                    .get(agent.name)
                    .map(String::as_str),
                Some(content_hash(agent.instructions).as_str()),
                "provenance for {} should be the deployed default's hash",
                agent.name,
            );
        }

        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance: bump the *compiled* default under an untouched agent and
    /// self-heal auto-upgrades it in place — it is NOT flagged as a user
    /// customization and fires no "you customized this" notice.
    #[test]
    fn self_heal_upgrades_untouched_agent_when_compiled_default_bumps() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();

        // Simulate "shelbi was upgraded": the previous default (v1) is what
        // sits on disk and what provenance was recorded for, while the
        // current compiled default (DEFAULT_ORCHESTRATOR_INSTRUCTIONS) is v2.
        let v1 = "# previous bundled default\nold guidance\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, v1).unwrap();
        update_state("p", |s| {
            s.deployed_agent_defaults
                .insert(ORCHESTRATOR_AGENT.to_string(), content_hash(v1));
            Ok(())
        })
        .unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::Upgraded {
                agent: ORCHESTRATOR_AGENT.to_string(),
            },
            "an untouched-but-stale agent should upgrade, not flag as customized",
        );
        // File was rewritten to the current compiled default...
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
        );
        let state = read_state("p").unwrap();
        // ...no customization notice fired...
        assert!(!state.notified_diverged_agents.contains(ORCHESTRATOR_AGENT));
        // ...and provenance was re-recorded to the new default.
        assert_eq!(
            state
                .deployed_agent_defaults
                .get(ORCHESTRATOR_AGENT)
                .map(String::as_str),
            Some(content_hash(DEFAULT_ORCHESTRATOR_INSTRUCTIONS).as_str()),
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// A per-agent `settings.json` left by an older shelbi that still points at
    /// the pre-rename hook scripts (`.shelbi/hooks/claude.*`, now `<x>.sh`) is
    /// dead debris — every hook fires `No such file or directory`. Self-heal
    /// must refresh it to the current default rather than preserve it.
    #[test]
    fn self_heal_refreshes_a_settings_json_with_stale_hook_paths() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();

        let path = agent_settings_path("p", REVIEW_AGENT).unwrap();
        let stale = "{\n  \"hooks\": {\n    \"Stop\": [{ \"hooks\": [{ \"type\": \
                     \"command\", \"command\": \".shelbi/hooks/claude.stop\" }] }]\n  }\n}\n";
        fs::write(&path, stale).unwrap();
        assert!(stale.contains(STALE_HOOK_COMMAND_MARKER));

        self_heal_default_agents("p").unwrap();

        // Rewritten to the current default (neutral `<name>.sh` paths); the
        // dead marker is gone.
        let after = fs::read_to_string(&path).unwrap();
        assert!(
            !after.contains(STALE_HOOK_COMMAND_MARKER),
            "stale hook paths must be rewritten: {after}"
        );
        // The review agent ships the no-edit variant (hooks + permissions.deny).
        assert_eq!(after, DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE);

        std::env::remove_var("SHELBI_HOME");
    }

    /// A settings.json customization that uses the *current* hook paths (no
    /// stale marker) is a live user edit and must be left untouched.
    #[test]
    fn self_heal_preserves_a_settings_json_with_live_hook_paths() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();

        let path = agent_settings_path("p", REVIEW_AGENT).unwrap();
        let custom = "{\n  \"hooks\": {},\n  \"env\": { \"MY\": \"1\" }\n}\n";
        fs::write(&path, custom).unwrap();

        self_heal_default_agents("p").unwrap();

        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            custom,
            "a live-path customization must be preserved",
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// A genuine user edit is still preserved + flagged even when the
    /// compiled default has since bumped away from what was deployed.
    #[test]
    fn self_heal_preserves_user_edit_across_a_compiled_default_bump() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        // Provenance says v1 was deployed; the user then edited the file.
        let v1 = "# previous bundled default\n";
        let custom =
            "# my orchestrator\nlocal rules\n\n## Polling-only event drain\n\nLocal copy.\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, custom).unwrap();
        update_state("p", |s| {
            s.deployed_agent_defaults
                .insert(ORCHESTRATOR_AGENT.to_string(), content_hash(v1));
            Ok(())
        })
        .unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::Preserved {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: true,
            },
        );
        // Edit untouched, and the deployed-default provenance is retained so
        // reverting to v1 would later be recognized as pristine.
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
        assert_eq!(
            read_state("p")
                .unwrap()
                .deployed_agent_defaults
                .get(ORCHESTRATOR_AGENT)
                .map(String::as_str),
            Some(content_hash(v1).as_str()),
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn self_heal_repairs_custom_orchestrator_missing_polling_drain_section() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom = "# Local Orchestrator\n\nKeep my local scheduling rule.\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, custom).unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::RepairedRequiredSections {
                agent: ORCHESTRATOR_AGENT.to_string(),
                sections: vec!["## Polling-only event drain".to_string()],
                first_notice: true,
            },
        );

        let repaired = fs::read_to_string(&path).unwrap();
        assert!(repaired.starts_with(custom));
        assert!(repaired.contains("## Polling-only event drain"));
        assert!(repaired.contains("shelbi orchestrator events drain"));
        assert!(repaired.contains("fall back to\nreading `~/.shelbi/events.log`"));
        // The drain is heartbeat-only: it comes back inside its marked group,
        // so an awareness (v2) orchestrator still never reads it.
        use shelbi_core::AwarenessMode;
        let v1 = crate::select_awareness_variant(&repaired, AwarenessMode::Heartbeat);
        let v2 = crate::select_awareness_variant(&repaired, AwarenessMode::Awareness);
        assert!(v1.contains("## Polling-only event drain"));
        assert!(!v2.contains("## Polling-only event drain"));
        assert!(v2.contains("## Waiting on things"));
        assert!(v2.starts_with(custom));

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn self_heal_preserves_custom_orchestrator_when_polling_drain_present() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom = "# Local Orchestrator\n\n## Polling-only event drain\n\nLocal copy.\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, custom).unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::Preserved {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: true,
            },
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn self_heal_pins_stock_zen_commands_inside_custom_orchestrator_policy() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom = "# Local Orchestrator\n\n\
Keep this private scheduling rule byte-for-byte.\n\n\
- `shelbi zen pr-create <task-id> --match-head-commit <head_sha>` / `shelbi zen ci-watch <pr> --match-head-commit <head_sha>` /\n  \
`shelbi zen pr-merge <pr> --match-head-commit <head_sha>` are my merge tools.\n\n\
After green, run `shelbi zen pr-merge <pr-number> --match-head-commit <head_sha>`.\n\n\
## Polling-only event drain\n\nLocal copy.\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, custom).unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::MigratedZenCommands {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: true,
            },
        );

        let expected = custom
            .replace(
                "`shelbi zen pr-create <task-id> --match-head-commit <head_sha>`",
                "`shelbi zen pr-create <task-id> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>`",
            )
            .replace(
                "`shelbi zen ci-watch <pr> --match-head-commit <head_sha>`",
                "`shelbi zen ci-watch <pr> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>`",
            )
            .replace(
                "`shelbi zen pr-merge <pr> --match-head-commit <head_sha>`",
                "`shelbi zen pr-merge <pr> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>`",
            )
            .replace(
                "`shelbi zen pr-merge <pr-number> --match-head-commit <head_sha>`",
                "`shelbi zen pr-merge <pr-number> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>`",
            );
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        assert!(fs::read_to_string(&path)
            .unwrap()
            .contains("Keep this private scheduling rule byte-for-byte."));

        // The migration is one-shot. The customized file remains owned by
        // the project and a later reload makes no further byte changes.
        let outcomes = self_heal_default_agents("p").unwrap();
        let orch = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            orch,
            &AgentMaterializeOutcome::Preserved {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: false,
            },
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);

        std::env::remove_var("SHELBI_HOME");
    }

    /// Read-only `agent_divergence` reports pristine-stale (not customized)
    /// for an untouched agent after a compiled-default bump — the query the
    /// CLI list marker uses.
    #[test]
    fn agent_divergence_reports_pristine_stale_after_bump() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let v1 = "# previous bundled default\n";
        let path = agent_instructions_path("p", DEVELOPER_AGENT).unwrap();
        fs::write(&path, v1).unwrap();
        update_state("p", |s| {
            s.deployed_agent_defaults
                .insert(DEVELOPER_AGENT.to_string(), content_hash(v1));
            Ok(())
        })
        .unwrap();

        assert_eq!(
            agent_divergence("p", DEVELOPER_AGENT).unwrap(),
            Some(AgentDivergence::PristineStale),
        );
        // A non-default agent has nothing to compare against.
        assert_eq!(agent_divergence("p", "ghost").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: when a default agent directory is missing, the
    /// self-heal pass recreates it from the bundled default.
    #[test]
    fn self_heal_recreates_a_missing_agent_directory_from_bundled_default() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        // Simulate the user (or a stale install) nuking the developer dir.
        let developer_dir = agent_workspace_dir("p", DEVELOPER_AGENT).unwrap();
        fs::remove_dir_all(&developer_dir).unwrap();
        assert!(!developer_dir.exists());

        let outcomes = self_heal_default_agents("p").unwrap();
        assert!(outcomes.contains(&AgentMaterializeOutcome::Created {
            agent: DEVELOPER_AGENT.to_string()
        }));
        // Orchestrator was untouched — it byte-matches the bundled default
        // (we just wrote it) so it should self-report as Unchanged.
        assert!(outcomes.contains(&AgentMaterializeOutcome::Unchanged {
            agent: ORCHESTRATOR_AGENT.to_string()
        }));

        assert!(agent_workspace_dir("p", DEVELOPER_AGENT).unwrap().is_dir());
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", DEVELOPER_AGENT).unwrap()).unwrap(),
            DEFAULT_DEVELOPER_INSTRUCTIONS
        );
        assert!(agent_skills_dir("p", DEVELOPER_AGENT).unwrap().is_dir());

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: user-edited `instructions.md` is preserved
    /// byte-for-byte; the first observation flips the `first_notice`
    /// bit and subsequent reloads stay silent until the content
    /// changes.
    #[test]
    fn self_heal_preserves_user_edited_instructions_and_fires_notice_once() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom =
            "# my orchestrator\nlocal rules go here\n\n## Polling-only event drain\n\nLocal copy.\n";
        let path = agent_instructions_path("p", ORCHESTRATOR_AGENT).unwrap();
        fs::write(&path, custom).unwrap();

        // First reload after the edit — should preserve + flag as first notice.
        let outcomes = self_heal_default_agents("p").unwrap();
        let preserved = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            preserved,
            &AgentMaterializeOutcome::Preserved {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: true,
            }
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);
        // Persistence of the notice was recorded in state.json.
        assert!(read_state("p")
            .unwrap()
            .notified_diverged_agents
            .contains(ORCHESTRATOR_AGENT));

        // Second reload with the same divergent content — should stay silent.
        let outcomes = self_heal_default_agents("p").unwrap();
        let preserved = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            preserved,
            &AgentMaterializeOutcome::Preserved {
                agent: ORCHESTRATOR_AGENT.to_string(),
                first_notice: false,
            }
        );

        // Re-align with the default — the acknowledgment should clear so a
        // future divergence re-fires the notice.
        fs::write(&path, DEFAULT_ORCHESTRATOR_INSTRUCTIONS).unwrap();
        let outcomes = self_heal_default_agents("p").unwrap();
        let unchanged = outcomes
            .iter()
            .find(|o| o.agent() == ORCHESTRATOR_AGENT)
            .unwrap();
        assert_eq!(
            unchanged,
            &AgentMaterializeOutcome::Unchanged {
                agent: ORCHESTRATOR_AGENT.to_string(),
            }
        );
        assert!(!read_state("p")
            .unwrap()
            .notified_diverged_agents
            .contains(ORCHESTRATOR_AGENT));

        std::env::remove_var("SHELBI_HOME");
    }

    /// Workspace exists but `instructions.md` is missing — self-heal
    /// drops the bundled default back in (rather than leaving the
    /// runtime without prompt text). Skills dir is also ensured.
    #[test]
    fn self_heal_recreates_a_missing_instructions_file_inside_an_existing_workspace() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        // Nuke just the instructions.md, keep the workspace + skills dir.
        fs::remove_file(agent_instructions_path("p", DEVELOPER_AGENT).unwrap()).unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let dev = outcomes
            .iter()
            .find(|o| o.agent() == DEVELOPER_AGENT)
            .unwrap();
        assert_eq!(
            dev,
            &AgentMaterializeOutcome::Created {
                agent: DEVELOPER_AGENT.to_string()
            }
        );
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", DEVELOPER_AGENT).unwrap()).unwrap(),
            DEFAULT_DEVELOPER_INSTRUCTIONS
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// The orchestrator's `DEFAULT_SYSTEM_PROMPT` re-export must keep
    /// pointing at the same bytes the agent workspace ships, otherwise
    /// the dashboard's deployed `.claude/agent-instructions.md` and
    /// the per-project `agents/orchestrator/instructions.md` will
    /// drift.
    #[test]
    fn orchestrator_template_byte_matches_default_instructions_const() {
        assert!(!DEFAULT_ORCHESTRATOR_INSTRUCTIONS.is_empty());
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains("# You are the Orchestrator"));
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains(
            "shelbi zen pr-create <task-id> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>"
        ));
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains(
            "shelbi zen ci-watch <pr> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>"
        ));
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains(
            "shelbi zen pr-merge <pr> --match-repository <repository> --match-repository-id <repository_id> --match-base-branch <base_branch> --match-base-commit <base_sha> --match-integration-commit <integration_sha> --match-head-commit <head_sha>"
        ));
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains(
            "advances only the frozen base ref from `base_sha`\n  to `integration_sha` with Git's compare-and-swap lease"
        ));
        assert!(DEFAULT_ORCHESTRATOR_INSTRUCTIONS
            .contains("Describe atomicity\n  only at that remote-ref update boundary"));
        assert!(
            crate::zenmode::migrate_legacy_zen_commands(DEFAULT_ORCHESTRATOR_INSTRUCTIONS)
                .is_none(),
            "the current orchestrator template must not ship legacy unpinned Zen commands"
        );
    }

    /// The first-boot interview provisions the dev pool AND at least one
    /// `review`-tagged workspace, in one questions-tool round, so a new
    /// project has a slot to load a handed-off branch onto.
    #[test]
    fn orchestrator_template_first_boot_interview_creates_review_workspaces() {
        let t = DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let start = t.find("## First-boot workspace provisioning").unwrap();
        let end = start + t[start..].find("<!-- shelbi:heartbeat -->").unwrap();
        let section = &t[start..end];
        for needle in [
            "four questions",
            "**one call**",
            "**How many dev workspaces?**",
            "**Naming scheme for them?**",
            "**How many review workspaces?**",
            "`1` (Recommended)",
            "**at least one**: offer no `0`",
            "**How should the review workspaces be named?**",
            "`review, review-2, …`",
            "shelbi workspace add <name>",
            "shelbi workspace add review --tag review",
            "shelbi workspace add review-2 --tag review",
            "After the dev workspaces",
            "There is deliberately **no flag fallback**",
            "provision nothing",
            "----- BEGIN shelbi hook template -----",
        ] {
            assert!(section.contains(needle), "first-boot section lacks {needle:?}");
        }
        // Dev workspaces are created before review ones.
        assert!(
            section.find("shelbi workspace add <name>").unwrap()
                < section.find("shelbi workspace add review --tag review").unwrap()
        );
    }

    /// First boot checks the project folder for `AGENTS.md` / `CLAUDE.md`
    /// before any workspace is made, covering all four cases, in an
    /// interactive session only, and never overwriting either name.
    #[test]
    fn orchestrator_template_first_boot_offers_agent_instruction_files() {
        let t = DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let start = t.find("## First-boot agent instruction files").unwrap();
        let end = start + t[start..].find("## First-boot workspace provisioning").unwrap();
        let section = &t[start..end];
        for needle in [
            "**Interactive sessions only.**",
            "skip it entirely",
            "`AskUserQuestion`",
            "`ask_user_question`",
            "`work_dir` of the hub (local) machine",
            "| `CLAUDE.md` only | Create `AGENTS.md` as a symlink to `CLAUDE.md` |",
            "| `AGENTS.md` only | Create `CLAUDE.md` as a symlink to `AGENTS.md` |",
            "| neither | Interview the user, write `AGENTS.md`, then symlink `CLAUDE.md` to it |",
            "| both | Nothing",
            "Only on yes",
            "`ln -s CLAUDE.md AGENTS.md`",
            "`ln -s AGENTS.md CLAUDE.md`",
            "Yes, interview me and write\n  AGENTS.md (Recommended)",
            "**before\n  writing anything**",
            "what the project is\n  and what it's for",
            "languages and frameworks",
            "how to build, test and\n  run it",
            "conventions or rules agents must follow",
            "`Skip` option",
            "not a transcript of the interview",
            "always relative",
            "Never pass `-f` to `ln`",
            "a broken symlink",
            "never overwrite",
            "carry on to workspace provisioning",
            "Don't stage or\ncommit",
        ] {
            assert!(section.contains(needle), "agent-files section lacks {needle:?}");
        }
        // It runs before the workspace interview, and the bootstrap pointer
        // names both steps in that order.
        assert!(start < t.find("## First-boot workspace provisioning").unwrap());
        assert!(t.contains("run\nthe first-boot project icon step, the agent instruction files step and then the\nworkspace-provisioning interview below, in that order"));
    }

    /// First boot looks for the project's icon and sets it with the CLI, before
    /// the steps that ask, and never again once the user removed one.
    #[test]
    fn orchestrator_template_first_boot_looks_for_the_projects_icon() {
        let t = DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let start = t.find("## First-boot project icon").unwrap();
        let end = t.find("## First-boot agent instruction files").unwrap();
        let section = &t[start..end];
        for needle in [
            "headless session too",
            "Start with `shelbi project icon`",
            "never look for another unless they ask",
            "an SVG favicon",
            "web manifest",
            "`<link rel=\"icon\">`",
            "`app-icon.*`",
            "`.github/`",
            "`AppIcon.appiconset`",
            "anything Git ignores",
            "wide\n   wordmark",
            "`prefers-color-scheme`",
            "**Look at the file before you set it.**",
            "shelbi project icon set public/icon.png --dark public/icon-dark.png",
            "**Tell the user in one line**",
            "leave the icon unset and say nothing",
            "Never draw one\nor download one",
        ] {
            assert!(section.contains(needle), "icon section lacks {needle:?}");
        }
    }

    /// Phase 5 (review-workspaces §8/§9/§15/§16): the orchestrator prompt must
    /// carry the pending-load queue vocabulary and how a review slot frees.
    #[test]
    fn orchestrator_template_contains_review_workspace_rules() {
        let t = DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        // Review is the tag-plus-transition model — the prompt names the
        // `review` tag as what marks a review workspace (no `role:`, no
        // dedicated command).
        assert!(t.contains("`review` tag"));
        // Scarcity/queue: the pending-load sub-state is the queue signal.
        assert!(t.contains("pending-load"));
        // Free-on-resolve: the review-workspace-free event frees the slot.
        assert!(t.contains("review** workspace"));
        // Dev session closes on completion (§16) — the orchestrator must know
        // the freed dev slot needs no teardown from it.
        assert!(t.contains("closes its own session"));
    }

    /// Under Zen the orchestrator does the human's part of the workflow, review
    /// workspace or not, in both files it reads and on either event system. The
    /// one review-related hold is an issue the user asked to review themselves.
    #[test]
    fn shipped_zen_rules_own_review_routed_handoffs() {
        let flat = |text: &str| {
            text.replace(['*', '`'], "").split_whitespace().collect::<Vec<_>>().join(" ")
        };
        let compose = |mode| crate::select_awareness_variant(DEFAULT_ORCHESTRATOR_INSTRUCTIONS, mode);
        let heartbeat = flat(&compose(shelbi_core::AwarenessMode::Heartbeat));
        let awareness = flat(&compose(shelbi_core::AwarenessMode::Awareness));
        let zenmode = flat(crate::DEFAULT_ZENMODE);

        // The old gate, which left every review-routed issue for a person.
        for (name, text) in [("heartbeat", &heartbeat), ("awareness", &awareness), ("zenmode", &zenmode)] {
            for gate in [
                "review-workspace gate",
                "never auto-merge",
                "human-bound",
                "human path",
                "must not merge it yourself",
                "not auto-merge it under Zen",
                "Skip review-workspace-routed",
                "no review workspace",
            ] {
                assert!(!text.contains(gate), "{name} is back to gating on a review workspace: {gate:?}");
            }
        }

        for rule in [
            "Under Zen, you own every handoff, review workspaces included.",
            "whether or not the project has a review workspace",
            "Hold an issue for the user only when they asked to review that one themselves.",
        ] {
            assert!(zenmode.contains(rule), "zenmode.md lacks {rule:?}");
        }
        for text in [&heartbeat, &awareness] {
            for rule in [
                // `## Review workspaces`
                "Who resolves a review-routed issue depends on Zen, not on the review workspace.",
                "an issue the user explicitly asked to review themselves: hold it in handoff",
                // The ready-marker rule, and the `ci` rule in both modes.
                "Under Zen it's yours, with or without a review workspace",
                "While Zen is off, the issue is the human's: do not merge it on a green CI",
                "the merge-conditions flow owns this issue, loaded on a review workspace or not",
                // `### Reaction rules under Zen`
                "instead of leaving the card for the user, whether or not the project has a review workspace",
                // Zen off and paused are as they were.
                "dispatch what the user promotes, leave handoffs for the user",
                "skip new auto-promotions but keep applying the merge-conditions flow",
            ] {
                assert!(text.contains(rule), "the orchestrator template lacks {rule:?}");
            }
        }
        // The CI backstop is a heartbeat sweep step, so only v1 has it.
        assert!(heartbeat.contains(
            "each issue in a handoff-category status with an open PR, on a review workspace or not"
        ));
        assert!(heartbeat.contains("while Zen is off leave the issue for the human"));

        // The limits on what Zen may finalize stay.
        for limit in [
            "All local_checks must have exit_code == 0",
            "merge_conflict.conflicts must be false",
            "diff_size.files <= 30",
            "danger_paths.matched must be empty",
            "If zen_may_accept is false, leave the issue for the user.",
            "Accept only research and planning results.",
            "accept_run: true",
        ] {
            assert!(zenmode.contains(limit), "zenmode.md lacks {limit:?}");
        }
    }

    /// Anti-drift guard for the docs/CLI mismatch that stalled a handoff:
    /// the orchestrator prompt once told the agent to run `shelbi review
    /// <id>`, but that subcommand was deleted in the Phase 2 tags+transitions
    /// refactor — running it now yields `unrecognized subcommand review`.
    /// Review loading is the tag-plus-transition model (human-driven from the
    /// sidebar), so no `shelbi review <…>` *invocation* may appear in the
    /// prompt. Corrective prose ("there is no `shelbi review` command") is
    /// deliberately allowed — only the placeholder-arg *usage* form is banned.
    #[test]
    fn orchestrator_template_does_not_invoke_deleted_review_command() {
        assert!(
            !DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains("shelbi review <"),
            "orchestrator prompt invokes the deleted `shelbi review` \
             subcommand — route review loads via status tags + transitions \
             instead (see site/content/docs/concepts/review-workspaces.mdx)"
        );
    }

    /// Fresh-project guard (remove-tmux cutover): tmux is gone from the product,
    /// so no shipped agent instruction / skill template may tell an agent to run
    /// a tmux command. A project scaffolded from these defaults inherits exactly
    /// this content, so this is the "fresh project has no tmux mentions" check.
    #[test]
    fn shipped_agent_templates_mention_no_tmux() {
        let templates = [
            ("orchestrator", DEFAULT_ORCHESTRATOR_INSTRUCTIONS),
            ("developer", DEFAULT_DEVELOPER_INSTRUCTIONS),
            ("review", DEFAULT_REVIEW_INSTRUCTIONS),
            ("qa", DEFAULT_QA_INSTRUCTIONS),
            ("security", DEFAULT_SECURITY_INSTRUCTIONS),
            ("adversarial", DEFAULT_ADVERSARIAL_INSTRUCTIONS),
            ("load-run skill", DEFAULT_REVIEW_LOAD_RUN_SKILL),
        ];
        for (name, text) in templates {
            assert!(
                !text.contains("tmux"),
                "the shipped `{name}` template still mentions tmux — agents drive \
                 the session backend (`shelbi session …`) now"
            );
        }
    }

    /// Sanity-check the developer prompt has the spec-required hooks
    /// (ready marker handoff, agents/_shared/preamble.md reference,
    /// the Phase 5 socket-emit paragraph) so a regression doesn't
    /// quietly ship a half-written prompt.
    #[test]
    fn developer_template_contains_required_hooks() {
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("ready marker"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("agents/_shared/preamble.md"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("skills"));
        // Phase 5: the same socket-emit paragraph covers hub and remote
        // workers — the only thing that differs between them is the
        // path `$SHELBI_HUB_SOCK` resolves to. All three tool variants
        // must be named so the agent can fall back gracefully when one
        // isn't on PATH.
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("$SHELBI_HUB_SOCK"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("nc -U"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("socat"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("python3"));
        // Retry-once-then-continue is the spec's loss-handling rule —
        // pin it so a future copy edit can't quietly drop the policy.
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("retry once"));
        // Rule 1: start every branch from a fresh primary — always fetch and
        // base on `origin/<primary>`, never the stale local ref.
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("Start every branch from a fresh primary"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("git fetch origin"));
        assert!(DEFAULT_DEVELOPER_INSTRUCTIONS.contains("origin/<primary>"));
    }

    /// The review charter (§6) must be explicit that the agent loads and
    /// brings up and does NOT modify code — plus carry the recipe-driven
    /// load/run mechanics (run the injected review recipe verbatim, bring
    /// nothing up when there is none, the ready signal) so a copy edit can't
    /// quietly gut the role's contract.
    #[test]
    fn review_template_contains_required_charter_language() {
        // Load-and-bring-up, not keep-coding — the whole point of the role.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("do not modify code"));
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("reviewable for a human"));
        // The human-requested-tweak carve-out must survive edits — it's the
        // sole case the review agent touches code.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("tweak"));
        // Rule 2: a human-requested tweak must be committed and pushed to the
        // branch — an uncommitted worktree edit is lost when the branch merges.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("Commit and push the tweak"));
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("lost when the branch merges"));
        // Load/run mechanics: the workflow's review recipe (injected into the
        // dispatch prompt) is the single source of truth, run verbatim. The
        // section header must match the injected one (`## Review recipe`).
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("Review recipe"));
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("verbatim"));
        // Medium-neutral: no server-centric framing anywhere in the charter.
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("serve recipe"),
            "charter must not use the server-centric `serve recipe` framing"
        );
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("diff-only"),
            "charter must not narrate a `diff-only` review"
        );
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("port 3000"),
            "charter must not use the `port 3000` framing"
        );
        // No-recipe path: bring nothing up and say nothing about it — the
        // whole point of the medium-agnostic rewrite.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("Bring **nothing** up"));
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("why no server came up"),
            "the no-recipe summary must not explain a missing server"
        );
        // The phantom project-config hook and the "$PORT arrives in the env"
        // contract are gone — an unset port must fail loudly, not silently
        // serve on a framework default.
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("review.setup"),
            "phantom review.setup config hook must be gone from the charter"
        );
        assert!(
            !DEFAULT_REVIEW_INSTRUCTIONS.contains("review.serve"),
            "phantom review.serve config hook must be gone from the charter"
        );
        // The ready signal + its verbs the board/orchestrator watch for.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("$SHELBI_HUB_SOCK"));
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("review_ready"));
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("review_loaded"));
        // Points the agent at its detection skill.
        assert!(DEFAULT_REVIEW_INSTRUCTIONS.contains("skills"));
    }

    /// The bundled load/run skill ships with valid frontmatter (Claude Code
    /// needs `name:` + `description:` to load it) and teaches the recipe-driven
    /// contract: run the injected review recipe verbatim, bring nothing up when
    /// there is none, never auto-detect a framework or an undeclared port.
    #[test]
    fn review_load_run_skill_has_frontmatter_and_recipe_contract() {
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.starts_with("---"));
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("name: load-run-detection"));
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("description:"));
        // Recipe-driven: the review recipe is the source of truth, run verbatim.
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("Review recipe"));
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("verbatim"));
        // Medium-neutral no-recipe path: bring nothing up, no server framing.
        assert!(DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("Bring **nothing** up"));
        assert!(
            !DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("diff-only"),
            "skill must not use the `diff-only` framing"
        );
        assert!(
            !DEFAULT_REVIEW_LOAD_RUN_SKILL.contains("port 3000"),
            "skill must not use the `port 3000` framing"
        );
    }

    /// `shelbi init` materializes the review agent alongside the others,
    /// including its bundled `load-run-detection` skill (mirrors the
    /// developer materialize test).
    #[test]
    fn materialize_ships_review_agent_with_load_run_skill() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        assert_eq!(
            fs::read_to_string(agent_instructions_path("p", REVIEW_AGENT).unwrap()).unwrap(),
            DEFAULT_REVIEW_INSTRUCTIONS
        );
        let skill = agent_skills_dir("p", REVIEW_AGENT)
            .unwrap()
            .join("load-run-detection/SKILL.md");
        assert!(skill.is_file(), "review skill missing");
        assert_eq!(
            fs::read_to_string(&skill).unwrap(),
            DEFAULT_REVIEW_LOAD_RUN_SKILL
        );
        // Review is a Claude-Code role → ships the shared settings.json.
        assert!(agent_settings_path("p", REVIEW_AGENT).unwrap().is_file());

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: a review workspace from a shelbi that predates the
    /// bundled skill (or whose user deleted it) self-heals by dropping the
    /// skill back in. Mirrors the settings-file self-heal seam.
    #[test]
    fn self_heal_recreates_missing_review_skill() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let skill = agent_skills_dir("p", REVIEW_AGENT)
            .unwrap()
            .join("load-run-detection/SKILL.md");
        fs::remove_file(&skill).unwrap();
        assert!(!skill.exists());

        self_heal_default_agents("p").unwrap();
        assert!(skill.is_file(), "review skill should be recreated");
        assert_eq!(
            fs::read_to_string(&skill).unwrap(),
            DEFAULT_REVIEW_LOAD_RUN_SKILL
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: a user-edited review skill is preserved — self-heal
    /// only intervenes when the file is missing (same contract as the
    /// per-role settings.json).
    #[test]
    fn self_heal_preserves_user_edited_review_skill() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let skill = agent_skills_dir("p", REVIEW_AGENT)
            .unwrap()
            .join("load-run-detection/SKILL.md");
        let custom = "---\nname: load-run-detection\n---\nmy local heuristics\n";
        fs::write(&skill, custom).unwrap();

        self_heal_default_agents("p").unwrap();
        assert_eq!(fs::read_to_string(&skill).unwrap(), custom);

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: user-edited review `instructions.md` is preserved
    /// byte-for-byte and the divergence notice fires once — same contract
    /// as the orchestrator/developer agents.
    #[test]
    fn self_heal_preserves_user_edited_review_instructions() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let custom = "# my review agent\nlocal serve rules\n";
        let path = agent_instructions_path("p", REVIEW_AGENT).unwrap();
        fs::write(&path, custom).unwrap();

        let outcomes = self_heal_default_agents("p").unwrap();
        let preserved = outcomes.iter().find(|o| o.agent() == REVIEW_AGENT).unwrap();
        assert_eq!(
            preserved,
            &AgentMaterializeOutcome::Preserved {
                agent: REVIEW_AGENT.to_string(),
                first_notice: true,
            }
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), custom);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn orchestrator_handoff_path_is_the_state_roots_handoff_md() {
        // The one handoff file: `<project>/handoff.md`, the path the
        // orchestrator (running with cwd = project dir) sees its instructions
        // and the request name, and the one `shelbi status --handoff` reads.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let path = orchestrator_handoff_path("p").unwrap();
        assert_eq!(path, project_dir("p").unwrap().join("handoff.md"));
        assert_eq!(ORCHESTRATOR_HANDOFF_REL, "handoff.md");

        std::env::remove_var("SHELBI_HOME");
    }

    /// Write `contents` at `path` (creating its directory) with an mtime
    /// `age_secs` in the past, so a test can order files by age.
    fn write_aged(path: &Path, contents: &str, age_secs: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
        let at = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
        fs::File::options().write(true).open(path).unwrap().set_modified(at).unwrap();
    }

    /// The names in `dir`, sorted: on a case-insensitive filesystem only the
    /// listing shows whether a file is `handoff.md` or `HANDOFF.md`.
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn a_pre_upgrade_agents_dir_handoff_is_claimed_from_handoff_md() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = project_dir("p").unwrap();
        let legacy = dir.join("agents/orchestrator/handoff.md");
        write_aged(&legacy, "from before the upgrade\n", 60);

        let claim = claim_orchestrator_handoff("p").unwrap().expect("migrated");
        assert_eq!(claim.contents(), "from before the upgrade\n");
        assert!(!legacy.exists(), "the legacy file moved, it wasn't copied");
        claim.restore();
        assert_eq!(
            fs::read_to_string(dir.join("handoff.md")).unwrap(),
            "from before the upgrade\n"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_pre_upgrade_handoff_md_in_capitals_is_renamed_in_place() {
        // `HANDOFF.md` and `handoff.md` are the same file on a case-insensitive
        // filesystem; the migration still leaves it under the one name.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = project_dir("p").unwrap();
        write_aged(&dir.join("HANDOFF.md"), "capitals\n", 60);

        let moved = migrate_legacy_orchestrator_handoff("p").unwrap();
        assert_eq!(moved, Some(dir.join("HANDOFF.md")));
        assert_eq!(names_in(&dir), vec!["handoff.md"]);
        assert_eq!(fs::read_to_string(dir.join("handoff.md")).unwrap(), "capitals\n");
        // Nothing left to migrate.
        assert_eq!(migrate_legacy_orchestrator_handoff("p").unwrap(), None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn the_newest_handoff_wins_the_migration_and_the_rest_are_deleted() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = project_dir("p").unwrap();
        let legacy = dir.join("agents/orchestrator/handoff.md");
        let legacy_claimed = dir.join("agents/orchestrator/handoff.md.claimed");
        write_aged(&legacy, "older\n", 300);
        write_aged(&legacy_claimed, "newest\n", 10);
        write_aged(&dir.join("HANDOFF.md"), "oldest\n", 900);

        let claim = claim_orchestrator_handoff("p").unwrap().unwrap();
        assert_eq!(claim.contents(), "newest\n");
        assert!(!legacy.exists() && !legacy_claimed.exists());
        claim.commit();
        assert_eq!(
            names_in(&dir),
            vec!["agents"],
            "every legacy file is gone once the winner is delivered",
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_handoff_md_newer_than_a_leftover_keeps_its_place() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = project_dir("p").unwrap();
        let legacy = dir.join("agents/orchestrator/handoff.md");
        write_aged(&legacy, "stale\n", 600);
        write_aged(&dir.join("handoff.md"), "fresh\n", 5);

        assert_eq!(migrate_legacy_orchestrator_handoff("p").unwrap(), None);
        assert!(!legacy.exists(), "the losing leftover is deleted");
        assert_eq!(fs::read_to_string(dir.join("handoff.md")).unwrap(), "fresh\n");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn discarding_also_clears_pre_upgrade_leftovers() {
        // The request path discards before it asks, so a leftover at a legacy
        // location can neither satisfy its poll nor reach a later launch.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = project_dir("p").unwrap();
        write_aged(&dir.join("agents/orchestrator/handoff.md"), "stale\n", 60);
        write_aged(&dir.join("HANDOFF.md"), "stale\n", 30);

        discard_orchestrator_handoff("p").unwrap();
        assert_eq!(names_in(&dir), vec!["agents"]);
        assert!(names_in(&dir.join("agents/orchestrator")).is_empty());

        std::env::remove_var("SHELBI_HOME");
    }

    /// A fresh `SHELBI_HOME` with `contents` as the handoff for project `p`.
    /// Returns the live path and the path a claim moves it to.
    fn seed_handoff(contents: &str) -> (PathBuf, PathBuf) {
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let path = orchestrator_handoff_path("p").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, contents).unwrap();
        let claimed = claimed_handoff_path(&path);
        (path, claimed)
    }

    #[test]
    fn a_committed_claim_deletes_the_handoff() {
        // Handoff is one-shot: once the launch is up, a second launch must not
        // replay stale state.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (path, claimed) = seed_handoff("in-flight: X\n");

        let claim = claim_orchestrator_handoff("p").unwrap().expect("a handoff");
        assert_eq!(claim.contents(), "in-flight: X\n");
        assert!(!path.exists(), "the claim moves handoff.md aside");
        assert!(claimed.exists());

        claim.commit();
        assert!(!path.exists() && !claimed.exists());
        assert!(claim_orchestrator_handoff("p").unwrap().is_none());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_restored_or_dropped_claim_puts_the_handoff_back() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (path, claimed) = seed_handoff("in-flight: X\n");

        claim_orchestrator_handoff("p").unwrap().unwrap().restore();
        assert_eq!(fs::read_to_string(&path).unwrap(), "in-flight: X\n");
        assert!(!claimed.exists());

        // An early return or a panic in the launch drops the claim unsettled.
        drop(claim_orchestrator_handoff("p").unwrap().unwrap());
        assert_eq!(fs::read_to_string(&path).unwrap(), "in-flight: X\n");
        assert!(!claimed.exists());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_claim_abandoned_by_a_dead_launcher_is_recovered() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (path, claimed) = seed_handoff("in-flight: X\n");
        // What a launcher that died mid-launch leaves behind.
        fs::rename(&path, &claimed).unwrap();

        let claim = claim_orchestrator_handoff("p").unwrap().expect("recovered");
        assert_eq!(claim.contents(), "in-flight: X\n");
        claim.restore();
        assert_eq!(fs::read_to_string(&path).unwrap(), "in-flight: X\n");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn a_newer_handoff_beats_an_abandoned_claim() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (_, claimed) = seed_handoff("fresh\n");
        fs::write(&claimed, "stale\n").unwrap();

        let claim = claim_orchestrator_handoff("p").unwrap().unwrap();
        assert_eq!(claim.contents(), "fresh\n");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn restoring_never_overwrites_a_newer_handoff() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (path, claimed) = seed_handoff("old\n");

        let claim = claim_orchestrator_handoff("p").unwrap().unwrap();
        fs::write(&path, "new\n").unwrap();
        claim.restore();

        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert!(!claimed.exists());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn claiming_returns_none_when_absent() {
        // Cold-start case: no handoff on disk is normal, not an error.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        assert!(claim_orchestrator_handoff("p").unwrap().is_none());

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn discarding_removes_live_and_claimed_handoffs() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let (path, claimed) = seed_handoff("live\n");
        fs::write(&claimed, "abandoned\n").unwrap();

        discard_orchestrator_handoff("p").unwrap();
        assert!(!path.exists() && !claimed.exists());
        // Nothing on disk is fine too.
        discard_orchestrator_handoff("p").unwrap();

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_agents_returns_empty_when_directory_missing() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        assert!(list_agents("p").unwrap().is_empty());
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn list_agents_returns_subdirs_sorted_and_skips_files_and_reserved_prefixes() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        let dir = crate::agents_dir("p").unwrap();
        fs::create_dir_all(dir.join("zeta")).unwrap();
        fs::create_dir_all(dir.join("alpha")).unwrap();
        fs::create_dir_all(dir.join(".hidden")).unwrap();
        fs::create_dir_all(dir.join("_shared")).unwrap();
        // Stray file at the top of agents/ — must not appear in the listing.
        fs::write(dir.join("README.md"), "ignore me").unwrap();

        let got = list_agents("p").unwrap();
        assert_eq!(got, vec!["alpha".to_string(), "zeta".to_string()]);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn count_agent_skills_counts_md_files_only_non_recursively() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        materialize_default_agents("p").unwrap();
        let skills = agent_skills_dir("p", DEVELOPER_AGENT).unwrap();
        fs::write(skills.join("a.md"), "x").unwrap();
        fs::write(skills.join("b.md"), "x").unwrap();
        // .txt should be ignored.
        fs::write(skills.join("c.txt"), "x").unwrap();
        // Hidden file ignored.
        fs::write(skills.join(".swp"), "x").unwrap();
        // Subdirectory's contents are NOT counted (non-recursive contract).
        fs::create_dir_all(skills.join("nested")).unwrap();
        fs::write(skills.join("nested/deep.md"), "x").unwrap();

        assert_eq!(count_agent_skills("p", DEVELOPER_AGENT).unwrap(), 2);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn count_agent_skills_zero_when_skills_dir_absent() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);
        assert_eq!(count_agent_skills("p", "ghost").unwrap(), 0);
        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn is_default_agent_only_recognizes_bundled_names() {
        assert!(is_default_agent(ORCHESTRATOR_AGENT));
        assert!(is_default_agent(DEVELOPER_AGENT));
        assert!(is_default_agent(REVIEW_AGENT));
        assert!(is_default_agent(QA_AGENT));
        assert!(is_default_agent(SECURITY_AGENT));
        assert!(is_default_agent(ADVERSARIAL_AGENT));
        assert!(!is_default_agent("ghost"));
        assert!(!is_default_agent(""));
    }

    #[test]
    fn default_agent_body_matches_const_for_bundled_defaults() {
        assert_eq!(
            default_agent_body(ORCHESTRATOR_AGENT),
            Some(DEFAULT_ORCHESTRATOR_INSTRUCTIONS),
        );
        assert_eq!(
            default_agent_body(DEVELOPER_AGENT),
            Some(DEFAULT_DEVELOPER_INSTRUCTIONS),
        );
        assert_eq!(
            default_agent_body(REVIEW_AGENT),
            Some(DEFAULT_REVIEW_INSTRUCTIONS),
        );
        assert_eq!(default_agent_body(QA_AGENT), Some(DEFAULT_QA_INSTRUCTIONS));
        assert_eq!(
            default_agent_body(SECURITY_AGENT),
            Some(DEFAULT_SECURITY_INSTRUCTIONS),
        );
        assert_eq!(
            default_agent_body(ADVERSARIAL_AGENT),
            Some(DEFAULT_ADVERSARIAL_INSTRUCTIONS),
        );
        assert_eq!(default_agent_body("ghost"), None);
    }

    /// Both default agents currently run on Claude Code, so both ship a
    /// settings template. The deploy path reads this via
    /// [`default_agent_settings`] to decide whether to use the per-role
    /// file or fall back to the project-wide workspace-settings.
    #[test]
    fn default_agent_settings_returns_shared_template_for_claude_roles() {
        assert_eq!(
            default_agent_settings(ORCHESTRATOR_AGENT),
            Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        );
        assert_eq!(
            default_agent_settings(DEVELOPER_AGENT),
            Some(DEFAULT_WORKSPACE_SETTINGS_TEMPLATE),
        );
        // The review agent ships the no-edit variant (deny block + hooks).
        assert_eq!(
            default_agent_settings(REVIEW_AGENT),
            Some(DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE),
        );
        assert_eq!(default_agent_settings("ghost"), None);
    }

    /// The review agent's no-edit posture must be a `permissions.deny` block on
    /// the edit tools — the enforcement Claude honors — not a plan/read-only
    /// launch mode that would block its build/serve steps.
    #[test]
    fn review_settings_template_denies_edit_tools() {
        let v: serde_json::Value =
            serde_json::from_str(DEFAULT_REVIEW_WORKSPACE_SETTINGS_TEMPLATE).unwrap();
        let deny = v["permissions"]["deny"].as_array().unwrap();
        for tool in ["Edit", "Write", "NotebookEdit"] {
            assert!(
                deny.iter().any(|d| d == tool),
                "review settings must deny {tool}: {v}"
            );
        }
        // It still carries the pane-state hooks (it's a working agent, not a
        // muted one).
        assert!(v["hooks"]["Stop"].is_array());
    }

    #[test]
    fn agent_workspace_dir_rejects_traversal_names() {
        // The accepted name resolves under the hub root, so mount a throwaway
        // home rather than reading the live `~/.shelbi`.
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Residual chokepoint hardening (Shelbi ContextStore
        // docs/planning:reviews/adversarial-2026-07/state-runtime.md F14): a `..`/absolute/
        // separator agent name must not escape the project's `agents/` dir.
        for bad in ["..", "../evil", "a/b", "/abs", "nested/../escape", ""] {
            assert!(
                agent_workspace_dir("p", bad).is_err(),
                "agent_workspace_dir should reject `{bad}`"
            );
        }
        // A normal single-component name still resolves.
        assert!(agent_workspace_dir("p", "developer").is_ok());

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi init` happy path for per-role settings.json: both default
    /// Claude-Code agents land with their `settings.json` containing the
    /// SessionStart + Stop hook adapters. This is the file the deploy path
    /// prefers over the project-wide workspace-settings template on each task
    /// dispatch (Phase 7).
    #[test]
    fn materialize_writes_per_role_settings_json_with_message_hooks() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        for name in [ORCHESTRATOR_AGENT, DEVELOPER_AGENT] {
            let settings = agent_settings_path("p", name).unwrap();
            assert!(settings.is_file(), "{name}: settings.json missing");
            let body = fs::read_to_string(&settings).unwrap();
            assert!(body.contains("SessionStart"), "{name} missing SessionStart");
            assert!(
                body.contains(".shelbi/hooks/session-start.sh"),
                "{name} missing SessionStart hook adapter"
            );
            assert!(
                body.contains(".shelbi/hooks/stop.sh"),
                "{name} missing Stop message-inject hook adapter"
            );
            assert!(
                !body.contains(".shelbi/messages/$TASK_ID.tail.d"),
                "{name} should not inline Shelbi hook bodies"
            );
        }

        std::env::remove_var("SHELBI_HOME");
    }

    /// `shelbi reload`: a workspace from a pre-Phase-7 shelbi (no
    /// settings.json) self-heals by dropping the bundled default back
    /// in. User edits to `instructions.md` are not what triggers this —
    /// the settings file is a separate self-heal seam.
    #[test]
    fn self_heal_recreates_missing_per_role_settings_json() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        // Simulate a pre-Phase-7 install: the workspace is fully
        // materialized but no settings.json was ever written.
        let settings = agent_settings_path("p", DEVELOPER_AGENT).unwrap();
        fs::remove_file(&settings).unwrap();
        assert!(!settings.exists());

        self_heal_default_agents("p").unwrap();
        assert!(settings.is_file(), "settings.json should be recreated");
        assert_eq!(
            fs::read_to_string(&settings).unwrap(),
            DEFAULT_WORKSPACE_SETTINGS_TEMPLATE,
        );

        std::env::remove_var("SHELBI_HOME");
    }

    /// User-edited `settings.json` (e.g. they added a project-specific
    /// hook) is preserved by `shelbi reload`. Self-heal only intervenes
    /// when the file is missing.
    #[test]
    fn self_heal_preserves_user_edited_settings_json() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        materialize_default_agents("p").unwrap();
        let settings = agent_settings_path("p", DEVELOPER_AGENT).unwrap();
        let custom = "{ \"hooks\": { \"PostToolUse\": [] } }\n";
        fs::write(&settings, custom).unwrap();

        self_heal_default_agents("p").unwrap();
        assert_eq!(fs::read_to_string(&settings).unwrap(), custom);

        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance criterion (b): missing `agents/_shared/preamble.md` is
    /// a no-op — the agent's own `instructions.md` flows through
    /// verbatim.
    #[test]
    fn compose_agent_prompt_returns_just_instructions_when_preamble_absent() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let workspace = agent_workspace_dir("p", "developer").unwrap();
        ensure_dir(&workspace).unwrap();
        fs::write(
            agent_instructions_path("p", "developer").unwrap(),
            "# Developer\nbody\n",
        )
        .unwrap();
        // Sanity: no _shared/ dir on disk.
        assert!(!agent_shared_preamble_path("p").unwrap().exists());

        let composed = compose_agent_prompt("p", "developer").unwrap();
        assert_eq!(composed, "# Developer\nbody\n");
        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance criterion (a): when `agents/_shared/preamble.md`
    /// exists, its contents land before the agent's `instructions.md`
    /// with a single blank line between them so a heading at the top
    /// of `instructions.md` doesn't collide with the preamble's tail.
    #[test]
    fn compose_agent_prompt_prepends_preamble_with_blank_separator() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let workspace = agent_workspace_dir("p", "developer").unwrap();
        ensure_dir(&workspace).unwrap();
        fs::write(
            agent_instructions_path("p", "developer").unwrap(),
            "# Developer\nbody\n",
        )
        .unwrap();
        let preamble_path = agent_shared_preamble_path("p").unwrap();
        ensure_dir(preamble_path.parent().unwrap()).unwrap();
        fs::write(&preamble_path, "project monorepo overview\n").unwrap();

        let composed = compose_agent_prompt("p", "developer").unwrap();
        assert_eq!(
            composed, "project monorepo overview\n\n# Developer\nbody\n",
            "preamble must come first, blank line separator, then instructions"
        );
        std::env::remove_var("SHELBI_HOME");
    }

    /// Preamble that doesn't end with a newline still gets a clean
    /// blank-line separator before the agent body. Otherwise the
    /// composed text would read `preamble# Developer` and the agent's
    /// heading would be mis-rendered.
    #[test]
    fn compose_agent_prompt_normalizes_preamble_missing_trailing_newline() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        let workspace = agent_workspace_dir("p", "developer").unwrap();
        ensure_dir(&workspace).unwrap();
        fs::write(
            agent_instructions_path("p", "developer").unwrap(),
            "# Developer\n",
        )
        .unwrap();
        let preamble_path = agent_shared_preamble_path("p").unwrap();
        ensure_dir(preamble_path.parent().unwrap()).unwrap();
        // NB: no trailing \n in the preamble body.
        fs::write(&preamble_path, "preamble").unwrap();

        let composed = compose_agent_prompt("p", "developer").unwrap();
        assert_eq!(composed, "preamble\n\n# Developer\n");
        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance criterion (c): the migration hint fires exactly once
    /// per orchestrator session when a legacy CLAUDE.md is present.
    /// Reset clears the latch so the next session re-emits.
    #[test]
    fn maybe_emit_claude_md_migration_hint_is_one_shot_per_session() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // Seed a legacy CLAUDE.md at the project workdir.
        let path = legacy_claude_md_path("p").unwrap();
        ensure_dir(path.parent().unwrap()).unwrap();
        fs::write(&path, "old orchestrator prompt\n").unwrap();

        // First emission flips the latch.
        maybe_emit_claude_md_migration_hint("p").unwrap();
        assert!(read_state("p").unwrap().claude_md_migration_hinted);

        // Subsequent calls in the same session are no-ops — flag stays
        // set, no extra writes.
        maybe_emit_claude_md_migration_hint("p").unwrap();
        assert!(read_state("p").unwrap().claude_md_migration_hinted);

        // Reset (called at orch_start) re-arms emission for the new
        // session.
        reset_claude_md_migration_hint("p").unwrap();
        assert!(!read_state("p").unwrap().claude_md_migration_hinted);

        // After reset, the next emission re-flips the latch.
        maybe_emit_claude_md_migration_hint("p").unwrap();
        assert!(read_state("p").unwrap().claude_md_migration_hinted);

        std::env::remove_var("SHELBI_HOME");
    }

    /// Acceptance criterion (d): the migration hint does NOT fire when
    /// no legacy CLAUDE.md is present at the project root.
    #[test]
    fn maybe_emit_claude_md_migration_hint_does_not_fire_when_file_absent() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No CLAUDE.md at the project workdir — the only place we look.
        let path = legacy_claude_md_path("p").unwrap();
        assert!(!path.exists());

        maybe_emit_claude_md_migration_hint("p").unwrap();
        // Latch stays unset so a CLAUDE.md that appears later (e.g.
        // user pulls a teammate's branch) is still detected.
        assert!(!read_state("p").unwrap().claude_md_migration_hinted);

        std::env::remove_var("SHELBI_HOME");
    }

    /// Reset is a no-op when the latch is already clear — important so
    /// orch_start doesn't dirty `state.json` (and the resulting write
    /// can't race) on every cold start.
    #[test]
    fn reset_claude_md_migration_hint_is_noop_when_already_clear() {
        let _g = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        std::env::set_var("SHELBI_HOME", &home);

        // No prior emission, so the flag is clear.
        assert!(!read_state("p").unwrap().claude_md_migration_hinted);
        // Reset must not panic, must not write, must not flip the flag.
        reset_claude_md_migration_hint("p").unwrap();
        assert!(!read_state("p").unwrap().claude_md_migration_hinted);
        // state.json was never created since nothing was dirty.
        assert!(!crate::state_path("p").unwrap().exists());

        std::env::remove_var("SHELBI_HOME");
    }
}
