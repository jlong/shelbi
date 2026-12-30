//! Auto-heal **write-back** for the version-agnostic config validate-and-upgrade
//! pass (slice 2).
//!
//! Slice 1 ([`super::config_upgrade`]) detects deprecations and classifies each
//! as [`Classification::AutoHeal`] (a deterministic, non-lossy rewrite exists)
//! or [`Classification::NeedsJudgment`] (ambiguous — handed to the orchestrator
//! by a later slice). This module applies every `AutoHeal` finding to disk. It
//! runs on hub start and `shelbi reload`, immediately after detection, and
//! discloses each applied change on `~/.shelbi/events.log` as a
//! `config-upgrade` line so the rewrite is visible and auditable.
//!
//! ## Design contract
//!
//! * **Only `AutoHeal` is applied.** `NeedsJudgment` findings are never
//!   rewritten here (slice 3 routes them to the orchestrator).
//! * **Non-lossy.** A healer only touches the specific deprecated construct.
//!   For the project-registration YAML the rewrite is a structural
//!   `yaml_serde::Value` mutation that preserves every *other* key (including
//!   unknown / needs-judgment keys); Shelbi already round-trips those files
//!   through `save_project`, so the normalization is consistent with existing
//!   behavior. For the comment-bearing scaffolded surfaces (`statuses.yaml`,
//!   workflow YAML) the rewrite is a surgical single-line edit so authored
//!   comments survive.
//! * **Best-effort, safe-skip.** A healer that can't apply a finding
//!   deterministically (an unexpected shape, a rename that would clobber an
//!   existing file, a keymap conflict) leaves it untouched — the finding stays
//!   *reported* for the next run rather than risking a bad write. Nothing is
//!   ever lost by a skip.
//! * **Idempotent.** Every healer produces a form the slice-1 sniffers consider
//!   current, so a second pass detects nothing and writes nothing. The caller
//!   ([`super::config_upgrade::run_and_emit`]) re-detects after applying to make
//!   the residual report reflect the post-heal state.
//! * **Reconciled with existing self-heals.** Hook path anchoring/quoting reuse
//!   the orchestrator's deploy-time transforms verbatim; the workspace-settings
//!   template refresh delegates to the state layer's existing self-heal (which
//!   honors a custom-template override); the legacy `zen_toggle` migration
//!   drives the keymap loader's existing one-shot. So a form is never healed
//!   twice or fought over.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::Path;
use std::path::PathBuf;

use yaml_serde::{Mapping, Value};
use shelbi_core::StatusCategory;

use super::config_surfaces::{live_entries, InventoryEntry, SurfaceFormat};
use super::config_upgrade::{
    append_changelog_section, append_preamble_jobs_section, append_preamble_simulators_section, apply_awareness_variant_markers, apply_body_title_heading_rewrite, apply_handoff_path_rewrite, apply_reporting_subject_rewrite,
    apply_claim_on_start_rewrite, apply_tmux_instruction_rewrites, apply_tracker_ownership_rewrites,
    apply_zen_carveout_rewrites, ZEN_CARVEOUTS_AUTOHEAL_CODE,
    AWARENESS_VARIANTS_AUTOHEAL_CODE, CLAIM_ON_START_AUTOHEAL_CODE, TRACKER_OWNERSHIP_AUTOHEAL_CODE,
    cargo_test_without_no_fail_fast, get, insert_no_fail_fast, is_inert, legacy_status_id,
    scope_label, Classification, UpgradeFinding, UpgradeReport, CHANGELOG_TEMPLATE_MISSING,
    CHANGELOG_TEMPLATE_PRIOR_DEFAULT, PR_TEMPLATE_MISSING,
    ORCH_BODY_TITLE_HEADING_CODE, ORCH_CHANGELOG_RULE_MISSING, ORCH_HANDOFF_PATH_AUTOHEAL_CODE, ORCH_DOCS_RULE_MISSING, SHARED_PREAMBLE_DOCS_MISSING, append_orchestrator_docs_section, append_preamble_docs_section, REMOVED_PROJECT_KEYS, SHARED_PREAMBLE_JOBS_MISSING, SHARED_PREAMBLE_SIMULATORS_MISSING, SHARED_PREAMBLE_MISSING, REPORTING_SUBJECT_AUTOHEAL_CODE, TMUX_INSTRUCTION_AUTOHEAL_CODE,
};

/// One auto-heal write-back that landed on disk this run. Returned to the
/// caller for summary printing and recorded on `events.log` by [`disclose`].
#[derive(Debug, Clone)]
pub struct AppliedChange {
    /// `global` or `project:<name>` — the finding's scope (for the events.log
    /// `project=` label via [`scope_label`]).
    pub scope: String,
    /// The surface's stable inventory id.
    pub logical_id: String,
    /// The deprecation code that was healed (e.g. `WORKSPACE_RUNNER_REMOVED`).
    pub code: String,
    /// The file the rewrite landed in.
    pub file: PathBuf,
    /// Compact `old->new` description of the change (events.log-token safe).
    pub detail: String,
}

/// Apply every [`Classification::AutoHeal`] finding in `report` to disk and
/// return the changes that were written. `NeedsJudgment` findings are ignored.
///
/// Best-effort: enumeration or per-file IO errors are logged and skipped so a
/// single broken surface can't abort the whole pass (and never blocks the
/// caller's primary job of serving / reloading).
pub fn apply_auto_heal(projects: &[String], report: &UpgradeReport) -> Vec<AppliedChange> {
    let mut applied = Vec::new();
    if report.auto_heal_count() == 0 {
        return applied;
    }
    // Not a config surface, so it has no inventory entry to dispatch on below.
    heal_workspace_state(report, &mut applied);
    // Re-enumerate the live surfaces so each finding is matched to its entry
    // (for `format` / `lifecycle_owned` / the canonical path a sibling-rename
    // targets). The report alone doesn't carry those.
    let entries = match live_entries(projects) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("shelbi config-upgrade: could not enumerate surfaces to heal: {e}");
            return applied;
        }
    };
    let by_id: HashMap<&str, &InventoryEntry> =
        entries.iter().map(|e| (e.logical_id.as_str(), e)).collect();

    // Group the auto-heal findings by surface so each file is read/written
    // once. BTreeMap keeps the healing order stable (and thus the events.log
    // disclosure order deterministic).
    let mut groups: BTreeMap<&str, Vec<&UpgradeFinding>> = BTreeMap::new();
    for f in &report.findings {
        if f.classification == Classification::AutoHeal {
            groups.entry(f.logical_id.as_str()).or_default().push(f);
        }
    }

    for (logical_id, findings) in groups {
        let Some(entry) = by_id.get(logical_id) else {
            continue;
        };
        heal_surface(entry, &findings, &mut applied);
    }
    applied
}

/// Move each hub-global workspace state directory a report names to wherever
/// [`shelbi_state::migrate_legacy_workspace_state_dir`] attributes it, judging
/// ownership against every registered project rather than the pass's selection
/// (a slot two projects declare must not read as uniquely owned because only one
/// of them was selected).
fn heal_workspace_state(report: &UpgradeReport, applied: &mut Vec<AppliedChange>) {
    let dirs: Vec<&UpgradeFinding> = report
        .findings
        .iter()
        .filter(|f| {
            f.classification == Classification::AutoHeal
                && f.code == super::config_upgrade::WORKSPACE_STATE_HUB_GLOBAL
        })
        .collect();
    if dirs.is_empty() {
        return;
    }
    let projects = match super::config_surfaces::discover_project_names() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("shelbi config-upgrade: could not enumerate projects for workspace state: {e}");
            return;
        }
    };
    for finding in dirs {
        let disposition =
            match shelbi_state::migrate_legacy_workspace_state_dir(&finding.file, &projects) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!(
                        "shelbi config-upgrade: moving {} failed: {e}",
                        finding.file.display()
                    );
                    continue;
                }
            };
        let (scope, target) = match disposition {
            shelbi_state::LegacyStateDisposition::Project { project, target } => {
                (format!("project:{project}"), target)
            }
            shelbi_state::LegacyStateDisposition::Retired { target } => {
                ("global".to_string(), target)
            }
        };
        let change = AppliedChange {
            scope,
            logical_id: finding.logical_id.clone(),
            code: finding.code.clone(),
            detail: format!("{}->{}", finding.file.display(), target.display()),
            file: target,
        };
        disclose(&change);
        applied.push(change);
    }
}

/// Needs-judgment codes that have a deterministic resolution the user can
/// approve for a targeted apply. Everything else routes to a human editing the
/// file directly (a genuine ambiguity — a typo vs. data, one agent vs. another),
/// so `apply_single_finding` refuses them with a pointer to the proposed fix.
///
/// `ZEN_DANGER_PATHS_CONFLICT` is the one entry: once the user accepts the
/// safe-superset resolution (keep the built-in defaults plus every listed path),
/// the rewrite is mechanical — see the conflict branch in `rewrite_registration`.
const RESOLVABLE_NEEDS_JUDGMENT: &[&str] = &["ZEN_DANGER_PATHS_CONFLICT"];

/// Apply exactly ONE finding, identified by its stable [`UpgradeFinding::id`],
/// reusing the same atomic write-back machinery as the bulk auto-heal pass. This
/// is the targeted path the orchestrator invokes once the user approves a
/// needs-judgment fix (`shelbi config upgrade --apply-finding <id>`).
///
/// The finding is re-detected fresh (never trusted from a possibly-stale channel
/// file) and matched by id, then handed to [`apply_auto_heal`] as a
/// single-finding report — so only that finding's code, on that one surface, is
/// touched; every other finding is left untouched. A needs-judgment finding is
/// applied only when its code is in [`RESOLVABLE_NEEDS_JUDGMENT`]; approving it
/// promotes it to `AutoHeal` for this one write so the existing healer resolves
/// it. Returns the change(s) written (empty if a healer safe-skipped).
pub fn apply_single_finding(projects: &[String], id: &str) -> anyhow::Result<Vec<AppliedChange>> {
    let report = super::config_upgrade::detect(projects)?;
    let Some(finding) = report.findings.iter().find(|f| f.id == id) else {
        anyhow::bail!(
            "no config-upgrade finding with id `{id}` (it may already be resolved — \
             rerun `shelbi config upgrade --needs-judgment` for the current channel)"
        );
    };

    if finding.classification == Classification::NeedsJudgment
        && !RESOLVABLE_NEEDS_JUDGMENT.contains(&finding.code.as_str())
    {
        anyhow::bail!(
            "finding `{id}` [{}] has no mechanical resolution — apply its fix by editing \
             {} directly: {}",
            finding.code,
            finding.file.display(),
            finding.proposed_fix
        );
    }

    // A single-finding report, promoted to AutoHeal so the shared write-back
    // applies it. Cloning keeps every other field (surface, location, code) so
    // the healer targets the exact construct this finding describes.
    let mut approved = finding.clone();
    approved.classification = Classification::AutoHeal;
    let single = UpgradeReport {
        schema_version: report.schema_version,
        shelbi_version: report.shelbi_version.clone(),
        findings: vec![approved],
    };

    let applied = apply_auto_heal(projects, &single);
    if applied.is_empty() {
        anyhow::bail!(
            "could not apply finding `{id}` [{}] to {} — its on-disk form wasn't in the \
             expected shape; apply the fix by hand: {}",
            finding.code,
            finding.file.display(),
            finding.proposed_fix
        );
    }
    Ok(applied)
}

/// Dispatch a single surface's auto-heal findings to the right healer, mirroring
/// the detection dispatch in [`super::config_upgrade`].
fn heal_surface(entry: &InventoryEntry, findings: &[&UpgradeFinding], applied: &mut Vec<AppliedChange>) {
    let codes: BTreeSet<&str> = findings.iter().map(|f| f.code.as_str()).collect();

    // File-shape (sibling-rename) findings carry the *legacy* path in `file`;
    // handle them first and independently of the content healers.
    for f in findings {
        if matches!(f.code.as_str(), "STATUSES_YML_EXTENSION" | "WORKER_SETTINGS_TEMPLATE_RENAME") {
            heal_rename(entry, f, applied);
        }
    }

    // Materialize a missing lifecycle-owned shipped default (the per-project
    // `pr-template.md`). Independent of the content healers below.
    if codes.contains(PR_TEMPLATE_MISSING) {
        heal_missing_pr_template(entry, applied);
    }
    if codes.contains(CHANGELOG_TEMPLATE_MISSING) {
        heal_missing_default(
            entry,
            shelbi_state::DEFAULT_CHANGELOG_TEMPLATE,
            CHANGELOG_TEMPLATE_MISSING,
            applied,
        );
    }
    // Move a changelog template still on an earlier shipped default to the
    // current one (an edited one is never flagged).
    if codes.contains(CHANGELOG_TEMPLATE_PRIOR_DEFAULT) {
        heal_prior_changelog_template(entry, applied);
    }
    // Same shape for the shared agent preamble that carries the hub-safety
    // rules (`agents/_shared/preamble.md`).
    if codes.contains(SHARED_PREAMBLE_MISSING) {
        heal_missing_default(
            entry,
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
            SHARED_PREAMBLE_MISSING,
            applied,
        );
    }

    // Rewrite legacy tmux-command passages in an agent's instructions / the
    // load-run skill to the session backend. A Markdown surface that doesn't
    // match the YAML/JSON branches below, so handled independently.
    if codes.contains(TMUX_INSTRUCTION_AUTOHEAL_CODE) {
        heal_tmux_instructions(entry, applied);
    }

    // Rewrite the orchestrator `Reporting` passage from its workspace-subject
    // wording to the issue-subject form. A Markdown surface, handled
    // independently of the YAML/JSON content healers below.
    if codes.contains(REPORTING_SUBJECT_AUTOHEAL_CODE) {
        heal_reporting_subject(entry, applied);
    }

    // Point the orchestrator at the one handoff file, `handoff.md`. A literal
    // path swap in Markdown, handled independently like the rewrite above.
    if codes.contains(ORCH_HANDOFF_PATH_AUTOHEAL_CODE) {
        heal_orchestrator_handoff_path(entry, applied);
    }

    // Drop the title heading that opens the orchestrator's task body
    // templates. A line removal in Markdown, handled like the rewrite above.
    if codes.contains(ORCH_BODY_TITLE_HEADING_CODE) {
        heal_orchestrator_body_title_heading(entry, applied);
    }

    // Add the tracker-ownership dispatch rule to an unedited orchestrator copy
    // (an edited one gets a needs-judgment finding instead, never a write).
    if codes.contains(TRACKER_OWNERSHIP_AUTOHEAL_CODE) {
        heal_tracker_ownership(entry, applied);
    }

    // Then the `claim=on_start` paragraph after it (re-reads the file, so a
    // copy the ownership heal just patched gets it in the same pass).
    if codes.contains(CLAIM_ON_START_AUTOHEAL_CODE) {
        heal_claim_on_start(entry, applied);
    }

    // Make the orchestrator's "don't move to `done`" / "don't auto-promote"
    // rules hold only with Zen off (an edited copy gets a needs-judgment
    // finding instead, never a write).
    if codes.contains(ZEN_CARVEOUTS_AUTOHEAL_CODE) {
        heal_zen_carveouts(entry, applied);
    }

    // Add the marked awareness (v2) counterparts to the orchestrator's
    // shipped heartbeat passages. In-place Markdown like the tracker rewrite,
    // and after it (and the tmux rewrite), so it matches the passages those
    // just refreshed; it re-reads the file.
    if codes.contains(AWARENESS_VARIANTS_AUTOHEAL_CODE) {
        heal_awareness_variants(entry, applied);
    }

    // Append the `## Docs` section to orchestrator instructions or a shared
    // preamble that lack it. Additive like the Changelog rule and the Jobs
    // section below, and ahead of them so a file missing both ends with the
    // older section, as before; it re-reads the file.
    // Swap a shipped pre-rename `## Wiki` section for the `## Docs` one, in
    // place (an edited one is the orchestrator's to rename).
    if codes.contains(super::config_upgrade::ORCH_WIKI_RULE) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::ORCH_WIKI_RULE,
            super::config_upgrade::replace_orchestrator_wiki_section,
        );
    }
    if codes.contains(super::config_upgrade::SHARED_PREAMBLE_WIKI_SECTION) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::SHARED_PREAMBLE_WIKI_SECTION,
            super::config_upgrade::replace_preamble_wiki_section,
        );
    }
    // The same for a shipped `## Docs` section that makes plans by file name.
    if codes.contains(super::config_upgrade::ORCH_DOCS_RULE_BY_PATH) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::ORCH_DOCS_RULE_BY_PATH,
            super::config_upgrade::replace_orchestrator_docs_by_path,
        );
    }
    if codes.contains(super::config_upgrade::SHARED_PREAMBLE_DOCS_BY_PATH) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::SHARED_PREAMBLE_DOCS_BY_PATH,
            super::config_upgrade::replace_preamble_docs_by_path,
        );
    }
    // And for one from before it covered links and images in the docs.
    if codes.contains(super::config_upgrade::SHARED_PREAMBLE_DOCS_LINKS_MISSING) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::SHARED_PREAMBLE_DOCS_LINKS_MISSING,
            super::config_upgrade::replace_preamble_unlinked_docs,
        );
    }
    // And for one from before `shelbi docs` could add an image.
    if codes.contains(super::config_upgrade::SHARED_PREAMBLE_DOCS_ATTACH_MISSING) {
        heal_docs_section(
            entry,
            applied,
            super::config_upgrade::SHARED_PREAMBLE_DOCS_ATTACH_MISSING,
            super::config_upgrade::replace_preamble_unattached_docs,
        );
    }
    if codes.contains(ORCH_DOCS_RULE_MISSING) {
        heal_docs_section(entry, applied, ORCH_DOCS_RULE_MISSING, append_orchestrator_docs_section);
    }
    if codes.contains(SHARED_PREAMBLE_DOCS_MISSING) {
        heal_docs_section(entry, applied, SHARED_PREAMBLE_DOCS_MISSING, append_preamble_docs_section);
    }

    // Append the orchestrator's section on projects without Git or GitHub.
    // Additive like the `## Docs` one, and it re-reads the file.
    if codes.contains(super::config_upgrade::ORCH_PROJECT_KINDS_CODE) {
        heal_section(
            entry,
            applied,
            super::config_upgrade::ORCH_PROJECT_KINDS_CODE,
            "append-project-kinds-section",
            super::config_upgrade::append_project_kinds_section,
        );
    }

    // Append the orchestrator's `## Changelog` rule to instructions that lack
    // it. Purely additive Markdown, handled independently like the ones above;
    // it runs after the in-place tracker rewrite and re-reads the file.
    if codes.contains(ORCH_CHANGELOG_RULE_MISSING) {
        heal_orchestrator_changelog(entry, applied);
    }

    // Insert the first-boot agent instruction files step before the first-boot
    // workspace interview. Additive Markdown in place (plus the shipped
    // bootstrap pointer, when verbatim); it re-reads the file.
    if codes.contains(super::config_upgrade::ORCH_FIRST_BOOT_AGENT_FILES_CODE) {
        heal_first_boot_agent_files(entry, applied);
    }

    // Insert the first-boot project icon step before the other first-boot
    // steps, so after the one above. It re-reads the file.
    if codes.contains(super::config_upgrade::ORCH_FIRST_BOOT_ICON_CODE) {
        heal_first_boot_icon(entry, applied);
    }

    // Append the shared preamble's `## Jobs` section. Additive like the
    // Changelog rule; it runs after a missing preamble was materialized above
    // (which already carries it) and re-reads the file.
    if codes.contains(SHARED_PREAMBLE_JOBS_MISSING) {
        heal_shared_preamble_jobs(entry, applied);
    }

    // Then the `## Simulators` section, which goes after it.
    if codes.contains(SHARED_PREAMBLE_SIMULATORS_MISSING) {
        heal_shared_preamble_simulators(entry, applied);
    }
    // Or, where it shipped before Android emulators ran, the current one in its
    // place.
    if codes.contains(super::config_upgrade::SHARED_PREAMBLE_SIMULATORS_IOS_ONLY) {
        heal_section(
            entry,
            applied,
            super::config_upgrade::SHARED_PREAMBLE_SIMULATORS_IOS_ONLY,
            "simulators-section",
            super::config_upgrade::replace_preamble_ios_only_simulators,
        );
    }

    // Add `--no-fail-fast` to fail-fast `cargo test` local checks. A surgical,
    // surface-agnostic line edit (registration YAML and per-workflow YAML
    // alike), so it's handled independently of the format-specific content
    // healers below and preserves authored comments.
    if codes.contains("ZEN_CARGO_TEST_NO_FAIL_FAST") {
        heal_zen_cargo_test_fail_fast(entry, applied);
    }

    let id = entry.logical_id.as_str();
    if id.ends_with(".registration")
        || id.ends_with(".registration.shared")
        || id.ends_with(".registration.local")
    {
        if codes.contains(super::config_upgrade::PROJECT_GIT_HOST_CODE) {
            heal_git_host(entry, applied);
        }
        heal_registration(entry, &codes, applied);
    } else if id.ends_with(".statuses") {
        heal_statuses(entry, applied);
    } else if id.contains(".workflow.") {
        heal_workflow(entry, &codes, applied);
    } else if id == "global.preferences" {
        heal_keymap(entry, &codes, applied);
        heal_legacy_theme(entry, &codes, applied);
    } else if matches!(entry.format, SurfaceFormat::Json)
        && (id.ends_with(".settings") || id.ends_with("workspace-settings-template"))
    {
        heal_settings(entry, &codes, applied);
    }
}

// ---------------------------------------------------------------------------
// Project registration YAML — structural mutation

/// Save `git.host: github` for a project that was already using GitHub
/// ([`shelbi_state::project_properties::pin_git_host`]), comments kept. A file
/// that sets a host by now is left alone.
fn heal_git_host(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Some(out) = shelbi_state::project_properties::pin_git_host(&text, shelbi_core::GitHost::Github) else {
        return;
    };
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, super::config_upgrade::PROJECT_GIT_HOST_CODE, path, "git.host->github".into());
}

fn heal_registration(entry: &InventoryEntry, codes: &BTreeSet<&str>, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Some((out, changes)) = rewrite_registration(&text, codes) else {
        return;
    };
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    for (code, detail) in changes {
        record(applied, entry, code, path, detail);
    }
}

// ---------------------------------------------------------------------------
// zen.checks.local — surgical line edit (comment-preserving, surface-agnostic)

/// Heal a `ZEN_CARGO_TEST_NO_FAIL_FAST` finding: add `--no-fail-fast` to every
/// fail-fast `cargo test` command in the surface's `zen.checks.local` list.
///
/// A surgical, line-oriented rewrite (not a `yaml_serde` round-trip) so authored
/// comments survive — and so it heals the project-registration YAML and a
/// per-workflow YAML with one code path. We re-parse to confirm which commands
/// genuinely live under `zen.checks.local`, then rewrite only the raw lines
/// whose sequence-item value is exactly one of those commands. Safe-skip (leave
/// the finding reported) if the file doesn't parse or no line matches a parsed
/// command — nothing is ever mangled.
fn heal_zen_cargo_test_fail_fast(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(value) = yaml_serde::from_str::<Value>(&text) else {
        return;
    };
    // The exact command strings that need rewriting, taken from the surface's
    // `zen.checks.local` list (top-level `zen:` on both registration and
    // per-workflow files).
    let mut targets: Vec<String> = Vec::new();
    if let Some(local) = get(&value, "zen")
        .and_then(|z| get(z, "checks"))
        .and_then(|c| get(c, "local"))
        .and_then(Value::as_sequence)
    {
        for cmd in local.iter().filter_map(Value::as_str) {
            if cargo_test_without_no_fail_fast(cmd) {
                targets.push(cmd.to_string());
            }
        }
    }
    if targets.is_empty() {
        return;
    }

    let mut healed = 0usize;
    let rewritten_lines: Vec<String> = text
        .lines()
        .map(|line| match rewrite_cargo_test_line(line, &targets) {
            Some(new_line) => {
                healed += 1;
                new_line
            }
            None => line.to_string(),
        })
        .collect();
    if healed == 0 {
        return;
    }
    let mut new_text = rewritten_lines.join("\n");
    if text.ends_with('\n') {
        new_text.push('\n');
    }
    if new_text == text {
        return;
    }
    if let Err(e) = write_atomic(path, &new_text) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        "ZEN_CARGO_TEST_NO_FAIL_FAST",
        path,
        format!("cargo-test+no-fail-fast:{healed}"),
    );
}

/// If `line` is a YAML sequence item (`<indent>- <value>`) whose scalar value is
/// one of the fail-fast `cargo test` `targets`, return the line with
/// `--no-fail-fast` inserted — preserving the indent, the list marker, any
/// surrounding quotes, and a trailing inline comment. `None` otherwise.
fn rewrite_cargo_test_line(line: &str, targets: &[String]) -> Option<String> {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);
    let value_part = rest.strip_prefix("- ")?;

    // Quoted scalar: `'cmd'` / `"cmd"`, with anything after the closing quote
    // (e.g. an inline comment) preserved verbatim.
    if let Some(q) = value_part.chars().next().filter(|c| *c == '\'' || *c == '"') {
        let body = value_part.strip_prefix(q)?;
        let end = body.find(q)?;
        let inner = &body[..end];
        if !targets.iter().any(|t| t == inner) {
            return None;
        }
        let rewritten = insert_no_fail_fast(inner)?;
        return Some(format!("{indent}- {q}{rewritten}{q}{}", &body[end + 1..]));
    }

    // Unquoted scalar, possibly with a trailing ` # comment` (YAML starts an
    // inline comment at whitespace + `#`).
    let (cmd_part, comment) = match value_part.find(" #") {
        Some(i) => (&value_part[..i], &value_part[i..]),
        None => (value_part, ""),
    };
    let cmd = cmd_part.trim_end();
    if !targets.iter().any(|t| t == cmd) {
        return None;
    }
    let rewritten = insert_no_fail_fast(cmd)?;
    Some(format!("{indent}- {rewritten}{comment}"))
}

/// Apply the registration auto-heals present in `codes` to a parsed YAML value,
/// returning the re-serialized text and the per-code change details. Returns
/// `None` if the file doesn't parse or nothing changed.
fn rewrite_registration(text: &str, codes: &BTreeSet<&str>) -> Option<(String, Vec<(&'static str, String)>)> {
    let mut value: Value = yaml_serde::from_str(text).ok()?;
    let map = value.as_mapping_mut()?;
    let mut changes: Vec<(&'static str, String)> = Vec::new();

    // Top-level `workers:` -> `workspaces:` (position-preserving). Skip if a
    // `workspaces:` already exists — merging the two is a judgment call.
    if codes.contains("PROJECT_WORKERS_KEY_DEPRECATED")
        && map.contains_key(vs("workers"))
        && !map.contains_key(vs("workspaces"))
    {
        rename_top_key(map, "workers", "workspaces");
        changes.push(("PROJECT_WORKERS_KEY_DEPRECATED", "workers->workspaces".into()));
    }

    // Top-level `wiki:` -> `docs:` (position-preserving), the block's name
    // before Documentation was called that. Detection routes a file that
    // has both to needs-judgment; re-check so a `docs:` block is never lost.
    if codes.contains(super::config_upgrade::PROJECT_WIKI_KEY_CODE)
        && map.contains_key(vs("wiki"))
        && !map.contains_key(vs("docs"))
    {
        rename_top_key(map, "wiki", "docs");
        changes.push((super::config_upgrade::PROJECT_WIKI_KEY_CODE, "wiki->docs".into()));
    }

    // `display_name:` -> `name:`. Every auto-heal case converges on the same
    // end state: the label lives on `name:` and `display_name:` is dropped.
    if codes.contains("PROJECT_DISPLAY_NAME_DEPRECATED") {
        if let Some(display) = map.get(vs("display_name")).cloned() {
            map.shift_remove(vs("display_name"));
            map.insert(vs("name"), display); // updates in place, or appends
            changes.push(("PROJECT_DISPLAY_NAME_DEPRECATED", "display_name->name".into()));
        }
    }

    // Removed top-level keys — only the *inert* ones are auto-heal (detection
    // routes a removed key that still holds data to needs-judgment). Re-check
    // inertness here so a needs-judgment removed key is never dropped.
    if codes.contains("PROJECT_REMOVED_KEY") {
        for key in REMOVED_PROJECT_KEYS {
            let present_inert = map.get(vs(key)).map(is_inert).unwrap_or(false);
            if present_inert {
                map.shift_remove(vs(key));
                changes.push(("PROJECT_REMOVED_KEY", format!("drop:{key}")));
            }
        }
    }

    // Workspace-item edits: scoped to the workspaces/workers sequence so a
    // top-level `orchestrator.runner` (a *current* field) is never touched.
    for ws_key in ["workspaces", "workers"] {
        if let Some(seq) = map.get_mut(vs(ws_key)).and_then(Value::as_sequence_mut) {
            for item in seq.iter_mut() {
                let Some(m) = item.as_mapping_mut() else {
                    continue;
                };
                if codes.contains("WORKSPACE_RUNNER_REMOVED") && m.shift_remove(vs("runner")).is_some() {
                    changes.push(("WORKSPACE_RUNNER_REMOVED", "drop:runner".into()));
                }
                if codes.contains("WORKSPACE_ROLE_DEPRECATED") {
                    apply_role(m, &mut changes);
                }
                if codes.contains("TAG_SHORTHAND_DEPRECATED") {
                    apply_tag_shorthand(m, &mut changes);
                }
            }
        }
    }

    // Machine-item tag shorthand.
    if codes.contains("TAG_SHORTHAND_DEPRECATED") {
        if let Some(seq) = map.get_mut(vs("machines")).and_then(Value::as_sequence_mut) {
            for item in seq.iter_mut() {
                if let Some(m) = item.as_mapping_mut() {
                    apply_tag_shorthand(m, &mut changes);
                }
            }
        }
    }

    // `zen.danger_paths: [..]` (bare seq) -> `{ extend: [..] }`.
    if codes.contains("ZEN_DANGER_PATHS_BARE_SEQ") {
        if let Some(zen) = map.get_mut(vs("zen")).and_then(Value::as_mapping_mut) {
            if let Some(dp) = zen.get(vs("danger_paths")).cloned() {
                if dp.is_sequence() {
                    let mut wrapper = Mapping::new();
                    wrapper.insert(vs("extend"), dp);
                    zen.insert(vs("danger_paths"), Value::Mapping(wrapper));
                    changes.push(("ZEN_DANGER_PATHS_BARE_SEQ", "danger_paths->extend".into()));
                }
            }
        }
    }

    // `zen.danger_paths: { extend: A, override: B }` -> `{ extend: A ∪ B }`.
    // Detection classifies this as NeedsJudgment (the extend-vs-override intent
    // can't be inferred), so this branch NEVER fires on the unattended auto-heal
    // pass — `apply_auto_heal` filters to AutoHeal findings and this code is not
    // one. It runs only through the targeted `apply_single_finding` path, where
    // the user has explicitly approved the documented safe-superset resolution:
    // keep the built-in defaults (extend) plus every path from both lists.
    if codes.contains("ZEN_DANGER_PATHS_CONFLICT") {
        if let Some(zen) = map.get_mut(vs("zen")).and_then(Value::as_mapping_mut) {
            if let Some(dp) = zen.get_mut(vs("danger_paths")).and_then(Value::as_mapping_mut) {
                let extend = dp.get(vs("extend")).and_then(Value::as_sequence).cloned();
                let overridden = dp.get(vs("override")).and_then(Value::as_sequence).cloned();
                if let (Some(ext), Some(ovr)) = (extend, overridden) {
                    let mut merged: Vec<Value> = Vec::new();
                    for v in ext.into_iter().chain(ovr) {
                        if !merged.contains(&v) {
                            merged.push(v);
                        }
                    }
                    let mut wrapper = Mapping::new();
                    wrapper.insert(vs("extend"), Value::Sequence(merged));
                    zen.insert(vs("danger_paths"), Value::Mapping(wrapper));
                    changes
                        .push(("ZEN_DANGER_PATHS_CONFLICT", "extend+override->extend".into()));
                }
            }
        }
    }

    if changes.is_empty() {
        return None;
    }
    let out = yaml_serde::to_string(&value).ok()?;
    Some((out, changes))
}

/// Drop the legacy `role:` from a workspace map. `role: Review` folds into
/// `tags: [review]`; any other role carried no tag and is simply removed.
fn apply_role(m: &mut Mapping, changes: &mut Vec<(&'static str, String)>) {
    let Some(role) = m.get(vs("role")).and_then(Value::as_str).map(str::to_string) else {
        return;
    };
    m.shift_remove(vs("role"));
    if role.eq_ignore_ascii_case("review") {
        merge_tag(m, "review");
        changes.push(("WORKSPACE_ROLE_DEPRECATED", "role:review->tags".into()));
    } else {
        changes.push(("WORKSPACE_ROLE_DEPRECATED", format!("drop:role:{role}")));
    }
}

/// Normalize the scalar `tag:` alias and the bare-string `tags:` shorthand into
/// the canonical `tags: [..]` list on a workspace/machine map.
fn apply_tag_shorthand(m: &mut Mapping, changes: &mut Vec<(&'static str, String)>) {
    if let Some(tag) = m.get(vs("tag")).and_then(Value::as_str).map(str::to_string) {
        m.shift_remove(vs("tag"));
        merge_tag(m, &tag);
        changes.push(("TAG_SHORTHAND_DEPRECATED", "tag->tags".into()));
    }
    // A bare-string `tags: x` (only if `tags` is still a scalar after any
    // `tag:` merge above folded it into a list).
    if let Some(Value::String(s)) = m.get(vs("tags")).cloned() {
        m.insert(vs("tags"), Value::Sequence(vec![Value::String(s)]));
        changes.push(("TAG_SHORTHAND_DEPRECATED", "tags-string->list".into()));
    }
}

/// Ensure `m["tags"]` is a list containing `tag`, folding a prior scalar/string
/// form in without dropping any existing entry.
fn merge_tag(m: &mut Mapping, tag: &str) {
    let existing = m.get(vs("tags")).cloned();
    let mut seq = match existing {
        Some(Value::Sequence(s)) => s,
        Some(Value::String(s)) => vec![Value::String(s)],
        _ => Vec::new(),
    };
    if !seq.iter().any(|v| v.as_str() == Some(tag)) {
        seq.push(Value::String(tag.to_string()));
    }
    m.insert(vs("tags"), Value::Sequence(seq));
}

/// Rename a top-level mapping key while preserving every entry's position.
fn rename_top_key(map: &mut Mapping, from: &str, to: &str) {
    let taken = std::mem::take(map);
    for (k, v) in taken {
        if k == vs(from) {
            map.insert(vs(to), v);
        } else {
            map.insert(k, v);
        }
    }
}

// ---------------------------------------------------------------------------
// statuses.yaml — surgical id rewrite (comment-preserving)

fn heal_statuses(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let Ok(value) = yaml_serde::from_str::<Value>(&text) else {
        return;
    };
    let Some(seq) = get(&value, "statuses").and_then(Value::as_sequence) else {
        return;
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for item in seq {
        if let Some(raw) = get(item, "id").and_then(Value::as_str) {
            if let Some(canonical) = legacy_status_id(raw) {
                pairs.push((raw.to_string(), canonical));
            }
        }
    }
    if pairs.is_empty() {
        return;
    }
    let mut current = text.clone();
    let mut changes: Vec<(&'static str, String)> = Vec::new();
    for (legacy, canonical) in pairs {
        if let Some(next) = swap_scalar_value(&current, "id", &legacy, &canonical) {
            current = next;
            changes.push(("STATUS_ID_LEGACY", format!("{legacy}->{canonical}")));
        }
    }
    if changes.is_empty() || current == text {
        return;
    }
    if let Err(e) = write_atomic(path, &current) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    for (code, detail) in changes {
        record(applied, entry, code, path, detail);
    }
}

// ---------------------------------------------------------------------------
// workflow YAML — surgical name/agent edits + file rename

fn heal_workflow(entry: &InventoryEntry, codes: &BTreeSet<&str>, applied: &mut Vec<AppliedChange>) {
    let src = entry.canonical_path.clone();
    let Ok(original) = fs::read_to_string(&src) else {
        return;
    };
    let mut text = original.clone();
    let mut changes: Vec<(&'static str, String)> = Vec::new();

    // Fill the derived `agent:` for each bare `owner: agent` status.
    if codes.contains("WORKFLOW_BARE_OWNER") {
        let categories = sibling_status_categories(&src);
        if let Some((next, ids)) = insert_bare_owner_agents(&text, &categories) {
            text = next;
            for id in ids {
                changes.push(("WORKFLOW_BARE_OWNER", format!("agent@{id}")));
            }
        }
    }

    // Rename the legacy `default` workflow to `task`. This is all-or-nothing so
    // we never leave a half-healed file (e.g. a `default.yaml` whose declared
    // name is `task`, which would then trip the loader's name/file mismatch
    // check). Two shapes:
    //   * a `default.yaml` on disk: rename the file to `task.yaml` and swap any
    //     `name: default` inside it. Skipped entirely if a `task.yaml` already
    //     exists (the existing default-workflow migration owns that
    //     reconciliation) so the finding stays reported rather than clashing.
    //   * a differently-named file that merely declares `name: default`: swap
    //     the name in place (no rename).
    let mut dest = src.clone();
    let mut renamed = false;
    if codes.contains("WORKFLOW_DEFAULT_NAME") {
        let is_default_file = src.file_stem().and_then(|s| s.to_str()) == Some("default");
        if is_default_file {
            let target = src.with_file_name("task.yaml");
            if !target.exists() {
                dest = target;
                renamed = true;
                if let Some(next) = swap_scalar_value(&text, "name", "default", "task") {
                    text = next;
                    changes.push(("WORKFLOW_DEFAULT_NAME", "name:default->task".into()));
                }
            }
            // else: `task.yaml` already present — leave `default.yaml` untouched.
        } else if let Some(next) = swap_scalar_value(&text, "name", "default", "task") {
            text = next;
            changes.push(("WORKFLOW_DEFAULT_NAME", "name:default->task".into()));
        }
    }

    if text == original && !renamed {
        return;
    }
    if let Err(e) = write_atomic(&dest, &text) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", dest.display());
        return;
    }
    if renamed {
        let _ = fs::remove_file(&src);
        changes.push(("WORKFLOW_DEFAULT_NAME", "file:default.yaml->task.yaml".into()));
    }
    for (code, detail) in changes {
        record(applied, entry, code, &dest, detail);
    }
}

/// Load `id -> category` from the workflow file's sibling `statuses.yaml`, used
/// to derive the `agent:` for a bare `owner: agent` status when the workflow
/// entry doesn't carry an inline `category:`.
fn sibling_status_categories(workflow_path: &Path) -> HashMap<String, StatusCategory> {
    let mut map = HashMap::new();
    let Some(dir) = workflow_path.parent() else {
        return map;
    };
    let Ok(text) = fs::read_to_string(dir.join("statuses.yaml")) else {
        return map;
    };
    let Ok(statuses) = shelbi_core::ProjectStatuses::from_yaml_str(&text) else {
        return map;
    };
    for id in statuses.ids() {
        if let Some(status) = statuses.get(id) {
            map.insert(id.to_string(), status.category);
        }
    }
    map
}

/// For each `owner: agent` status with no `agent:`, insert the derived agent
/// line after its owner line. Returns the rewritten text and the healed status
/// ids, or `None` if nothing applied.
fn insert_bare_owner_agents(
    text: &str,
    categories: &HashMap<String, StatusCategory>,
) -> Option<(String, Vec<String>)> {
    let targets = bare_owner_targets(text, categories);
    if targets.is_empty() {
        return None;
    }
    let target_agent: HashMap<&str, &str> =
        targets.iter().map(|(id, agent)| (id.as_str(), *agent)).collect();

    let mut out: Vec<String> = Vec::new();
    let mut inserted: Vec<String> = Vec::new();
    let mut in_statuses = false;
    let mut current_id: Option<String> = None;

    for line in text.lines() {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();

        if indent == 0 && trimmed.starts_with("statuses:") {
            in_statuses = true;
            out.push(line.to_string());
            continue;
        }
        // The statuses block ends at the next indent-0 *mapping key* — a
        // zero-indented `- ` sequence item is still inside the block (block
        // sequences may sit at the parent key's indent in YAML).
        if in_statuses
            && indent == 0
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && !trimmed.starts_with("- ")
            && trimmed != "-"
        {
            in_statuses = false;
        }

        if in_statuses {
            // A new sequence item resets the item-scoped id tracking.
            if trimmed.starts_with("- ") || trimmed == "-" {
                current_id = None;
            }
            if let Some(id) = kv(trimmed, "id") {
                current_id = Some(id);
            }
            if let Some(owner) = kv(trimmed, "owner") {
                if owner.eq_ignore_ascii_case("agent") {
                    if let Some(id) = current_id.clone() {
                        if let Some(agent) = target_agent.get(id.as_str()) {
                            out.push(line.to_string());
                            out.push(owner_agent_line(line, agent));
                            inserted.push(id);
                            current_id = None; // one insert per status
                            continue;
                        }
                    }
                }
            }
        }
        out.push(line.to_string());
    }

    if inserted.is_empty() {
        return None;
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    Some((joined, inserted))
}

/// Ordered `(status_id, derived_agent)` for every bare `owner: agent` status.
/// The agent is derived from the status category — `ready -> orchestrator`,
/// `active -> developer` (the only categories with a default; see
/// `shelbi_core::workflow`'s `resolve_owner_agent`). A category with no default
/// is skipped (left reported) rather than guessed.
fn bare_owner_targets(text: &str, categories: &HashMap<String, StatusCategory>) -> Vec<(String, &'static str)> {
    let Ok(value) = yaml_serde::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(seq) = get(&value, "statuses").and_then(Value::as_sequence) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in seq {
        let Some(m) = item.as_mapping() else {
            continue;
        };
        let is_bare_agent = m
            .get(vs("owner"))
            .and_then(Value::as_str)
            .is_some_and(|o| o.eq_ignore_ascii_case("agent"))
            && m.get(vs("agent")).and_then(Value::as_str).is_none();
        if !is_bare_agent {
            continue;
        }
        let Some(id) = m.get(vs("id")).and_then(Value::as_str) else {
            continue;
        };
        // Prefer an inline `category:`, else the sibling statuses.yaml.
        let inline = m.get(vs("category")).and_then(Value::as_str);
        let derived = match inline {
            Some("ready") => Some("orchestrator"),
            Some("active") => Some("developer"),
            Some(_) => None,
            None => match categories.get(id) {
                Some(StatusCategory::Ready) => Some("orchestrator"),
                Some(StatusCategory::Active) => Some("developer"),
                _ => None,
            },
        };
        if let Some(agent) = derived {
            out.push((id.to_string(), agent));
        }
    }
    out
}

/// Build the inserted `agent: <name>` line at the same key indent as the owner
/// line it follows (accounting for a `- owner:` dash-prefixed form).
fn owner_agent_line(owner_line: &str, agent: &str) -> String {
    let trimmed = owner_line.trim_start();
    let indent = owner_line.len() - trimmed.len();
    let extra = if trimmed.starts_with("- ") { 2 } else { 0 };
    format!("{}agent: {}", " ".repeat(indent + extra), agent)
}

// ---------------------------------------------------------------------------
// settings JSON — refresh / anchor / quote

fn heal_settings(entry: &InventoryEntry, codes: &BTreeSet<&str>, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let is_template = entry.logical_id.ends_with("workspace-settings-template");
    let refresh_needed = codes.contains("SETTINGS_LEGACY_WORKER_PLACEHOLDER")
        || codes.contains("SETTINGS_STALE_CLAUDE_HOOK");

    if refresh_needed {
        // The workspace-settings template: drive the state layer's existing
        // self-heal, which refreshes it to the shipped default and honors a
        // custom-template override (SkippedOverride) — no double-heal, no fight.
        if is_template {
            let project = scope_label(&entry.scope);
            if let Ok(loaded) = shelbi_state::load_project(project) {
                if let Ok(outcome) = shelbi_state::self_heal_workspace_settings_template(&loaded) {
                    if matches!(
                        outcome,
                        shelbi_state::WorkspaceSettingsTemplateOutcome::Overwritten { .. }
                            | shelbi_state::WorkspaceSettingsTemplateOutcome::Created
                    ) {
                        record_refresh(entry, codes, path, applied);
                    }
                }
            }
            return; // a full refresh subsumes any anchor/quote fix
        }
        // A lifecycle-owned default-agent settings.json is materialized from the
        // same shipped template, so refreshing to it is correct.
        if entry.lifecycle_owned {
            if write_atomic(path, shelbi_state::DEFAULT_WORKSPACE_SETTINGS_TEMPLATE).is_ok() {
                record_refresh(entry, codes, path, applied);
            }
            return;
        }
        // A custom (non-lifecycle-owned) agent settings.json with a legacy
        // placeholder has no shipped default to refresh from — leave that
        // finding reported, but still apply the lossless anchor/quote heals
        // below if they're also present.
    }

    // Lossless, `.shelbi/hooks/`-scoped path anchoring + shell-quoting. Reuse
    // the orchestrator's deploy-time transforms verbatim so the two paths can
    // never disagree, and both are idempotent.
    let healed = shelbi_orchestrator::workspace::quote_shelbi_hook_commands(
        &shelbi_orchestrator::workspace::anchor_shelbi_hook_paths(&text),
    );
    if healed == text {
        return;
    }
    if let Err(e) = write_atomic(path, &healed) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    if codes.contains("SETTINGS_HOOK_PATH_UNANCHORED") {
        record(applied, entry, "SETTINGS_HOOK_PATH_UNANCHORED", path, "anchor:$CLAUDE_PROJECT_DIR".into());
    }
    if codes.contains("SETTINGS_HOOK_CMD_UNQUOTED") {
        record(applied, entry, "SETTINGS_HOOK_CMD_UNQUOTED", path, "shell-quote".into());
    }
}

/// Record a disclosure for each refresh-class code that was present.
fn record_refresh(entry: &InventoryEntry, codes: &BTreeSet<&str>, path: &Path, applied: &mut Vec<AppliedChange>) {
    for code in ["SETTINGS_LEGACY_WORKER_PLACEHOLDER", "SETTINGS_STALE_CLAUDE_HOOK"] {
        if codes.contains(code) {
            record(applied, entry, code, path, "refresh-shipped-default".into());
        }
    }
}

// ---------------------------------------------------------------------------
// global config.yaml keymap — drive the existing loader migration

fn heal_keymap(entry: &InventoryEntry, codes: &BTreeSet<&str>, applied: &mut Vec<AppliedChange>) {
    if !codes.contains("KEYMAP_ZEN_TOGGLE_LEGACY") {
        return;
    }
    // The keymap loader owns the move: it copies a non-default binding into
    // keys.yaml (preserving the bound key) and removes the legacy field from
    // config.yaml so the detector stops flagging it. `heal_legacy_zen_toggle`
    // returns an events.log-token-safe `old->new` detail on success, or None
    // when there's nothing on disk to heal (or a write failed) — leave that
    // reported for the next run.
    if let Some(detail) = shelbi_state::keymap::heal_legacy_zen_toggle() {
        record(
            applied,
            entry,
            "KEYMAP_ZEN_TOGGLE_LEGACY",
            &entry.canonical_path,
            detail,
        );
    }
}

// ---------------------------------------------------------------------------
// global config.yaml theme — the shared `theme:` into each client's keys

/// Move the legacy shared `theme:` into `tui:` and `desktop:` and remove it
/// ([`shelbi_app::theme::resolve::migrate_legacy`], which holds the table).
/// Patched as text ([`shelbi_state::update_user_config`]), so comments and
/// every other key survive. A file that doesn't read is left as it is and
/// stays reported.
fn heal_legacy_theme(entry: &InventoryEntry, codes: &BTreeSet<&str>, applied: &mut Vec<AppliedChange>) {
    use shelbi_app::theme::{omarchy, resolve::migrate_legacy};
    use shelbi_state::ThemeClient;

    if !codes.contains(super::config_upgrade::THEME_SHARED_LEGACY) {
        return;
    }
    let omarchy_present = omarchy::is_present();
    let mut old = None;
    let result = shelbi_state::update_user_config(|cfg| {
        old = cfg.legacy_theme;
        migrate_legacy(cfg, omarchy_present);
    });
    let (Ok(cfg), Some(old)) = (result, old) else {
        return;
    };
    drop_legacy_theme_comment(&entry.canonical_path);
    let keys = |client: ThemeClient| {
        let mode = cfg.theme_keys(client).appearance.map_or("default", appearance_label);
        format!("{}:{mode}", client.key())
    };
    let detail = format!(
        "theme:{}->{},{}",
        appearance_label(old),
        keys(ThemeClient::Tui),
        keys(ThemeClient::Desktop)
    );
    record(
        applied,
        entry,
        super::config_upgrade::THEME_SHARED_LEGACY,
        &entry.canonical_path,
        detail,
    );
}

/// The comment the `shelbi init` scaffold wrote above the shared `theme:`,
/// which says nothing true once the key has moved.
const LEGACY_THEME_COMMENT: &str = "\
## Color theme for the TUI and the desktop app: auto, dark, light. auto (what
## a config without this key gets) follows the system appearance in the
## desktop app and is dark in the TUI.
";

/// Remove [`LEGACY_THEME_COMMENT`] (and the blank line after it) from
/// `path` when it's there word for word; a comment the user wrote or edited
/// stays.
fn drop_legacy_theme_comment(path: &Path) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let block = format!("{LEGACY_THEME_COMMENT}\n");
    let out = if text.contains(&block) {
        text.replacen(&block, "", 1)
    } else {
        text.replacen(LEGACY_THEME_COMMENT, "", 1)
    };
    if out != text {
        if let Err(e) = write_atomic(path, &out) {
            eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        }
    }
}

fn appearance_label(a: shelbi_state::ThemePreference) -> &'static str {
    match a {
        shelbi_state::ThemePreference::Auto => "auto",
        shelbi_state::ThemePreference::Dark => "dark",
        shelbi_state::ThemePreference::Light => "light",
        shelbi_state::ThemePreference::Omarchy => "omarchy",
    }
}

// ---------------------------------------------------------------------------
// File-shape (sibling) renames

fn heal_rename(entry: &InventoryEntry, finding: &UpgradeFinding, applied: &mut Vec<AppliedChange>) {
    let legacy = &finding.file; // sibling-finding stores the legacy path here
    let target = &entry.canonical_path;
    if !legacy.is_file() || target.exists() {
        // Missing source, or canonical already present — don't clobber.
        return;
    }
    // For the settings-template rename, only ever produce the canonical default
    // filename; a project pointing at a custom template path is left alone.
    if finding.code == "WORKER_SETTINGS_TEMPLATE_RENAME"
        && target.file_name().and_then(|f| f.to_str()) != Some("workspace-settings.json.template")
    {
        return;
    }
    if fs::rename(legacy, target).is_ok() {
        let detail = format!("{}->{}", file_label(legacy), file_label(target));
        record(applied, entry, &finding.code, target, detail);
    }
}

// ---------------------------------------------------------------------------
// Missing lifecycle-owned shipped default

/// Materialize the shipped default `pr-template.md` at the entry's canonical
/// path (via [`heal_missing_default`]). Guarded on non-existence so a file
/// created between detection and apply (or a custom one) is never clobbered —
/// the finding stays reported instead.
/// The canonical path was resolved config-mode-aware by the inventory, so this
/// lands in `<repo>/.shelbi/` or `~/.shelbi/projects/<name>/` as appropriate.
fn heal_missing_pr_template(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    heal_missing_default(entry, shelbi_state::DEFAULT_PR_TEMPLATE, PR_TEMPLATE_MISSING, applied);
}

/// Materialize `default` at the entry's canonical path for the missing-default
/// finding `code`. Guarded on non-existence, so a file created between detection
/// and apply is never clobbered.
fn heal_missing_default(
    entry: &InventoryEntry,
    default: &str,
    code: &str,
    applied: &mut Vec<AppliedChange>,
) {
    let path = &entry.canonical_path;
    if path.exists() {
        return;
    }
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            eprintln!(
                "shelbi config-upgrade: creating {} failed: {e}",
                parent.display()
            );
            return;
        }
    }
    if let Err(e) = write_atomic(path, default) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, code, path, "materialize-shipped-default".into());
}

/// Replace a `changelog-template.md` that is still byte-identical to an earlier
/// shipped default with the current one. Re-checked against the file at apply
/// time, so a template edited between detection and apply is never clobbered.
fn heal_prior_changelog_template(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    if !shelbi_state::changelog::is_prior_default_changelog_template(&text) {
        return;
    }
    if let Err(e) = write_atomic(path, shelbi_state::DEFAULT_CHANGELOG_TEMPLATE) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        CHANGELOG_TEMPLATE_PRIOR_DEFAULT,
        path,
        "prior-shipped-default->current".into(),
    );
}

/// Rewrite every exact legacy tmux-command passage in an agent's instructions /
/// the load-run skill to its session-backend form, using the shared
/// [`apply_tmux_instruction_rewrites`] table (the same one the sniffer keys the
/// `INSTRUCTIONS_TMUX_COMMAND` auto-heal on). Deterministic and non-lossy — only
/// exact shipped passages match, so an edited passage (reported needs-judgment)
/// is never touched here. A no-op write (nothing matched) is skipped so the file
/// mtime and the events.log disclosure stay honest.
fn heal_tmux_instructions(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_tmux_instruction_rewrites(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        TMUX_INSTRUCTION_AUTOHEAL_CODE,
        path,
        "tmux-command->shelbi-session".into(),
    );
}

/// Rewrite the orchestrator `Reporting` passage from its workspace-subject form
/// to the issue-subject form via the shared [`apply_reporting_subject_rewrite`]
/// table (the same one the sniffer keys the `INSTRUCTIONS_REPORTING_WORKSPACE_SUBJECT`
/// auto-heal on). Deterministic and non-lossy — only the exact shipped passage
/// matches, so an edited copy (never flagged) is never touched here. A no-op
/// write is skipped so the file mtime and the events.log disclosure stay honest.
fn heal_reporting_subject(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_reporting_subject_rewrite(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        REPORTING_SUBJECT_AUTOHEAL_CODE,
        path,
        "reporting-workspace-subject->issue-subject".into(),
    );
}

/// Rename the orchestrator's pre-upgrade handoff file references to
/// `handoff.md` via the shared [`apply_handoff_path_rewrite`] table (the same
/// one the sniffer keys the `ORCH_HANDOFF_LEGACY_PATH` auto-heal on). Only the
/// path literals change, so the user's edits elsewhere in the file survive. A
/// no-op write is skipped so the file mtime and the disclosure stay honest.
fn heal_orchestrator_handoff_path(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_handoff_path_rewrite(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        ORCH_HANDOFF_PATH_AUTOHEAL_CODE,
        path,
        "handoff-legacy-path->handoff.md".into(),
    );
}

/// Remove the placeholder title heading that opens each of the orchestrator's
/// task body templates via the shared [`apply_body_title_heading_rewrite`] (the
/// same function the sniffer keys the auto-heal on). Only those lines go, so the
/// user's edits elsewhere survive. A no-op write is skipped.
fn heal_orchestrator_body_title_heading(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_body_title_heading_rewrite(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        ORCH_BODY_TITLE_HEADING_CODE,
        path,
        "body-template-title-heading->removed".into(),
    );
}

/// Patch the orchestrator's ready-dispatch and heartbeat missed-dispatch rules
/// with the tracker-ownership condition via the shared
/// [`apply_tracker_ownership_rewrites`] table (the same one the sniffer keys the
/// auto-heal on). Only an unedited copy, carrying both shipped passages
/// verbatim, is rewritten; a no-op write is skipped.
fn heal_tracker_ownership(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_tracker_ownership_rewrites(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        TRACKER_OWNERSHIP_AUTOHEAL_CODE,
        path,
        "dispatch-rules+tracker-ownership".into(),
    );
}

/// Add the `claim=on_start` dispatch paragraph to an orchestrator
/// `instructions.md` via the shared [`apply_claim_on_start_rewrite`]; a no-op
/// write is skipped.
fn heal_claim_on_start(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_claim_on_start_rewrite(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, CLAIM_ON_START_AUTOHEAL_CODE, path, "dispatch-rules+claim-on-start".into());
}

/// Rewrite an unedited orchestrator `instructions.md`'s unconditional "don't
/// move to `done`" / "don't auto-promote" rules to the Zen-off / Zen-on
/// wording via the shared [`apply_zen_carveout_rewrites`]; a no-op write is
/// skipped.
fn heal_zen_carveouts(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_zen_carveout_rewrites(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, ZEN_CARVEOUTS_AUTOHEAL_CODE, path, "zen-carveouts".into());
}

/// Add the shipped awareness variant markup to an orchestrator
/// `instructions.md` via the shared [`apply_awareness_variant_markers`] (the
/// same function the sniffer keys the auto-heal on). Only shipped heartbeat
/// passages carried verbatim are wrapped, and the heartbeat composition stays
/// byte for byte what it was; a no-op write is skipped.
fn heal_awareness_variants(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = apply_awareness_variant_markers(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        AWARENESS_VARIANTS_AUTOHEAL_CODE,
        path,
        "heartbeat-rules+awareness-variants".into(),
    );
}

/// Append the shipped `## Changelog` section to an orchestrator
/// `instructions.md` that lacks the rule, via the shared
/// [`append_changelog_section`]. Additive only: everything the user wrote stays
/// byte-for-byte, and a copy that gained the rule between detection and apply
/// is left alone (the no-op write is skipped).
fn heal_orchestrator_changelog(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = append_changelog_section(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        ORCH_CHANGELOG_RULE_MISSING,
        path,
        "append-changelog-section".into(),
    );
}

/// Insert the shipped first-boot agent instruction files section into an
/// orchestrator `instructions.md` that lacks it. A no-op for a file that gained
/// the step (or lost its workspace-interview heading) between detection and
/// apply.
fn heal_first_boot_agent_files(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    use super::config_upgrade::{insert_first_boot_agent_files_section, ORCH_FIRST_BOOT_AGENT_FILES_CODE};
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = insert_first_boot_agent_files_section(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(
        applied,
        entry,
        ORCH_FIRST_BOOT_AGENT_FILES_CODE,
        path,
        "insert-first-boot-agent-files-section".into(),
    );
}

/// Insert the shipped first-boot project icon section into an orchestrator
/// `instructions.md` that lacks it. A no-op for a file that gained the step (or
/// lost its first-boot headings) between detection and apply.
fn heal_first_boot_icon(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    use super::config_upgrade::{insert_first_boot_icon_section, ORCH_FIRST_BOOT_ICON_CODE};
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = insert_first_boot_icon_section(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, ORCH_FIRST_BOOT_ICON_CODE, path, "insert-first-boot-icon-section".into());
}

/// Append the shipped `## Docs` section (`append`, the orchestrator's or the
/// shared preamble's) to a file that lacks it, recording `code`. Additive
/// only, and a no-op for a file that gained the section between detection
/// and apply.
fn heal_docs_section(
    entry: &InventoryEntry,
    applied: &mut Vec<AppliedChange>,
    code: &str,
    append: fn(&str) -> String,
) {
    heal_section(entry, applied, code, "docs-section", append);
}

/// Write `append`'s result over the entry's file, recording `code` with
/// `change`. A no-op when `append` leaves the text as it is.
fn heal_section(
    entry: &InventoryEntry,
    applied: &mut Vec<AppliedChange>,
    code: &str,
    change: &str,
    append: fn(&str) -> String,
) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = append(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, code, path, change.into());
}

/// Append the shipped `## Jobs` section to a shared preamble that lacks it,
/// via the shared [`append_preamble_jobs_section`]. Additive only, and a no-op
/// for a preamble that gained the section between detection and apply.
fn heal_shared_preamble_jobs(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = append_preamble_jobs_section(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, SHARED_PREAMBLE_JOBS_MISSING, path, "append-jobs-section".into());
}

/// Append the shipped `## Simulators` section to a shared preamble that lacks
/// it, via [`append_preamble_simulators_section`]. Additive only.
fn heal_shared_preamble_simulators(entry: &InventoryEntry, applied: &mut Vec<AppliedChange>) {
    let path = &entry.canonical_path;
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    let out = append_preamble_simulators_section(&text);
    if out == text {
        return;
    }
    if let Err(e) = write_atomic(path, &out) {
        eprintln!("shelbi config-upgrade: writing {} failed: {e}", path.display());
        return;
    }
    record(applied, entry, SHARED_PREAMBLE_SIMULATORS_MISSING, path, "append-simulators-section".into());
}

// ---------------------------------------------------------------------------
// Shared helpers

/// A YAML string [`Value`] for use as a mapping key/index.
fn vs(key: &str) -> Value {
    Value::String(key.to_string())
}

/// Parse a `key: value` line whose leading indentation has already been
/// stripped, tolerating a leading `- ` sequence-item dash. Returns the raw
/// value token (which may be empty). The trailing `:` guard keeps `owner:` from
/// matching `owners:`.
fn kv(trimmed: &str, key: &str) -> Option<String> {
    if let Some(v) = parse_key_value(trimmed, key) {
        return Some(v);
    }
    let after_dash = trimmed.strip_prefix('-')?;
    parse_key_value(after_dash.trim_start(), key)
}

fn parse_key_value(s: &str, key: &str) -> Option<String> {
    let rest = s.strip_prefix(key)?.strip_prefix(':')?;
    Some(rest.trim().to_string())
}

/// Replace the scalar value of `key` on the single line where it currently
/// equals `expected`, preserving indentation and any trailing comment. Returns
/// `None` if no such line exists.
fn swap_scalar_value(text: &str, key: &str, expected: &str, replacement: &str) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    let mut changed = false;
    for line in text.lines() {
        if !changed {
            if let Some(value) = kv(line.trim_start(), key) {
                if value.split_whitespace().next() == Some(expected) {
                    out.push(line.replacen(expected, replacement, 1));
                    changed = true;
                    continue;
                }
            }
        }
        out.push(line.to_string());
    }
    if !changed {
        return None;
    }
    let mut joined = out.join("\n");
    if text.ends_with('\n') {
        joined.push('\n');
    }
    Some(joined)
}

/// Atomic write via a sibling temp file + rename, so a crash mid-write never
/// leaves a truncated config on disk.
fn write_atomic(path: &Path, contents: &str) -> std::io::Result<()> {
    let name = path.file_name().and_then(|f| f.to_str()).unwrap_or("config");
    let tmp = path.with_file_name(format!(".{name}.configupgrade.tmp"));
    fs::write(&tmp, contents)?;
    fs::rename(&tmp, path)
}

fn file_label(path: &Path) -> String {
    path.file_name()
        .and_then(|f| f.to_str())
        .unwrap_or("<file>")
        .to_string()
}

/// Push an applied change and disclose it on events.log.
fn record(applied: &mut Vec<AppliedChange>, entry: &InventoryEntry, code: &str, file: &Path, detail: String) {
    let change = AppliedChange {
        scope: entry.scope.clone(),
        logical_id: entry.logical_id.clone(),
        code: code.to_string(),
        file: file.to_path_buf(),
        detail,
    };
    disclose(&change);
    applied.push(change);
}

/// Disclose one applied auto-heal on `~/.shelbi/events.log` as a
/// `config-upgrade` line: `project=<label> config-upgrade code=<CODE>
/// surface=<logical_id> file=<path> change=<old->new>`. All values are
/// collapsed to single tokens so the space-separated `key=value` record stays
/// one line.
fn disclose(change: &AppliedChange) {
    let label = scope_label(&change.scope);
    let file = token(&change.file.to_string_lossy());
    let detail = token(&change.detail);
    let body = format!(
        "project={label} config-upgrade code={} surface={} file={file} change={detail}",
        change.code, change.logical_id
    );
    if let Err(e) = shelbi_state::emit_event_body(&body) {
        eprintln!("shelbi config-upgrade: events.log disclosure failed: {e}");
    }
}

/// Collapse whitespace to `_` so a value is a single events.log token.
fn token(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join("_")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::config_upgrade::detect;
    use crate::commands::test_support::{EnvGuard, ENV_LOCK};

    fn code_set(codes: &[&'static str]) -> BTreeSet<&'static str> {
        codes.iter().copied().collect()
    }

    // ---- pure registration rewrite ---------------------------------------

    #[test]
    fn rewrite_registration_heals_every_form_and_preserves_orchestrator_runner() {
        let legacy = "\
name: demo
display_name: My Demo
repo: /tmp/demo
contextstore_sync: false
machines:
- name: hub
  kind: local
  work_dir: /tmp/demo
  tags: review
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
zen:
  danger_paths:
  - .env
";
        let codes = code_set(&[
            "PROJECT_DISPLAY_NAME_DEPRECATED",
            "PROJECT_REMOVED_KEY",
            "TAG_SHORTHAND_DEPRECATED",
            "WORKSPACE_RUNNER_REMOVED",
            "WORKSPACE_ROLE_DEPRECATED",
            "ZEN_DANGER_PATHS_BARE_SEQ",
        ]);
        let (out, changes) = rewrite_registration(legacy, &codes).expect("rewrite");
        let value: Value = yaml_serde::from_str(&out).unwrap();
        let map = value.as_mapping().unwrap();

        // display_name -> name (the label wins).
        assert!(!map.contains_key(vs("display_name")));
        assert_eq!(map.get(vs("name")).and_then(Value::as_str), Some("My Demo"));
        // Inert removed key dropped.
        assert!(!map.contains_key(vs("contextstore_sync")));
        // Orchestrator's runner is a CURRENT field and must survive.
        let orch = map.get(vs("orchestrator")).and_then(Value::as_mapping).unwrap();
        assert_eq!(
            orch.get(vs("runner")).and_then(Value::as_str).unwrap(),
            "claude"
        );
        // Workspace runner dropped, role folded into tags.
        let ws = map.get(vs("workspaces")).and_then(Value::as_sequence).unwrap()[0]
            .as_mapping()
            .unwrap();
        assert!(!ws.contains_key(vs("runner")));
        assert!(!ws.contains_key(vs("role")));
        assert_eq!(
            ws.get(vs("tags")).and_then(Value::as_sequence).unwrap()[0].as_str(),
            Some("review")
        );
        // Machine bare-string tags normalized to a list.
        let m = map.get(vs("machines")).and_then(Value::as_sequence).unwrap()[0]
            .as_mapping()
            .unwrap();
        assert!(m.get(vs("tags")).unwrap().is_sequence());
        // zen.danger_paths wrapped.
        let dp = map
            .get(vs("zen"))
            .and_then(Value::as_mapping)
            .unwrap()
            .get(vs("danger_paths"))
            .and_then(Value::as_mapping)
            .unwrap();
        assert!(dp.contains_key(vs("extend")));

        assert!(!changes.is_empty());
        // Idempotent: re-running over the healed text changes nothing.
        assert!(rewrite_registration(&out, &codes).is_none());
    }

    // ---- surgical scalar swap --------------------------------------------

    #[test]
    fn swap_scalar_value_replaces_only_the_matching_value_and_keeps_comments() {
        let text = "name: default # the legacy name\nstatuses: []\n";
        let out = swap_scalar_value(text, "name", "default", "task").unwrap();
        assert_eq!(out, "name: task # the legacy name\nstatuses: []\n");
        // No match -> None.
        assert!(swap_scalar_value("name: task\n", "name", "default", "task").is_none());
    }

    // ---- bare-owner agent insertion --------------------------------------

    #[test]
    fn insert_bare_owner_agents_inline_and_sibling_category() {
        // Inline category on the workflow status.
        let inline = "\
name: task
statuses:
- id: in-progress
  category: active
  owner: agent
";
        let (out, ids) = insert_bare_owner_agents(inline, &HashMap::new()).unwrap();
        assert_eq!(ids, vec!["in-progress".to_string()]);
        assert!(out.contains("  owner: agent\n  agent: developer\n"));

        // No inline category -> derive from the sibling statuses map.
        let no_inline = "\
name: task
statuses:
- id: todo
  owner: agent
";
        let mut cats = HashMap::new();
        cats.insert("todo".to_string(), StatusCategory::Ready);
        let (out2, ids2) = insert_bare_owner_agents(no_inline, &cats).unwrap();
        assert_eq!(ids2, vec!["todo".to_string()]);
        assert!(out2.contains("  owner: agent\n  agent: orchestrator\n"));

        // A category with no default is left alone.
        let mut cats2 = HashMap::new();
        cats2.insert("todo".to_string(), StatusCategory::Handoff);
        assert!(insert_bare_owner_agents(no_inline, &cats2).is_none());
    }

    // ---- integration: detect -> apply -> idempotency + disclosure --------

    fn fresh_home() -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "shelbi-config-apply-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(p.join("projects")).unwrap();
        p
    }

    #[test]
    fn a_legacy_wiki_block_loads_and_boot_renames_it_to_docs() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A project from before Documentation was called that.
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
wiki:
  source: folder
  path: handbook # where the team keeps it
  sync: manual
";
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, legacy).unwrap();
        let expected = shelbi_core::DocsConfig {
            source: shelbi_core::DocsSource::Folder,
            branch: None,
            path: Some("handbook".into()),
            sync: shelbi_core::DocsSyncMode::Manual,
        };
        // It loads unchanged, the legacy block read as `docs:`.
        assert_eq!(shelbi_state::load_project("demo").unwrap().docs.as_ref(), Some(&expected));

        let report = detect(&["demo".to_string()]).unwrap();
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == super::super::config_upgrade::PROJECT_WIKI_KEY_CODE), "{applied:?}");

        // On disk the block is `docs:` now, where `wiki:` was.
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("wiki"), "{text}");
        assert!(text.contains("docs:\n  source: folder\n"), "{text}");
        assert_eq!(shelbi_state::load_project("demo").unwrap().docs.as_ref(), Some(&expected));
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(log.contains("PROJECT_WIKI_KEY_DEPRECATED"), "{log}");

        // Idempotent.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(apply_auto_heal(&["demo".to_string()], &report2).is_empty());
    }

    #[test]
    fn an_upgrade_leaves_the_older_linear_filters_as_written() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        let base = "\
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
issue_tracker:
  backend: linear
  linear:
    team: ENG # the engineering team
    project: Shelbi
    label: shelbi
    assignee: me
";
        let path = home.join("projects/demo.yaml");
        // Alone, and beside rules: Shelbi versions without board rules read
        // only the filters, so neither is Shelbi's to rewrite.
        for rules in ["", "    rules:\n    - name: Bugs\n      match: { label: bug }\n"] {
            let written = format!("{base}{rules}");
            std::fs::write(&path, &written).unwrap();
            let before = shelbi_state::load_project("demo").unwrap().issue_tracker.effective_rules();
            assert_eq!(before.len(), 1);

            // What a hub start and a reload run.
            super::super::config_upgrade::run_for_project("demo");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), written, "byte for byte the same");
            assert_eq!(shelbi_state::load_project("demo").unwrap().issue_tracker.effective_rules(), before);

            // Nothing for the orchestrator to do about them either.
            let report = detect(&["demo".to_string()]).unwrap();
            let about: Vec<_> = report.findings.iter().filter(|f| f.logical_id.contains("registration")).collect();
            assert!(about.is_empty(), "{about:?}");
        }
    }

    #[test]
    fn registration_auto_heals_on_start_idempotently_and_discloses() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        // Isolate the event sink: unset SHELBI_HUB_SOCK so emit falls back to
        // this test home's events.log instead of a live hub socket (this test
        // may run inside a Shelbi-managed pane where that var points at the
        // real hub).
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        let legacy = "\
name: demo
display_name: My Demo
repo: /tmp/demo
contextstore_sync: false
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
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(report.auto_heal_count() > 0);

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(!applied.is_empty(), "nothing applied");
        assert!(applied.iter().any(|c| c.code == "WORKSPACE_RUNNER_REMOVED"));

        // Disk is healed: workspace runner gone, orchestrator runner kept.
        let healed: Value = yaml_serde::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let hm = healed.as_mapping().unwrap();
        assert!(!hm.contains_key(vs("display_name")));
        assert_eq!(
            hm.get(vs("orchestrator"))
                .and_then(Value::as_mapping)
                .unwrap()
                .get(vs("runner"))
                .and_then(Value::as_str)
                .unwrap(),
            "claude"
        );

        // Disclosed on events.log.
        let events = shelbi_state::events_log_path().unwrap();
        let log = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(log.contains("config-upgrade"), "no disclosure line: {log}");
        assert!(log.contains("WORKSPACE_RUNNER_REMOVED"));

        // Idempotent: a second pass detects no auto-heal and writes nothing.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert_eq!(report2.auto_heal_count(), 0, "residual auto-heal: {report2:?}");
        let applied2 = apply_auto_heal(&["demo".to_string()], &report2);
        assert!(applied2.is_empty(), "second pass wrote: {applied2:?}");
    }

    #[test]
    fn zen_cargo_test_check_gains_no_fail_fast_and_keeps_comments() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A fail-fast `cargo test` local check (the live-config shape), with a
        // commented sibling build check to prove the surgical edit preserves
        // authored comments and every other line.
        let cfg = "\
repo: /tmp/demo
zen:
  checks:
    local:
    - cargo build --workspace   # fast; full cargo test runs in CI
    - cargo test --workspace
  ci_timeout: 900
";
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, cfg).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == "ZEN_CARGO_TEST_NO_FAIL_FAST"
                && f.classification == Classification::AutoHeal),
            "expected an AutoHeal cargo-test finding: {report:?}"
        );

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == "ZEN_CARGO_TEST_NO_FAIL_FAST"),
            "nothing applied: {applied:?}"
        );

        let healed = std::fs::read_to_string(&path).unwrap();
        // The test check gained --no-fail-fast right after the `test` token...
        assert!(
            healed.contains("- cargo test --no-fail-fast --workspace"),
            "cargo test check not healed: {healed}"
        );
        // ...the build check and its inline comment are byte-for-byte intact...
        assert!(
            healed.contains("- cargo build --workspace   # fast; full cargo test runs in CI"),
            "build check / comment not preserved: {healed}"
        );
        // ...and the rest of the file still parses with ci_timeout intact.
        let v: Value = yaml_serde::from_str(&healed).unwrap();
        assert_eq!(
            get(&v, "zen")
                .and_then(|z| get(z, "ci_timeout"))
                .and_then(Value::as_u64),
            Some(900)
        );

        // Disclosed on events.log, and idempotent (a second pass is clean).
        let events = shelbi_state::events_log_path().unwrap();
        let log = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            log.contains("ZEN_CARGO_TEST_NO_FAIL_FAST"),
            "no disclosure line: {log}"
        );
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2
                .findings
                .iter()
                .any(|f| f.code == "ZEN_CARGO_TEST_NO_FAIL_FAST"),
            "residual after heal: {report2:?}"
        );
    }

    #[test]
    fn un_upgraded_orchestrator_instructions_surface_the_active_dispatch_finding() {
        // An existing project whose forked orchestrator `instructions.md`
        // predates the agent-owned active dispatch rule: the boot `detect` pass
        // must route it through `sniff_orchestrator_active_dispatch` and surface
        // a NeedsJudgment finding, so the orchestrator refreshes its own copy
        // (the shipped-template edit alone reaches only NEW projects). Proves the
        // sniffer is wired into `sniff_entry`, not just callable in isolation.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        // A pre-fix orchestrator prompt: `Reaction rules` present, but the
        // section never keys on an `active` move.
        std::fs::write(
            orch_dir.join("instructions.md"),
            "# Orchestrator\n\n## Reaction rules\n\n- `task=<id> ... to_category=ready \
             reason=user:*` → dispatch a free workspace.\n- `task=<id> ... to_category=handoff` \
             → reload the freed slot.\n",
        )
        .unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let finding = report
            .findings
            .iter()
            .find(|f| f.code == "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING")
            .expect("un-upgraded orchestrator instructions should surface the finding");
        assert_eq!(finding.classification, super::Classification::NeedsJudgment);
        assert!(
            !finding.rationale.is_empty(),
            "a needs-judgment finding needs a rationale for the orchestrator to act on",
        );

        // The current shipped default carries the rule, so refreshing the file
        // to it clears the finding (idempotent, no re-surfacing).
        std::fs::write(
            orch_dir.join("instructions.md"),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
        )
        .unwrap();
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2
                .findings
                .iter()
                .any(|f| f.code == "ORCH_AGENT_OWNED_ACTIVE_DISPATCH_MISSING"),
            "shipped default still trips the sniffer: {:?}",
            report2.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
    }

    #[test]
    fn tmux_instructions_auto_heal_on_start_idempotently_and_discloses() {
        // An existing project whose forked orchestrator `instructions.md` still
        // carries the exact shipped-then-legacy tmux passages: the boot pass
        // rewrites them to the session backend, discloses each, and a second pass
        // is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let table = crate::commands::config_upgrade::TMUX_INSTRUCTION_REWRITES;
        let legacy = format!(
            "# Orchestrator\n\n{}\n\nmore prose\n\n{}\n",
            table[0].0, table[1].0,
        );
        let path = orch_dir.join("instructions.md");
        std::fs::write(&path, &legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.code == TMUX_INSTRUCTION_AUTOHEAL_CODE
                    && f.classification == Classification::AutoHeal),
            "expected an INSTRUCTIONS_TMUX_COMMAND auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == TMUX_INSTRUCTION_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );

        // Disk is healed: no tmux left, session commands present.
        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(!healed.contains("tmux"), "tmux survived the heal: {healed}");
        assert!(healed.contains("shelbi session snapshot <workspace>"), "{healed}");
        assert!(healed.contains("`shelbi session send`"), "{healed}");

        // Disclosed on events.log.
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains("config-upgrade"), "no disclosure line: {log}");
        assert!(log.contains(TMUX_INSTRUCTION_AUTOHEAL_CODE), "{log}");

        // Idempotent: a second pass detects no auto-heal and writes nothing.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2
                .findings
                .iter()
                .any(|f| f.code == TMUX_INSTRUCTION_AUTOHEAL_CODE),
            "residual tmux auto-heal: {report2:?}",
        );
        let applied2 = apply_auto_heal(&["demo".to_string()], &report2);
        assert!(applied2.is_empty(), "second pass wrote: {applied2:?}");
    }

    #[test]
    fn body_template_title_heading_auto_heals_on_start_idempotently_and_discloses() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let path = orch_dir.join("instructions.md");
        let legacy = "# Orchestrator\n\nMy own rule: be brief.\n\n### Feature\n\n```\n\
             # [Title of the issue here]\n\n[Brief description of the feature]\n```\n\n\
             ### Bug\n\n```\n# [Title of the issue here]\n\n[Brief description of the bug]\n```\n";
        std::fs::write(&path, legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == ORCH_BODY_TITLE_HEADING_CODE
                && f.classification == Classification::AutoHeal),
            "expected an {ORCH_BODY_TITLE_HEADING_CODE} auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == ORCH_BODY_TITLE_HEADING_CODE),
            "nothing applied: {applied:?}",
        );

        let healed = std::fs::read_to_string(&path).unwrap();
        // Other heals (the Changelog section) may append to this bare
        // fixture; this one only drops the two placeholder lines.
        let expected = legacy.replace("```\n# [Title of the issue here]\n\n", "```\n");
        assert!(healed.starts_with(&expected), "{healed}");
        assert!(!healed.contains("[Title of the issue here]"), "{healed}");

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains(ORCH_BODY_TITLE_HEADING_CODE), "no disclosure line: {log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(!report2.findings.iter().any(|f| f.code == ORCH_BODY_TITLE_HEADING_CODE));
    }

    #[test]
    fn pre_upgrade_handoff_path_auto_heals_on_start_idempotently_and_discloses() {
        // An existing project whose orchestrator copy (with a user's own line in
        // it) still names `agents/orchestrator/handoff.md` and `HANDOFF.md`: the
        // boot pass renames both to `handoff.md`, keeps the user's line,
        // discloses the change, and a second pass is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let path = orch_dir.join("instructions.md");
        std::fs::write(
            &path,
            "# Orchestrator\n\n- **Handoff** — either \"no HANDOFF.md present\" or its contents.\n\n\
             ## Handoff\n\nWrite `agents/orchestrator/handoff.md` when asked. My own rule: be brief.\n",
        )
        .unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == ORCH_HANDOFF_PATH_AUTOHEAL_CODE
                && f.classification == Classification::AutoHeal),
            "expected an ORCH_HANDOFF_LEGACY_PATH auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == ORCH_HANDOFF_PATH_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );

        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.contains("Write `handoff.md` when asked. My own rule: be brief."), "{healed}");
        assert!(healed.contains("\"no handoff.md present\""), "{healed}");
        assert!(!healed.contains("agents/orchestrator/handoff.md") && !healed.contains("HANDOFF.md"));

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains(ORCH_HANDOFF_PATH_AUTOHEAL_CODE), "no disclosure line: {log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == ORCH_HANDOFF_PATH_AUTOHEAL_CODE),
            "residual handoff-path auto-heal: {report2:?}",
        );
        assert!(apply_auto_heal(&["demo".to_string()], &report2)
            .iter()
            .all(|c| c.code != ORCH_HANDOFF_PATH_AUTOHEAL_CODE));
    }

    #[test]
    fn reporting_passage_auto_heals_on_start_idempotently_and_discloses() {
        // An existing project whose forked orchestrator `instructions.md` still
        // carries the exact legacy workspace-subject Reporting passage: the boot
        // pass rewrites it to the issue-subject form, discloses it, and a second
        // pass is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let (legacy, replacement) =
            crate::commands::config_upgrade::REPORTING_SUBJECT_REWRITE;
        let path = orch_dir.join("instructions.md");
        std::fs::write(&path, format!("# Orchestrator\n\n## Reporting\n\n{legacy}\n")).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == REPORTING_SUBJECT_AUTOHEAL_CODE
                && f.classification == Classification::AutoHeal),
            "expected an INSTRUCTIONS_REPORTING_WORKSPACE_SUBJECT auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == REPORTING_SUBJECT_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );

        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.contains(replacement), "new wording missing: {healed}");
        assert!(!healed.contains(legacy), "legacy wording survived: {healed}");

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains("config-upgrade"), "no disclosure line: {log}");
        assert!(log.contains(REPORTING_SUBJECT_AUTOHEAL_CODE), "{log}");

        // Idempotent: a second pass detects no auto-heal and writes nothing.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == REPORTING_SUBJECT_AUTOHEAL_CODE),
            "residual reporting auto-heal: {report2:?}",
        );
        let applied2 = apply_auto_heal(&["demo".to_string()], &report2);
        assert!(applied2.is_empty(), "second pass wrote: {applied2:?}");
    }

    #[test]
    fn unedited_flat_rules_gain_the_zen_carveouts_on_start_and_edited_ones_stay() {
        // An existing project whose orchestrator copy still states "don't move
        // to `done`" / "don't auto-promote" flatly: the boot pass rewrites them
        // to the Zen-off / Zen-on wording, discloses it, and a second pass is a
        // no-op. A second project that reworded those lines is never written.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        let legacy = crate::commands::config_upgrade::pre_zen_carveouts_template();
        let edited = legacy.replacen(
            "Triage belongs to the user.",
            "Triage is always the user's call.",
            1,
        );
        let mut paths = Vec::new();
        for (project, text) in [("demo", &legacy), ("custom", &edited)] {
            std::fs::write(home.join(format!("projects/{project}.yaml")), "repo: /tmp/demo\n").unwrap();
            let orch_dir = home.join(format!("projects/{project}/agents/orchestrator"));
            std::fs::create_dir_all(&orch_dir).unwrap();
            let path = orch_dir.join("instructions.md");
            std::fs::write(&path, text).unwrap();
            paths.push(path);
        }
        let projects = ["demo".to_string(), "custom".to_string()];

        let report = detect(&projects).unwrap();
        let code_for = |scope: &str| {
            report
                .findings
                .iter()
                .filter(|f| f.scope == scope && f.code.starts_with("ORCH_ZEN_CARVEOUTS"))
                .map(|f| (f.code.clone(), f.classification))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            code_for("project:demo"),
            vec![(ZEN_CARVEOUTS_AUTOHEAL_CODE.to_string(), Classification::AutoHeal)]
        );
        assert_eq!(
            code_for("project:custom"),
            vec![("ORCH_ZEN_CARVEOUTS_EDITED".to_string(), Classification::NeedsJudgment)]
        );
        let applied = apply_auto_heal(&projects, &report);
        assert!(
            applied.iter().any(|c| c.code == ZEN_CARVEOUTS_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );
        assert_eq!(
            std::fs::read_to_string(&paths[0]).unwrap(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS
        );
        assert_eq!(std::fs::read_to_string(&paths[1]).unwrap(), edited, "an edited copy is never written");

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains(ZEN_CARVEOUTS_AUTOHEAL_CODE), "{log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code.starts_with("ORCH_ZEN_CARVEOUTS")),
            "residual finding: {report2:?}",
        );
        assert!(apply_auto_heal(&["demo".to_string()], &report2).is_empty());
    }

    #[test]
    fn unedited_dispatch_rules_gain_the_tracker_ownership_rule_on_start() {
        // An existing project whose orchestrator copy is the pre-ownership shipped
        // template, unedited: the boot pass patches both dispatch rules, discloses
        // it, and a second pass is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        // Built from the template as it stood before the local-issue guidance,
        // which is what this heal still produces.
        let pre_local = crate::commands::config_upgrade::pre_local_issues_template();
        let legacy = crate::commands::config_upgrade::TRACKER_OWNERSHIP_REWRITES.iter().fold(
            pre_local.clone(),
            |acc, (legacy, new)| acc.replacen(new, legacy, 1),
        );
        let path = orch_dir.join("instructions.md");
        std::fs::write(&path, &legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == TRACKER_OWNERSHIP_AUTOHEAL_CODE
                && f.classification == Classification::AutoHeal),
            "expected a tracker-ownership auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == TRACKER_OWNERSHIP_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );
        let healed = std::fs::read_to_string(&path).unwrap();
        // The same pass also gives that old copy the later Zen carve-outs.
        assert_eq!(healed, apply_zen_carveout_rewrites(&pre_local));

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains(TRACKER_OWNERSHIP_AUTOHEAL_CODE), "{log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == TRACKER_OWNERSHIP_AUTOHEAL_CODE),
            "residual auto-heal: {report2:?}",
        );
        assert!(apply_auto_heal(&["demo".to_string()], &report2).is_empty());
    }

    #[test]
    fn pre_markup_orchestrator_copy_gains_the_awareness_variants_on_start() {
        // An existing project whose orchestrator copy predates the heartbeat /
        // awareness markup (the template's v1 composition, unedited): the boot
        // pass wraps its heartbeat passages and adds their v2 counterparts,
        // discloses it, and a second pass is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let legacy = shelbi_state::select_awareness_variant(
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            shelbi_core::AwarenessMode::Heartbeat,
        );
        let path = orch_dir.join("instructions.md");
        std::fs::write(&path, &legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == AWARENESS_VARIANTS_AUTOHEAL_CODE
                && f.classification == Classification::AutoHeal),
            "expected an awareness-variants auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == AWARENESS_VARIANTS_AUTOHEAL_CODE),
            "nothing applied: {applied:?}",
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS
        );

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains(AWARENESS_VARIANTS_AUTOHEAL_CODE), "{log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code.starts_with("ORCH_AWARENESS_VARIANTS")),
            "residual finding: {report2:?}",
        );
        assert!(apply_auto_heal(&["demo".to_string()], &report2).is_empty());
    }

    #[test]
    fn edited_reporting_passage_is_left_untouched_and_unflagged() {
        // A forked copy whose Reporting passage the user edited: no exact match,
        // so nothing is reported (the change is cosmetic — never needs-judgment)
        // and the file is left byte-for-byte intact.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let path = orch_dir.join("instructions.md");
        // Carries `## Changelog` and `## Docs` headings so those rules' appends
        // (their own tests below) don't touch the file this test checks is left
        // intact.
        let edited = "# Orchestrator\n\n## Reporting\n\nLead with my own custom summary line.\n\n\
                      ## Changelog\n\nWrite one entry per merge.\n\n## Docs\n\nNo docs here.\n";
        std::fs::write(&path, edited).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report.findings.iter().any(|f| f.code == REPORTING_SUBJECT_AUTOHEAL_CODE),
            "an edited Reporting passage must not auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            !applied.iter().any(|c| c.code == REPORTING_SUBJECT_AUTOHEAL_CODE),
            "an edited Reporting passage was auto-applied: {applied:?}",
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "file was modified");
    }

    /// A temp `SHELBI_HOME` holding project `demo` whose orchestrator
    /// `instructions.md` is `text`. Returns the home and the file's path.
    fn home_with_orchestrator_instructions(guard: &EnvGuard, text: &str) -> (PathBuf, PathBuf) {
        let home = fresh_home();
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let path = orch_dir.join("instructions.md");
        std::fs::write(&path, text).unwrap();
        (home, path)
    }

    fn has_code(report: &UpgradeReport, code: &str) -> bool {
        report.findings.iter().any(|f| f.code == code)
    }

    fn home_with_shared_preamble(guard: &EnvGuard, text: &str) -> (PathBuf, PathBuf) {
        let home = fresh_home();
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let dir = home.join("projects/demo/agents/_shared");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("preamble.md");
        std::fs::write(&path, text).unwrap();
        (home, path)
    }

    #[test]
    fn a_preamble_without_the_jobs_section_gets_it_appended_keeping_its_own_text() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        // The hub-safety rules as an older default shipped them, plus the
        // project's own notes: only the Jobs section is missing.
        let original = format!(
            "{}\n## Our notes\n\nThe API lives in services/api.",
            shelbi_state::DEFAULT_SHARED_PREAMBLE.split("\n## Jobs").next().unwrap().trim_end()
        );
        let (_home, path) = home_with_shared_preamble(&guard, &original);

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == SHARED_PREAMBLE_JOBS_MISSING
                && f.classification == Classification::AutoHeal),
            "expected a SHARED_PREAMBLE_JOBS_MISSING auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == SHARED_PREAMBLE_JOBS_MISSING), "{applied:?}");

        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.starts_with(&original), "the project's text was rewritten: {healed}");
        let section = crate::commands::config_upgrade::shipped_preamble_jobs_section();
        let simulators = crate::commands::config_upgrade::shipped_preamble_simulators_section();
        assert!(healed.ends_with(&format!("\n\n{section}\n\n{simulators}\n")), "{healed}");
        assert!(section.contains("shelbi job run") && section.contains("shelbi job log"), "{section}");

        // Idempotent.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&report2, SHARED_PREAMBLE_JOBS_MISSING), "{report2:?}");
        assert!(apply_auto_heal(&["demo".to_string()], &report2).is_empty());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), healed);
    }

    #[test]
    fn a_preamble_without_the_simulators_section_gets_it_after_its_jobs() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        // As the default shipped it before simulators, and the project's notes.
        let before = shelbi_state::DEFAULT_SHARED_PREAMBLE.replace(
            &format!("{}\n\n", crate::commands::config_upgrade::shipped_preamble_simulators_section()),
            "",
        );
        assert!(!before.contains("## Simulators"), "{before}");
        let original = format!("{}\n## Our notes\n\nThe API lives in services/api.\n", before.trim_end());
        let (_home, path) = home_with_shared_preamble(&guard, &original);

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == SHARED_PREAMBLE_SIMULATORS_MISSING
                && f.classification == Classification::AutoHeal),
            "{:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );
        assert!(!has_code(&report, SHARED_PREAMBLE_JOBS_MISSING), "{report:?}");
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == SHARED_PREAMBLE_SIMULATORS_MISSING), "{applied:?}");

        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.starts_with(&original), "the project's text was rewritten: {healed}");
        let section = crate::commands::config_upgrade::shipped_preamble_simulators_section();
        assert!(healed.ends_with(&format!("\n\n{section}\n")), "{healed}");
        assert!(section.contains("shelbi sim start") && section.contains("shelbi sim stop"), "{section}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&report2, SHARED_PREAMBLE_SIMULATORS_MISSING), "{report2:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), healed);

        // The shipped one, or one that teaches simulators its own way, is left alone.
        for text in [
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
            "# Notes\n\n## Simulators\n\nNo simulators here.\n\nRun `shelbi job run` and `shelbi docs`.\n",
            "# Notes\n\nCheck the app with `shelbi sim screenshot`. Use `shelbi job run` and `shelbi docs`.\n",
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report, SHARED_PREAMBLE_SIMULATORS_MISSING), "{text}: {report:?}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    /// A project with the shipped `## Simulators` section from before Android:
    /// boot swaps it in place, keeping what the project wrote around it. One in
    /// the project's own words goes to the orchestrator untouched, and a copy
    /// that names Android, or has no simulators, is left alone.
    #[test]
    fn a_simulators_section_from_before_android_is_replaced_or_handed_over_when_edited() {
        use crate::commands::config_upgrade as cu;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let (auto, judgment) = (cu::SHARED_PREAMBLE_SIMULATORS_IOS_ONLY, cu::SHARED_PREAMBLE_SIMULATORS_IOS_ONLY_EDITED);
        let current = shelbi_state::DEFAULT_SHARED_PREAMBLE;
        let before = current.replace(
            &cu::shipped_preamble_simulators_section(),
            &format!("## Simulators\n\n{}", cu::IOS_ONLY_PREAMBLE_SIMULATORS_SECTION.trim_end()),
        );
        assert_ne!(before, current);
        let own = "\n## Our notes\n\nThe API lives in services/api.\n";
        let (_home, path) = home_with_shared_preamble(&guard, &format!("{before}{own}"));
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(report.findings.iter().any(|f| f.code == auto && f.classification == Classification::AutoHeal), "{report:?}");
        assert!(!has_code(&report, judgment));
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == auto), "{applied:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{current}{own}"));
        let again = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&again, auto) && !has_code(&again, judgment), "{again:?}");

        for (text, flagged) in [
            (before.replace("when you are done", "when you have finished"), true),
            (format!("{before}\nOur Android app has tests of its own.\n"), false),
            (current.replace("when you are done", "when you have finished"), false),
            ("# Notes\n\n## Jobs\n\nNo jobs.\n\n## Docs\n\nNone.\n\n## Simulators\n\nNone.\n".to_string(), false),
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, &text);
            let report = detect(&["demo".to_string()]).unwrap();
            let found = report
                .findings
                .iter()
                .any(|f| f.code == judgment && f.classification == Classification::NeedsJudgment);
            assert_eq!(found, flagged, "{text}");
            assert!(!has_code(&report, auto), "{text}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    #[test]
    fn the_shipped_preamble_or_an_edited_jobs_section_is_left_alone() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        for text in [
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
            "# Notes\n\n## Jobs\n\nDon't use Shelbi jobs in this project.\n\n## Docs\n\nNone.\n\n## Simulators\n\nNone.\n",
            "# Notes\n\nWrap `cargo test` in `shelbi job run` when it takes long. Plans: `shelbi docs`. Apps: `shelbi sim start`.\n",
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report, SHARED_PREAMBLE_JOBS_MISSING), "{text}: {report:?}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    /// The `## Docs` section reaches existing projects: appended to a shared
    /// preamble and to orchestrator instructions that predate it, after the
    /// project's own text, disclosed, and idempotent.
    #[test]
    fn a_preamble_or_orchestrator_without_the_docs_section_gets_it_appended() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        for (code, original, section) in [
            (
                SHARED_PREAMBLE_DOCS_MISSING,
                shelbi_state::DEFAULT_SHARED_PREAMBLE
                    .split("\n## Docs")
                    .next()
                    .unwrap()
                    .trim_end()
                    .to_string(),
                crate::commands::config_upgrade::shipped_preamble_docs_section(),
            ),
            (
                ORCH_DOCS_RULE_MISSING,
                "# Orchestrator\n\n## Changelog\n\nWrite one entry per merge.".to_string(),
                crate::commands::config_upgrade::shipped_orchestrator_docs_section(),
            ),
        ] {
            let (_home, path) = if code == SHARED_PREAMBLE_DOCS_MISSING {
                home_with_shared_preamble(&guard, &original)
            } else {
                home_with_orchestrator_instructions(&guard, &original)
            };
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.code == code && f.classification == Classification::AutoHeal),
                "expected a {code} auto-heal: {:?}",
                report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
            );
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(applied.iter().any(|c| c.code == code), "{applied:?}");

            let healed = std::fs::read_to_string(&path).unwrap();
            assert!(healed.starts_with(&original), "the project's text was rewritten: {healed}");
            assert!(healed.ends_with(&format!("\n\n{section}\n")), "{healed}");
            assert!(section.contains("shelbi docs new Plans/ --title \"<title>\""), "{section}");
            assert!(section.contains("never as a file in the repo"), "{section}");
            let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
            assert!(log.contains(code), "no disclosure: {log}");

            // Idempotent.
            let report2 = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report2, code), "{report2:?}");
            assert!(!apply_auto_heal(&["demo".to_string()], &report2).iter().any(|c| c.code == code));
            assert_eq!(std::fs::read_to_string(&path).unwrap(), healed);
        }
    }

    /// A project initialized before Documentation was called that has the
    /// shipped `## Wiki` section: boot swaps it for the `## Docs` one in
    /// place (so the file reads as a new project's), never appending a
    /// second; an edited one goes to the orchestrator.
    #[test]
    fn a_pre_rename_wiki_section_is_replaced_in_place_or_handed_over_when_edited() {
        use crate::commands::config_upgrade::{
            shipped_orchestrator_docs_section, shipped_preamble_docs_section, ORCH_WIKI_RULE, ORCH_WIKI_RULE_EDITED,
            SHARED_PREAMBLE_WIKI_SECTION, SHARED_PREAMBLE_WIKI_SECTION_EDITED,
        };
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        // The shipped files as they were: the `## Docs` section in its old words.
        let old = |template: &str, section: String, legacy: &str| {
            let out = template.replace(&section, legacy.trim_end());
            assert_ne!(out, template, "the template carries its docs section");
            out
        };
        let old_preamble = old(
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
            shipped_preamble_docs_section(),
            &format!("## Wiki\n{}", super::super::config_upgrade::LEGACY_PREAMBLE_DOCS_SECTION),
        );
        let old_orch = old(
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            shipped_orchestrator_docs_section(),
            &format!("## Wiki\n{}", super::super::config_upgrade::LEGACY_ORCH_DOCS_SECTION),
        );
        for (preamble, text, current, code, edited_code) in [
            (true, old_preamble, shelbi_state::DEFAULT_SHARED_PREAMBLE, SHARED_PREAMBLE_WIKI_SECTION, SHARED_PREAMBLE_WIKI_SECTION_EDITED),
            (false, old_orch, shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, ORCH_WIKI_RULE, ORCH_WIKI_RULE_EDITED),
        ] {
            let seed = |text: &str| {
                if preamble {
                    home_with_shared_preamble(&guard, text)
                } else {
                    home_with_orchestrator_instructions(&guard, text)
                }
            };
            let (_home, path) = seed(&text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(
                report.findings.iter().any(|f| f.code == code && f.classification == Classification::AutoHeal),
                "{code}: {:?}",
                report.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
            );
            assert!(!has_code(&report, SHARED_PREAMBLE_DOCS_MISSING) && !has_code(&report, ORCH_DOCS_RULE_MISSING));
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(applied.iter().any(|c| c.code == code), "{applied:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), current, "it reads as a new project's");
            let report2 = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report2, code) && !has_code(&report2, edited_code), "{report2:?}");

            // Edited (or `shelbi wiki` named elsewhere): needs judgment, and
            // the file is left as the user wrote it.
            for edited in [
                text.replace("designs, decisions and", "designs, decisions, and"),
                format!("{current}\nRun `shelbi wiki tree` first.\n"),
            ] {
                assert_ne!(edited, text);
                let (_home, path) = seed(&edited);
                let report = detect(&["demo".to_string()]).unwrap();
                assert!(
                    report.findings.iter().any(|f| f.code == edited_code && f.classification == Classification::NeedsJudgment),
                    "{edited_code}: {:?}",
                    report.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
                );
                assert!(!has_code(&report, code));
                apply_auto_heal(&["demo".to_string()], &report);
                assert_eq!(std::fs::read_to_string(&path).unwrap(), edited);
            }
        }
    }

    /// A project with the shipped `## Docs` section from before titles named
    /// files: boot swaps it for the current one in place, so the file reads as
    /// a new project's. An edited copy that still makes a plan by file name
    /// goes to the orchestrator, and one that doesn't is left alone.
    #[test]
    fn a_docs_section_that_makes_plans_by_path_is_replaced_or_handed_over_when_edited() {
        use crate::commands::config_upgrade as cu;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        for (preamble, current, section, old, code, edited_code) in [
            (
                true,
                shelbi_state::DEFAULT_SHARED_PREAMBLE,
                cu::shipped_preamble_docs_section(),
                cu::PATH_NAMED_PREAMBLE_DOCS_SECTION,
                cu::SHARED_PREAMBLE_DOCS_BY_PATH,
                cu::SHARED_PREAMBLE_DOCS_BY_PATH_EDITED,
            ),
            (
                false,
                shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
                cu::shipped_orchestrator_docs_section(),
                cu::PATH_NAMED_ORCH_DOCS_SECTION,
                cu::ORCH_DOCS_RULE_BY_PATH,
                cu::ORCH_DOCS_RULE_BY_PATH_EDITED,
            ),
        ] {
            let seed = |text: &str| {
                if preamble {
                    home_with_shared_preamble(&guard, text)
                } else {
                    home_with_orchestrator_instructions(&guard, text)
                }
            };
            let before = current.replace(&section, &format!("## Docs\n\n{}", old.trim_end()));
            assert_ne!(before, current);
            let (_home, path) = seed(&before);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(
                report.findings.iter().any(|f| f.code == code && f.classification == Classification::AutoHeal),
                "{code}: {:?}",
                report.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
            );
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(applied.iter().any(|c| c.code == code), "{applied:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), current, "it reads as a new project's");
            let report2 = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report2, code) && !has_code(&report2, edited_code), "{report2:?}");

            for (edited, flagged) in [
                (before.replace("designs, decisions and", "designs, decisions, and"), true),
                (format!("{current}\nMake one with `shelbi docs new\nPlans/<name>.md`.\n"), true),
                ("# Notes\n\n## Docs\n\nAsk before you write to `shelbi docs`.\n".to_string(), false),
            ] {
                let (_home, path) = seed(&edited);
                let report = detect(&["demo".to_string()]).unwrap();
                let found = report
                    .findings
                    .iter()
                    .any(|f| f.code == edited_code && f.classification == Classification::NeedsJudgment);
                assert_eq!(found, flagged, "{edited_code}: {edited}");
                assert!(!has_code(&report, code));
                apply_auto_heal(&["demo".to_string()], &report);
                assert!(std::fs::read_to_string(&path).unwrap().contains(edited.lines().last().unwrap()));
            }
        }
    }

    /// A project with the shipped `## Docs` section from before it covered
    /// links and images: boot swaps it in place, keeping what the project wrote
    /// around it. A copy in the project's own words goes to the orchestrator
    /// untouched, and one that covers links, or isn't about these docs, is left
    /// alone.
    #[test]
    fn a_docs_section_without_the_links_rule_is_replaced_or_handed_over_when_edited() {
        use crate::commands::config_upgrade as cu;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let (auto, judgment) = (cu::SHARED_PREAMBLE_DOCS_LINKS_MISSING, cu::SHARED_PREAMBLE_DOCS_LINKS_MISSING_EDITED);
        let current = shelbi_state::DEFAULT_SHARED_PREAMBLE;
        let before = current.replace(
            &cu::shipped_preamble_docs_section(),
            &format!("## Docs\n\n{}", cu::UNLINKED_PREAMBLE_DOCS_SECTION.trim_end()),
        );
        assert_ne!(before, current);
        let own = "\n## Our notes\n\nThe API lives in services/api.\n";
        for (text, healed) in [
            (before.clone(), current.to_string()),
            (format!("{before}{own}"), format!("{current}{own}")),
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, &text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(
                report.findings.iter().any(|f| f.code == auto && f.classification == Classification::AutoHeal),
                "{report:?}"
            );
            assert!(!has_code(&report, judgment));
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(applied.iter().any(|c| c.code == auto), "{applied:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), healed);
            let again = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&again, auto) && !has_code(&again, judgment), "{again:?}");
        }

        for (text, flagged) in [
            (before.replace("designs, decisions and", "designs, decisions, and"), true),
            (format!("{before}\nIn a document, use relative\nlinks.\n"), false),
            (current.replace("Never write an absolute path", "Don't write an absolute path"), false),
            ("# Notes\n\n## Jobs\n\nNo jobs.\n\n## Docs\n\nWe keep plans in Notion.\n\n## Simulators\n\nNone.\n".to_string(), false),
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, &text);
            let report = detect(&["demo".to_string()]).unwrap();
            let found = report
                .findings
                .iter()
                .any(|f| f.code == judgment && f.classification == Classification::NeedsJudgment);
            assert_eq!(found, flagged, "{text}");
            assert!(!has_code(&report, auto), "{text}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    /// A project with the shipped `## Docs` section from before `shelbi docs
    /// attach`: boot swaps it in place, keeping what the project wrote around
    /// it. Guidance on images in the project's own words goes to the
    /// orchestrator untouched, and a copy with the command, or with nothing on
    /// images in the docs, is left alone.
    #[test]
    fn a_docs_section_without_attach_is_replaced_or_handed_over_when_edited() {
        use crate::commands::config_upgrade as cu;
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let (auto, judgment) = (cu::SHARED_PREAMBLE_DOCS_ATTACH_MISSING, cu::SHARED_PREAMBLE_DOCS_ATTACH_MISSING_EDITED);
        let current = shelbi_state::DEFAULT_SHARED_PREAMBLE;
        let before = current.replace(
            &cu::shipped_preamble_docs_section(),
            &format!("## Docs\n\n{}", cu::UNATTACHED_PREAMBLE_DOCS_SECTION.trim_end()),
        );
        assert_ne!(before, current);
        let own = "\n## Our notes\n\nThe API lives in services/api.\n";
        let text = format!("{before}{own}");
        let (_home, path) = home_with_shared_preamble(&guard, &text);
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(report.findings.iter().any(|f| f.code == auto && f.classification == Classification::AutoHeal), "{report:?}");
        assert!(!has_code(&report, judgment));
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == auto), "{applied:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{current}{own}"));
        let again = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&again, auto) && !has_code(&again, judgment), "{again:?}");

        let words = "# Notes\n\n## Jobs\n\nNo jobs.\n\n## Simulators\n\nNone.\n\n## Docs\n\nRead `shelbi docs`. Links are relative to the document.\n";
        for (text, flagged) in [
            (before.replace("ask the user to put it there", "ask John to put it there"), true),
            (format!("{words}Ask before adding an image.\n"), true),
            (format!("{words}Add an image with `shelbi docs\nattach`.\n"), false),
            (words.to_string(), false),
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, &text);
            let report = detect(&["demo".to_string()]).unwrap();
            let found = report
                .findings
                .iter()
                .any(|f| f.code == judgment && f.classification == Classification::NeedsJudgment);
            assert_eq!(found, flagged, "{text}");
            assert!(!has_code(&report, auto), "{text}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    #[test]
    fn the_shipped_defaults_or_an_edited_docs_section_are_left_alone() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        for text in [
            shelbi_state::DEFAULT_SHARED_PREAMBLE,
            "# Notes\n\n## Jobs\n\nNo jobs.\n\n## Docs\n\nWe keep plans in Notion.\n\n## Simulators\n\nNone.\n",
        ] {
            let (_home, path) = home_with_shared_preamble(&guard, text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report, SHARED_PREAMBLE_DOCS_MISSING), "{text}: {report:?}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
        for text in [
            shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS,
            "# Orchestrator\n\n## Changelog\n\nOne per merge.\n\n## Planning\n\n\
             Write plans with `shelbi docs new`.\n",
        ] {
            let (_home, path) = home_with_orchestrator_instructions(&guard, text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report, ORCH_DOCS_RULE_MISSING), "{report:?}");
            apply_auto_heal(&["demo".to_string()], &report);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    /// The first-boot agent instruction files step reaches existing projects:
    /// an orchestrator copy from before it is healed on boot into exactly the
    /// shipped template, disclosed, and a second pass is a no-op. A rewritten
    /// first boot goes to the orchestrator and is left as written.
    #[test]
    fn first_boot_agent_files_step_is_inserted_on_start_or_handed_over_when_rewritten() {
        use crate::commands::config_upgrade::{
            shipped_first_boot_agent_files_section, shipped_first_boot_pointer, ORCH_FIRST_BOOT_AGENT_FILES_CODE,
            ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE, LEGACY_FIRST_BOOT_POINTER,
        };
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let current = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let old = current
            .replace(&format!("{}\n\n", shipped_first_boot_agent_files_section()), "")
            .replace(shipped_first_boot_pointer(), LEGACY_FIRST_BOOT_POINTER);
        assert_ne!(old, current);

        let (_home, path) = home_with_orchestrator_instructions(&guard, &old);
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.code == ORCH_FIRST_BOOT_AGENT_FILES_CODE && f.classification == Classification::AutoHeal),
            "{:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
        );
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == ORCH_FIRST_BOOT_AGENT_FILES_CODE), "{applied:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), current, "it reads as a new project's");
        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
        assert!(log.contains(ORCH_FIRST_BOOT_AGENT_FILES_CODE), "no disclosure: {log}");
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&report2, ORCH_FIRST_BOOT_AGENT_FILES_CODE), "{report2:?}");
        assert!(!apply_auto_heal(&["demo".to_string()], &report2)
            .iter()
            .any(|c| c.code == ORCH_FIRST_BOOT_AGENT_FILES_CODE));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), current);

        // First boot renamed: needs judgment, and the file stays as written.
        let renamed = old.replace("## First-boot workspace provisioning", "## Setting up a new project");
        let (_home, path) = home_with_orchestrator_instructions(&guard, &renamed);
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == ORCH_FIRST_BOOT_AGENT_FILES_EDITED_CODE
                && f.classification == Classification::NeedsJudgment),
            "{:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>()
        );
        assert!(!has_code(&report, ORCH_FIRST_BOOT_AGENT_FILES_CODE));
        apply_auto_heal(&["demo".to_string()], &report);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), renamed);
    }

    /// The first-boot icon step reaches existing projects the same way, beside
    /// the agent-files step in a copy from before both.
    #[test]
    fn first_boot_icon_step_is_inserted_on_start_or_handed_over_when_rewritten() {
        use crate::commands::config_upgrade::{
            shipped_first_boot_agent_files_section, shipped_first_boot_icon_section, shipped_first_boot_pointer,
            LEGACY_FIRST_BOOT_POINTER, LEGACY_FIRST_BOOT_POINTER_NO_ICON, ORCH_FIRST_BOOT_ICON_CODE,
            ORCH_FIRST_BOOT_ICON_EDITED_CODE,
        };
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let current = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let without_icon = current.replace(&format!("{}\n\n", shipped_first_boot_icon_section()), "");
        let without_both = without_icon.replace(&format!("{}\n\n", shipped_first_boot_agent_files_section()), "");
        for old in [
            without_icon.replace(shipped_first_boot_pointer(), LEGACY_FIRST_BOOT_POINTER_NO_ICON),
            without_both.replace(shipped_first_boot_pointer(), LEGACY_FIRST_BOOT_POINTER),
        ] {
            let (_home, path) = home_with_orchestrator_instructions(&guard, &old);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(has_code(&report, ORCH_FIRST_BOOT_ICON_CODE));
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(applied.iter().any(|c| c.code == ORCH_FIRST_BOOT_ICON_CODE), "{applied:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), current, "it reads as a new project's");
            let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap()).unwrap_or_default();
            assert!(log.contains(ORCH_FIRST_BOOT_ICON_CODE), "no disclosure: {log}");
            assert!(!has_code(&detect(&["demo".to_string()]).unwrap(), ORCH_FIRST_BOOT_ICON_CODE));
        }

        let renamed = without_both.replace("## First-boot workspace provisioning", "## Setting up a new project");
        let (_home, path) = home_with_orchestrator_instructions(&guard, &renamed);
        let report = detect(&["demo".to_string()]).unwrap();
        assert!(has_code(&report, ORCH_FIRST_BOOT_ICON_EDITED_CODE));
        apply_auto_heal(&["demo".to_string()], &report);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), renamed);
    }

    #[test]
    fn absent_changelog_rule_is_appended_on_start_idempotently_and_discloses() {
        // An existing project whose orchestrator instructions predate the
        // Changelog rule: the boot pass appends the shipped section after the
        // user's text, discloses it, and a second pass is a no-op.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let original = "# Orchestrator\n\n## How to decide\n\nMy own house rules.";
        let (_home, path) = home_with_orchestrator_instructions(&guard, original);

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            report.findings.iter().any(|f| f.code == ORCH_CHANGELOG_RULE_MISSING
                && f.classification == Classification::AutoHeal),
            "expected an ORCH_CHANGELOG_RULE_MISSING auto-heal: {:?}",
            report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
        );

        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            applied.iter().any(|c| c.code == ORCH_CHANGELOG_RULE_MISSING),
            "nothing applied: {applied:?}",
        );

        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.starts_with(original), "the user's text was rewritten: {healed}");
        let section = crate::commands::config_upgrade::shipped_changelog_section();
        assert!(
            healed.ends_with(&format!("\n\n{section}\n")),
            "shipped section not appended after a blank line: {healed}",
        );
        assert!(section.contains("shelbi changelog add"), "{section}");

        let log = std::fs::read_to_string(shelbi_state::events_log_path().unwrap())
            .unwrap_or_default();
        assert!(log.contains("config-upgrade"), "no disclosure line: {log}");
        assert!(log.contains(ORCH_CHANGELOG_RULE_MISSING), "{log}");

        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !has_code(&report2, ORCH_CHANGELOG_RULE_MISSING),
            "residual changelog auto-heal: {report2:?}",
        );
        let applied2 = apply_auto_heal(&["demo".to_string()], &report2);
        assert!(applied2.is_empty(), "second pass wrote: {applied2:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), healed);
    }

    #[test]
    fn present_changelog_rule_in_the_shipped_default_is_not_flagged() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let (_home, path) = home_with_orchestrator_instructions(&guard, shipped);

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(
            !has_code(&report, ORCH_CHANGELOG_RULE_MISSING),
            "the shipped default already carries the rule: {report:?}",
        );
        apply_auto_heal(&["demo".to_string()], &report);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), shipped, "file was modified");
    }

    #[test]
    fn edited_changelog_rule_is_left_untouched_and_unflagged() {
        // The user rewrote the section (kept the heading, changed the policy),
        // or dropped the heading but still names the command elsewhere: either
        // way the rule is theirs, so nothing is reported or written.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        for edited in [
            "# Orchestrator\n\n## Changelog\n\nDon't write changelog entries in this project.\n\n\
             ## Docs\n\nNo docs here.\n",
            "# Orchestrator\n\n## Merging\n\nAfter a merge, run `shelbi changelog add` \
             only for user-visible changes. Plans: `shelbi docs`.\n",
        ] {
            let (_home, path) = home_with_orchestrator_instructions(&guard, edited);

            let report = detect(&["demo".to_string()]).unwrap();
            assert!(
                !has_code(&report, ORCH_CHANGELOG_RULE_MISSING),
                "an edited Changelog rule must not auto-heal: {:?}",
                report.findings.iter().map(|f| &f.code).collect::<Vec<_>>(),
            );
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(
                !applied.iter().any(|c| c.code == ORCH_CHANGELOG_RULE_MISSING),
                "an edited Changelog rule was auto-applied: {applied:?}",
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "file was modified");
        }
    }

    /// A forked copy that says nothing on projects without Git or GitHub gets
    /// the shipped section after its own text, which stays byte for byte.
    #[test]
    fn a_forked_copy_gets_the_project_kinds_section_and_keeps_its_edits() {
        use crate::commands::config_upgrade::{shipped_project_kinds_section, ORCH_PROJECT_KINDS_CODE};
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let section = shipped_project_kinds_section();
        let shipped = shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS;
        let forked = format!(
            "{}\n## House rules\n\nWe have no GitHub Actions. Ping me before every merge.",
            shipped.replace(&format!("{section}\n\n"), "")
        );
        assert!(!forked.contains("git.host"), "the section was cut");
        let (_home, path) = home_with_orchestrator_instructions(&guard, &forked);

        let report = detect(&["demo".to_string()]).unwrap();
        assert!(has_code(&report, ORCH_PROJECT_KINDS_CODE), "{report:?}");
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == ORCH_PROJECT_KINDS_CODE), "{applied:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("{forked}\n\n{section}\n"));

        // Idempotent.
        let again = detect(&["demo".to_string()]).unwrap();
        assert!(!has_code(&again, ORCH_PROJECT_KINDS_CODE), "{again:?}");
        assert!(apply_auto_heal(&["demo".to_string()], &again).is_empty());
    }

    /// The shipped copy, a section the project rewrote, and a project's own
    /// words on No Git are never written. Only the last is a finding.
    #[test]
    fn a_projects_own_words_on_no_git_are_left_to_the_orchestrator() {
        use crate::commands::config_upgrade::{ORCH_PROJECT_KINDS_CODE, ORCH_PROJECT_KINDS_EDITED_CODE};
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        let rest = "\n\n## Changelog\n\nOne per merge.\n\n## Docs\n\nNo docs here.\n";
        let own = format!("# Orchestrator\n\n- `to_category=handoff` → tell me.\n\nThis folder has no Git. Read the files.{rest}");
        let rewritten = format!(
            "# Orchestrator\n\n- `to_category=handoff` → tell me.\n\n## Projects without Git or GitHub\n\nAsk me.{rest}"
        );
        for (text, flagged) in [
            (shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS, false),
            (rewritten.as_str(), false),
            (own.as_str(), true),
        ] {
            let (_home, path) = home_with_orchestrator_instructions(&guard, text);
            let report = detect(&["demo".to_string()]).unwrap();
            assert!(!has_code(&report, ORCH_PROJECT_KINDS_CODE), "{report:?}");
            assert_eq!(has_code(&report, ORCH_PROJECT_KINDS_EDITED_CODE), flagged, "{report:?}");
            let applied = apply_auto_heal(&["demo".to_string()], &report);
            assert!(!applied.iter().any(|c| c.code.starts_with("ORCH_PROJECT_KINDS")), "{applied:?}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "file was modified");
        }
    }

    #[test]
    fn edited_tmux_passage_is_needs_judgment_and_left_untouched() {
        // A forked copy whose tmux passage the user edited away from the shipped
        // wording: no exact entry matches, so it is reported needs-judgment (never
        // auto-applied) and the file is left byte-for-byte untouched.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let orch_dir = home.join("projects/demo/agents/orchestrator");
        std::fs::create_dir_all(&orch_dir).unwrap();
        let path = orch_dir.join("instructions.md");
        // The `## Changelog` and `## Docs` headings keep those rules' appends
        // out of it.
        let edited = "# Orchestrator\n\nSample it with `tmux capture-pane -p -t <my-slot>`.\n\n\
                      ## Changelog\n\nWrite one entry per merge.\n\n## Docs\n\nNo docs here.\n";
        std::fs::write(&path, edited).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let finding = report
            .findings
            .iter()
            .find(|f| f.code == "INSTRUCTIONS_TMUX_COMMAND_EDITED")
            .expect("edited tmux passage should surface a needs-judgment finding");
        assert_eq!(finding.classification, Classification::NeedsJudgment);
        assert!(!finding.rationale.is_empty(), "needs-judgment finding needs a rationale");
        assert!(
            !report.findings.iter().any(|f| f.code == TMUX_INSTRUCTION_AUTOHEAL_CODE),
            "an edited passage must not also auto-heal",
        );

        // Apply never touches the edited passage (needs-judgment is never
        // auto-applied), and the instructions file is left byte-for-byte intact —
        // even though unrelated auto-heals (e.g. materializing a missing
        // pr-template) may run on this bare project.
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            !applied.iter().any(|c| c.code == TMUX_INSTRUCTION_AUTOHEAL_CODE),
            "an edited tmux passage was auto-applied: {applied:?}",
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), edited, "file was modified");
    }

    #[test]
    fn workflow_default_and_statuses_ids_heal_on_start() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let workflows = home.join("projects/demo/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(
            workflows.join("statuses.yaml"),
            "statuses:\n- id: wip\n  name: WIP\n  category: active\n",
        )
        .unwrap();
        std::fs::write(
            workflows.join("default.yaml"),
            "name: default\nstatuses:\n- id: in-progress\n  category: active\n  owner: agent\n",
        )
        .unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        let healed_codes: BTreeSet<&str> = applied.iter().map(|c| c.code.as_str()).collect();
        assert!(healed_codes.contains("STATUS_ID_LEGACY"), "{healed_codes:?}");
        assert!(healed_codes.contains("WORKFLOW_DEFAULT_NAME"), "{healed_codes:?}");
        assert!(healed_codes.contains("WORKFLOW_BARE_OWNER"), "{healed_codes:?}");

        // default.yaml renamed to task.yaml with the healed name + agent.
        assert!(!workflows.join("default.yaml").exists());
        let task = std::fs::read_to_string(workflows.join("task.yaml")).unwrap();
        assert!(task.contains("name: task"));
        assert!(task.contains("agent: developer"));
        // statuses.yaml id canonicalized.
        let statuses = std::fs::read_to_string(workflows.join("statuses.yaml")).unwrap();
        assert!(statuses.contains("id: in-progress"));
        assert!(!statuses.contains("id: wip"));

        // Idempotent.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert_eq!(report2.auto_heal_count(), 0, "residual: {report2:?}");
    }

    #[test]
    fn default_workflow_left_reported_when_task_yaml_already_exists() {
        // Reconciliation with the existing default-workflow migration: if it
        // already created task.yaml, we must not rename default.yaml onto it or
        // rewrite its name into a file/name mismatch — leave it reported.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let workflows = home.join("projects/demo/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        std::fs::write(workflows.join("task.yaml"), "name: task\nstatuses: []\n").unwrap();
        let default_body = "name: default\nstatuses: []\n";
        std::fs::write(workflows.join("default.yaml"), default_body).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(
            !applied.iter().any(|c| c.code == "WORKFLOW_DEFAULT_NAME"),
            "should not have healed the default name into a collision"
        );
        // default.yaml is untouched (still named default, name still default).
        assert_eq!(
            std::fs::read_to_string(workflows.join("default.yaml")).unwrap(),
            default_body
        );
        // Still reported for the user / a later reconciliation.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(report2
            .findings
            .iter()
            .any(|f| f.code == "WORKFLOW_DEFAULT_NAME"));
    }

    #[test]
    fn settings_hook_paths_are_anchored_and_quoted_losslessly() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("projects/demo.yaml"), "repo: /tmp/demo\n").unwrap();
        let agent = home.join("projects/demo/agents/developer");
        std::fs::create_dir_all(&agent).unwrap();
        // A relative, unquoted Shelbi hook command plus a user-authored key that
        // must survive verbatim.
        let settings = "{\n  \"model\": \"opus\",\n  \"hooks\": {\n    \"Stop\": [{\"hooks\": [{\"command\": \".shelbi/hooks/stop.sh\"}]}]\n  }\n}\n";
        let path = agent.join("settings.json");
        std::fs::write(&path, settings).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let applied = apply_auto_heal(&["demo".to_string()], &report);
        assert!(applied.iter().any(|c| c.code == "SETTINGS_HOOK_PATH_UNANCHORED"));

        let healed = std::fs::read_to_string(&path).unwrap();
        // Anchored and shell-quoted, user key preserved.
        assert!(healed.contains("\\\"$CLAUDE_PROJECT_DIR/.shelbi/hooks/stop.sh\\\""));
        assert!(healed.contains("\"model\": \"opus\""));

        // Idempotent.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert_eq!(report2.auto_heal_count(), 0, "residual: {report2:?}");
    }

    #[test]
    fn legacy_keymap_zen_toggle_auto_heals_on_start_and_discloses() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // A global config.yaml still carrying the pre-keys.yaml binding home,
        // with a non-default chord so the move into keys.yaml is observable.
        std::fs::write(
            home.join("config.yaml"),
            "keymap:\n  zen_toggle: ctrl-g\n",
        )
        .unwrap();

        let report = detect(&[]).unwrap();
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.code == "KEYMAP_ZEN_TOGGLE_LEGACY"),
            "detector should flag the legacy field: {report:?}"
        );

        let applied = apply_auto_heal(&[], &report);
        assert!(
            applied.iter().any(|c| c.code == "KEYMAP_ZEN_TOGGLE_LEGACY"),
            "the legacy zen_toggle finding was not healed: {applied:?}"
        );

        // The binding moved into keys.yaml; config.yaml no longer carries it.
        let keys = std::fs::read_to_string(home.join("keys.yaml")).unwrap();
        assert!(keys.contains("zen_toggle: ctrl-g"), "keys.yaml: {keys}");
        let cfg = std::fs::read_to_string(home.join("config.yaml")).unwrap();
        assert!(!cfg.contains("zen_toggle"), "config.yaml still has it: {cfg}");

        // Disclosed on events.log.
        let events = shelbi_state::events_log_path().unwrap();
        let log = std::fs::read_to_string(&events).unwrap_or_default();
        assert!(
            log.contains("config-upgrade") && log.contains("KEYMAP_ZEN_TOGGLE_LEGACY"),
            "no disclosure line: {log}"
        );

        // Idempotent: re-detect finds nothing and a second apply writes nothing.
        let report2 = detect(&[]).unwrap();
        assert!(
            !report2
                .findings
                .iter()
                .any(|f| f.code == "KEYMAP_ZEN_TOGGLE_LEGACY"),
            "residual after heal: {report2:?}"
        );
        let applied2 = apply_auto_heal(&[], &report2);
        assert!(
            !applied2.iter().any(|c| c.code == "KEYMAP_ZEN_TOGGLE_LEGACY"),
            "second pass re-healed: {applied2:?}"
        );
    }

    /// The shared `theme:` moves into both clients' keys on start, comments
    /// and other keys kept, and what each client resolves is unchanged.
    #[test]
    fn legacy_shared_theme_auto_heals_into_both_clients() {
        use shelbi_app::theme::{resolve_config, Environment, ThemeClient};
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK", "XDG_STATE_HOME"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");
        // Off Omarchy whatever machine runs the test: Omarchy's state
        // (`$XDG_STATE_HOME/omarchy/current`) isn't under this empty dir.
        let state = home.join("xdg-state");
        std::fs::create_dir_all(&state).unwrap();
        guard.set("XDG_STATE_HOME", &state);

        let path = home.join("config.yaml");
        for (old, mode, appearance) in [
            ("dark", "dark", Some(shelbi_state::ThemePreference::Dark)),
            ("light", "light", Some(shelbi_state::ThemePreference::Light)),
            ("auto", "auto", Some(shelbi_state::ThemePreference::Auto)),
        ] {
            let text = format!("# mine\neditor: hx\ntheme: {old}\ndesktop:\n  contrast: 40\n");
            std::fs::write(&path, &text).unwrap();
            let before = shelbi_state::load_user_config().unwrap();

            let report = detect(&[]).unwrap();
            let found = report.findings.iter().find(|f| f.code == "THEME_SHARED_LEGACY");
            let found = found.unwrap_or_else(|| panic!("theme: {old}: {report:?}"));
            assert_eq!((found.classification, found.location.line), (Classification::AutoHeal, 3));

            let applied = apply_auto_heal(&[], &report);
            let change = applied.iter().find(|c| c.code == "THEME_SHARED_LEGACY").expect("healed");
            assert_eq!(change.detail, format!("theme:{old}->tui:{mode},desktop:{mode}"));

            let after = shelbi_state::load_user_config().unwrap();
            assert_eq!(after.legacy_theme, None);
            let healed = std::fs::read_to_string(&path).unwrap();
            assert!(healed.starts_with("# mine\neditor: hx\n") && healed.contains("contrast: 40"), "{healed}");
            assert!(!healed.contains(&format!("theme: {old}")), "{healed}");
            for client in ThemeClient::ALL {
                let keys = after.theme_keys(client);
                let want = shelbi_state::ThemeSetting { appearance, ..Default::default() };
                assert_eq!(keys, want, "{client:?}: {healed}");
                for system_is_dark in [None, Some(true), Some(false)] {
                    let env = Environment { omarchy: None, system_is_dark };
                    assert_eq!(
                        resolve_config(&before, client, &env),
                        resolve_config(&after, client, &env),
                        "theme: {old} looks the same in {client:?}"
                    );
                }
            }

            let report2 = detect(&[]).unwrap();
            assert!(!report2.findings.iter().any(|f| f.code == "THEME_SHARED_LEGACY"), "{report2:?}");
            assert!(!apply_auto_heal(&[], &report2).iter().any(|c| c.code == "THEME_SHARED_LEGACY"));
        }

        // The scaffold's own comment about the shared key goes with it.
        let scaffold = format!(
            "editor: hx\n\n{}theme: dark\n\ndesktop:\n  contrast: 50\n",
            super::LEGACY_THEME_COMMENT
        );
        std::fs::write(&path, &scaffold).unwrap();
        apply_auto_heal(&[], &detect(&[]).unwrap());
        let healed = std::fs::read_to_string(&path).unwrap();
        assert!(healed.starts_with("editor: hx\n\ndesktop:\n"), "{healed}");
        assert!(!healed.contains("## Color theme"), "{healed}");

        // A value the file can't load is the lint's: not flagged, not touched.
        std::fs::write(&path, "theme: purple\n").unwrap();
        let report = detect(&[]).unwrap();
        assert!(!report.findings.iter().any(|f| f.code == "THEME_SHARED_LEGACY"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "theme: purple\n");
    }

    #[test]
    fn legacy_keymap_zen_toggle_stays_reported_when_preservation_fails() {
        // Failure-safety: if the binding can't be preserved into keys.yaml (here,
        // an unparseable keys.yaml), the on-start pass must NOT strip the legacy
        // field — the finding stays reported rather than erasing the binding.
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        std::fs::write(home.join("config.yaml"), "keymap:\n  zen_toggle: ctrl-g\n").unwrap();
        // Unparseable keys.yaml → preservation fails.
        std::fs::write(home.join("keys.yaml"), "defaults: [unclosed\n").unwrap();

        let report = detect(&[]).unwrap();
        assert!(report
            .findings
            .iter()
            .any(|f| f.code == "KEYMAP_ZEN_TOGGLE_LEGACY"));

        let applied = apply_auto_heal(&[], &report);
        assert!(
            !applied.iter().any(|c| c.code == "KEYMAP_ZEN_TOGGLE_LEGACY"),
            "must not heal (and disclose) when the binding couldn't be preserved: {applied:?}"
        );
        // config.yaml still carries the binding; keys.yaml left untouched.
        let cfg = std::fs::read_to_string(home.join("config.yaml")).unwrap();
        assert!(cfg.contains("zen_toggle"), "binding erased: {cfg}");
        assert_eq!(
            std::fs::read_to_string(home.join("keys.yaml")).unwrap(),
            "defaults: [unclosed\n"
        );
        // Still reported for the next run.
        let report2 = detect(&[]).unwrap();
        assert!(report2
            .findings
            .iter()
            .any(|f| f.code == "KEYMAP_ZEN_TOGGLE_LEGACY"));
    }

    // ---- slice 3: targeted single-finding apply --------------------------

    #[test]
    fn apply_single_finding_resolves_one_nj_and_leaves_the_rest() {
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let home = fresh_home();
        let guard = EnvGuard::new(&["SHELBI_HOME", "SHELBI_HUB_SOCK"]);
        guard.set("SHELBI_HOME", &home);
        guard.remove("SHELBI_HUB_SOCK");

        // Two needs-judgment findings: a resolvable danger_paths conflict and an
        // unknown top-level key (no mechanical resolution).
        let legacy = "\
name: demo
repo: /tmp/demo
mystery_field: 3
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
zen:
  danger_paths:
    extend:
    - .env
    override:
    - secrets/**
";
        let path = home.join("projects/demo.yaml");
        std::fs::write(&path, legacy).unwrap();

        let report = detect(&["demo".to_string()]).unwrap();
        let conflict = report
            .findings
            .iter()
            .find(|f| f.code == "ZEN_DANGER_PATHS_CONFLICT")
            .expect("conflict finding");
        let unknown = report
            .findings
            .iter()
            .find(|f| f.code == "PROJECT_UNKNOWN_KEY")
            .expect("unknown-key finding");

        // Apply exactly the conflict finding.
        let applied =
            apply_single_finding(&["demo".to_string()], &conflict.id).expect("apply conflict");
        assert_eq!(applied.len(), 1, "expected one change: {applied:?}");
        assert_eq!(applied[0].code, "ZEN_DANGER_PATHS_CONFLICT");

        // danger_paths is now a single `extend:` = union of both lists; the
        // `override:` is gone. The unknown key is untouched.
        let healed: Value = yaml_serde::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let dp = get(get(&healed, "zen").unwrap(), "danger_paths").unwrap();
        let dpm = dp.as_mapping().unwrap();
        assert!(!dpm.contains_key(vs("override")), "override not dropped");
        let ext = dpm.get(vs("extend")).and_then(Value::as_sequence).unwrap();
        let paths: Vec<&str> = ext.iter().filter_map(Value::as_str).collect();
        assert_eq!(paths, vec![".env", "secrets/**"], "union not as expected");
        assert!(
            healed.as_mapping().unwrap().contains_key(vs("mystery_field")),
            "unrelated needs-judgment finding was touched"
        );

        // The conflict is resolved, so its id no longer detects.
        let report2 = detect(&["demo".to_string()]).unwrap();
        assert!(
            !report2.findings.iter().any(|f| f.code == "ZEN_DANGER_PATHS_CONFLICT"),
            "conflict still present after apply"
        );

        // A needs-judgment finding with no mechanical resolution is refused.
        let err = apply_single_finding(&["demo".to_string()], &unknown.id).unwrap_err();
        assert!(
            err.to_string().contains("no mechanical resolution"),
            "expected refusal, got: {err}"
        );

        // An unknown id is a clean error, not a panic.
        let err = apply_single_finding(&["demo".to_string()], "cfg-deadbeef").unwrap_err();
        assert!(err.to_string().contains("no config-upgrade finding"), "got: {err}");
    }
}
