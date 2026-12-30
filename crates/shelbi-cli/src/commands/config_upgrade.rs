//! Version-agnostic config **validate-and-upgrade** pass (detection +
//! classification).
//!
//! Users may be sitting on a config authored by *any* past release, and no
//! Shelbi config carries a schema version — so every finding here is decided
//! by **content sniffing**, never by a version number. The pass reuses the
//! surface enumeration in [`super::config_surfaces`] (the single place that
//! knows what a Shelbi-owned config file is) and runs deprecation-specific
//! sniffers over each live file.
//!
//! Each finding is classified under the project directive
//! (2026-08-12): *anything that can self-heal, should — automatically;
//! anything that requires judgment is handed to the orchestrator*:
//!
//! * [`Classification::AutoHeal`] — a deterministic, non-lossy, unambiguous
//!   rewrite exists. The on-start pass applies these itself (the write-back
//!   lives in [`super::config_upgrade_apply`]).
//! * [`Classification::NeedsJudgment`] — ambiguous, potentially lossy, or the
//!   correct target isn't mechanically determinable. Never auto-applied;
//!   written to the orchestrator channel to surface to the user. When unsure, a
//!   finding lands here rather than risk a lossy auto-heal.
//!
//! ## Where this module sits in the pass
//!
//! This module owns **detection + classification** and the **emit** step. The
//! full on-start pass ([`run_and_emit`]) runs on hub start and `shelbi reload`:
//! it detects, applies every auto-heal via [`super::config_upgrade_apply`],
//! re-detects the residual, discloses a `config-upgrade` line per project on
//! `events.log`, and writes the residual to the structured findings file
//! ([`FINDINGS_FILE`]) the orchestrator ingests at boot. The needs-judgment
//! half of that file is the channel the orchestrator surfaces to the user; a
//! single approved finding is then applied via
//! [`super::config_upgrade_apply::apply_single_finding`] (the targeted
//! `shelbi config upgrade --apply-finding <id>` path).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use yaml_serde::Value;
use shelbi_core::{
    validate_project_name, Column, Produces, ProjectStatuses, StatusCategory, Workflow,
    LOCAL_PROJECT_FIELDS, SHARED_PROJECT_FIELDS,
};

use super::config_surfaces::{live_entries, locate_key, InventoryEntry, Location, SurfaceFormat};

mod review_gate;

/// Bumped when the on-disk findings file (`FINDINGS_FILE`) changes shape so a
/// mismatched orchestrator can refuse an unknown schema instead of
/// mis-parsing it. Bumped to 2 in slice 3: each finding now carries a stable
/// `id` (for the targeted `--apply-finding` path) and a `rationale`.
pub const FINDINGS_SCHEMA_VERSION: u32 = 2;

/// Findings file the orchestrator ingests at boot. Lives at the top of
/// `~/.shelbi/` next to `events.log`; removed by the pass when a project set is
/// fully clean so a stale file never lingers.
pub const FINDINGS_FILE: &str = "config-upgrade-findings.json";

/// Whether a finding can be healed automatically or needs a human decision.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Classification {
    /// A deterministic, non-lossy rewrite exists — a later slice applies it.
    AutoHeal,
    /// Ambiguous / potentially lossy — routed to the orchestrator for the
    /// user to resolve.
    NeedsJudgment,
}

impl Classification {
    fn as_str(self) -> &'static str {
        match self {
            Classification::AutoHeal => "auto_heal",
            Classification::NeedsJudgment => "needs_judgment",
        }
    }
}

/// One deprecation detected on one config surface.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpgradeFinding {
    /// Stable content-derived handle for this finding, unique within a report
    /// and identical across restarts for the same still-unresolved finding.
    /// The token the orchestrator passes to `shelbi config upgrade
    /// --apply-finding <id>` once the user approves a needs-judgment fix.
    pub id: String,
    /// The surface's stable id from the inventory (`project.<name>.workflow.task`).
    pub logical_id: String,
    /// `global` or `project:<name>` — lets the orchestrator group per project.
    pub scope: String,
    /// Live canonical path of the file the finding is in.
    pub file: PathBuf,
    pub location: Location,
    pub classification: Classification,
    /// Stable machine token for the deprecation kind.
    pub code: String,
    /// What is deprecated (the legacy form), in one line.
    pub message: String,
    /// The rewrite an auto-heal would apply, or the decision a human must make.
    pub proposed_fix: String,
    /// Why this finding needs judgment — the reason it can't self-heal.
    /// Empty for [`Classification::AutoHeal`] findings (they carry no such
    /// question); populated for [`Classification::NeedsJudgment`].
    pub rationale: String,
}

/// The whole pass's result over a selected project set.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpgradeReport {
    pub schema_version: u32,
    pub shelbi_version: String,
    pub findings: Vec<UpgradeFinding>,
}

impl UpgradeReport {
    pub fn is_empty(&self) -> bool {
        self.findings.is_empty()
    }

    pub fn auto_heal_count(&self) -> usize {
        self.count(Classification::AutoHeal)
    }

    pub fn needs_judgment_count(&self) -> usize {
        self.count(Classification::NeedsJudgment)
    }

    fn count(&self, class: Classification) -> usize {
        self.findings
            .iter()
            .filter(|f| f.classification == class)
            .count()
    }
}

// ---------------------------------------------------------------------------
// Public entry points

/// Absolute path of the orchestrator-handoff findings file.
pub fn findings_path() -> Result<PathBuf> {
    Ok(shelbi_state::shelbi_home()?.join(FINDINGS_FILE))
}

/// Read the persisted findings file written by the on-start pass ([`emit`]).
/// Returns `Ok(None)` when no file is present (a clean config left none), and
/// errors only on a present-but-unreadable / schema-mismatched file so a stale
/// format never silently mis-parses.
///
/// Test-only: the CLI's `--needs-judgment` view detects live rather than
/// replaying this frozen snapshot (a replayed snapshot keeps listing a finding
/// the user has since fixed). The file itself is still written by [`emit`] as
/// the boot-time record behind the `events.log` disclosure; this reader exists
/// so tests can assert what that pass persisted.
#[cfg(test)]
pub fn load_findings() -> Result<Option<UpgradeReport>> {
    let path = findings_path()?;
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let report: UpgradeReport = serde_json::from_slice(&bytes)
        .with_context(|| format!("parsing {}", path.display()))?;
    if report.schema_version != FINDINGS_SCHEMA_VERSION {
        anyhow::bail!(
            "{} is schema v{} but this shelbi understands v{}; rerun `shelbi reload` \
             (or hub start) to regenerate it",
            path.display(),
            report.schema_version,
            FINDINGS_SCHEMA_VERSION
        );
    }
    Ok(Some(report))
}

/// Project a report down to only its [`Classification::NeedsJudgment`] findings —
/// the half of the channel the orchestrator surfaces to the user. Order is
/// preserved from the source report (already sorted by file/location/code).
pub fn needs_judgment_report(report: &UpgradeReport) -> UpgradeReport {
    UpgradeReport {
        schema_version: report.schema_version,
        shelbi_version: report.shelbi_version.clone(),
        findings: report
            .findings
            .iter()
            .filter(|f| f.classification == Classification::NeedsJudgment)
            .cloned()
            .collect(),
    }
}

/// Detect (and classify) every deprecation across `projects` plus the shared
/// global surfaces. Read-only.
pub fn detect(projects: &[String]) -> Result<UpgradeReport> {
    let entries = live_entries(projects)?;
    let mut findings = Vec::new();
    for entry in &entries {
        sniff_entry(entry, &mut findings);
    }
    // File-shape (sibling-rename) sniffers work off the entry set as a whole.
    sniff_renamed_siblings(&entries, &mut findings);
    // The Zen finalize sniffer is per-project and cross-surface (it correlates a
    // prose surface with the project's workflow transitions), so it also runs
    // over the whole entry set rather than one surface at a time.
    sniff_zen_finalize(&entries, &mut findings);
    // Rust-track developer prose missing the MSRV-check reminder — cross-surface
    // because the Rust gate is derived from the project's other surfaces.
    sniff_dev_msrv_guidance(&entries, &mut findings);
    // Missing lifecycle-owned shipped defaults added in a newer release —
    // materialize them into projects that predate the addition.
    sniff_missing_lifecycle_defaults(&entries, &mut findings);
    // Reads each project's checkout and PR records, not only its config.
    sniff_git_host(&entries, &mut findings);
    // Runtime state, not a config surface, so it reads the hub root directly.
    sniff_legacy_workspace_state(&mut findings);

    findings.sort_by(|a, b| {
        (&a.file, a.location.line, a.location.column, &a.code).cmp(&(
            &b.file,
            b.location.line,
            b.location.column,
            &b.code,
        ))
    });
    Ok(UpgradeReport {
        schema_version: FINDINGS_SCHEMA_VERSION,
        shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
        findings,
    })
}

/// Outcome of a full validate-and-upgrade pass: the auto-heal write-backs that
/// were applied this run, plus the *residual* report (what still needs
/// attention after healing — needs-judgment findings and any auto-heal a
/// best-effort apply had to skip). On a clean config both are empty.
#[derive(Debug)]
pub struct UpgradeOutcome {
    pub applied: Vec<super::config_upgrade_apply::AppliedChange>,
    pub residual: UpgradeReport,
}

impl Default for UpgradeOutcome {
    fn default() -> Self {
        Self {
            applied: Vec::new(),
            residual: empty_report(),
        }
    }
}

/// Run the pass for one project (plus the shared global surfaces): detect,
/// apply every auto-heal, and emit the residual findings. Best-effort: a
/// detection or emission error is logged and swallowed so the caller's primary
/// job (reload, serve) is never blocked.
pub fn run_for_project(project: &str) -> UpgradeOutcome {
    run_and_emit(&[project.to_string()])
}

/// Whole-hub startup pass: detect + auto-heal across every registered project,
/// then emit. Best-effort — never propagates, so a broken config on one
/// project can't stop the daemon from serving.
pub fn run_startup_pass() -> UpgradeOutcome {
    let projects = match super::config_surfaces::discover_project_names() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("shelbi config-upgrade: could not enumerate projects: {e}");
            return UpgradeOutcome::default();
        }
    };
    run_and_emit(&projects)
}

/// Detect, apply auto-heals, re-detect the residual, and emit it.
///
/// Ordering is deliberate: **detect → apply → re-detect → emit**. Applying
/// before the emit means the orchestrator-handoff findings file and the
/// events.log summary reflect the *post-heal* state — a form that auto-healed
/// this run is not re-surfaced to the orchestrator. Only `AutoHeal` findings
/// are applied here; `NeedsJudgment` findings are left for slice 3's
/// orchestrator channel. The re-detect doubles as the idempotency contract: on
/// a config that's already current (or a second consecutive run) `apply`
/// writes nothing and the residual equals the initial detection.
fn run_and_emit(projects: &[String]) -> UpgradeOutcome {
    let before = match detect(projects) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("shelbi config-upgrade: detection failed: {e}");
            return UpgradeOutcome::default();
        }
    };
    let applied = super::config_upgrade_apply::apply_auto_heal(projects, &before);
    // Re-detect only when something actually changed; otherwise the initial
    // report already is the residual (and re-reading disk would be wasted work).
    let residual = if applied.is_empty() {
        before
    } else {
        match detect(projects) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("shelbi config-upgrade: post-heal re-detection failed: {e}");
                before
            }
        }
    };
    if let Err(e) = emit(&residual) {
        eprintln!("shelbi config-upgrade: emitting findings failed: {e}");
    }
    UpgradeOutcome { applied, residual }
}

fn empty_report() -> UpgradeReport {
    UpgradeReport {
        schema_version: FINDINGS_SCHEMA_VERSION,
        shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
        findings: Vec::new(),
    }
}

/// Persist the findings for orchestrator ingestion and disclose a
/// `config-upgrade` line per affected project on `events.log`.
///
/// The findings file is written whenever there are findings and **removed**
/// when the set is clean, so a run that fixes the last deprecation clears the
/// stale file the orchestrator would otherwise keep re-surfacing.
pub fn emit(report: &UpgradeReport) -> Result<()> {
    let path = findings_path()?;
    if report.is_empty() {
        // Clean: drop any stale findings file so the orchestrator stops
        // surfacing already-resolved deprecations.
        if path.exists() {
            std::fs::remove_file(&path)
                .with_context(|| format!("removing stale {}", path.display()))?;
        }
        return Ok(());
    }
    let json = serde_json::to_vec_pretty(report).context("serializing upgrade findings")?;
    std::fs::write(&path, json).with_context(|| format!("writing {}", path.display()))?;

    for (scope_project, auto, judg) in per_project_counts(report) {
        // `scope_project` is either "global" or a validated project id; both
        // are events.log-token-safe. Build the body directly so we can carry
        // two count fields (append_project_event only carries one `reason=`).
        let body = format!(
            "project={scope_project} config-upgrade auto_heal={auto} needs_judgment={judg}"
        );
        if let Err(e) = shelbi_state::emit_event_body(&body) {
            eprintln!("shelbi config-upgrade: events.log disclosure failed: {e}");
        }
    }
    Ok(())
}

/// Collapse findings to `(scope_label, auto_heal_count, needs_judgment_count)`
/// rows, one per scope, in stable order. `global` findings disclose under the
/// literal `global` scope label.
fn per_project_counts(report: &UpgradeReport) -> Vec<(String, usize, usize)> {
    let mut scopes: BTreeSet<String> = BTreeSet::new();
    for f in &report.findings {
        scopes.insert(scope_label(&f.scope).to_string());
    }
    scopes
        .into_iter()
        .map(|label| {
            let (mut auto, mut judg) = (0, 0);
            for f in &report.findings {
                if scope_label(&f.scope) == label {
                    match f.classification {
                        Classification::AutoHeal => auto += 1,
                        Classification::NeedsJudgment => judg += 1,
                    }
                }
            }
            (label, auto, judg)
        })
        .collect()
}

/// `project:demo` -> `demo`; `global` -> `global`.
pub(crate) fn scope_label(scope: &str) -> &str {
    scope.strip_prefix("project:").unwrap_or(scope)
}

// ---------------------------------------------------------------------------
// Dispatch

fn sniff_entry(entry: &InventoryEntry, out: &mut Vec<UpgradeFinding>) {
    if !entry.exists {
        return;
    }
    let text = match std::fs::read_to_string(&entry.canonical_path) {
        Ok(t) => t,
        Err(_) => return, // unreadable is the lint's problem, not the upgrade's
    };
    let id = entry.logical_id.as_str();

    // Runs alongside the per-agent sniffers below, and on agents they don't
    // know about: a project-defined agent is the case this one exists for.
    if matches!(entry.format, SurfaceFormat::Markdown)
        && id.contains(".agent.")
        && id.ends_with(".instructions")
        && !id.contains(".agent.orchestrator.")
        && !id.contains(".agent.review.")
    {
        sniff_agent_pr_body_path(entry, &text, out);
    }

    if id.ends_with(".registration")
        || id.ends_with(".registration.shared")
        || id.ends_with(".registration.local")
    {
        let project = scope_label(&entry.scope);
        sniff_project_registration(project, entry, &text, out);
    } else if id.ends_with(".statuses") {
        sniff_statuses(entry, &text, out);
    } else if id.contains(".workflow.") {
        sniff_workflow(entry, &text, out);
    } else if id == "global.preferences" {
        sniff_user_config(entry, &text, out);
    } else if matches!(entry.format, SurfaceFormat::Yaml)
        && id.contains(".agent.")
        && id.ends_with(".manifest")
    {
        sniff_agent_manifest(entry, &text, out);
    } else if matches!(entry.format, SurfaceFormat::Json) && id.ends_with(".settings-local") {
        sniff_workspace_settings_local(entry, &text, out);
    } else if matches!(entry.format, SurfaceFormat::Json)
        && (id.ends_with(".settings") || id.ends_with("workspace-settings-template"))
    {
        sniff_settings_json(entry, &text, out);
    } else if matches!(entry.format, SurfaceFormat::Markdown)
        && id.contains(".agent.review.")
        && (id.ends_with(".instructions") || id.contains(".skill."))
    {
        sniff_review_instructions(entry, &text, out);
        sniff_review_path_step(entry, &text, out);
        sniff_tmux_commands(entry, &text, out);
    } else if matches!(entry.format, SurfaceFormat::Markdown)
        && id.ends_with(".agent.developer.instructions")
    {
        sniff_developer_instructions(entry, &text, out);
    } else if id.ends_with(".agent.orchestrator.instructions") {
        sniff_orchestrator_instructions(entry, &text, out);
        sniff_orchestrator_active_dispatch(entry, &text, out);
        sniff_reporting_subject(entry, &text, out);
        sniff_orchestrator_handoff_path(entry, &text, out);
        sniff_orchestrator_body_title_heading(entry, &text, out);
        sniff_tracker_ownership_dispatch(entry, &text, out);
        sniff_claim_on_start_dispatch(entry, &text, out);
        sniff_orchestrator_local_issues(entry, &text, out);
        sniff_orchestrator_board_rules(entry, &text, out);
        sniff_orchestrator_result_issues(entry, &text, out);
        sniff_orchestrator_result_comment_abandoned(entry, &text, out);
        sniff_orchestrator_project_kinds(entry, &text, out);
        sniff_orchestrator_zen_carveouts(entry, &text, out);
        review_gate::sniff_orchestrator(entry, &text, out);
        sniff_orchestrator_changelog(entry, &text, out);
        sniff_orchestrator_docs(entry, &text, out);
        sniff_orchestrator_changelog_attachments(entry, &text, out);
        sniff_orchestrator_changelog_releases(entry, &text, out);
        sniff_orchestrator_changelog_setup(entry, &text, out);
        sniff_heartbeat_idle_workspaces_review_exclusion(entry, &text, out);
        sniff_orchestrator_waiting_not_free(entry, &text, out);
        sniff_orchestrator_awareness_variants(entry, &text, out);
        sniff_orchestrator_job_log(entry, &text, out);
        sniff_orchestrator_codex_batch_ack(entry, &text, out);
        sniff_orchestrator_job_estimate(entry, &text, out);
        sniff_orchestrator_worker_jobs(entry, &text, out);
        sniff_orchestrator_dialog_keys(entry, &text, out);
        sniff_orchestrator_restarts(entry, &text, out);
        sniff_orchestrator_auto_mode_setup(entry, &text, out);
        sniff_orchestrator_first_boot_agent_files(entry, &text, out);
        sniff_orchestrator_first_boot_icon(entry, &text, out);
        sniff_orchestrator_review_serve_setup(entry, &text, out);
        sniff_deprecated_task_command(entry, &text, out);
        sniff_zen_merge_reason_format(entry, &text, out);
        sniff_zen_assignee_scope(entry, &text, out);
        sniff_tmux_commands(entry, &text, out);
    } else if id.ends_with(SHARED_PREAMBLE_SURFACE_SUFFIX) {
        sniff_shared_preamble(entry, &text, out);
        sniff_shared_preamble_jobs(entry, &text, out);
        sniff_shared_preamble_simulators(entry, &text, out);
        sniff_preamble_simulators_android(entry, &text, out);
        sniff_shared_preamble_docs(entry, &text, out);
    } else if id.ends_with(".changelog-template") {
        sniff_changelog_template(entry, &text, out);
    } else if id.ends_with(".zenmode") {
        sniff_deprecated_task_command(entry, &text, out);
        sniff_zen_pr_create_published_head(entry, &text, out);
        sniff_zen_local_project(entry, &text, out);
        sniff_zen_result_issues(entry, &text, out);
        review_gate::sniff_zenmode(entry, &text, out);
        sniff_zen_merge_reason_format(entry, &text, out);
        sniff_zen_assignee_scope(entry, &text, out);
    }
}

// ---------------------------------------------------------------------------
// Review agent instructions / load-run skill (Markdown prose)

/// Phrases that only appear in the pre-2026-08 server-centric review charter.
/// The medium-agnostic rewrite ("bring up whatever the workflow declares; when
/// it declares nothing, present the diff and say nothing") drops all of them,
/// so any live review-agent prose still carrying one is a forked copy on the
/// old wording. Bare "server" is deliberately absent — the new prose still
/// names a web server as one example medium, so only these distinctive legacy
/// phrases mark the deprecation.
const LEGACY_REVIEW_WORDING: &[&str] = &["serve recipe", "diff-only", "why no server came up"];

/// Anchor marking a review charter that still teaches the agent to launch the
/// dev server itself (section 3, "Bring it up"). Present in both the old and
/// the wrapper-aware prose, so it tells "this file owns the serve-launch
/// guidance" apart from a load-run skill or a heavily-customized copy that
/// dropped the section.
const REVIEW_SERVE_LAUNCH_ANCHOR: &str = "durable background process";

/// Distinctive token the serve-wrapper guidance introduces. A charter carrying
/// the serve-launch anchor but none of this is still on the pre-wrapper prose
/// that has the agent `setsid`/`nohup` the server itself — so Shelbi never
/// learns the server's pgid and can't reap its process tree on teardown (the
/// review-dev-server-leak fix). Kept in sync with the shipped default template
/// by the drift guard in this module's tests.
const REVIEW_SERVE_WRAPPER_MARKER: &str = "shelbi __review-serve";

/// The section heading under which the review agent's one code-touching
/// exception (a human-requested tweak) lives. Shared between the shipped
/// default and the sniff so the two can never disagree about the heading the
/// commit-and-push check keys on.
pub(crate) const REVIEW_TWEAK_SECTION_HEADING: &str =
    "## The one exception: a human-requested tweak";

/// Distinctive phrases the "Human-authorized rebase" charter change introduces.
/// The old review charter banned rebasing outright ("don't rebase."); the new
/// one lets the review agent rebase **when the human explicitly asks**, with a
/// one-line "this isn't normally part of review" note, a `--force-with-lease`
/// push, and a conflict summary. A review-instructions copy carrying none of
/// these markers is still on the old absolute prohibition and refuses an
/// explicitly authorized rebase. Kept in sync with the shipped default template
/// by the drift guard in this module's tests.
const HUMAN_AUTHORIZED_REBASE_MARKERS: &[&str] =
    &["human-authorized rebase", "rebase unless the"];

/// The pre-move location of the review-serving marker. Shelbi moved its
/// per-worktree markers out of `.claude/` (runner-specific agent config, not
/// Shelbi state) into `.shelbi/`; the review template now names
/// `.shelbi/shelbi-review-loaded`. A forked review-instructions copy still
/// naming the old `.claude/` path tells the Review agent to write a marker the
/// hub no longer reads there, so a diff-only review (one with no serve recipe,
/// where the poller never writes the marker itself) would silently never
/// promote to **Ready for Review**. Kept in sync with the shipped default
/// template by the drift guard in this module's tests.
const LEGACY_REVIEW_LOADED_MARKER_PATH: &str = ".claude/shelbi-review-loaded";

/// Detect three deprecations in the review agent's instructions (or, for the
/// server-centric wording, its bundled load-run skill). Every fix is a prose
/// refresh a user may have forked and customized — never a mechanical,
/// non-lossy rewrite — so each routes to [`Classification::NeedsJudgment`] for
/// the orchestrator to repair its own copy rather than silently clobbering
/// local edits.
fn sniff_review_instructions(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // Marker location move (`.claude/` -> `.shelbi/`). A forked copy still
    // naming the old review-loaded path points the agent at a file the hub no
    // longer watches there. The fix is a precise path swap, but these are
    // user-forkable prose instructions, so it routes to NeedsJudgment for the
    // orchestrator to apply with judgment rather than a mechanical clobber.
    if text.contains(LEGACY_REVIEW_LOADED_MARKER_PATH) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "REVIEW_INSTRUCTIONS_MARKER_PATH_CLAUDE",
            "the review agent's instructions name the pre-move review-loaded marker path \
             (`.claude/shelbi-review-loaded`) — Shelbi's per-worktree markers moved to \
             `.shelbi/`, so a diff-only review would write a marker the hub no longer reads \
             and never promote to Ready for Review",
            "Update the review-loaded marker path from `.claude/shelbi-review-loaded` to \
             `.shelbi/shelbi-review-loaded` (markers now live under the worktree's `.shelbi/` \
             runtime scratch, not the `.claude/` deploy footprint) — mirror the shipped default \
             template.",
            locate_line(text, LEGACY_REVIEW_LOADED_MARKER_PATH),
        ));
    }

    if let Some(marker) = LEGACY_REVIEW_WORDING.iter().find(|m| text.contains(**m)) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "REVIEW_INSTRUCTIONS_SERVER_CENTRIC",
            &format!(
                "review agent prose uses the pre-rename server-centric wording (`{marker}`)"
            ),
            "Refresh from the shipped medium-agnostic review defaults: `## Review recipe` \
             (not `## Review serve recipe`); when no recipe is declared, bring nothing up and \
             say nothing about it (no `diff-only` / `why no server came up` narration).",
            Location { line: 1, column: 1 },
        ));
    }

    // Serve-wrapper guidance (review-dev-server-leak fix). A charter that still
    // teaches the agent to launch the server itself (anchor present) but never
    // mentions the `shelbi __review-serve` wrapper has it `setsid`/`nohup` the
    // server on its own — so Shelbi has no pgid to reap and the process tree is
    // orphaned on teardown, piling up across loads and holding the review port.
    // Fire only when the serve-launch section is present (a load-run skill or a
    // copy that dropped it is too customized to reason about) and the wrapper
    // token is absent.
    if text.contains(REVIEW_SERVE_LAUNCH_ANCHOR) && !text.contains(REVIEW_SERVE_WRAPPER_MARKER) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "REVIEW_INSTRUCTIONS_NO_SERVE_WRAPPER",
            "the review agent's serve-launch guidance predates the `shelbi __review-serve` \
             wrapper — it backgrounds the dev server itself (setsid/nohup), so Shelbi never \
             learns the server's process group and leaves its whole tree orphaned (holding the \
             review port) on teardown",
            "Refresh the `Bring it up` guidance to run the recipe's serve line exactly as \
             rendered — on a review slot it is already wrapped in `shelbi __review-serve -- …`, \
             which launches the server in its own session and lets Shelbi reap the whole process \
             tree on every teardown path. Tell the agent to keep that prefix and NOT add its own \
             `setsid`/`nohup`; it only backgrounds the command so it outlives the turn. Mirror \
             the shipped default template.",
            locate_line(text, REVIEW_SERVE_LAUNCH_ANCHOR),
        ));
    }

    // The human-requested-tweak exception must tell the review agent to commit
    // and push the tweak — an edit left uncommitted in the worktree is lost when
    // the branch merges. Fire only when that section is present but its body
    // never mentions committing/pushing: a copy with no such section at all is
    // too heavily customized to reason about (mirrors the orchestrator absence
    // sniff), and the load-run skill carries no exception section, so it is
    // naturally left alone.
    if let Some(section) = markdown_section(text, REVIEW_TWEAK_SECTION_HEADING) {
        let normalized = section.to_ascii_lowercase().replace(['*', '`'], "");
        let has_push_guidance =
            normalized.contains("commit and push") || normalized.contains("push it to origin");
        if !has_push_guidance {
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH",
                "the review agent's human-requested-tweak exception doesn't say to commit \
                 and push the tweak — an uncommitted worktree edit is lost when the branch merges",
                "Refresh the `The one exception: a human-requested tweak` section to require \
                 committing the tweak to the checked-out branch and `git push`ing it to origin \
                 before bringing the branch back up — mirror the shipped default template.",
                locate_line(text, REVIEW_TWEAK_SECTION_HEADING),
            ));
        }

        // The review charter now permits a rebase when the human explicitly
        // asks (the "Human-authorized rebase" subsection), and softened the
        // absolute "don't rebase" bullet accordingly. A forked copy still on
        // the old wording refuses even an explicitly authorized rebase. Scope
        // this to the actual review instructions via the tweak section (the
        // bundled load-run skill has none), and fire when none of the
        // human-authorized-rebase wording is present.
        let lower = text.to_ascii_lowercase();
        let allows_authorized_rebase = HUMAN_AUTHORIZED_REBASE_MARKERS
            .iter()
            .any(|m| lower.contains(m));
        if !allows_authorized_rebase {
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE",
                "the review agent's instructions ban rebasing outright and never allow the \
                 human-authorized exception — so an explicit human request to rebase and \
                 resolve conflicts is refused",
                "Refresh the review defaults to allow a rebase only when the human explicitly \
                 asks: add a `Human-authorized rebase` subsection (after the human-requested-tweak \
                 exception) and soften the `What you don't do` no-rebase bullet. The agent says \
                 once that rebasing isn't normally part of review, then `git fetch origin`, rebases \
                 onto the named base, resolves conflicts, pushes with `--force-with-lease`, brings \
                 the branch back up, and summarizes the resolved conflicts — and without an \
                 explicit request still never rebases. Mirror the shipped default template.",
                locate_line(text, REVIEW_TWEAK_SECTION_HEADING),
            ));
        }
    }
}

/// The worktree marker an agent writes to name the page the review browser
/// opens on (`shelbi_orchestrator::review_path_marker`). Kept in sync with the
/// shipped review and developer templates by the drift guards in this module's
/// tests.
const REVIEW_PATH_MARKER_PATH: &str = ".shelbi/review-path";

/// Sniff the review agent's instructions for the review-path step: the agent
/// picks the page the task changes and writes it to `.shelbi/review-path`, so
/// the human's Web browser opens there instead of the site root. Scoped to the
/// real review instructions by their tweak section (the load-run skill has
/// none). An absence sniff over forkable prose: [`Classification::NeedsJudgment`].
fn sniff_review_path_step(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if markdown_section(text, REVIEW_TWEAK_SECTION_HEADING).is_none()
        || text.contains(REVIEW_PATH_MARKER_PATH)
    {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "REVIEW_INSTRUCTIONS_REVIEW_PATH_MISSING",
        "the review agent's instructions never name `.shelbi/review-path`, so it can't tell \
         Shelbi which page the change is on and the reviewer's Web browser always opens the \
         site root",
        "Add a `Name the page to open` step before the ready summary: when a recipe brought up \
         something with a URL, the agent picks the route the task and diff change most directly \
         and writes that path alone (`/about`, `/settings?tab=billing`) to `.shelbi/review-path` \
         at the top of its worktree; Shelbi records it on the task and the browser opens there. \
         A full URL or another host is refused. Mirror the shipped default template.",
        Location { line: 1, column: 1 },
    ));
}

/// Distinctive phrases the post-Rule-1 "Start every branch from a fresh
/// primary" guidance introduces. A developer `instructions.md` carrying any one
/// of them already teaches the fresh-primary base discipline; a file with none
/// predates it. Kept in sync with the shipped default template by the drift
/// guard in this module's tests.
const FRESH_PRIMARY_MARKERS: &[&str] =
    &["git fetch origin", "origin/<primary>", "fresh primary"];

/// Distinctive phrases the "run the MSRV check when `Cargo.lock` changes"
/// guidance introduces. A developer `instructions.md` carrying any one already
/// teaches it; a file with none predates it. Keyed on the cargo command the
/// worker runs (workspaces never run the `shelbi` binary, so the dev prose
/// points at a plain `cargo +<msrv> check ...` instead of `shelbi msrv-check`).
/// Kept in sync with the shipped default template by the drift guard in this
/// module's tests.
const DEV_MSRV_MARKERS: &[&str] = &["--all-targets --locked", "cargo +"];

/// Sniff a developer `instructions.md` for the "start every branch from a fresh
/// primary" base discipline (Rule 1).
///
/// A default change (always fetch origin and base work on `origin/<primary>`
/// before cutting or rebasing a branch) only reaches NEW projects via the
/// shipped template; existing projects carry their own copy of the
/// instructions, so this sniffer hands the orchestrator a boot finding to
/// refresh it (per the AGENTS.md "Changing shipped defaults" guardrail — a
/// default change needs a sniffer to reach existing installs).
///
/// This is an **absence** sniff: it fires when the prose mentions none of the
/// fresh-primary markers. The fix is a prose refresh of a possibly-forked file,
/// so it routes to [`Classification::NeedsJudgment`] — the orchestrator merges
/// the guidance into its own copy rather than a mechanical rewrite clobbering
/// local edits.
fn sniff_developer_instructions(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let lower = text.to_ascii_lowercase();

    // Rule 1: fresh-primary base discipline (applies to every project).
    if !FRESH_PRIMARY_MARKERS.iter().any(|m| lower.contains(m)) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "DEV_INSTRUCTIONS_FRESH_PRIMARY_MISSING",
            "developer agent prose doesn't teach starting every branch from a fresh primary \
             (`git fetch origin` + base on `origin/<primary>`) — a stale local base silently \
             omits (and can revert) a just-merged sibling's work",
            "Add a `Start every branch from a fresh primary` section: always `git fetch origin` \
             before cutting or rebasing a branch and base work on `origin/<primary>`, never the \
             local primary ref — mirror the shipped default template.",
            Location { line: 1, column: 1 },
        ));
    }

    // Rule 2: how to answer a review comment where the reviewer reads it. The
    // prompt carrying the comments says so too, so a project without this still
    // works: this is what teaches it ahead of time.
    if !lower.contains("diff comment reply") {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "DEV_INSTRUCTIONS_DIFF_COMMENT_REPLY_MISSING",
            "developer agent prose doesn't teach answering a diff view review comment with \
             `shelbi diff comment reply`, so a reviewer's thread goes unanswered where they read it",
            "Add an `Answering review comments` section: `shelbi diff comment list --task <id>` and \
             `shelbi diff comment reply --task <id> -i <thread> \"...\"` answer a thread inline, \
             mirroring the shipped default template.",
            Location { line: 1, column: 1 },
        ));
    }

    // Rule 3: the developer may name the page the review opens on, through
    // the same worktree marker the review agent writes.
    if !text.contains(REVIEW_PATH_MARKER_PATH) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "DEV_INSTRUCTIONS_REVIEW_PATH_MISSING",
            "developer agent prose doesn't mention `.shelbi/review-path`, so a developer who \
             knows which page its change is on can't point the review browser at it",
            "Add a short `Naming the page to review` section: at handoff, when the right page is \
             obvious, the developer may write its path alone (`/about`) to `.shelbi/review-path` \
             in its worktree beside the ready marker; it only fills an empty one (the review \
             agent's choice wins). Mirror the shipped default template.",
            Location { line: 1, column: 1 },
        ));
    }

    // The MSRV-check reminder is Rust-gated, so it can't be decided from this
    // surface alone — it runs as a cross-surface sniffer ([`sniff_dev_msrv_guidance`])
    // that correlates the dev prose with whether the project is a Rust track.
}

// ---------------------------------------------------------------------------
// PR body path in agent instructions (Markdown prose)

/// The only path `open_pr` reads a worker-authored PR body from. Kept in sync
/// with the shipped default template by the drift guard in this module's tests.
const PR_BODY_PATH: &str = ".shelbi/pr-body.md";

/// Phrases marking prose that talks about authoring a PR body. Matched against
/// lowercased text.
const PR_BODY_PROSE_MARKERS: &[&str] = &[
    "pr body",
    "pr description",
    "pull-request body",
    "pull request body",
    "pull-request description",
    "pull request description",
];

/// Detect an agent told to write a PR body but not where. A worker in that spot
/// picks its own filename, `open_pr` never sees the file, and the PR opens with
/// the default body. This is an **absence** sniff over forkable prose, so it
/// routes to [`Classification::NeedsJudgment`]. The orchestrator and Review
/// agents are excluded: they read PRs and don't author bodies.
fn sniff_agent_pr_body_path(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let lower = text.to_ascii_lowercase();
    if text.contains(PR_BODY_PATH) || !PR_BODY_PROSE_MARKERS.iter().any(|m| lower.contains(m)) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "AGENT_INSTRUCTIONS_PR_BODY_PATH_MISSING",
        "agent prose talks about writing a PR body but doesn't name `.shelbi/pr-body.md`, the \
         only path `open_pr` reads, so a body saved anywhere else is ignored",
        "Tell the agent to write the PR body to `.shelbi/pr-body.md` in its worktree, mirroring \
         the `Writing the PR description` section of the shipped developer template.",
        Location { line: 1, column: 1 },
    ));
}

// ---------------------------------------------------------------------------
// Legacy tmux commands in agent instructions / the load-run skill (Markdown)

/// Code the remove-tmux cutover drops from the agent instruction templates onto
/// a project's own forked copy: a passage that tells an agent to run a `tmux`
/// command. The product no longer runs tmux — agents drive the session backend
/// (`shelbi session snapshot` / `shelbi session send`) — so these passages are
/// stale guidance pointing at a command that is gone.
/// A project YAML's top-level `wiki:` block, the legacy name of `docs:`
/// (auto-healed: renamed in place).
pub(crate) const PROJECT_WIKI_KEY_CODE: &str = "PROJECT_WIKI_KEY_DEPRECATED";

/// A project YAML with both a legacy `wiki:` block and a `docs:` one (needs
/// judgment: which one is meant).
pub(crate) const PROJECT_WIKI_KEY_BOTH_CODE: &str = "PROJECT_WIKI_KEY_CONFLICT";

pub(crate) const TMUX_INSTRUCTION_AUTOHEAL_CODE: &str = "INSTRUCTIONS_TMUX_COMMAND";
/// Same deprecation, but the surrounding passage has been edited so no exact
/// known legacy form matches — the rewrite can't be applied mechanically without
/// risking the local edits, so it routes to the orchestrator for judgment.
const TMUX_INSTRUCTION_NEEDS_JUDGMENT_CODE: &str = "INSTRUCTIONS_TMUX_COMMAND_EDITED";

/// Exact legacy tmux passages shipped in past agent-instruction defaults, each
/// paired with its session-command replacement. The remove-tmux cutover rewrote
/// the shipped templates (orchestrator / review instructions, the load-run skill)
/// to drive `shelbi session …` instead of tmux; a project's own forked copy still
/// carries the old passage, so both [`sniff_tmux_commands`] and the healer in
/// [`super::config_upgrade_apply`] drive off this one table.
///
/// Each entry is an exact substring → its replacement. An UNEDITED copy contains
/// the legacy substring verbatim, so swapping it is deterministic and non-lossy
/// — an auto-heal. A copy whose surrounding prose the user edited no longer
/// matches any entry verbatim but still carries a bare `tmux` token; that is
/// reported needs-judgment with the replacement as the proposed fix, never
/// rewritten silently.
///
/// Kept in sync with the shipped default templates by the drift guard in this
/// module's tests: every `replacement` appears in the shipped template and no
/// shipped template carries a `legacy` substring or a bare `tmux` token.
pub(crate) const TMUX_INSTRUCTION_REWRITES: &[(&str, &str)] = &[
    // orchestrator: the `send status=stuck` reaction — never fall back to the raw
    // PTY send. `tmux send-keys` becomes the session backend's `shelbi session send`.
    (
        "never fall back to raw\n  `tmux send-keys`.",
        "never fall back to raw\n  `shelbi session send`.",
    ),
    // orchestrator: the heartbeat missed-marker sweep samples the session, not a
    // tmux pane. `tmux capture-pane` becomes `shelbi session snapshot`.
    (
        "Workspace pane is at the Claude prompt — no spinner, no\n        \"Running…\", not actively editing. Sample the tmux pane\n        with `tmux capture-pane -p -t <workspace-target>` (same",
        "Workspace session is at the Claude prompt — no spinner, no\n        \"Running…\", not actively editing. Sample the session\n        with `shelbi session snapshot <workspace>` (same",
    ),
    // review instructions: drop the tmux-window serve alternative (option b),
    // leaving the background `&` form — the session backend has no window to open.
    (
        "directly. Two reliable ways, writing `<SERVE>` for the recipe's serve line\n**verbatim** (keep any `shelbi __review-serve --` prefix intact):\n\n```sh\n# a) Background it, output to a log you can tail on failure:\ncd site && <SERVE> >/tmp/review-serve.log 2>&1 &\n\n# b) Or a dedicated, inspectable tmux window in your session:\ntmux new-window -d -n serve 'cd site && <SERVE>'\n```",
        "directly, writing `<SERVE>` for the recipe's serve line **verbatim** (keep\nany `shelbi __review-serve --` prefix intact):\n\n```sh\n# Background it, output to a log you can tail on failure:\ncd site && <SERVE> >/tmp/review-serve.log 2>&1 &\n```",
    ),
    // load-run skill: drop the tmux-window parenthetical from the serve snippet.
    (
        "<SERVE> >/tmp/review-serve.log 2>&1 &\n#   (or a dedicated tmux window: tmux new-window -d -n serve '<SERVE>')\n",
        "<SERVE> >/tmp/review-serve.log 2>&1 &\n",
    ),
];

/// Apply every applicable entry of [`TMUX_INSTRUCTION_REWRITES`] whose legacy
/// substring is present in `text`, returning the rewritten text. Shared by the
/// sniffer (to compute the residual that reveals an edited passage) and by the
/// healer's write-back so the two can never diverge.
pub(crate) fn apply_tmux_instruction_rewrites(text: &str) -> String {
    let mut out = text.to_string();
    for (legacy, replacement) in TMUX_INSTRUCTION_REWRITES {
        if out.contains(legacy) {
            out = out.replace(legacy, replacement);
        }
    }
    out
}

/// Detect legacy `tmux`-command passages in an agent's instructions or the
/// load-run skill (the remove-tmux cutover rewrote the shipped templates to use
/// the session backend; a project's forked copy still carries the old wording).
///
/// Two outcomes, mirroring the project directive (auto-heal what can self-heal;
/// hand the rest to judgment):
///
/// * An **exact** known legacy passage ([`TMUX_INSTRUCTION_REWRITES`]) is a
///   deterministic, non-lossy swap → [`Classification::AutoHeal`] (one finding
///   per file; the healer applies every matched entry at once).
/// * A `tmux` token that survives applying every exact rewrite marks a passage
///   the user edited — rewriting it mechanically risks clobbering local edits —
///   → [`Classification::NeedsJudgment`], carrying the shipped replacements as
///   the proposed fix, never auto-applied.
///
/// Idempotent: after an auto-heal the file carries the replacements and no
/// `tmux` token, so a second pass finds nothing.
fn sniff_tmux_commands(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let has_exact = TMUX_INSTRUCTION_REWRITES
        .iter()
        .any(|(legacy, _)| text.contains(legacy));
    if has_exact {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            TMUX_INSTRUCTION_AUTOHEAL_CODE,
            "agent instructions tell an agent to run a `tmux` command — tmux is gone from the \
             product; agents drive the session backend instead",
            "Rewrite the legacy tmux passage to the session backend: `tmux capture-pane` -> \
             `shelbi session snapshot <workspace>`, `tmux send-keys` -> `shelbi session send`, \
             and drop the `tmux new-window` serve alternative (background the command directly). \
             Mirror the shipped default template.",
            locate_line_containing(text, "tmux"),
        ));
    }

    // Any `tmux` token that survives applying every exact rewrite is in a passage
    // the user edited away from the shipped wording — flag it for the orchestrator
    // to repair its own copy rather than risk clobbering the local edits.
    let residual = apply_tmux_instruction_rewrites(text);
    if residual.contains("tmux") {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            TMUX_INSTRUCTION_NEEDS_JUDGMENT_CODE,
            "agent instructions carry an edited `tmux`-command passage that doesn't match any \
             shipped wording — tmux is gone from the product, so the command no longer exists",
            "Rewrite the tmux passage to the session backend, preserving your customizations: \
             `tmux capture-pane` -> `shelbi session snapshot <workspace>`, `tmux send-keys` -> \
             `shelbi session send`, and drop any `tmux new-window` serve alternative (background \
             the command directly). Mirror the shipped default template.",
            locate_line_containing(text, "tmux"),
        ));
    }
}

// ---------------------------------------------------------------------------
// Orchestrator "Reporting" passage — workspace-subject -> issue-subject

/// Code for the orchestrator `Reporting` passage rewrite: the old shipped
/// wording made the *workspace* the subject of every activity line; the new
/// one leads with the *issue*, named by its prefix-free branch name.
pub(crate) const REPORTING_SUBJECT_AUTOHEAL_CODE: &str = "INSTRUCTIONS_REPORTING_WORKSPACE_SUBJECT";

/// The exact legacy `Reporting` passage shipped in past orchestrator-instruction
/// defaults, paired with its rewrite. Back when an agent and its workspace were
/// tightly bound, making the workspace the subject of each activity delta
/// ("alpha -> palette issue") read fine; now that workspaces are interchangeable
/// slots, that wording led the orchestrator to treat a workspace as the owner of
/// work long after the issue left it. The rewrite leads with the issue, named by
/// its branch name minus the user prefix, and leaves the workspace incidental.
///
/// An UNEDITED orchestrator copy contains the legacy substring verbatim, so the
/// swap is deterministic and non-lossy — an auto-heal. A copy whose wording the
/// user edited no longer matches verbatim; this is a purely cosmetic reporting
/// change, so a customized copy is left alone (no needs-judgment finding).
///
/// Kept in sync with the shipped default template by the drift guard in this
/// module's tests: the replacement appears in the shipped template and no
/// shipped template carries the legacy substring.
pub(crate) const REPORTING_SUBJECT_REWRITE: (&str, &str) = (
    "has changed since your last reply. Format: comma-separated workspace → issue\n\
     deltas, e.g.\n\n    \
     alpha -> palette issue, bravo finished workspace-auto -> handoff, charlie idle no ready issues",
    "has changed since your last reply. Format: comma-separated issue deltas,\n\
     naming each issue by its branch name without the user prefix\n\
     (`jlong/palette-icons` -> `palette-icons`), e.g.\n\n    \
     palette-icons started on alpha, fetch-loop -> handoff, no ready issues for charlie",
);

/// Rewrite the legacy orchestrator `Reporting` passage to its issue-subject form
/// if present, returning the rewritten text (unchanged otherwise). Shared by the
/// sniffer and the healer's write-back so the two can never diverge.
pub(crate) fn apply_reporting_subject_rewrite(text: &str) -> String {
    let (legacy, replacement) = REPORTING_SUBJECT_REWRITE;
    if text.contains(legacy) {
        text.replace(legacy, replacement)
    } else {
        text.to_string()
    }
}

/// Sniff an orchestrator `instructions.md` whose `Reporting` passage still
/// carries the old workspace-subject wording. An **exact-match** auto-heal: a
/// forked copy that edited the passage no longer matches verbatim and is left
/// untouched (the change is cosmetic, so no needs-judgment finding is raised).
///
/// A default change only reaches NEW projects via the shipped template; existing
/// projects carry their own copy, so this sniffer heals them on next boot (per
/// the AGENTS.md "Changing shipped defaults" guardrail). Idempotent: after the
/// heal the file carries the replacement and a second pass finds nothing.
fn sniff_reporting_subject(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let (legacy, _) = REPORTING_SUBJECT_REWRITE;
    if text.contains(legacy) {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            REPORTING_SUBJECT_AUTOHEAL_CODE,
            "orchestrator `Reporting` passage makes the workspace the subject of each activity \
             line — workspaces are now interchangeable slots, so the issue should lead, named by \
             its prefix-free branch name",
            "Rewrite the Reporting format line and example to lead with the issue (named by its \
             branch name without the user prefix), leaving the workspace incidental. Mirror the \
             shipped default template.",
            locate_line_containing(text, "comma-separated workspace"),
        ));
    }
}

/// The stable code for "the orchestrator instructions name a pre-upgrade
/// handoff file". An auto-heal: the rewrite swaps the path and nothing else.
pub(crate) const ORCH_HANDOFF_PATH_AUTOHEAL_CODE: &str = "ORCH_HANDOFF_LEGACY_PATH";

/// The pre-upgrade handoff file names an orchestrator copy can carry, each
/// paired with the one file it now is. The handoff used to be split across
/// `agents/orchestrator/handoff.md` (what the orchestrator wrote on request)
/// and `HANDOFF.md` (what `shelbi status --handoff` read); both are now the
/// project's `handoff.md`, CWD-relative from the orchestrator's workdir. The
/// longer path comes first so its `handoff.md` tail isn't rewritten twice.
///
/// Kept in sync with the shipped default by the drift guard in this module's
/// tests: no shipped template carries a legacy name.
pub(crate) const ORCH_HANDOFF_PATH_REWRITES: &[(&str, &str)] = &[
    ("agents/orchestrator/handoff.md", "handoff.md"),
    ("HANDOFF.md", "handoff.md"),
];

/// Rewrite every pre-upgrade handoff file name in an orchestrator copy to
/// `handoff.md`, returning the text unchanged when there is none. Shared by the
/// sniffer and the healer's write-back so the two can never diverge.
pub(crate) fn apply_handoff_path_rewrite(text: &str) -> String {
    ORCH_HANDOFF_PATH_REWRITES
        .iter()
        .fold(text.to_string(), |text, (legacy, current)| text.replace(legacy, current))
}

/// Sniff an orchestrator `instructions.md` that still tells the orchestrator to
/// write (or look for) a pre-upgrade handoff file. Such a copy writes a file no
/// launch reads, so the handoff it hands over is lost (only the request's own
/// wording, which names `handoff.md`, saves it).
///
/// An auto-heal, not a needs-judgment finding: the rewrite swaps a literal path
/// for another and touches nothing else, so a user's edits anywhere in the file
/// survive it. A default change only reaches NEW projects via the shipped
/// template; this heals existing ones on next boot. Idempotent: after the heal
/// no legacy name is left and a second pass finds nothing.
fn sniff_orchestrator_handoff_path(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Some((legacy, _)) = ORCH_HANDOFF_PATH_REWRITES.iter().find(|(legacy, _)| text.contains(legacy))
    else {
        return;
    };
    out.push(finding(
        entry,
        Classification::AutoHeal,
        ORCH_HANDOFF_PATH_AUTOHEAL_CODE,
        "orchestrator instructions name a pre-upgrade handoff file (`agents/orchestrator/handoff.md` \
         or `HANDOFF.md`); the one handoff file is now the project's `handoff.md`, so a handoff \
         written to the old name never reaches the next instance",
        "Rename every `agents/orchestrator/handoff.md` and `HANDOFF.md` reference to `handoff.md` \
         (relative to the orchestrator's workdir, the project's state directory). Mirror the \
         shipped default template.",
        locate_line_containing(text, legacy),
    ));
}

/// The stable code for "the orchestrator's task body templates open with a
/// title heading". An auto-heal: the rewrite drops that one placeholder line.
pub(crate) const ORCH_BODY_TITLE_HEADING_CODE: &str = "ORCH_BODY_TEMPLATE_TITLE_HEADING";

/// The placeholder title headings the shipped Feature and Bug body templates
/// used to open with (`issue` today, `task` before the rename). Every body the
/// orchestrator wrote from them repeated the issue's title as its first
/// heading, right under the title the clients already show.
pub(crate) const ORCH_BODY_TITLE_HEADINGS: &[&str] =
    &["# [Title of the issue here]", "# [Title of the task here]"];

/// Drop each placeholder title heading that is the first line inside a fenced
/// code block, along with the one blank line after it, so the template reads as
/// the shipped default does now (the fence opens straight onto the
/// description). A heading anywhere else, or a fence that opens on anything
/// else, is left alone, as is every other line. Returns the text unchanged when
/// there is nothing to drop. Shared by the sniffer and the healer's write-back
/// so the two can never diverge.
pub(crate) fn apply_body_title_heading_rewrite(text: &str) -> String {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut out = String::with_capacity(text.len());
    let mut in_fence = false;
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        out.push_str(line);
        i += 1;
        if !line.trim_start().starts_with("```") {
            continue;
        }
        in_fence = !in_fence;
        if !in_fence {
            continue;
        }
        let is_placeholder = lines
            .get(i)
            .is_some_and(|next| ORCH_BODY_TITLE_HEADINGS.contains(&next.trim_end()));
        if is_placeholder {
            i += 1;
            if lines.get(i).is_some_and(|next| next.trim().is_empty()) {
                i += 1;
            }
        }
    }
    out
}

/// Sniff an orchestrator `instructions.md` whose task body templates still open
/// with `# [Title of the issue here]`, which makes every body it writes repeat
/// the title as a heading.
///
/// An auto-heal: the rewrite removes only that placeholder line (and the blank
/// line after it) where it opens a template fence, so a user's edits anywhere
/// else in the file survive. Idempotent: a healed copy has no such line left.
fn sniff_orchestrator_body_title_heading(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if apply_body_title_heading_rewrite(text) == text {
        return;
    }
    let needle = ORCH_BODY_TITLE_HEADINGS
        .iter()
        .find(|h| text.contains(*h))
        .copied()
        .unwrap_or(ORCH_BODY_TITLE_HEADINGS[0]);
    out.push(finding(
        entry,
        Classification::AutoHeal,
        ORCH_BODY_TITLE_HEADING_CODE,
        "orchestrator task body templates open with `# [Title of the issue here]`, so every \
         body repeats the issue's title as its first heading",
        "Remove the `# [Title of the issue here]` (or `# [Title of the task here]`) line that \
         opens each body template. Mirror the shipped default template.",
        locate_line_containing(text, needle),
    ));
}

/// Heading of the orchestrator's Changelog rule (add an entry after every
/// merge). The sniffer keys on it and the healer appends the shipped section
/// under it, so the two can never disagree.
pub(crate) const ORCH_CHANGELOG_SECTION_HEADING: &str = "## Changelog";

/// The stable code for "the orchestrator instructions predate the Changelog
/// rule". An auto-heal: the shipped section is appended, never interleaved.
pub(crate) const ORCH_CHANGELOG_RULE_MISSING: &str = "ORCH_CHANGELOG_RULE_MISSING";

/// The command the Changelog rule necessarily names. A copy that mentions it
/// anywhere already carries the rule in some form (moved, reworded), so it's
/// left alone even without the heading.
const ORCH_CHANGELOG_COMMAND_MARKER: &str = "shelbi changelog add";

/// The shipped `## Changelog` section (heading and body), read out of the
/// default orchestrator template so the appended copy is always the current
/// shipped wording.
pub(crate) fn shipped_changelog_section() -> String {
    let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
    let body = markdown_section(template, ORCH_CHANGELOG_SECTION_HEADING)
        .expect("the shipped orchestrator template carries a `## Changelog` section");
    format!("{ORCH_CHANGELOG_SECTION_HEADING}\n{}", body.trim_end())
}

/// Whether an orchestrator `instructions.md` already carries the Changelog rule:
/// the heading line, or the command anywhere in the file. A user who rewrote
/// the section (or replaced its body with "don't write entries") keeps the
/// heading, so their edit is never touched.
fn has_changelog_rule(text: &str) -> bool {
    text.lines()
        .any(|l| l.trim_end() == ORCH_CHANGELOG_SECTION_HEADING)
        || text.contains(ORCH_CHANGELOG_COMMAND_MARKER)
}

/// Append the shipped Changelog section to an orchestrator `instructions.md`
/// that lacks the rule, returning the text unchanged otherwise (and for an
/// empty file, which the agent self-heal owns). Purely additive: the original
/// text is a byte prefix of the result. The healer's write-back; it shares
/// [`has_changelog_rule`] with the sniffer so the two can never diverge.
pub(crate) fn append_changelog_section(text: &str) -> String {
    if text.trim().is_empty() || has_changelog_rule(text) {
        return text.to_string();
    }
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&shipped_changelog_section());
    out.push('\n');
    out
}

/// Sniff an orchestrator `instructions.md` for the Changelog rule: after every
/// merge, add an entry with `shelbi changelog add`.
///
/// A default change only reaches NEW projects via the shipped template; existing
/// projects carry their own copy, so this sniffer heals them on next boot (per
/// the AGENTS.md "Changing shipped defaults" guardrail). An **absence** sniff
/// routed to [`Classification::AutoHeal`]: the fix appends a self-contained
/// section at the end of the file and rewrites nothing the user wrote, so it is
/// deterministic and non-lossy. A copy with the heading or the command anywhere
/// (including one the user edited) never fires. Idempotent: after the heal the
/// file carries the heading and a second pass finds nothing.
fn sniff_orchestrator_changelog(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.trim().is_empty() || has_changelog_rule(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        ORCH_CHANGELOG_RULE_MISSING,
        "orchestrator instructions have no `## Changelog` rule, so merged work never reaches \
         the project's Changelog",
        "Append the shipped `## Changelog` section: after every merge, run `shelbi changelog \
         add` with a reader-facing title, the date, a short description, and `--issue` / \
         `--pr` / `--link` links (one entry per feature, never a duplicate).",
        Location {
            line: text.lines().count().max(1),
            column: 1,
        },
    ));
}

/// The stable code for "the orchestrator's Changelog rule predates entry
/// attachments".
pub(crate) const ORCH_CHANGELOG_ATTACHMENTS_CODE: &str = "ORCH_CHANGELOG_ATTACHMENTS_MISSING";

/// Flag orchestrator instructions whose Changelog rule (`shelbi changelog add`)
/// predates attachments, so a merge that visibly changes the UI never gets a
/// screenshot and relevant artifacts are never attached.
///
/// The `## Changelog` section is user-owned prose (its policy is meant to be
/// edited), so the line can't be merged in mechanically: routed to
/// [`Classification::NeedsJudgment`]. A copy without the rule is left to
/// [`sniff_orchestrator_changelog`], whose append already carries the line. A
/// copy that names `--image` or `changelog attach` anywhere never fires, so the
/// sniff is idempotent.
fn sniff_orchestrator_changelog_attachments(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if !text.contains(ORCH_CHANGELOG_COMMAND_MARKER)
        || text.contains("--image")
        || text.contains("changelog attach")
    {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_CHANGELOG_ATTACHMENTS_CODE,
        "the orchestrator's Changelog rule predates entry attachments, so a merge that visibly \
         changes the UI never gets a screenshot and useful artifacts are never attached",
        "In the `## Changelog` section, after the Links bullet, add: when a merge visibly \
         changes the UI, attach a screenshot with `--image <file>[:<alt>]` (shown inline, the \
         alt text its caption); add other artifacts a reader would want (a benchmark, a log, a \
         short video) with `--attach <file>`; both repeat, and `shelbi changelog attach \
         <entry-id>` adds them to an entry already written. Mirror the shipped default \
         template.",
        locate_line_containing(text, ORCH_CHANGELOG_COMMAND_MARKER),
    ));
}

/// The stable code for "the orchestrator's Changelog rule predates release
/// markers on the timeline".
pub(crate) const ORCH_CHANGELOG_RELEASES_CODE: &str = "ORCH_CHANGELOG_RELEASES_MISSING";

/// What the shipped Changelog section says about releases; a copy naming it
/// is current.
const ORCH_CHANGELOG_RELEASES_MARKER: &str = "releases.tags";

/// Flag orchestrator instructions whose Changelog rule (`shelbi changelog add`)
/// predates the timeline's release markers, so the orchestrator never learns
/// that releases come from the project's `releases:` tag pattern, nor to set
/// one for a project with a release routine.
///
/// The `## Changelog` section is user-owned prose, so the line can't be merged
/// in mechanically: routed to [`Classification::NeedsJudgment`]. A copy
/// without the rule is left to [`sniff_orchestrator_changelog`], whose append
/// already carries the line. A copy naming `releases.tags` never fires, so the
/// sniff is idempotent.
fn sniff_orchestrator_changelog_releases(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if !text.contains(ORCH_CHANGELOG_COMMAND_MARKER) || text.contains(ORCH_CHANGELOG_RELEASES_MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_CHANGELOG_RELEASES_CODE,
        "the orchestrator's Changelog rule predates release markers on the Changelog timeline, \
         so it doesn't know releases come from the project's `releases:` tag pattern",
        "In the `## Changelog` section, after the Attachments bullet, add: releases appear on \
         the Changelog timeline automatically, from the `releases:` tag pattern in the project \
         YAML; when the project has a release routine, set `releases.tags` to match the tags it \
         makes (`\"v*.*.*\"`, `\"testflight/*\"`). Mirror the shipped default template.",
        locate_line_containing(text, ORCH_CHANGELOG_COMMAND_MARKER),
    ));
}

/// The stable code for "the orchestrator's Changelog rule predates setting
/// the changelog up before use".
pub(crate) const ORCH_CHANGELOG_SETUP_CODE: &str = "ORCH_CHANGELOG_SETUP_MISSING";

/// What the shipped Changelog section says about a changelog that isn't set
/// up; a copy naming it is current.
const ORCH_CHANGELOG_SETUP_MARKER: &str = "shelbi changelog init";

/// Flag orchestrator instructions whose Changelog rule (`shelbi changelog add`)
/// predates changelogs that must be set up before use, so the orchestrator
/// treats `add`'s refusal on a project with no changelog as a failure instead
/// of skipping the entry.
///
/// The `## Changelog` section is user-owned prose: routed to
/// [`Classification::NeedsJudgment`]. A copy without the rule is left to
/// [`sniff_orchestrator_changelog`], whose append carries the line. A copy
/// naming `shelbi changelog init` never fires, so the sniff is idempotent.
fn sniff_orchestrator_changelog_setup(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains(ORCH_CHANGELOG_COMMAND_MARKER) || text.contains(ORCH_CHANGELOG_SETUP_MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_CHANGELOG_SETUP_CODE,
        "the orchestrator's Changelog rule predates changelogs that are set up before use, so it \
         would treat `shelbi changelog add` refusing on a project with no changelog as a failure",
        "In the `## Changelog` section, before the `shelbi changelog add` example, add: a project \
         has a Changelog once the user sets it up (the Changelog page, Settings, or `shelbi changelog \
         init`); until then `shelbi changelog add` refuses with a message naming `shelbi changelog \
         init`, so skip the entry with no error and don't set it up yourself. Mirror the shipped \
         default template.",
        locate_line_containing(text, ORCH_CHANGELOG_COMMAND_MARKER),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator dispatch rules — only dispatch issues assigned to you on a
// remote tracker

/// Code for the tracker-ownership dispatch rules: an UNEDITED copy is patched
/// in place (auto-heal); an edited one is handed to the orchestrator with
/// [`TRACKER_OWNERSHIP_JUDGMENT_CODE`].
pub(crate) const TRACKER_OWNERSHIP_AUTOHEAL_CODE: &str = "ORCH_TRACKER_OWNERSHIP_DISPATCH_MISSING";

/// Code for an edited orchestrator copy whose dispatch rules predate the
/// tracker-ownership gate, routed to the orchestrator for judgment.
pub(crate) const TRACKER_OWNERSHIP_JUDGMENT_CODE: &str = "ORCH_TRACKER_OWNERSHIP_DISPATCH_EDITED";

/// The phrase the healed ready-dispatch rule carries. A copy containing it is
/// current, so the sniff is idempotent. Kept in sync with the shipped template
/// by the drift guard in this module's tests.
pub(crate) const TRACKER_OWNERSHIP_MARKER: &str =
    "Only dispatch issues assigned to you on a remote tracker.";

/// The exact passages the past shipped orchestrator template carried, each
/// paired with its tracker-ownership rewrite: the end of the ready-dispatch
/// reaction rule (gains the "only dispatch `owner=me`" paragraph) and the
/// heartbeat's missed-dispatch sweep (gains the assigned-to-you condition).
///
/// Several people can share one remote tracker, so a card a teammate moves into
/// `ready` reaches every orchestrator's feed. The daemon now refuses to start
/// such an issue and each task line carries `owner=`; these rules teach the
/// orchestrator to skip others' work up front instead of trying (and failing)
/// to start it. An UNEDITED copy contains both legacy passages verbatim, so
/// the swap is deterministic and non-lossy (an auto-heal); a copy that edited
/// either one gets a needs-judgment finding instead, so the user's wording is
/// never clobbered.
pub(crate) const TRACKER_OWNERSHIP_REWRITES: [(&str, &str); 2] = [
    (
        "  If no eligible free workspace exists, leave the issue in `ready` and\n  \
         mention it in your next user-facing reply so they know nothing is\n  \
         stalled by mistake.\n",
        "  If no eligible free workspace exists, leave the issue in `ready` and\n  \
         mention it in your next user-facing reply so they know nothing is\n  \
         stalled by mistake.\n\n  \
         **Only dispatch issues assigned to you on a remote tracker.** Several\n  \
         people can share one GitHub tracker, so a card a teammate moves into\n  \
         `ready` reaches your feed too. On a remote tracker every task line carries\n  \
         `owner=`: dispatch only `owner=me`, and silently skip `owner=other:<login>`\n  \
         (a teammate's) and `owner=unassigned` (`shelbi issue start` refuses them\n  \
         anyway). The user claims such an issue with `shelbi issue start <id>\n  \
         --take` or by assigning it on the tracker; never pass `--take` yourself. A\n  \
         line with no `owner=` is from a filesystem board, where every issue is\n  \
         yours.\n",
    ),
    (
        "     gate (e.g. `adversarial-review`) with no live worker assigned — that\n     \
         isn't blocked by `prefers_machine`, dispatch per the normal\n     \
         auto-dispatch contract.",
        "     gate (e.g. `adversarial-review`) with no live worker assigned — that\n     \
         isn't blocked by `prefers_machine` and, on a remote tracker, is\n     \
         assigned to you (`me` in `shelbi issue list`'s owner column), dispatch\n     \
         per the normal auto-dispatch contract.",
    ),
];

/// Apply both tracker-ownership rewrites, but only when the copy carries both
/// legacy passages verbatim (an unedited copy); otherwise the text is returned
/// unchanged. Shared by the sniffer and the healer's write-back so the two can
/// never diverge.
pub(crate) fn apply_tracker_ownership_rewrites(text: &str) -> String {
    if text.contains(TRACKER_OWNERSHIP_MARKER)
        || !TRACKER_OWNERSHIP_REWRITES.iter().all(|(legacy, _)| text.contains(legacy))
    {
        return text.to_string();
    }
    TRACKER_OWNERSHIP_REWRITES
        .iter()
        .fold(text.to_string(), |acc, (legacy, new)| acc.replacen(legacy, new, 1))
}

/// Sniff an orchestrator `instructions.md` whose dispatch rules predate the
/// tracker-ownership gate (no "only dispatch issues assigned to you on a remote
/// tracker" rule).
///
/// A default change only reaches NEW projects via the shipped template; existing
/// projects carry their own copy, so this hands them the change on next boot (per
/// the AGENTS.md "Changing shipped defaults" guardrail). An unedited copy is
/// patched in place ([`Classification::AutoHeal`]); one whose dispatch rules the
/// user edited routes to [`Classification::NeedsJudgment`] so the orchestrator
/// merges the rule into its customized copy. Only copies that actually carry the
/// ready-dispatch rule are in scope. Idempotent once the marker is present.
fn sniff_tracker_ownership_dispatch(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if text.contains(TRACKER_OWNERSHIP_MARKER) || !text.contains("to_category=ready") {
        return;
    }
    let unedited = apply_tracker_ownership_rewrites(text) != text;
    out.push(finding(
        entry,
        if unedited {
            Classification::AutoHeal
        } else {
            Classification::NeedsJudgment
        },
        if unedited {
            TRACKER_OWNERSHIP_AUTOHEAL_CODE
        } else {
            TRACKER_OWNERSHIP_JUDGMENT_CODE
        },
        "orchestrator dispatch rules don't limit dispatch to issues assigned to you — on a \
         shared remote tracker a teammate's card entering `ready` reaches your feed, and the \
         ready-dispatch and heartbeat missed-dispatch rules would try to start it (Shelbi now \
         refuses, so the attempt just fails)",
        "Add to the ready-dispatch reaction rule: \"Only dispatch issues assigned to you on a \
         remote tracker.\" — dispatch only lines carrying `owner=me`, silently skip \
         `owner=other:<login>` and `owner=unassigned`, never pass `--take` yourself (the user \
         claims an issue with `shelbi issue start <id> --take`), and a line with no `owner=` is \
         a filesystem board where every issue is yours. In the heartbeat's missed-dispatch \
         sweep, only dispatch an issue that on a remote tracker is assigned to you (`me` in \
         `shelbi issue list`'s owner column). Mirror the shipped default template.",
        locate_line_containing(text, "to_category=ready"),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator dispatch rules — `claim=on_start` (the `assigned_only` agent
// rule off lets an unassigned tracker issue be started, claiming it)

/// Code for an unedited ready-dispatch rule that lacks the `claim=on_start`
/// paragraph: patched in place.
pub(crate) const CLAIM_ON_START_AUTOHEAL_CODE: &str = "ORCH_CLAIM_ON_START_DISPATCH_MISSING";

/// Code for an edited ready-dispatch rule that lacks it: handed to the
/// orchestrator for judgment.
pub(crate) const CLAIM_ON_START_JUDGMENT_CODE: &str = "ORCH_CLAIM_ON_START_DISPATCH_EDITED";

/// What the healed rule carries; a copy containing it is current.
pub(crate) const CLAIM_ON_START_MARKER: &str = "`claim=on_start`";

/// The end of the tracker-ownership paragraph as shipped, and the same with
/// the `claim=on_start` paragraph after it. With the project's
/// `issue_tracker.agent_rules.assigned_only` off, an unassigned issue's task
/// lines carry `owner=unassigned claim=on_start`, and a plain `shelbi issue
/// start` claims it; without this paragraph the orchestrator would still skip
/// every `owner=unassigned` line.
pub(crate) const CLAIM_ON_START_REWRITE: (&str, &str) = (
    "  line with no `owner=` is from a filesystem board, where every issue is\n  yours.\n",
    "  line with no `owner=` is from a filesystem board, where every issue is\n  yours.\n\n  \
     **Unassigned issues, when the project allows them.** With the project's\n  \
     \"Only work on issues assigned to me\" agent rule off, a line for an\n  \
     unassigned issue also carries `claim=on_start` (`owner=unassigned\n  \
     claim=on_start`): dispatch it like `owner=me`, with a plain `shelbi issue\n  \
     start <id>` (no `--take`), which assigns it to you on the tracker first.\n  \
     `owner=other:<login>` stays off limits either way.\n",
);

/// Add the `claim=on_start` paragraph after the shipped tracker-ownership
/// paragraph, when that paragraph is there verbatim (an unedited copy) and the
/// marker isn't; otherwise the text is returned unchanged. Shared by the
/// sniffer and the healer.
pub(crate) fn apply_claim_on_start_rewrite(text: &str) -> String {
    let (legacy, new) = CLAIM_ON_START_REWRITE;
    if text.contains(CLAIM_ON_START_MARKER) || !text.contains(legacy) {
        return text.to_string();
    }
    text.replacen(legacy, new, 1)
}

/// Sniff an orchestrator `instructions.md` whose ready-dispatch rule doesn't
/// know `claim=on_start`. Judged against the copy as the tracker-ownership heal
/// (which runs first) leaves it, so a copy that predates both still auto-heals
/// in one pass. Only copies that carry the ready-dispatch rule are in scope.
fn sniff_claim_on_start_dispatch(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.contains(CLAIM_ON_START_MARKER) || !text.contains("to_category=ready") {
        return;
    }
    let base = apply_tracker_ownership_rewrites(text);
    let unedited = apply_claim_on_start_rewrite(&base) != base;
    out.push(finding(
        entry,
        if unedited { Classification::AutoHeal } else { Classification::NeedsJudgment },
        if unedited { CLAIM_ON_START_AUTOHEAL_CODE } else { CLAIM_ON_START_JUDGMENT_CODE },
        "orchestrator dispatch rules skip every `owner=unassigned` line, but a project whose \
         \"Only work on issues assigned to me\" agent rule is off lets its agents start \
         unassigned tracker issues (those lines carry `claim=on_start`)",
        "After the \"Only dispatch issues assigned to you on a remote tracker.\" paragraph of the \
         ready-dispatch reaction rule, add: a line for an unassigned issue that also carries \
         `claim=on_start` (the project's \"Only work on issues assigned to me\" rule is off) is \
         dispatched like `owner=me`, with a plain `shelbi issue start <id>` (no `--take`), which \
         assigns it to you on the tracker first; `owner=other:<login>` stays off limits. Mirror \
         the shipped default template.",
        locate_line_containing(text, "to_category=ready"),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator guidance on local issues (a workflow's `tracked` setting, and
// `issue add --local` / `--tracked`, keep some issues off the tracker)

/// Code for an orchestrator copy that predates local issues on a tracker
/// project.
pub(crate) const ORCH_LOCAL_ISSUES_CODE: &str = "ORCH_LOCAL_ISSUES_GUIDANCE_MISSING";

/// What the shipped guidance carries; a copy containing it is current.
pub(crate) const ORCH_LOCAL_ISSUES_MARKER: &str = "issue add --local";

/// Flag orchestrator instructions that don't know an issue on a tracker
/// project can stay local. Without the guidance the orchestrator files every
/// new issue in Linear or GitHub (even scratch work nobody asked to track),
/// passes `--tracked` to subtasks, and reads a task line with no `owner=` as
/// a filesystem board only.
///
/// The fix spans user-forkable prose (the new-work rule, the ownership
/// paragraph, the command reference, and `zenmode.md`), so it routes to
/// [`Classification::NeedsJudgment`]. Only copies that teach `shelbi issue
/// add` are in scope; a copy carrying the marker never fires, so the sniff is
/// idempotent.
fn sniff_orchestrator_local_issues(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.contains(ORCH_LOCAL_ISSUES_MARKER) || !text.contains("shelbi issue add") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_LOCAL_ISSUES_CODE,
        "orchestrator instructions don't know that an issue on a tracker project can stay \
         local (a workflow marked `local`, or `shelbi issue add --local`), so every new issue \
         is filed in Linear or GitHub even when the user never asked to track it, and a task \
         line with no `owner=` is read as a filesystem board only",
        "Under `## How to decide`, after the New work request rule, add: when the project has \
         an issue tracker, file work the user hasn't asked to track there (a quick experiment, \
         design-lab or scratch work, your own notes) on a workflow `shelbi workflow list` marks \
         `local`, or with `shelbi issue add --local`; don't create a tracker issue only to have \
         something to manage; file work the user wants tracked, and anything they named a \
         tracker issue for, as tracked; when unsure, ask once; a subtask follows the subtask \
         workflow's own setting, so don't pass `--tracked` to one unless the user asked. In the \
         ready-dispatch ownership paragraph, say a line with no `owner=` is a local issue (a \
         filesystem board, or an issue kept off the tracker), and every local issue is yours. \
         In `## Tool surface`, list `--local` / `--tracked` on `shelbi issue add`, `shelbi \
         workflow list` (marks each workflow `tracked` or `local`), and `shelbi issue \
         track|untrack <id>` and `shelbi workflow move-issues <workflow> --to local|tracker` \
         (only when the user asks); in the `zen scan` entry, say local issues on a tracker \
         project are always eligible. In `zenmode.md`, add the same sentence after the note \
         that the scan excludes issues not assigned to you. Mirror the shipped default \
         templates.",
        locate_line_containing(text, "shelbi issue add"),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator guidance on board rules (`issue_tracker.<tracker>.rules`
// decide which tracker issues are on the board; `Plans/tracker-matching-rules.md`)

/// Code for an orchestrator copy that predates board rules.
pub(crate) const ORCH_BOARD_RULES_CODE: &str = "ORCH_BOARD_RULES_GUIDANCE_MISSING";

/// What the shipped guidance carries; a copy containing it is current.
pub(crate) const ORCH_BOARD_RULES_MARKER: &str = "issue add --rule";

/// Flag orchestrator instructions that don't know about board rules. Without
/// the guidance the orchestrator never names a rule when the user asks for
/// one, takes an `issue add` refusal for a failure to report (or works around
/// it by filing the work local), has no reaction to `issue-joined-board` /
/// `issue-left-board` / `board-rules-changed`, and may recreate an issue that
/// only stopped matching.
///
/// The fix spans user-forkable prose (the new-work rule, the reaction rules
/// and the command reference), so it routes to
/// [`Classification::NeedsJudgment`]. Only copies that teach `shelbi issue
/// add` are in scope; a copy carrying the marker never fires, so the sniff is
/// idempotent.
fn sniff_orchestrator_board_rules(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.contains(ORCH_BOARD_RULES_MARKER) || !text.contains("shelbi issue add") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_BOARD_RULES_CODE,
        "orchestrator instructions don't know about board rules (which tracker issues are on \
         the board), so a new tracker issue is never filed under the rule the user names, an \
         `issue add` refusal isn't acted on, and the `issue-joined-board` / `issue-left-board` / \
         `board-rules-changed` events have no reaction rule",
        "Under `## How to decide`, after the New work request rule's local-or-tracked paragraph, \
         add a **Board rules** paragraph: a tracker issue is on the board while an enabled \
         include rule matches it and no exclude rule does (`shelbi tracker rules list`); every \
         new tracked issue is created under one rule, and `shelbi issue add` gives it what the \
         rule requires; when the user names a rule, pass `shelbi issue add --rule <name>`, \
         otherwise leave `--rule` off; if `issue add` refuses (\"No board rule would show this \
         issue\"), nothing was created: when the fix is a choice the work decides (a `--label`, \
         `--assignee`, `--milestone`, `--type` or `--tracker-project` value it lists, or another \
         `--rule`), pick what fits and run it again, otherwise tell the user and ask; don't edit \
         the board rules or file the work `--local` to get past a refusal unless the user says \
         to; board rules don't apply to local issues. In `## Reaction rules`, add: \
         `issue-joined-board id=<id> [rule=<name>]` (on the board in its synced status; in a \
         `ready`-category status it's ready work to dispatch per the ready rule, otherwise \
         informational); `issue-left-board id=<id> reason=unmatched` (still open on the \
         tracker, not deleted or done: don't recreate, move or close it; work under way is held \
         on the board instead; explain with `shelbi issue why <id>` if the user expected it); \
         `board-rules-changed joined=<n> left=<m>` (the rules were edited and the board re-read; \
         mention non-zero counts and dispatch newly joined ready work). In `## Tool surface`, \
         list `shelbi issue add \"Title\" --rule <name>`, `shelbi issue why <ref>` and `shelbi \
         tracker rules list` (changing rules only when the user asks). Mirror the shipped \
         default template.",
        locate_line_containing(text, "shelbi issue add"),
    ));
}

/// Each passage the board-rules guidance added to the shipped orchestrator
/// template, as `(anchor, added)`: the text added right after `anchor`.
/// Cutting them rebuilds the template as it shipped before board rules,
/// which the tests run the sniffer against.
#[cfg(test)]
const BOARD_RULES_TEMPLATE_EDITS: [(&str, &str); 3] = [
    (r#"  `untrack`, `shelbi workflow move-issues`) is only on the user's word.
"#, r#"
  **Board rules.** A GitHub or Linear project can have board rules
  (`shelbi tracker rules list`): a tracker issue is on the board while an
  enabled include rule matches it and no exclude rule does. Every new tracked
  issue is created under one rule, and `shelbi issue add` gives it what that
  rule requires (its labels, assignee, milestone, project) so it lands on the
  board. When the user names a rule ("file it under Triage"), pass
  `shelbi issue add --rule <name>`; otherwise leave `--rule` off and the first
  rule the issue can meet is used. If `issue add` refuses ("No board rule would
  show this issue"), nothing was created, and the message names each rule and
  what the issue lacks. When the fix is a choice the work decides (one of the
  `--label`, `--assignee`, `--milestone`, `--type` or `--tracker-project`
  values it lists, or another `--rule`), pick what fits and run it again;
  otherwise tell the user what it said and ask. Don't edit the board rules, or
  file the work `--local`, just to get past a refusal: only on the user's word.
  Board rules don't apply to local issues.
"#),
    (r#"  only `needs_judgment > 0` needs you.
"#, r#"
- `project=<you> issue-joined-board id=<id> [rule=<name>]` → a tracker issue
  now matches the board rules (`rule=` is the first rule it matched): it was
  filed, or labelled, assigned or moved on the tracker into a rule. It's on the
  board in its synced status. If that status is in the `ready` category, it's
  ready work: dispatch it per the ready rule above (the same ownership checks
  apply). Otherwise it's informational.

- `project=<you> issue-left-board id=<id> reason=unmatched` → a tracker issue
  stopped matching the board rules (relabelled, reassigned, or caught by an
  exclude rule) and left the board. It is still open on the tracker: not
  deleted, not done. Don't recreate it, move it or close it. An issue with work
  under way never leaves this way; it stays on the board marked "No longer
  matches" until it's done. If the user was expecting it, say it left and why
  (`shelbi issue why <id>`).

- `project=<you> board-rules-changed joined=<n> left=<m>` → the user edited the
  board rules and the board was re-read under them. No per-issue lines follow.
  If `n` or `m` is above 0, mention the counts in your next reply; check the
  board for newly joined `ready`-category issues to dispatch.
"#),
    (r#"- `shelbi issue list` / `shelbi issue show <id>` — read the board.
"#, r#"- `shelbi issue add "Title" --rule <name>` — create a tracker issue under
  that board rule, which adds what the rule requires. `--label`, `--assignee`,
  `--milestone`, `--type` and `--tracker-project` pick a value the rule leaves
  open.
- `shelbi issue why <ref>` — why an issue is or isn't on the board: the rules
  that matched it, held (work under way, no longer matches), hidden by an
  exclude rule, out of scope, or local. `<ref>` is a Shelbi id, `#123`,
  `ENG-123` or a URL.
- `shelbi tracker rules list` — the board rules in order: on or off, include
  or exclude, what each matches and how many open issues. `shelbi tracker
  rules show <name>` for one. Change the rules (`add`, `edit`, `mv`, `on`,
  `off`, `rm`) only when the user asks.
"#),
];

/// The shipped orchestrator template as it stood before the board-rules
/// guidance.
#[cfg(test)]
pub(crate) fn pre_board_rules_template() -> String {
    BOARD_RULES_TEMPLATE_EDITS.iter().fold(
        shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.to_string(),
        |acc, (anchor, added)| {
            let after = format!("{anchor}{added}");
            assert!(acc.contains(&after), "shipped template lacks: {after}");
            acc.replacen(&after, anchor, 1)
        },
    )
}

// ---------------------------------------------------------------------------
// Orchestrator and Zen guidance on issues that hand off a result
// (`produces: result`, `Plans/standalone-project-workflows.md` §6)

/// Code for an orchestrator copy that predates issues that hand off a result.
pub(crate) const ORCH_RESULT_ISSUES_CODE: &str = "ORCH_RESULT_ISSUES_MISSING";

/// What the shipped result rules carry; a copy containing it has them.
pub(crate) const ORCH_RESULT_ISSUES_MARKER: &str = "shelbi issue result";

/// The missed-marker condition from before result issues. The shipped rules
/// say "the branch is ahead of `main` ..., or ... a result file exists", so a
/// copy still carrying this exact line hasn't fixed its missed-marker rules,
/// even if it has the result rules.
pub(crate) const ORCH_MISSED_MARKER_BRANCH_ONLY: &str = "Branch is ahead of `main` (any number of commits).";

/// Flag orchestrator instructions that don't know about issues that hand off a
/// result. Without the rules the orchestrator reviews a result issue as an
/// empty branch, has no reaction to the hub's `result` lines (a failed result
/// on a workflow with no review status sits in progress unnoticed), and its
/// missed-marker rules require a branch ahead of `main`, which a result issue
/// never has, so its missed marker is never recovered.
///
/// The fix spans user-forkable prose (the reaction rules, the heartbeat and
/// overdue missed-marker rules, the command reference, and the Zen reaction
/// rule), so it routes to [`Classification::NeedsJudgment`]. Only copies that
/// react to handoffs are in scope; a copy with the marker and without the old
/// missed-marker line never fires, so the sniff is idempotent.
fn sniff_orchestrator_result_issues(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("to_category=handoff") && !text.contains(ORCH_MISSED_MARKER_BRANCH_ONLY) {
        return;
    }
    let has_rules = text.contains(ORCH_RESULT_ISSUES_MARKER);
    let old_missed_marker = text.contains(ORCH_MISSED_MARKER_BRANCH_ONLY);
    if has_rules && !old_missed_marker {
        return;
    }
    let anchor = if old_missed_marker { ORCH_MISSED_MARKER_BRANCH_ONLY } else { "to_category=handoff" };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_RESULT_ISSUES_CODE,
        "orchestrator instructions predate issues that hand off a result (`produces: \
         result`): a result issue is reviewed as an empty branch, the hub's `result` lines \
         (a failed result left in progress) get no reaction, and the missed-marker rules \
         require a branch ahead of `main`, which a result issue never has",
        "In the heartbeat and overdue missed-marker rules, replace the condition `Branch is \
         ahead of `main`` with: the branch is ahead of `main`, or, on a workflow that produces \
         a result, a result file exists (`.shelbi/result.md` in the worktree); and for a result \
         issue, tell the worker to write the ready marker (`shelbi message <task-id> directive \
         ...`) instead of moving the card, because a hand move skips saving the result. After \
         the `to_category=handoff reason=workspace:ready-marker` rule, add that a result issue \
         has no branch, PR or diff (read it with `shelbi issue result <id>`), and under Zen it \
         takes the result path in `zenmode.md`; then add a rule for `result project=<you> ... status=<s>` lines: \
         `saved` needs nothing, `refused` is the worker's to fix (ask the user before moving \
         the issue to a workflow that produces changes), `needs-attention` means read the \
         result and ask the user whether to send it back, accept it or cancel it, \
         `comment-posted` / `comment-failed` are ignored, and `comment-abandoned` means tell the \
         user the result never reached the tracker. In `## Tool surface`, say `shelbi \
         zen probe` reports `kind: result` (outcome, summary, `accept_to`, `accept_run`, \
         `zen_may_accept`, `refusal`) for a result issue, and list `shelbi issue result \
         <id>`. In the Zen ready-marker reaction, send a result issue through the result path \
         in `zenmode.md`: never accept a `failed` or `partial` result, or across an edge with \
         `run:` commands unless the workflow's `zen:` block says `accept_run: true`. Mirror \
         the shipped default template.",
        locate_line_containing(text, anchor),
    ));
}

/// Code for orchestrator instructions whose result rules predate the hub giving
/// up on a result's tracker comment.
pub(crate) const ORCH_RESULT_COMMENT_ABANDONED_CODE: &str = "ORCH_RESULT_COMMENT_ABANDONED_MISSING";

/// Flag orchestrator instructions that know the hub's `comment-failed` line and
/// say a failure is always retried, but not `comment-abandoned`, the line it
/// writes when it stops trying. The user is then never told that the issue in
/// their tracker has no result on it.
///
/// The rule sits in prose a project may have forked, so
/// [`Classification::NeedsJudgment`]. A copy with no result rules gets
/// [`ORCH_RESULT_ISSUES_CODE`] instead, whose fix covers this line too.
fn sniff_orchestrator_result_comment_abandoned(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("comment-failed") || text.contains("comment-abandoned") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_RESULT_COMMENT_ABANDONED_CODE,
        "orchestrator instructions say a result's failed tracker comment is always retried, but the \
         hub now stops after a set number of tries and writes `status=comment-abandoned`, which has \
         no rule",
        "In the rule for `result project=<you> ... status=<s>` lines, keep ignoring `comment-posted` \
         and `comment-failed` (a failure is retried less and less often), and add one for \
         `status=comment-abandoned`: the hub gave up posting the result to the tracker, and \
         `reason=` has the last error. Tell the user, and that `shelbi issue result <id>` still \
         prints it. Mirror the shipped default template.",
        locate_line_containing(text, "comment-failed"),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator guidance on projects without Git or GitHub
// (`Plans/standalone-project-workflows.md`)

/// Heading of the orchestrator's section on projects without Git or GitHub.
pub(crate) const ORCH_PROJECT_KINDS_HEADING: &str = "## Projects without Git or GitHub";

/// Code for orchestrator instructions with nothing on those projects. An
/// auto-heal: the shipped section is appended, never interleaved.
pub(crate) const ORCH_PROJECT_KINDS_CODE: &str = "ORCH_PROJECT_KINDS_MISSING";

/// Code for a copy where the project wrote its own words on them, which the
/// shipped section could contradict: handed to the orchestrator for judgment.
pub(crate) const ORCH_PROJECT_KINDS_EDITED_CODE: &str = "ORCH_PROJECT_KINDS_EDITED";

/// The setting the shipped section tells a No Git project by. A copy that
/// names it knows about No Git, whatever its section is called.
const ORCH_PROJECT_KINDS_MARKER: &str = "git.host: none";

/// The shipped section (heading and body), read out of the default template so
/// the appended copy is always the current wording.
pub(crate) fn shipped_project_kinds_section() -> String {
    let body = markdown_section(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, ORCH_PROJECT_KINDS_HEADING)
        .expect("the shipped orchestrator template says what differs without Git or GitHub");
    format!("{ORCH_PROJECT_KINDS_HEADING}\n{}", body.trim_end())
}

/// Whether `text` has a rule the section corrects: it reacts to handoffs, or
/// checks a branch for a missed marker. Others have nothing to correct.
fn assumes_a_branch(text: &str) -> bool {
    text.contains("to_category=handoff") || text.contains("git status --porcelain")
}

fn has_project_kinds(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == ORCH_PROJECT_KINDS_HEADING) || text.contains(ORCH_PROJECT_KINDS_MARKER)
}

/// The first of the project's own words on a project with No Git. "no GitHub"
/// isn't one.
fn own_words_on_no_git(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    ["no git", "without git", "git.host"].iter().find_map(|words| {
        lower.match_indices(words).find_map(|(at, _)| {
            let end = at + words.len();
            let whole = !lower[end..].starts_with(|c: char| c.is_ascii_alphanumeric());
            whole.then(|| &text[at..end])
        })
    })
}

/// Append the shipped section to orchestrator instructions that say nothing
/// about these projects; any other text comes back unchanged. Purely additive.
/// The healer's write-back, on the same conditions as the sniffer.
pub(crate) fn append_project_kinds_section(text: &str) -> String {
    if !assumes_a_branch(text) || has_project_kinds(text) || own_words_on_no_git(text).is_some() {
        return text.to_string();
    }
    append_section(text, &shipped_project_kinds_section())
}

/// Flag orchestrator instructions with nothing on projects without Git or
/// GitHub. Such a copy recovers a missed marker only when a branch is ahead of
/// `main`, which never happens with No Git, and follows merge, pull request and
/// CI steps that can't work there.
///
/// The section stands on its own and says which rules it replaces, so a copy
/// silent on the subject gets it appended ([`Classification::AutoHeal`]) and
/// keeps every byte it had. A copy with its own words on No Git is never
/// written ([`Classification::NeedsJudgment`]). Idempotent: the heading, or the
/// setting's name, marks a current copy.
fn sniff_orchestrator_project_kinds(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !assumes_a_branch(text) || has_project_kinds(text) {
        return;
    }
    let own = own_words_on_no_git(text);
    out.push(finding(
        entry,
        if own.is_some() { Classification::NeedsJudgment } else { Classification::AutoHeal },
        if own.is_some() { ORCH_PROJECT_KINDS_EDITED_CODE } else { ORCH_PROJECT_KINDS_CODE },
        "orchestrator instructions don't say what differs in a project without Git, with no \
         remote, or not on GitHub: the overdue and missed-marker rules wait for a branch ahead \
         of `main`, and the merge, pull request and CI steps can't work there",
        "Add the shipped `## Projects without Git or GitHub` section: which kind of project this \
         is (`git.host: none` means No Git); a result issue is accepted with `shelbi issue move`, \
         never `shelbi action merge`; with no remote or no GitHub, skip the pull request, CI and \
         push steps; with No Git, one workspace changes files, changes are in the folder at once \
         and canceling doesn't take them out, accepting merges nothing, and an overdue worker is \
         finished when it is idle and its result or its files show it. Keep any customization. \
         Mirror the shipped default template.",
        match own {
            Some(words) => locate_line_containing(text, words),
            None => Location { line: text.lines().count().max(1), column: 1 },
        },
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator Zen carve-outs (the "don't move to `done`" / "don't
// auto-promote" rules hold only with Zen off)

/// Code for an unedited orchestrator copy whose new-work rule and "What you
/// don't do" list forbid promoting and merging outright: patched in place.
pub(crate) const ZEN_CARVEOUTS_AUTOHEAL_CODE: &str = "ORCH_ZEN_CARVEOUTS_MISSING";

/// Code for an edited copy that still states those rules unconditionally:
/// handed to the orchestrator for judgment.
pub(crate) const ZEN_CARVEOUTS_JUDGMENT_CODE: &str = "ORCH_ZEN_CARVEOUTS_EDITED";

/// What both healed passages carry; a copy containing it is current.
pub(crate) const ZEN_CARVEOUTS_MARKER: &str = "With Zen off";

/// Fragments of the unconditional rules, edited or not. A copy without the
/// marker that still carries one of them contradicts `## Zen Mode`.
const ZEN_CARVEOUTS_LEGACY_FRAGMENTS: &[&str] = &[
    "auto-promote your own backlog entries",
    "that's the user's accept signal",
    "Triage belongs to the user",
];

/// Each passage the Zen carve-outs changed in the shipped orchestrator
/// template, as `(legacy forms, rewrite)`: the new-work rule's parenthetical,
/// and the two "What you don't do" bullets (which said `tasks` before the
/// tasks-to-issues rename, hence the second form).
///
/// Stated flatly, these rules contradict `## Zen Mode`, which authorizes
/// exactly the promoting and merging they forbid. An orchestrator reading
/// both hesitates, and Claude Code's auto-mode permission check reads the flat
/// rule and denies a Zen `shelbi issue start` as undermining oversight. An
/// UNEDITED copy carries every passage in one of its legacy forms, so the
/// swap is deterministic and non-lossy (an auto-heal).
pub(crate) const ZEN_CARVEOUT_REWRITES: [(&[&str], &str); 2] = [
    (
        &["  They promote it into `ready` when they want it picked up. (Don't\n  \
           auto-promote your own backlog entries.)\n"],
        "  They promote it into `ready` when they want it picked up. (With Zen off,\n  \
         don't auto-promote your own backlog entries. With Zen on, a task filed\n  \
         from a direct user request is category 2 under `## Zen Mode`: promote\n  \
         and dispatch it.)\n",
    ),
    (
        &[
            "- Don't move issues into `done` — that's the user's accept signal.\n\
             - Don't auto-promote `backlog` → `ready`. Triage belongs to the user.\n",
            "- Don't move tasks into `done` — that's the user's accept signal.\n\
             - Don't auto-promote `backlog` → `ready`. Triage belongs to the user.\n",
        ],
        "- With Zen off: don't move issues into `done` (that's the user's accept\n  \
         signal) and don't auto-promote `backlog` → `ready` (triage belongs to the\n  \
         user). With Zen on, `## Zen Mode` authorizes both: promoting and\n  \
         dispatching eligible backlog, and merging handoffs that pass the\n  \
         merge-conditions flow. Do them without asking.\n",
    ),
];

/// Apply the Zen carve-out rewrites, but only when the copy carries every
/// passage in a legacy form (an unedited copy) and not the marker; otherwise
/// the text is returned unchanged. Shared by the sniffer and the healer's
/// write-back so the two can never diverge.
pub(crate) fn apply_zen_carveout_rewrites(text: &str) -> String {
    if text.contains(ZEN_CARVEOUTS_MARKER) {
        return text.to_string();
    }
    let mut out = text.to_string();
    for (forms, new) in ZEN_CARVEOUT_REWRITES {
        let Some(legacy) = forms.iter().find(|legacy| out.contains(*legacy)) else {
            return text.to_string();
        };
        out = out.replacen(legacy, new, 1);
    }
    out
}

/// Sniff an orchestrator `instructions.md` that forbids moving issues into
/// `done` and promoting `backlog` → `ready` without the Zen-off condition.
///
/// An unedited copy is patched in place ([`Classification::AutoHeal`]); a copy
/// where the user changed those lines is never written: if it still carries
/// the unconditional wording it routes to [`Classification::NeedsJudgment`] so
/// the orchestrator reconciles it with its customizations. Idempotent once the
/// marker is present.
fn sniff_orchestrator_zen_carveouts(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.contains(ZEN_CARVEOUTS_MARKER) {
        return;
    }
    let Some(fragment) = ZEN_CARVEOUTS_LEGACY_FRAGMENTS.iter().find(|f| text.contains(*f)) else {
        return;
    };
    let unedited = apply_zen_carveout_rewrites(text) != text;
    out.push(finding(
        entry,
        if unedited { Classification::AutoHeal } else { Classification::NeedsJudgment },
        if unedited { ZEN_CARVEOUTS_AUTOHEAL_CODE } else { ZEN_CARVEOUTS_JUDGMENT_CODE },
        "orchestrator instructions forbid moving issues into `done` and promoting `backlog` → \
         `ready` unconditionally, which contradicts `## Zen Mode` (it authorizes both); the \
         orchestrator hesitates, and Claude Code's auto-mode permission check denies a Zen \
         `shelbi issue start` as undermining oversight",
        "Make both rules hold only with Zen off. In the New work request rule, replace \"(Don't \
         auto-promote your own backlog entries.)\" with \"(With Zen off, don't auto-promote your \
         own backlog entries. With Zen on, a task filed from a direct user request is category 2 \
         under `## Zen Mode`: promote and dispatch it.)\". In `## What you don't do`, replace the \
         `done` and auto-promote bullets with: \"With Zen off: don't move issues into `done` \
         (that's the user's accept signal) and don't auto-promote `backlog` → `ready` (triage \
         belongs to the user). With Zen on, `## Zen Mode` authorizes both: promoting and \
         dispatching eligible backlog, and merging handoffs that pass the merge-conditions flow. \
         Do them without asking.\" Keep any customization. Mirror the shipped default template.",
        locate_line_containing(text, fragment),
    ));
}

/// The shipped orchestrator template as it stood before the Zen carve-outs.
#[cfg(test)]
pub(crate) fn pre_zen_carveouts_template() -> String {
    ZEN_CARVEOUT_REWRITES.iter().fold(
        shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.to_string(),
        |acc, (forms, new)| {
            assert!(acc.contains(new), "shipped template lacks: {new}");
            acc.replacen(new, forms[0], 1)
        },
    )
}

/// Each passage the local-issue guidance changed in the shipped
/// orchestrator template, as `(before, after)`. Reversing them rebuilds
/// the template as it shipped before local issues, which the older
/// ownership and `claim=on_start` heals still produce (their legacy
/// passages are fixed text), and which the local-issue sniffer must flag.
#[cfg(test)]
pub(crate) const LOCAL_ISSUES_TEMPLATE_EDITS: [(&str, &str); 4] = [
    (
        "  `ready` reaches your feed too. On a remote tracker every task line carries\n  \
         `owner=`: dispatch only `owner=me`, and silently skip `owner=other:<login>`\n  \
         (a teammate's) and `owner=unassigned` (`shelbi issue start` refuses them\n  \
         anyway). The user claims such an issue with `shelbi issue start <id>\n  \
         --take` or by assigning it on the tracker; never pass `--take` yourself. A\n  \
         line with no `owner=` is from a filesystem board, where every issue is\n  \
         yours.\n",
        "  `ready` reaches your feed too. On a remote tracker every tracked issue's\n  \
         task line carries `owner=`: dispatch only `owner=me`, and silently skip\n  \
         `owner=other:<login>` (a teammate's) and `owner=unassigned` (`shelbi issue\n  \
         start` refuses them anyway). The user claims such an issue with `shelbi\n  \
         issue start <id> --take` or by assigning it on the tracker; never pass\n  \
         `--take` yourself. A line with no `owner=` is a local issue (a filesystem\n  \
         board, or an issue kept off the tracker), and every local issue is yours.\n",
    ),
    (
        "- `shelbi issue add \"Title\"` — create an issue in `backlog` (the default).\n",
        "- `shelbi issue add \"Title\" [--local|--tracked]` — create an issue in\n  \
         `backlog` (the default). With an issue tracker connected, the workflow's\n  \
         setting decides whether a new issue lives in the tracker or stays on\n  \
         Shelbi's board; `--local` / `--tracked` override it for this one issue.\n  \
         With no tracker both are accepted and ignored.\n\
         - `shelbi workflow list` — the project's workflows; with an issue tracker\n  \
         connected each is marked `tracked` or `local`.\n\
         - `shelbi issue track <id>` / `shelbi issue untrack <id>` — move one issue\n  \
         into the tracker, or make it local. `shelbi workflow move-issues\n  \
         <workflow> --to local|tracker` moves a workflow's open issues. Only when\n  \
         the user asks.\n",
    ),
    (
        "  don't second-guess ownership. Both `zen scan` and the heartbeat `zen_eligible`\n  \
         count apply this filter identically.\n",
        "  don't second-guess ownership. Local issues on a tracker project (kept off the\n  \
         tracker) are always yours and always eligible. Both `zen scan` and the\n  \
         heartbeat `zen_eligible` count apply this filter identically.\n",
    ),
    (
        "  auto-promote your own backlog entries.)\n",
        "  auto-promote your own backlog entries.)\n\n  \
         **Local or tracked.** When the project has an issue tracker (Linear or\n  \
         GitHub), decide where each new issue lives. File work the user hasn't\n  \
         asked to track there (a quick experiment, design-lab or scratch work,\n  \
         your own notes) on a workflow `shelbi workflow list` marks `local`, or\n  \
         with `shelbi issue add --local`. Don't create a tracker issue only to have\n  \
         something to manage: a local issue is on the board and dispatches like\n  \
         any other. File work the user wants tracked, and anything they named a\n  \
         tracker issue for, as tracked (a `tracked` workflow, or `--tracked`).\n  \
         When unsure which they want, ask once. A subtask follows the subtask\n  \
         workflow's own setting; don't pass `--tracked` to a subtask unless the\n  \
         user asked for it. Moving an existing issue (`shelbi issue track` /\n  \
         `untrack`, `shelbi workflow move-issues`) is only on the user's word.\n",
    ),
];

/// The shipped orchestrator template as it stood before the local-issue
/// guidance (and so before the later Zen carve-outs too).
#[cfg(test)]
pub(crate) fn pre_local_issues_template() -> String {
    LOCAL_ISSUES_TEMPLATE_EDITS
        .iter()
        .fold(pre_zen_carveouts_template(), |acc, (before, after)| {
            assert!(acc.contains(after), "shipped template lacks: {after}");
            acc.replacen(after, before, 1)
        })
}

// ---------------------------------------------------------------------------
// Project registration YAML

/// Known-removed top-level project keys: fields that shipped in a past release
/// and have since been deleted from the model. Dropping one is an auto-heal
/// *only* when it carries no real data (an inert default) — a removed key that
/// still holds user data routes to needs_judgment so nothing is silently lost.
pub(crate) const REMOVED_PROJECT_KEYS: &[&str] = &["contextstore_sync", "assistant_name", "review"];

/// A project that used GitHub before Shelbi looked at where a project is
/// hosted, on a host whose name doesn't say so.
pub(crate) const PROJECT_GIT_HOST_CODE: &str = "PROJECT_GIT_HOST_UNSET";

/// Sniff projects that were already on GitHub through a host whose name
/// doesn't say so ([`shelbi_state::git_host::has_github_history`]). Detection
/// alone could call one plain Git, which merges without pull requests, so
/// `git.host: github` is written down. It goes in the file on this machine:
/// an in-repo project's `local.yaml`, never the one the repository shares.
fn sniff_git_host(entries: &[InventoryEntry], out: &mut Vec<UpgradeFinding>) {
    for entry in entries.iter().filter(|e| e.exists) {
        let project = scope_label(&entry.scope);
        let in_repo = entry.logical_id.ends_with(".registration.local");
        if !in_repo && !entry.logical_id.ends_with(".registration") {
            continue;
        }
        // A flat file beside a `local.yaml` is stale: nothing loads it.
        let stale = !in_repo
            && shelbi_state::project_dir(project).is_ok_and(|dir| dir.join("local.yaml").is_file());
        if stale || !shelbi_state::git_host::has_github_history(project) {
            continue;
        }
        out.push(finding(
            entry,
            Classification::AutoHeal,
            PROJECT_GIT_HOST_CODE,
            "the project uses GitHub on a host whose name doesn't say so, and `git.host:` isn't set",
            "Set `git.host: github`, so it keeps opening pull requests.",
            Location { line: 1, column: 1 },
        ));
    }
}

fn sniff_project_registration(
    project: &str,
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return; // a YAML syntax error is the lint's job
    };
    let Some(map) = value.as_mapping() else {
        return;
    };

    let allowed: BTreeSet<&str> = SHARED_PROJECT_FIELDS
        .iter()
        .chain(LOCAL_PROJECT_FIELDS.iter())
        .copied()
        .collect();

    for (k, v) in map {
        let Some(key) = k.as_str() else { continue };
        match key {
            "display_name" => sniff_display_name(project, entry, text, map, v, out),
            "workspace_permissions_mode" => {
                sniff_workspace_permissions_mode(entry, text, v, out)
            }
            "workers" => out.push(finding(
                entry,
                Classification::AutoHeal,
                "PROJECT_WORKERS_KEY_DEPRECATED",
                "top-level `workers:` is the pre-rename name for `workspaces:`",
                "Rename the key to `workspaces:` (same value).",
                locate_key(text, "workers"),
            )),
            // The `docs:` block's name before Documentation was called that.
            // Still read (an alias), but renamed so the file says `docs:`.
            // Both at once is a merge only the user can make.
            "wiki" if map.contains_key(Value::String("docs".into())) => out.push(finding(
                entry,
                Classification::NeedsJudgment,
                PROJECT_WIKI_KEY_BOTH_CODE,
                "the project has both a legacy `wiki:` block and a `docs:` block",
                "Keep the block that says where the project's docs live as `docs:` and remove `wiki:`.",
                locate_key(text, "wiki"),
            )),
            "wiki" => out.push(finding(
                entry,
                Classification::AutoHeal,
                PROJECT_WIKI_KEY_CODE,
                "top-level `wiki:` is the pre-rename name for `docs:`",
                "Rename the key to `docs:` (same value).",
                locate_key(text, "wiki"),
            )),
            k if REMOVED_PROJECT_KEYS.contains(&k) => {
                sniff_removed_key(entry, text, key, v, out)
            }
            k if !allowed.contains(k) => out.push(finding(
                entry,
                // Not a known field and not a known-removed one: could be a
                // typo or user data — never auto-drop it.
                Classification::NeedsJudgment,
                "PROJECT_UNKNOWN_KEY",
                &format!("unknown top-level project key `{key}`"),
                "Confirm whether this key is a typo, stale, or data to keep, then remove or fix it.",
                locate_key(text, key),
            )),
            _ => {}
        }
    }

    // `name:` that looks like a slug id rather than a free-form label — under
    // the new model the id is filename-derived, so a slug `name:` that differs
    // from the file stem is a rename decision, not a mechanical drop.
    if let Some(name) = get(&value, "name").and_then(Value::as_str) {
        let looks_like_id = name != project && validate_project_name(name).is_ok();
        if looks_like_id {
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "PROJECT_NAME_LOOKS_LIKE_ID",
                &format!("`name: {name}` looks like an id but the id is `{project}` (from the filename)"),
                "Decide whether this is the human label (keep) or an intended rename of the project id.",
                locate_key(text, "name"),
            ));
        }
    }

    // Nested surfaces.
    for ws_key in ["workspaces", "workers"] {
        if let Some(seq) = get(&value, ws_key).and_then(Value::as_sequence) {
            for item in seq {
                sniff_workspace_item(entry, text, item, out);
            }
        }
    }
    if let Some(seq) = get(&value, "machines").and_then(Value::as_sequence) {
        for item in seq {
            sniff_tag_shorthand(entry, text, item, "machine", out);
        }
    }
    if let Some(zen) = get(&value, "zen") {
        sniff_zen_danger_paths(entry, text, zen, out);
        sniff_zen_checks_msrv(entry, text, zen, out);
        sniff_zen_cargo_test_no_fail_fast(entry, text, zen, out);
    }
    // Reads both the top-level `disk:` and `zen:` keys, so it runs here with the
    // whole registration value rather than inside the zen fan-out above.
    sniff_disk_config_missing(entry, text, &value, out);
}

/// Sniff a project's `workspace_permissions_mode`. Absent configuration is now
/// neutral: shelbi passes no `--permission-mode` and each agent runs under the
/// user's own `permissions.defaultMode`. But older installs carry an *explicit*
/// value they never deliberately chose:
///
/// - `auto` — the value the pre-2026-09 scaffold always wrote, so shelbi kept
///   overriding the user's `defaultMode` on every launch even when they never
///   asked for a ceiling.
/// - `default` — the magic-string workaround that meant "pass nothing"; a real
///   absence expresses the same intent without the surprising literal.
///
/// Both route to [`Classification::NeedsJudgment`]: whether the value was a
/// deliberate ceiling or an inherited default is genuinely ambiguous (the
/// serialized form is identical either way), and dropping it changes launch
/// behavior for a user whose `defaultMode` isn't `auto` — a potentially lossy
/// rewrite the AGENTS.md guardrail says to hand to judgment, not auto-heal. A
/// deliberate ceiling (`acceptEdits` / `bypassPermissions` / `plan` / …) is
/// left untouched.
fn sniff_workspace_permissions_mode(
    entry: &InventoryEntry,
    text: &str,
    v: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(mode) = v.as_str() else { return };
    let (code, message) = match mode.trim() {
        "auto" => (
            "PROJECT_WORKSPACE_PERMISSIONS_MODE_IMPLICIT_AUTO",
            "`workspace_permissions_mode: auto` is the old shipped default — shelbi \
             passes `--permission-mode auto` on every launch, overriding your own \
             ~/.claude permissions.defaultMode even if you never chose a ceiling",
        ),
        "default" => (
            "PROJECT_WORKSPACE_PERMISSIONS_MODE_MAGIC_DEFAULT",
            "`workspace_permissions_mode: default` is the magic-string workaround for \
             \"pass no --permission-mode\"; an omitted key now expresses that directly",
        ),
        _ => return,
    };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        code,
        message,
        "If you want each agent to run under your own ~/.claude permissions.defaultMode, \
         remove the `workspace_permissions_mode:` line entirely. Keep it only if you \
         intend a concrete project-wide ceiling (plan | acceptEdits | bypassPermissions), \
         which clamps every agent's requested posture downward.",
        locate_key(text, "workspace_permissions_mode"),
    ));
}

/// Sniff an agent `agent.yaml` manifest for a live `permissions_mode:
/// read-only` (or `readonly`). This used to map onto Claude's *plan* mode,
/// which disables all tool use — so a claude-runner agent that declared it
/// (the review loader, the adversarial reviewer) could never run its
/// build/serve steps and stalled on an ExitPlanMode prompt. `read-only` now
/// maps to `default`, so the declaration is inert as a launch mode; but a
/// genuine no-edit posture belongs in a `permissions.deny` block on
/// `Edit`/`Write`/`NotebookEdit` in the agent's `settings.json`, which Claude
/// enforces without blocking the read/exec tools the agent needs.
///
/// Routed to [`Classification::NeedsJudgment`]: an agent manifest is
/// user-customizable config, and whether the author wants a true no-edit
/// posture (→ move to a deny block) or nothing at all (→ drop the key) is their
/// call, not a mechanical rewrite.
fn sniff_agent_manifest(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return; // a YAML syntax error is the lint's job
    };
    let mode = get(&value, "permissions_mode").and_then(Value::as_str);
    if matches!(mode.map(str::trim), Some("read-only") | Some("readonly")) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "AGENT_PERMISSIONS_MODE_READ_ONLY",
            "agent manifest declares `permissions_mode: read-only` — this no longer means \
             plan mode (a no-edit posture is enforced by a deny block now), and on a \
             claude runner it previously stalled the agent on an ExitPlanMode prompt",
            "Remove `permissions_mode: read-only` from the manifest. To keep a no-edit \
             posture, add a `permissions.deny` block on Edit/Write/NotebookEdit in this \
             agent's settings.json instead (which Claude enforces while still allowing the \
             read/exec tools the agent needs).",
            locate_key(text, "permissions_mode"),
        ));
    }
}

fn sniff_display_name(
    project: &str,
    entry: &InventoryEntry,
    text: &str,
    map: &yaml_serde::Mapping,
    display_value: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let display = display_value.as_str().unwrap_or_default();
    let name = map
        .get(Value::String("name".into()))
        .and_then(Value::as_str);
    // Under the old two-key shape `name:` was the id and `display_name:` the
    // label; under the new shape `name:` *is* the label and the id is the
    // filename stem. The migration is deterministic — the label becomes
    // `display_name`'s value — whenever the current `name:` is absent, already
    // equals `display_name`, or is just the now-redundant old id (it equals the
    // filename stem `project`). Only a `name:` that disagrees with *both*
    // `display_name` and the stem is genuinely ambiguous.
    let (class, fix) = match name {
        None => (
            Classification::AutoHeal,
            format!("Move the value to `name: {display}` and drop `display_name:`."),
        ),
        Some(n) if n == display => (
            Classification::AutoHeal,
            "Drop the redundant `display_name:` (it equals `name:`).".to_string(),
        ),
        Some(n) if n == project => (
            Classification::AutoHeal,
            format!(
                "`name: {n}` is the now-redundant old id (it equals the filename); set `name: {display}` and drop `display_name:`."
            ),
        ),
        Some(n) => (
            Classification::NeedsJudgment,
            format!(
                "`display_name: {display}` and `name: {n}` disagree (and `name:` isn't the id) — pick which is the label before dropping `display_name:`."
            ),
        ),
    };
    out.push(finding(
        entry,
        class,
        "PROJECT_DISPLAY_NAME_DEPRECATED",
        "`display_name:` is the pre-rename label key; the label is now `name:`",
        &fix,
        locate_key(text, "display_name"),
    ));
}

fn sniff_removed_key(
    entry: &InventoryEntry,
    text: &str,
    key: &str,
    v: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    // Inert (null / empty map / empty seq / false) → a safe drop. Anything
    // else may be data the user still wants, so hand it to a human.
    let inert = is_inert(v);
    let (class, fix) = if inert {
        (
            Classification::AutoHeal,
            format!("`{key}:` is a removed key with no data — drop it."),
        )
    } else {
        (
            Classification::NeedsJudgment,
            format!("`{key}:` is a removed key that still holds data — confirm it's safe to drop."),
        )
    };
    out.push(finding(
        entry,
        class,
        "PROJECT_REMOVED_KEY",
        &format!("`{key}:` is no longer a Shelbi configuration key"),
        &fix,
        locate_key(text, key),
    ));
}

fn sniff_workspace_item(
    entry: &InventoryEntry,
    text: &str,
    item: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(map) = item.as_mapping() else { return };
    let ws_name = map
        .get(Value::String("name".into()))
        .and_then(Value::as_str)
        .unwrap_or("<workspace>");

    if map.contains_key(Value::String("runner".into())) {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "WORKSPACE_RUNNER_REMOVED",
            &format!("workspace `{ws_name}` carries a `runner:` — workspaces no longer select a runner"),
            "Drop the per-workspace `runner:` (the dispatched agent owns runner selection).",
            locate_key(text, "runner"),
        ));
    }
    if let Some(role) = map.get(Value::String("role".into())).and_then(Value::as_str) {
        let fix = if role.eq_ignore_ascii_case("review") {
            "Replace `role: Review` with `tags: [review]`."
        } else {
            "Drop `role:` — it maps to no tag (only `review` carried meaning)."
        };
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "WORKSPACE_ROLE_DEPRECATED",
            &format!("workspace `{ws_name}` uses the legacy `role:` key"),
            fix,
            locate_key(text, "role"),
        ));
    }
    sniff_tag_shorthand(entry, text, item, "workspace", out);
}

/// Flag the scalar `tag:` alias and the bare-string `tags:` shorthand on a
/// workspace or machine — both fold to a `tags: [..]` list on load, so
/// rewriting them is a lossless normalization.
fn sniff_tag_shorthand(
    entry: &InventoryEntry,
    text: &str,
    item: &Value,
    kind: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(map) = item.as_mapping() else { return };
    let name = map
        .get(Value::String("name".into()))
        .and_then(Value::as_str)
        .unwrap_or("<item>");

    if map.contains_key(Value::String("tag".into())) {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "TAG_SHORTHAND_DEPRECATED",
            &format!("{kind} `{name}` uses the scalar `tag:` alias"),
            "Rewrite `tag: x` as `tags: [x]`.",
            locate_key(text, "tag"),
        ));
    }
    if let Some(tags) = map.get(Value::String("tags".into())) {
        if tags.is_string() {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                "TAG_SHORTHAND_DEPRECATED",
                &format!("{kind} `{name}` uses the bare-string `tags:` shorthand"),
                "Rewrite `tags: x` as `tags: [x]`.",
                locate_key(text, "tags"),
            ));
        }
    }
}

fn sniff_zen_danger_paths(
    entry: &InventoryEntry,
    text: &str,
    zen: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(dp) = get(zen, "danger_paths") else {
        return;
    };
    if dp.is_sequence() {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "ZEN_DANGER_PATHS_BARE_SEQ",
            "`zen.danger_paths` is a bare sequence — the current form is `{ extend: [...] }`",
            "Wrap the list: `danger_paths: { extend: [...] }`.",
            locate_key(text, "danger_paths"),
        ));
    } else if let Some(m) = dp.as_mapping() {
        let has_extend = m.contains_key(Value::String("extend".into()));
        let has_override = m.contains_key(Value::String("override".into()));
        if has_extend && has_override {
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "ZEN_DANGER_PATHS_CONFLICT",
                "`zen.danger_paths` sets both `extend:` and `override:` — only one is allowed",
                "Merge both into a single `extend:` (the built-in danger paths plus every path \
                 from both lists — the safe superset). If you meant `override:` (drop the \
                 built-in defaults), edit it by hand instead.",
                locate_key(text, "danger_paths"),
            ));
        }
    }
}

/// Distinctive token of the shipped MSRV local check. A `zen.checks.local`
/// list that already carries it needs no upgrade. Kept in sync with the shipped
/// scaffold default and the `shelbi msrv-check` subcommand by the drift guard in
/// this module's tests.
const MSRV_CHECK_MARKER: &str = "msrv-check";

/// Sniff a `zen.checks.local` block (project- or workflow-level) for a Rust
/// track that runs `cargo` checks but has no MSRV check. CI's `msrv` job builds
/// the workspace on the declared `rust-version`; the probe's stable-toolchain
/// checks don't, so a lockfile bump pulling in a dependency that needs a newer
/// Rust passes the probe and review and only fails in CI after handoff
/// (`uuid@1.27.0 requires rustc 1.89.0`, PR #1465). The shipped default now
/// lists `shelbi msrv-check`; existing projects carry their own forked checks,
/// so this hands the orchestrator a finding to add it.
///
/// Rust-gated by the presence of a `cargo` command so a non-Rust track is never
/// flagged. Routed to [`Classification::NeedsJudgment`]: the check list is
/// user-customizable and a registration/workflow auto-heal re-serializes the
/// YAML (dropping comments), so the orchestrator adds the entry to its own copy
/// rather than a lossy mechanical rewrite — per the AGENTS.md guardrail.
fn sniff_zen_checks_msrv(entry: &InventoryEntry, text: &str, zen: &Value, out: &mut Vec<UpgradeFinding>) {
    let Some(local) = get(zen, "checks")
        .and_then(|c| get(c, "local"))
        .and_then(Value::as_sequence)
    else {
        return;
    };
    let cmds: Vec<&str> = local.iter().filter_map(Value::as_str).collect();
    // Only a Rust track (one whose first token is `cargo`) needs the MSRV guard.
    let is_rust = cmds
        .iter()
        .any(|c| c.split_whitespace().next() == Some("cargo"));
    if !is_rust {
        return;
    }
    // Already carries an MSRV check (`shelbi msrv-check`, or a hand-rolled
    // `cargo +<ver> check`): nothing to add.
    if cmds.iter().any(|c| c.contains(MSRV_CHECK_MARKER)) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ZEN_CHECKS_MSRV_MISSING",
        "`zen.checks.local` runs cargo but has no MSRV check — a lockfile bump that needs a \
         newer Rust than the declared `rust-version` passes the probe and review, then fails \
         CI's `msrv` job after handoff",
        "Add a `shelbi msrv-check` entry to `zen.checks.local`: it builds the workspace on the \
         declared MSRV (Cargo.toml `rust-version`), mirroring CI's `msrv` job, and skips cleanly \
         when the toolchain can't be provisioned.",
        locate_key(text, "checks"),
    ));
}

/// Flag a Rust-track Zen project that predates the `disk:` config section
/// (added to cap the hub's shared cargo `target/` and warn on low disk). The
/// knobs default to 20 GiB whether or not the block is present, so this is not
/// a behavioral gap — it is a discoverability nudge, surfaced only for the
/// projects whose hub `target/` actually fills: those whose `zen.checks.local`
/// runs cargo (the same Rust signal [`sniff_zen_checks_msrv`] uses).
///
/// NeedsJudgment, not AutoHeal: materializing the block means re-serializing the
/// registration YAML (dropping user comments) or a surgical insert whose
/// placement is a judgment call, so the orchestrator adds it to its own copy
/// with judgment rather than risking a lossy rewrite. A project that already
/// has a `disk:` block never fires.
fn sniff_disk_config_missing(
    entry: &InventoryEntry,
    text: &str,
    value: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    // Already configured → nothing to suggest.
    if get(value, "disk").is_some() {
        return;
    }
    // Only a Rust-track Zen project (cargo in `zen.checks.local`) builds into
    // the hub's shared cargo target, so only it needs the cap / low-disk knobs.
    let is_rust_zen = get(value, "zen")
        .and_then(|z| get(z, "checks"))
        .and_then(|c| get(c, "local"))
        .and_then(Value::as_sequence)
        .map(|local| {
            local
                .iter()
                .filter_map(Value::as_str)
                .any(|c| c.split_whitespace().next() == Some("cargo"))
        })
        .unwrap_or(false);
    if !is_rust_zen {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "DISK_CONFIG_MISSING",
        "no `disk:` block — Rust build output accumulates in the hub's shared cargo `target/` \
         and can fill the data volume over a week of Zen builds",
        "Add a `disk:` block to cap the hub's shared cargo `target/` and set the low-disk warning \
         threshold: `disk: { target_cap_gib: 20, low_free_gib: 20 }` (both default to 20 GiB even \
         when the block is absent, so this only makes the knobs explicit and tunable).",
        locate_key(text, "zen"),
    ));
}

/// The flag that makes `cargo test` run every test binary instead of aborting
/// at the first failing one. Shared by the detect-side matcher and the
/// apply-side rewrite ([`super::config_upgrade_apply`]) so the two can't
/// disagree on its spelling.
pub(crate) const CARGO_TEST_NO_FAIL_FAST_FLAG: &str = "--no-fail-fast";

/// True when `cmd` is a `cargo test` invocation that would stop at the first
/// failing test binary — i.e. it runs `cargo test` and doesn't already pass
/// `--no-fail-fast`. On a loaded hub one failing binary otherwise hides every
/// crate after it from the Zen probe (and the probe log can't say which test
/// failed), so a local `cargo test` check wants `--no-fail-fast`.
///
/// Deliberately narrow: only a command whose first two whitespace tokens are
/// exactly `cargo` then `test` matches, so a `cargo build`, a `cargo nextest
/// run`, or a command that merely mentions cargo in an argument is never
/// touched.
pub(crate) fn cargo_test_without_no_fail_fast(cmd: &str) -> bool {
    let mut tokens = cmd.split_whitespace();
    if tokens.next() != Some("cargo") || tokens.next() != Some("test") {
        return false;
    }
    !cmd.split_whitespace()
        .any(|t| t == CARGO_TEST_NO_FAIL_FAST_FLAG)
}

/// Rewrite a fail-fast `cargo test` command to run every binary by inserting
/// `--no-fail-fast` immediately after the `test` subcommand token, preserving
/// the author's exact spacing elsewhere. Inserting it there (not appending)
/// keeps it ahead of any `--` libtest separator and any shell continuation, so
/// `cargo test --workspace -- --nocapture` and `cargo test --workspace && echo
/// ok` both rewrite correctly. Returns `None` when `cmd` isn't a fail-fast
/// `cargo test` (so the caller can safe-skip).
pub(crate) fn insert_no_fail_fast(cmd: &str) -> Option<String> {
    if !cargo_test_without_no_fail_fast(cmd) {
        return None;
    }
    // `cargo` then `test` are the first two whitespace tokens, so the first
    // `cargo` and the first `test` after it bound the subcommand token.
    let cargo_end = cmd.find("cargo")? + "cargo".len();
    let test_rel = cmd[cargo_end..].find("test")?;
    let insert_at = cargo_end + test_rel + "test".len();
    Some(format!(
        "{} {CARGO_TEST_NO_FAIL_FAST_FLAG}{}",
        &cmd[..insert_at],
        &cmd[insert_at..]
    ))
}

/// Flag a `zen.checks.local` list that carries a `cargo test` check without
/// `--no-fail-fast` (see [`cargo_test_without_no_fail_fast`]). One finding per
/// surface — the healer rewrites every matching line on that surface in a
/// single pass, so a surface with several such checks surfaces (and heals)
/// once. Shared by the project-registration and per-workflow `zen:` blocks.
fn sniff_zen_cargo_test_no_fail_fast(
    entry: &InventoryEntry,
    text: &str,
    zen: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(local) = get(zen, "checks")
        .and_then(|c| get(c, "local"))
        .and_then(Value::as_sequence)
    else {
        return;
    };
    let Some(cmd) = local
        .iter()
        .filter_map(Value::as_str)
        .find(|c| cargo_test_without_no_fail_fast(c))
    else {
        return;
    };
    out.push(finding(
        entry,
        Classification::AutoHeal,
        "ZEN_CARGO_TEST_NO_FAIL_FAST",
        "a `zen.checks.local` `cargo test` check has no `--no-fail-fast`, so it stops at the \
         first failing test binary — hiding every crate after it from the Zen probe and leaving \
         the probe log unable to say which test failed",
        "Add `--no-fail-fast` to the `cargo test` check so every binary runs and each failure is \
         reported.",
        locate_line_containing(text, cmd),
    ));
}

// ---------------------------------------------------------------------------
// statuses.yaml

fn sniff_statuses(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return;
    };
    let Some(seq) = get(&value, "statuses").and_then(Value::as_sequence) else {
        return;
    };
    for item in seq {
        if let Some(raw_id) = get(item, "id").and_then(Value::as_str) {
            if let Some(canonical) = legacy_status_id(raw_id) {
                out.push(finding(
                    entry,
                    Classification::AutoHeal,
                    "STATUS_ID_LEGACY",
                    &format!("status id `{raw_id}` is a legacy spelling of `{canonical}`"),
                    &format!("Rewrite the id to the canonical `{canonical}`."),
                    locate_key(text, "id"),
                ));
            }
        }
    }
}

/// `Some(canonical)` when `raw` is a legacy status-id spelling that
/// canonicalizes to a *different* string. Delegates to [`Column::from_status_id`]
/// (the single normalization table) so this never drifts from the loader; the
/// extra `wire_str` guard keeps the legitimate on-disk snake_case wire form
/// (`in_progress`) from being mistaken for a deprecation.
pub(crate) fn legacy_status_id(raw: &str) -> Option<String> {
    let canonical = Column::from_status_id(raw);
    let trimmed = raw.trim();
    if canonical.as_str() != trimmed && canonical.wire_str() != trimmed {
        Some(canonical.as_str().to_string())
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// workflow YAML

fn sniff_workflow(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return;
    };

    // `name: default` (or a `default.yaml` filename) is the legacy name for the
    // built-in `task` workflow.
    let stem = entry
        .canonical_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let declared_name = get(&value, "name").and_then(Value::as_str);
    if declared_name == Some("default") || (declared_name.is_none() && stem == "default") {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "WORKFLOW_DEFAULT_NAME",
            "`default` is the legacy name for the built-in `task` workflow",
            "Rename the workflow (and its file) to `task`.",
            locate_key(text, "name"),
        ));
    }

    // Per-status owner/agent shape.
    if let Some(statuses) = get(&value, "statuses").and_then(Value::as_sequence) {
        for item in statuses {
            sniff_workflow_status(entry, text, item, out);
        }
    }

    // A per-workflow `zen:` block may override the project's local checks:
    // same MSRV gap as the project-level checks (the `app` /
    // `remove-tmux-subtask` Rust tracks) and the same `cargo test` fail-fast gap.
    if let Some(zen) = get(&value, "zen") {
        sniff_zen_checks_msrv(entry, text, zen, out);
        sniff_zen_cargo_test_no_fail_fast(entry, text, zen, out);
    }

    sniff_workflow_produces(entry, text, out);
    sniff_workflow_terminal_edge_commands(entry, text, out);
}

/// A workflow that hands off no branch only by inference (it has a
/// `transitions:` block, and no edge in it pushes, opens a PR, merges or
/// restacks).
const WORKFLOW_PRODUCES_UNDECLARED_CODE: &str = "WORKFLOW_PRODUCES_UNDECLARED";
/// A workflow with neither `transitions:` nor `produces:`.
const WORKFLOW_TRANSITIONS_MISSING_CODE: &str = "WORKFLOW_TRANSITIONS_MISSING";

/// Sniff a workflow that leaves what its issues hand off to be guessed: no
/// `produces:`, and either transitions that use no branch or no transitions at
/// all. Files that name their git actions already say enough, so they get no
/// finding.
///
/// Reads the file through [`Workflow`] so the rule is the loader's own
/// ([`Workflow::inferred_produces`]). A file it can't read is the lint's
/// problem.
fn sniff_workflow_produces(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(workflow) = yaml_serde::from_str::<Workflow>(text) else {
        return;
    };
    if workflow.produces.is_some() {
        return;
    }
    let name = &workflow.name;
    if workflow.transitions.is_none() {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            WORKFLOW_TRANSITIONS_MISSING_CODE,
            &format!(
                "workflow `{name}` has no `transitions:` and no `produces:`, so a handoff needs commits and \
                 pushes them, but opens no PR, and accepting the issue merges nothing"
            ),
            "Declare `transitions:` with the actions its edges should run (the shipped `task` workflow has \
             in-progress to review: [push_branch, open_pr], and review to done: [push_branch, merge]), or \
             add `produces: result` if its issues hand off a written result and no branch.",
            locate_key(text, "name"),
        ));
    } else if workflow.inferred_produces() == Produces::Result {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            WORKFLOW_PRODUCES_UNDECLARED_CODE,
            &format!(
                "workflow `{name}` hands off no branch only because none of its transitions uses one; adding \
                 a single `push_branch` would change what it is"
            ),
            "Add `produces: result` and keep `transitions:` (an older Shelbi ignores the key and reads \
             them). If its issues do change the project's files, add `produces: changes` instead.",
            locate_key(text, "transitions"),
        ));
    }
}

/// A workflow edge into a done or archived status that declares `run:`
/// commands (or a `ready:` probe) but no `merge`.
pub(crate) const WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE: &str = "WORKFLOW_TERMINAL_EDGE_ACTIONS";

/// The comment that confirms a workflow's terminal-edge commands should run on
/// a hand move, and silences [`WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE`] for the
/// file.
pub(crate) const TERMINAL_EDGE_CONFIRMED_MARKER: &str = "shelbi: terminal edges run on hand moves";

/// Flag each edge into a done or archived status that has `run:` commands (or
/// a `ready:` probe) and no `merge`.
///
/// A hand move, a board drag or an Accept used to run an edge's actions only
/// when the edge merged, so these commands never ran that way. They do now,
/// before the card moves: a deploy on an accept edge, a teardown on a cancel
/// edge. Whether a command written under the old behavior should start running
/// is the user's call, so this is [`Classification::NeedsJudgment`]. Confirming
/// adds [`TERMINAL_EDGE_CONFIRMED_MARKER`] as a comment, which silences it.
///
/// `close_pr` and `delete_branch` on a cancel edge aren't flagged: the user
/// approved those for every project, and `delete_branch` keeps a branch holding
/// the only copy of its commits.
fn sniff_workflow_terminal_edge_commands(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if text.contains(TERMINAL_EDGE_CONFIRMED_MARKER) {
        return;
    }
    let Ok(workflow) = shelbi_core::Workflow::from_yaml_str(text) else {
        return;
    };
    // Reference-only status entries carry no category: read it from the
    // project's catalogue next to the workflow file (the defaults without one).
    let statuses = sibling_statuses(&entry.canonical_path);
    let workflow = workflow.clone().resolve_against(&statuses).unwrap_or(workflow);
    for edge in workflow.transitions.iter().flatten() {
        let Some(edge) = workflow.non_merge_terminal_edge(&edge.from, &edge.to) else {
            continue;
        };
        let what = match (edge.run.first(), &edge.ready) {
            (Some(cmd), _) => format!("runs `{cmd}`"),
            (None, Some(probe)) => format!("polls `{probe}`"),
            (None, None) => continue,
        };
        let needle = edge
            .run
            .first()
            .or(edge.ready.as_ref())
            .map(String::as_str)
            .unwrap_or("run:");
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE,
            &format!(
                "the `{} -> {}` edge {what} and doesn't merge. Moving a card there by hand, \
                 dragging it or accepting it never ran these commands; now they run before \
                 the card moves, and a failure keeps it where it was",
                edge.from, edge.to
            ),
            &format!(
                "Ask whether the edge's commands should run when a card is accepted, canceled or \
                 moved there by hand. If yes, add the comment `# {TERMINAL_EDGE_CONFIRMED_MARKER}` \
                 to the workflow file. If not, move the commands to another edge or remove them."
            ),
            locate_line_containing(text, needle),
        ));
    }
}

/// The status catalogue in `statuses.yaml` (or a legacy `statuses.yml`) beside
/// a workflow file, or the default catalogue when there's none to read.
fn sibling_statuses(workflow_path: &Path) -> ProjectStatuses {
    let Some(dir) = workflow_path.parent() else {
        return shelbi_core::default_project_statuses();
    };
    ["statuses.yaml", "statuses.yml"]
        .iter()
        .find_map(|name| std::fs::read_to_string(dir.join(name)).ok())
        .and_then(|text| ProjectStatuses::from_yaml_str(&text).ok())
        .unwrap_or_else(shelbi_core::default_project_statuses)
}

fn sniff_workflow_status(
    entry: &InventoryEntry,
    text: &str,
    item: &Value,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(map) = item.as_mapping() else { return };
    let owner = map
        .get(Value::String("owner".into()))
        .and_then(Value::as_str);
    let agent = map
        .get(Value::String("agent".into()))
        .and_then(Value::as_str);
    let status_id = map
        .get(Value::String("id".into()))
        .and_then(Value::as_str)
        .unwrap_or("<status>");

    match owner {
        // Bare `owner: agent` with no `agent:` — the runner is derived from the
        // status category on load. A deterministic fill, so an auto-heal.
        Some(o) if o.eq_ignore_ascii_case("agent") && agent.is_none() => {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                "WORKFLOW_BARE_OWNER",
                &format!("status `{status_id}` has `owner: agent` but no `agent:` — the agent is derived from its category"),
                "Add an explicit `agent:` (or let the pass fill it from the status category).",
                locate_key(text, "owner"),
            ));
        }
        // A named-owner form (`owner: <name>`, neither `user` nor `agent`)
        // alongside a *different* explicit `agent:` is a genuine conflict a
        // human must resolve.
        Some(o)
            if !o.eq_ignore_ascii_case("agent")
                && !o.eq_ignore_ascii_case("user")
                && agent.is_some()
                && agent != Some(o) =>
        {
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "WORKFLOW_OWNER_AGENT_CONFLICT",
                &format!(
                    "status `{status_id}` has a legacy named `owner: {o}` conflicting with `agent: {}`",
                    agent.unwrap_or_default()
                ),
                "Decide which agent owns this status, then set `owner: agent` + a single `agent:`.",
                locate_key(text, "owner"),
            ));
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// orchestrator instructions.md (Markdown)

/// The section heading whose body must exclude review-tagged slots from the
/// dev-dispatch pool. Shared with the drift-guard test so the sniff and the
/// shipped default can never disagree about the heading it keys on.
pub(crate) const FREE_WORKSPACE_SECTION_HEADING: &str = "## Free-workspace selection";

/// Sniff an orchestrator `instructions.md` for the review-slot exclusion clause
/// in its "Free-workspace selection" section.
///
/// A default change (excluding `review`-tagged workspaces from the dev
/// auto-dispatch pool) only reaches NEW projects via the shipped template;
/// existing projects carry their own copy of the instructions, so this sniffer
/// hands the orchestrator a boot finding to refresh it (per the AGENTS.md
/// "Changing shipped defaults" guardrail — a default change needs a sniffer to
/// reach existing installs).
///
/// This is an **absence** sniff: it fires only when the section header is
/// present but its body never mentions review slots. A prompt without the
/// section at all is too heavily customized to reason about — we don't
/// synthesize a section, we only flag one that predates the exclusion clause.
/// Routed to [`Classification::NeedsJudgment`] because the correct rewrite of a
/// user-customized prompt is a judgment call, not a mechanical patch.
fn sniff_orchestrator_instructions(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(section) = markdown_section(text, FREE_WORKSPACE_SECTION_HEADING) else {
        return;
    };
    // The exclusion clause necessarily names review slots; if the section body
    // never mentions "review" it predates the exclusion and needs refreshing.
    if !section.to_ascii_lowercase().contains("review") {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING",
            "orchestrator `Free-workspace selection` section doesn't exclude review-tagged \
             slots from the dev-dispatch pool",
            "Refresh the section to exclude `review`-tagged workspaces from auto-dispatch (an \
             idle review slot is not dev capacity) — mirror the shipped default template.",
            locate_line(text, FREE_WORKSPACE_SECTION_HEADING),
        ));
    }
}

/// The reaction-rules section whose body must cover dispatching an agent-owned
/// active status. Shared with the drift-guard test so the sniff and the shipped
/// default can never disagree about the heading it keys on.
pub(crate) const REACTION_RULES_SECTION_HEADING: &str = "## Reaction rules";

/// Marker the agent-owned-active dispatch rule necessarily carries: the `active`
/// move it keys on. Absent from every pre-fix reaction-rules section (which only
/// covered `ready`/`handoff`/`ci`/workspace lines), present in the shipped
/// default once the rule lands. Kept in sync with the template by the drift
/// guard in this module's tests.
const ORCH_ACTIVE_DISPATCH_MARKER: &str = "to_category=active";

/// Sniff an orchestrator `instructions.md` for the reaction rule that
/// auto-dispatches an agent-owned **active** status — an intermediate gate like
/// `adversarial-review` (declared `owner: agent` + `category: active` between
/// `in-progress` and `review`) that a card reaches from `handoff`/`in-progress`.
///
/// A default change (a card entering an `owner: agent` active status launches
/// that status's agent, the same way a `ready` issue does, and the prior
/// workspace is released rather than orphaned) only reaches NEW projects via the
/// shipped template; existing projects carry their own copy of the instructions,
/// so this sniffer hands the orchestrator a boot finding to refresh it (per the
/// AGENTS.md "Changing shipped defaults" guardrail — a default change needs a
/// sniffer to reach existing installs).
///
/// An **absence** sniff: it fires only when the `Reaction rules` section is
/// present but its body never keys on `to_category=active`. A prompt without the
/// section at all is too heavily customized to reason about — we don't
/// synthesize a rule, we only flag a section that predates it. Routed to
/// [`Classification::NeedsJudgment`] because the correct rewrite of a
/// user-customized prompt is a judgment call, not a mechanical patch.
fn sniff_orchestrator_active_dispatch(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let Some(section) = markdown_section(text, REACTION_RULES_SECTION_HEADING) else {
        return;
    };
    if !section.contains(ORCH_ACTIVE_DISPATCH_MARKER) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING",
            "orchestrator `Reaction rules` don't dispatch an agent-owned active status — a card \
             entering a custom `owner: agent` + `category: active` gate (e.g. `adversarial-review` \
             reached from `handoff`) never launches that gate's agent, so it sits parked and the \
             workspace that previously held it is left orphaned",
            "Add a reaction rule for a `to_category=active` line with no `agent=` in its reason: \
             when the status is `owner: agent`, dispatch its declared agent with `shelbi issue \
             start <id> --workspace <name>` (which keeps the card in the gate and releases the \
             prior workspace); when `owner: user`, do nothing; and ignore lines already carrying an \
             `agent=` segment (a dispatch you already made). Mirror the shipped default template.",
            locate_line(text, REACTION_RULES_SECTION_HEADING),
        ));
    }
}

/// Marker phrase the healed heartbeat `idle_workspaces` definition carries once
/// it notes the review-slot exclusion. Present only in the post-fix shipped
/// orchestrator template; absent from every prior copy, which defined the count
/// as "how many workspaces have no active-category issue" with no exclusion.
/// Kept in sync with the template by the drift guard in this module's tests.
const IDLE_WORKSPACES_REVIEW_EXCLUSION_MARKER: &str = "excluded from this count";

/// Anchor substring the heartbeat `idle_workspaces` definition carries in both
/// the pre- and post-fix copies — the definition's opening clause. Used to put
/// a prompt *in scope* for the sniff only when it actually defines the count.
const IDLE_WORKSPACES_DEFINITION_ANCHOR: &str = "idle_workspaces` is how";

/// Sniff an orchestrator `instructions.md` whose heartbeat `idle_workspaces`
/// definition predates the review-slot exclusion.
///
/// `idle_workspaces` counts only dev-dispatch workspaces: `review`-tagged slots
/// are excluded from the pool because they never take dev dispatch, so an idle
/// review slot is not spare capacity and a review slot serving a handoff task is
/// not a busy *dev* slot. The shipped template's definition now says so; a
/// forked copy from before the fix still defines the count as "how many
/// workspaces have no active-category issue", which disagrees with what the
/// heartbeat now emits and can mislead the orchestrator about spare capacity
/// when it gates a Zen scan on `idle_workspaces > 0`.
///
/// A default change (the count's definition) only reaches NEW projects via the
/// shipped template; existing projects carry forked copies, so this sniffer
/// hands the orchestrator a boot finding to refresh them (per the AGENTS.md
/// "Changing shipped defaults" guardrail). An **absence** sniff keyed on the
/// definition's stable anchor: in scope only when the definition is present,
/// idempotent once the healed marker appears. Routed to
/// [`Classification::NeedsJudgment`] because the correct rewrite of free-form,
/// user-customizable prose is a judgment call, not a mechanical patch.
fn sniff_heartbeat_idle_workspaces_review_exclusion(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if !text.contains(IDLE_WORKSPACES_DEFINITION_ANCHOR) {
        return;
    }
    if text.contains(IDLE_WORKSPACES_REVIEW_EXCLUSION_MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING",
        "the heartbeat's `idle_workspaces` definition doesn't note that `review`-tagged slots are \
         excluded from the count, so the orchestrator may read an idle review slot as spare dev \
         capacity (or its serving as a busy dev slot) and misjudge whether a Zen scan can place \
         eligible backlog work",
        "In the heartbeat event description, update the `idle_workspaces` definition to say it \
         counts how many *dev* workspaces have no active-category issue, with `review`-tagged \
         slots excluded (they never take dev dispatch, so an idle review slot is not spare dev \
         capacity), keeping it equal to the dev-slot view of `shelbi workspace list`. Mirror the \
         shipped default template.",
        locate_line_containing(text, IDLE_WORKSPACES_DEFINITION_ANCHOR),
    ));
}

/// Marker phrase the shipped orchestrator template's reaction rules carry once
/// they say a `-> waiting` workspace transition is not a workspace-free signal,
/// matched with whitespace folded so any line wrap of it reads as healed. Kept
/// in sync with the template by the drift guard in this module's tests.
const WAITING_NOT_FREE_MARKER_FLAT: &str = "`-> waiting` is not a free signal";

/// Anchor the reaction rules carry in every copy, before and after the fix:
/// the workspace-free rule's `working -> awaiting_input` transition. In scope
/// only when the copy reacts to workspace transitions at all.
const WAITING_NOT_FREE_ANCHOR: &str = "working -> awaiting_input`";

/// Sniff an orchestrator `instructions.md` whose reaction rules predate the
/// `waiting` workspace state.
///
/// A worker that ends its turn while a job it started (or its own background
/// work) will wake it now logs `working -> waiting`, not `-> awaiting_input`.
/// The hub never treats it as free, but a copy that doesn't know the state
/// might read any non-`working` transition as a free slot and dispatch onto a
/// worker that is about to resume. The shipped template says `-> waiting` is
/// not a free signal; existing projects carry forked copies, so this hands the
/// orchestrator a boot finding to add the rule. An absence sniff keyed on the
/// workspace-free rule's stable anchor, idempotent once the marker appears,
/// and [`Classification::NeedsJudgment`] because it edits user-customizable
/// prose.
fn sniff_orchestrator_waiting_not_free(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    if !text.contains(WAITING_NOT_FREE_ANCHOR) {
        return;
    }
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.contains(WAITING_NOT_FREE_MARKER_FLAT) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ORCH_WAITING_NOT_FREE_MISSING",
        "the reaction rules don't know the `waiting` workspace state: a worker that ended its turn \
         while a job it started (or its own background work) will wake it logs `working -> \
         waiting`, and a copy that reads that as a free slot could dispatch onto a worker about \
         to resume",
        "In the reaction rules, beside the workspace-free rule (`working -> awaiting_input` / \
         `-> idle`), add a rule that `-> waiting` is not a free signal: the worker is parked \
         until a `shelbi job run` / `job watch` it started reports back as a prompt, or its own \
         background work finishes, so treat a `waiting` workspace like a `working` one (no \
         dispatch, not idle, no nudge). Also note `waiting -> awaiting_input` is a free signal \
         like `working -> awaiting_input`. Mirror the shipped default template.",
        locate_line_containing(text, WAITING_NOT_FREE_ANCHOR),
    ));
}

// ---------------------------------------------------------------------------
// Orchestrator instructions — heartbeat (v1) / awareness (v2) variants

/// Code for an orchestrator copy with shipped heartbeat passages that predate
/// the variant markup, carried verbatim: each gains its marked awareness (v2)
/// counterpart in place (an auto-heal).
pub(crate) const AWARENESS_VARIANTS_AUTOHEAL_CODE: &str = "ORCH_AWARENESS_VARIANTS_MISSING";

/// Code for an orchestrator copy whose awareness (v2) composition would still
/// carry heartbeat-only rules: an edited passage the auto-heal couldn't match,
/// routed to the orchestrator for judgment.
pub(crate) const AWARENESS_VARIANTS_JUDGMENT_CODE: &str = "ORCH_AWARENESS_VARIANTS_EDITED";

/// Phrases only the heartbeat (v1) event rules carry: the Monitor-driven tail,
/// the bounded self-drain, and the periodic heartbeat sweep. An orchestrator
/// on the awareness system (v2) must never read them — events reach it on
/// their own, and a second reader would take them from under the delivery —
/// so a copy whose v2 composition still contains one needs refreshing. The
/// shipped template's v2 composition carries none (pinned by the drift guard
/// in this module's tests).
pub(crate) const HEARTBEAT_ONLY_RULE_MARKERS: &[&str] = &[
    "Monitor(command:",
    "--max-lifetime",
    "bounded sweep",
    "heartbeat sweep",
];

/// Add the shipped awareness variants to an orchestrator `instructions.md`:
/// every variant group of the shipped template whose heartbeat (v1) text the
/// copy carries verbatim, outside any marked block, is replaced by the whole
/// group (the same v1 text inside heartbeat markers, followed by its marked
/// awareness counterpart). Groups are matched in template order, each after
/// the previous one, so a passage that recurs (the dispatch command) pairs
/// with the right group. The heartbeat composition of the result equals the
/// input, so a v1 orchestrator reads exactly what it read before. An edited
/// passage doesn't match and is left alone. Shared by the sniffer and the
/// healer's write-back so the two can never diverge.
pub(crate) fn apply_awareness_variant_markers(text: &str) -> String {
    let mut out = text.to_string();
    let mut cursor = 0;
    for group in shelbi_state::awareness_variant_groups(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS) {
        if group.heartbeat.is_empty() {
            continue;
        }
        let marked = shelbi_state::awareness_marked_spans(&out);
        let free = |at: usize| marked.iter().all(|span| !span.contains(&at));
        let found = out[cursor..]
            .match_indices(group.heartbeat.as_str())
            .map(|(i, _)| cursor + i)
            .find(|&at| (at == 0 || out.as_bytes()[at - 1] == b'\n') && free(at));
        if let Some(at) = found {
            out.replace_range(at..at + group.heartbeat.len(), group.text);
            cursor = at + group.text.len();
        }
    }
    out
}

/// Sniff an orchestrator `instructions.md` that predates the heartbeat (v1) /
/// awareness (v2) variant markup.
///
/// The shipped template now teaches both event systems, the passages that
/// differ wrapped in `<!-- shelbi:heartbeat -->` / `<!-- shelbi:awareness -->`
/// blocks the launch composes by `orchestrator.awareness`. A default change
/// only reaches NEW projects; existing projects carry forked copies with no
/// markup, so on v2 their orchestrator would read the heartbeat sweep and the
/// Monitor-driven drain (per the AGENTS.md "Changing shipped defaults"
/// guardrail, this sniffer hands them the change):
///
/// * Each shipped heartbeat passage the copy carries verbatim gains its marked
///   v2 counterpart in place → [`Classification::AutoHeal`]. Non-lossy: the v1
///   composition is unchanged byte for byte, and user edits elsewhere stay.
/// * If the v2 composition of the (healed) copy would still carry a
///   heartbeat-only rule ([`HEARTBEAT_ONLY_RULE_MARKERS`]) — a passage the user
///   edited, so no exact match — → [`Classification::NeedsJudgment`], for the
///   orchestrator to wrap it in markers and write the v2 counterpart itself.
///
/// The text is first put through the other orchestrator auto-heals that touch
/// these passages (tmux commands, tracker ownership), so a copy they fix in
/// the same pass still counts as untouched here. Idempotent: a healed copy
/// matches nothing, and its v2 composition carries no heartbeat-only rule.
fn sniff_orchestrator_awareness_variants(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let normalized = apply_tracker_ownership_rewrites(&apply_tmux_instruction_rewrites(text));
    let healed = apply_awareness_variant_markers(&normalized);
    if healed != normalized {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            AWARENESS_VARIANTS_AUTOHEAL_CODE,
            "orchestrator instructions predate the awareness system: they carry only the \
             heartbeat (v1) event rules, so on `orchestrator.awareness: awareness` the \
             orchestrator would still arm a Monitor, self-drain and sweep on heartbeats",
            "Wrap each shipped heartbeat passage in `<!-- shelbi:heartbeat -->` markers and add \
             its `<!-- shelbi:awareness -->` counterpart (events arrive on their own, `--estimate` \
             on every start, `shelbi remind`, `shelbi job`, the digest rule). Mirror the shipped \
             default template.",
            locate_line_containing(text, "heartbeat"),
        ));
    }
    let v2 = shelbi_state::select_awareness_variant(&healed, shelbi_core::AwarenessMode::Awareness);
    if let Some(rule) = HEARTBEAT_ONLY_RULE_MARKERS.iter().find(|m| v2.contains(*m)) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            AWARENESS_VARIANTS_JUDGMENT_CODE,
            "orchestrator instructions carry edited heartbeat (v1) event rules outside a \
             `<!-- shelbi:heartbeat -->` block, so an orchestrator on the awareness system (v2) \
             would still read them (arm a Monitor, self-drain, sweep on heartbeats) and race \
             the event delivery",
            "Wrap each heartbeat-only passage (the event-feed and Monitor paragraphs, bootstrap \
             steps 2-3, `## Polling-only event drain`, the `heartbeat` reaction rule, the Zen \
             heartbeat re-injection) in `<!-- shelbi:heartbeat -->` / `<!-- /shelbi:heartbeat -->` \
             lines, preserving your edits, and follow each with a `<!-- shelbi:awareness -->` \
             block that teaches the v2 equivalent. Mirror the shipped default template.",
            locate_line_containing(text, rule),
        ));
    }
}

/// Code for an orchestrator copy that teaches `shelbi job` but not `shelbi job
/// log`.
pub(crate) const ORCH_JOB_LOG_CODE: &str = "ORCH_JOB_LOG_MISSING";

/// Flag orchestrator instructions that teach `shelbi job run` but predate
/// `shelbi job log` and `shelbi job list --all`, so the orchestrator would
/// keep opening a failed job's `output.log` by path and never look at the job
/// history.
///
/// The fix is a few sentences in user-forkable prose (the `job` event rule,
/// the run-long-commands guidance, the command reference), so it routes to
/// [`Classification::NeedsJudgment`]. A copy that mentions `shelbi job log`
/// anywhere never fires, so the sniff is idempotent; one with no `shelbi job
/// run` (awareness never adopted) is left to the awareness sniffers.
fn sniff_orchestrator_job_log(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("shelbi job run") || text.contains("shelbi job log") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_JOB_LOG_CODE,
        "orchestrator instructions teach `shelbi job` but not `shelbi job log` or `shelbi job \
         list --all`, so a failed job's output is read by opening its log path and finished \
         jobs are never looked up",
        "Where the `job` event rule describes a failed command, add: read its output with \
         `shelbi job log <id> -n 20` rather than opening the log by path. In the guidance on \
         running long commands as jobs, say `shelbi job log <id> -n 20` reads the output (the \
         whole log without `-n`, `-f` follows a running job). Note that `shelbi job list --all` \
         adds finished jobs, and list `shelbi job log <id> [-n <N>] [-f]` in the command \
         reference. Mirror the shipped default template.",
        locate_line_containing(text, "shelbi job run"),
    ));
}

/// Code for an orchestrator copy that sets up review workspaces but never
/// offers to serve the project's website on them.
pub(crate) const ORCH_REVIEW_SERVE_SETUP_CODE: &str = "ORCH_REVIEW_SERVE_SETUP_MISSING";

/// The command the shipped `## Serving the website on review workspaces`
/// section runs. A copy that names it already has the step.
const ORCH_REVIEW_SERVE_SETUP_MARKER: &str = "shelbi workflow serve detect";

/// Flag orchestrator instructions that set up review workspaces (they create
/// one with `--tag review`) but predate the step that detects how a web
/// project serves its site and offers, with the user's confirmation, to save
/// it as the workflow's review server. Without it a web project's review
/// workspaces only show the diff until someone writes the `review:` block by
/// hand.
///
/// The step is a new section of user-forkable prose plus a pointer from the
/// first-boot interview, so it routes to [`Classification::NeedsJudgment`]. A
/// copy that names `shelbi workflow serve detect` never fires (idempotent);
/// one that never adds a review workspace has nowhere for the step to go.
fn sniff_orchestrator_review_serve_setup(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("--tag review") || text.contains(ORCH_REVIEW_SERVE_SETUP_MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_REVIEW_SERVE_SETUP_CODE,
        "orchestrator instructions set up review workspaces but never offer to serve a web \
         project's site on them, so its reviews only show the diff until a `review:` block is \
         written by hand",
        "Add the shipped `## Serving the website on review workspaces` section after `## \
         First-boot workspace provisioning`, and point the end of the first-boot interview at it: \
         once review workspaces exist, run `shelbi workflow serve detect`; with no website keep \
         the normal review setup; otherwise ask (serving recommended) with the proposed setup \
         shown, ask for any `missing` detail first, keep a workflow's own review server unless \
         the user agrees to `--replace`, and save the confirmed one with `shelbi workflow serve \
         set`. Mirror the shipped default template.",
        locate_line_containing(text, "--tag review"),
    ));
}

/// Code for an orchestrator copy that still says a Codex `[SHELBI_EVENT_BATCH]`
/// names a command to run.
pub(crate) const ORCH_CODEX_BATCH_DRAIN_CODE: &str = "ORCH_CODEX_BATCH_NAMES_DRAIN";

/// The pre-fix wording, whitespace-normalized: the Codex batch "names the one
/// command to run for it" (`shelbi orchestrator events drain`).
const ORCH_CODEX_BATCH_DRAIN_PHRASE: &str = "`[SHELBI_EVENT_BATCH]` that names the one command";

/// Flag orchestrator instructions that still tell a Codex orchestrator its
/// `[SHELBI_EVENT_BATCH]` names a command to run. Shelbi's bridge now records
/// each batch as delivered once the turn carrying it completes, and the batch
/// no longer names `shelbi orchestrator events drain`; the old line contradicts
/// the "never drain on your own initiative" rule beside it, which is what made
/// Codex's approval reviewer refuse the drain and wedge the queue.
///
/// The fix is one sentence of user-forkable prose in the awareness block, so
/// it routes to [`Classification::NeedsJudgment`]. The phrase is matched with
/// whitespace collapsed, since a reflowed copy breaks it across lines; a copy
/// without it never fires, so the sniff is idempotent.
fn sniff_orchestrator_codex_batch_ack(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !flat.contains(ORCH_CODEX_BATCH_DRAIN_PHRASE) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_CODEX_BATCH_DRAIN_CODE,
        "orchestrator instructions say a Codex `[SHELBI_EVENT_BATCH]` names a command to run, \
         but Shelbi now records each batch as delivered itself and the batch names none",
        "In the awareness block, replace \"a `[SHELBI_EVENT_BATCH]` that names the one command \
         to run for it\" with \"a `[SHELBI_EVENT_BATCH]` that Shelbi has already recorded as \
         delivered: react through your rules, with no command to run for it\". Keep the rule \
         that you never run `shelbi orchestrator events next`, `drain` or `ack` on your own \
         initiative. Mirror the shipped default template.",
        locate_line_containing(text, "[SHELBI_EVENT_BATCH]"),
    ));
}

/// Code for an orchestrator copy that teaches `shelbi job` but not job
/// estimates (`--estimate`, `shelbi job estimate`, the job `overdue` line).
pub(crate) const ORCH_JOB_ESTIMATE_CODE: &str = "ORCH_JOB_ESTIMATE_MISSING";

/// Flag orchestrator instructions that teach `shelbi job run` but predate job
/// estimates, so the orchestrator never passes `--estimate` (a hung job looks
/// like a slow one until its own timeout) and has no rule for the job
/// `overdue` line when one arrives.
///
/// The fix touches user-forkable prose (the waiting-on-things guidance, the
/// event list, a new reaction rule, the command reference), so it routes to
/// [`Classification::NeedsJudgment`]. A copy that mentions `shelbi job
/// estimate` anywhere never fires, so the sniff is idempotent; one with no
/// `shelbi job run` (awareness never adopted) is left to the awareness
/// sniffers.
fn sniff_orchestrator_job_estimate(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("shelbi job run") || text.contains("shelbi job estimate") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_JOB_ESTIMATE_CODE,
        "orchestrator instructions teach `shelbi job` but not job estimates, so jobs start \
         without `--estimate` (a hung job looks like a slow one until its own timeout) and the \
         job `overdue` line has no reaction rule",
        "In the waiting-on-things guidance, pass `--estimate <duration>` on every `shelbi job \
         run` and `shelbi job watch`, and say `shelbi job estimate <id> <duration>` revises a \
         running job's (the total from start). Add the `project=<name> job id=<j> overdue \
         estimate=<d> elapsed=<d> label=\"<label>\"` line to the event list (it repeats every \
         half the estimate, at least every 10 minutes, until the job finishes) and `job_overdue` \
         to the event kinds. Add a reaction rule for it: read `shelbi job log <id> -n 20`; revise \
         the estimate if the job is progressing, cancel it with `shelbi job cancel <id>` or tell \
         the user if it is stuck. List `--estimate` and `shelbi job estimate` in the command \
         reference. Mirror the shipped default template.",
        locate_line_containing(text, "shelbi job run"),
    ));
}

/// The stable code for "the orchestrator instructions predate worker jobs
/// reporting to their worker".
pub(crate) const ORCH_WORKER_JOBS_CODE: &str = "ORCH_WORKER_JOBS_MISSING";

/// Flag orchestrator instructions that teach `shelbi job run` but not that a
/// job a worker started reports to that worker, so the orchestrator waits on
/// (or cancels) a job in `shelbi job list` whose `job` line will never come to
/// it. Prose the project may have forked, so
/// [`Classification::NeedsJudgment`]. A copy that says jobs report to the
/// worker, or names the `by <workspace>` marker, never fires.
fn sniff_orchestrator_worker_jobs(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let lower = text.to_ascii_lowercase();
    if !text.contains("shelbi job run")
        || lower.contains("report to that worker")
        || text.contains("by <workspace>")
    {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_WORKER_JOBS_CODE,
        "orchestrator instructions teach `shelbi job` but not that a job a worker started \
         reports to that worker, so the orchestrator may wait on (or cancel) a worker's job \
         whose `job` line never comes to it",
        "After the guidance on watching jobs, add that jobs a worker started report to that \
         worker: `shelbi job list` marks them `by <workspace>`, their result and overdue alerts \
         go to the worker's session as a prompt, and their `job` line reaches the orchestrator \
         only when that session has ended or moved on to another issue. Mirror the shipped \
         default template.",
        locate_line_containing(text, "shelbi job run"),
    ));
}

/// The stable code for "the orchestrator instructions take every launch for a new
/// conversation".
pub(crate) const ORCH_RESTARTS_CODE: &str = "ORCH_SAME_CONVERSATION_RESTART_MISSING";

/// What the shipped instructions said about the handoff while every launch was a
/// new conversation and put it in the system prompt.
const ORCH_HANDOFF_IN_SYSTEM_PROMPT: &[&str] = &[
    "reads it into its system prompt",
    "at the end of your system prompt with handoff content",
    "handoff normally reaches you at the end of your system prompt",
];

/// Flag orchestrator instructions that say the handoff is in the system prompt,
/// as the shipped ones did before a Claude orchestrator came back in its own
/// conversation. It now gets the handoff in its first message, and has to redo
/// the first-reply steps in a conversation where they were already done.
///
/// Prose the project may have forked, so [`Classification::NeedsJudgment`]. A
/// copy that mentions Shelbi restarting it never fires.
fn sniff_orchestrator_restarts(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // The phrases wrap differently from copy to copy.
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.contains("restarted you") || !ORCH_HANDOFF_IN_SYSTEM_PROMPT.iter().any(|p| flat.contains(p)) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_RESTARTS_CODE,
        "orchestrator instructions take every launch for a new conversation with the handoff in the \
         system prompt, but after a crash, a quit, a reboot or a `shelbi reload` a Claude \
         orchestrator comes back in the same conversation and gets the handoff in its first message",
        "In `## Bootstrap on session start`, say the steps are for the first reply of the session and \
         again whenever Shelbi says it restarted you, since background commands and Monitors are gone \
         and the board has moved on. In `## Handoff`, say Shelbi hands the file over as a \
         `<system-reminder>` block in the first message or at the end of the instructions, that the \
         next instance is often the same conversation but the handoff should still be written for \
         someone who has seen none of it, and that the acknowledgement is for a new conversation. \
         Mirror the shipped default template.",
        locate_line_containing(text, "handoff"),
    ));
}

/// The stable code for "the orchestrator instructions predate closing a dialog
/// with `shelbi session key`".
pub(crate) const ORCH_DIALOG_KEYS_CODE: &str = "ORCH_DIALOG_KEYS_MISSING";

/// Flag orchestrator instructions that have no rule for a worker blocked on a
/// dialog (`reason=dialog:<kind>`) that names `shelbi session key`, so a worker
/// stopped on a one-time Claude Code notice (`dialog:notice`) waits for the
/// user to attach and press Esc, though the orchestrator could.
///
/// The fix adds a reaction rule and command-reference lines to prose a project
/// may have forked, so [`Classification::NeedsJudgment`]. Only a copy with a
/// `## Reaction rules` section is a candidate; one that names `shelbi session
/// key` anywhere never fires, so the sniff is idempotent.
fn sniff_orchestrator_dialog_keys(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains(REACTION_RULES_SECTION_HEADING) || text.contains("shelbi session key") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_DIALOG_KEYS_CODE,
        "orchestrator instructions have no rule for a worker blocked on a dialog \
         (`reason=dialog:<kind>`), so a worker stopped on a one-time Claude Code notice waits \
         for the user to attach and press Esc",
        "In `## Reaction rules`, before the pane-death rule, add one for `project=<you> \
         workspace=<name> working -> blocked reason=dialog:<kind>`: read the dialog with \
         `shelbi session snapshot <name>`; `dialog:notice` is a one-time Claude Code notice or \
         settings choice, not a permission prompt, so close it with `shelbi session key <name> \
         Escape`; any other kind (`permission`, `reads-outside`, `question`, `trust`, \
         `unknown`) is a decision to tell the user about. Both commands reach a workspace on a \
         remote machine. In the command reference, after `shelbi workspace stop`, list \
         `shelbi session snapshot <workspace>` and `shelbi session key <workspace> <key>...`. \
         Mirror the shipped default template.",
        locate_line_containing(text, "reason=dialog"),
    ));
}

/// The stable code for "the orchestrator instructions predate Shelbi closing
/// Claude Code's auto-mode setup prompt itself".
pub(crate) const ORCH_AUTO_MODE_SETUP_CODE: &str = "ORCH_AUTO_MODE_SETUP_MISSING";

/// Flag orchestrator instructions whose dialog rule doesn't know
/// `dialog:auto-mode-setup`. The rule's "any other kind is a decision, so tell
/// the user" then sends the user to a prompt Shelbi has already declined.
///
/// The rule is prose a project may have forked, so
/// [`Classification::NeedsJudgment`]. Only a copy that has the dialog rule (it
/// names `dialog:notice`) is a candidate: one without it gets
/// [`ORCH_DIALOG_KEYS_CODE`], whose fix mirrors the shipped rule, this kind
/// included. A copy naming the kind never fires.
fn sniff_orchestrator_auto_mode_setup(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("dialog:notice") || text.contains("auto-mode-setup") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_AUTO_MODE_SETUP_CODE,
        "the orchestrator's dialog rule doesn't know `dialog:auto-mode-setup`, which Shelbi \
         closes itself, so the orchestrator sends the user to a prompt that is already gone",
        "In the `## Reaction rules` rule for `reason=dialog:<kind>`, after `dialog:notice`, add: \
         `dialog:auto-mode-setup` is Claude Code's offer to set up auto mode; Shelbi declines it \
         itself within a poll and sends on anything that was waiting, so do nothing. Only if no \
         `:cleared` line follows after a minute, tell the user. Never press Enter or Space on it: \
         accepting can scan the user's shell history. In the rule for `send ... status=<status>`, \
         add that `queued` with `detail=dialog_open_<kind>` means the worker is stopped on a \
         dialog and gets the text once it closes, so it isn't sent again. Mirror the shipped \
         default template.",
        locate_line_containing(text, "dialog:notice"),
    ));
}

/// Heading of the first-boot step that offers to set up `AGENTS.md` /
/// `CLAUDE.md`. The sniffer keys on it and the healer inserts the shipped
/// section under it, so the two can never disagree.
pub(crate) const ORCH_FIRST_BOOT_AGENT_FILES_HEADING: &str = "## First-boot agent instruction files";

/// Heading of the first-boot workspace interview. The agent-files step goes
/// right before it, so it runs before any workspace is created.
const ORCH_FIRST_BOOT_WORKSPACES_HEADING: &str = "## First-boot workspace provisioning";

/// A command the agent-files step necessarily names. A copy that has it
/// anywhere already carries the step in some form, so it's left alone even
/// without the heading.
const ORCH_FIRST_BOOT_AGENT_FILES_MARKER: &str = "ln -s AGENTS.md CLAUDE.md";

/// The stable code for "the orchestrator's first boot predates the agent
/// instruction files step". An auto-heal: the shipped section is inserted
/// before the workspace interview, and nothing the user wrote is rewritten.
pub(crate) const ORCH_FIRST_BOOT_AGENT_FILES_CODE: &str = "ORCH_FIRST_BOOT_AGENT_FILES_MISSING";

/// The same for a copy whose first-boot section was renamed or rewritten, so
/// there is no heading to insert before: needs judgment.
pub(crate) const ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE: &str = "ORCH_FIRST_BOOT_AGENT_FILES_EDITED";

/// The bootstrap pointer to first boot as it shipped before the agent-files
/// step, byte for byte. The healer swaps it for the shipped one when present;
/// an edited pointer is left as the user wrote it (the inserted section says
/// on its own that it runs before the workspace interview).
pub(crate) const LEGACY_FIRST_BOOT_POINTER: &str = "\
If the Workspaces snapshot shows the pool is **empty**, run the first-boot
workspace-provisioning interview below before you start dispatching — a project
with no workspaces can't do any work.
";

/// The bootstrap pointer as it shipped with the agent-files step and before the
/// project icon one, byte for byte. Swapped as [`LEGACY_FIRST_BOOT_POINTER`] is.
pub(crate) const LEGACY_FIRST_BOOT_POINTER_NO_ICON: &str = "\
If the Workspaces snapshot shows the pool is **empty**, this is first boot: run
the first-boot agent instruction files step and then the workspace-provisioning
interview below, in that order, before you start dispatching — a project with no
workspaces can't do any work.
";

/// The shipped first-boot section for agent instruction files (heading and
/// body), read out of the default orchestrator template so the inserted copy is
/// always the current shipped wording.
pub(crate) fn shipped_first_boot_agent_files_section() -> String {
    let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
    let body = markdown_section(template, ORCH_FIRST_BOOT_AGENT_FILES_HEADING)
        .expect("the shipped orchestrator template carries the first-boot agent files section");
    format!("{ORCH_FIRST_BOOT_AGENT_FILES_HEADING}\n{}", body.trim_end())
}

/// The shipped bootstrap pointer to first boot: the template's paragraph that
/// starts like [`LEGACY_FIRST_BOOT_POINTER`], through its last line.
pub(crate) fn shipped_first_boot_pointer() -> &'static str {
    let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
    let start = template
        .find("If the Workspaces snapshot shows the pool is **empty**")
        .expect("the shipped orchestrator template points at first boot");
    let len = template[start..]
        .find("\n\n")
        .expect("the first-boot pointer is a paragraph");
    &template[start..start + len + 1]
}

/// Byte offset of the first line equal (trailing whitespace aside) to
/// `heading`.
fn heading_offset(text: &str, heading: &str) -> Option<usize> {
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == heading {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

/// Whether an orchestrator `instructions.md` already carries the agent-files
/// step: its heading, or the symlink command anywhere in the file.
fn has_first_boot_agent_files(text: &str) -> bool {
    heading_offset(text, ORCH_FIRST_BOOT_AGENT_FILES_HEADING).is_some()
        || text.contains(ORCH_FIRST_BOOT_AGENT_FILES_MARKER)
}

/// Insert the shipped agent-files section right before the first-boot
/// workspace interview of an orchestrator `instructions.md` that lacks it, and
/// refresh the shipped bootstrap pointer to name both steps. Returns the text
/// unchanged when the step is already there, or there is no workspace-interview
/// heading to insert before. Shares [`has_first_boot_agent_files`] with the
/// sniffer so the two can never diverge.
pub(crate) fn insert_first_boot_agent_files_section(text: &str) -> String {
    if text.trim().is_empty() || has_first_boot_agent_files(text) {
        return text.to_string();
    }
    let Some(at) = heading_offset(text, ORCH_FIRST_BOOT_WORKSPACES_HEADING) else {
        return text.to_string();
    };
    let section = shipped_first_boot_agent_files_section();
    let out = format!("{}{section}\n\n{}", &text[..at], &text[at..]);
    out.replacen(LEGACY_FIRST_BOOT_POINTER, shipped_first_boot_pointer(), 1)
}

/// Sniff an orchestrator `instructions.md` whose first boot predates the step
/// that checks the project folder for `AGENTS.md` / `CLAUDE.md` and offers to
/// set them up (a symlink to the one that exists, or an interview that writes
/// `AGENTS.md` when neither does).
///
/// A copy with the `## First-boot workspace provisioning` heading gets the
/// shipped section inserted before it ([`Classification::AutoHeal`]): a
/// self-contained section added in place, rewriting nothing the user wrote but
/// the shipped bootstrap pointer, when it is still verbatim. A copy that talks
/// about first boot without that heading (renamed or rewritten) needs
/// judgment. A copy with no first boot at all predates workspace provisioning
/// at first boot, and the step only belongs beside it, so it never fires; nor
/// does one that has the heading or the symlink command, so the sniff is
/// idempotent.
fn sniff_orchestrator_first_boot_agent_files(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.trim().is_empty() || has_first_boot_agent_files(text) {
        return;
    }
    if heading_offset(text, ORCH_FIRST_BOOT_WORKSPACES_HEADING).is_some() {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            ORCH_FIRST_BOOT_AGENT_FILES_CODE,
            "orchestrator first boot never checks the project folder for `AGENTS.md` or \
             `CLAUDE.md`, so a new project's workers can start with no project context",
            "Insert the shipped `## First-boot agent instruction files` section before `## \
             First-boot workspace provisioning`: in an interactive session, offer a relative \
             symlink to whichever of the two exists, or interview the user and write `AGENTS.md` \
             (then `CLAUDE.md -> AGENTS.md`) when neither does, never overwriting either.",
            locate_line(text, ORCH_FIRST_BOOT_WORKSPACES_HEADING),
        ));
        return;
    }
    let names_first_boot = |l: &str| {
        let l = l.to_ascii_lowercase();
        l.contains("first-boot") || l.contains("first boot")
    };
    let Some(line) = text.lines().position(names_first_boot) else {
        return;
    };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE,
        "orchestrator first boot never checks the project folder for `AGENTS.md` or \
         `CLAUDE.md`, so a new project's workers can start with no project context",
        "Before the first-boot workspace interview, add the shipped `## First-boot agent \
         instruction files` step: interactive sessions only; in the hub machine's `work_dir`, \
         with only `CLAUDE.md` offer `ln -s CLAUDE.md AGENTS.md`, with only `AGENTS.md` offer \
         `ln -s AGENTS.md CLAUDE.md`, with neither interview the user (what the project is, its \
         languages and frameworks, how to build, test and run it, its conventions; each \
         skippable) then write `AGENTS.md` and `ln -s AGENTS.md CLAUDE.md`, with both do \
         nothing. Never overwrite a file, symlink or broken symlink; declining moves on to \
         workspace provisioning; don't commit the new files. Mirror the shipped default \
         template.",
        Location { line: line + 1, column: 1 },
    ));
}

/// Heading of the first-boot step that looks for the project's icon.
pub(crate) const ORCH_FIRST_BOOT_ICON_HEADING: &str = "## First-boot project icon";

/// The command that step necessarily names. A copy that has it anywhere
/// already knows about icons, in some form, so it's left alone.
const ORCH_FIRST_BOOT_ICON_MARKER: &str = "shelbi project icon";

/// The stable code for "the orchestrator's first boot predates the project
/// icon step". An auto-heal, as [`ORCH_FIRST_BOOT_AGENT_FILES_CODE`] is.
pub(crate) const ORCH_FIRST_BOOT_ICON_CODE: &str = "ORCH_FIRST_BOOT_ICON_MISSING";

/// The same for a copy with no first-boot heading to insert before: needs
/// judgment.
pub(crate) const ORCH_FIRST_BOOT_ICON_EDITED_CODE: &str = "ORCH_FIRST_BOOT_ICON_EDITED";

/// The shipped first-boot section for the project's icon (heading and body),
/// read out of the default orchestrator template.
pub(crate) fn shipped_first_boot_icon_section() -> String {
    let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
    let body = markdown_section(template, ORCH_FIRST_BOOT_ICON_HEADING)
        .expect("the shipped orchestrator template carries the first-boot icon section");
    format!("{ORCH_FIRST_BOOT_ICON_HEADING}\n{}", body.trim_end())
}

/// The heading the icon step goes right before: the agent-files step's, or the
/// workspace interview's in a copy without that one.
fn first_boot_icon_anchor(text: &str) -> Option<&'static str> {
    [ORCH_FIRST_BOOT_AGENT_FILES_HEADING, ORCH_FIRST_BOOT_WORKSPACES_HEADING]
        .into_iter()
        .find(|heading| heading_offset(text, heading).is_some())
}

/// Insert the shipped icon section before the other first-boot steps of an
/// orchestrator `instructions.md` that lacks it, and refresh a bootstrap
/// pointer that is still as shipped. Returns the text unchanged when the step
/// is already there, or there is no heading to insert before.
pub(crate) fn insert_first_boot_icon_section(text: &str) -> String {
    if text.trim().is_empty() || text.contains(ORCH_FIRST_BOOT_ICON_MARKER) {
        return text.to_string();
    }
    let Some(at) = first_boot_icon_anchor(text).and_then(|heading| heading_offset(text, heading)) else {
        return text.to_string();
    };
    let section = shipped_first_boot_icon_section();
    let out = format!("{}{section}\n\n{}", &text[..at], &text[at..]);
    out.replacen(LEGACY_FIRST_BOOT_POINTER_NO_ICON, shipped_first_boot_pointer(), 1)
}

/// Sniff an orchestrator `instructions.md` whose first boot predates the step
/// that looks for the project's icon and sets it. Classified as
/// [`sniff_orchestrator_first_boot_agent_files`] is: inserted before a shipped
/// first-boot heading, handed over when first boot was rewritten, and nothing
/// for a copy with no first boot at all or one that names the command.
fn sniff_orchestrator_first_boot_icon(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    const SUMMARY: &str = "orchestrator first boot never looks for the project's icon, so its tab in the desktop \
                           app shows a dot and a request for an icon has no steps to follow";
    if text.trim().is_empty() || text.contains(ORCH_FIRST_BOOT_ICON_MARKER) {
        return;
    }
    if let Some(anchor) = first_boot_icon_anchor(text) {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            ORCH_FIRST_BOOT_ICON_CODE,
            SUMMARY,
            "Insert the shipped `## First-boot project icon` section before the other first-boot steps: look for a \
             favicon, an app icon or a logo in the project folder, look at it, set it with `shelbi project icon \
             set` and tell the user in one line. Never when one is set or was removed.",
            locate_line(text, anchor),
        ));
        return;
    }
    let names_first_boot = |l: &str| {
        let l = l.to_ascii_lowercase();
        l.contains("first-boot") || l.contains("first boot")
    };
    let Some(line) = text.lines().position(names_first_boot) else {
        return;
    };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_FIRST_BOOT_ICON_EDITED_CODE,
        SUMMARY,
        "Before the other first-boot steps, add the shipped `## First-boot project icon` step: run `shelbi project \
         icon` and stop if an icon is set or was removed; look for one in the hub machine's `work_dir`, best first (an \
         SVG favicon; what a web manifest or an HTML icon link names; `favicon.*`, `icon.*`, `app-icon.*`, \
         `apple-touch-icon.*`, `logo.*` in the usual folders; an `AppIcon.appiconset` or an `icons/` folder), \
         skipping dependencies, build output, what Git ignores and wide wordmarks; take a light and dark pair when \
         the names say so; look at the file, set it with `shelbi project icon set <path> [--dark <path>]`, and tell \
         the user in one line. No question; when nothing fits, say nothing. Mirror the shipped default template.",
        Location { line: line + 1, column: 1 },
    ));
}

/// Detect the pre-rename `shelbi task <verb>` board command in an agent's prose
/// (orchestrator `instructions.md` or `zenmode.md`). The board command was
/// renamed `shelbi task` -> `shelbi issue` (design D5); `shelbi task` still works
/// as a deprecated alias, so a forked copy on the old wording is not *broken* —
/// but it emits a deprecation notice on every invocation and reads inconsistently
/// with the shipped defaults.
///
/// The correct fix is a prose refresh a user may have forked and customized, and
/// a blind find-replace would wrongly rewrite the still-valid `tasks/` on-disk
/// path, the `task=` event-log field, and the `task`/`subtask` workflow names —
/// so it routes to [`Classification::NeedsJudgment`] for the orchestrator to
/// repair its own copy rather than silently clobbering local edits.
fn sniff_deprecated_task_command(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // The marker: an invocation of the renamed board command. Present in the
    // pre-rename shipped orchestrator + zenmode defaults; absent from the new
    // ones (which say `shelbi issue`). `tasks/`, `task=`, and `task.yaml` never
    // match because none is preceded by `shelbi ` + the bare word `task`.
    const MARKER: &str = "shelbi task ";
    if !text.contains(MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "INSTRUCTIONS_TASK_COMMAND_RENAMED",
        "agent prose still calls the board command `shelbi task <verb>`, which was renamed to \
         `shelbi issue <verb>` (the `task` alias still works but is deprecated and warns)",
        "Rename `shelbi task <verb>` -> `shelbi issue <verb>` throughout (add, list, move, show, \
         depends, assign, unassign, start, resume, prio, edit, rm). Leave unchanged: the on-disk \
         `~/.shelbi/projects/<p>/tasks/` path, the `task=<id>` event-log field, and the `task` / \
         `subtask` workflow names — those are not the renamed command.",
        locate_line_containing(text, MARKER),
    ));
}

/// Flag a `zenmode.md` whose PR-flow finalize step drives `shelbi zen pr-create`
/// but never passes `--match-published-head-commit`.
///
/// When a task branch has fallen behind `main` by the time its Zen probe runs (a
/// sibling PR merged after the handoff push), the probe rebases the branch onto
/// the moved base and reports the rebased head, but the remote task tip still
/// points at the pre-rebase commit. Without the published-head pin, `pr-create`
/// cannot match that remote tip against the probe's provenance: it records the
/// pre-rebase tip as `(none)` and refuses to push, dead-ending the flow with a
/// re-probe suggestion that does not help. The shipped default `zenmode.md`
/// gained the `--match-published-head-commit <published_head_sha>` guidance, but
/// a project that forked its copy before that never received it — its
/// orchestrator faithfully omits the flag and hits the dead-end.
///
/// The fix is a prose refresh a user may have forked and customized, so it routes
/// to [`Classification::NeedsJudgment`] for the orchestrator to repair its own
/// copy rather than mechanically rewriting free-form instructions.
fn sniff_zen_pr_create_published_head(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    // Only copies that actually drive the pr-create finalize step are in scope.
    // A copy already carrying the published-head guidance is current and must
    // not re-surface (idempotent), matching the shipped default.
    if !text.contains("zen pr-create") || text.contains("match-published-head-commit") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING",
        "the `zen pr-create` finalize step never passes `--match-published-head-commit`, so a \
         task branch that fell behind `main` before its probe (a sibling PR merged after handoff) \
         dead-ends the PR flow — the probe rebases and reports the rebased head, but pr-create \
         records the pre-rebase remote tip as `(none)` and refuses to push",
        "In the `pr-create` finalize step, also pass `--match-published-head-commit \
         <published_head_sha>` from the probe report. When the probe rebased the branch onto a \
         moved base, `head_sha` is a local-only commit while `published_head_sha` is the \
         pre-rebase tip the remote branch still points at; that flag lets pr-create replace the \
         tip it reviewed instead of refusing it as a concurrent update. Mirror the shipped \
         default `zenmode.md`.",
        locate_line_containing(text, "zen pr-create"),
    ));
}

/// Flag a `zenmode.md` whose merge-conditions flow drives `shelbi zen pr-create`
/// but never says what to do when the project isn't on GitHub.
///
/// A project whose repository has no remote, or a remote that isn't GitHub,
/// merges with plain git: `zen pr-create` and `ci-watch` refuse there, and the
/// probe report says so with `on_github: false`. The shipped default gained a
/// paragraph telling the orchestrator to skip the PR and CI steps and move a
/// passing issue straight to done; a copy forked before that would have the
/// orchestrator run `pr-create`, hit the refusal, and leave the issue in
/// handoff for good. The repair is a prose edit to a file users customize, so
/// it is [`Classification::NeedsJudgment`].
fn sniff_zen_local_project(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("zen pr-create") || text.contains("on_github") {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ZEN_LOCAL_PROJECT_STEPS_MISSING",
        "the merge-conditions flow always runs `zen pr-create` and `zen ci-watch`, but a project \
         that isn't on GitHub (no remote, or a remote elsewhere) has no PR or CI: both commands \
         refuse there, so a passing issue would sit in handoff",
        "After the review step (5), add the shipped default's paragraph: when the probe report's \
         `on_github` is `false`, skip the `pr-create` and `ci-watch` steps and finalize by moving \
         the issue to `done` with `--reason \"orchestrator:zen-merge\"` (the `review -> done` \
         transition merges with git, locally), and add the Changelog entry without `--pr`. Mirror \
         the shipped default `zenmode.md`.",
        locate_line_containing(text, "zen pr-create"),
    ));
}

/// Code for a `zenmode.md` without the path for issues that hand off a result.
pub(crate) const ZEN_RESULT_ISSUES_CODE: &str = "ZEN_RESULT_ISSUES_MISSING";

/// What the shipped result path carries; a copy containing it has the path.
pub(crate) const ZEN_RESULT_ISSUES_MARKER: &str = "kind: result";

/// Flag a `zenmode.md` whose merge-conditions flow has no path for an issue
/// that hands off a result (`produces: result`).
///
/// Such an issue has no branch to probe, build or merge: `shelbi zen probe`
/// reports `kind: result` for it, with `zen_may_accept`. A copy forked before
/// that leaves the orchestrator to improvise, and nothing in it says Zen never
/// accepts a `failed` or `partial` result, or a move across an edge that runs
/// commands (a deploy) unless the workflow's `zen:` block says `accept_run:
/// true`. The repair is a prose edit to a file users customize, so it is
/// [`Classification::NeedsJudgment`]. Only copies that run `zen probe` are in
/// scope; a copy with the marker never fires.
fn sniff_zen_result_issues(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains("zen probe") || text.contains(ZEN_RESULT_ISSUES_MARKER) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ZEN_RESULT_ISSUES_CODE,
        "the merge-conditions flow has no path for an issue that hands off a result \
         (`produces: result`): there is no branch to probe or merge, and nothing says Zen \
         never accepts a `failed` or `partial` result, or a move across an edge with `run:` \
         commands (a deploy) the workflow didn't allow",
        "Before `## Merge conditions`, add the shipped default's `## Issues that hand off a \
         result` section: run `shelbi zen probe`, which reports `kind: result`; if its \
         `zen_may_accept` is `false`, leave the issue for the user and emit \
         `reason=zen:result-held` with the `refusal.code`; accept only research and planning \
         results; read the result in full (`shelbi issue result <task-id>`) and check it \
         against the issue's acceptance criteria, sending it back with \
         `reason=zen:review-reject` if it falls short; otherwise accept with `shelbi issue \
         move <task-id> --to <accept_to> --reason \"orchestrator:zen-accept-result\"`. Under \
         `## Customization`, add the `Results` bullet (accepting across a `run:` edge also needs `accept_run: true` in \
         the workflow's `zen:` block). Mirror the shipped default `zenmode.md`.",
        locate_line_containing(text, "zen probe"),
    ));
}

/// Detect an agent prose copy (orchestrator `instructions.md` or `zenmode.md`)
/// that emits the Zen auto-merge reason in a pre-canonical format the activity
/// feed can't render as a merge.
///
/// The canonical reason is `orchestrator:zen-merge pr=<n>`: it survives the
/// space->underscore folding `append_task_event` applies (`pr=<n>` is a kv token
/// the feed reads back out of the normalized form), so the feed renders the
/// merge badge and the PR number. The pre-canonical copies never do:
/// * the old `zenmode.md` emitted `orchestrator:zen-merge ci-green(<pr-number>)`
///   — normalized to `orchestrator:zen-merge_ci-green(<n>)`, whose head never
///   equals the parser's key, so it fell through to a generic row; and
/// * the old orchestrator `instructions.md` emitted a bare
///   `orchestrator:zen-merge` with no PR identifier at all.
///
/// A default change (one canonical reason format shared by the emitter, the
/// parser, and the docs) only reaches NEW projects via the shipped templates;
/// existing projects carry forked copies, so this sniffer hands the orchestrator
/// a boot finding to refresh them (per the AGENTS.md "Changing shipped defaults"
/// guardrail).
///
/// The fix is a prose refresh a user may have forked and customized, so it
/// routes to [`Classification::NeedsJudgment`] for the orchestrator to repair
/// its own copy rather than a mechanical rewrite clobbering local edits.
fn sniff_zen_merge_reason_format(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // Only copies that actually emit the zen-merge reason are in scope. A copy
    // already carrying the canonical `pr=` token is current and must not
    // re-surface (idempotent), matching the shipped defaults.
    const MARKER: &str = "orchestrator:zen-merge";
    const CANONICAL: &str = "orchestrator:zen-merge pr=";
    if !text.contains(MARKER) || text.contains(CANONICAL) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ZEN_MERGE_REASON_FORMAT_STALE",
        "the Zen auto-merge reason isn't the canonical `orchestrator:zen-merge pr=<n>` form, so \
         the activity feed can't render it as a merge — the pre-canonical `ci-green(<n>)` and \
         bare `orchestrator:zen-merge` variants normalize to a head the feed's parser doesn't \
         recognize, dropping the row to a generic move with no merge badge",
        "Emit the merge reason as `--reason \"orchestrator:zen-merge pr=<pr-number>\"` on one \
         line, using the `pr=<n>` kv token exactly (the event log folds spaces into underscores \
         and the feed reads `pr=` back out of that normalized form). Mirror the shipped default \
         `zenmode.md` / orchestrator `instructions.md`.",
        locate_line_containing(text, MARKER),
    ));
}

/// Distinct phrases the external-tracker Zen assignee-scope guidance introduces:
/// the mechanical `zen scan` now excludes any issue not assigned to the
/// authenticated user on a remote tracker (and fails closed if that login can't
/// be resolved). A zenmode / orchestrator copy that describes the `zen scan` but
/// carries none of these markers predates the change, so its orchestrator doesn't
/// know the scan already filters by ownership — it may second-guess an empty scan
/// on a github board, or try to promote an outside contributor's issue. Kept in
/// sync with the shipped defaults by the drift guard in this module's tests.
const ZEN_ASSIGNEE_SCOPE_MARKERS: &[&str] = &["assigned to you", "assigned to the user"];

/// Detect an agent prose copy (orchestrator `instructions.md` or `zenmode.md`)
/// whose `zen scan` description predates the external-tracker assignee-scope
/// guidance.
///
/// A default change (the mechanical scan excludes non-owned issues on a remote
/// tracker) only reaches NEW projects via the shipped templates; existing
/// projects carry forked copies, so this hands the orchestrator a boot finding to
/// refresh them (per the AGENTS.md "Changing shipped defaults" guardrail). The fix
/// is a prose refresh a user may have forked and customized, so it routes to
/// [`Classification::NeedsJudgment`] for the orchestrator to repair its own copy
/// rather than a mechanical rewrite clobbering local edits.
fn sniff_zen_assignee_scope(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // Only copies that actually describe the mechanical scan are in scope. A copy
    // already carrying the assignee-scope wording is current and must not
    // re-surface (idempotent), matching the shipped defaults.
    if !text.contains("zen scan") {
        return;
    }
    if ZEN_ASSIGNEE_SCOPE_MARKERS.iter().any(|m| text.contains(m)) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        "ZEN_ASSIGNEE_SCOPE_MISSING",
        "the Zen scan prose doesn't note that on an external issue tracker the mechanical \
         scan already excludes issues not assigned to the authenticated user — so the \
         orchestrator may second-guess an empty scan on a github board, or try to promote an \
         outside contributor's issue the scan would never surface",
        "Add to the `zen scan` description: on an external tracker (e.g. github) the \
         mechanical scan already excludes any issue not assigned to you (the authenticated \
         account) and fails closed if that login can't be resolved, so trust the list and \
         don't re-check ownership. Mirror the shipped default `zenmode.md` / orchestrator \
         `instructions.md`.",
        locate_line_containing(text, "zen scan"),
    ));
}

/// Location of the first line containing `needle` (substring match), for
/// anchoring a finding to where the deprecated wording first appears. Falls back
/// to `1:1`. Unlike [`locate_line`], which needs a whole-line match.
fn locate_line_containing(text: &str, needle: &str) -> Location {
    for (i, line) in text.lines().enumerate() {
        if let Some(col) = line.find(needle) {
            return Location {
                line: i + 1,
                column: col + 1,
            };
        }
    }
    Location { line: 1, column: 1 }
}

/// The body of the markdown section headed by the full heading line `heading`
/// (e.g. `## Free-workspace selection`): everything from just after that line to
/// just before the next `#`-prefixed header (any level) or end of file. `None`
/// when the heading line isn't present. Used by the absence sniff so it inspects
/// only the target section, not the whole document.
fn markdown_section<'a>(text: &'a str, heading: &str) -> Option<&'a str> {
    // Byte offset just past the heading line (including its newline).
    let mut offset = 0usize;
    let mut body_start = None;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == heading {
            body_start = Some(offset + line.len());
            break;
        }
        offset += line.len();
    }
    let start = body_start?;
    let rest = &text[start..];
    // The section ends at the next markdown header (any `#` level) or EOF.
    let mut rel = 0usize;
    let mut end = rest.len();
    for line in rest.split_inclusive('\n') {
        if line.trim_start().starts_with('#') {
            end = rel;
            break;
        }
        rel += line.len();
    }
    Some(&rest[..end])
}

/// Location of the first line equal (trimmed of trailing whitespace) to
/// `needle`, for anchoring a markdown finding. Falls back to `1:1`. Distinct
/// from [`locate_key`], which anchors a YAML `key:` line.
fn locate_line(text: &str, needle: &str) -> Location {
    for (i, line) in text.lines().enumerate() {
        if line.trim_end() == needle {
            let column = line.len() - line.trim_start().len() + 1;
            return Location {
                line: i + 1,
                column,
            };
        }
    }
    Location { line: 1, column: 1 }
}

// ---------------------------------------------------------------------------
// global config.yaml (UserConfig)

fn sniff_user_config(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return;
    };
    // Legacy keybinding home: `config.yaml::keymap.zen_toggle`. The current
    // home is `keys.yaml::defaults.global.zen_toggle`; the loader already
    // migrates this on start, so surfacing it as an auto-heal is consistent.
    if let Some(keymap) = get(&value, "keymap") {
        if get(keymap, "zen_toggle").is_some() {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                "KEYMAP_ZEN_TOGGLE_LEGACY",
                "`keymap.zen_toggle` in config.yaml is the pre-keys.yaml binding home",
                "Move the binding to `keys.yaml::defaults.global.zen_toggle`.",
                locate_key(text, "zen_toggle"),
            ));
        }
    }
    // The shared top-level `theme:` both clients used before each had its
    // own (`tui:` / `desktop:`). Clients read it until it moves, so the
    // rewrite changes nothing anyone sees
    // (`shelbi_app::theme::resolve::migrate_legacy`). A value that isn't one
    // of the four fails the whole file's load, which the lint reports; the
    // heal can't read it either, so it isn't flagged here.
    if let Some(old) = get(&value, "theme").and_then(Value::as_str) {
        if matches!(old, "auto" | "dark" | "light" | "omarchy") {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                THEME_SHARED_LEGACY,
                &format!("`theme: {old}` in config.yaml is the theme both clients shared before each had its own"),
                "Move it into `tui.appearance` and `desktop.appearance` (the same mode, or omarchy for \
                 `auto` on Omarchy) and remove it.",
                top_level_key(text, "theme"),
            ));
        }
    }
}

/// The deprecation code for the legacy shared `theme:` in `config.yaml`.
pub(crate) const THEME_SHARED_LEGACY: &str = "THEME_SHARED_LEGACY";

/// Where the top-level (unindented) `key:` is, else the top of the file.
fn top_level_key(text: &str, key: &str) -> Location {
    for (i, line) in text.lines().enumerate() {
        if line.strip_prefix(key).is_some_and(|tail| tail.trim_start().starts_with(':')) {
            return Location { line: i + 1, column: 1 };
        }
    }
    Location { line: 1, column: 1 }
}

// ---------------------------------------------------------------------------
// settings JSON (workspace-settings template + per-agent settings.json)

fn sniff_settings_json(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    // A finding here means "the corresponding deploy-time self-heal's
    // idempotent transform is not yet applied" — detection mirrors the heal
    // exactly (see workspace.rs `anchor_shelbi_hook_paths` /
    // `quote_shelbi_hook_commands` and the `{{worker_` template check).
    if text.contains("{{worker_") {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "SETTINGS_LEGACY_WORKER_PLACEHOLDER",
            "settings template uses an unsupported `{{worker_*}}` placeholder",
            "Refresh from the shipped default template.",
            Location { line: 1, column: 1 },
        ));
        // The placeholder makes the remaining (JSON-shaped) checks unreliable.
        return;
    }
    let rendered = text.replace("{{workspace_permissions_mode}}", "default");
    if rendered.contains(".shelbi/hooks/claude.") {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "SETTINGS_STALE_CLAUDE_HOOK",
            "settings reference pre-rename `.shelbi/hooks/claude.*` hook scripts",
            "Point the hooks at the current script names.",
            Location { line: 1, column: 1 },
        ));
    }
    if rendered.contains("\".shelbi/hooks/") {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "SETTINGS_HOOK_PATH_UNANCHORED",
            "a hook command uses a relative `.shelbi/hooks/` path",
            "Anchor it with `$CLAUDE_PROJECT_DIR/` so a spaced worktree path works.",
            Location { line: 1, column: 1 },
        ));
    }
    // An anchored-but-unquoted command reads `"$CLAUDE_PROJECT_DIR/...` in the
    // raw JSON. The *quoted* form is `"\"$CLAUDE_PROJECT_DIR/...` — the same
    // substring but with a backslash before the inner quote — so we only flag
    // occurrences NOT preceded by a backslash, mirroring the quote heal's
    // idempotency skip.
    if contains_unescaped(&rendered, "\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/") {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            "SETTINGS_HOOK_CMD_UNQUOTED",
            "a `$CLAUDE_PROJECT_DIR`-anchored hook command isn't shell-quoted",
            "Shell-quote the command so a spaced worktree path is passed as one argument.",
            Location { line: 1, column: 1 },
        ));
    }
}

/// Sniff a *deployed* workspace worktree `.claude/settings.local.json`. Unlike
/// [`sniff_settings_json`] (which heals config templates in place), this file is
/// a live, gitignored worktree artifact that may hold user keys (e.g. a
/// user-added `permissions` block) *and* stale Shelbi hook commands. The repair
/// is the deploy-time self-heal (`wire_settings_local`), which runs on the
/// workspace's next dispatch and preserves user keys — not a config-upgrade
/// rewrite. So this surfaces one [`Classification::NeedsJudgment`] finding
/// (report-only) when the block is stale, rather than auto-writing to a live
/// worktree. Detection reuses the orchestrator's health rule so the surfaced
/// finding and the deploy heal can never disagree.
fn sniff_workspace_settings_local(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        return; // unparseable is the lint's problem, not the upgrade's
    };
    if shelbi_orchestrator::workspace::shelbi_hooks_need_reheal(&value) {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            "WORKSPACE_SETTINGS_HOOK_STALE",
            "this workspace's deployed Shelbi hook commands are stale (relative, \
             unquoted, or pre-rename `claude.*` names) and break when the agent \
             changes directory",
            "Redeploy the workspace to re-heal its hooks: it fixes on the next \
             dispatch, or run `shelbi workspace add <name>` now. The heal rewrites \
             only Shelbi's hook entries and preserves your other settings.",
            Location { line: 1, column: 1 },
        ));
    }
}

// ---------------------------------------------------------------------------
// Renamed-sibling (file-shape) sniffers

/// Flag legacy on-disk *filenames* sitting beside their current name: a
/// `statuses.yml` where `statuses.yaml` is expected, and a `worker-settings*`
/// beside the `workspace-settings.json.template`. Both are unambiguous renames.
fn sniff_renamed_siblings(entries: &[InventoryEntry], out: &mut Vec<UpgradeFinding>) {
    for entry in entries {
        if entry.logical_id.ends_with(".statuses") {
            let yml = entry.canonical_path.with_extension("yml");
            if yml.is_file() {
                out.push(sibling_finding(
                    entry,
                    &yml,
                    "STATUSES_YML_EXTENSION",
                    "`workflows/statuses.yml` uses the legacy `.yml` extension",
                    "Rename it to `statuses.yaml`.",
                ));
            }
        }
        if entry.logical_id.ends_with("workspace-settings-template") {
            if let Some(dir) = entry.canonical_path.parent() {
                for legacy in [
                    "worker-settings.json.template",
                    "worker-settings.json",
                    "workspace-settings.json",
                ] {
                    let p = dir.join(legacy);
                    if p.is_file() {
                        out.push(sibling_finding(
                            entry,
                            &p,
                            "WORKER_SETTINGS_TEMPLATE_RENAME",
                            &format!("`{legacy}` is a pre-rename workspace-settings template"),
                            "Rename it to `workspace-settings.json.template`.",
                        ));
                    }
                }
            }
        }
    }
}

/// The stable code for "workspace runtime state is still under the hub-global
/// `~/.shelbi/workspaces/` (or `workers/`)". The apply layer moves it.
pub(crate) const WORKSPACE_STATE_HUB_GLOBAL: &str = "WORKSPACE_STATE_HUB_GLOBAL";

/// Flag each per-slot directory an older release left under a hub-global root.
///
/// Slot names are only unique within a project, so that state now lives under
/// `~/.shelbi/projects/<project>/workspaces/`, and nothing reads the old place.
/// It's an auto-heal: every directory has one deterministic outcome (see
/// [`shelbi_state::migrate_legacy_workspace_state_dir`]), the outcome keeps a
/// copy of anything it can't attribute, and the state is a cache the poller
/// rebuilds anyway.
///
/// Not tied to the selected projects: which project owns a slot depends on every
/// registered project, so a single-project pass still reports the whole root.
fn sniff_legacy_workspace_state(out: &mut Vec<UpgradeFinding>) {
    let Ok(dirs) = shelbi_state::legacy_workspace_state_dirs() else {
        return;
    };
    for dir in dirs {
        let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let message = format!("runtime state for workspace `{name}` is not scoped to a project");
        let proposed_fix = "Move it under its project's `workspaces/` directory.";
        out.push(UpgradeFinding {
            id: finding_id(
                "global",
                "global.workspace-state",
                WORKSPACE_STATE_HUB_GLOBAL,
                &message,
                proposed_fix,
            ),
            logical_id: "global.workspace-state".to_string(),
            scope: "global".to_string(),
            file: dir,
            location: Location { line: 1, column: 1 },
            classification: Classification::AutoHeal,
            code: WORKSPACE_STATE_HUB_GLOBAL.to_string(),
            message,
            proposed_fix: proposed_fix.to_string(),
            rationale: String::new(),
        });
    }
}

/// The stable code for "a lifecycle-owned shipped default is missing on disk".
/// The apply layer materializes the shipped default for this code.
pub(crate) const PR_TEMPLATE_MISSING: &str = "PR_TEMPLATE_MISSING";

/// The stable code for "the project has no `changelog-template.md`". The apply
/// layer materializes the shipped default for it.
pub(crate) const CHANGELOG_TEMPLATE_MISSING: &str = "CHANGELOG_TEMPLATE_MISSING";

/// The stable code for "the project's `changelog-template.md` is still an
/// earlier shipped default, byte for byte". The apply layer replaces it with
/// the current default.
pub(crate) const CHANGELOG_TEMPLATE_PRIOR_DEFAULT: &str = "CHANGELOG_TEMPLATE_PRIOR_DEFAULT";

/// Flag a `changelog-template.md` that is still byte-identical to an earlier
/// shipped default ([`shelbi_state::changelog::PRIOR_CHANGELOG_TEMPLATES`]):
/// the first one ended every entry with a `{{links}}` list repeating the links
/// the Changelog page already draws as chips. An identical copy holds no user
/// choice, so replacing it is a non-lossy auto-heal; any edit at all makes the
/// file the project's own, and it is never flagged.
fn sniff_changelog_template(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !shelbi_state::changelog::is_prior_default_changelog_template(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        CHANGELOG_TEMPLATE_PRIOR_DEFAULT,
        "`changelog-template.md` is an earlier shipped default that ends every entry with \
         a `{{links}}` list, repeating the links the Changelog page already shows",
        "Replace it with the current shipped default, which ends with the description.",
        Location { line: 1, column: 1 },
    ));
}

/// Flag lifecycle-owned shipped defaults that a project is missing because it
/// predates their addition — the per-project `pr-template.md` and
/// `changelog-template.md`. Editing
/// the shipped default alone reaches only *new* projects; this sniffer plus its
/// apply-side materializer brings existing projects up to date on boot, the
/// same self-heal shape the renamed-sibling and settings-refresh healers use.
///
/// Only a genuinely-absent file is flagged (a present one, custom or not, is
/// left untouched), so materializing it is a non-lossy auto-heal.
fn sniff_missing_lifecycle_defaults(entries: &[InventoryEntry], out: &mut Vec<UpgradeFinding>) {
    for entry in entries {
        if entry.logical_id.ends_with(".pr-template") && !entry.exists {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                PR_TEMPLATE_MISSING,
                "the project has no `pr-template.md` (added in a newer Shelbi release)",
                "Materialize the shipped default PR-description template.",
                Location { line: 1, column: 1 },
            ));
        }
        if entry.logical_id.ends_with(".changelog-template") && !entry.exists {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                CHANGELOG_TEMPLATE_MISSING,
                "the project has no `changelog-template.md` (added in a newer Shelbi release)",
                "Materialize the shipped default changelog template.",
                Location { line: 1, column: 1 },
            ));
        }
        if entry.logical_id.ends_with(SHARED_PREAMBLE_SURFACE_SUFFIX) && !entry.exists {
            out.push(finding(
                entry,
                Classification::AutoHeal,
                SHARED_PREAMBLE_MISSING,
                "the project has no `agents/_shared/preamble.md`, so its agents never see the \
                 hub-safety rules (no daemon/session stop or name-pattern kill from a worker pane)",
                "Materialize the shipped default shared preamble (the hub-safety rules).",
                Location { line: 1, column: 1 },
            ));
        }
    }
}

/// Logical-id suffix of the per-project shared-preamble surface
/// (`agents/_shared/preamble.md`).
const SHARED_PREAMBLE_SURFACE_SUFFIX: &str = ".agents.shared-preamble";

/// The stable code for "the project has no shared preamble, so no agent sees the
/// hub-safety rules". The apply layer materializes the shipped default for it.
pub(crate) const SHARED_PREAMBLE_MISSING: &str = "SHARED_PREAMBLE_MISSING";

/// The stable code for "the project's own shared preamble predates the
/// hub-safety rules".
const SHARED_PREAMBLE_HUB_SAFETY_MISSING: &str = "SHARED_PREAMBLE_HUB_SAFETY_MISSING";

/// Sniff an existing `agents/_shared/preamble.md` for the hub-safety rules.
///
/// The rules (never stop the daemon or a session, or kill by name pattern, from
/// a worker pane; sandbox daemon tests under a temp root with the hub-socket env
/// unset) ship in the default preamble, which only reaches NEW projects and
/// projects with no preamble at all ([`SHARED_PREAMBLE_MISSING`]). A project
/// that already wrote its own preamble owns that prose, so a missing section
/// routes to [`Classification::NeedsJudgment`]: the orchestrator merges the
/// rules into the project's copy rather than a rewrite clobbering it.
fn sniff_shared_preamble(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let lower = text.to_ascii_lowercase();
    if shelbi_state::HUB_SAFETY_MARKERS.iter().any(|m| lower.contains(m)) {
        return;
    }
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        SHARED_PREAMBLE_HUB_SAFETY_MISSING,
        "the shared agent preamble has no hub-safety rules: nothing tells a worker that \
         stopping the daemon, killing a session, or a name-pattern `pkill` from its pane can \
         take down every agent on the hub",
        "Add the shipped `## Hub safety (every agent)` section to `agents/_shared/preamble.md` \
         (keep the project's own prose): never run `shelbi daemon stop/restart`, `shelbi \
         reload`, `shelbi quit`, `shelbi session kill`, or `shelbi workspace stop` from a \
         worker pane; never kill shelbi/agent processes by name pattern; exercise daemon or \
         session start/stop only under a temp `SHELBI_ROOT` with `SHELBI_HUB_SOCK` and \
         `SHELBI_CONTROL_SOCK` unset.",
        Location { line: 1, column: 1 },
    ));
}

/// Heading of the shared preamble's Jobs section (run long commands as
/// `shelbi job`s; the result comes back as a prompt). The sniffer keys on it
/// and the healer appends the shipped section under it, so the two can never
/// disagree.
pub(crate) const PREAMBLE_JOBS_SECTION_HEADING: &str = "## Jobs";

/// The stable code for "the project's shared preamble predates the Jobs
/// section". An auto-heal: the shipped section is appended, never interleaved.
pub(crate) const SHARED_PREAMBLE_JOBS_MISSING: &str = "SHARED_PREAMBLE_JOBS_MISSING";

/// The command the Jobs section necessarily names. A preamble that mentions it
/// anywhere already teaches jobs in some form (moved, reworded), so it's left
/// alone even without the heading.
const PREAMBLE_JOBS_COMMAND_MARKER: &str = "shelbi job run";

/// The shipped `## Jobs` section (heading and body), read out of the default
/// shared preamble so the appended copy is always the current shipped wording.
pub(crate) fn shipped_preamble_jobs_section() -> String {
    let body = markdown_section(shelbi_state::DEFAULT_SHARED_PREAMBLE, PREAMBLE_JOBS_SECTION_HEADING)
        .expect("the shipped shared preamble carries a `## Jobs` section");
    format!("{PREAMBLE_JOBS_SECTION_HEADING}\n{}", body.trim_end())
}

/// Whether a shared preamble already teaches jobs: the heading line, or the
/// command anywhere in the file. A user who rewrote or emptied the section
/// keeps the heading, so their edit is never touched.
fn has_preamble_jobs(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == PREAMBLE_JOBS_SECTION_HEADING)
        || text.contains(PREAMBLE_JOBS_COMMAND_MARKER)
}

/// Append the shipped Jobs section to a shared preamble that lacks it,
/// returning the text unchanged otherwise (and for an empty file). Purely
/// additive: the original text is a byte prefix of the result. The healer's
/// write-back; it shares [`has_preamble_jobs`] with the sniffer.
pub(crate) fn append_preamble_jobs_section(text: &str) -> String {
    if text.trim().is_empty() || has_preamble_jobs(text) {
        return text.to_string();
    }
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&shipped_preamble_jobs_section());
    out.push('\n');
    out
}

/// Sniff an existing `agents/_shared/preamble.md` for the Jobs section: run a
/// long build or test suite as `shelbi job run` instead of blocking on it, and
/// the result arrives as a prompt.
///
/// The section ships in the default preamble, which only reaches NEW projects
/// (and ones with no preamble, [`SHARED_PREAMBLE_MISSING`]). An **absence**
/// sniff routed to [`Classification::AutoHeal`], like the orchestrator's
/// Changelog rule: the fix appends a self-contained section at the end and
/// rewrites nothing the project wrote. A preamble with the heading or the
/// command anywhere never fires. Idempotent: after the heal the file carries
/// the heading.
fn sniff_shared_preamble_jobs(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.trim().is_empty() || has_preamble_jobs(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        SHARED_PREAMBLE_JOBS_MISSING,
        "the shared agent preamble has no `## Jobs` section, so workers block on long builds and \
         test suites instead of running them as `shelbi job`s",
        "Append the shipped `## Jobs` section: run long commands with `shelbi job run --label \
         <l> --estimate <d> -- <cmd>`, the result arrives as a prompt, read output with `shelbi \
         job log <id>`, and run the command directly where `shelbi` isn't on the PATH.",
        Location {
            line: text.lines().count().max(1),
            column: 1,
        },
    ));
}

/// Heading of the shared preamble's Simulators section (run an app in a
/// simulator with `shelbi sim` and check it). The sniffer keys on it and the
/// healer appends the shipped section under it, as for Jobs.
pub(crate) const PREAMBLE_SIMULATORS_SECTION_HEADING: &str = "## Simulators";

/// The stable code for "the project's shared preamble predates the Simulators
/// section". An auto-heal: the shipped section is appended, never interleaved.
pub(crate) const SHARED_PREAMBLE_SIMULATORS_MISSING: &str = "SHARED_PREAMBLE_SIMULATORS_MISSING";

/// What the Simulators section necessarily names. A preamble that mentions it
/// anywhere already teaches simulators in some form, so it's left alone.
const PREAMBLE_SIMULATORS_COMMAND_MARKER: &str = "shelbi sim ";

/// The shipped `## Simulators` section (heading and body), read out of the
/// default shared preamble.
pub(crate) fn shipped_preamble_simulators_section() -> String {
    let body = markdown_section(shelbi_state::DEFAULT_SHARED_PREAMBLE, PREAMBLE_SIMULATORS_SECTION_HEADING)
        .expect("the shipped shared preamble carries a `## Simulators` section");
    format!("{PREAMBLE_SIMULATORS_SECTION_HEADING}\n{}", body.trim_end())
}

/// Whether a shared preamble already teaches simulators: the heading line, or
/// the command anywhere in the file.
fn has_preamble_simulators(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == PREAMBLE_SIMULATORS_SECTION_HEADING)
        || text.contains(PREAMBLE_SIMULATORS_COMMAND_MARKER)
}

/// Append the shipped Simulators section to a shared preamble that lacks it,
/// returning the text unchanged otherwise (and for an empty file). Purely
/// additive: the original text is a byte prefix of the result.
pub(crate) fn append_preamble_simulators_section(text: &str) -> String {
    if text.trim().is_empty() || has_preamble_simulators(text) {
        return text.to_string();
    }
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&shipped_preamble_simulators_section());
    out.push('\n');
    out
}

/// Sniff an existing `agents/_shared/preamble.md` for the Simulators section:
/// a worker can start a simulator with `shelbi sim`, install and open its app,
/// look at the screen and touch it, and so check its own work.
///
/// An **absence** sniff routed to [`Classification::AutoHeal`], like the Jobs
/// section: the fix appends a self-contained section at the end and rewrites
/// nothing the project wrote. A preamble with the heading or the command
/// anywhere never fires. Idempotent.
fn sniff_shared_preamble_simulators(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if text.trim().is_empty() || has_preamble_simulators(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        SHARED_PREAMBLE_SIMULATORS_MISSING,
        "the shared agent preamble has no `## Simulators` section, so workers don't know they can run \
         their app in a simulator and check it with `shelbi sim`",
        "Append the shipped `## Simulators` section: `shelbi sim start \"iPhone 17\"`, `install`, \
         `launch`, `screenshot`, `tap`, `swipe`, `type`, `button`, `logs` and `stop`, changing only a \
         simulator the worker started.",
        Location {
            line: text.lines().count().max(1),
            column: 1,
        },
    ));
}

/// The shared preamble's `## Simulators` section as it shipped before Android
/// emulators ran, byte for byte.
pub(crate) const IOS_ONLY_PREAMBLE_SIMULATORS_SECTION: &str = "\
To run an iOS app and check your work in it, start a simulator of your own:

- `shelbi sim start \"iPhone 17\"` prints its id (`s3`) once it is ready.
  `shelbi sim list` shows the devices and which are running.
- `shelbi sim install s3 <path to the .app>`, then `shelbi sim launch s3
  <bundle id>`.
- `shelbi sim screenshot s3 <file>.png` saves the screen and prints its size
  in points. Look at the picture to see what the app shows.
- `shelbi sim tap s3 <x> <y>`, `swipe s3 <x1> <y1> <x2> <y2>`, `type s3
  \"<text>\"`, `button s3 home`: positions in points, from the top left.
- `shelbi sim logs s3 --app <bundle id>` prints the app's recent log (`-f`
  to follow it).
- `shelbi sim stop s3` when you are done. Shelbi stops it anyway once your
  issue is finished.
- Change only a simulator you started. If `start` says simulators aren't set
  up, or the limit is reached, tell the user instead of changing the setting.
";

/// The stable code for "the shared preamble has the shipped `## Simulators`
/// section that knows only iOS". An auto-heal: that section is replaced in
/// place by the shipped one.
pub(crate) const SHARED_PREAMBLE_SIMULATORS_IOS_ONLY: &str = "SHARED_PREAMBLE_SIMULATORS_IOS_ONLY";
/// The same for a preamble that teaches `shelbi sim` in its own words: needs
/// judgment, to keep them.
pub(crate) const SHARED_PREAMBLE_SIMULATORS_IOS_ONLY_EDITED: &str = "SHARED_PREAMBLE_SIMULATORS_IOS_ONLY_EDITED";

/// Whether a preamble teaches `shelbi sim` and says nothing of Android.
fn simulators_without_android(text: &str) -> bool {
    text.contains(PREAMBLE_SIMULATORS_COMMAND_MARKER) && !text.to_ascii_lowercase().contains("android")
}

/// Where a preamble has the shipped `## Simulators` section from before
/// Android, unedited.
fn ios_only_simulators_section(text: &str) -> Option<std::ops::Range<usize>> {
    let (span, body) = find_section(text, PREAMBLE_SIMULATORS_SECTION_HEADING)?;
    (body.trim() == IOS_ONLY_PREAMBLE_SIMULATORS_SECTION.trim() && simulators_without_android(text)).then_some(span)
}

/// The healer's write-back for [`SHARED_PREAMBLE_SIMULATORS_IOS_ONLY`].
pub(crate) fn replace_preamble_ios_only_simulators(text: &str) -> String {
    match ios_only_simulators_section(text) {
        Some(span) => format!("{}{}{}", &text[..span.start], shipped_preamble_simulators_section(), &text[span.end..]),
        None => text.to_string(),
    }
}

/// A finding for a preamble whose agents would run only iOS apps in a
/// simulator. The shipped section is swapped for the current one; one in the
/// project's own words goes to the orchestrator.
fn sniff_preamble_simulators_android(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !simulators_without_android(text) {
        return;
    }
    let line = text.lines().position(|l| l.contains(PREAMBLE_SIMULATORS_COMMAND_MARKER)).map_or(1, |i| i + 1);
    let location = Location { line, column: 1 };
    if ios_only_simulators_section(text).is_some() {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            SHARED_PREAMBLE_SIMULATORS_IOS_ONLY,
            "the shared agent preamble says simulators run iOS apps, and they run Android ones now too",
            "Replace the `## Simulators` section with the shipped one, which covers Android.",
            location,
        ));
    } else {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            SHARED_PREAMBLE_SIMULATORS_IOS_ONLY_EDITED,
            "the shared agent preamble teaches `shelbi sim` in its own words, and doesn't say that it runs \
             Android emulators too",
            "If the project has an Android app, say so there, keeping its wording: `shelbi sim start \
             \"Medium Phone\"` starts an Android device, `install` takes an `.apk`, and `button` also takes \
             `back` and `recents`. A project with no Android app needs no change.",
            location,
        ));
    }
}

/// Heading of the docs section in the shared preamble and in the orchestrator
/// instructions (read and write the project's docs with `shelbi docs`; plans go
/// there, never in the repo). The sniffers key on it and the healers append the
/// shipped section under it, so the two can never disagree.
pub(crate) const DOCS_SECTION_HEADING: &str = "## Docs";

/// The command every docs section names. A copy that mentions it anywhere
/// already teaches the docs in some form (moved, reworded), so it's left alone
/// even without the heading.
const DOCS_COMMAND_MARKER: &str = "shelbi docs";

/// The stable code for "the project's shared preamble predates the Documentation
/// section". An auto-heal: the shipped section is appended, never interleaved.
pub(crate) const SHARED_PREAMBLE_DOCS_MISSING: &str = "SHARED_PREAMBLE_DOCS_MISSING";

/// The stable code for "the orchestrator instructions predate the Documentation rule"
/// (plans go in the docs via `shelbi docs new Plans/ --title "<title>"`). An auto-heal,
/// appended like the Changelog rule.
pub(crate) const ORCH_DOCS_RULE_MISSING: &str = "ORCH_DOCS_RULE_MISSING";

/// The docs section's heading and command before Documentation was called
/// that. A copy that still has them predates the rename: the
/// `*_WIKI_SECTION` sniffers replace a shipped section in place, and hand an
/// edited one (or a `shelbi wiki` mention elsewhere) to the orchestrator.
const LEGACY_DOCS_SECTION_HEADING: &str = "## Wiki";
const LEGACY_DOCS_MARKERS: &[&str] = &["shelbi wiki", "shelbi-wiki", "wiki:Plans/"];

/// The shared preamble's section as it shipped before the rename (its body
/// under [`LEGACY_DOCS_SECTION_HEADING`]), byte for byte.
pub(crate) const LEGACY_PREAMBLE_DOCS_SECTION: &str = "\
The project's wiki holds its plans, designs, decisions and other long-form
context, shared by everyone on the project. Before starting work, read the plan
your task names, or look for one with `shelbi wiki search \"<topic>\"`. Write any
plan, design doc or decision record there (`shelbi wiki new Plans/<name>.md`),
never as a file in the repo. Read and write it only through `shelbi wiki`; the
hub commits and syncs every change. The `shelbi-wiki` skill has the commands and
the rules.
";

/// The orchestrator instructions' section as it shipped before the rename.
pub(crate) const LEGACY_ORCH_DOCS_SECTION: &str = "\
The project's wiki holds its plans, designs, decisions and research, shared
with the user and every workspace. Read and write it with `shelbi wiki` (the
`shelbi-wiki` skill has the commands); the hub commits and syncs each change.

- **Plans go in the wiki.** When you write a plan, or the user asks for one,
  create it with `shelbi wiki new Plans/<name>.md`, never as a file in the repo.
  Record each decision the user makes in the plan it belongs to.
- **Read before you plan or dispatch.** `shelbi wiki search \"<topic>\"` finds an
  existing plan to extend rather than start a second one.
- **Name the plan in the issues you make from it** (`Plan: wiki:Plans/<name>.md`
  at the end of the body), and still copy what the workspace needs into the body
  (see `## Task body templates`).
- When a plan's work lands, check its tasks off (`shelbi wiki check
  Plans/<name>.md \"<task>\"`) so the plan stays true.
";

/// The stable code for "the shared preamble still has the shipped pre-rename
/// `## Wiki` section". An auto-heal: that section is replaced in place by the
/// shipped `## Docs` one, and nothing else in the file changes.
pub(crate) const SHARED_PREAMBLE_WIKI_SECTION: &str = "SHARED_PREAMBLE_WIKI_SECTION";
/// The same for a preamble whose `## Wiki` section was edited, or that names
/// `shelbi wiki` elsewhere: needs judgment, to keep the user's wording.
pub(crate) const SHARED_PREAMBLE_WIKI_SECTION_EDITED: &str = "SHARED_PREAMBLE_WIKI_SECTION_EDITED";
/// The orchestrator instructions' counterparts of the two above.
pub(crate) const ORCH_WIKI_RULE: &str = "ORCH_WIKI_RULE";
pub(crate) const ORCH_WIKI_RULE_EDITED: &str = "ORCH_WIKI_RULE_EDITED";

/// The shared preamble's `## Docs` section as it shipped before a document's
/// title named its file (`shelbi docs new Plans/<name>.md`), byte for byte.
pub(crate) const PATH_NAMED_PREAMBLE_DOCS_SECTION: &str = "\
The project's docs hold its plans, designs, decisions and other long-form
context, shared by everyone on the project. Before starting work, read the plan
your task names, or look for one with `shelbi docs search \"<topic>\"`. Write any
plan, design doc or decision record there (`shelbi docs new Plans/<name>.md`),
never as a file in the repo. Read and write them only through `shelbi docs`; the
hub commits and syncs every change. The `shelbi-docs` skill has the commands and
the rules.
";

/// The orchestrator instructions' section as it shipped before that.
pub(crate) const PATH_NAMED_ORCH_DOCS_SECTION: &str = "\
The project's docs hold its plans, designs, decisions and research, shared
with the user and every workspace. Read and write them with `shelbi docs` (the
`shelbi-docs` skill has the commands); the hub commits and syncs each change.

- **Plans go in the docs.** When you write a plan, or the user asks for one,
  create it with `shelbi docs new Plans/<name>.md`, never as a file in the repo.
  Record each decision the user makes in the plan it belongs to.
- **Read before you plan or dispatch.** `shelbi docs search \"<topic>\"` finds an
  existing plan to extend rather than start a second one.
- **Name the plan in the issues you make from it** (`Plan: docs:Plans/<name>.md`
  at the end of the body), and still copy what the workspace needs into the body
  (see `## Task body templates`).
- When a plan's work lands, check its tasks off (`shelbi docs check
  Plans/<name>.md \"<task>\"`) so the plan stays true.
";

/// How those sections make a plan. The hub names the file after the title now,
/// so an agent that picks the name itself can end up holding a path that isn't
/// the document's.
const PATH_NAMED_DOCS_MARKERS: &[&str] = &["shelbi docs new Plans/<name>.md"];

/// The stable code for "the shared preamble has the shipped `## Docs` section
/// that makes a plan by file name". An auto-heal: that section is replaced in
/// place by the shipped one (`--title`, and use the path the command prints).
pub(crate) const SHARED_PREAMBLE_DOCS_BY_PATH: &str = "SHARED_PREAMBLE_DOCS_BY_PATH";
/// The same for a preamble whose section was edited, or that names the old
/// command elsewhere: needs judgment, to keep the user's wording.
pub(crate) const SHARED_PREAMBLE_DOCS_BY_PATH_EDITED: &str = "SHARED_PREAMBLE_DOCS_BY_PATH_EDITED";
/// The orchestrator instructions' counterparts of the two above.
pub(crate) const ORCH_DOCS_RULE_BY_PATH: &str = "ORCH_DOCS_RULE_BY_PATH";
pub(crate) const ORCH_DOCS_RULE_BY_PATH_EDITED: &str = "ORCH_DOCS_RULE_BY_PATH_EDITED";

/// The shared preamble's `## Docs` section as it shipped before it said how to
/// write links and images in a document, byte for byte.
pub(crate) const UNLINKED_PREAMBLE_DOCS_SECTION: &str = "\
The project's docs hold its plans, designs, decisions and other long-form
context, shared by everyone on the project. Before starting work, read the plan
your task names, or look for one with `shelbi docs search \"<topic>\"`. Write any
plan, design doc or decision record there, never as a file in the repo:
`shelbi docs new Plans/ --title \"<title>\"`. The file is named after the title, so
use the path the command prints. Read and write them only through `shelbi docs`;
the hub commits and syncs every change. The `shelbi-docs` skill has the commands
and the rules.
";

/// The stable code for "the shared preamble has the shipped `## Docs` section
/// that says nothing about links and images". An auto-heal: that section is
/// replaced in place by the shipped one.
pub(crate) const SHARED_PREAMBLE_DOCS_LINKS_MISSING: &str = "SHARED_PREAMBLE_DOCS_LINKS_MISSING";
/// The same for a preamble that teaches `shelbi docs` in its own words: needs
/// judgment, to keep them.
pub(crate) const SHARED_PREAMBLE_DOCS_LINKS_MISSING_EDITED: &str = "SHARED_PREAMBLE_DOCS_LINKS_MISSING_EDITED";

/// The shared preamble's `## Docs` section as it shipped before `shelbi docs`
/// could add an image, byte for byte.
pub(crate) const UNATTACHED_PREAMBLE_DOCS_SECTION: &str = "\
The project's docs hold its plans, designs, decisions and other long-form
context, shared by everyone on the project. Before starting work, read the plan
your task names, or look for one with `shelbi docs search \"<topic>\"`. Write any
plan, design doc or decision record there, never as a file in the repo:
`shelbi docs new Plans/ --title \"<title>\"`. The file is named after the title, so
use the path the command prints. Read and write them only through `shelbi docs`;
the hub commits and syncs every change. The `shelbi-docs` skill has the commands
and the rules.

In a document, write a link to another document or an image as a path relative to
the document it is in. In `Plans/auth.md`, `[Setup](../Guides/setup.md)` opens
`Guides/setup.md`, and `![Board](images/board.jpg)` shows
`Plans/images/board.jpg`. Never write an absolute path, a `~/` path or a
`file://` URL there: at best it works only on the machine you are on. Nor a path
that leaves the docs (`../../src/main.rs`), which won't open: name a file in the
code instead. An image has to be in the docs' own folder, or at a shared URL the
user approved, for others to see it. `shelbi docs` can't add one, so when an
image is only on your machine, ask the user to put it there, and leave the embed
out until it is. Check that each link and image you write resolves. `https://`
links to outside pages are fine.
";

/// The stable code for "the shared preamble has the shipped `## Docs` section
/// that says `shelbi docs` can't add an image". An auto-heal: that section is
/// replaced in place by the shipped one.
pub(crate) const SHARED_PREAMBLE_DOCS_ATTACH_MISSING: &str = "SHARED_PREAMBLE_DOCS_ATTACH_MISSING";
/// The same for a preamble that covers images in the docs in its own words:
/// needs judgment, to keep them.
pub(crate) const SHARED_PREAMBLE_DOCS_ATTACH_MISSING_EDITED: &str = "SHARED_PREAMBLE_DOCS_ATTACH_MISSING_EDITED";

/// How a preamble names the command that adds an image.
const DOCS_ATTACH_MARKER: &str = "shelbi docs attach";

/// What a copy that covers document-relative links says, in lower case. A copy
/// with any of them, wherever and however worded, is left alone.
const DOCS_LINKS_MARKERS: &[&str] =
    &["](../", "relative to the document", "document-relative", "relative path", "relative link"];

/// A docs section as it once shipped: how to find a copy that still has it.
struct OldDocs {
    heading: &'static str,
    /// The body under `heading`, byte for byte.
    shipped: &'static str,
    /// What only a copy from then says.
    markers: &'static [&'static str],
}

const WIKI_PREAMBLE: OldDocs = OldDocs {
    heading: LEGACY_DOCS_SECTION_HEADING,
    shipped: LEGACY_PREAMBLE_DOCS_SECTION,
    markers: LEGACY_DOCS_MARKERS,
};
const WIKI_ORCH: OldDocs = OldDocs { shipped: LEGACY_ORCH_DOCS_SECTION, ..WIKI_PREAMBLE };
const PATH_NAMED_PREAMBLE: OldDocs = OldDocs {
    heading: DOCS_SECTION_HEADING,
    shipped: PATH_NAMED_PREAMBLE_DOCS_SECTION,
    markers: PATH_NAMED_DOCS_MARKERS,
};
const PATH_NAMED_ORCH: OldDocs = OldDocs { shipped: PATH_NAMED_ORCH_DOCS_SECTION, ..PATH_NAMED_PREAMBLE };

impl OldDocs {
    /// Whether `text` has one of the markers, however its lines are wrapped.
    fn mentioned_in(&self, text: &str) -> bool {
        let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
        self.markers.iter().any(|m| flat.contains(m))
    }
}

/// What a copy has of the docs section from before.
#[derive(Debug, PartialEq, Eq)]
enum LegacyDocs {
    /// Nothing: neither the old section nor one of its markers.
    None,
    /// The shipped section, unedited, at bytes `span` (heading through its
    /// body's last non-blank line), and no legacy mention elsewhere.
    Shipped { span: std::ops::Range<usize> },
    /// An edited section, or a mention outside one.
    Edited,
}

fn legacy_docs(text: &str, old: &OldDocs) -> LegacyDocs {
    let mentions = |t: &str| old.mentioned_in(t);
    // A section still called what it was then is old only if it says so.
    if old.heading == DOCS_SECTION_HEADING && !mentions(text) {
        return LegacyDocs::None;
    }
    let Some((span, body)) = find_section(text, old.heading) else {
        return if mentions(text) { LegacyDocs::Edited } else { LegacyDocs::None };
    };
    let rest = format!("{}{}", &text[..span.start], &text[span.end..]);
    if body.trim() == old.shipped.trim() && !mentions(&rest) {
        LegacyDocs::Shipped { span }
    } else {
        LegacyDocs::Edited
    }
}

/// The first section of `text` under the line `heading`: its bytes (heading
/// through its body's last non-blank line) and its body.
fn find_section<'a>(text: &'a str, heading: &str) -> Option<(std::ops::Range<usize>, &'a str)> {
    let mut start = 0usize;
    for line in text.split_inclusive('\n') {
        if line.trim_end() == heading {
            let body = markdown_section(&text[start..], heading).unwrap_or("");
            return Some((start..start + line.len() + body.trim_end().len(), body));
        }
        start += line.len();
    }
    None
}

/// `text` with its shipped `old` section replaced by `section` (the
/// shipped `## Docs` one), in place; `text` itself when it has none.
fn replace_legacy_docs_section(text: &str, old: &OldDocs, section: &str) -> String {
    match legacy_docs(text, old) {
        LegacyDocs::Shipped { span } => format!("{}{}{}", &text[..span.start], section, &text[span.end..]),
        _ => text.to_string(),
    }
}

/// The healer's write-back for [`SHARED_PREAMBLE_WIKI_SECTION`].
pub(crate) fn replace_preamble_wiki_section(text: &str) -> String {
    replace_legacy_docs_section(text, &WIKI_PREAMBLE, &shipped_preamble_docs_section())
}

/// The healer's write-back for [`ORCH_WIKI_RULE`].
pub(crate) fn replace_orchestrator_wiki_section(text: &str) -> String {
    replace_legacy_docs_section(text, &WIKI_ORCH, &shipped_orchestrator_docs_section())
}

/// The healer's write-back for [`SHARED_PREAMBLE_DOCS_BY_PATH`].
pub(crate) fn replace_preamble_docs_by_path(text: &str) -> String {
    replace_legacy_docs_section(text, &PATH_NAMED_PREAMBLE, &shipped_preamble_docs_section())
}

/// The healer's write-back for [`ORCH_DOCS_RULE_BY_PATH`].
pub(crate) fn replace_orchestrator_docs_by_path(text: &str) -> String {
    replace_legacy_docs_section(text, &PATH_NAMED_ORCH, &shipped_orchestrator_docs_section())
}

/// Whether a preamble already says how to write links in a document, however
/// its lines are wrapped.
fn has_docs_links(text: &str) -> bool {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    DOCS_LINKS_MARKERS.iter().any(|m| flat.contains(m))
}

/// Where a preamble has the shipped `## Docs` section from before it covered
/// links and images, unedited; `None` when it doesn't, or covers them elsewhere.
fn unlinked_docs_section(text: &str) -> Option<std::ops::Range<usize>> {
    let (span, body) = find_section(text, DOCS_SECTION_HEADING)?;
    (body.trim() == UNLINKED_PREAMBLE_DOCS_SECTION.trim() && !has_docs_links(text)).then_some(span)
}

/// The healer's write-back for [`SHARED_PREAMBLE_DOCS_LINKS_MISSING`].
pub(crate) fn replace_preamble_unlinked_docs(text: &str) -> String {
    match unlinked_docs_section(text) {
        Some(span) => format!("{}{}{}", &text[..span.start], shipped_preamble_docs_section(), &text[span.end..]),
        None => text.to_string(),
    }
}

/// Whether a preamble covers images in the docs, but not the command that adds
/// one, however its lines are wrapped.
fn lacks_docs_attach(text: &str) -> bool {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_lowercase();
    text.contains(DOCS_COMMAND_MARKER) && has_docs_links(text) && flat.contains("image") && !flat.contains(DOCS_ATTACH_MARKER)
}

/// Where a preamble has the shipped `## Docs` section from before
/// `shelbi docs attach`, unedited.
fn unattached_docs_section(text: &str) -> Option<std::ops::Range<usize>> {
    let (span, body) = find_section(text, DOCS_SECTION_HEADING)?;
    (body.trim() == UNATTACHED_PREAMBLE_DOCS_SECTION.trim() && lacks_docs_attach(text)).then_some(span)
}

/// The healer's write-back for [`SHARED_PREAMBLE_DOCS_ATTACH_MISSING`].
pub(crate) fn replace_preamble_unattached_docs(text: &str) -> String {
    match unattached_docs_section(text) {
        Some(span) => format!("{}{}{}", &text[..span.start], shipped_preamble_docs_section(), &text[span.end..]),
        None => text.to_string(),
    }
}

/// A finding for a preamble that covers images in the docs and doesn't know
/// `shelbi docs attach`: the shipped one told agents to ask the user to add an
/// image. That section is swapped for the current one; one in the project's own
/// words goes to the orchestrator.
fn sniff_preamble_docs_attach(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !lacks_docs_attach(text) {
        return;
    }
    let line = text.lines().position(|l| l.to_ascii_lowercase().contains("image")).map_or(1, |i| i + 1);
    let location = Location { line, column: 1 };
    if unattached_docs_section(text).is_some() {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            SHARED_PREAMBLE_DOCS_ATTACH_MISSING,
            "the shared agent preamble says `shelbi docs` can't add an image, and it can now",
            "Replace the `## Docs` section with the shipped one: `shelbi docs attach` adds an image from the \
             agent's own machine.",
            location,
        ));
    } else {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            SHARED_PREAMBLE_DOCS_ATTACH_MISSING_EDITED,
            "the shared agent preamble covers images in the docs in its own words, and doesn't name \
             `shelbi docs attach`, which adds one",
            "If the copy tells agents about images in the docs, add the command there, keeping its wording: \
             `shelbi docs attach Plans/auth.md board.jpg --alt \"The board\"` stores an image from the agent's \
             machine beside the document and shows it, so there's no need to ask the user to put it there. Say \
             that the docs can be public, so to look at an image before adding it.",
            location,
        ));
    }
}

/// A finding for a preamble that teaches `shelbi docs` but not how to write a
/// link or an image that works on another machine. The shipped section is
/// swapped for the current one; one in the project's own words goes to the
/// orchestrator. A preamble that never names the command isn't about these
/// docs, and is left alone.
fn sniff_preamble_docs_links(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    if !text.contains(DOCS_COMMAND_MARKER) || has_docs_links(text) {
        return;
    }
    let line = text
        .lines()
        .position(|l| l.trim_end() == DOCS_SECTION_HEADING)
        .or_else(|| text.lines().position(|l| l.contains(DOCS_COMMAND_MARKER)))
        .map_or(1, |i| i + 1);
    let location = Location { line, column: 1 };
    if unlinked_docs_section(text).is_some() {
        out.push(finding(
            entry,
            Classification::AutoHeal,
            SHARED_PREAMBLE_DOCS_LINKS_MISSING,
            "the shared agent preamble doesn't say how to write links and images in the docs, so agents \
             embed paths that exist only on their own machine",
            "Replace the `## Docs` section with the shipped one: links and images relative to the document, \
             and never an absolute path, a `~/` path or a `file://` URL.",
            location,
        ));
    } else {
        out.push(finding(
            entry,
            Classification::NeedsJudgment,
            SHARED_PREAMBLE_DOCS_LINKS_MISSING_EDITED,
            "the shared agent preamble teaches `shelbi docs` in its own words, and doesn't say how to write \
             links and images in the docs, so agents embed paths that exist only on their own machine",
            "Add the rule where the copy covers the docs, keeping its wording: write links and images \
             relative to the document they are in (`[Setup](../Guides/setup.md)`, \
             `![Board](images/board.jpg)`), never as an absolute path, a `~/` path or a `file://` URL, nor as \
             a path that leaves the docs; an image has to be in the docs' folder or at a shared URL the user \
             approved, and `shelbi docs attach` adds one that is only on this machine; and check that each one \
             resolves. `https://` links to outside pages are fine.",
            location,
        ));
    }
}

/// A finding for a copy that makes a plan by file name (`shelbi docs new
/// Plans/<name>.md`): the hub names a document's file after its title.
fn sniff_docs_by_path(
    entry: &InventoryEntry,
    text: &str,
    old: &OldDocs,
    (auto_code, judgment_code): (&str, &str),
    what: &str,
    out: &mut Vec<UpgradeFinding>,
) {
    let legacy = legacy_docs(text, old);
    let line = text.lines().position(|l| l.contains("shelbi docs new")).map_or(1, |i| i + 1);
    let location = Location { line, column: 1 };
    match legacy {
        LegacyDocs::None => {}
        LegacyDocs::Shipped { .. } => out.push(finding(
            entry,
            Classification::AutoHeal,
            auto_code,
            &format!("{what} still makes a plan by file name, and a document's file is named after its title now"),
            "Replace the `## Docs` section with the shipped one: `shelbi docs new Plans/ --title \"<title>\"`, \
             then use the path the command prints.",
            location,
        )),
        LegacyDocs::Edited => out.push(finding(
            entry,
            Classification::NeedsJudgment,
            judgment_code,
            &format!("{what} still teaches `shelbi docs new Plans/<name>.md`, and a document's file is named after its title now"),
            "Change it in the copy, keeping its wording: make a plan with `shelbi docs new Plans/ --title \
             \"<title>\"`, and say to use the path the command prints. (The old form still works; the \
             document is saved under its title's name.)",
            location,
        )),
    }
}

/// A finding for a copy that predates the rename, or `false` when it doesn't.
fn sniff_legacy_docs(
    entry: &InventoryEntry,
    text: &str,
    old: &OldDocs,
    (auto_code, judgment_code): (&str, &str),
    what: &str,
    out: &mut Vec<UpgradeFinding>,
) -> bool {
    let legacy = legacy_docs(text, old);
    let line = text
        .lines()
        .position(|l| l.trim_end() == LEGACY_DOCS_SECTION_HEADING || LEGACY_DOCS_MARKERS.iter().any(|m| l.contains(m)))
        .map_or(1, |i| i + 1);
    let location = Location { line, column: 1 };
    match legacy {
        LegacyDocs::None => return false,
        LegacyDocs::Shipped { .. } => out.push(finding(
            entry,
            Classification::AutoHeal,
            auto_code,
            &format!("{what} still has the `## Wiki` section from before Documentation was called that"),
            "Replace it with the shipped `## Docs` section (`shelbi docs`, the `shelbi-docs` skill, `docs:` links).",
            location,
        )),
        LegacyDocs::Edited => out.push(finding(
            entry,
            Classification::NeedsJudgment,
            judgment_code,
            &format!("{what} still teaches the wiki (`## Wiki`, `shelbi wiki`, `shelbi-wiki` or `wiki:` links), which is called Documentation now"),
            "Rename it in the copy, keeping its wording: the section heading to `## Docs`, `shelbi wiki` to \
             `shelbi docs`, the `shelbi-wiki` skill to `shelbi-docs`, and `wiki:Plans/…` links to \
             `docs:Plans/…`. (The old command and links still work, as aliases.)",
            location,
        )),
    }
    true
}

/// Whether a preamble or orchestrator copy already teaches the docs: the
/// heading line, or the command anywhere in the file. A user who rewrote or
/// emptied the section keeps the heading, so their edit is never touched.
fn has_docs_section(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == DOCS_SECTION_HEADING) || text.contains(DOCS_COMMAND_MARKER)
}

/// `template`'s `## Docs` section (heading and body).
fn shipped_docs_section(template: &str, what: &str) -> String {
    let body = markdown_section(template, DOCS_SECTION_HEADING)
        .unwrap_or_else(|| panic!("the shipped {what} carries a `## Docs` section"));
    format!("{DOCS_SECTION_HEADING}\n{}", body.trim_end())
}

/// The shipped shared preamble's `## Docs` section.
pub(crate) fn shipped_preamble_docs_section() -> String {
    shipped_docs_section(shelbi_state::DEFAULT_SHARED_PREAMBLE, "shared preamble")
}

/// The shipped orchestrator instructions' `## Docs` section.
pub(crate) fn shipped_orchestrator_docs_section() -> String {
    shipped_docs_section(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, "orchestrator template")
}

/// Append `section` after a blank line, unless `text` is empty or already
/// teaches the docs. Purely additive: the original text is a byte prefix of
/// the result.
fn append_docs_section(text: &str, section: &str) -> String {
    if text.trim().is_empty() || has_docs_section(text) {
        return text.to_string();
    }
    append_section(text, section)
}

/// `text`, a blank line, then `section`. `text` is a byte prefix of the result.
fn append_section(text: &str, section: &str) -> String {
    let mut out = text.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(section);
    out.push('\n');
    out
}

/// Append the shipped Documentation section to a shared preamble that lacks it (the
/// healer's write-back; it shares [`has_docs_section`] with the sniffer).
pub(crate) fn append_preamble_docs_section(text: &str) -> String {
    append_docs_section(text, &shipped_preamble_docs_section())
}

/// Append the shipped Documentation rule to orchestrator instructions that lack it.
pub(crate) fn append_orchestrator_docs_section(text: &str) -> String {
    append_docs_section(text, &shipped_orchestrator_docs_section())
}

/// Sniff an existing `agents/_shared/preamble.md` for the Documentation section: read
/// the project's plans and context with `shelbi docs`, and write plans there,
/// never in the repo.
///
/// The section ships in the default preamble, which only reaches NEW projects.
/// An **absence** sniff routed to [`Classification::AutoHeal`], like the Jobs
/// section: the fix appends a self-contained section at the end and rewrites
/// nothing the project wrote. A preamble with the heading or `shelbi docs`
/// anywhere never fires. Idempotent: after the heal the file carries the
/// heading.
fn sniff_shared_preamble_docs(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let codes = (SHARED_PREAMBLE_WIKI_SECTION, SHARED_PREAMBLE_WIKI_SECTION_EDITED);
    if sniff_legacy_docs(entry, text, &WIKI_PREAMBLE, codes, "the shared agent preamble", out) {
        return;
    }
    let codes = (SHARED_PREAMBLE_DOCS_BY_PATH, SHARED_PREAMBLE_DOCS_BY_PATH_EDITED);
    sniff_docs_by_path(entry, text, &PATH_NAMED_PREAMBLE, codes, "the shared agent preamble", out);
    // Healing a shipped section from before that brings the current one, links and all.
    if !matches!(legacy_docs(text, &PATH_NAMED_PREAMBLE), LegacyDocs::Shipped { .. }) {
        sniff_preamble_docs_links(entry, text, out);
        sniff_preamble_docs_attach(entry, text, out);
    }
    if text.trim().is_empty() || has_docs_section(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        SHARED_PREAMBLE_DOCS_MISSING,
        "the shared agent preamble has no `## Docs` section, so agents don't read the \
         project's plans before starting and write new plans into the repo",
        "Append the shipped `## Docs` section: read the plan a task names (or `shelbi docs \
         search`), write plans and design docs with `shelbi docs new Plans/ --title \"<title>\"` \
         rather than as repo files, and use the `shelbi-docs` skill for the commands.",
        Location {
            line: text.lines().count().max(1),
            column: 1,
        },
    ));
}

/// Sniff an orchestrator `instructions.md` for the Documentation rule: plans go in the
/// docs via `shelbi docs new Plans/ --title "<title>"`. An absence sniff routed to
/// [`Classification::AutoHeal`], like the Changelog rule (append-only, never
/// fires on a copy that has the heading or names `shelbi docs` anywhere).
fn sniff_orchestrator_docs(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let codes = (ORCH_WIKI_RULE, ORCH_WIKI_RULE_EDITED);
    if sniff_legacy_docs(entry, text, &WIKI_ORCH, codes, "the orchestrator instructions", out) {
        return;
    }
    let codes = (ORCH_DOCS_RULE_BY_PATH, ORCH_DOCS_RULE_BY_PATH_EDITED);
    sniff_docs_by_path(entry, text, &PATH_NAMED_ORCH, codes, "the orchestrator instructions", out);
    if text.trim().is_empty() || has_docs_section(text) {
        return;
    }
    out.push(finding(
        entry,
        Classification::AutoHeal,
        ORCH_DOCS_RULE_MISSING,
        "orchestrator instructions have no `## Docs` rule, so plans end up in repo files or \
         other tools instead of the project's docs",
        "Append the shipped `## Docs` section: write plans with `shelbi docs new Plans/ --title \
         \"<title>\"`, search the docs before planning, name the plan in the issues made \
         from it, and check its tasks off as they land.",
        Location {
            line: text.lines().count().max(1),
            column: 1,
        },
    ));
}

fn sibling_finding(
    entry: &InventoryEntry,
    file: &Path,
    code: &str,
    message: &str,
    fix: &str,
) -> UpgradeFinding {
    UpgradeFinding {
        id: finding_id(&entry.scope, &entry.logical_id, code, message, fix),
        logical_id: entry.logical_id.clone(),
        scope: entry.scope.clone(),
        file: file.to_path_buf(),
        location: Location { line: 1, column: 1 },
        classification: Classification::AutoHeal,
        code: code.to_string(),
        message: message.to_string(),
        proposed_fix: fix.to_string(),
        rationale: String::new(),
    }
}

// ---------------------------------------------------------------------------
// Zen finalize (review->done) double-merge sniffer

/// Flag a `zenmode.md` or orchestrator `instructions.md` whose merge/finalize
/// prose still runs `shelbi zen pr-merge` as part of the ordinary review->done
/// finalize, in a project whose `review -> done` transition *already* merges.
///
/// That combination double-merges: `zen pr-merge` squash-merges + deletes the
/// branch, and then the transition's own `merge` action finds the branch already
/// merged and strands the card in `review`. The corrected policy is
/// gate-then-transition — gate on green CI (`zen ci-watch`), then finalize by
/// moving the card to `done` and let the transition own the single merge.
///
/// This is a *cross-surface, per-project* sniffer (it correlates a prose surface
/// with the project's workflow YAML), so it takes the whole entry set. The prose
/// is user-customizable, so every finding is [`Classification::NeedsJudgment`]:
/// there is no safe deterministic rewrite of free-form instructions.
fn sniff_zen_finalize(entries: &[InventoryEntry], out: &mut Vec<UpgradeFinding>) {
    // Group the project surfaces by scope so the workflow-transition check and
    // the prose sniff share one project's entries.
    let mut by_project: std::collections::BTreeMap<&str, Vec<&InventoryEntry>> =
        std::collections::BTreeMap::new();
    for e in entries {
        if e.scope.starts_with("project:") {
            by_project.entry(e.scope.as_str()).or_default().push(e);
        }
    }

    for project_entries in by_project.values() {
        // Only the projects whose review->done transition owns a merge can
        // double-merge — everywhere else `zen pr-merge` is the legitimate
        // finalize, not a deprecation. Conservative gate.
        if !project_review_done_merges(project_entries) {
            continue;
        }
        for entry in project_entries {
            if !entry.exists {
                continue;
            }
            let is_zenmode = entry.logical_id.ends_with(".zenmode");
            let is_orchestrator_instructions = entry
                .logical_id
                .ends_with(".agent.orchestrator.instructions");
            if !(is_zenmode || is_orchestrator_instructions) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&entry.canonical_path) else {
                continue;
            };
            if let Some(line) = deprecated_pr_merge_finalize_line(&text) {
                out.push(finding(
                    entry,
                    Classification::NeedsJudgment,
                    "ZEN_PR_MERGE_DOUBLE_MERGE",
                    "the review->done finalize runs `shelbi zen pr-merge` and then moves the task \
                     to `done`, but this project's `review -> done` transition already merges — \
                     running both double-merges the branch and strands the card in `review`",
                    "Drop `shelbi zen pr-merge` from the review->done finalize: gate on green CI \
                     with `shelbi zen ci-watch`, then finalize by moving the card (`shelbi task \
                     move <task> --to done`) and let the workflow's `review -> done` transition \
                     own the single merge. Keep `zen pr-merge` only for the Release flow (external \
                     version-bump / Homebrew-tap PRs, which no review->done transition governs).",
                    Location { line, column: 1 },
                ));
            }
        }
    }
}

/// Cross-surface sniff: a Rust project whose developer `instructions.md`
/// doesn't tell the worker to run the MSRV check when `Cargo.lock` changes.
///
/// Rust-gated so a non-Rust project's generic dev prose is never flagged, and
/// the gate is hermetic (derived from the project's own surfaces, not a project
/// load or a repo stat): a project counts as a Rust track when any of its
/// registration- or workflow-level `zen.checks.local` lists runs a `cargo`
/// command — the same signal [`sniff_zen_checks_msrv`] uses, so the two agree
/// on what "Rust track" means.
///
/// Routed to [`Classification::NeedsJudgment`]: the dev prose is
/// user-customizable, so the orchestrator merges the reminder into its own copy.
fn sniff_dev_msrv_guidance(entries: &[InventoryEntry], out: &mut Vec<UpgradeFinding>) {
    let mut by_project: std::collections::BTreeMap<&str, Vec<&InventoryEntry>> =
        std::collections::BTreeMap::new();
    for e in entries {
        if e.scope.starts_with("project:") {
            by_project.entry(e.scope.as_str()).or_default().push(e);
        }
    }

    for project_entries in by_project.values() {
        if !project_is_rust_track(project_entries) {
            continue;
        }
        for entry in project_entries {
            if !entry.exists || !entry.logical_id.ends_with(".agent.developer.instructions") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&entry.canonical_path) else {
                continue;
            };
            let lower = text.to_ascii_lowercase();
            if DEV_MSRV_MARKERS.iter().any(|m| lower.contains(m)) {
                continue;
            }
            out.push(finding(
                entry,
                Classification::NeedsJudgment,
                "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING",
                "developer agent prose doesn't tell the worker to run the MSRV check when \
                 `Cargo.lock` changes — a lockfile bump that needs a newer Rust than the declared \
                 `rust-version` passes the local build and only fails in CI's `msrv` job after \
                 handoff",
                "Add guidance to the `Verifying your work` section: when a change touches \
                 `Cargo.lock`, read `rust-version` from `Cargo.toml` and run `cargo +<that \
                 version> check --workspace --all-targets --locked` before handoff (it builds on \
                 the declared MSRV, mirroring CI) — mirror the shipped default template. Don't \
                 point the worker at `shelbi msrv-check`; workspaces never run the `shelbi` \
                 binary.",
                Location { line: 1, column: 1 },
            ));
        }
    }
}

/// Whether a project is a Rust track, decided from its own `zen.checks.local`
/// surfaces (project registration + per-workflow overrides): true when any such
/// list runs a `cargo` command. Reads only the inventory's surface files, so it
/// stays hermetic (no project load / repo stat) and consistent with
/// [`sniff_zen_checks_msrv`]'s Rust signal.
fn project_is_rust_track(entries: &[&InventoryEntry]) -> bool {
    entries.iter().any(|e| {
        let is_reg = e.logical_id.ends_with(".registration")
            || e.logical_id.ends_with(".registration.shared")
            || e.logical_id.ends_with(".registration.local");
        let is_workflow = e.logical_id.contains(".workflow.");
        if !(is_reg || is_workflow) || !matches!(e.format, SurfaceFormat::Yaml) || !e.exists {
            return false;
        }
        let Ok(text) = std::fs::read_to_string(&e.canonical_path) else {
            return false;
        };
        zen_checks_runs_cargo(&text)
    })
}

/// Whether a config surface's top-level `zen.checks.local` runs a `cargo`
/// command. Shared by the Rust-track gate so the definition lives in one place.
fn zen_checks_runs_cargo(text: &str) -> bool {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return false;
    };
    let Some(local) = get(&value, "zen")
        .and_then(|z| get(z, "checks"))
        .and_then(|c| get(c, "local"))
        .and_then(Value::as_sequence)
    else {
        return false;
    };
    local
        .iter()
        .filter_map(Value::as_str)
        .any(|c| c.split_whitespace().next() == Some("cargo"))
}

/// True when any of `project`'s workflows declares a transition from a
/// **handoff**-category status to a **done**-category status whose actions
/// include `merge` — the "review -> done transition already merges" precondition
/// for the double-merge hazard. Status categories are resolved from the
/// project's `statuses.yaml`; when it's absent the built-in default ids
/// (`review` = handoff, `done` = done) are the fallback so a stock project still
/// gates correctly.
fn project_review_done_merges(entries: &[&InventoryEntry]) -> bool {
    let statuses = entries
        .iter()
        .find(|e| e.logical_id.ends_with(".statuses") && e.exists)
        .and_then(|e| std::fs::read_to_string(&e.canonical_path).ok())
        .and_then(|t| ProjectStatuses::from_yaml_str(&t).ok());

    let category_of = |id: &str| -> Option<StatusCategory> {
        if let Some(s) = statuses.as_ref().and_then(|s| s.get(id)) {
            return Some(s.category);
        }
        match id {
            "done" => Some(StatusCategory::Done),
            "review" => Some(StatusCategory::Handoff),
            _ => None,
        }
    };

    for entry in entries {
        if !entry.logical_id.contains(".workflow.") || !entry.exists {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&entry.canonical_path) else {
            continue;
        };
        let Ok(value) = yaml_serde::from_str::<Value>(&text) else {
            continue;
        };
        let Some(transitions) = get(&value, "transitions").and_then(Value::as_sequence) else {
            continue;
        };
        for t in transitions {
            let has_merge = get(t, "actions")
                .and_then(Value::as_sequence)
                .is_some_and(|a| a.iter().any(|v| v.as_str() == Some("merge")));
            if !has_merge {
                continue;
            }
            let (Some(from), Some(to)) = (
                get(t, "from").and_then(Value::as_str),
                get(t, "to").and_then(Value::as_str),
            ) else {
                continue;
            };
            if category_of(from) == Some(StatusCategory::Handoff)
                && category_of(to) == Some(StatusCategory::Done)
            {
                return true;
            }
        }
    }
    false
}

/// The 1-based line of the first `zen pr-merge` finalize *step* in `text`, or
/// `None` if the prose is already on the corrected gate-then-transition policy.
///
/// Conservative content-sniff — a line is a deprecated finalize step only when
/// **all** hold:
/// * it mentions `zen pr-merge` (a casual mention of the bare `pr-merge`
///   sub-command in a slash-separated pipeline like `ci-watch → pr-merge` is not
///   matched — only the qualified `zen pr-merge` command);
/// * it is **not** in a `Release`-flow section (that `zen pr-merge` is legitimate
///   and stays);
/// * it is **not** a negation/warning (the corrected prose says "you do NOT run
///   `zen pr-merge`" / "running it double-merges", which mention the command only
///   to forbid it);
/// * it reads as an **imperative** to run the command (the mention line, or one
///   of the two preceding non-Release lines, carries a run verb) — this excludes
///   the CLI-reference block that merely lists `pr-merge` as an available
///   primitive.
///
/// The whole document must also, outside any Release section, instruct moving a
/// task to `done` — the "…then move to `done`" half of the deprecated finalize.
/// Both guards together separate the deprecated finalize from the corrected
/// prose, the Release flow, and a bare command listing.
fn deprecated_pr_merge_finalize_line(text: &str) -> Option<usize> {
    let lines: Vec<&str> = text.lines().collect();
    // Precompute, per line: whether it sits inside a `Release` heading's section,
    // and a normalized-lowercase form with markdown emphasis (`*`) and code
    // backticks stripped — so `do **not** run \`shelbi zen pr-merge\`` still reads
    // as the "do not run" negation and the bare command text, despite the markup
    // and despite soft-wrapping that can split the command across lines.
    let mut in_release = false;
    let mut release_flags = Vec::with_capacity(lines.len());
    let mut lowers = Vec::with_capacity(lines.len());
    for line in &lines {
        let trimmed = line.trim_start();
        if trimmed.starts_with('#') {
            let heading = trimmed.trim_start_matches('#').to_ascii_lowercase();
            in_release = heading.contains("release");
        }
        release_flags.push(in_release);
        lowers.push(line.to_ascii_lowercase().replace(['*', '`'], ""));
    }

    let has_move_to_done = (0..lines.len())
        .any(|i| !release_flags[i] && mentions_move_to_done(&lowers[i]));
    if !has_move_to_done {
        return None;
    }

    let join_window = |range: std::ops::RangeInclusive<usize>| -> String {
        // Collapse all whitespace (including each line's indentation) to single
        // spaces so a marker like "do not run" still matches when the negation
        // and the command wrap across two indented lines.
        range
            .filter(|&j| j < lines.len() && !release_flags[j])
            .flat_map(|j| lowers[j].split_whitespace())
            .collect::<Vec<_>>()
            .join(" ")
    };

    for i in 0..lines.len() {
        if release_flags[i] || !lowers[i].contains("zen pr-merge") {
            continue;
        }
        // A negation/warning mention (the corrected prose) is never a step. The
        // warning framing can wrap either side of the command — "owns the merge —
        // do not run \n`zen pr-merge`" before it, "Running `zen pr-merge` first
        // \ndouble-merges" after it — so scan two lines each way.
        if is_negated_pr_merge(&join_window(i.saturating_sub(2)..=i + 2)) {
            continue;
        }
        // Only an imperative "run" mention is the deprecated finalize step; a bare
        // CLI-reference listing has no run verb in its (backward) window. Look
        // back, not forward, so an unrelated later "run scan" can't promote a
        // reference mention into a false step.
        if mentions_run_verb(&join_window(i.saturating_sub(2)..=i)) {
            return Some(i + 1);
        }
    }
    None
}

/// A line that instructs moving a task/card to the `done` status — the finalize
/// half of the deprecated flow (and the whole of the corrected one).
fn mentions_move_to_done(lower: &str) -> bool {
    lower.contains("--to done")
        || (lower.contains("move") && lower.contains("done"))
}

/// A line carrying a run verb, marking a `zen pr-merge` mention as an imperative
/// step rather than a reference listing.
fn mentions_run_verb(lower: &str) -> bool {
    lower.contains("run") || lower.contains("if green")
}

/// A `zen pr-merge` mention that *forbids* or *warns against* the command rather
/// than instructing it — the corrected prose ("you do NOT run `zen pr-merge`",
/// "running it double-merges", "the transition owns the merge").
fn is_negated_pr_merge(lower: &str) -> bool {
    const MARKERS: &[&str] = &[
        "do not run",
        "don't run",
        "not run",
        "double-merge",
        "double merge",
        "owns the merge",
        "instead of",
        "no longer",
        "must not",
    ];
    MARKERS.iter().any(|m| lower.contains(m))
}

// ---------------------------------------------------------------------------
// Helpers

fn finding(
    entry: &InventoryEntry,
    classification: Classification,
    code: &str,
    message: &str,
    proposed_fix: &str,
    location: Location,
) -> UpgradeFinding {
    let rationale = match classification {
        Classification::NeedsJudgment => needs_judgment_rationale(code).to_string(),
        Classification::AutoHeal => String::new(),
    };
    UpgradeFinding {
        id: finding_id(&entry.scope, &entry.logical_id, code, message, proposed_fix),
        logical_id: entry.logical_id.clone(),
        scope: entry.scope.clone(),
        file: entry.canonical_path.clone(),
        location,
        classification,
        code: code.to_string(),
        message: message.to_string(),
        proposed_fix: proposed_fix.to_string(),
        rationale,
    }
}

/// A stable, content-derived id for a finding. It hashes the identifying tuple
/// — scope, surface, code, and the specific message/fix (which embed the exact
/// key/name the finding is about) — so the *same* unresolved finding hashes to
/// the *same* id on every boot (the channel never accumulates duplicates), while
/// two distinct findings never collide. FNV-1a keeps it dependency-free and
/// deterministic across runs of the same binary.
fn finding_id(scope: &str, logical_id: &str, code: &str, message: &str, proposed_fix: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for part in [scope, "\x1f", logical_id, "\x1f", code, "\x1f", message, "\x1f", proposed_fix] {
        for b in part.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    format!("cfg-{h:016x}")
}

/// Why a needs-judgment finding of `code` can't self-heal — the reason handed to
/// the orchestrator (and through it, the user) alongside the proposed fix. When
/// a code has no specific entry, a generic "ambiguous / potentially lossy" note
/// is used so nothing surfaces without a rationale.
fn needs_judgment_rationale(code: &str) -> &'static str {
    match code {
        "PROJECT_UNKNOWN_KEY" => {
            "An unrecognized key could be a typo, a stale field, or data you still \
             want — dropping or renaming it mechanically risks losing intent."
        }
        "PROJECT_NAME_LOOKS_LIKE_ID" => {
            "Whether this is the human label to keep or an intended rename of the \
             project id can't be inferred — the two have opposite effects."
        }
        "PROJECT_DISPLAY_NAME_DEPRECATED" => {
            "`display_name:` and `name:` disagree and `name:` isn't the old id, so \
             which one is the real label is a choice only you can make."
        }
        "PROJECT_REMOVED_KEY" => {
            "This removed key still holds data; dropping it could discard something \
             you meant to keep, so it needs confirmation rather than a silent drop."
        }
        "ZEN_DANGER_PATHS_CONFLICT" => {
            "`extend:` adds to the built-in danger paths; `override:` replaces them. \
             Setting both is contradictory, and resolving it depends on whether you \
             meant to keep or drop the defaults — a security-relevant choice."
        }
        "WORKFLOW_TERMINAL_EDGE_ACTIONS" => {
            "These commands were written when a hand move or an Accept never ran them. Whether \
             a deploy or teardown should now run when a card is accepted or canceled is the \
             project's decision, and running one it didn't expect can't be undone."
        }
        "WORKFLOW_OWNER_AGENT_CONFLICT" => {
            "A legacy named `owner:` conflicts with an explicit `agent:`; which agent \
             should own the status is a decision, not a mechanical rewrite."
        }
        WORKFLOW_PRODUCES_UNDECLARED_CODE => {
            "Saying `produces: result` changes when a handoff is accepted, and only you know \
             whether these issues are meant to hand off a result or the workflow is missing \
             its git actions."
        }
        WORKFLOW_TRANSITIONS_MISSING_CODE => {
            "Which edges should push, open a PR and merge (or whether the workflow hands off \
             a result and needs none of them) depends on how you use it, and each answer \
             changes what a handoff does."
        }
        "REVIEW_INSTRUCTIONS_SERVER_CENTRIC" => {
            "These are prose instructions a project may have forked and customized, so \
             the medium-agnostic wording can't be merged in mechanically without risking \
             local edits — the orchestrator refreshes its own copy instead."
        }
        "REVIEW_INSTRUCTIONS_MARKER_PATH_CLAUDE" => {
            "These are prose instructions a project may have forked and customized, so the \
             review-loaded marker path can't be swapped mechanically without risking local \
             edits — the orchestrator updates its own copy instead."
        }
        "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH" => {
            "These are prose instructions a project may have forked and customized, so the \
             commit-and-push guidance can't be merged in mechanically without risking local \
             edits — the orchestrator refreshes its own copy instead."
        }
        "DEV_INSTRUCTIONS_FRESH_PRIMARY_MISSING" => {
            "These are prose instructions a project may have forked and customized, so the \
             fresh-primary base discipline can't be merged in mechanically without risking \
             local edits — the orchestrator refreshes its own copy instead."
        }
        "DEV_INSTRUCTIONS_DIFF_COMMENT_REPLY_MISSING" => {
            "These are prose instructions a project may have forked and customized, so the \
             review-comment guidance can't be merged in mechanically without risking local \
             edits — the orchestrator refreshes its own copy instead."
        }
        "AGENT_INSTRUCTIONS_PR_BODY_PATH_MISSING" => {
            "These are prose instructions a project may have written or customized itself, so \
             the PR body path can't be merged in mechanically without risking local edits — the \
             orchestrator updates its own copy instead."
        }
        "SHARED_PREAMBLE_HUB_SAFETY_MISSING" => {
            "The shared preamble is prose the project wrote itself, so the hub-safety \
             rules can't be merged in mechanically without risking its own content — the \
             orchestrator adds the section to its copy instead."
        }
        SHARED_PREAMBLE_DOCS_LINKS_MISSING_EDITED => {
            "The project words its docs section its own way, so the rule for links and images can't \
             be merged in mechanically without risking its own content — the orchestrator adds it to \
             its copy instead."
        }
        SHARED_PREAMBLE_SIMULATORS_IOS_ONLY_EDITED => {
            "The project words its guidance on simulators its own way, so Android can't be merged in \
             mechanically without risking its own content — the orchestrator adds it to its copy instead."
        }
        SHARED_PREAMBLE_DOCS_ATTACH_MISSING_EDITED => {
            "The project words its guidance on images in the docs its own way, so the command that adds \
             one can't be merged in mechanically without risking its own content — the orchestrator adds \
             it to its copy instead."
        }
        "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING" => {
            "These are prose instructions a project may have forked and customized, so the \
             MSRV-check reminder can't be merged in mechanically without risking local edits — \
             the orchestrator refreshes its own copy instead."
        }
        "ZEN_CHECKS_MSRV_MISSING" => {
            "The check list is user-customizable, and a mechanical YAML rewrite would \
             re-serialize the file and drop its comments — so the orchestrator adds the \
             `shelbi msrv-check` entry to its own copy instead of a lossy auto-heal."
        }
        "DISK_CONFIG_MISSING" => {
            "The defaults already protect the hub (20 GiB cap and threshold apply without the \
             block), so this is a discoverability nudge, not a fix — and inserting the block \
             means a lossy re-serialize or a placement judgment, so the orchestrator adds it to \
             its own copy rather than an auto-heal."
        }
        "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE" => {
            "These are prose instructions a project may have forked and customized, so the \
             human-authorized-rebase exception can't be merged in mechanically without risking \
             local edits — the orchestrator refreshes its own copy instead."
        }
        "ZEN_PR_MERGE_DOUBLE_MERGE" => {
            "The merge/finalize prose is free-form and user-customizable, so the corrected \
             gate-then-transition policy can't be applied by a mechanical rewrite without \
             risking loss of local edits — the orchestrator repairs its own copy with judgment, \
             preserving customizations."
        }
        "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING" => {
            "Your orchestrator instructions are customized, so the review-slot \
             exclusion can't be patched in mechanically without risking your edits — \
             refresh the `Free-workspace selection` section by hand to match the \
             shipped default."
        }
        ORCH_CODEX_BATCH_DRAIN_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             Codex batch wording can't be rewritten mechanically without risking local edits; \
             the orchestrator refreshes its own copy instead."
        }
        ORCH_REVIEW_SERVE_SETUP_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             website-serving step can't be merged in mechanically without risking local edits; \
             the orchestrator adds it to its own copy instead."
        }
        ORCH_JOB_LOG_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             `shelbi job log` guidance can't be merged in mechanically without risking local \
             edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_DIALOG_KEYS_CODE | ORCH_AUTO_MODE_SETUP_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             dialog reaction rule can't be merged in mechanically without risking local edits; \
             the orchestrator refreshes its own copy instead."
        }
        ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE => {
            "The first-boot section was renamed or rewritten, so there is no shipped heading to \
             insert the agent instruction files step before, and placing it is a judgment call; \
             the orchestrator adds the step to its own copy instead."
        }
        ORCH_FIRST_BOOT_ICON_EDITED_CODE => {
            "The first-boot section was renamed or rewritten, so there is no shipped heading to \
             insert the project icon step before, and placing it is a judgment call; the \
             orchestrator adds the step to its own copy instead."
        }
        ORCH_RESTARTS_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             wording about restarts and the handoff can't be merged in mechanically without \
             risking local edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_WORKER_JOBS_CODE => {
            "These are prose instructions a project may have forked and customized, so the \
             note that workers' jobs report to them can't be merged in mechanically without \
             risking local edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_CHANGELOG_ATTACHMENTS_CODE => {
            "The `## Changelog` section is prose a project is meant to edit (its policy is \
             user-owned), so the attachment guidance can't be merged in mechanically without \
             risking local edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_CHANGELOG_RELEASES_CODE => {
            "The `## Changelog` section is prose a project is meant to edit (its policy is \
             user-owned), so the release-marker guidance can't be merged in mechanically without \
             risking local edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_CHANGELOG_SETUP_CODE => {
            "The `## Changelog` section is prose a project is meant to edit (its policy is \
             user-owned), so the note on changelogs that aren't set up can't be merged in \
             mechanically without risking local edits; the orchestrator refreshes its own copy \
             instead."
        }
        ORCH_BOARD_RULES_CODE => {
            "These are prose instructions a project may have forked and customized (the \
             new-work rule, the reaction rules and the command reference), so the board-rules \
             guidance can't be merged in mechanically without risking local edits; the \
             orchestrator refreshes its own copy instead."
        }
        ORCH_RESULT_ISSUES_CODE => {
            "These are prose instructions a project may have forked and customized (the \
             reaction rules, the missed-marker rules, the command reference and the Zen \
             reaction rule), and they decide when a handoff is accepted, so the result-issue \
             rules can't be merged in mechanically without risking local edits; the \
             orchestrator refreshes its own copy instead."
        }
        ORCH_RESULT_COMMENT_ABANDONED_CODE => {
            "The rule sits among reaction rules a project may have forked and customized, so it \
             can't be merged in mechanically without risking local edits; the orchestrator \
             updates its own copy instead."
        }
        ORCH_PROJECT_KINDS_EDITED_CODE => {
            "The project already has its own words on working without Git, which the shipped \
             section could contradict, so it isn't appended; the orchestrator reconciles the two \
             in its own copy instead."
        }
        review_gate::ORCH_CODE => {
            "These are prose instructions a project may have forked and customized, and the \
             review-workspace gate is spread over several rules that decide who accepts a \
             handoff, so it can't be taken out mechanically without risking local edits; the \
             orchestrator refreshes its own copy instead."
        }
        review_gate::ZEN_CODE => {
            "`zenmode.md` is the project's own Zen policy, and dropping the review-workspace \
             gate changes what Zen merges on its own, so it can't be edited mechanically without \
             risking local edits; the orchestrator refreshes its own copy instead."
        }
        ZEN_RESULT_ISSUES_CODE => {
            "`zenmode.md` is the project's own Zen policy, and the result path changes what \
             Zen accepts on its own, so it can't be merged in mechanically without risking \
             local edits; the orchestrator refreshes its own copy instead."
        }
        ORCH_LOCAL_ISSUES_CODE => {
            "These are prose instructions a project may have forked and customized (the \
             new-work rule, the ownership paragraph, the command reference and `zenmode.md`), so \
             the local-issue guidance can't be merged in mechanically without risking local \
             edits; the orchestrator refreshes its own copy instead."
        }
        ZEN_CARVEOUTS_JUDGMENT_CODE => {
            "The new-work rule and the `What you don't do` list were edited, so the Zen-off / \
             Zen-on wording can't be swapped in mechanically without risking those edits; the \
             orchestrator refreshes its own copy instead, keeping the customizations."
        }
        ORCH_JOB_ESTIMATE_CODE => {
            "These are prose instructions a project may have forked and customized, so the job \
             estimate guidance and the job `overdue` reaction rule can't be merged in \
             mechanically without risking local edits; the orchestrator refreshes its own copy \
             instead."
        }
        "INSTRUCTIONS_TASK_COMMAND_RENAMED" => {
            "These are prose instructions a project may have forked and customized, so the \
             `shelbi task` -> `shelbi issue` command rename can't be applied by a blind \
             find-replace without risking local edits (and without clobbering the still-valid \
             `tasks/` path, `task=` event field, and `task`/`subtask` workflow names) — the \
             orchestrator refreshes its own copy with judgment."
        }
        "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING" => {
            "The PR-flow finalize prose is free-form and user-customizable, so the \
             `--match-published-head-commit` guidance can't be merged in mechanically without \
             risking loss of local edits — the orchestrator repairs its own copy with judgment, \
             preserving customizations."
        }
        "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING" => {
            "The heartbeat-event prose is free-form and user-customizable, so the review-slot \
             exclusion in the `idle_workspaces` definition can't be merged in mechanically without \
             risking loss of local edits — the orchestrator repairs its own copy with judgment, \
             preserving customizations."
        }
        "ZEN_ASSIGNEE_SCOPE_MISSING" => {
            "The Zen scan prose is free-form and user-customizable, so the external-tracker \
             assignee-scope note can't be merged in mechanically without risking loss of local \
             edits — the orchestrator repairs its own copy with judgment, preserving \
             customizations."
        }
        "WORKSPACE_SETTINGS_HOOK_STALE" => {
            "This is a live workspace worktree file that also holds your own settings \
             (e.g. a `permissions` block), so a config-upgrade rewrite could clobber \
             them — the deploy-time self-heal repairs only Shelbi's hook entries on \
             the workspace's next dispatch, preserving your keys, so this is reported \
             rather than auto-applied."
        }
        "INSTRUCTIONS_TMUX_COMMAND_EDITED" => {
            "The tmux passage has been edited away from any shipped wording, so the \
             session-backend rewrite can't be applied mechanically without risking your edits \
             — the orchestrator refreshes its own copy with judgment, preserving customizations."
        }
        "ZEN_MERGE_REASON_FORMAT_STALE" => {
            "The merge-finalize prose is free-form and user-customizable, so switching the \
             zen-merge reason to the canonical `orchestrator:zen-merge pr=<n>` form can't be \
             applied by a blind find-replace without risking local edits — the orchestrator \
             repairs its own copy with judgment, preserving customizations."
        }
        _ => "This form is ambiguous or potentially lossy, so a human should confirm the fix.",
    }
}

/// True when `needle` occurs in `haystack` at least once *not* immediately
/// preceded by a backslash. Lets the settings sniffer tell an unquoted hook
/// command (`"$CLAUDE_PROJECT_DIR/...`) from the already-shell-quoted form
/// (`\"$CLAUDE_PROJECT_DIR/...`), matching the quote heal's idempotency.
fn contains_unescaped(haystack: &str, needle: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut from = 0;
    while let Some(rel) = haystack[from..].find(needle) {
        let idx = from + rel;
        if idx == 0 || bytes[idx - 1] != b'\\' {
            return true;
        }
        from = idx + 1;
    }
    false
}

/// Mapping lookup by string key on a [`Value`], returning the child value.
pub(crate) fn get<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_mapping()?.get(Value::String(key.to_string()))
}

/// A value that carries no real data: null, empty map, empty sequence, or a
/// `false` flag. Used to tell an inert removed-key default (safe drop) from one
/// that still holds user data (needs judgment).
pub(crate) fn is_inert(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Sequence(s) => s.is_empty(),
        Value::Mapping(m) => m.is_empty(),
        _ => false,
    }
}

/// Human-readable render of a report, mirroring `config lint`'s format so the
/// `config upgrade` CLI reads familiarly.
pub fn render_human(report: &UpgradeReport) -> String {
    let mut out = String::new();
    for f in &report.findings {
        out.push_str(&format!(
            "{}:{}:{}: {}[{}] {} ({})\n",
            f.file.display(),
            f.location.line,
            f.location.column,
            f.classification.as_str(),
            f.code,
            f.message,
            f.logical_id,
        ));
        out.push_str(&format!("  fix: {}\n", f.proposed_fix));
    }
    if report.is_empty() {
        out.push_str("configuration up to date: 0 findings\n");
    } else {
        out.push_str(&format!(
            "{} auto-heal, {} needs-judgment\n",
            report.auto_heal_count(),
            report.needs_judgment_count()
        ));
    }
    out
}

/// Human render of the needs-judgment channel: one block per finding with the
/// stable `id` (for `--apply-finding`), surface + location, legacy form, proposed
/// fix, and the rationale. Mirrors the shape the orchestrator surfaces to the
/// user. `report` should already be a needs-judgment projection.
pub fn render_needs_judgment(report: &UpgradeReport) -> String {
    if report.findings.is_empty() {
        return "no needs-judgment config findings: nothing to resolve\n".to_string();
    }
    let mut out = String::new();
    for f in &report.findings {
        out.push_str(&format!(
            "[{}] {} ({})\n",
            f.id,
            f.code,
            scope_label(&f.scope),
        ));
        out.push_str(&format!(
            "  where: {}:{}:{}\n",
            f.file.display(),
            f.location.line,
            f.location.column,
        ));
        out.push_str(&format!("  legacy form: {}\n", f.message));
        out.push_str(&format!("  proposed fix: {}\n", f.proposed_fix));
        out.push_str(&format!("  why it needs judgment: {}\n", f.rationale));
    }
    out.push_str(&format!(
        "{} needs-judgment finding(s) — apply one you've approved with \
         `shelbi config upgrade --apply-finding <id>`\n",
        report.findings.len()
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::{EnvGuard, ENV_LOCK};

    fn entry(id: &str, scope: &str, format: SurfaceFormat) -> InventoryEntry {
        InventoryEntry {
            logical_id: id.to_string(),
            scope: scope.to_string(),
            canonical_path: PathBuf::from("/tmp/config.yaml"),
            candidate_path: PathBuf::from("config.yaml"),
            format,
            exists: true,
            lifecycle_owned: false,
        }
    }

    fn reg_entry() -> InventoryEntry {
        entry(
            "project.demo.registration",
            "project:demo",
            SurfaceFormat::Yaml,
        )
    }

    fn project_findings(text: &str) -> Vec<UpgradeFinding> {
        let mut out = Vec::new();
        sniff_project_registration("demo", &reg_entry(), text, &mut out);
        out
    }

    fn find<'a>(fs: &'a [UpgradeFinding], code: &str) -> Option<&'a UpgradeFinding> {
        fs.iter().find(|f| f.code == code)
    }

    fn codes(fs: &[UpgradeFinding]) -> Vec<&str> {
        fs.iter().map(|f| f.code.as_str()).collect()
    }

    // ---- project registration -------------------------------------------

    #[test]
    fn display_name_without_name_is_auto_heal() {
        let fs = project_findings("display_name: My Demo\n");
        let f = find(&fs, "PROJECT_DISPLAY_NAME_DEPRECATED").expect("finding");
        assert_eq!(f.classification, Classification::AutoHeal);
    }

    #[test]
    fn display_name_disagreeing_with_name_and_stem_is_needs_judgment() {
        // `name:` (relabel) differs from BOTH the label and the stem `demo`.
        let fs = project_findings("name: Renamed Thing\ndisplay_name: Different Label\n");
        let f = find(&fs, "PROJECT_DISPLAY_NAME_DEPRECATED").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
    }

    #[test]
    fn display_name_with_name_equal_to_stem_is_auto_heal() {
        // The common legacy shape: `name:` was the old id (== filename stem),
        // `display_name:` the real label. Deterministic migration -> auto-heal.
        let fs = project_findings("name: demo\ndisplay_name: My Demo\n");
        let f = find(&fs, "PROJECT_DISPLAY_NAME_DEPRECATED").expect("finding");
        assert_eq!(f.classification, Classification::AutoHeal);
    }

    #[test]
    fn display_name_equal_to_name_is_auto_heal() {
        let fs = project_findings("name: Same\ndisplay_name: Same\n");
        let f = find(&fs, "PROJECT_DISPLAY_NAME_DEPRECATED").expect("finding");
        assert_eq!(f.classification, Classification::AutoHeal);
    }

    // ---- workspace_permissions_mode -------------------------------------

    #[test]
    fn implicit_auto_permission_ceiling_needs_judgment() {
        let fs = project_findings("name: demo\nworkspace_permissions_mode: auto\n");
        let f = find(&fs, "PROJECT_WORKSPACE_PERMISSIONS_MODE_IMPLICIT_AUTO").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
    }

    #[test]
    fn magic_default_permission_ceiling_needs_judgment() {
        let fs = project_findings("name: demo\nworkspace_permissions_mode: default\n");
        let f = find(&fs, "PROJECT_WORKSPACE_PERMISSIONS_MODE_MAGIC_DEFAULT").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
    }

    #[test]
    fn deliberate_permission_ceiling_is_left_alone() {
        // A concrete, tighter ceiling is a real choice — never flagged.
        for mode in ["acceptEdits", "bypassPermissions", "plan"] {
            let fs = project_findings(&format!("name: demo\nworkspace_permissions_mode: {mode}\n"));
            assert!(
                !codes(&fs)
                    .iter()
                    .any(|c| c.starts_with("PROJECT_WORKSPACE_PERMISSIONS_MODE")),
                "mode `{mode}` must not be flagged: {:?}",
                codes(&fs)
            );
        }
    }

    // ---- agent manifest permissions_mode --------------------------------

    fn manifest_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.adversarial.manifest",
            "project:demo",
            SurfaceFormat::Yaml,
        )
    }

    #[test]
    fn agent_manifest_read_only_needs_judgment() {
        let mut out = Vec::new();
        sniff_agent_manifest(
            &manifest_entry(),
            "name: adversarial\npreferred_runner: claude\npermissions_mode: read-only\n",
            &mut out,
        );
        let f = find(&out, "AGENT_PERMISSIONS_MODE_READ_ONLY").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
    }

    #[test]
    fn agent_manifest_commented_or_other_mode_is_clean() {
        // A commented-out key never parses as active → no finding.
        let mut out = Vec::new();
        sniff_agent_manifest(
            &manifest_entry(),
            "name: review\npreferred_runner: claude\n# permissions_mode: read-only\n",
            &mut out,
        );
        assert!(out.is_empty(), "commented key must not fire: {out:?}");

        // A concrete non-read-only posture is not this deprecation.
        let mut out = Vec::new();
        sniff_agent_manifest(
            &manifest_entry(),
            "name: dev\npermissions_mode: acceptEdits\n",
            &mut out,
        );
        assert!(out.is_empty(), "acceptEdits must not fire: {out:?}");
    }

    #[test]
    fn wiki_key_is_auto_heal_unless_docs_is_there_too() {
        let fs = project_findings("wiki:\n  source: branch\n  sync: auto\n");
        assert_eq!(find(&fs, PROJECT_WIKI_KEY_CODE).unwrap().classification, Classification::AutoHeal);
        assert!(find(&fs, "PROJECT_UNKNOWN_KEY").is_none(), "{fs:?}");
        let both = project_findings("wiki:\n  source: branch\ndocs:\n  source: folder\n");
        assert!(find(&both, PROJECT_WIKI_KEY_CODE).is_none(), "{both:?}");
        assert_eq!(find(&both, PROJECT_WIKI_KEY_BOTH_CODE).unwrap().classification, Classification::NeedsJudgment);
        assert!(project_findings("docs:\n  source: branch\n").is_empty());
    }

    #[test]
    fn workers_key_is_auto_heal() {
        let fs = project_findings("workers:\n- name: w1\n  machine: hub\n");
        assert_eq!(
            find(&fs, "PROJECT_WORKERS_KEY_DEPRECATED").unwrap().classification,
            Classification::AutoHeal
        );
    }

    #[test]
    fn removed_key_inert_is_auto_heal_but_with_data_is_needs_judgment() {
        let inert = project_findings("contextstore_sync: false\n");
        assert_eq!(
            find(&inert, "PROJECT_REMOVED_KEY").unwrap().classification,
            Classification::AutoHeal
        );
        let with_data = project_findings("review:\n  reviewers: [a, b]\n");
        assert_eq!(
            find(&with_data, "PROJECT_REMOVED_KEY").unwrap().classification,
            Classification::NeedsJudgment
        );
    }

    #[test]
    fn unknown_top_level_key_is_needs_judgment() {
        let fs = project_findings("mystery_field: 3\n");
        assert_eq!(
            find(&fs, "PROJECT_UNKNOWN_KEY").unwrap().classification,
            Classification::NeedsJudgment
        );
    }

    #[test]
    fn name_that_looks_like_an_id_is_needs_judgment() {
        // A slug-shaped name differing from the file stem `demo`.
        let fs = project_findings("name: other-slug\n");
        assert_eq!(
            find(&fs, "PROJECT_NAME_LOOKS_LIKE_ID").unwrap().classification,
            Classification::NeedsJudgment
        );
        // A free-form label (spaces/caps) is not mistaken for an id.
        let label = project_findings("name: My Nice Project\n");
        assert!(find(&label, "PROJECT_NAME_LOOKS_LIKE_ID").is_none());
    }

    #[test]
    fn workspace_runner_and_role_are_auto_heal() {
        let fs = project_findings(
            "workspaces:\n- name: w1\n  machine: hub\n  runner: claude\n  role: Review\n",
        );
        assert_eq!(
            find(&fs, "WORKSPACE_RUNNER_REMOVED").unwrap().classification,
            Classification::AutoHeal
        );
        assert_eq!(
            find(&fs, "WORKSPACE_ROLE_DEPRECATED").unwrap().classification,
            Classification::AutoHeal
        );
    }

    #[test]
    fn tag_shorthands_on_workspace_and_machine_are_auto_heal() {
        let scalar = project_findings("workspaces:\n- name: w1\n  machine: hub\n  tag: review\n");
        assert!(find(&scalar, "TAG_SHORTHAND_DEPRECATED").is_some());
        let bare = project_findings("machines:\n- name: hub\n  kind: local\n  tags: review\n");
        assert_eq!(
            find(&bare, "TAG_SHORTHAND_DEPRECATED").unwrap().classification,
            Classification::AutoHeal
        );
        // A proper list is not flagged.
        let ok = project_findings("machines:\n- name: hub\n  kind: local\n  tags: [review]\n");
        assert!(find(&ok, "TAG_SHORTHAND_DEPRECATED").is_none());
    }

    #[test]
    fn zen_danger_paths_bare_seq_vs_conflict() {
        let bare = project_findings("zen:\n  danger_paths:\n  - .env\n");
        assert_eq!(
            find(&bare, "ZEN_DANGER_PATHS_BARE_SEQ").unwrap().classification,
            Classification::AutoHeal
        );
        let conflict =
            project_findings("zen:\n  danger_paths:\n    extend: [.env]\n    override: [x]\n");
        assert_eq!(
            find(&conflict, "ZEN_DANGER_PATHS_CONFLICT").unwrap().classification,
            Classification::NeedsJudgment
        );
        // The current single-key form is clean.
        let ok = project_findings("zen:\n  danger_paths:\n    extend: [.env]\n");
        assert!(codes(&ok).iter().all(|c| !c.starts_with("ZEN_DANGER")));
    }

    // ---- zen cargo-test --no-fail-fast ----------------------------------

    #[test]
    fn cargo_test_matcher_is_narrow() {
        assert!(cargo_test_without_no_fail_fast("cargo test --workspace"));
        assert!(cargo_test_without_no_fail_fast("cargo test"));
        assert!(cargo_test_without_no_fail_fast("cargo test --workspace -- --nocapture"));
        // Already fail-fast-proof, or a different subcommand/tool — never matched.
        assert!(!cargo_test_without_no_fail_fast("cargo test --workspace --no-fail-fast"));
        assert!(!cargo_test_without_no_fail_fast("cargo build --workspace"));
        assert!(!cargo_test_without_no_fail_fast("cargo nextest run"));
        assert!(!cargo_test_without_no_fail_fast("npm test"));
        assert!(!cargo_test_without_no_fail_fast(""));
    }

    #[test]
    fn insert_no_fail_fast_goes_after_the_test_token() {
        assert_eq!(
            insert_no_fail_fast("cargo test --workspace").unwrap(),
            "cargo test --no-fail-fast --workspace"
        );
        // Stays ahead of a `--` libtest separator and a shell continuation.
        assert_eq!(
            insert_no_fail_fast("cargo test --workspace -- --nocapture").unwrap(),
            "cargo test --no-fail-fast --workspace -- --nocapture"
        );
        assert_eq!(
            insert_no_fail_fast("cargo test --workspace && echo ok").unwrap(),
            "cargo test --no-fail-fast --workspace && echo ok"
        );
        assert!(insert_no_fail_fast("cargo build --workspace").is_none());
    }

    #[test]
    fn zen_cargo_test_without_no_fail_fast_is_auto_heal() {
        // The exact live-config shape: a build check (fine) plus a fail-fast
        // `cargo test` check (flagged).
        let fs = project_findings(
            "zen:\n  checks:\n    local:\n    - cargo build --workspace\n    - cargo test --workspace\n",
        );
        let f = find(&fs, "ZEN_CARGO_TEST_NO_FAIL_FAST").expect("finding");
        assert_eq!(f.classification, Classification::AutoHeal);
    }

    #[test]
    fn zen_cargo_test_with_no_fail_fast_is_clean() {
        let fs = project_findings(
            "zen:\n  checks:\n    local:\n    - cargo test --workspace --no-fail-fast\n",
        );
        assert!(find(&fs, "ZEN_CARGO_TEST_NO_FAIL_FAST").is_none());
    }

    #[test]
    fn workflow_zen_cargo_test_is_also_flagged() {
        // A per-workflow `zen:` override carrying a fail-fast cargo test.
        let e = entry(
            "project.demo.workflow.task",
            "project:demo",
            SurfaceFormat::Yaml,
        );
        let mut out = Vec::new();
        sniff_workflow(
            &e,
            "name: task\nstatuses: []\nzen:\n  checks:\n    local:\n    - cargo test --workspace\n",
            &mut out,
        );
        assert_eq!(
            find(&out, "ZEN_CARGO_TEST_NO_FAIL_FAST")
                .expect("finding")
                .classification,
            Classification::AutoHeal
        );
    }

    // ---- statuses --------------------------------------------------------

    #[test]
    fn legacy_status_id_is_auto_heal_but_wire_form_and_canonical_are_clean() {
        let e = entry("project.demo.statuses", "project:demo", SurfaceFormat::Yaml);
        let mut out = Vec::new();
        sniff_statuses(
            &e,
            "statuses:\n- id: wip\n  name: WIP\n  category: active\n",
            &mut out,
        );
        assert_eq!(
            find(&out, "STATUS_ID_LEGACY").unwrap().classification,
            Classification::AutoHeal
        );
        // `in_progress` is the legitimate on-disk wire form — not a deprecation.
        let mut wire = Vec::new();
        sniff_statuses(
            &e,
            "statuses:\n- id: in_progress\n  name: X\n  category: active\n",
            &mut wire,
        );
        assert!(find(&wire, "STATUS_ID_LEGACY").is_none());
        // Canonical kebab id is clean.
        let mut canonical = Vec::new();
        sniff_statuses(
            &e,
            "statuses:\n- id: in-progress\n  name: X\n  category: active\n",
            &mut canonical,
        );
        assert!(find(&canonical, "STATUS_ID_LEGACY").is_none());
    }

    // ---- workflow --------------------------------------------------------

    /// The two findings on what a workflow hands off: each on its own shape,
    /// neither once the file says, and neither on a workflow that names its
    /// git actions.
    #[test]
    fn a_workflow_that_leaves_its_handoff_to_be_guessed_needs_judgment() {
        let e = entry("project.demo.workflow.research", "project:demo", SurfaceFormat::Yaml);
        let sniff = |rest: &str| {
            let text = format!(
                "name: research\n{rest}statuses:\n- id: in-progress\n  owner: agent\n  agent: developer\n\
                 - id: review\n  owner: user\n- id: done\n  owner: user\n"
            );
            let mut out = Vec::new();
            sniff_workflow(&e, &text, &mut out);
            out
        };
        const BOOKKEEPING: &str = "transitions:\n- { from: review, to: done, actions: [delete_branch] }\n";
        const PUSHES: &str = "transitions:\n- { from: in-progress, to: review, actions: [push_branch] }\n";

        let inferred = sniff(BOOKKEEPING);
        assert_eq!(codes(&inferred), [WORKFLOW_PRODUCES_UNDECLARED_CODE]);
        let missing = sniff("");
        assert_eq!(codes(&missing), [WORKFLOW_TRANSITIONS_MISSING_CODE]);
        for f in inferred.iter().chain(&missing) {
            assert_eq!(f.classification, Classification::NeedsJudgment);
            assert!(f.message.contains("`research`"), "{}", f.message);
            assert!(f.proposed_fix.contains("`produces: result`"), "{}", f.proposed_fix);
            assert_eq!(f.rationale, needs_judgment_rationale(&f.code));
            assert_ne!(f.rationale, needs_judgment_rationale("no such code"), "{} says why", f.code);
        }

        assert!(sniff(PUSHES).is_empty(), "its actions say it");
        for said in ["produces: result\n", "produces: changes\n"] {
            assert!(sniff(said).is_empty(), "{said}");
            assert!(sniff(&format!("{said}{BOOKKEEPING}")).is_empty(), "{said}");
        }
    }

    #[test]
    fn shipped_workflows_leave_no_handoff_finding() {
        let e = entry("project.demo.workflow.task", "project:demo", SurfaceFormat::Yaml);
        for text in [
            shelbi_core::scaffold::task_workflow_yaml().unwrap(),
            shelbi_core::scaffold::subtask_workflow_yaml().unwrap(),
            shelbi_core::scaffold::research_workflow_yaml().unwrap(),
        ] {
            let mut out = Vec::new();
            sniff_workflow(&e, &text, &mut out);
            assert!(out.is_empty(), "{:?}", codes(&out));
        }
    }

    #[test]
    fn workflow_bare_owner_is_auto_heal_and_named_conflict_is_judgment() {
        let e = entry(
            "project.demo.workflow.task",
            "project:demo",
            SurfaceFormat::Yaml,
        );
        let mut bare = Vec::new();
        sniff_workflow(
            &e,
            "name: task\nstatuses:\n- id: in-progress\n  owner: agent\n",
            &mut bare,
        );
        assert_eq!(
            find(&bare, "WORKFLOW_BARE_OWNER").unwrap().classification,
            Classification::AutoHeal
        );
        let mut conflict = Vec::new();
        sniff_workflow(
            &e,
            "name: task\nstatuses:\n- id: review\n  owner: alice\n  agent: bob\n",
            &mut conflict,
        );
        assert_eq!(
            find(&conflict, "WORKFLOW_OWNER_AGENT_CONFLICT")
                .unwrap()
                .classification,
            Classification::NeedsJudgment
        );
    }

    #[test]
    fn workflow_terminal_edge_commands_without_merge_need_judgment() {
        let e = entry(
            "project.demo.workflow.deploy",
            "project:demo",
            SurfaceFormat::Yaml,
        );
        let yaml = "name: deploy\n\
                    statuses:\n\
                    - { id: in-progress, owner: agent, agent: developer }\n\
                    - { id: review, owner: user }\n\
                    - { id: done, owner: user }\n\
                    - { id: canceled, owner: user }\n\
                    transitions:\n\
                    - { from: in-progress, to: review, run: [./serve.sh] }\n\
                    - { from: review, to: done, run: [./deploy.sh] }\n\
                    - { from: review, to: canceled, actions: [close_pr, delete_branch] }\n";
        let mut out = Vec::new();
        sniff_workflow(&e, yaml, &mut out);
        let flagged: Vec<_> = out
            .iter()
            .filter(|f| f.code == WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE)
            .collect();
        // Only the deploy: `in-progress -> review` isn't terminal, and the
        // cancel edge has no commands.
        assert_eq!(flagged.len(), 1, "{out:#?}");
        assert_eq!(flagged[0].classification, Classification::NeedsJudgment);
        assert!(flagged[0].message.contains("`review -> done` edge runs `./deploy.sh`"));
        assert_eq!(flagged[0].location.line, 9);
        assert!(!flagged[0].rationale.is_empty());

        // A merge edge's commands already ran on Accept.
        let merged = yaml.replace(
            "{ from: review, to: done, run: [./deploy.sh] }",
            "{ from: review, to: done, actions: [merge], run: [./deploy.sh] }",
        );
        let mut out = Vec::new();
        sniff_workflow(&e, &merged, &mut out);
        assert!(find(&out, WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE).is_none(), "{out:#?}");

        // Confirmed.
        let confirmed = format!("# {TERMINAL_EDGE_CONFIRMED_MARKER}\n{yaml}");
        let mut out = Vec::new();
        sniff_workflow(&e, &confirmed, &mut out);
        assert!(find(&out, WORKFLOW_TERMINAL_EDGE_ACTIONS_CODE).is_none(), "{out:#?}");
    }

    #[test]
    fn workflow_named_default_is_auto_heal() {
        let e = entry(
            "project.demo.workflow.default",
            "project:demo",
            SurfaceFormat::Yaml,
        );
        let mut out = Vec::new();
        sniff_workflow(&e, "name: default\nstatuses: []\n", &mut out);
        assert_eq!(
            find(&out, "WORKFLOW_DEFAULT_NAME").unwrap().classification,
            Classification::AutoHeal
        );
    }

    // ---- global config.yaml keymap --------------------------------------

    #[test]
    fn legacy_keymap_zen_toggle_is_auto_heal() {
        let e = entry("global.preferences", "global", SurfaceFormat::Yaml);
        let mut out = Vec::new();
        sniff_user_config(&e, "keymap:\n  zen_toggle: ctrl-g\n", &mut out);
        assert_eq!(
            find(&out, "KEYMAP_ZEN_TOGGLE_LEGACY").unwrap().classification,
            Classification::AutoHeal
        );
    }

    // ---- settings JSON ---------------------------------------------------

    #[test]
    fn settings_hook_signatures_are_detected() {
        let e = entry(
            "project.demo.agent.developer.settings",
            "project:demo",
            SurfaceFormat::Json,
        );
        let mut worker = Vec::new();
        sniff_settings_json(&e, "{\"model\": \"{{worker_model}}\"}", &mut worker);
        assert!(find(&worker, "SETTINGS_LEGACY_WORKER_PLACEHOLDER").is_some());
        // The `{{worker_}}` placeholder short-circuits the JSON-shaped checks.
        assert_eq!(worker.len(), 1);

        let mut hooks = Vec::new();
        let unanchored =
            "{\"hooks\":{\"Stop\":[{\"hooks\":[{\"command\":\".shelbi/hooks/stop.sh\"}]}]}}";
        sniff_settings_json(&e, unanchored, &mut hooks);
        assert!(find(&hooks, "SETTINGS_HOOK_PATH_UNANCHORED").is_some());

        let mut unquoted = Vec::new();
        sniff_settings_json(
            &e,
            "{\"command\":\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\"}",
            &mut unquoted,
        );
        assert!(find(&unquoted, "SETTINGS_HOOK_CMD_UNQUOTED").is_some());

        let mut stale = Vec::new();
        sniff_settings_json(&e, "{\"command\":\".shelbi/hooks/claude.stop.sh\"}", &mut stale);
        assert!(find(&stale, "SETTINGS_STALE_CLAUDE_HOOK").is_some());
    }

    #[test]
    fn clean_settings_template_is_a_no_op() {
        let e = entry(
            "project.demo.workspace-settings-template",
            "project:demo",
            SurfaceFormat::Json,
        );
        let mut out = Vec::new();
        sniff_settings_json(
            &e,
            "{\"permissions\":{\"defaultMode\":\"{{workspace_permissions_mode}}\"},\
             \"hooks\":{\"Stop\":[{\"hooks\":[{\"command\":\"\\\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\\\"\"}]}]}}",
            &mut out,
        );
        assert!(out.is_empty(), "clean template flagged: {:?}", codes(&out));
    }

    // ---- deployed workspace worktree settings.local.json ----------------

    #[test]
    fn stale_workspace_settings_local_surfaces_needs_judgment() {
        let e = entry(
            "project.demo.workspace.alpha.settings-local",
            "project:demo",
            SurfaceFormat::Json,
        );
        // A pre-anchoring deployed file: a user `permissions` block plus Shelbi
        // hooks in the stale relative + pre-rename `claude.*` form.
        let stale = r#"{
  "permissions": { "allow": ["Bash(cargo check *)"] },
  "hooks": {
    "SessionStart": [
      { "hooks": [ { "type": "command", "command": ".shelbi/hooks/claude.session-start" } ] }
    ]
  }
}"#;
        let mut out = Vec::new();
        sniff_workspace_settings_local(&e, stale, &mut out);
        let f = find(&out, "WORKSPACE_SETTINGS_HOOK_STALE")
            .expect("stale worktree hooks must surface a finding");
        // Report-only: the deploy-time heal repairs it, preserving user keys.
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn healthy_workspace_settings_local_is_a_no_op() {
        let e = entry(
            "project.demo.workspace.alpha.settings-local",
            "project:demo",
            SurfaceFormat::Json,
        );
        // The current, CWD-safe form (anchored + shell-quoted) beside a user key.
        let healthy = "{\"permissions\":{\"defaultMode\":\"auto\"},\
             \"hooks\":{\"Stop\":[{\"hooks\":[{\"command\":\"\\\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\\\"\"}]}]}}";
        let mut out = Vec::new();
        sniff_workspace_settings_local(&e, healthy, &mut out);
        assert!(out.is_empty(), "healthy worktree file flagged: {:?}", codes(&out));

        // Unparseable content is the lint's problem, not the upgrade's — no panic.
        let mut bad = Vec::new();
        sniff_workspace_settings_local(&e, "{ not json", &mut bad);
        assert!(bad.is_empty());
    }

    // ---- review agent instructions (medium-agnostic rewrite) ------------

    #[test]
    fn legacy_server_centric_review_prose_is_needs_judgment() {
        let e = entry(
            "project.demo.agent.review.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        );
        // Each distinctive legacy phrase, on its own, must trip the sniffer.
        for legacy in [
            "Look for a ## Review serve recipe section.",
            "this is a diff-only review; say so.",
            "explain why no server came up.",
        ] {
            let mut out = Vec::new();
            sniff_review_instructions(&e, legacy, &mut out);
            let f = find(&out, "REVIEW_INSTRUCTIONS_SERVER_CENTRIC")
                .unwrap_or_else(|| panic!("no finding for legacy prose: {legacy:?}"));
            assert_eq!(f.classification, Classification::NeedsJudgment);
            assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        }
    }

    #[test]
    fn medium_agnostic_review_prose_is_clean() {
        // The shipped, post-rewrite wording carries none of the legacy markers.
        let e = entry(
            "project.demo.agent.review.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        );
        let mut out = Vec::new();
        sniff_review_instructions(
            &e,
            "Look in it for a ## Review recipe section. No recipe → bring nothing up; \
             present the diff and say nothing about it. A web server is one example medium.",
            &mut out,
        );
        assert!(
            out.is_empty(),
            "medium-agnostic prose flagged: {:?}",
            codes(&out)
        );
    }

    #[test]
    fn shipped_review_defaults_are_clean_under_the_sniffer() {
        // Guard against drift: the actual shipped review template + skill must
        // never trip their own deprecation sniffer.
        let instr = entry(
            "project.demo.agent.review.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        );
        let mut out = Vec::new();
        sniff_review_instructions(
            &instr,
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS,
            &mut out,
        );
        let skill = entry(
            "project.demo.agent.review.skill.load-run-detection.SKILL",
            "project:demo",
            SurfaceFormat::Markdown,
        );
        sniff_review_instructions(&skill, shelbi_state::DEFAULT_REVIEW_LOAD_RUN_SKILL, &mut out);
        assert!(
            out.is_empty(),
            "shipped review defaults tripped the sniffer: {:?}",
            codes(&out)
        );
    }

    // ---- legacy tmux commands in agent instructions ---------------------

    /// Drift guard for [`TMUX_INSTRUCTION_REWRITES`]: no shipped agent
    /// instruction / skill template may carry a `tmux` token or any legacy
    /// substring, and every replacement must actually appear in one of them — so
    /// the table can never diverge from what Shelbi ships. (Also the fresh-project
    /// acceptance criterion: a project scaffolded from these defaults has no tmux
    /// mentions in its agents' instructions.)
    #[test]
    fn shipped_agent_defaults_carry_no_tmux_and_match_the_rewrite_table() {
        let shipped = [
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS,
            shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS,
            shelbi_state::DEFAULT_QA_INSTRUCTIONS,
            shelbi_state::DEFAULT_SECURITY_INSTRUCTIONS,
            shelbi_state::DEFAULT_ADVERSARIAL_INSTRUCTIONS,
            shelbi_state::DEFAULT_REVIEW_LOAD_RUN_SKILL,
        ];
        for t in shipped {
            assert!(!t.contains("tmux"), "a shipped agent default still mentions tmux");
        }
        let all: String = shipped.join("\n");
        for (legacy, replacement) in TMUX_INSTRUCTION_REWRITES {
            assert!(
                !all.contains(legacy),
                "a shipped default still carries a legacy tmux passage: {legacy:?}",
            );
            assert!(
                all.contains(replacement),
                "no shipped default carries the replacement for a rewrite entry: {replacement:?}",
            );
        }
    }

    fn orch_instr_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.orchestrator.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        )
    }

    #[test]
    fn exact_legacy_tmux_passage_is_a_single_auto_heal() {
        // A forked copy still carrying the exact shipped-then-legacy passages:
        // every one is a deterministic swap, so the file gets one AutoHeal finding
        // and no needs-judgment (nothing is edited).
        let text = format!(
            "# Orchestrator\n\n{}\n\nmore prose\n\n{}\n",
            TMUX_INSTRUCTION_REWRITES[0].0, TMUX_INSTRUCTION_REWRITES[1].0,
        );
        let mut out = Vec::new();
        sniff_tmux_commands(&orch_instr_entry(), &text, &mut out);
        assert_eq!(codes(&out), vec![TMUX_INSTRUCTION_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);
    }

    #[test]
    fn edited_tmux_passage_is_needs_judgment_not_auto_heal() {
        // The capture-pane passage, but with the target placeholder renamed — so
        // no exact entry matches, yet a bare `tmux` token survives. That is a
        // user-edited passage: reported needs-judgment, never auto-rewritten.
        let text = "# Orchestrator\n\nSample it with `tmux capture-pane -p -t <my-slot>`.\n";
        let mut out = Vec::new();
        sniff_tmux_commands(&orch_instr_entry(), text, &mut out);
        assert_eq!(codes(&out), vec![TMUX_INSTRUCTION_NEEDS_JUDGMENT_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        assert!(!out[0].rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn tmux_free_instructions_trip_nothing() {
        let mut out = Vec::new();
        sniff_tmux_commands(
            &orch_instr_entry(),
            "# Orchestrator\n\nUse `shelbi session snapshot <workspace>` to sample a session.\n",
            &mut out,
        );
        assert!(out.is_empty(), "clean prose tripped the sniffer: {:?}", codes(&out));
    }

    #[test]
    fn apply_tmux_instruction_rewrites_is_idempotent() {
        let text = format!(
            "# Orchestrator\n\n{}\n\n{}\n",
            TMUX_INSTRUCTION_REWRITES[0].0, TMUX_INSTRUCTION_REWRITES[1].0,
        );
        let once = apply_tmux_instruction_rewrites(&text);
        assert!(!once.contains("tmux"), "rewrite left a tmux token: {once}");
        assert_eq!(once, apply_tmux_instruction_rewrites(&once), "not idempotent");
    }

    // ---- review agent instructions (commit-and-push tweak, Rule 2) ------

    fn review_instr_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.review.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        )
    }

    #[test]
    fn tweak_exception_without_commit_and_push_is_needs_judgment() {
        // The pre-Rule-2 exception: makes the edit and brings it back up, but
        // never says to commit and push it.
        let text = format!(
            "# Review\n\n{REVIEW_TWEAK_SECTION_HEADING}\n\nIf the human asks, make that \
             specific edit and then **bring it back up** so they can see it. Keep it to \
             exactly what was asked.\n\n## What you don't do\n\n- Don't modify code.\n"
        );
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), &text, &mut out);
        let f = find(&out, "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn tweak_exception_with_commit_and_push_is_clean() {
        let text = format!(
            "# Review\n\n{REVIEW_TWEAK_SECTION_HEADING}\n\nMake that specific edit. \
             **Commit and push the tweak to the task's branch.** Then bring the branch back \
             up.\n\n## What you don't do\n"
        );
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), &text, &mut out);
        assert!(
            find(&out, "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH").is_none(),
            "a section that commits and pushes should not be flagged: {:?}",
            codes(&out)
        );
    }

    #[test]
    fn review_instructions_naming_legacy_marker_path_is_needs_judgment() {
        // A forked copy still naming the pre-move `.claude/` review-loaded path
        // points the agent at a marker the hub no longer reads there.
        let text = "# Review\n\nWrite the loaded marker. Your dispatch prompt gives you \
             the exact path (`.claude/shelbi-review-loaded`) and the atomic write.\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        let f = find(&out, "REVIEW_INSTRUCTIONS_MARKER_PATH_CLAUDE").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn review_instructions_with_new_marker_path_are_clean() {
        let text = "# Review\n\nWrite the loaded marker. Your dispatch prompt gives you \
             the exact path (`.shelbi/shelbi-review-loaded`) and the atomic write.\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        assert!(
            find(&out, "REVIEW_INSTRUCTIONS_MARKER_PATH_CLAUDE").is_none(),
            "the new `.shelbi/` marker path must not be flagged: {:?}",
            codes(&out)
        );
    }

    /// Drift guard: the shipped default review template must name the marker at
    /// its new `.shelbi/` location and never the pre-move `.claude/` one — so a
    /// fresh install is correct and never trips the path-move sniffer.
    #[test]
    fn shipped_default_review_template_names_new_marker_path() {
        assert!(
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS.contains(".shelbi/shelbi-review-loaded"),
            "shipped default review template no longer names the `.shelbi/shelbi-review-loaded` \
             marker path — the sniffer's fix text and the template have drifted apart"
        );
        assert!(
            !shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS.contains(LEGACY_REVIEW_LOADED_MARKER_PATH),
            "shipped default review template still names the pre-move \
             `.claude/shelbi-review-loaded` marker path"
        );
    }

    #[test]
    fn review_instructions_without_the_tweak_section_are_not_flagged() {
        // No exception section at all: too customized to reason about, so the
        // absence sniff stays quiet (mirrors the orchestrator absence sniff).
        let text = "# Review\n\n## My own load notes\n\nno tweak section here\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        assert!(find(&out, "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH").is_none());
    }

    // ---- review agent instructions (serve wrapper, dev-server leak) ------

    #[test]
    fn pre_wrapper_serve_guidance_is_needs_judgment() {
        // Pre-fix charter: launches the server itself with setsid, no wrapper.
        let text = "# Review\n\n### 3. Bring it up\n\nStart the recipe's process yourself as a \
             **durable background process**:\n\n```sh\nsetsid sh -c 'npm run dev -- -p 4310' &\n```\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        let f = find(&out, "REVIEW_INSTRUCTIONS_NO_SERVE_WRAPPER").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn serve_guidance_with_the_wrapper_is_clean() {
        let text = "# Review\n\n### 3. Bring it up\n\nStart the recipe's process yourself as a \
             **durable background process**. The serve line is wrapped in \
             `shelbi __review-serve -- …`; keep that prefix.\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        assert!(
            find(&out, "REVIEW_INSTRUCTIONS_NO_SERVE_WRAPPER").is_none(),
            "wrapper-aware prose should not be flagged: {:?}",
            codes(&out)
        );
    }

    #[test]
    fn review_instructions_without_the_serve_section_are_not_flagged() {
        // No serve-launch section (e.g. the load-run skill): too customized to
        // reason about, so the wrapper absence sniff stays quiet.
        let text = "# Review\n\n## Diff notes\n\nno serve-launch section here\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        assert!(find(&out, "REVIEW_INSTRUCTIONS_NO_SERVE_WRAPPER").is_none());
    }

    /// Drift guard: the shipped default review template must carry the serve
    /// wrapper guidance, so a freshly-materialized project never trips the
    /// wrapper sniffer, and the anchor it keys on must still exist.
    #[test]
    fn shipped_default_review_template_carries_serve_wrapper_guidance() {
        assert!(
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS.contains(REVIEW_SERVE_LAUNCH_ANCHOR),
            "shipped default review template dropped the serve-launch anchor — the wrapper \
             sniffer's absence check is now dead",
        );
        assert!(
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS.contains(REVIEW_SERVE_WRAPPER_MARKER),
            "shipped default review template no longer teaches the `shelbi __review-serve` \
             wrapper — it would trip its own sniffer",
        );
    }

    /// Drift guard: the shipped default review template must carry the
    /// commit-and-push guidance, so a freshly-materialized project never trips
    /// this sniffer, and the section it keys on must exist in the default.
    #[test]
    fn shipped_default_review_template_carries_commit_and_push_guidance() {
        let mut out = Vec::new();
        sniff_review_instructions(
            &review_instr_entry(),
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "REVIEW_INSTRUCTIONS_TWEAK_NO_PUSH").is_none(),
            "shipped default review template trips the commit-and-push sniffer: {:?}",
            codes(&out)
        );
        assert!(
            markdown_section(
                shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS,
                REVIEW_TWEAK_SECTION_HEADING,
            )
            .is_some(),
            "shipped default review template no longer has a `{REVIEW_TWEAK_SECTION_HEADING}` \
             section — the sniffer's absence check is now dead",
        );
    }

    // ---- review agent instructions (human-authorized rebase) ------------

    #[test]
    fn review_instructions_without_human_authorized_rebase_are_needs_judgment() {
        // Pre-change charter: has the tweak exception section but bans rebasing
        // outright, with none of the human-authorized-rebase wording.
        let text = format!(
            "# Review\n\n{REVIEW_TWEAK_SECTION_HEADING}\n\nMake that specific edit. \
             **Commit and push the tweak to the task's branch.**\n\n## What you don't do\n\n\
             - Don't auto-merge, don't move the task on the board, don't rebase.\n"
        );
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), &text, &mut out);
        let f = find(&out, "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn review_instructions_with_human_authorized_rebase_are_clean() {
        // Any one marker is enough to mark the human-authorized exception present.
        for marker in ["### Human-authorized rebase", "Don't rebase unless the"] {
            let text = format!(
                "# Review\n\n{REVIEW_TWEAK_SECTION_HEADING}\n\nMake that specific edit. \
                 **Commit and push the tweak to the task's branch.**\n\n{marker}\n\nguidance here\n"
            );
            let mut out = Vec::new();
            sniff_review_instructions(&review_instr_entry(), &text, &mut out);
            assert!(
                find(&out, "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE").is_none(),
                "prose carrying `{marker}` was flagged: {:?}",
                codes(&out)
            );
        }
    }

    #[test]
    fn review_instructions_without_tweak_section_skip_the_rebase_sniff() {
        // No exception section at all (e.g. the load-run skill): too customized
        // to reason about, so the rebase absence sniff stays quiet too.
        let text = "# Review\n\n## My own load notes\n\nno tweak section here\n";
        let mut out = Vec::new();
        sniff_review_instructions(&review_instr_entry(), text, &mut out);
        assert!(find(&out, "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE").is_none());
    }

    /// Drift guard: the shipped default review template must carry the
    /// human-authorized-rebase guidance, so a freshly-materialized project never
    /// trips this sniffer, and the markers it keys on must exist in the default.
    #[test]
    fn shipped_default_review_template_carries_human_authorized_rebase_guidance() {
        let mut out = Vec::new();
        sniff_review_instructions(
            &review_instr_entry(),
            shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "REVIEW_INSTRUCTIONS_NO_HUMAN_AUTHORIZED_REBASE").is_none(),
            "shipped default review template trips the human-authorized-rebase sniffer: {:?}",
            codes(&out)
        );
        let lower = shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS.to_ascii_lowercase();
        assert!(
            HUMAN_AUTHORIZED_REBASE_MARKERS
                .iter()
                .any(|m| lower.contains(m)),
            "shipped default review template carries none of the human-authorized-rebase \
             markers — the sniffer's absence check is now dead",
        );
    }

    // ---- developer agent instructions (fresh primary, Rule 1) -----------

    fn dev_instr_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.developer.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        )
    }

    #[test]
    fn developer_instructions_without_fresh_primary_are_needs_judgment() {
        // Pre-Rule-1 prose: mentions branches and rebasing but none of the
        // fresh-primary markers.
        let text = "# Developer\n\nCarry out the implementation on the branch you've been \
                    checked out onto. When done, rebase and write the ready marker.\n";
        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), text, &mut out);
        let f = find(&out, "DEV_INSTRUCTIONS_FRESH_PRIMARY_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn developer_instructions_with_fresh_primary_are_clean() {
        // Any one marker is enough to mark the discipline present.
        for marker in ["git fetch origin", "origin/<primary>", "fresh primary"] {
            let text = format!("# Developer\n\nAlways {marker} before cutting a branch.\n");
            let mut out = Vec::new();
            sniff_developer_instructions(&dev_instr_entry(), &text, &mut out);
            assert!(
                find(&out, "DEV_INSTRUCTIONS_FRESH_PRIMARY_MISSING").is_none(),
                "prose carrying `{marker}` was flagged: {:?}",
                codes(&out)
            );
        }
    }

    /// Drift guard: the shipped default developer template must carry the
    /// fresh-primary guidance, so a freshly-materialized project never trips
    /// this sniffer.
    #[test]
    fn shipped_default_developer_template_carries_fresh_primary_guidance() {
        let mut out = Vec::new();
        sniff_developer_instructions(
            &dev_instr_entry(),
            shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "DEV_INSTRUCTIONS_FRESH_PRIMARY_MISSING").is_none(),
            "shipped default developer template trips the fresh-primary sniffer: {:?}",
            codes(&out)
        );
    }

    #[test]
    fn developer_instructions_without_the_comment_reply_are_needs_judgment() {
        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), "# Developer\n\nWrite the ready marker.\n", &mut out);
        let f = find(&out, "DEV_INSTRUCTIONS_DIFF_COMMENT_REPLY_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");

        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), "Use `shelbi diff comment reply` to answer.\n", &mut out);
        assert!(find(&out, "DEV_INSTRUCTIONS_DIFF_COMMENT_REPLY_MISSING").is_none());

        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS, &mut out);
        assert!(
            find(&out, "DEV_INSTRUCTIONS_DIFF_COMMENT_REPLY_MISSING").is_none(),
            "the shipped template trips its own sniffer: {:?}",
            codes(&out)
        );
    }

    #[test]
    fn instructions_without_the_review_path_marker_are_needs_judgment() {
        // Developer: absent → finding; the shipped template carries it.
        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), "# Developer\n\nWrite the ready marker.\n", &mut out);
        let f = find(&out, "DEV_INSTRUCTIONS_REVIEW_PATH_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        let mut out = Vec::new();
        sniff_developer_instructions(&dev_instr_entry(), shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS, &mut out);
        assert!(find(&out, "DEV_INSTRUCTIONS_REVIEW_PATH_MISSING").is_none(), "{:?}", codes(&out));

        // Review: only the real instructions (they carry the tweak section).
        let old = format!(
            "# Review\n\nBring it up, then summarize.\n\n{REVIEW_TWEAK_SECTION_HEADING}\n\nMake it.\n"
        );
        let mut out = Vec::new();
        sniff_review_path_step(&review_instr_entry(), &old, &mut out);
        let f = find(&out, "REVIEW_INSTRUCTIONS_REVIEW_PATH_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");

        let mut out = Vec::new();
        sniff_review_path_step(&review_instr_entry(), &format!("{old}\nWrite `.shelbi/review-path`.\n"), &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
        let mut out = Vec::new();
        sniff_review_path_step(&review_instr_entry(), shelbi_state::DEFAULT_REVIEW_LOAD_RUN_SKILL, &mut out);
        assert!(out.is_empty(), "the load-run skill has no review-path step to add: {:?}", codes(&out));
        let mut out = Vec::new();
        sniff_review_path_step(&review_instr_entry(), shelbi_state::DEFAULT_REVIEW_INSTRUCTIONS, &mut out);
        assert!(out.is_empty(), "the shipped template trips its own sniffer: {:?}", codes(&out));
    }

    fn technical_writer_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.technical-writer.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        )
    }

    const PR_BODY_PATH_CODE: &str = "AGENT_INSTRUCTIONS_PR_BODY_PATH_MISSING";

    #[test]
    fn agent_told_to_write_a_pr_body_without_the_path_needs_judgment() {
        let text = "# Writer\n\n## The PR description\n\nWrite the PR body for a human.\n";
        let mut out = Vec::new();
        sniff_agent_pr_body_path(&technical_writer_entry(), text, &mut out);
        let f = find(&out, PR_BODY_PATH_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn agent_naming_the_pr_body_path_or_not_writing_one_is_clean() {
        for text in [
            "Write the PR body to `.shelbi/pr-body.md` in your worktree.\n",
            "# QA\n\nVerify the change and report a verdict.\n",
        ] {
            let mut out = Vec::new();
            sniff_agent_pr_body_path(&technical_writer_entry(), text, &mut out);
            assert!(find(&out, PR_BODY_PATH_CODE).is_none(), "flagged: {text}");
        }
    }

    #[test]
    fn pr_body_path_sniff_reaches_a_project_defined_agent_but_not_the_orchestrator() {
        let dir = std::env::temp_dir().join(format!("shelbi-pr-body-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instructions.md");
        std::fs::write(&path, "Write the PR body for a human.\n").unwrap();
        let run = |id: &str| {
            let mut e = entry(id, "project:demo", SurfaceFormat::Markdown);
            e.canonical_path = path.clone();
            let mut out = Vec::new();
            sniff_entry(&e, &mut out);
            find(&out, PR_BODY_PATH_CODE).is_some()
        };
        assert!(run("project.demo.agent.technical-writer.instructions"));
        assert!(run("project.demo.agent.developer.instructions"));
        assert!(!run("project.demo.agent.orchestrator.instructions"));
        assert!(!run("project.demo.agent.review.instructions"));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Drift guard: no shipped agent trips the sniffer, and the one that writes
    /// PR bodies names the path, so a fresh project is clean.
    #[test]
    fn shipped_default_agents_do_not_trip_the_pr_body_path_sniffer() {
        for agent in shelbi_state::DEFAULT_AGENTS {
            let mut out = Vec::new();
            sniff_agent_pr_body_path(&technical_writer_entry(), agent.instructions, &mut out);
            assert!(
                find(&out, PR_BODY_PATH_CODE).is_none(),
                "shipped `{}` instructions trip the PR body path sniffer",
                agent.name
            );
        }
        assert!(shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS.contains(PR_BODY_PATH));
        assert!(shelbi_state::DEFAULT_PR_TEMPLATE.contains(PR_BODY_PATH));
    }

    // ---- MSRV check: zen.checks.local (project + workflow) --------------

    #[test]
    fn zen_checks_cargo_without_msrv_check_is_needs_judgment() {
        let fs = project_findings(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n      \
             - cargo clippy --workspace\n",
        );
        let f = find(&fs, "ZEN_CHECKS_MSRV_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn zen_checks_with_msrv_check_present_is_clean() {
        let fs = project_findings(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n      \
             - shelbi msrv-check\n",
        );
        assert!(
            find(&fs, "ZEN_CHECKS_MSRV_MISSING").is_none(),
            "a checks list already carrying the MSRV check was flagged: {:?}",
            codes(&fs)
        );
    }

    #[test]
    fn zen_checks_without_cargo_are_not_flagged() {
        // A non-Rust track (npm/go/…) has no MSRV concept — never flag it.
        let fs = project_findings(
            "name: demo\nzen:\n  checks:\n    local:\n      - npm run lint\n      - npm test\n",
        );
        assert!(
            find(&fs, "ZEN_CHECKS_MSRV_MISSING").is_none(),
            "a non-Rust checks list was flagged: {:?}",
            codes(&fs)
        );
    }

    // ---- disk: config discoverability (Rust-zen projects) ---------------

    #[test]
    fn rust_zen_project_without_disk_block_is_needs_judgment() {
        let fs = project_findings(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n",
        );
        let f = find(&fs, "DISK_CONFIG_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn rust_zen_project_with_disk_block_is_clean() {
        let fs = project_findings(
            "name: demo\ndisk:\n  target_cap_gib: 30\nzen:\n  checks:\n    local:\n      \
             - cargo build --workspace\n",
        );
        assert!(
            find(&fs, "DISK_CONFIG_MISSING").is_none(),
            "a project that already declares `disk:` was flagged: {:?}",
            codes(&fs)
        );
    }

    #[test]
    fn non_rust_zen_project_is_not_flagged_for_disk() {
        // A non-Rust track doesn't build into the hub's cargo target, so the
        // cap/low-disk nudge doesn't apply.
        let fs = project_findings(
            "name: demo\nzen:\n  checks:\n    local:\n      - npm run build\n",
        );
        assert!(
            find(&fs, "DISK_CONFIG_MISSING").is_none(),
            "a non-Rust project was flagged for a missing disk block: {:?}",
            codes(&fs)
        );
    }

    #[test]
    fn workflow_zen_checks_cargo_without_msrv_is_flagged() {
        // The per-workflow `zen.checks.local` override on a Rust track (the
        // `app` / `remove-tmux-subtask` shape) gets the same treatment.
        let e = entry(
            "project.demo.workflow.app",
            "project:demo",
            SurfaceFormat::Yaml,
        );
        let mut out = Vec::new();
        sniff_workflow(
            &e,
            "name: app\nzen:\n  checks:\n    local:\n      - cargo test --workspace\n",
            &mut out,
        );
        assert_eq!(
            find(&out, "ZEN_CHECKS_MSRV_MISSING")
                .expect("finding")
                .classification,
            Classification::NeedsJudgment
        );
    }

    /// Drift guard: the shipped scaffold's `zen.checks.local` example must list
    /// the MSRV check, so the documented default and the sniffer's marker never
    /// disagree.
    #[test]
    fn shipped_scaffold_zen_example_lists_the_msrv_check() {
        let decorated = shelbi_core::scaffold::decorate_project_yaml("name: demo\n");
        assert!(
            decorated.contains(MSRV_CHECK_MARKER) && decorated.contains("shelbi msrv-check"),
            "scaffold zen.checks.local example no longer lists `shelbi msrv-check`",
        );
    }

    // ---- MSRV check: developer instructions (cross-surface) -------------

    /// Build a project surface set on disk: a registration YAML (with the given
    /// checks list) plus a developer instructions file (with the given prose).
    /// Returns the two entries pointing at the real files and a guard dir.
    fn rust_project_surfaces(
        checks_yaml: &str,
        dev_prose: &str,
    ) -> (std::path::PathBuf, Vec<InventoryEntry>) {
        let dir = std::env::temp_dir().join(format!(
            "shelbi-msrv-dev-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let reg_path = dir.join("demo.yaml");
        let dev_path = dir.join("instructions.md");
        std::fs::write(&reg_path, checks_yaml).unwrap();
        std::fs::write(&dev_path, dev_prose).unwrap();
        let mk = |id: &str, path: &std::path::Path, fmt: SurfaceFormat| InventoryEntry {
            logical_id: id.to_string(),
            scope: "project:demo".to_string(),
            canonical_path: path.to_path_buf(),
            candidate_path: path.to_path_buf(),
            format: fmt,
            exists: true,
            lifecycle_owned: false,
        };
        let entries = vec![
            mk("project.demo.registration", &reg_path, SurfaceFormat::Yaml),
            mk(
                "project.demo.agent.developer.instructions",
                &dev_path,
                SurfaceFormat::Markdown,
            ),
        ];
        (dir, entries)
    }

    #[test]
    fn rust_project_dev_instructions_without_msrv_guidance_is_flagged() {
        let (dir, entries) = rust_project_surfaces(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n",
            "# Developer\n\n## Verifying your work\n\nRun cargo build and cargo clippy.\n",
        );
        let mut out = Vec::new();
        sniff_dev_msrv_guidance(&entries, &mut out);
        let f = find(&out, "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_rust_project_dev_instructions_are_not_flagged_for_msrv() {
        // No cargo in any checks list → not a Rust track → generic dev prose
        // isn't nagged about an MSRV check it has no use for.
        let (dir, entries) = rust_project_surfaces(
            "name: demo\nzen:\n  checks:\n    local:\n      - npm test\n",
            "# Developer\n\n## Verifying your work\n\nRun npm test.\n",
        );
        let mut out = Vec::new();
        sniff_dev_msrv_guidance(&entries, &mut out);
        assert!(
            find(&out, "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING").is_none(),
            "a non-Rust project's dev instructions were flagged: {:?}",
            codes(&out)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rust_project_dev_instructions_with_msrv_guidance_are_clean() {
        let (dir, entries) = rust_project_surfaces(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n",
            "# Developer\n\n## Verifying your work\n\nWhen Cargo.lock changes, run \
             `cargo +<msrv> check --workspace --all-targets --locked` before handoff.\n",
        );
        let mut out = Vec::new();
        sniff_dev_msrv_guidance(&entries, &mut out);
        assert!(
            find(&out, "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING").is_none(),
            "dev prose already carrying the MSRV reminder was flagged: {:?}",
            codes(&out)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Drift guard: the shipped default developer template must carry the MSRV
    /// guidance, so a freshly-materialized Rust project never trips this sniffer.
    #[test]
    fn shipped_default_developer_template_carries_msrv_guidance() {
        let (dir, entries) = rust_project_surfaces(
            "name: demo\nzen:\n  checks:\n    local:\n      - cargo build --workspace\n",
            "placeholder\n",
        );
        // Point the developer surface at the shipped template content.
        let dev_path = entries
            .iter()
            .find(|e| e.logical_id.ends_with(".agent.developer.instructions"))
            .map(|e| e.canonical_path.clone())
            .unwrap();
        std::fs::write(&dev_path, shelbi_state::DEFAULT_DEVELOPER_INSTRUCTIONS).unwrap();
        let mut out = Vec::new();
        sniff_dev_msrv_guidance(&entries, &mut out);
        assert!(
            find(&out, "DEV_INSTRUCTIONS_MSRV_CHECK_MISSING").is_none(),
            "shipped default developer template trips the MSRV-guidance sniffer: {:?}",
            codes(&out)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // ---- orchestrator instructions.md -----------------------------------

    fn orch_entry() -> InventoryEntry {
        entry(
            "project.demo.agent.orchestrator.instructions",
            "project:demo",
            SurfaceFormat::Markdown,
        )
    }

    #[test]
    fn free_workspace_section_without_review_exclusion_is_needs_judgment() {
        let text = "# Orchestrator\n\n## Free-workspace selection\n\nA workspace is free \
                    when no active task is assigned to it. Pick them in declared order.\n\n\
                    ## Next section\n\nmentions review here but too late\n";
        let mut out = Vec::new();
        sniff_orchestrator_instructions(&orch_entry(), text, &mut out);
        assert_eq!(
            find(&out, "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING")
                .expect("finding")
                .classification,
            Classification::NeedsJudgment,
        );
    }

    #[test]
    fn free_workspace_section_with_review_exclusion_is_clean() {
        let text = "## Free-workspace selection\n\nExclude `review`-tagged workspaces from \
                    the dev-dispatch pool — an idle review slot is not dev capacity.\n\n\
                    ## Next\n";
        let mut out = Vec::new();
        sniff_orchestrator_instructions(&orch_entry(), text, &mut out);
        assert!(
            find(&out, "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING").is_none(),
            "a section that excludes review slots should not be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn instructions_without_the_section_are_not_flagged() {
        // A heavily-customized prompt with no such section: the absence sniff
        // fires only when the header is present but silent on review slots.
        let text = "# Custom orchestrator\n\n## My own scheduling notes\n\nno mention here\n";
        let mut out = Vec::new();
        sniff_orchestrator_instructions(&orch_entry(), text, &mut out);
        assert!(find(&out, "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING").is_none());
    }

    /// Drift guard: the shipped default orchestrator template must carry the
    /// review-slot exclusion clause, so a freshly-materialized project never
    /// trips this sniffer. If this fails, the template's `Free-workspace
    /// selection` section lost (or never had) the exclusion wording.
    #[test]
    fn shipped_default_template_does_not_trip_the_review_exclusion_sniffer() {
        let mut out = Vec::new();
        sniff_orchestrator_instructions(
            &orch_entry(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "ORCH_FREE_WORKSPACE_REVIEW_EXCLUSION_MISSING").is_none(),
            "shipped default template trips the review-slot exclusion sniffer: {:?}",
            codes(&out),
        );
        // Guard the sniffer's own precondition too: if the heading ever gets
        // renamed in the template, the sniff silently stops firing. Assert the
        // section it keys on is actually present in the shipped default.
        assert!(
            markdown_section(
                shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
                FREE_WORKSPACE_SECTION_HEADING,
            )
            .is_some(),
            "shipped default template no longer has a `{FREE_WORKSPACE_SECTION_HEADING}` \
             section — the sniffer's absence check is now dead",
        );
    }

    // ---- orchestrator heartbeat (v1) / awareness (v2) variants ----

    /// The orchestrator template as shipped before the variant markup: the
    /// template's heartbeat composition (byte for byte what v1 projects
    /// composed before the markup existed).
    fn pre_markup_template() -> String {
        shelbi_state::select_awareness_variant(
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            shelbi_core::AwarenessMode::Heartbeat,
        )
    }

    fn sniff_variants(text: &str) -> Vec<UpgradeFinding> {
        let mut out = Vec::new();
        sniff_orchestrator_awareness_variants(&orch_entry(), text, &mut out);
        out
    }

    #[test]
    fn unedited_pre_markup_copy_is_auto_healed_to_the_shipped_template() {
        let legacy = pre_markup_template();
        let out = sniff_variants(&legacy);
        assert_eq!(codes(&out), vec![AWARENESS_VARIANTS_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);
        // Every group matches, so the heal reproduces the shipped template.
        assert_eq!(
            apply_awareness_variant_markers(&legacy),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS
        );
    }

    #[test]
    fn heal_keeps_edits_and_never_changes_the_v1_composition() {
        // A copy edited outside the variant passages: every group still heals,
        // the edit survives, and a heartbeat orchestrator reads exactly what it
        // read before.
        let legacy = pre_markup_template().replacen(
            "## Reporting\n",
            "## Reporting\n\nAlways mention the weather.\n",
            1,
        );
        let healed = apply_awareness_variant_markers(&legacy);
        assert!(healed.contains("Always mention the weather."));
        assert_eq!(
            shelbi_state::select_awareness_variant(&healed, shelbi_core::AwarenessMode::Heartbeat),
            legacy
        );
        assert!(sniff_variants(&healed).is_empty(), "{:?}", codes(&sniff_variants(&healed)));
    }

    #[test]
    fn edited_heartbeat_rule_heals_the_rest_and_needs_judgment() {
        // The user reworded the heartbeat reaction rule: that passage can't be
        // matched, so the other passages heal and the rule is left for the
        // orchestrator's judgment (its v2 composition would still sweep).
        let legacy = pre_markup_template().replacen(
            "→ bounded sweep. Do exactly these three",
            "→ bounded sweep (our house rules). Do exactly these three",
            1,
        );
        let out = sniff_variants(&legacy);
        assert_eq!(
            codes(&out),
            vec![AWARENESS_VARIANTS_AUTOHEAL_CODE, AWARENESS_VARIANTS_JUDGMENT_CODE]
        );
        assert_eq!(out[1].classification, Classification::NeedsJudgment);
        let healed = apply_awareness_variant_markers(&legacy);
        assert!(healed.contains("bounded sweep (our house rules)"));
        assert!(healed.contains("## Waiting on things"), "the other passages heal");
        // The orchestrator resolves it by wrapping its edited rule in markers;
        // after that nothing is flagged.
        let start = healed.find("- `project=<name> heartbeat` → bounded sweep").unwrap();
        let end = start
            + healed[start..]
                .find("## Free-workspace selection")
                .unwrap();
        let mut resolved = healed.clone();
        resolved.insert_str(end, "<!-- /shelbi:heartbeat -->\n");
        resolved.insert_str(start, "<!-- shelbi:heartbeat -->\n");
        assert!(sniff_variants(&resolved).is_empty(), "{:?}", codes(&sniff_variants(&resolved)));
    }

    #[test]
    fn copy_without_heartbeat_rules_is_left_alone() {
        let text = "# Orchestrator\n\nDispatch ready issues. Answer the user.\n";
        assert!(sniff_variants(text).is_empty());
        assert_eq!(apply_awareness_variant_markers(text), text);
    }

    #[test]
    fn copy_on_the_pre_tmux_wording_still_counts_as_untouched() {
        // The heartbeat sweep's session sample once named `tmux capture-pane`;
        // the tmux auto-heal rewrites it in the same pass, so this copy is an
        // auto-heal here too, not a needs-judgment.
        let current = pre_markup_template();
        let legacy = TMUX_INSTRUCTION_REWRITES
            .iter()
            .fold(current.clone(), |acc, (legacy, new)| acc.replacen(new, legacy, 1));
        assert_ne!(legacy, current, "no tmux passage in the heartbeat rules to roll back");
        assert_eq!(codes(&sniff_variants(&legacy)), vec![AWARENESS_VARIANTS_AUTOHEAL_CODE]);
    }

    /// Drift guard: the shipped template carries the variant markup (so a fresh
    /// project never trips this sniffer), its v2 composition carries none of the
    /// heartbeat-only rules, and its v1 composition carries all of them.
    #[test]
    fn shipped_template_variants_are_complete() {
        let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(sniff_variants(template).is_empty(), "{:?}", codes(&sniff_variants(template)));
        let v1 = pre_markup_template();
        let v2 = shelbi_state::select_awareness_variant(template, shelbi_core::AwarenessMode::Awareness);
        for marker in HEARTBEAT_ONLY_RULE_MARKERS {
            assert!(v1.contains(marker), "v1 lost `{marker}`; the judgment sniff is dead");
            assert!(!v2.contains(marker), "v2 still carries `{marker}`");
        }
        // Each group's heartbeat text is found in order in the v1 text, so the
        // heal can always place every group.
        let mut at = 0;
        for group in shelbi_state::awareness_variant_groups(template) {
            assert!(!group.heartbeat.is_empty() && !group.awareness.is_empty());
            at += v1[at..].find(&group.heartbeat).expect("group heartbeat text in v1");
        }
    }

    // ---- orchestrator handoff file (pre-upgrade names -> handoff.md) ----

    /// The `## Handoff` passage and bootstrap line as the orchestrator template
    /// shipped them before the handoff moved to `handoff.md`.
    const PRE_UPGRADE_HANDOFF_PROSE: &str = "\
# Orchestrator

## Bootstrap on session start

   - **Handoff** — either \"no HANDOFF.md present\" or the deleted
     contents of the file, printed inline.

## Handoff

`shelbi reload` and `shelbi quit` restart or tear down your pane. Before
they do, they ask you to write `agents/orchestrator/handoff.md` (relative
to your workdir). My own note: keep it short.

- Don't write `agents/orchestrator/handoff.md` unless shelbi asks.
";

    #[test]
    fn pre_upgrade_handoff_names_are_auto_healed_and_nothing_else_changes() {
        let mut out = Vec::new();
        sniff_orchestrator_handoff_path(&orch_entry(), PRE_UPGRADE_HANDOFF_PROSE, &mut out);
        assert_eq!(codes(&out), vec![ORCH_HANDOFF_PATH_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);

        let healed = apply_handoff_path_rewrite(PRE_UPGRADE_HANDOFF_PROSE);
        assert_eq!(
            healed,
            PRE_UPGRADE_HANDOFF_PROSE
                .replace("agents/orchestrator/handoff.md", "handoff.md")
                .replace("HANDOFF.md", "handoff.md"),
        );
        assert!(healed.contains("write `handoff.md` (relative\nto your workdir)"), "{healed}");
        assert!(healed.contains("\"no handoff.md present\""), "{healed}");
        assert!(healed.contains("Don't write `handoff.md` unless shelbi asks."), "{healed}");
        assert!(healed.contains("My own note: keep it short."), "a user edit was lost");
        // Idempotent: the healed copy trips nothing.
        let mut again = Vec::new();
        sniff_orchestrator_handoff_path(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "{:?}", codes(&again));
    }

    /// Drift guard: the shipped orchestrator template names only `handoff.md`,
    /// so a fresh project never trips the handoff-path sniffer.
    #[test]
    fn shipped_default_template_names_only_handoff_md() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        for (legacy, _) in ORCH_HANDOFF_PATH_REWRITES {
            assert!(!shipped.contains(legacy), "the shipped template still names `{legacy}`");
        }
        assert!(shipped.contains("write `handoff.md`"), "the shipped template lost the handoff rule");
        let mut out = Vec::new();
        sniff_orchestrator_handoff_path(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
        assert_eq!(apply_handoff_path_rewrite(shipped), shipped);
    }

    // ---- task body templates' title heading ----

    /// A pre-fix copy: both templates open with a title heading (one on the
    /// older `task` wording, one in a ```markdown fence), with a user's own
    /// line and a title heading outside any fence that must both survive.
    const PRE_FIX_BODY_TEMPLATES: &str = "\
## Task body templates

My own rule: keep bodies short.

# [Title of the issue here]

### Feature

```
# [Title of the issue here]

[Brief description of the feature]

## Acceptance Criteria
- [ ] Criterion 1
```

### Bug

```markdown
# [Title of the task here]

[Brief description of the bug]
```

### Example

```
## Not a placeholder
# [Title of the issue here]
```
";

    #[test]
    fn body_template_title_heading_is_auto_healed_and_nothing_else_changes() {
        let mut out = Vec::new();
        sniff_orchestrator_body_title_heading(&orch_entry(), PRE_FIX_BODY_TEMPLATES, &mut out);
        assert_eq!(codes(&out), vec![ORCH_BODY_TITLE_HEADING_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);

        let healed = apply_body_title_heading_rewrite(PRE_FIX_BODY_TEMPLATES);
        let expected = PRE_FIX_BODY_TEMPLATES
            .replacen("```\n# [Title of the issue here]\n\n", "```\n", 1)
            .replacen("```markdown\n# [Title of the task here]\n\n", "```markdown\n", 1);
        assert_eq!(healed, expected);
        // Outside a fence, and not first inside one: both left alone.
        assert!(healed.contains("short.\n\n# [Title of the issue here]\n\n### Feature"), "{healed}");
        assert!(healed.contains("## Not a placeholder\n# [Title of the issue here]\n```"), "{healed}");
        assert!(healed.contains("```\n[Brief description of the feature]"), "{healed}");
        assert!(healed.contains("```markdown\n[Brief description of the bug]"), "{healed}");

        let mut again = Vec::new();
        sniff_orchestrator_body_title_heading(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "{:?}", codes(&again));
        assert_eq!(apply_body_title_heading_rewrite(&healed), healed);
    }

    #[test]
    fn body_template_title_heading_without_a_blank_after_or_with_crlf() {
        assert_eq!(
            apply_body_title_heading_rewrite("```\n# [Title of the issue here]\n[Brief]\n```\n"),
            "```\n[Brief]\n```\n",
        );
        assert_eq!(
            apply_body_title_heading_rewrite("```\r\n# [Title of the issue here]\r\n\r\n[Brief]\r\n```\r\n"),
            "```\r\n[Brief]\r\n```\r\n",
        );
        // A fence that ends the file right after the heading.
        assert_eq!(apply_body_title_heading_rewrite("```\n# [Title of the issue here]"), "```\n");
    }

    /// Drift guard: the shipped templates open straight onto the description
    /// and the Notes say not to repeat the title.
    #[test]
    fn shipped_default_body_templates_have_no_title_heading() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        for heading in ORCH_BODY_TITLE_HEADINGS {
            assert!(!shipped.contains(heading), "the shipped template still has `{heading}`");
        }
        assert!(shipped.contains("```\n[Brief description of the feature]"));
        assert!(shipped.contains("```\n[Brief description of the bug]"));
        assert!(shipped.contains("Don't open the body with the title as a heading"));
        let mut out = Vec::new();
        sniff_orchestrator_body_title_heading(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    // ---- orchestrator Reporting passage (workspace-subject -> issue) ----

    #[test]
    fn exact_legacy_reporting_passage_is_auto_healed() {
        // A forked copy still carrying the exact shipped-then-legacy Reporting
        // passage: a deterministic swap, so one AutoHeal finding and no
        // needs-judgment, and the shared rewrite produces the new wording.
        let (legacy, replacement) = REPORTING_SUBJECT_REWRITE;
        let text = format!("# Orchestrator\n\n## Reporting\n\n{legacy}\n\nmore prose\n");
        let mut out = Vec::new();
        sniff_reporting_subject(&orch_entry(), &text, &mut out);
        assert_eq!(codes(&out), vec![REPORTING_SUBJECT_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);

        let healed = apply_reporting_subject_rewrite(&text);
        assert!(healed.contains(replacement), "rewrite didn't apply the new wording");
        assert!(!healed.contains(legacy), "rewrite left the legacy passage behind");
        // Idempotent: a second pass over the healed text finds nothing.
        let mut again = Vec::new();
        sniff_reporting_subject(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "healed text still trips the sniffer: {:?}", codes(&again));
    }

    #[test]
    fn customized_reporting_passage_is_left_alone() {
        // A copy the user edited away from the shipped wording: no exact match,
        // so no finding at all (the change is cosmetic — never needs-judgment),
        // and the shared rewrite is a no-op.
        let text = "# Orchestrator\n\n## Reporting\n\nLead each reply with a one-line summary. \
                    Format: whatever the user likes, e.g.\n\n    my-issue is done\n";
        let mut out = Vec::new();
        sniff_reporting_subject(&orch_entry(), text, &mut out);
        assert!(out.is_empty(), "a customized Reporting passage should not be flagged: {:?}", codes(&out));
        assert_eq!(apply_reporting_subject_rewrite(text), text, "rewrite mangled a customized copy");
    }

    /// Drift guard: the shipped default orchestrator template must carry the
    /// new issue-subject Reporting wording and none of the legacy workspace-
    /// subject wording, so a freshly-materialized project never trips this
    /// sniffer and the rewrite table can never diverge from what Shelbi ships.
    #[test]
    fn shipped_default_template_carries_the_new_reporting_wording() {
        let (legacy, replacement) = REPORTING_SUBJECT_REWRITE;
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(
            shipped.contains(replacement),
            "shipped orchestrator template lacks the new Reporting wording",
        );
        assert!(
            !shipped.contains(legacy),
            "shipped orchestrator template still carries the legacy Reporting wording",
        );
        let mut out = Vec::new();
        sniff_reporting_subject(&orch_entry(), shipped, &mut out);
        assert!(
            out.is_empty(),
            "shipped default template trips the Reporting-subject sniffer: {:?}",
            codes(&out),
        );
    }

    // ---- orchestrator local-issue guidance -------------------------------

    #[test]
    fn local_issues_sniffer_fires_on_the_old_template_and_not_the_new_one() {
        let old = pre_local_issues_template();
        assert!(!old.contains(ORCH_LOCAL_ISSUES_MARKER));
        let mut out = Vec::new();
        sniff_orchestrator_local_issues(&orch_entry(), &old, &mut out);
        assert_eq!(codes(&out), vec![ORCH_LOCAL_ISSUES_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        // The finding names every edit, the zenmode sentence included.
        for needle in [
            "issue add --local",
            "--tracked",
            "a line with no `owner=` is a local issue",
            "issue \
             track|untrack",
            "move-issues",
            "zenmode.md",
        ] {
            let needle = needle.split_whitespace().collect::<Vec<_>>().join(" ");
            let fix = out[0].proposed_fix.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(fix.contains(&needle), "proposed fix doesn't name {needle:?}: {fix}");
        }
        assert_ne!(
            needs_judgment_rationale(ORCH_LOCAL_ISSUES_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
            "the code has its own rationale"
        );

        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(shipped.contains(ORCH_LOCAL_ISSUES_MARKER));
        let mut out = Vec::new();
        sniff_orchestrator_local_issues(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));

        // Out of scope without `shelbi issue add`.
        let mut out = Vec::new();
        sniff_orchestrator_local_issues(&orch_entry(), "# Orchestrator\n", &mut out);
        assert!(out.is_empty());
    }

    // ---- orchestrator board-rules guidance --------------------------------

    #[test]
    fn board_rules_sniffer_fires_on_the_old_template_and_not_the_new_one() {
        let old = pre_board_rules_template();
        assert!(!old.contains(ORCH_BOARD_RULES_MARKER));
        assert!(old.contains("shelbi issue add"), "the old template is in scope");
        let mut out = Vec::new();
        sniff_orchestrator_board_rules(&orch_entry(), &old, &mut out);
        assert_eq!(codes(&out), vec![ORCH_BOARD_RULES_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        // The finding names every edit.
        let fix = out[0].proposed_fix.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            "issue add --rule <name>",
            "No board rule would show this issue",
            "issue-joined-board",
            "issue-left-board",
            "board-rules-changed",
            "shelbi issue why",
            "tracker rules list",
        ] {
            assert!(fix.contains(needle), "proposed fix doesn't name {needle:?}: {fix}");
        }
        assert_ne!(
            needs_judgment_rationale(ORCH_BOARD_RULES_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
            "the code has its own rationale"
        );

        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(shipped.contains(ORCH_BOARD_RULES_MARKER));
        let mut out = Vec::new();
        sniff_orchestrator_board_rules(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));

        // Out of scope without `shelbi issue add`.
        let mut out = Vec::new();
        sniff_orchestrator_board_rules(&orch_entry(), "# Orchestrator\n", &mut out);
        assert!(out.is_empty());
    }

    /// The full orchestrator pass over the pre-board-rules template raises
    /// the finding, and over the shipped template doesn't: the sniffer is
    /// wired in, and nothing else in the pass is upset by the new prose.
    #[test]
    fn board_rules_finding_comes_from_the_orchestrator_pass() {
        let dir = std::env::temp_dir().join(format!("shelbi-board-rules-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instructions.md");
        let fires = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let mut e = orch_entry();
            e.canonical_path = path.clone();
            let mut out = Vec::new();
            sniff_entry(&e, &mut out);
            find(&out, ORCH_BOARD_RULES_CODE).is_some()
        };
        assert!(fires(&pre_board_rules_template()));
        assert!(!fires(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Every passage the board-rules guidance added sits outside the
    /// heartbeat / awareness marker blocks, and the template's blocks stay
    /// balanced: each variant reads the same guidance.
    #[test]
    fn board_rules_guidance_is_shared_by_both_awareness_variants() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        for marker in ["shelbi:heartbeat", "shelbi:awareness"] {
            let open = shipped.matches(&format!("<!-- {marker}")).count();
            let close = shipped.matches(&format!("<!-- /{marker} -->")).count();
            assert_eq!(open, close, "{marker} blocks are balanced");
        }
        for (anchor, added) in BOARD_RULES_TEMPLATE_EDITS {
            assert!(!added.contains("<!--"), "an added passage carries no marker");
            let at = shipped.find(&format!("{anchor}{added}")).expect("the passage is shipped");
            let before = &shipped[..at];
            for marker in ["shelbi:heartbeat", "shelbi:awareness"] {
                let opened = before.matches(&format!("<!-- {marker}")).count();
                let closed = before.matches(&format!("<!-- /{marker} -->")).count();
                assert_eq!(opened, closed, "passage after {anchor:?} sits inside a {marker} block");
            }
        }
    }

    /// The shipped zen mode file carries the matching sentence the finding
    /// names, so a fresh project's two files agree.
    #[test]
    fn shipped_zenmode_says_local_issues_are_always_eligible() {
        let zen = shelbi_state::DEFAULT_ZENMODE.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            zen.contains("Local issues on a tracker project (issues kept off the tracker) are always yours, so they are always eligible."),
            "zenmode.md lacks the local-issue sentence"
        );
    }

    // ---- orchestrator tracker-ownership dispatch rules ------------------

    /// The shipped template as it stood before the tracker-ownership rule: each
    /// rewrite reversed, so the drift guard and the heal tests start from a real
    /// unedited legacy copy rather than a hand-written fragment.
    fn legacy_ownership_template() -> String {
        TRACKER_OWNERSHIP_REWRITES
            .iter()
            .fold(pre_local_issues_template(), |acc, (legacy, new)| {
                acc.replacen(new, legacy, 1)
            })
    }

    #[test]
    fn unedited_legacy_dispatch_rules_auto_heal_to_the_shipped_wording() {
        let legacy = legacy_ownership_template();
        assert!(!legacy.contains(TRACKER_OWNERSHIP_MARKER));
        let mut out = Vec::new();
        sniff_tracker_ownership_dispatch(&orch_entry(), &legacy, &mut out);
        assert_eq!(codes(&out), vec![TRACKER_OWNERSHIP_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);

        // The heal reproduces exactly what Shelbi ships, and is idempotent.
        let healed = apply_tracker_ownership_rewrites(&legacy);
        assert_eq!(healed, pre_local_issues_template());
        let mut again = Vec::new();
        sniff_tracker_ownership_dispatch(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "healed text still trips the sniffer: {:?}", codes(&again));
    }

    #[test]
    fn edited_dispatch_rules_are_needs_judgment_and_never_rewritten() {
        // The user reworded the ready-dispatch rule: no exact legacy passage, so
        // the change goes to the orchestrator for judgment and the shared
        // rewrite leaves the copy byte-for-byte alone.
        let edited = legacy_ownership_template().replace(
            "stalled by mistake.",
            "stalled by mistake, and ping me on Slack.",
        );
        let mut out = Vec::new();
        sniff_tracker_ownership_dispatch(&orch_entry(), &edited, &mut out);
        assert_eq!(codes(&out), vec![TRACKER_OWNERSHIP_JUDGMENT_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        assert_eq!(apply_tracker_ownership_rewrites(&edited), edited);
    }

    #[test]
    fn a_copy_without_a_ready_dispatch_rule_is_out_of_scope() {
        let text = "# Orchestrator\n\n## Reporting\n\nSay what changed.\n";
        let mut out = Vec::new();
        sniff_tracker_ownership_dispatch(&orch_entry(), text, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    /// Drift guard: the shipped template carries the ownership rule and both
    /// rewritten passages, never a legacy one, so a fresh project never trips
    /// the sniffer and the rewrite table can't diverge from what Shelbi ships.
    #[test]
    fn shipped_default_template_carries_the_tracker_ownership_rule() {
        let shipped = &pre_local_issues_template();
        assert!(shipped.contains(TRACKER_OWNERSHIP_MARKER));
        for (legacy, new) in TRACKER_OWNERSHIP_REWRITES {
            assert!(shipped.contains(new), "shipped template lacks: {new}");
            // The ready-rule rewrite appends to its legacy passage, so look for
            // the legacy text only outside the new one.
            assert!(
                !shipped.replace(new, "").contains(legacy),
                "shipped template still carries: {legacy}"
            );
        }
        let mut out = Vec::new();
        sniff_tracker_ownership_dispatch(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    // ---- orchestrator `claim=on_start` dispatch rule ---------------------

    fn legacy_claim_template() -> String {
        let (legacy, new) = CLAIM_ON_START_REWRITE;
        pre_local_issues_template().replacen(new, legacy, 1)
    }

    #[test]
    fn an_unedited_copy_without_claim_on_start_auto_heals_to_the_shipped_wording() {
        let legacy = legacy_claim_template();
        assert!(!legacy.contains(CLAIM_ON_START_MARKER));
        let mut out = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), &legacy, &mut out);
        assert_eq!(codes(&out), vec![CLAIM_ON_START_AUTOHEAL_CODE]);
        let healed = apply_claim_on_start_rewrite(&legacy);
        assert_eq!(healed, pre_local_issues_template());
        let mut again = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "{:?}", codes(&again));

        // A copy from before the ownership rule too heals in one pass: the
        // ownership heal runs first, then this one.
        let older = TRACKER_OWNERSHIP_REWRITES
            .iter()
            .fold(legacy.clone(), |acc, (legacy, new)| acc.replacen(new, legacy, 1));
        assert!(!older.contains(TRACKER_OWNERSHIP_MARKER));
        let mut out = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), &older, &mut out);
        assert_eq!(codes(&out), vec![CLAIM_ON_START_AUTOHEAL_CODE]);
        let healed = apply_claim_on_start_rewrite(&apply_tracker_ownership_rewrites(&older));
        assert_eq!(healed, pre_local_issues_template());
    }

    #[test]
    fn an_edited_ownership_paragraph_without_claim_on_start_is_needs_judgment() {
        let edited = legacy_claim_template().replace(
            "where every issue is\n  yours.",
            "where every issue is\n  yours (mine too).",
        );
        let mut out = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), &edited, &mut out);
        assert_eq!(codes(&out), vec![CLAIM_ON_START_JUDGMENT_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        assert_eq!(apply_claim_on_start_rewrite(&edited), edited);
        // Out of scope without a ready-dispatch rule.
        let mut out = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), "# Orchestrator\n", &mut out);
        assert!(out.is_empty());
    }

    #[test]
    fn shipped_default_template_carries_the_claim_on_start_rule() {
        let shipped = &pre_local_issues_template();
        assert!(shipped.contains(CLAIM_ON_START_REWRITE.1));
        assert!(shipped.contains(shelbi_state::ownership::CLAIM_ON_START), "the token the daemon writes");
        let mut out = Vec::new();
        sniff_claim_on_start_dispatch(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    // ---- orchestrator Zen carve-outs --------------------------------------

    #[test]
    fn an_unedited_copy_with_the_flat_rules_auto_heals_to_the_shipped_wording() {
        let legacy = pre_zen_carveouts_template();
        assert!(!legacy.contains(ZEN_CARVEOUTS_MARKER));
        assert!(legacy.contains("- Don't auto-promote `backlog` → `ready`. Triage belongs to the user.\n"));
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), &legacy, &mut out);
        assert_eq!(codes(&out), vec![ZEN_CARVEOUTS_AUTOHEAL_CODE]);
        assert_eq!(out[0].classification, Classification::AutoHeal);

        let healed = apply_zen_carveout_rewrites(&legacy);
        assert_eq!(healed, shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS);
        let mut again = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), &healed, &mut again);
        assert!(again.is_empty(), "{:?}", codes(&again));
        assert_eq!(apply_zen_carveout_rewrites(&healed), healed, "idempotent");
    }

    #[test]
    fn a_copy_predating_local_issues_still_heals_its_zen_carveouts() {
        // The parenthetical is followed by nothing (no local-issue paragraph),
        // and the old `tasks` wording of the bullet: still unedited.
        let older = pre_local_issues_template().replacen(
            "- Don't move issues into `done`",
            "- Don't move tasks into `done`",
            1,
        );
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), &older, &mut out);
        assert_eq!(codes(&out), vec![ZEN_CARVEOUTS_AUTOHEAL_CODE]);
        let healed = apply_zen_carveout_rewrites(&older);
        for (_, new) in ZEN_CARVEOUT_REWRITES {
            assert!(healed.contains(new), "missing: {new}");
        }
        assert!(!healed.contains("Triage belongs to the user"));
        assert!(!healed.contains("(Don't\n  auto-promote"));
    }

    #[test]
    fn edited_zen_carveout_lines_are_needs_judgment_and_never_rewritten() {
        // The user reworded the `done` bullet; the parenthetical is untouched.
        let edited = pre_zen_carveouts_template().replacen(
            "- Don't move issues into `done` — that's the user's accept signal.\n",
            "- Never move issues into `done` — that's the user's accept signal.\n",
            1,
        );
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), &edited, &mut out);
        assert_eq!(codes(&out), vec![ZEN_CARVEOUTS_JUDGMENT_CODE]);
        assert_eq!(out[0].classification, Classification::NeedsJudgment);
        assert_eq!(apply_zen_carveout_rewrites(&edited), edited, "an edited copy is left alone");
        assert_ne!(
            needs_judgment_rationale(ZEN_CARVEOUTS_JUDGMENT_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
            "the code has its own rationale"
        );

        // A copy whose user removed both rules entirely is out of scope.
        let removed = ZEN_CARVEOUT_REWRITES
            .iter()
            .fold(pre_zen_carveouts_template(), |acc, (forms, _)| acc.replacen(forms[0], "", 1));
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), &removed, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), "# Orchestrator\n", &mut out);
        assert!(out.is_empty());
    }

    /// Drift guard: a freshly scaffolded project carries the Zen-off / Zen-on
    /// wording in both places and none of the flat rules.
    #[test]
    fn shipped_default_template_carries_the_zen_carveouts() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        for (forms, new) in ZEN_CARVEOUT_REWRITES {
            assert!(shipped.contains(new), "shipped template lacks: {new}");
            for legacy in forms {
                assert!(!shipped.contains(legacy), "shipped template still has: {legacy}");
            }
        }
        for fragment in ["Don't move issues into `done`", "Don't auto-promote", "(Don't\n  auto-promote"] {
            assert!(!shipped.contains(fragment), "shipped template still has: {fragment}");
        }
        let mut out = Vec::new();
        sniff_orchestrator_zen_carveouts(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    // ---- orchestrator agent-owned active dispatch -----------------------

    #[test]
    fn reaction_rules_without_active_dispatch_are_needs_judgment() {
        // A pre-fix reaction-rules section: covers `ready` and `handoff` but
        // never keys on an `active` move, so it predates the agent-owned active
        // gate dispatch rule.
        let text = "# Orchestrator\n\n## Reaction rules\n\n- `to_category=ready` → dispatch a \
                    free workspace.\n- `to_category=handoff` → reload the freed slot.\n\n\
                    ## Next section\n";
        let mut out = Vec::new();
        sniff_orchestrator_active_dispatch(&orch_entry(), text, &mut out);
        let f = find(&out, "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn reaction_rules_with_active_dispatch_are_clean() {
        let text = "## Reaction rules\n\n- `task=<id> ... to_category=active` with no `agent=` \
                    → launch the agent-owned gate's agent.\n\n## Next\n";
        let mut out = Vec::new();
        sniff_orchestrator_active_dispatch(&orch_entry(), text, &mut out);
        assert!(
            find(&out, "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING").is_none(),
            "a section that dispatches an active gate should not be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn reaction_rules_absent_is_not_flagged() {
        // A heavily-customized prompt with no such section: the absence sniff
        // fires only when the header is present but silent on active moves.
        let text = "# Custom orchestrator\n\n## My own scheduling notes\n\nno mention here\n";
        let mut out = Vec::new();
        sniff_orchestrator_active_dispatch(&orch_entry(), text, &mut out);
        assert!(find(&out, "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING").is_none());
    }

    /// Drift guard: the shipped default orchestrator template must carry the
    /// agent-owned active dispatch rule, so a freshly-materialized project never
    /// trips this sniffer. If this fails, the template's `Reaction rules`
    /// section lost (or never had) the `to_category=active` dispatch bullet.
    #[test]
    fn shipped_default_template_does_not_trip_the_active_dispatch_sniffer() {
        let mut out = Vec::new();
        sniff_orchestrator_active_dispatch(
            &orch_entry(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING").is_none(),
            "shipped default template trips the active-dispatch sniffer: {:?}",
            codes(&out),
        );
        // Guard the sniffer's own precondition: if the heading is ever renamed
        // in the template the sniff silently stops firing, so assert the section
        // it keys on is present in the shipped default.
        assert!(
            markdown_section(
                shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
                REACTION_RULES_SECTION_HEADING,
            )
            .is_some(),
            "shipped default template no longer has a `{REACTION_RULES_SECTION_HEADING}` \
             section — the sniffer's absence check is now dead",
        );
    }

    // ---- waiting is not a free signal ------------------------------------

    #[test]
    fn reaction_rules_without_the_waiting_rule_are_needs_judgment() {
        let text = "- `project=<you> workspace=<name> working -> awaiting_input` or \
                    `... -> idle` → this workspace just became free.\n";
        let mut out = Vec::new();
        sniff_orchestrator_waiting_not_free(&orch_entry(), text, &mut out);
        let f = find(&out, "ORCH_WAITING_NOT_FREE_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
    }

    #[test]
    fn reaction_rules_with_the_waiting_rule_are_clean_however_wrapped() {
        for text in [
            "- `working -> awaiting_input` → free.\n- `working -> waiting` → **`-> waiting` is \
             not a free signal.**\n",
            "- `working -> awaiting_input` → free.\n- `-> waiting` is not a\n  free signal.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_waiting_not_free(&orch_entry(), text, &mut out);
            assert!(find(&out, "ORCH_WAITING_NOT_FREE_MISSING").is_none(), "{:?}", codes(&out));
        }
    }

    #[test]
    fn a_copy_without_workspace_reaction_rules_is_not_flagged() {
        let text = "# Custom orchestrator\n\nno reaction rules here\n";
        let mut out = Vec::new();
        sniff_orchestrator_waiting_not_free(&orch_entry(), text, &mut out);
        assert!(find(&out, "ORCH_WAITING_NOT_FREE_MISSING").is_none());
    }

    /// Drift guard: the shipped template carries the rule (and the anchor), so
    /// a fresh project never trips the sniffer.
    #[test]
    fn shipped_default_template_does_not_trip_the_waiting_sniffer() {
        let template = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(template.contains(WAITING_NOT_FREE_ANCHOR), "anchor gone from the template");
        let flat = template.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(flat.contains(WAITING_NOT_FREE_MARKER_FLAT), "marker gone from the template");
        let mut out = Vec::new();
        sniff_orchestrator_waiting_not_free(&orch_entry(), template, &mut out);
        assert!(find(&out, "ORCH_WAITING_NOT_FREE_MISSING").is_none());
    }

    // ---- heartbeat idle_workspaces review exclusion ---------------------

    #[test]
    fn idle_workspaces_definition_without_review_exclusion_is_needs_judgment() {
        // A pre-fix heartbeat definition: defines the count as "how many
        // workspaces have no active-category issue" with no review-slot
        // exclusion, so it predates the dev-pool fix.
        let text = "# Orchestrator\n\n- `heartbeat` — `idle_workspaces` is how many workspaces \
                    have no active-category issue. See the reaction rule.\n";
        let mut out = Vec::new();
        sniff_heartbeat_idle_workspaces_review_exclusion(&orch_entry(), text, &mut out);
        let f = find(&out, "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
    }

    #[test]
    fn idle_workspaces_definition_with_review_exclusion_is_clean() {
        let text = "- `heartbeat` — `idle_workspaces` is how many dev workspaces have no \
                    active-category issue; `review`-tagged slots are excluded from this count.\n";
        let mut out = Vec::new();
        sniff_heartbeat_idle_workspaces_review_exclusion(&orch_entry(), text, &mut out);
        assert!(
            find(&out, "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING").is_none(),
            "a definition that excludes review slots should not be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn idle_workspaces_definition_absent_is_not_flagged() {
        // A heavily-customized prompt that never defines the count: the absence
        // sniff keys on the definition anchor, so it stays silent here.
        let text = "# Custom orchestrator\n\n## My own scheduling notes\n\nno heartbeat prose\n";
        let mut out = Vec::new();
        sniff_heartbeat_idle_workspaces_review_exclusion(&orch_entry(), text, &mut out);
        assert!(find(&out, "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING").is_none());
    }

    /// Drift guard: the shipped default orchestrator template must carry the
    /// review-slot exclusion in its `idle_workspaces` definition, so a
    /// freshly-materialized project never trips this sniffer. If this fails, the
    /// template's heartbeat prose lost (or never had) the exclusion note.
    #[test]
    fn shipped_default_template_does_not_trip_the_idle_workspaces_sniffer() {
        let mut out = Vec::new();
        sniff_heartbeat_idle_workspaces_review_exclusion(
            &orch_entry(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "ORCH_HEARTBEAT_IDLE_REVIEW_EXCLUSION_MISSING").is_none(),
            "shipped default template trips the idle_workspaces sniffer: {:?}",
            codes(&out),
        );
        // Guard the sniffer's precondition: if the definition anchor is ever
        // reworded in the template the sniff silently stops firing, so assert
        // the anchor it keys on is present in the shipped default.
        assert!(
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS
                .contains(IDLE_WORKSPACES_DEFINITION_ANCHOR),
            "shipped default template no longer carries the `idle_workspaces` definition anchor \
             — the sniffer's absence check is now dead",
        );
    }

    // ---- `shelbi job log` guidance ---------------------------------------

    #[test]
    fn job_guidance_without_job_log_is_needs_judgment() {
        let text = "# Orchestrator\n\n- Run long commands with `shelbi job run -- <cmd>`.\n";
        let mut out = Vec::new();
        sniff_orchestrator_job_log(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_JOB_LOG_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 3);

        // Current guidance, or none at all, is clean.
        for clean in [
            "Run `shelbi job run -- x`, then `shelbi job log <id> -n 20`.\n",
            "# Orchestrator\n\nNo jobs here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_job_log(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_JOB_LOG_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
    }

    // ---- serving the website on review workspaces --------------------------

    #[test]
    fn review_setup_without_serving_is_needs_judgment() {
        let text = "# Orchestrator\n\nAdd it:\n\n    shelbi workspace add review --tag review\n";
        let mut out = Vec::new();
        sniff_orchestrator_review_serve_setup(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_REVIEW_SERVE_SETUP_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        assert_eq!(f.location.line, 5);

        // A copy with the step, or one that never adds a review workspace, is clean.
        for clean in [
            format!("{text}\nThen run `{ORCH_REVIEW_SERVE_SETUP_MARKER}`.\n"),
            "# Orchestrator\n\nNo review workspaces here.\n".to_string(),
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_review_serve_setup(&orch_entry(), &clean, &mut out);
            assert!(out.is_empty(), "{clean}: {:?}", codes(&out));
        }
    }

    /// Drift guard: the shipped orchestrator template carries the step.
    #[test]
    fn shipped_orchestrator_does_not_trip_the_review_serve_setup_sniffer() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(shipped.contains("--tag review"), "the sniffer's trigger left the template");
        let mut out = Vec::new();
        sniff_orchestrator_review_serve_setup(&orch_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    /// Drift guard: the shipped orchestrator template teaches `shelbi job log`.
    #[test]
    fn shipped_orchestrator_does_not_trip_the_job_log_sniffer() {
        let mut out = Vec::new();
        sniff_orchestrator_job_log(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(find(&out, ORCH_JOB_LOG_CODE).is_none(), "{:?}", codes(&out));
        assert!(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains("shelbi job run"));
    }

    // ---- Codex batch acknowledged by the bridge -------------------------------

    #[test]
    fn codex_batch_that_names_a_drain_is_needs_judgment() {
        // The pre-fix shipped wording, reflowed across lines as it was.
        let text = "# Orchestrator\n\nThese lines reach you. A Codex\norchestrator receives them \
                    in its thread as a `[SHELBI_EVENT_BATCH]` that names\nthe one command to run \
                    for it.\n";
        let mut out = Vec::new();
        sniff_orchestrator_codex_batch_ack(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_CODEX_BATCH_DRAIN_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 4);

        let mut out = Vec::new();
        sniff_orchestrator_codex_batch_ack(&orch_entry(), "# Orchestrator\n\nNo batches.\n", &mut out);
        assert!(find(&out, ORCH_CODEX_BATCH_DRAIN_CODE).is_none(), "{:?}", codes(&out));
    }

    /// Drift guard: the shipped template says the bridge records the batch.
    #[test]
    fn shipped_orchestrator_does_not_trip_the_codex_batch_sniffer() {
        let mut out = Vec::new();
        sniff_orchestrator_codex_batch_ack(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(find(&out, ORCH_CODEX_BATCH_DRAIN_CODE).is_none(), "{:?}", codes(&out));
        assert!(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains("[SHELBI_EVENT_BATCH]"));
    }

    // ---- changelog attachments ---------------------------------------------

    #[test]
    fn a_changelog_rule_without_attachments_is_needs_judgment() {
        let text = "# Orchestrator\n\n## Changelog\n\n    shelbi changelog add --title x\n";
        let mut out = Vec::new();
        sniff_orchestrator_changelog_attachments(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_CHANGELOG_ATTACHMENTS_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 5);
        assert!(!f.rationale.is_empty());
        for clean in [
            "## Changelog\n\n    shelbi changelog add --image shot.png\n",
            "## Changelog\n\nRun shelbi changelog add, then shelbi changelog attach <id>.\n",
            // No rule at all: the append sniffer owns it.
            "# Orchestrator\n\nNo changelog here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_changelog_attachments(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_CHANGELOG_ATTACHMENTS_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
    }

    #[test]
    fn a_changelog_rule_without_the_setup_note_is_needs_judgment() {
        let text = "# Orchestrator\n\n## Changelog\n\n    shelbi changelog add --title x\n";
        let mut out = Vec::new();
        sniff_orchestrator_changelog_setup(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_CHANGELOG_SETUP_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 5);
        assert!(!f.rationale.is_empty());
        for clean in [
            "## Changelog\n\nSkip it until `shelbi changelog init`.\n\n    shelbi changelog add\n",
            "# Orchestrator\n\nNo changelog here.\n",
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_changelog_setup(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_CHANGELOG_SETUP_CODE).is_none(), "{:?}", codes(&out));
        }
    }

    #[test]
    fn a_changelog_rule_without_releases_is_needs_judgment() {
        let text = "# Orchestrator\n\n## Changelog\n\n    shelbi changelog add --image x.png\n";
        let mut out = Vec::new();
        sniff_orchestrator_changelog_releases(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_CHANGELOG_RELEASES_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 5);
        assert!(!f.rationale.is_empty());
        for clean in [
            "## Changelog\n\n    shelbi changelog add\n\nSet releases.tags to the release tags.\n",
            // No rule at all: the append sniffer owns it.
            "# Orchestrator\n\nNo changelog here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_changelog_releases(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_CHANGELOG_RELEASES_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
        // The shipped template, and the section the append heal writes, are
        // current.
        let mut out = Vec::new();
        sniff_orchestrator_changelog_releases(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
        assert!(shipped_changelog_section().contains("releases.tags"));
        let healed = append_changelog_section("# Orchestrator\n\nDispatch.\n");
        let mut out = Vec::new();
        sniff_orchestrator_changelog_releases(&orch_entry(), &healed, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    /// Drift guard: the shipped template (and so the section the append heal
    /// writes) carries the attachment guidance.
    #[test]
    fn shipped_orchestrator_does_not_trip_the_changelog_attachments_sniffer() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let mut out = Vec::new();
        sniff_orchestrator_changelog_attachments(&orch_entry(), shipped, &mut out);
        assert!(find(&out, ORCH_CHANGELOG_ATTACHMENTS_CODE).is_none(), "{:?}", codes(&out));
        assert!(shipped_changelog_section().contains("--image <file>[:<alt>]"));
        let healed = append_changelog_section("# Orchestrator\n\nDispatch.\n");
        let mut out = Vec::new();
        sniff_orchestrator_changelog_attachments(&orch_entry(), &healed, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
    }

    // ---- job estimates ----------------------------------------------------

    #[test]
    fn job_guidance_without_job_estimates_is_needs_judgment() {
        let text = "# Orchestrator\n\n- Run `shelbi job run -- <cmd>`; read `shelbi job log <id>`.\n";
        let mut out = Vec::new();
        sniff_orchestrator_job_estimate(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_JOB_ESTIMATE_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 3);
        for clean in [
            "Run `shelbi job run --estimate 10m -- x`; revise with `shelbi job estimate <id> 20m`.\n",
            "# Orchestrator\n\nNo jobs here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_job_estimate(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_JOB_ESTIMATE_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
    }

    // ---- worker jobs --------------------------------------------------------

    #[test]
    fn job_guidance_without_worker_jobs_is_needs_judgment() {
        let text = "# Orchestrator\n\n- Run `shelbi job run --estimate 5m -- <cmd>`.\n";
        let mut out = Vec::new();
        sniff_orchestrator_worker_jobs(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_WORKER_JOBS_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
        for clean in [
            "Run `shelbi job run -- x`. Jobs a worker started report to that worker.\n",
            "Run `shelbi job run -- x`; ones marked `by <workspace>` aren't yours.\n",
            "# Orchestrator\n\nNo jobs here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_worker_jobs(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_WORKER_JOBS_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
        let mut out = Vec::new();
        sniff_orchestrator_worker_jobs(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(find(&out, ORCH_WORKER_JOBS_CODE).is_none(), "shipped default trips it: {:?}", codes(&out));
    }

    // ---- restarts -----------------------------------------------------------

    #[test]
    fn a_handoff_in_the_system_prompt_is_needs_judgment() {
        // As shipped until now, wrapped where it was.
        let shipped = "## Handoff\n\nThe file is one-shot. The next instance reads it into its system prompt\n\
                       as a `<system-reminder>` block and deletes it after ingestion.\n";
        let wrapped = "When YOU start and see a block at the end\nof your system prompt with handoff content, use it.\n";
        for old in [shipped, wrapped] {
            let mut out = Vec::new();
            sniff_orchestrator_restarts(&orch_entry(), old, &mut out);
            let f = find(&out, ORCH_RESTARTS_CODE).expect("finding");
            assert_eq!(f.classification, Classification::NeedsJudgment);
            assert!(!f.rationale.is_empty());
        }
        for clean in [
            format!("{shipped}\nRedo the steps whenever Shelbi says it restarted you.\n"),
            "# Orchestrator\n\nNo handoff here.\n".to_string(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.to_string(),
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_restarts(&orch_entry(), &clean, &mut out);
            assert!(find(&out, ORCH_RESTARTS_CODE).is_none(), "{:?}", codes(&out));
        }
    }

    // ---- dialog keys --------------------------------------------------------

    #[test]
    fn dialog_rules_without_session_key_are_needs_judgment() {
        let text = "# Orchestrator\n\n## Reaction rules\n\n- `reason=dialog:*` lines mean a worker is blocked.\n";
        let mut out = Vec::new();
        sniff_orchestrator_dialog_keys(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_DIALOG_KEYS_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
        for clean in [
            "## Reaction rules\n\nClose a notice with `shelbi session key <name> Escape`.\n",
            "# Orchestrator\n\nNo reaction rules here.\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_dialog_keys(&orch_entry(), clean, &mut out);
            assert!(find(&out, ORCH_DIALOG_KEYS_CODE).is_none(), "{clean}: {:?}", codes(&out));
        }
        let mut out = Vec::new();
        sniff_orchestrator_dialog_keys(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(find(&out, ORCH_DIALOG_KEYS_CODE).is_none(), "shipped default trips it: {:?}", codes(&out));
    }

    #[test]
    fn a_dialog_rule_without_the_auto_mode_setup_kind_is_needs_judgment() {
        let sniff = |text: &str| {
            let mut out = Vec::new();
            sniff_orchestrator_auto_mode_setup(&orch_entry(), text, &mut out);
            out
        };
        let out = sniff("## Reaction rules\n\n- `dialog:notice` is a one-time notice. Any other kind is a decision.\n");
        let f = find(&out, ORCH_AUTO_MODE_SETUP_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
        for clean in [
            "- `dialog:notice` ... `dialog:auto-mode-setup` is closed by Shelbi.\n",
            // No dialog rule at all is ORCH_DIALOG_KEYS_MISSING's to report.
            "## Reaction rules\n\nNothing on dialogs.\n",
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
        ] {
            assert!(sniff(clean).is_empty(), "{:?}", codes(&sniff(clean)));
        }
    }

    // ---- first-boot agent instruction files ----------------------------------

    /// The orchestrator template as it shipped before the agent-files step:
    /// no section, and the bootstrap pointer naming only the workspace
    /// interview.
    fn template_before_agent_files() -> String {
        let t = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let section = format!("{}\n\n", shipped_first_boot_agent_files_section());
        assert!(t.contains(&section), "the template carries the section as the healer inserts it");
        assert!(t.contains(shipped_first_boot_pointer()));
        assert!(!t.contains(LEGACY_FIRST_BOOT_POINTER));
        t.replace(&section, "").replace(shipped_first_boot_pointer(), LEGACY_FIRST_BOOT_POINTER)
    }

    #[test]
    fn first_boot_without_agent_files_step_is_auto_healed_into_the_shipped_template() {
        let old = template_before_agent_files();
        let mut out = Vec::new();
        sniff_orchestrator_first_boot_agent_files(&orch_entry(), &old, &mut out);
        let f = find(&out, ORCH_FIRST_BOOT_AGENT_FILES_CODE).expect("finding");
        assert_eq!(f.classification, Classification::AutoHeal);
        assert!(find(&out, ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE).is_none());
        assert_eq!(
            old.lines().nth(f.location.line - 1),
            Some(ORCH_FIRST_BOOT_WORKSPACES_HEADING),
            "anchored on the workspace interview"
        );

        // An unedited copy heals into exactly what a new project gets.
        let healed = insert_first_boot_agent_files_section(&old);
        assert_eq!(healed, shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS);
        // Idempotent: nothing left to find or insert.
        let mut out = Vec::new();
        sniff_orchestrator_first_boot_agent_files(&orch_entry(), &healed, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));
        assert_eq!(insert_first_boot_agent_files_section(&healed), healed);
    }

    #[test]
    fn first_boot_agent_files_insert_keeps_an_edited_copy_as_written() {
        let text = "# Orchestrator\n\nOn an empty pool, do first boot below.\n\n\
                    ## First-boot workspace provisioning\n\nMake three workspaces named after birds.\n";
        let mut out = Vec::new();
        sniff_orchestrator_first_boot_agent_files(&orch_entry(), text, &mut out);
        assert_eq!(
            find(&out, ORCH_FIRST_BOOT_AGENT_FILES_CODE).map(|f| f.classification),
            Some(Classification::AutoHeal)
        );
        let healed = insert_first_boot_agent_files_section(text);
        let section = shipped_first_boot_agent_files_section();
        assert_eq!(
            healed,
            format!(
                "# Orchestrator\n\nOn an empty pool, do first boot below.\n\n{section}\n\n\
                 ## First-boot workspace provisioning\n\nMake three workspaces named after birds.\n"
            ),
            "only the section is added; the user's pointer and interview stay as written"
        );
        for needle in [
            "ln -s CLAUDE.md AGENTS.md",
            "ln -s AGENTS.md CLAUDE.md",
            "**Interactive sessions only.**",
            "**before** creating any workspace",
        ] {
            assert!(section.contains(needle), "section lacks {needle:?}");
        }
    }

    #[test]
    fn rewritten_first_boot_needs_judgment_and_others_are_left_alone() {
        let text = "# Orchestrator\n\n## Getting started\n\nOn first boot, ask how many workspaces to make.\n";
        let mut out = Vec::new();
        sniff_orchestrator_first_boot_agent_files(&orch_entry(), text, &mut out);
        let f = find(&out, ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
        assert!(!f.rationale.starts_with("This form is ambiguous"), "has its own rationale");
        assert_eq!(f.location.line, 5);
        assert!(find(&out, ORCH_FIRST_BOOT_AGENT_FILES_CODE).is_none());
        assert_eq!(insert_first_boot_agent_files_section(text), text, "nothing to insert before");

        for clean in [
            // No first boot at all: predates first-boot provisioning.
            "# Orchestrator\n\n## Reaction rules\n\nReact.\n",
            // The step in the user's own words.
            "## First-boot workspace provisioning\n\nFirst `ln -s AGENTS.md CLAUDE.md` if needed.\n",
            // The heading, kept with an edited body.
            "## First-boot agent instruction files\n\nWe manage these by hand.\n\n\
             ## First-boot workspace provisioning\n\nTwo.\n",
            "",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_first_boot_agent_files(&orch_entry(), clean, &mut out);
            assert!(out.is_empty(), "{clean:?}: {:?}", codes(&out));
            assert_eq!(insert_first_boot_agent_files_section(clean), clean);
        }
        let mut out = Vec::new();
        sniff_orchestrator_first_boot_agent_files(&orch_entry(), shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, &mut out);
        assert!(out.is_empty(), "shipped default trips it: {:?}", codes(&out));
    }

    // ---- first-boot project icon ---------------------------------------------

    #[test]
    fn first_boot_without_the_icon_step_is_auto_healed_into_the_shipped_template() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let icon = format!("{}\n\n", shipped_first_boot_icon_section());
        assert!(shipped.contains(&icon) && shipped.contains(shipped_first_boot_pointer()));
        // As it shipped just before the icon step, and before the agent-files
        // step too.
        let before_icon =
            shipped.replace(&icon, "").replace(shipped_first_boot_pointer(), LEGACY_FIRST_BOOT_POINTER_NO_ICON);
        let before_both = template_before_agent_files().replace(&icon, "");
        for (old, anchor) in
            [(before_icon, ORCH_FIRST_BOOT_AGENT_FILES_HEADING), (before_both, ORCH_FIRST_BOOT_WORKSPACES_HEADING)]
        {
            let mut out = Vec::new();
            sniff_orchestrator_first_boot_icon(&orch_entry(), &old, &mut out);
            let f = find(&out, ORCH_FIRST_BOOT_ICON_CODE).expect("finding");
            assert_eq!((f.classification, out.len()), (Classification::AutoHeal, 1));
            assert_eq!(old.lines().nth(f.location.line - 1), Some(anchor));

            // The healers' order: the agent files, then the icon.
            let healed = insert_first_boot_icon_section(&insert_first_boot_agent_files_section(&old));
            assert_eq!(healed, shipped, "an unedited copy heals into what a new project gets");
            let mut out = Vec::new();
            sniff_orchestrator_first_boot_icon(&orch_entry(), &healed, &mut out);
            assert!(out.is_empty(), "{:?}", codes(&out));
            assert_eq!(insert_first_boot_icon_section(&healed), healed);
        }
    }

    #[test]
    fn a_rewritten_first_boot_gets_the_icon_step_by_judgment_and_others_are_left_alone() {
        let sniff = |text: &str| {
            let mut out = Vec::new();
            sniff_orchestrator_first_boot_icon(&orch_entry(), text, &mut out);
            out
        };
        let text = "# Orchestrator\n\n## Getting started\n\nOn first boot, ask how many workspaces to make.\n";
        let out = sniff(text);
        let f = find(&out, ORCH_FIRST_BOOT_ICON_EDITED_CODE).expect("finding");
        assert_eq!((f.classification, f.location.line, out.len()), (Classification::NeedsJudgment, 5, 1));
        assert!(!f.rationale.is_empty() && !f.rationale.starts_with("This form is ambiguous"));
        assert_eq!(insert_first_boot_icon_section(text), text, "nothing to insert before");

        let edited = "On an empty pool, do first boot below.\n\n## First-boot workspace provisioning\n\nThree birds.\n";
        assert_eq!(
            insert_first_boot_icon_section(edited),
            format!(
                "On an empty pool, do first boot below.\n\n{}\n\n## First-boot workspace provisioning\n\nThree birds.\n",
                shipped_first_boot_icon_section()
            ),
            "only the section is added"
        );
        for clean in [
            "# Orchestrator\n\n## Reaction rules\n\nReact.\n",
            "## First-boot workspace provisioning\n\nNever touch `shelbi project icon`.\n",
            "",
        ] {
            assert!(sniff(clean).is_empty(), "{clean:?}");
            assert_eq!(insert_first_boot_icon_section(clean), clean);
        }
    }

    /// Drift guard: the shipped orchestrator template teaches job estimates
    /// and reacts to the job `overdue` line.
    #[test]
    fn shipped_orchestrator_does_not_trip_the_job_estimate_sniffer() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let mut out = Vec::new();
        sniff_orchestrator_job_estimate(&orch_entry(), shipped, &mut out);
        assert!(find(&out, ORCH_JOB_ESTIMATE_CODE).is_none(), "{:?}", codes(&out));
        assert!(shipped.contains("--estimate <duration> -- <command>"));
        assert!(shipped.contains("`project=<you> job id=<j> overdue ...`"));
        // Both live in the awareness (v2) composition, where jobs exist.
        let v2 = shelbi_state::select_awareness_variant(shipped, shelbi_core::AwarenessMode::Awareness);
        assert!(v2.contains("shelbi job estimate <id> <duration>") && v2.contains("job_overdue"));
    }

    // ---- deprecated `shelbi task` board command -------------------------

    fn zen_entry() -> InventoryEntry {
        entry("project.demo.zenmode", "project:demo", SurfaceFormat::Markdown)
    }

    #[test]
    fn forked_prose_still_calling_shelbi_task_is_needs_judgment() {
        let text = "# Zen\n\nFor ones you promote, run `shelbi task move <id> --to todo`.\n";
        let mut out = Vec::new();
        sniff_deprecated_task_command(&zen_entry(), text, &mut out);
        let f = find(&out, "INSTRUCTIONS_TASK_COMMAND_RENAMED").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        // Anchored to where the deprecated wording first appears, not 1:1.
        assert_eq!(f.location.line, 3);
    }

    #[test]
    fn prose_using_shelbi_issue_is_clean() {
        let text = "# Zen\n\nFor ones you promote, run `shelbi issue move <id> --to todo`.\n";
        let mut out = Vec::new();
        sniff_deprecated_task_command(&zen_entry(), text, &mut out);
        assert!(
            find(&out, "INSTRUCTIONS_TASK_COMMAND_RENAMED").is_none(),
            "renamed prose should not be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn preserved_task_contract_tokens_do_not_trip_the_rename_sniffer() {
        // The board unit's cross-boundary contracts keep the word "task" and must
        // NOT look like the deprecated command: the on-disk `tasks/` path, the
        // `task=` event field, and the `task` workflow name. None is `shelbi task `.
        let text = "Cards live under `~/.shelbi/projects/<p>/tasks/`; events log \
                    `task=<id>` lines; the default `task` workflow gates review.\n";
        let mut out = Vec::new();
        sniff_deprecated_task_command(&orch_entry(), text, &mut out);
        assert!(
            find(&out, "INSTRUCTIONS_TASK_COMMAND_RENAMED").is_none(),
            "preserved contract tokens (tasks/, task=, `task` workflow) tripped the \
             command-rename sniffer: {:?}",
            codes(&out),
        );
    }

    /// Drift guard: the shipped orchestrator + zenmode defaults must speak the
    /// renamed `shelbi issue` command, so a freshly-materialized project never
    /// trips this sniffer. If this fails, a shipped template regressed to the
    /// old `shelbi task` spelling.
    #[test]
    fn shipped_defaults_do_not_trip_the_task_command_rename_sniffer() {
        for text in [
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            shelbi_state::DEFAULT_ZENMODE,
        ] {
            let mut out = Vec::new();
            sniff_deprecated_task_command(&orch_entry(), text, &mut out);
            assert!(
                find(&out, "INSTRUCTIONS_TASK_COMMAND_RENAMED").is_none(),
                "a shipped default still calls `shelbi task`: {:?}",
                codes(&out),
            );
        }
    }

    // ---- zenmode pr-create published-head guidance ----------------------

    #[test]
    fn zenmode_without_published_head_flag_is_needs_judgment() {
        // A forked pre-guidance copy: it drives `zen pr-create` with the full
        // provenance flags but never mentions the published-head pin.
        let text = "# Zen\n\nline\n\nRun `shelbi zen pr-create <task-id> --match-repository \
                    <repository> --match-head-commit <head_sha>` to open the PR.\n";
        let mut out = Vec::new();
        sniff_zen_pr_create_published_head(&zen_entry(), text, &mut out);
        let f = find(&out, "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment findings carry a rationale");
        // Anchored to where the pr-create command first appears, not 1:1.
        assert_eq!(f.location.line, 5);
    }

    #[test]
    fn zenmode_with_published_head_flag_is_clean() {
        let text = "# Zen\n\nRun `shelbi zen pr-create <task-id> --match-head-commit <head_sha>`, \
                    and also pass `--match-published-head-commit <published_head_sha>`.\n";
        let mut out = Vec::new();
        sniff_zen_pr_create_published_head(&zen_entry(), text, &mut out);
        assert!(
            find(&out, "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING").is_none(),
            "a copy carrying the published-head guidance should be clean: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn zenmode_without_pr_create_step_is_not_flagged() {
        // A heavily-customized copy that doesn't drive pr-create at all isn't
        // hitting this dead-end, so it must not be surfaced.
        let text = "# Zen\n\nWe merge by hand with `gh pr merge`.\n";
        let mut out = Vec::new();
        sniff_zen_pr_create_published_head(&zen_entry(), text, &mut out);
        assert!(
            find(&out, "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING").is_none(),
            "a copy with no pr-create step must not be flagged: {:?}",
            codes(&out),
        );
    }

    /// Drift guard: the shipped default `zenmode.md` must carry the
    /// published-head guidance, so a freshly-materialized project never trips
    /// this sniffer. If this fails, the shipped template regressed to the
    /// pre-guidance form and existing installs would be told to add a flag the
    /// default no longer documents.
    #[test]
    fn shipped_zenmode_default_carries_the_published_head_guidance() {
        let mut out = Vec::new();
        sniff_zen_pr_create_published_head(&zen_entry(), shelbi_state::DEFAULT_ZENMODE, &mut out);
        assert!(
            find(&out, "ZEN_PR_CREATE_PUBLISHED_HEAD_MISSING").is_none(),
            "the shipped default zenmode.md lost the `--match-published-head-commit` guidance: \
             {:?}",
            codes(&out),
        );
    }

    // ---- zenmode steps for a project not on GitHub -----------------------

    #[test]
    fn zenmode_without_the_local_project_paragraph_is_needs_judgment() {
        let text = "# Zen\n\nline\n\nRun `shelbi zen pr-create <task-id> --match-head-commit \
                    <head_sha>`, then `shelbi zen ci-watch <pr>`.\n";
        let mut out = Vec::new();
        sniff_zen_local_project(&zen_entry(), text, &mut out);
        let f = find(&out, "ZEN_LOCAL_PROJECT_STEPS_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());
        assert_eq!(f.location.line, 5);
    }

    #[test]
    fn zenmode_with_the_local_project_paragraph_or_no_pr_step_is_clean() {
        for text in [
            "Run `shelbi zen pr-create <task-id>`. When the probe's `on_github` is `false`, skip it.\n",
            "# Zen\n\nWe merge by hand.\n",
        ] {
            let mut out = Vec::new();
            sniff_zen_local_project(&zen_entry(), text, &mut out);
            assert!(find(&out, "ZEN_LOCAL_PROJECT_STEPS_MISSING").is_none(), "{text}");
        }
    }

    /// Drift guard: the shipped default must carry the paragraph, or every new
    /// project would be told to add what it already ships without.
    #[test]
    fn shipped_zenmode_default_says_what_to_do_off_github() {
        let mut out = Vec::new();
        sniff_zen_local_project(&zen_entry(), shelbi_state::DEFAULT_ZENMODE, &mut out);
        assert!(find(&out, "ZEN_LOCAL_PROJECT_STEPS_MISSING").is_none(), "{:?}", codes(&out));
    }

    // ---- issues that hand off a result ------------------------------------

    /// The shipped orchestrator template with its result rules taken out and
    /// the old missed-marker condition put back: what a copy forked before
    /// result issues looks like.
    fn pre_result_orchestrator_template() -> String {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let heartbeat = "1. The work is handed in: the branch is ahead of `main` (any number of\n\
                         \x20       commits), or, on a workflow that produces a result, a result file\n\
                         \x20       exists (`.shelbi/result.md` in the worktree).";
        let overdue = "1. The work is handed in: the branch is ahead of `main` (any number of\n\
                       \x20    commits), or, on a workflow that produces a result, a result file exists\n\
                       \x20    (`.shelbi/result.md` in the worktree).";
        for passage in [heartbeat, overdue] {
            assert_eq!(shipped.matches(passage).count(), 1, "shipped template lacks: {passage}");
        }
        shipped
            .replace(heartbeat, &format!("1. {ORCH_MISSED_MARKER_BRANCH_ONLY}"))
            .replace(overdue, &format!("1. {ORCH_MISSED_MARKER_BRANCH_ONLY}"))
            .replace(ORCH_RESULT_ISSUES_MARKER, "shelbi issue show")
    }

    #[test]
    fn result_issues_sniffer_fires_until_both_parts_are_fixed() {
        let old_rule = format!("# Orchestrator\n\n- `to_category=handoff` → hand off.\n\n  1. {ORCH_MISSED_MARKER_BRANCH_ONLY}\n");
        let with_rules_old_rule = format!("{old_rule}\n- `shelbi issue result <id>` prints it.\n");
        let no_rules = "# Orchestrator\n\n- `to_category=handoff` → hand off.\n";
        for (text, line) in [(old_rule.as_str(), 5), (with_rules_old_rule.as_str(), 5), (no_rules, 3)] {
            let mut out = Vec::new();
            sniff_orchestrator_result_issues(&orch_entry(), text, &mut out);
            assert_eq!(codes(&out), vec![ORCH_RESULT_ISSUES_CODE], "{text}");
            assert_eq!(out[0].classification, Classification::NeedsJudgment);
            assert_eq!(out[0].location.line, line, "{text}");
        }
        // The finding names every edit.
        let mut out = Vec::new();
        sniff_orchestrator_result_issues(&orch_entry(), no_rules, &mut out);
        let fix = out[0].proposed_fix.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            "a result file exists",
            "write the ready marker",
            "shelbi issue result <id>",
            "needs-attention",
            "kind: result",
            "accept_run: true",
        ] {
            assert!(fix.contains(needle), "proposed fix doesn't name {needle:?}: {fix}");
        }
        assert_ne!(
            needs_judgment_rationale(ORCH_RESULT_ISSUES_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
            "the code has its own rationale"
        );

        // Both parts fixed, or out of scope: clean.
        for text in [
            "- `to_category=handoff` → read it with `shelbi issue result <id>`.\n",
            "# Orchestrator\n",
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_result_issues(&orch_entry(), text, &mut out);
            assert!(out.is_empty(), "{text}: {:?}", codes(&out));
        }
    }

    /// Drift guard and wiring: the orchestrator pass raises the finding on a
    /// copy forked before result issues, and not on the shipped template.
    #[test]
    fn result_issues_finding_comes_from_the_orchestrator_pass() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        assert!(!shipped.contains(ORCH_MISSED_MARKER_BRANCH_ONLY));
        let dir = std::env::temp_dir().join(format!("shelbi-result-issues-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("instructions.md");
        let fires = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let mut e = orch_entry();
            e.canonical_path = path.clone();
            let mut out = Vec::new();
            sniff_entry(&e, &mut out);
            find(&out, ORCH_RESULT_ISSUES_CODE).is_some()
        };
        assert!(fires(&pre_result_orchestrator_template()));
        assert!(!fires(shipped));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Both awareness variants read the fixed missed-marker rules: the heartbeat
    /// rule (v1) and the overdue rule (v2) each say a result file counts.
    #[test]
    fn result_missed_marker_rules_reach_both_awareness_variants() {
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        for mode in [shelbi_core::AwarenessMode::Heartbeat, shelbi_core::AwarenessMode::Awareness] {
            let text = shelbi_state::select_awareness_variant(shipped, mode);
            assert!(text.contains("a result file"), "{mode:?}");
            assert!(text.contains("Your result is"), "{mode:?}");
            assert!(text.contains(ORCH_RESULT_ISSUES_MARKER), "{mode:?}");
        }
    }

    // ---- projects without Git or GitHub -----------------------------------

    #[test]
    fn project_kinds_sniffer_heals_silence_and_leaves_own_words() {
        let rule = "# Orchestrator\n\n- `to_category=handoff` → hand off.\n";
        for (extra, code, class) in [
            ("", ORCH_PROJECT_KINDS_CODE, Classification::AutoHeal),
            ("\nWe have no GitHub Actions.\n", ORCH_PROJECT_KINDS_CODE, Classification::AutoHeal),
            ("\nThis project has No Git.\n", ORCH_PROJECT_KINDS_EDITED_CODE, Classification::NeedsJudgment),
            ("\nWorks without Git, in the folder.\n", ORCH_PROJECT_KINDS_EDITED_CODE, Classification::NeedsJudgment),
        ] {
            let text = format!("{rule}{extra}");
            let mut out = Vec::new();
            sniff_orchestrator_project_kinds(&orch_entry(), &text, &mut out);
            assert_eq!(codes(&out), vec![code], "{text}");
            assert_eq!(out[0].classification, class, "{text}");
            // The write-back agrees with the sniffer.
            assert_eq!(append_project_kinds_section(&text) != text, class == Classification::AutoHeal, "{text}");
        }
        assert_ne!(
            needs_judgment_rationale(ORCH_PROJECT_KINDS_EDITED_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
            "the code has its own rationale"
        );

        // Covered already, or nothing in it assumes a branch: clean.
        for text in [
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.to_string(),
            format!("{rule}\n{ORCH_PROJECT_KINDS_HEADING}\n\nAsk me.\n"),
            format!("{rule}\n## Plain folders\n\nWith `git.host: none`, read the files.\n"),
            "# Orchestrator\n".to_string(),
        ] {
            let mut out = Vec::new();
            sniff_orchestrator_project_kinds(&orch_entry(), &text, &mut out);
            assert!(out.is_empty(), "{text}: {:?}", codes(&out));
            assert_eq!(append_project_kinds_section(&text), text);
        }
    }

    /// Both awareness variants read the section, and it names what each kind of
    /// project needs, including how to tell finished work with no branch.
    #[test]
    fn result_rules_without_the_abandoned_comment_are_needs_judgment() {
        let sniff = |text: &str| {
            let mut out = Vec::new();
            sniff_orchestrator_result_comment_abandoned(&orch_entry(), text, &mut out);
            out
        };
        let out = sniff("# Orchestrator\n\n- `status=comment-posted` / `status=comment-failed` → ignore both.\n");
        let f = find(&out, ORCH_RESULT_COMMENT_ABANDONED_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 3);
        assert!(f.proposed_fix.contains("status=comment-abandoned"), "{}", f.proposed_fix);
        assert_ne!(
            needs_judgment_rationale(ORCH_RESULT_COMMENT_ABANDONED_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
        );
        // No result rules at all is the other finding's.
        assert!(sniff("# Orchestrator\n").is_empty());
        assert!(sniff(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS).is_empty());
    }

    #[test]
    fn project_kinds_section_reaches_both_awareness_variants() {
        let section = shipped_project_kinds_section();
        for mode in [shelbi_core::AwarenessMode::Heartbeat, shelbi_core::AwarenessMode::Awareness] {
            let text = shelbi_state::select_awareness_variant(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, mode);
            assert!(text.contains(&section), "{mode:?}");
        }
        let words = section.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in [
            ORCH_PROJECT_KINDS_MARKER,
            "**An issue that hands off a result**",
            "**No remote, or a remote that isn't GitHub.**",
            "**No Git.**",
            "canceling it doesn't take them out",
            "idle at its prompt",
            ".shelbi/result.md",
            "the files the issue asked for are in the folder",
        ] {
            assert!(words.contains(needle), "the section lacks {needle:?}");
        }
    }

    #[test]
    fn zenmode_without_the_result_path_is_needs_judgment() {
        let text = "# Zen\n\nline\n\nRun `shelbi zen probe <task-id>` and apply the conditions.\n";
        let mut out = Vec::new();
        sniff_zen_result_issues(&zen_entry(), text, &mut out);
        let f = find(&out, ZEN_RESULT_ISSUES_CODE).expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.location.line, 5);
        let fix = f.proposed_fix.split_whitespace().collect::<Vec<_>>().join(" ");
        for needle in ["kind: result", "zen_may_accept", "accept_run: true", "zen-accept-result"] {
            assert!(fix.contains(needle), "proposed fix doesn't name {needle:?}: {fix}");
        }
        assert_ne!(
            needs_judgment_rationale(ZEN_RESULT_ISSUES_CODE),
            needs_judgment_rationale("NO_SUCH_CODE"),
        );

        for text in [
            "Run `shelbi zen probe`. A report with `kind: result` takes the result path.\n",
            "# Zen\n\nWe merge by hand.\n",
        ] {
            let mut out = Vec::new();
            sniff_zen_result_issues(&zen_entry(), text, &mut out);
            assert!(find(&out, ZEN_RESULT_ISSUES_CODE).is_none(), "{text}");
        }
    }

    /// Drift guard: the shipped default carries the result path, and the
    /// zenmode pass is wired to the sniffer.
    #[test]
    fn shipped_zenmode_default_has_the_result_path() {
        let shipped = shelbi_state::DEFAULT_ZENMODE;
        let mut out = Vec::new();
        sniff_zen_result_issues(&zen_entry(), shipped, &mut out);
        assert!(out.is_empty(), "{:?}", codes(&out));

        let dir = std::env::temp_dir().join(format!("shelbi-zen-result-sniff-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("zenmode.md");
        let fires = |text: &str| {
            std::fs::write(&path, text).unwrap();
            let mut e = zen_entry();
            e.canonical_path = path.clone();
            let mut out = Vec::new();
            sniff_entry(&e, &mut out);
            find(&out, ZEN_RESULT_ISSUES_CODE).is_some()
        };
        assert!(fires(&shipped.replace(ZEN_RESULT_ISSUES_MARKER, "kind: other")));
        assert!(!fires(shipped));
        std::fs::remove_dir_all(&dir).ok();
    }

    // ---- zen-merge reason format ----------------------------------------

    #[test]
    fn zenmode_with_legacy_ci_green_merge_reason_is_needs_judgment() {
        // The pre-canonical zenmode wording that normalizes to a head the feed
        // can't render as a merge.
        let text = "# Zen\n\nFinalize: `shelbi issue move <id> --to done --reason \
                    \"orchestrator:zen-merge ci-green(<pr-number>)\"`.\n";
        let mut out = Vec::new();
        sniff_zen_merge_reason_format(&zen_entry(), text, &mut out);
        let f = find(&out, "ZEN_MERGE_REASON_FORMAT_STALE").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        // Anchored to where the deprecated wording first appears, not 1:1.
        assert_eq!(f.location.line, 3);
    }

    #[test]
    fn orchestrator_with_bare_zen_merge_reason_is_needs_judgment() {
        // The pre-canonical orchestrator wording: a bare reason with no PR token.
        let text = "# Orchestrator\n\nOn green CI: `shelbi issue move <id> --to done \
                    --reason \"orchestrator:zen-merge\"`.\n";
        let mut out = Vec::new();
        sniff_zen_merge_reason_format(&orch_entry(), text, &mut out);
        assert!(
            find(&out, "ZEN_MERGE_REASON_FORMAT_STALE").is_some(),
            "a bare `orchestrator:zen-merge` reason should be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn canonical_zen_merge_reason_is_clean() {
        let text = "# Zen\n\nFinalize: `shelbi issue move <id> --to done --reason \
                    \"orchestrator:zen-merge pr=<pr-number>\"`.\n";
        let mut out = Vec::new();
        sniff_zen_merge_reason_format(&zen_entry(), text, &mut out);
        assert!(
            find(&out, "ZEN_MERGE_REASON_FORMAT_STALE").is_none(),
            "the canonical `orchestrator:zen-merge pr=<n>` reason should not be flagged: {:?}",
            codes(&out),
        );
    }

    #[test]
    fn prose_without_any_zen_merge_reason_is_not_flagged() {
        // A copy that never emits the merge reason (e.g. review-workspace project
        // whose merge is human-driven) is out of scope — the sniff fires only on
        // a copy that actually emits the reason.
        let text = "# Custom\n\nThe human's `done` move drives the merge here.\n";
        let mut out = Vec::new();
        sniff_zen_merge_reason_format(&zen_entry(), text, &mut out);
        assert!(find(&out, "ZEN_MERGE_REASON_FORMAT_STALE").is_none());
    }

    /// Drift guard: the shipped default zenmode.md and orchestrator
    /// instructions.md must emit the canonical `orchestrator:zen-merge pr=<n>`
    /// reason, so a freshly-materialized project never trips this sniffer. If
    /// this fails, a template's merge-finalize step lost (or never had) the
    /// `pr=` kv token.
    #[test]
    fn shipped_defaults_carry_the_canonical_zen_merge_reason() {
        let mut out = Vec::new();
        sniff_zen_merge_reason_format(&zen_entry(), shelbi_state::DEFAULT_ZENMODE, &mut out);
        sniff_zen_merge_reason_format(
            &orch_entry(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "ZEN_MERGE_REASON_FORMAT_STALE").is_none(),
            "a shipped default no longer emits the canonical `orchestrator:zen-merge pr=<n>` \
             reason: {:?}",
            codes(&out),
        );
        // Guard the sniffer's precondition: both shipped defaults must actually
        // mention the zen-merge reason, or the sniff silently stops firing.
        assert!(
            shelbi_state::DEFAULT_ZENMODE.contains("orchestrator:zen-merge")
                && shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS
                    .contains("orchestrator:zen-merge"),
            "a shipped default no longer mentions `orchestrator:zen-merge` — the sniffer's \
             scope check is now dead",
        );
    }

    // ---- zen assignee scope ---------------------------------------------

    #[test]
    fn zenmode_without_assignee_scope_note_is_needs_judgment() {
        // A pre-change zenmode copy: it drives `zen scan` but says nothing about
        // the external-tracker assignee filter.
        let text = "# Zen\n\nThe mechanical scan (`shelbi zen scan`) hands you safe backlog \
                    ids: not blocked, not opt-out, no file overlap.\n";
        let mut out = Vec::new();
        sniff_zen_assignee_scope(&zen_entry(), text, &mut out);
        let f = find(&out, "ZEN_ASSIGNEE_SCOPE_MISSING").expect("finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty(), "needs-judgment finding needs a rationale");
        assert_eq!(f.location.line, 3);
    }

    #[test]
    fn prose_without_zen_scan_is_not_flagged_for_assignee_scope() {
        // A copy that never mentions the scan is out of scope (the sniff fires
        // only on a copy that actually describes `zen scan`).
        let text = "# Custom\n\nWe promote by hand here.\n";
        let mut out = Vec::new();
        sniff_zen_assignee_scope(&zen_entry(), text, &mut out);
        assert!(find(&out, "ZEN_ASSIGNEE_SCOPE_MISSING").is_none());
    }

    #[test]
    fn copy_with_assignee_scope_note_is_clean() {
        let text = "# Zen\n\n`shelbi zen scan` hands you safe ids; on an external tracker it \
                    already excludes any issue not assigned to you.\n";
        let mut out = Vec::new();
        sniff_zen_assignee_scope(&zen_entry(), text, &mut out);
        assert!(
            find(&out, "ZEN_ASSIGNEE_SCOPE_MISSING").is_none(),
            "a copy carrying the assignee-scope note should not be flagged: {:?}",
            codes(&out),
        );
    }

    /// Drift guard: the shipped default `zenmode.md` and orchestrator
    /// `instructions.md` must carry the assignee-scope note, so a freshly
    /// materialized project never trips this sniffer. If this fails, a template
    /// lost (or never had) the external-tracker assignee wording.
    #[test]
    fn shipped_defaults_carry_the_zen_assignee_scope_note() {
        let mut out = Vec::new();
        sniff_zen_assignee_scope(&zen_entry(), shelbi_state::DEFAULT_ZENMODE, &mut out);
        sniff_zen_assignee_scope(
            &orch_entry(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            &mut out,
        );
        assert!(
            find(&out, "ZEN_ASSIGNEE_SCOPE_MISSING").is_none(),
            "a shipped default lost the external-tracker assignee-scope note: {:?}",
            codes(&out),
        );
        // Guard the sniffer's precondition: both shipped defaults must actually
        // describe `zen scan`, or the sniff silently stops firing.
        assert!(
            shelbi_state::DEFAULT_ZENMODE.contains("zen scan")
                && shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS.contains("zen scan"),
            "a shipped default no longer mentions `zen scan` — the sniffer's scope check is \
             now dead",
        );
    }

    // ---- detect + emit (home-scoped) ------------------------------------

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-config-upgrade-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(p.join("projects")).unwrap();
        p
    }

    fn register_with_slot(home: &Path, project: &str, slot: &str) {
        std::fs::write(
            home.join("projects").join(format!("{project}.yaml")),
            format!(
                "name: {project}\nrepo: /tmp/{project}\nmachines:\n- name: hub\n  kind: local\n  work_dir: /tmp/{project}\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces:\n- name: {slot}\n  machine: hub\n  runner: claude\n"
            ),
        )
        .unwrap();
    }

    fn legacy_status(home: &Path, key: &str, task: &str) -> PathBuf {
        let dir = home.join("workspaces").join(key);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("status.yaml"),
            format!(
                "workspace: {key}\ncurrent_task: {task}\nstate: working\nlast_transition: 2026-11-05T00:00:00Z\nlast_seen: 2026-11-05T00:00:00Z\n"
            ),
        )
        .unwrap();
        dir
    }

    /// What an existing install sees on upgrade: the hub-start pass moves the
    /// state it can attribute, retires what it can't, says so on `events.log`,
    /// and has nothing left to do on the next boot.
    #[test]
    fn startup_pass_migrates_hub_global_workspace_state_once() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        // The pass discloses on the hub socket when one is set, and a worker
        // pane inherits the live hub's. Point it inside the sandbox.
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", home.to_str().unwrap());
        guard.set("SHELBI_HUB_SOCK", home.join("hub.sock"));
        register_with_slot(&home, "app", "solo");
        register_with_slot(&home, "site", "review");
        register_with_slot(&home, "docs", "review");
        let solo = legacy_status(&home, "solo", "t-1");
        let shared = legacy_status(&home, "review", "unknown-task");

        let report = detect(&["app".to_string()]).unwrap();
        let state: Vec<&UpgradeFinding> = report
            .findings
            .iter()
            .filter(|f| f.code == WORKSPACE_STATE_HUB_GLOBAL)
            .collect();
        assert_eq!(state.len(), 2, "a one-project pass reports the whole root: {report:?}");
        assert!(state.iter().all(|f| f.classification == Classification::AutoHeal));

        let outcome = run_startup_pass();

        let applied = outcome
            .applied
            .iter()
            .filter(|c| c.code == WORKSPACE_STATE_HUB_GLOBAL)
            .count();
        assert_eq!(applied, 2, "{:?}", outcome.applied);
        assert!(
            !outcome.residual.findings.iter().any(|f| f.code == WORKSPACE_STATE_HUB_GLOBAL),
            "{:?}",
            outcome.residual,
        );
        assert!(!solo.exists() && !shared.exists());
        let moved = shelbi_state::load_workspace_status("app", "solo").unwrap().unwrap();
        assert_eq!(moved.current_task.as_deref(), Some("t-1"));
        // Two projects declare `review` and neither board holds the task, so
        // neither inherits the row. It is retired, not lost.
        for project in ["site", "docs"] {
            assert!(shelbi_state::load_workspace_status(project, "review").unwrap().is_none());
        }
        assert!(home.join("workspaces.migrated/review/status.yaml").exists());

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap();
        assert!(
            log.contains("project=app config-upgrade code=WORKSPACE_STATE_HUB_GLOBAL"),
            "{log}",
        );
        assert!(
            log.contains("project=global config-upgrade code=WORKSPACE_STATE_HUB_GLOBAL"),
            "{log}",
        );

        let again = detect(&["app".to_string()]).unwrap();
        assert!(!again.findings.iter().any(|f| f.code == WORKSPACE_STATE_HUB_GLOBAL));
    }

    /// `shelbi reload` selects one project, but who owns a slot depends on all
    /// of them: `review` here must not read as `site`'s alone.
    #[test]
    fn a_single_project_pass_still_judges_ownership_against_every_project() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        // The pass discloses on the hub socket when one is set, and a worker
        // pane inherits the live hub's. Point it inside the sandbox.
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", home.to_str().unwrap());
        guard.set("SHELBI_HUB_SOCK", home.join("hub.sock"));
        register_with_slot(&home, "site", "review");
        register_with_slot(&home, "docs", "review");
        legacy_status(&home, "review", "unknown-task");

        run_for_project("site");

        assert!(shelbi_state::load_workspace_status("site", "review").unwrap().is_none());
        assert!(home.join("workspaces.migrated/review/status.yaml").exists());
    }

    #[test]
    fn detect_surfaces_legacy_project_and_noop_is_clean() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME"]);
        guard.set("SHELBI_HOME", &home);

        let legacy = "\
name: demo
display_name: My Demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
  runner: claude
  role: Review
";
        std::fs::write(home.join("projects/demo.yaml"), legacy).unwrap();
        let report = detect(&["demo".to_string()]).unwrap();
        let cs = codes(&report.findings);
        assert!(cs.contains(&"PROJECT_DISPLAY_NAME_DEPRECATED"), "{cs:?}");
        assert!(cs.contains(&"WORKSPACE_RUNNER_REMOVED"), "{cs:?}");
        assert!(cs.contains(&"WORKSPACE_ROLE_DEPRECATED"), "{cs:?}");

        // A fully-current config is a no-op.
        let clean = "\
name: demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
  tags: [review]
";
        std::fs::write(home.join("projects/demo.yaml"), clean).unwrap();
        // A fully-current project also carries the shipped lifecycle-owned
        // pr-template.md and shared preamble — without them the missing-default
        // sniffer would (rightly) flag them, which isn't what this "no legacy
        // forms" case is testing.
        let project_dir = home.join("projects/demo");
        std::fs::create_dir_all(project_dir.join("agents/_shared")).unwrap();
        std::fs::write(
            project_dir.join("pr-template.md"),
            shelbi_state::DEFAULT_PR_TEMPLATE,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("changelog-template.md"),
            shelbi_state::DEFAULT_CHANGELOG_TEMPLATE,
        )
        .unwrap();
        std::fs::write(
            project_dir.join("agents/_shared/preamble.md"),
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
        )
        .unwrap();
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.is_empty(),
            "clean config produced findings: {:?}",
            codes(&report.findings)
        );
    }

    #[test]
    fn emit_writes_findings_file_and_clears_it_when_clean() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME"]);
        guard.set("SHELBI_HOME", &home);

        let report = UpgradeReport {
            schema_version: FINDINGS_SCHEMA_VERSION,
            shelbi_version: "test".into(),
            findings: vec![finding(
                &reg_entry(),
                Classification::NeedsJudgment,
                "PROJECT_UNKNOWN_KEY",
                "unknown key",
                "decide",
                Location { line: 1, column: 1 },
            )],
        };
        emit(&report).unwrap();
        let path = findings_path().unwrap();
        let body = std::fs::read_to_string(&path).expect("findings file written");
        assert!(body.contains("PROJECT_UNKNOWN_KEY"));

        // A subsequent clean pass removes the stale file.
        emit(&empty_report()).unwrap();
        assert!(!path.exists(), "stale findings file not cleared");
    }

    // ---- slice 3: needs-judgment channel --------------------------------

    #[test]
    fn needs_judgment_findings_carry_stable_id_and_rationale() {
        // A needs-judgment finding gets a non-empty id + rationale; an auto-heal
        // finding gets an id but an empty rationale (it carries no such question).
        let nj = project_findings("mystery_field: 3\n");
        let f = find(&nj, "PROJECT_UNKNOWN_KEY").expect("nj finding");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(f.id.starts_with("cfg-"), "id: {}", f.id);
        assert!(!f.rationale.is_empty(), "nj finding missing rationale");

        let ah = project_findings("workers:\n- name: w1\n  machine: hub\n");
        let g = find(&ah, "PROJECT_WORKERS_KEY_DEPRECATED").expect("auto-heal finding");
        assert_eq!(g.classification, Classification::AutoHeal);
        assert!(g.id.starts_with("cfg-"), "id: {}", g.id);
        assert!(g.rationale.is_empty(), "auto-heal finding should carry no rationale");

        // The same finding hashes to the same id on a second detection (stable
        // across restarts → the channel never accumulates duplicates).
        let again = project_findings("mystery_field: 3\n");
        assert_eq!(find(&again, "PROJECT_UNKNOWN_KEY").unwrap().id, f.id);
    }

    #[test]
    fn on_start_pass_channels_needs_judgment_and_never_applies_it() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A config with BOTH an auto-heal form (workspace `runner:`) and a
        // needs-judgment one (zen.danger_paths extend+override conflict).
        let legacy = "\
name: demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
  runner: claude
zen:
  danger_paths:
    extend:
    - .env
    override:
    - secrets/**
";
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, legacy).unwrap();

        let outcome = run_for_project("demo");
        // The auto-heal ran...
        assert!(
            outcome.applied.iter().any(|c| c.code == "WORKSPACE_RUNNER_REMOVED"),
            "auto-heal did not run: {:?}",
            outcome.applied
        );
        // ...but the needs-judgment finding was NOT applied.
        assert!(
            !outcome.applied.iter().any(|c| c.code == "ZEN_DANGER_PATHS_CONFLICT"),
            "needs-judgment finding was auto-applied"
        );

        // On disk: runner gone, but the danger_paths conflict is untouched.
        let healed: Value = yaml_serde::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let ws = &healed.as_mapping().unwrap().get(Value::String("workspaces".into())).unwrap()
            .as_sequence().unwrap()[0];
        assert!(ws.as_mapping().unwrap().get(Value::String("runner".into())).is_none());
        let dp = get(get(&healed, "zen").unwrap(), "danger_paths").unwrap();
        let dpm = dp.as_mapping().unwrap();
        assert!(dpm.contains_key(Value::String("extend".into())));
        assert!(dpm.contains_key(Value::String("override".into())), "conflict was resolved on start");

        // The channel file carries the needs-judgment finding with id + rationale.
        let channel = load_findings().unwrap().expect("channel written on start");
        let nj = needs_judgment_report(&channel);
        let f = nj
            .findings
            .iter()
            .find(|f| f.code == "ZEN_DANGER_PATHS_CONFLICT")
            .expect("conflict not in channel");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(f.id.starts_with("cfg-"));
        assert!(!f.rationale.is_empty());
        assert!(f.proposed_fix.contains("extend"));
    }

    /// A project at `<home>/repo` whose `origin` is `url`, registered in one
    /// file or (`in_repo`) split between the repository and `local.yaml`.
    /// Returns the file that belongs to this machine.
    fn hosted_project(home: &Path, url: &str, in_repo: bool, extra: &str) -> PathBuf {
        let repo = home.join("repo");
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join(".shelbi")).unwrap();
        for args in [vec!["init", "-q"], vec!["remote", "add", "origin", url]] {
            let done = shelbi_core::platform::command("git").arg("-C").arg(&repo).args(&args).status().unwrap();
            assert!(done.success(), "git {args:?}");
        }
        let dir = repo.display();
        let shared = format!(
            "# Ours.\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\n{extra}"
        );
        let mine = format!(
            "# Mine.\nrepo: '{dir}'\nmachines:\n  - name: hub\n    kind: local\n    work_dir: '{dir}'\nworkspaces: []\n"
        );
        let projects = home.join("projects");
        let _ = std::fs::remove_dir_all(&projects);
        std::fs::create_dir_all(projects.join("demo")).unwrap();
        if in_repo {
            std::fs::write(repo.join(".shelbi/project.yaml"), format!("config_mode: in-repo\n{shared}")).unwrap();
            std::fs::write(projects.join("demo/local.yaml"), mine).unwrap();
            projects.join("demo/local.yaml")
        } else {
            std::fs::write(projects.join("demo.yaml"), format!("{mine}{shared}")).unwrap();
            projects.join("demo.yaml")
        }
    }

    #[test]
    fn a_project_that_used_github_keeps_doing_so_after_the_upgrade() {
        use shelbi_state::git_host::for_project;
        const CORP: &str = "git@git.corp.invalid:acme/widgets.git";
        const TRACKER: &str = "issue_tracker:\n  backend: github\n  github:\n    repo: Acme/widgets\n";
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        let opened = |url: &str| {
            shelbi_state::pr_status::note_state("demo", 7, Some("b"), Some(url), shelbi_core::PrState::Merged).unwrap();
        };
        let pinned = |outcome: &UpgradeOutcome| outcome.applied.iter().any(|c| c.code == PROJECT_GIT_HOST_CODE);
        let opens_prs = || {
            let project = shelbi_state::load_project("demo").unwrap();
            for_project(&project).skips(shelbi_core::TransitionAction::OpenPr).is_none()
        };

        for in_repo in [false, true] {
            for by_tracker in [true, false] {
                let file = hosted_project(&home, CORP, in_repo, if by_tracker { TRACKER } else { "" });
                if !by_tracker {
                    opened("https://git.corp.invalid/acme/widgets/pull/7");
                }
                assert!(!opens_prs(), "the host's name doesn't say GitHub");
                let shared = home.join("repo/.shelbi/project.yaml");
                let shared_before = std::fs::read_to_string(&shared).ok();
                let before = std::fs::read_to_string(&file).unwrap();

                assert!(pinned(&run_startup_pass()), "in repo: {in_repo}, by tracker: {by_tracker}");
                assert!(opens_prs());
                let after = std::fs::read_to_string(&file).unwrap();
                assert_eq!(after, format!("{before}git:\n  host: github\n"));
                assert_eq!(std::fs::read_to_string(&shared).ok(), shared_before, "the shared file is the team's");
                let entries = live_entries(&["demo".to_string()]).unwrap();
                let entry = entries.iter().find(|e| e.canonical_path.ends_with(file.file_name().unwrap())).unwrap();
                let lint = super::super::config_surfaces::lint_live(
                    &["demo".to_string()],
                    super::super::config_surfaces::TrackerLint::Offline,
                );
                let about: Vec<_> =
                    lint.unwrap().diagnostics.into_iter().filter(|d| d.file == entry.canonical_path).collect();
                assert!(about.is_empty(), "{about:?}");

                assert!(!pinned(&run_startup_pass()), "once");
                assert_eq!(std::fs::read_to_string(&file).unwrap(), after);
            }
        }

        // No history, a host that says for itself, a setting of its own, and
        // a project that left GitHub: nothing is written.
        const GITLAB: &str = "git@gitlab.corp.invalid:acme/widgets.git";
        const LOCAL: &str = "git:\n  host: local\n";
        let bare = home.join("bare/widgets.git").display().to_string();
        for (url, extra, pr) in [
            (CORP, "", None),
            (GITLAB, TRACKER, None),
            (bare.as_str(), TRACKER, None),
            ("git@github.com:acme/widgets.git", TRACKER, None),
            (CORP, LOCAL, Some("https://git.corp.invalid/acme/widgets/pull/7")),
            (CORP, "", Some("https://github.com/acme/widgets/pull/7")),
        ] {
            let file = hosted_project(&home, url, false, extra);
            if let Some(pr) = pr {
                opened(pr);
            }
            let before = std::fs::read_to_string(&file).unwrap();
            assert!(!pinned(&run_startup_pass()), "{url} {extra} {pr:?}");
            assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
        }
    }

    #[test]
    fn no_needs_judgment_leaves_an_empty_channel() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // Only an auto-heal form (workspace `runner:`); no needs-judgment.
        let legacy = "\
name: demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
  runner: claude
";
        std::fs::write(home.join("projects/demo.yaml"), legacy).unwrap();
        run_for_project("demo");

        // The auto-heal fully resolved the config, so no channel file lingers.
        assert!(
            load_findings().unwrap().is_none(),
            "clean-after-heal config left a stale channel"
        );

        // And a config that is clean from the start writes no channel at all.
        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: demo\nrepo: /tmp/demo\nmachines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces:\n- name: w1\n  machine: hub\n",
        )
        .unwrap();
        run_for_project("demo");
        let nj = load_findings()
            .unwrap()
            .map(|r| needs_judgment_report(&r))
            .unwrap_or_else(empty_report);
        assert!(nj.findings.is_empty(), "clean config surfaced needs-judgment");
    }

    #[test]
    fn needs_judgment_view_detects_live_not_the_frozen_snapshot() {
        // Regression: `--needs-judgment` used to replay the findings-file
        // snapshot the on-start pass wrote, which is frozen at hub start. A fix
        // applied afterward never cleared, so a successful fix looked like a
        // failed one. The view now detects live against disk, exactly as the
        // bare report does.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A config carrying one needs-judgment form (an unknown project key —
        // a typo vs. real data the pass can't disambiguate).
        let with_finding = "\
name: demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
mystery_field: 3
";
        let fixed = "\
name: demo
repo: /tmp/demo
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
orchestrator:
  runner: claude
agent_runners:
  claude:
    command: claude
workspaces:
- name: w1
  machine: hub
";
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, with_finding).unwrap();

        // The on-start pass writes the frozen findings-file snapshot.
        run_for_project("demo");
        let snapshot = load_findings().unwrap().expect("channel written on start");
        assert!(
            find(&needs_judgment_report(&snapshot).findings, "PROJECT_UNKNOWN_KEY").is_some(),
            "boot snapshot should carry the finding"
        );

        // The user fixes it by hand — no hub restart, so the snapshot is stale.
        std::fs::write(&path, fixed).unwrap();

        // The frozen snapshot still lists it (this is the stale-cache trap the
        // old `--needs-judgment` path fell into)...
        assert!(
            find(
                &needs_judgment_report(&load_findings().unwrap().unwrap()).findings,
                "PROJECT_UNKNOWN_KEY",
            )
            .is_some(),
            "snapshot is frozen at boot and still lists the fixed finding"
        );

        // ...but the live detection the `--needs-judgment` view now uses does
        // not — and it matches the basis the bare report uses (both `detect`).
        let live = detect(&["demo".to_string()]).unwrap();
        assert!(
            find(&needs_judgment_report(&live).findings, "PROJECT_UNKNOWN_KEY").is_none(),
            "live needs-judgment view still reports a resolved finding"
        );

        // Reintroducing the legacy form makes it reappear on the next live read.
        std::fs::write(&path, with_finding).unwrap();
        let live_again = detect(&["demo".to_string()]).unwrap();
        assert!(
            find(&needs_judgment_report(&live_again).findings, "PROJECT_UNKNOWN_KEY").is_some(),
            "reintroduced legacy form did not reappear on a live read"
        );
    }

    // ---- zen finalize (review->done) double-merge ------------------------

    const DEPRECATED_ZENMODE: &str = "\
# Zen Mode policy

## Merge conditions

8. If green, run `shelbi zen pr-merge <pr-number> --match-repository <r>` with that
   identity. Only after a candidate SHA result, move the task into `done`.
";

    const CORRECTED_ZENMODE: &str = "\
# Zen Mode policy

## Merge conditions

The workflow's `review -> done` transition owns the merge — you do NOT run
`shelbi zen pr-merge`. Running `zen pr-merge` first double-merges.

8. If green, finalize with `shelbi task move <task-id> --to done` and let the
   transition own the single merge.

## Release flow

Once authorized, open the release PR; when CI is green, squash-merge it yourself.
";

    #[test]
    fn deprecated_pr_merge_finalize_flags_deprecated_and_ignores_the_rest() {
        // Deprecated finalize: an imperative `zen pr-merge` step + a move to done.
        assert!(deprecated_pr_merge_finalize_line(DEPRECATED_ZENMODE).is_some());

        // Corrected prose: every `zen pr-merge` mention is a negation/warning.
        assert!(deprecated_pr_merge_finalize_line(CORRECTED_ZENMODE).is_none());

        // Release-flow `zen pr-merge` (in a `## Release flow` section) is fine.
        let release_only = "\
# Zen Mode policy

## Merge conditions

8. If green, finalize by moving the card: `shelbi task move <task> --to done`.

## Release flow

Open the release PR; once green, run `shelbi zen pr-merge <pr> --match-repository <r>`
to land the version bump.
";
        assert!(deprecated_pr_merge_finalize_line(release_only).is_none());

        // A bare CLI-reference listing of the `pr-merge` primitive (no run verb
        // in the mention window) is not a finalize step.
        let reference = "\
# Zen Mode policy

## Merge conditions

Finalize by moving the card: `shelbi task move <task> --to done`.

## Commands

- `shelbi zen pr-create <task> --match-repository <r>` /
  `shelbi zen ci-watch <pr> --match-repository <r>` /
  `shelbi zen pr-merge <pr> --match-repository <r>` are the three PR primitives.
";
        assert!(deprecated_pr_merge_finalize_line(reference).is_none());

        // A doc that never instructs moving to `done` isn't the finalize context.
        let no_finalize = "8. run `shelbi zen pr-merge <pr> --match-repository <r>`.\n";
        assert!(deprecated_pr_merge_finalize_line(no_finalize).is_none());
    }

    fn write_zen_project(home: &Path, zenmode: &str, merge_action: &str) {
        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let workflows = home.join("projects/demo/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("statuses.yaml"),
            "statuses:\n- id: review\n  name: Review\n  category: handoff\n\
             - id: done\n  name: Done\n  category: done\n",
        )
        .unwrap();
        std::fs::write(
            workflows.join("task.yaml"),
            format!(
                "name: task\nstatuses:\n- id: review\n- id: done\n\
                 transitions:\n- from: review\n  to: done\n  actions:\n  - {merge_action}\n"
            ),
        )
        .unwrap();
        std::fs::write(home.join("projects/demo/zenmode.md"), zenmode).unwrap();
    }

    #[test]
    fn zen_finalize_finding_fires_only_when_transition_merges_and_prose_is_deprecated() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME"]);
        guard.set("SHELBI_HOME", &home);

        // Deprecated zenmode + a `review -> done` transition that merges: flagged.
        write_zen_project(&home, DEPRECATED_ZENMODE, "merge");
        let report = detect(&["demo".to_string()]).unwrap();
        let f = report
            .findings
            .iter()
            .find(|f| f.code == "ZEN_PR_MERGE_DOUBLE_MERGE")
            .expect("deprecated zenmode not flagged");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert_eq!(f.scope, "project:demo");
        assert!(f.logical_id.ends_with(".zenmode"), "surface: {}", f.logical_id);
        assert!(f.proposed_fix.contains("--to done"), "fix: {}", f.proposed_fix);
        assert!(!f.rationale.is_empty());
        assert!(f.id.starts_with("cfg-"));

        // Same deprecated prose, but the transition does NOT merge (the finalize
        // legitimately owns the merge via `zen pr-merge`): no finding.
        let home2 = fresh_home();
        let guard2 = EnvGuard::new(&["SHELBI_HOME"]);
        guard2.set("SHELBI_HOME", &home2);
        write_zen_project(&home2, DEPRECATED_ZENMODE, "push_branch");
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report.findings.iter().any(|f| f.code == "ZEN_PR_MERGE_DOUBLE_MERGE"),
            "flagged a project whose transition doesn't merge"
        );

        // Corrected prose + a merging transition: no false positive.
        let home3 = fresh_home();
        let guard3 = EnvGuard::new(&["SHELBI_HOME"]);
        guard3.set("SHELBI_HOME", &home3);
        write_zen_project(&home3, CORRECTED_ZENMODE, "merge");
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report.findings.iter().any(|f| f.code == "ZEN_PR_MERGE_DOUBLE_MERGE"),
            "corrected zenmode falsely flagged"
        );
    }

    #[test]
    fn shipped_default_templates_carry_the_corrected_flow() {
        // Belt-and-suspenders: a fresh `shelbi init` ships these two Markdown
        // surfaces, and the sniffer must not fire on either (acceptance:
        // "fresh init yields no finding"). This also guards future template
        // edits from silently reintroducing the double-merge finalize.
        assert!(
            deprecated_pr_merge_finalize_line(shelbi_state::DEFAULT_ZENMODE).is_none(),
            "shipped default zenmode.md still trips the double-merge sniffer"
        );
        assert!(
            deprecated_pr_merge_finalize_line(shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS)
                .is_none(),
            "shipped default orchestrator instructions.md still trips the double-merge sniffer"
        );
    }

    #[test]
    fn missing_pr_template_is_detected_and_materialized_on_start() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A clean registration with no pr-template.md on disk — the shape of a
        // project that predates the template's addition.
        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: demo\nrepo: /tmp/demo\nmachines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces:\n- name: w1\n  machine: hub\n",
        )
        .unwrap();

        // Detection flags the missing default as an auto-heal.
        let report = detect(&["demo".to_string()]).unwrap();
        let f = report
            .findings
            .iter()
            .find(|f| f.code == PR_TEMPLATE_MISSING)
            .expect("missing pr-template not detected");
        assert_eq!(f.classification, Classification::AutoHeal);

        // The on-start pass materializes the shipped default.
        let outcome = run_for_project("demo");
        assert!(
            outcome.applied.iter().any(|c| c.code == PR_TEMPLATE_MISSING),
            "pr-template not materialized: {:?}",
            outcome.applied
        );
        let path = home.join("projects/demo/pr-template.md");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            shelbi_state::DEFAULT_PR_TEMPLATE
        );

        // Idempotent: a second pass detects nothing and rewrites nothing.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == PR_TEMPLATE_MISSING),
            "pr-template still reported missing after materialize"
        );
    }

    #[test]
    fn present_pr_template_is_left_untouched() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(
            home.join("projects/demo.yaml"),
            "name: demo\nrepo: /tmp/demo\nmachines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces:\n- name: w1\n  machine: hub\n",
        )
        .unwrap();
        // A user-customized template must survive byte-for-byte.
        let dir = home.join("projects/demo");
        std::fs::create_dir_all(&dir).unwrap();
        let custom = "# Our PR rules\n\nAlways link the incident.\n";
        std::fs::write(dir.join("pr-template.md"), custom).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report.findings.iter().any(|f| f.code == PR_TEMPLATE_MISSING),
            "present template was reported missing"
        );
        run_for_project("demo");
        assert_eq!(
            std::fs::read_to_string(dir.join("pr-template.md")).unwrap(),
            custom
        );
    }

    #[test]
    fn missing_changelog_template_is_materialized_and_a_present_one_kept() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), DEMO_YAML).unwrap();

        // A project that predates the template: flagged as an auto-heal...
        let report = detect(&["demo".to_string()]).unwrap();
        let f = report
            .findings
            .iter()
            .find(|f| f.code == CHANGELOG_TEMPLATE_MISSING)
            .expect("missing changelog template not detected");
        assert_eq!(f.classification, Classification::AutoHeal);

        // ...and seeded with the shipped default on start.
        let outcome = run_for_project("demo");
        assert!(
            outcome.applied.iter().any(|c| c.code == CHANGELOG_TEMPLATE_MISSING),
            "changelog template not materialized: {:?}",
            outcome.applied
        );
        let path = home.join("projects/demo/changelog-template.md");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            shelbi_state::DEFAULT_CHANGELOG_TEMPLATE
        );

        // A customized one is never touched.
        let custom = "## {{title}}\n\n{{description}}\n";
        std::fs::write(&path, custom).unwrap();
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(!report.findings.iter().any(|f| f.code == CHANGELOG_TEMPLATE_MISSING));
        run_for_project("demo");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), custom);
    }

    #[test]
    fn prior_default_changelog_template_is_upgraded_and_an_edited_one_kept() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), DEMO_YAML).unwrap();
        let path = home.join("projects/demo/changelog-template.md");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();

        // A project still on the old shipped default (ends with `{{links}}`).
        let prior = shelbi_state::changelog::PRIOR_CHANGELOG_TEMPLATES[0];
        std::fs::write(&path, prior).unwrap();
        let report = detect(&["demo".to_string()]).unwrap();
        let f = report
            .findings
            .iter()
            .find(|f| f.code == CHANGELOG_TEMPLATE_PRIOR_DEFAULT)
            .expect("prior default changelog template not detected");
        assert_eq!(f.classification, Classification::AutoHeal);

        // The on-start pass moves it to the current default...
        let outcome = run_for_project("demo");
        assert!(
            outcome
                .applied
                .iter()
                .any(|c| c.code == CHANGELOG_TEMPLATE_PRIOR_DEFAULT),
            "prior changelog template not upgraded: {:?}",
            outcome.applied
        );
        let healed = std::fs::read_to_string(&path).unwrap();
        assert_eq!(healed, shelbi_state::DEFAULT_CHANGELOG_TEMPLATE);
        assert!(!healed.trim_end().ends_with("{{links}}"), "{healed}");

        // ...once: the current default is never flagged.
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(!report
            .findings
            .iter()
            .any(|f| f.code == CHANGELOG_TEMPLATE_PRIOR_DEFAULT));

        // An edited copy of the old default (still with `{{links}}`) is the
        // project's own: never flagged, never rewritten.
        let edited = prior.replace("{{description}}", "## {{title}}\n\n{{description}}");
        std::fs::write(&path, &edited).unwrap();
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(!report
            .findings
            .iter()
            .any(|f| f.code == CHANGELOG_TEMPLATE_PRIOR_DEFAULT));
        run_for_project("demo");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
    }

    const DEMO_YAML: &str = "name: demo\nrepo: /tmp/demo\nmachines:\n- name: hub\n  kind: local\n  work_dir: /tmp/demo\norchestrator:\n  runner: claude\nagent_runners:\n  claude:\n    command: claude\nworkspaces:\n- name: w1\n  machine: hub\n";

    #[test]
    fn shipped_shared_preamble_carries_the_hub_safety_markers() {
        // Drift guard: the sniffer keys on these markers, so the shipped default
        // must carry them or a fresh project would be flagged as missing its own
        // rules.
        let lower = shelbi_state::DEFAULT_SHARED_PREAMBLE.to_ascii_lowercase();
        for m in shelbi_state::HUB_SAFETY_MARKERS {
            assert!(lower.contains(m), "default preamble lacks marker {m:?}");
        }
        for cmd in ["shelbi daemon stop", "pkill", "SHELBI_HUB_SOCK", "SHELBI_CONTROL_SOCK"] {
            assert!(
                shelbi_state::DEFAULT_SHARED_PREAMBLE.contains(cmd),
                "default preamble lacks {cmd:?}"
            );
        }
    }

    #[test]
    fn missing_shared_preamble_is_detected_and_materialized_on_start() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), DEMO_YAML).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let f = report
            .findings
            .iter()
            .find(|f| f.code == SHARED_PREAMBLE_MISSING)
            .expect("missing shared preamble not detected");
        assert_eq!(f.classification, Classification::AutoHeal);

        let outcome = run_for_project("demo");
        assert!(
            outcome.applied.iter().any(|c| c.code == SHARED_PREAMBLE_MISSING),
            "shared preamble not materialized: {:?}",
            outcome.applied
        );
        let path = home.join("projects/demo/agents/_shared/preamble.md");
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            shelbi_state::DEFAULT_SHARED_PREAMBLE
        );

        // Idempotent, and the materialized default satisfies the content sniff.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == SHARED_PREAMBLE_MISSING
                || f.code == SHARED_PREAMBLE_HUB_SAFETY_MISSING),
            "shared preamble still reported after materialize: {:?}",
            report2.findings
        );
    }

    #[test]
    fn custom_shared_preamble_without_hub_safety_needs_judgment_and_is_untouched() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), DEMO_YAML).unwrap();
        let dir = home.join("projects/demo/agents/_shared");
        std::fs::create_dir_all(&dir).unwrap();
        let custom = "# Monorepo notes\n\nThe API lives in services/api.\n";
        std::fs::write(dir.join("preamble.md"), custom).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(!report.findings.iter().any(|f| f.code == SHARED_PREAMBLE_MISSING));
        let f = report
            .findings
            .iter()
            .find(|f| f.code == SHARED_PREAMBLE_HUB_SAFETY_MISSING)
            .expect("custom preamble without hub-safety rules not flagged");
        assert_eq!(f.classification, Classification::NeedsJudgment);
        assert!(!f.rationale.is_empty());

        // The on-start pass never rewrites the project's own prose, and never
        // writes the hub-safety rules in itself. It only appends the shipped
        // `## Docs` and `## Jobs` sections (SHARED_PREAMBLE_DOCS_MISSING,
        // SHARED_PREAMBLE_JOBS_MISSING, both additive), Documentation first.
        run_for_project("demo");
        let after = std::fs::read_to_string(dir.join("preamble.md")).unwrap();
        assert!(after.starts_with(custom), "{after}");
        assert_eq!(
            after,
            append_preamble_simulators_section(&append_preamble_jobs_section(&append_preamble_docs_section(custom)))
        );
        assert!(!after.to_ascii_lowercase().contains("hub safety"), "{after}");
    }

    #[test]
    fn custom_shared_preamble_with_hub_safety_is_clean() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), DEMO_YAML).unwrap();
        let dir = home.join("projects/demo/agents/_shared");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("preamble.md"),
            "# Notes\n\n## Hub Safety\n\nNever stop the daemon from a pane.\n",
        )
        .unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report.findings.iter().any(|f| f.code == SHARED_PREAMBLE_MISSING
                || f.code == SHARED_PREAMBLE_HUB_SAFETY_MISSING),
            "{:?}",
            report.findings
        );
    }
}
