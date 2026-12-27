//! Versioned discovery and read-only validation for every Shelbi-owned
//! configuration surface.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use shelbi_core::{
    validate_project_name, ConfigMode, MachineKind, NavView, Project, ProjectStatuses, ProjectTreeKey, Workflow,
    LOCAL_PROJECT_FIELDS, SHARED_PROJECT_FIELDS,
};
use shelbi_state::keymap::{
    validate_keymaps_yaml, ErrorKind as KeymapErrorKind, KeymapDiagnostic,
    WarningKind as KeymapWarningKind,
};
use shelbi_state::{
    hub_config_path, project_dir, projects_dir, shelbi_home, user_config_path, HubConfig, UserConfig,
    DEFAULT_AGENTS,
};

pub const INVENTORY_SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_FILE: &str = ".shelbi-config-inventory.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Inventory {
    pub schema_version: u32,
    pub shelbi_version: String,
    pub staged_dir: PathBuf,
    pub entries: Vec<InventoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InventoryEntry {
    pub logical_id: String,
    pub scope: String,
    pub canonical_path: PathBuf,
    pub candidate_path: PathBuf,
    pub format: SurfaceFormat,
    pub exists: bool,
    pub lifecycle_owned: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceFormat {
    Yaml,
    Json,
    Markdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Diagnostic {
    pub logical_id: String,
    pub file: PathBuf,
    pub location: Location,
    pub severity: Severity,
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Location {
    pub line: usize,
    pub column: usize,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// Something to know, with nothing to change: the report stays clean.
    Note,
    Warning,
    Error,
}

#[derive(Debug, Clone, Serialize)]
pub struct LintReport {
    pub schema_version: u32,
    pub shelbi_version: String,
    pub diagnostics: Vec<Diagnostic>,
    pub warnings: usize,
    pub errors: usize,
}

impl LintReport {
    /// No warnings and no errors (notes don't count).
    pub fn is_clean(&self) -> bool {
        self.warnings == 0 && self.errors == 0
    }
}

pub fn discover_project_names() -> Result<Vec<String>> {
    let dir = projects_dir()?;
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut names = BTreeSet::new();
    for entry in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.is_file() && path.extension().and_then(|v| v.to_str()) == Some("yaml") {
            if let Some(stem) = path.file_stem().and_then(|v| v.to_str()) {
                names.insert(stem.to_string());
            }
        } else if path.is_dir() && path.join("local.yaml").is_file() {
            if let Some(name) = path.file_name().and_then(|v| v.to_str()) {
                names.insert(name.to_string());
            }
        }
    }
    Ok(names.into_iter().collect())
}

pub fn inventory(projects: &[String]) -> Result<Inventory> {
    let staged_dir = unique_stage_dir();
    fs::create_dir_all(&staged_dir)
        .with_context(|| format!("creating staged inventory {}", staged_dir.display()))?;
    let mut entries = collect_entries(projects)?;
    entries.sort_by(|a, b| a.logical_id.cmp(&b.logical_id));

    for entry in &entries {
        if !entry.exists {
            continue;
        }
        let target = staged_dir.join(&entry.candidate_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&entry.canonical_path, &target).with_context(|| {
            format!(
                "materializing {} from {}",
                entry.logical_id,
                entry.canonical_path.display()
            )
        })?;
    }

    let inventory = Inventory {
        schema_version: INVENTORY_SCHEMA_VERSION,
        shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
        staged_dir: staged_dir.clone(),
        entries,
    };
    fs::write(
        staged_dir.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&inventory)?,
    )?;
    Ok(inventory)
}

/// How `config lint` may check board rules against the tracker: `Live` asks
/// GitHub when its last name check is stale, `Offline` uses only that check
/// (and says so when it can't vouch for the names).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackerLint {
    Live,
    Offline,
}

pub fn lint_live(projects: &[String], tracker: TrackerLint) -> Result<LintReport> {
    let inventory = inventory(projects)?;
    let result = lint_inventory(&inventory, None, tracker);
    let _ = fs::remove_dir_all(&inventory.staged_dir);
    result
}

/// Enumerate every Shelbi-owned configuration surface for `projects` against
/// its **live** canonical path — no staging, no copy. This is the discovery
/// primitive the version-agnostic upgrade pass (`config_upgrade`) sniffs over:
/// surface enumeration stays here, in one place, so the upgrade layer and the
/// lint layer can never disagree about what counts as a Shelbi surface.
///
/// Entries are returned sorted by `logical_id`, each carrying the live
/// `canonical_path` and its `exists` flag as of this call.
pub fn live_entries(projects: &[String]) -> Result<Vec<InventoryEntry>> {
    let mut entries = collect_entries(projects)?;
    entries.sort_by(|a, b| a.logical_id.cmp(&b.logical_id));
    Ok(entries)
}

pub fn lint_staged(
    staged: &Path,
    selected_projects: Option<&[String]>,
    tracker: TrackerLint,
) -> Result<LintReport> {
    let manifest_path = staged.join(MANIFEST_FILE);
    let text = fs::read_to_string(&manifest_path).with_context(|| {
        format!(
            "{} is not a Shelbi staged configuration inventory",
            staged.display()
        )
    })?;
    let mut inventory: Inventory = serde_json::from_str(&text)
        .with_context(|| format!("parsing {}", manifest_path.display()))?;
    if inventory.schema_version != INVENTORY_SCHEMA_VERSION {
        bail!(
            "unsupported staged inventory schema version {} (this shelbi supports {})",
            inventory.schema_version,
            INVENTORY_SCHEMA_VERSION
        );
    }
    if let Some(selected) = selected_projects {
        let available: BTreeSet<&str> = inventory
            .entries
            .iter()
            .filter_map(|entry| entry.scope.strip_prefix("project:"))
            .collect();
        for project in selected {
            if !available.contains(project.as_str()) {
                bail!(
                    "project `{project}` is not present in staged inventory {}",
                    staged.display()
                );
            }
        }
    }
    // The directory supplied by the caller is authoritative. This keeps a
    // copied/moved candidate snapshot portable instead of pinning it to the
    // temporary directory where inventory first created it.
    inventory.staged_dir = staged.to_path_buf();
    for entry in &mut inventory.entries {
        entry.canonical_path = checked_candidate(staged, &entry.candidate_path)?;
    }
    augment_staged_entries(staged, &mut inventory.entries)?;
    lint_inventory(&inventory, selected_projects, tracker)
}

fn augment_staged_entries(stage: &Path, entries: &mut Vec<InventoryEntry>) -> Result<()> {
    let projects: BTreeSet<String> = entries
        .iter()
        .filter_map(|entry| entry.scope.strip_prefix("project:").map(str::to_string))
        .collect();
    let mut known: HashSet<PathBuf> = entries
        .iter()
        .map(|entry| entry.candidate_path.clone())
        .collect();
    for project in projects {
        let scope = format!("project:{project}");
        let project_rel = PathBuf::from("projects").join(&project);
        let workflow_dir = stage.join(&project_rel).join("workflows");
        if let Ok(files) = fs::read_dir(&workflow_dir) {
            for file in files.flatten() {
                let path = file.path();
                if !path.is_file()
                    || path.extension().and_then(|v| v.to_str()) != Some("yaml")
                    || path.file_name().and_then(|v| v.to_str()) == Some("statuses.yaml")
                {
                    continue;
                }
                let Some(stem) = path.file_stem().and_then(|v| v.to_str()) else {
                    continue;
                };
                let candidate = project_rel.join(format!("workflows/{stem}.yaml"));
                if known.insert(candidate.clone()) {
                    entries.push(entry(
                        &format!("project.{project}.workflow.{stem}"),
                        &scope,
                        path,
                        candidate,
                        SurfaceFormat::Yaml,
                        false,
                    ));
                }
            }
        }

        let agents_dir = stage.join(&project_rel).join("agents");
        if let Ok(agents) = fs::read_dir(&agents_dir) {
            for agent in agents.flatten() {
                let agent_path = agent.path();
                let Some(name) = agent.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if !agent_path.is_dir() || name.starts_with(['.', '_']) {
                    continue;
                }
                for (suffix, filename, format) in [
                    ("manifest", "agent.yaml", SurfaceFormat::Yaml),
                    ("instructions", "instructions.md", SurfaceFormat::Markdown),
                    ("settings", "settings.json", SurfaceFormat::Json),
                ] {
                    let candidate = project_rel.join(format!("agents/{name}/{filename}"));
                    let path = stage.join(&candidate);
                    if path.is_file() && known.insert(candidate.clone()) {
                        entries.push(entry(
                            &format!("project.{project}.agent.{name}.{suffix}"),
                            &scope,
                            path,
                            candidate,
                            format,
                            false,
                        ));
                    }
                }
                collect_staged_skills(
                    stage,
                    &project,
                    &scope,
                    &name,
                    &project_rel,
                    &mut known,
                    entries,
                )?;
            }
        }
    }
    Ok(())
}

fn collect_staged_skills(
    stage: &Path,
    project: &str,
    scope: &str,
    agent: &str,
    project_rel: &Path,
    known: &mut HashSet<PathBuf>,
    entries: &mut Vec<InventoryEntry>,
) -> Result<()> {
    let skills_rel = project_rel.join(format!("agents/{agent}/skills"));
    let skills = stage.join(&skills_rel);
    if !skills.exists() {
        return Ok(());
    }
    let mut pending = vec![skills];
    while let Some(dir) = pending.pop() {
        for item in fs::read_dir(&dir)? {
            let item = item?;
            let path = item.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if !path.is_file()
                || path.extension().and_then(|extension| extension.to_str()) != Some("md")
            {
                continue;
            }
            let candidate = path
                .strip_prefix(stage)
                .context("staged skill escaped candidate directory")?
                .to_path_buf();
            if !known.insert(candidate.clone()) {
                continue;
            }
            let rel = path.strip_prefix(stage.join(&skills_rel)).unwrap_or(&path);
            let id_suffix = rel
                .to_string_lossy()
                .replace(['/', '\\'], ".")
                .trim_end_matches(".md")
                .to_string();
            entries.push(entry(
                &format!("project.{project}.agent.{agent}.skill.{id_suffix}"),
                scope,
                path,
                candidate,
                SurfaceFormat::Markdown,
                false,
            ));
        }
    }
    Ok(())
}

fn unique_stage_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("shelbi-config-{}-{nanos}", std::process::id()))
}

fn collect_entries(projects: &[String]) -> Result<Vec<InventoryEntry>> {
    let home = absolute(shelbi_home()?)?;
    let mut out = vec![
        entry(
            "global.preferences",
            "global",
            absolute(user_config_path()?)?,
            "global/config.yaml",
            SurfaceFormat::Yaml,
            true,
        ),
        entry(
            "global.keybindings",
            "global",
            home.join("keys.yaml"),
            "global/keys.yaml",
            SurfaceFormat::Yaml,
            false,
        ),
        entry(
            "global.hub",
            "global",
            absolute(hub_config_path()?)?,
            "global/shelbi.yaml",
            SurfaceFormat::Yaml,
            true,
        ),
    ];

    for project in projects {
        validate_project_name(project)
            .with_context(|| format!("invalid project id `{project}` in inventory selection"))?;
        collect_project_entries(project, &mut out)?;
    }
    Ok(out)
}

fn collect_project_entries(project: &str, out: &mut Vec<InventoryEntry>) -> Result<()> {
    let scope = format!("project:{project}");
    let candidate_root = PathBuf::from("projects").join(project);
    // Route the per-project home layout through the crate-owned path helpers
    // rather than hand-building `~/.shelbi/projects/<name>` (the split/in-repo
    // config root is resolved separately below from the registration's `repo`).
    let projects_root = absolute(projects_dir()?)?;
    let project_home = absolute(project_dir(project)?)?;
    let global_path = projects_root.join(format!("{project}.yaml"));
    let local_path = project_home.join("local.yaml");

    let (config_root, parsed, split) = if global_path.is_file() {
        out.push(entry(
            &format!("project.{project}.registration"),
            &scope,
            global_path.clone(),
            candidate_root.join("registration.yaml"),
            SurfaceFormat::Yaml,
            true,
        ));
        let parsed = fs::read_to_string(&global_path)
            .ok()
            .and_then(|s| Project::from_yaml_str(&s).ok());
        (project_home.clone(), parsed, false)
    } else {
        out.push(entry(
            &format!("project.{project}.registration.local"),
            &scope,
            local_path.clone(),
            candidate_root.join("local.yaml"),
            SurfaceFormat::Yaml,
            true,
        ));
        let local_text = fs::read_to_string(&local_path).ok();
        let repo = local_text
            .as_deref()
            .and_then(yaml_repo)
            .map(|repo| shelbi_state::expand_tilde_str(&repo));
        let shared_path = repo
            .as_ref()
            .map(|r| r.join(".shelbi/project.yaml"))
            .unwrap_or_else(|| project_home.join("project.yaml"));
        out.push(entry(
            &format!("project.{project}.registration.shared"),
            &scope,
            absolute(shared_path.clone())?,
            candidate_root.join("project.yaml"),
            SurfaceFormat::Yaml,
            true,
        ));
        let shared_text = fs::read_to_string(&shared_path).ok();
        let parsed = match (shared_text.as_deref(), local_text.as_deref()) {
            (Some(shared), Some(local)) => Project::from_split_yaml_str(shared, local).ok(),
            _ => None,
        };
        (
            repo.map(|r| r.join(".shelbi"))
                .unwrap_or_else(|| project_home.clone()),
            parsed,
            true,
        )
    };
    let config_root = absolute(config_root)?;

    let template_path = parsed
        .as_ref()
        .and_then(|p| p.workspace_settings_template.clone())
        .map(|p| shelbi_state::expand_tilde_path(&p))
        .unwrap_or_else(|| config_root.join("workspace-settings.json.template"));
    out.push(entry(
        &format!("project.{project}.workspace-settings-template"),
        &scope,
        absolute(template_path)?,
        candidate_root.join("workspace-settings.json.template"),
        SurfaceFormat::Json,
        true,
    ));
    // Deployed workspace worktree settings. Each local workspace owns a
    // gitignored `.claude/settings.local.json` where Shelbi wires its
    // window-title / message hooks. A pre-anchoring shelbi left some of
    // these with stale (relative / unquoted / pre-rename) hook commands that the
    // deploy-time self-heal only repairs on that workspace's next dispatch. Sniff
    // them here too so a stale-but-idle workspace still surfaces to the
    // orchestrator on hub start. Local machines only — the pass runs on the hub
    // and can't read a remote worktree over the config-upgrade path.
    if let Some(parsed) = parsed.as_ref() {
        for ws in &parsed.workspaces {
            let Some(machine) = parsed.machine(&ws.machine) else {
                continue;
            };
            if machine.kind != MachineKind::Local {
                continue;
            }
            let worktree = shelbi_orchestrator::workspace::workspace_worktree(machine, ws);
            out.push(entry(
                &format!("project.{project}.workspace.{}.settings-local", ws.name),
                &scope,
                absolute(worktree.join(shelbi_orchestrator::workspace::WORKTREE_SETTINGS_LOCAL_REL))?,
                candidate_root
                    .join(".shelbi/wt")
                    .join(&ws.name)
                    .join(shelbi_orchestrator::workspace::WORKTREE_SETTINGS_LOCAL_REL),
                SurfaceFormat::Json,
                false,
            ));
        }
    }

    out.push(entry(
        &format!("project.{project}.zenmode"),
        &scope,
        config_root.join("zenmode.md"),
        candidate_root.join("zenmode.md"),
        SurfaceFormat::Markdown,
        false,
    ));
    // The user-editable PR-description template. Lifecycle-owned: Shelbi ships
    // and self-heals the default, but the user edits it to change the guidance
    // the developer worker follows when authoring a PR body.
    out.push(entry(
        &format!("project.{project}.pr-template"),
        &scope,
        config_root.join("pr-template.md"),
        candidate_root.join("pr-template.md"),
        SurfaceFormat::Markdown,
        true,
    ));
    // The user-editable changelog template `shelbi changelog add` fills.
    // Lifecycle-owned the same way: shipped, seeded when missing, never
    // overwritten.
    out.push(entry(
        &format!("project.{project}.changelog-template"),
        &scope,
        config_root.join(shelbi_state::CHANGELOG_TEMPLATE_FILE),
        candidate_root.join(shelbi_state::CHANGELOG_TEMPLATE_FILE),
        SurfaceFormat::Markdown,
        true,
    ));

    let workflows = config_root.join("workflows");
    out.push(entry(
        &format!("project.{project}.statuses"),
        &scope,
        workflows.join("statuses.yaml"),
        candidate_root.join("workflows/statuses.yaml"),
        SurfaceFormat::Yaml,
        false,
    ));
    let mut workflow_names = BTreeSet::from(["task".to_string(), "subtask".to_string()]);
    if let Ok(files) = fs::read_dir(&workflows) {
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|v| v.to_str()) == Some("yaml")
                && path.file_name().and_then(|v| v.to_str()) != Some("statuses.yaml")
            {
                if let Some(stem) = path.file_stem().and_then(|v| v.to_str()) {
                    workflow_names.insert(stem.to_string());
                }
            }
        }
    }
    for name in workflow_names {
        out.push(entry(
            &format!("project.{project}.workflow.{name}"),
            &scope,
            workflows.join(format!("{name}.yaml")),
            candidate_root.join(format!("workflows/{name}.yaml")),
            SurfaceFormat::Yaml,
            false,
        ));
    }

    let agents = config_root.join("agents");
    out.push(entry(
        &format!("project.{project}.agents.shared-preamble"),
        &scope,
        agents.join("_shared/preamble.md"),
        candidate_root.join("agents/_shared/preamble.md"),
        SurfaceFormat::Markdown,
        false,
    ));
    let mut agent_names: BTreeSet<String> =
        DEFAULT_AGENTS.iter().map(|a| a.name.to_string()).collect();
    if let Ok(dirs) = fs::read_dir(&agents) {
        for dir in dirs.flatten() {
            if dir.path().is_dir() {
                if let Some(name) = dir.file_name().to_str() {
                    if !name.starts_with(['.', '_']) {
                        agent_names.insert(name.to_string());
                    }
                }
            }
        }
    }
    for agent in agent_names {
        let agent_root = agents.join(&agent);
        let lifecycle_owned = DEFAULT_AGENTS.iter().any(|a| a.name == agent);
        // The manifest is collected so the config-upgrade pass can sniff a
        // deprecated `permissions_mode` when the file is present, but it is not
        // marked lifecycle-owned: a missing agent.yaml is not a lint warning
        // (dispatch treats an absent manifest as an additive fallback), and the
        // sniffer fires only when the file exists.
        out.push(entry(
            &format!("project.{project}.agent.{agent}.manifest"),
            &scope,
            agent_root.join("agent.yaml"),
            candidate_root.join(format!("agents/{agent}/agent.yaml")),
            SurfaceFormat::Yaml,
            false,
        ));
        out.push(entry(
            &format!("project.{project}.agent.{agent}.instructions"),
            &scope,
            agent_root.join("instructions.md"),
            candidate_root.join(format!("agents/{agent}/instructions.md")),
            SurfaceFormat::Markdown,
            lifecycle_owned,
        ));
        out.push(entry(
            &format!("project.{project}.agent.{agent}.settings"),
            &scope,
            agent_root.join("settings.json"),
            candidate_root.join(format!("agents/{agent}/settings.json")),
            SurfaceFormat::Json,
            lifecycle_owned,
        ));
        collect_skill_entries(
            project,
            &scope,
            &agent,
            &agent_root.join("skills"),
            &candidate_root.join(format!("agents/{agent}/skills")),
            out,
        )?;
        if agent == "review" {
            let expected = agent_root.join("skills/load-run-detection/SKILL.md");
            if !out.iter().any(|e| e.canonical_path == expected) {
                out.push(entry(
                    &format!("project.{project}.agent.review.skill.load-run-detection.SKILL"),
                    &scope,
                    expected,
                    candidate_root.join("agents/review/skills/load-run-detection/SKILL.md"),
                    SurfaceFormat::Markdown,
                    true,
                ));
            }
        }
    }

    // Preserve the layout fact in the manifest even though it is derivable
    // from the registration entries. This assertion catches accidental
    // collection drift during development.
    debug_assert_eq!(
        split,
        out.iter()
            .any(|e| e.logical_id == format!("project.{project}.registration.shared"))
    );
    Ok(())
}

fn collect_skill_entries(
    project: &str,
    scope: &str,
    agent: &str,
    root: &Path,
    candidate_root: &Path,
    out: &mut Vec<InventoryEntry>,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let mut pending = vec![(root.to_path_buf(), candidate_root.to_path_buf())];
    while let Some((dir, candidate_dir)) = pending.pop() {
        for item in fs::read_dir(&dir).with_context(|| format!("reading {}", dir.display()))? {
            let item = item?;
            let path = item.path();
            let candidate = candidate_dir.join(item.file_name());
            if path.is_dir() {
                pending.push((path, candidate));
            } else if path.is_file()
                && path.extension().and_then(|extension| extension.to_str()) == Some("md")
            {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let id_suffix = rel
                    .to_string_lossy()
                    .replace(['/', '\\'], ".")
                    .trim_end_matches(".md")
                    .to_string();
                out.push(entry(
                    &format!("project.{project}.agent.{agent}.skill.{id_suffix}"),
                    scope,
                    path,
                    candidate,
                    SurfaceFormat::Markdown,
                    false,
                ));
            }
        }
    }
    Ok(())
}

fn entry(
    logical_id: &str,
    scope: &str,
    canonical_path: impl Into<PathBuf>,
    candidate_path: impl Into<PathBuf>,
    format: SurfaceFormat,
    lifecycle_owned: bool,
) -> InventoryEntry {
    let canonical_path = canonical_path.into();
    InventoryEntry {
        logical_id: logical_id.to_string(),
        scope: scope.to_string(),
        exists: canonical_path.is_file(),
        canonical_path,
        candidate_path: candidate_path.into(),
        format,
        lifecycle_owned,
    }
}

fn yaml_repo(text: &str) -> Option<String> {
    let value: yaml_serde::Value = yaml_serde::from_str(text).ok()?;
    value
        .as_mapping()?
        .get(yaml_serde::Value::String("repo".into()))?
        .as_str()
        .map(str::to_string)
}

fn absolute(path: PathBuf) -> Result<PathBuf> {
    if path.is_absolute() {
        Ok(path)
    } else {
        Ok(std::env::current_dir()?.join(path))
    }
}

fn lint_inventory(
    inventory: &Inventory,
    selected_projects: Option<&[String]>,
    tracker: TrackerLint,
) -> Result<LintReport> {
    let stage = &inventory.staged_dir;
    let mut entries: Vec<&InventoryEntry> = inventory
        .entries
        .iter()
        .filter(|entry| {
            selected_projects.is_none_or(|projects| {
                entry.scope == "global"
                    || entry
                        .scope
                        .strip_prefix("project:")
                        .is_some_and(|p| projects.iter().any(|wanted| wanted == p))
            })
        })
        .collect();
    entries.sort_by(|a, b| a.logical_id.cmp(&b.logical_id));
    let mut diagnostics = Vec::new();
    let mut texts = HashMap::new();
    for entry in &entries {
        let path = checked_candidate(stage, &entry.candidate_path)?;
        match fs::read_to_string(&path) {
            Ok(text) => {
                texts.insert(entry.logical_id.clone(), text);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => diagnostics.push(diag(
                entry,
                Severity::Error,
                "CONFIG_FILE_UNREADABLE",
                format!("could not read candidate: {e}"),
                None,
                Location { line: 1, column: 1 },
            )),
        }
    }

    lint_global(&entries, &texts, &mut diagnostics);
    let project_names: BTreeSet<String> = entries
        .iter()
        .filter_map(|e| e.scope.strip_prefix("project:").map(str::to_string))
        .collect();
    for project in project_names {
        lint_project(&project, &entries, &texts, tracker, &mut diagnostics);
    }
    diagnostics.sort_by(|a, b| {
        (&a.file, a.location.line, a.location.column, &a.code).cmp(&(
            &b.file,
            b.location.line,
            b.location.column,
            &b.code,
        ))
    });
    let count = |severity| diagnostics.iter().filter(|d| d.severity == severity).count();
    let (warnings, errors) = (count(Severity::Warning), count(Severity::Error));
    Ok(LintReport {
        schema_version: INVENTORY_SCHEMA_VERSION,
        shelbi_version: env!("CARGO_PKG_VERSION").to_string(),
        diagnostics,
        warnings,
        errors,
    })
}

fn checked_candidate(stage: &Path, relative: &Path) -> Result<PathBuf> {
    if relative.is_absolute()
        || relative.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
    {
        bail!(
            "unsafe candidate path in staged manifest: {}",
            relative.display()
        );
    }
    Ok(stage.join(relative))
}

fn lint_global(
    entries: &[&InventoryEntry],
    texts: &HashMap<String, String>,
    out: &mut Vec<Diagnostic>,
) {
    if let Some(entry) = find_entry(entries, "global.preferences") {
        if let Some(text) = texts.get(&entry.logical_id) {
            lint_typed_yaml::<UserConfig>(entry, text, out);
            lint_theme_ids(entry, text, out);
            lint_tailscale_tag(entry, text, out);
        }
    }
    if let Some(entry) = find_entry(entries, "global.hub") {
        if let Some(text) = texts.get(&entry.logical_id) {
            lint_typed_yaml::<HubConfig>(entry, text, out);
        }
    }
    if let Some(entry) = find_entry(entries, "global.keybindings") {
        if let Some(text) = texts.get(&entry.logical_id) {
            let projects: Vec<&str> = entries
                .iter()
                .filter_map(|entry| entry.scope.strip_prefix("project:"))
                .collect();
            lint_keybindings(entry, text, &projects, out);
        }
    }
}

/// A client's theme key (`light_theme`, `dark_theme`, or the legacy
/// `theme`) that names no theme Shelbi ships, or a theme of the other mode:
/// a warning, never an error, since the client loads and shows Roadster in
/// that mode (or, for the legacy key, its default) instead.
fn lint_theme_ids(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    use shelbi_app::theme::{catalog, Appearance};
    let Ok(cfg) = yaml_serde::from_str::<UserConfig>(text) else {
        return; // CONFIG_YAML_SYNTAX already says why
    };
    let ids = |mode: Option<Appearance>| -> String {
        let mut ids: Vec<&str> = vec![catalog::ROADSTER_ID];
        ids.extend(catalog::PALETTES.iter().filter(|p| mode.is_none_or(|m| p.mode == m)).map(|p| p.id));
        ids.join(", ")
    };
    for (client, key, id) in shelbi_app::theme::resolve::unknown_ids(&cfg) {
        let (what, instead, mode) = match key {
            "light_theme" => ("a light theme", "Light mode shows Roadster instead", Some(Appearance::Light)),
            "dark_theme" => ("a dark theme", "Dark mode shows Roadster instead", Some(Appearance::Dark)),
            _ => (
                "a theme",
                "It shows its default theme instead (Omarchy's where Omarchy runs, else Roadster). \
                 Prefer `appearance:` with `light_theme:` / `dark_theme:`",
                None,
            ),
        };
        out.push(diag(
            entry,
            Severity::Warning,
            "CONFIG_THEME_UNKNOWN",
            format!("`{}.{key}: {id}` names {what} Shelbi doesn't ship", client.key()),
            Some(format!("{instead}. Name one of: {}.", ids(mode))),
            locate_nested_key(text, client.key(), key),
        ));
    }
}

/// A `tailscale.tag` no Tailscale machine could have: a warning, since it only
/// orders a list. (The block's shape is the typed check's.)
fn lint_tailscale_tag(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    let Ok(cfg) = yaml_serde::from_str::<UserConfig>(text) else {
        return; // CONFIG_YAML_SYNTAX already says why
    };
    let tag = cfg.tailscale.tag();
    let remedy = match shelbi_state::parse_tailscale_tag(tag) {
        Ok(full) if full == tag => return,
        Ok(full) => format!("Write it as Tailscale does: `{full}`."),
        Err(why) => why,
    };
    out.push(diag(
        entry,
        Severity::Warning,
        "CONFIG_TAILSCALE_TAG",
        format!("`tailscale.tag: {tag}` isn't a tag a machine can have, so none is listed first"),
        Some(remedy),
        locate_nested_key(text, "tailscale", "tag"),
    ));
}

/// Where `parent.key` is in a YAML file: the first `key:` indented under the
/// top-level `parent:`, else `parent:` itself, else the top of the file.
fn locate_nested_key(text: &str, parent: &str, key: &str) -> Location {
    let parent_at = locate_key(text, parent);
    let mut inside = false;
    for (line_index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        let indented = line.len() != trimmed.len();
        if !indented && !trimmed.is_empty() && !trimmed.starts_with('#') {
            inside = line_index + 1 == parent_at.line;
            continue;
        }
        if inside
            && indented
            && trimmed
                .strip_prefix(key)
                .is_some_and(|tail| tail.trim_start().starts_with(':'))
        {
            return Location {
                line: line_index + 1,
                column: line.len() - trimmed.len() + 1,
            };
        }
    }
    parent_at
}

fn lint_project(
    project: &str,
    entries: &[&InventoryEntry],
    texts: &HashMap<String, String>,
    tracker: TrackerLint,
    out: &mut Vec<Diagnostic>,
) {
    let global_id = format!("project.{project}.registration");
    let local_id = format!("project.{project}.registration.local");
    let shared_id = format!("project.{project}.registration.shared");
    let registration = if let Some(entry) = find_entry(entries, &global_id) {
        match texts.get(&global_id) {
            Some(text) => {
                lint_unknown_yaml_except::<Project>(entry, text, is_tree_key, out);
                lint_tree_keys(entry, text, out);
                match Project::from_yaml_str(text) {
                    Ok(mut p) => {
                        p.name = project.to_string();
                        if p.config_mode == Some(ConfigMode::InRepo) {
                            out.push(diag(
                                entry,
                                Severity::Error,
                                "PROJECT_LAYOUT_INCONSISTENT",
                                "a flat global registration cannot declare config_mode: in-repo"
                                    .into(),
                                Some(
                                    "Run the project config migration command to create the split layout."
                                        .into(),
                                ),
                                locate_key(text, "config_mode"),
                            ));
                        }
                        lint_releases(entry, text, &p, out);
                        lint_docs(entry, text, &p, out);
                        lint_changelog(entry, text, out);
                        lint_icon(entry, text, &p, out);
                        match p.validate_workspaces() {
                            Ok(()) => Some(p),
                            Err(e) => {
                                out.push(semantic(entry, "PROJECT_REFERENCE_INVALID", e, None));
                                None
                            }
                        }
                    }
                    Err(e) => {
                        push_parse(entry, "PROJECT_INVALID", e, out);
                        None
                    }
                }
            }
            None => {
                out.push(missing(entry, "PROJECT_REGISTRATION_MISSING"));
                None
            }
        }
    } else {
        let local_entry = find_entry(entries, &local_id);
        let shared_entry = find_entry(entries, &shared_id);
        match (
            local_entry,
            shared_entry,
            texts.get(&local_id),
            texts.get(&shared_id),
        ) {
            (Some(local_entry), Some(shared_entry), Some(local), Some(shared)) => {
                lint_split_unknown(local_entry, local, LOCAL_PROJECT_FIELDS, out);
                lint_split_unknown(shared_entry, shared, SHARED_PROJECT_FIELDS, out);
                lint_split_nested_unknown(shared_entry, local_entry, shared, local, out);
                lint_tree_keys(shared_entry, shared, out);
                match Project::from_split_yaml_str(shared, local) {
                    Ok(mut p) => {
                        p.name = project.to_string();
                        if p.config_mode != Some(ConfigMode::InRepo) {
                            out.push(diag(
                                shared_entry,
                                Severity::Error,
                                "PROJECT_LAYOUT_INCONSISTENT",
                                "a split registration must declare config_mode: in-repo in project.yaml"
                                    .into(),
                                Some("Set config_mode: in-repo in the shared project.yaml.".into()),
                                locate_key(shared, "config_mode"),
                            ));
                        }
                        lint_releases(shared_entry, shared, &p, out);
                        lint_docs(shared_entry, shared, &p, out);
                        lint_changelog(shared_entry, shared, out);
                        lint_icon(shared_entry, shared, &p, out);
                        match p.validate_workspaces() {
                            Ok(()) => Some(p),
                            Err(e) => {
                                out.push(semantic(
                                    shared_entry,
                                    "PROJECT_REFERENCE_INVALID",
                                    e,
                                    None,
                                ));
                                None
                            }
                        }
                    }
                    Err(e) => {
                        out.push(semantic(
                            shared_entry,
                            "PROJECT_SPLIT_INCONSISTENT",
                            e,
                            Some(
                                "Keep shared fields in project.yaml and machine-local fields in local.yaml."
                                    .into(),
                            ),
                        ));
                        None
                    }
                }
            }
            (Some(local_entry), _, None, _) => {
                out.push(missing(local_entry, "PROJECT_LOCAL_MISSING"));
                None
            }
            (_, Some(shared_entry), _, None) => {
                out.push(missing(shared_entry, "PROJECT_SHARED_MISSING"));
                None
            }
            _ => None,
        }
    };

    let statuses_id = format!("project.{project}.statuses");
    let statuses = find_entry(entries, &statuses_id).and_then(|entry| {
        texts.get(&statuses_id).and_then(|text| {
            lint_unknown_yaml::<ProjectStatuses>(entry, text, out);
            match ProjectStatuses::from_yaml_str(text) {
                Ok(statuses) => {
                    for warning in statuses.category_warnings() {
                        out.push(diag(
                            entry,
                            Severity::Warning,
                            "STATUSES_CATEGORY_WARNING",
                            warning,
                            None,
                            Location { line: 1, column: 1 },
                        ));
                    }
                    Some(statuses)
                }
                Err(e) => {
                    push_parse(entry, "STATUSES_INVALID", e, out);
                    None
                }
            }
        })
    });

    let available_agents: HashSet<String> = entries
        .iter()
        .filter_map(|e| {
            let prefix = format!("project.{project}.agent.");
            let suffix = e.logical_id.strip_prefix(&prefix)?;
            let name = suffix.strip_suffix(".instructions")?;
            texts.contains_key(&e.logical_id).then(|| name.to_string())
        })
        .collect();
    let mut workflow_names = HashMap::<String, String>::new();
    for entry in entries.iter().filter(|e| {
        e.logical_id
            .starts_with(&format!("project.{project}.workflow."))
    }) {
        let Some(text) = texts.get(&entry.logical_id) else {
            continue;
        };
        lint_unknown_yaml::<Workflow>(entry, text, out);
        if let Ok(inline) = Workflow::inline_identity_fields(text) {
            if !inline.is_empty() {
                out.push(diag(
                    entry,
                    Severity::Error,
                    "WORKFLOW_INLINE_STATUS_IDENTITY",
                    "workflow status entries must keep name/category in workflows/statuses.yaml"
                        .into(),
                    Some("Remove inline name/category fields from this workflow.".into()),
                    Location { line: 1, column: 1 },
                ));
            }
        }
        match Workflow::from_yaml_str_with_diagnostics(text) {
            Ok((workflow, warnings)) => {
                for warning in warnings {
                    out.push(diag(
                        entry,
                        Severity::Warning,
                        "WORKFLOW_DEPRECATED",
                        warning,
                        None,
                        Location { line: 1, column: 1 },
                    ));
                }
                let stem = entry
                    .canonical_path
                    .file_stem()
                    .and_then(|v| v.to_str())
                    .unwrap_or("");
                if workflow.name != stem {
                    out.push(diag(
                        entry,
                        Severity::Warning,
                        "WORKFLOW_NAME_MISMATCH",
                        format!(
                            "workflow declares name `{}` but its file is `{stem}.yaml`",
                            workflow.name
                        ),
                        Some(format!("Rename the file or set name: {stem}.")),
                        Location { line: 1, column: 1 },
                    ));
                }
                if let Some(previous) =
                    workflow_names.insert(workflow.name.clone(), entry.logical_id.clone())
                {
                    out.push(diag(
                        entry,
                        Severity::Error,
                        "WORKFLOW_NAME_DUPLICATE",
                        format!(
                            "workflow name `{}` is also declared by {previous}",
                            workflow.name
                        ),
                        None,
                        Location { line: 1, column: 1 },
                    ));
                }
                if let Some(statuses) = &statuses {
                    match workflow.resolve_against(statuses) {
                        Ok(resolved) => {
                            for status in &resolved.statuses {
                                if let Some(agent) = &status.agent {
                                    if !available_agents.contains(agent) {
                                        out.push(diag(
                                            entry,
                                            Severity::Error,
                                            "WORKFLOW_AGENT_UNKNOWN",
                                            format!(
                                                "workflow status `{}` references unknown agent `{agent}`",
                                                status.id
                                            ),
                                            Some(format!(
                                                "Create agents/{agent}/instructions.md or choose an existing agent."
                                            )),
                                            Location { line: 1, column: 1 },
                                        ));
                                    }
                                }
                            }
                        }
                        Err(e) => out.push(semantic(
                            entry,
                            "WORKFLOW_STATUS_REFERENCE_INVALID",
                            e,
                            None,
                        )),
                    }
                } else {
                    out.push(diag(
                        entry,
                        Severity::Error,
                        "WORKFLOW_STATUSES_MISSING",
                        "workflow cannot be resolved without workflows/statuses.yaml".into(),
                        Some("Restore or create workflows/statuses.yaml.".into()),
                        Location { line: 1, column: 1 },
                    ));
                }
            }
            Err(e) => push_parse(entry, "WORKFLOW_INVALID", e, out),
        }
    }

    if let Some(project_config) = &registration {
        let entry = find_entry(entries, &global_id).or_else(|| find_entry(entries, &shared_id));
        if let Some(entry) = entry {
            let text = texts.get(&entry.logical_id).map(String::as_str).unwrap_or_default();
            let workflows: Vec<String> = workflow_names.keys().cloned().collect();
            lint_board_rules(
                entry,
                text,
                project,
                project_config,
                &workflows,
                statuses.as_ref(),
                tracker,
                out,
            );
        }
    }

    if let Some(project_config) = registration {
        if let Some(default) = project_config.default_workflow {
            let expected = format!("project.{project}.workflow.{default}");
            let legacy_alias_exists = default == "default"
                && texts.contains_key(&format!("project.{project}.workflow.task"));
            if !(texts.contains_key(&expected) || legacy_alias_exists) {
                if let Some(entry) =
                    find_entry(entries, &global_id).or_else(|| find_entry(entries, &shared_id))
                {
                    out.push(diag(
                        entry,
                        Severity::Error,
                        "PROJECT_DEFAULT_WORKFLOW_MISSING",
                        format!("default_workflow `{default}` has no workflow file"),
                        Some(format!(
                            "Create workflows/{default}.yaml or change default_workflow."
                        )),
                        Location { line: 1, column: 1 },
                    ));
                }
            }
        }
    }

    for entry in entries
        .iter()
        .filter(|e| e.scope == format!("project:{project}"))
    {
        let Some(text) = texts.get(&entry.logical_id) else {
            if entry.lifecycle_owned
                && (entry.logical_id.contains(".agent.") || entry.logical_id.contains(".agents."))
            {
                out.push(diag(
                    entry,
                    Severity::Warning,
                    "AGENT_ASSET_MISSING",
                    "lifecycle-owned agent asset is missing".into(),
                    Some("Run `shelbi reload` to restore lifecycle-owned agent assets.".into()),
                    Location { line: 1, column: 1 },
                ));
            }
            continue;
        };
        match entry.format {
            SurfaceFormat::Json => lint_json_surface(entry, text, out),
            SurfaceFormat::Markdown => lint_markdown_surface(entry, text, out),
            SurfaceFormat::Yaml => {}
        }
    }
}

fn lint_typed_yaml<T: DeserializeOwned>(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<Diagnostic>,
) {
    lint_unknown_yaml::<T>(entry, text, out);
    if let Err(e) = yaml_serde::from_str::<T>(text) {
        push_yaml_error(entry, "CONFIG_YAML_SYNTAX", &e, out);
    }
}

fn lint_unknown_yaml<T: DeserializeOwned>(
    entry: &InventoryEntry,
    text: &str,
    out: &mut Vec<Diagnostic>,
) {
    lint_unknown_yaml_except::<T>(entry, text, |_| false, out);
}

/// [`lint_unknown_yaml`], but a field `known` says yes to (by its whole path)
/// is one something other than `T` reads.
fn lint_unknown_yaml_except<T: DeserializeOwned>(
    entry: &InventoryEntry,
    text: &str,
    known: impl Fn(&str) -> bool,
    out: &mut Vec<Diagnostic>,
) {
    let deserializer = yaml_serde::Deserializer::from_str(text);
    let mut unknown = Vec::new();
    let result: std::result::Result<T, _> =
        serde_ignored::deserialize(deserializer, |path| unknown.push(path.to_string()));
    if result.is_err() {
        return;
    }
    for path in unknown.into_iter().filter(|path| !known(path)) {
        let leaf = path.rsplit('.').next().unwrap_or(&path);
        out.push(diag(
            entry,
            Severity::Error,
            "CONFIG_UNKNOWN_FIELD",
            format!("unknown configuration field `{path}`"),
            Some(
                "Remove the field or check the configuration reference for this Shelbi version."
                    .into(),
            ),
            locate_key(text, leaf),
        ));
    }
}

fn lint_split_unknown(
    entry: &InventoryEntry,
    text: &str,
    allowed: &[&str],
    out: &mut Vec<Diagnostic>,
) {
    let Ok(value) = yaml_serde::from_str::<yaml_serde::Value>(text) else {
        return;
    };
    let Some(mapping) = value.as_mapping() else {
        return;
    };
    for key in mapping.keys().filter_map(|v| v.as_str()) {
        // The one key of the shared half's that `local.yaml` may hold too.
        let local_host = key == "git"
            && allowed == LOCAL_PROJECT_FIELDS
            && mapping.get("git").is_some_and(shelbi_core::local_git_host_only);
        if !allowed.contains(&key) && !local_host {
            out.push(diag(
                entry,
                Severity::Error,
                "CONFIG_UNKNOWN_FIELD",
                format!("unknown or misplaced project field `{key}`"),
                Some("Move the field to the correct split half or remove it.".into()),
                locate_key(text, key),
            ));
        }
    }
}

fn lint_split_nested_unknown(
    shared_entry: &InventoryEntry,
    local_entry: &InventoryEntry,
    shared: &str,
    local: &str,
    out: &mut Vec<Diagnostic>,
) {
    let (Ok(shared_value), Ok(local_value)) = (
        yaml_serde::from_str::<yaml_serde::Value>(shared),
        yaml_serde::from_str::<yaml_serde::Value>(local),
    ) else {
        return;
    };
    let (Some(shared_map), Some(local_map)) = (shared_value.as_mapping(), local_value.as_mapping())
    else {
        return;
    };
    let mut merged = shared_map.clone();
    for (key, value) in local_map {
        if !merged.contains_key(key) {
            merged.insert(key.clone(), value.clone());
        }
    }
    let Ok(text) = yaml_serde::to_string(&yaml_serde::Value::Mapping(merged)) else {
        return;
    };
    let deserializer = yaml_serde::Deserializer::from_str(&text);
    let mut unknown = Vec::new();
    let result: std::result::Result<Project, _> =
        serde_ignored::deserialize(deserializer, |path| unknown.push(path.to_string()));
    if result.is_err() {
        return;
    }
    for path in unknown {
        // Top-level unknowns were already diagnosed by `lint_split_unknown`,
        // which can provide the exact source-half location.
        if !path.contains('.') && !path.contains('[') {
            continue;
        }
        let root = path.split(['.', '[']).next().unwrap_or(path.as_str());
        let leaf = path
            .rsplit(['.', '['])
            .next()
            .unwrap_or(path.as_str())
            .trim_end_matches(']');
        let (entry, source) = if LOCAL_PROJECT_FIELDS.contains(&root) {
            (local_entry, local)
        } else {
            (shared_entry, shared)
        };
        out.push(diag(
            entry,
            Severity::Error,
            "CONFIG_UNKNOWN_FIELD",
            format!("unknown configuration field `{path}`"),
            Some(
                "Remove the field or check the configuration reference for this Shelbi version."
                    .into(),
            ),
            locate_key(source, leaf),
        ));
    }
}

fn lint_keybindings(
    entry: &InventoryEntry,
    text: &str,
    projects: &[&str],
    out: &mut Vec<Diagnostic>,
) {
    let value: yaml_serde::Value = match yaml_serde::from_str(text) {
        Ok(value) => value,
        Err(e) => {
            push_yaml_error(entry, "KEYBINDINGS_YAML_SYNTAX", &e, out);
            return;
        }
    };
    let Some(root) = value.as_mapping() else {
        out.push(diag(
            entry,
            Severity::Error,
            "KEYBINDINGS_INVALID",
            "keys.yaml must be a mapping".into(),
            None,
            Location { line: 1, column: 1 },
        ));
        return;
    };
    for key in root.keys().filter_map(|v| v.as_str()) {
        if !["defaults", "projects"].contains(&key) {
            out.push(diag(
                entry,
                Severity::Error,
                "CONFIG_UNKNOWN_FIELD",
                format!("unknown keybindings field `{key}`"),
                None,
                locate_key(text, key),
            ));
        }
    }
    let mut seen = HashSet::new();
    for project in std::iter::once(None).chain(projects.iter().map(|name| Some(*name))) {
        let (_, diagnostics) = validate_keymaps_yaml(text, project);
        for diagnostic in diagnostics {
            let (severity, code, message, location) = match diagnostic {
                KeymapDiagnostic::Error {
                    kind,
                    message,
                    location,
                } => (
                    Severity::Error,
                    match kind {
                        KeymapErrorKind::ParseError => "KEYBINDINGS_PARSE_ERROR",
                        KeymapErrorKind::UnknownAction => "KEYBINDINGS_UNKNOWN_ACTION",
                        KeymapErrorKind::UnknownChord => "KEYBINDINGS_UNKNOWN_CHORD",
                        KeymapErrorKind::Collision => "KEYBINDINGS_COLLISION",
                    },
                    message,
                    location,
                ),
                KeymapDiagnostic::Warning {
                    kind,
                    message,
                    location,
                } => (
                    Severity::Warning,
                    match kind {
                        KeymapWarningKind::ReservedChordRebind => {
                            "KEYBINDINGS_RESERVED_CHORD_REBOUND"
                        }
                        KeymapWarningKind::LegacyZenToggleField => "KEYBINDINGS_LEGACY_ZEN_TOGGLE",
                        KeymapWarningKind::LegacyZenToggleMigrated => {
                            "KEYBINDINGS_LEGACY_ZEN_MIGRATED"
                        }
                        KeymapWarningKind::ShadowedByGlobal => "KEYBINDINGS_SHADOWED_BY_GLOBAL",
                    },
                    message,
                    location,
                ),
            };
            let key = (code, message.clone(), location.clone());
            if !seen.insert(key) {
                continue;
            }
            let location = location
                .as_deref()
                .and_then(|path| path.rsplit('.').next())
                .map(|key| locate_key(text, key))
                .unwrap_or(Location { line: 1, column: 1 });
            out.push(diag(entry, severity, code, message, None, location));
        }
    }
}

fn lint_json_surface(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    let is_settings_template = entry.logical_id.ends_with("workspace-settings-template")
        || entry.logical_id.ends_with(".settings");
    let rendered = if is_settings_template {
        if text.contains("{{worker_") {
            out.push(diag(
                entry,
                Severity::Error,
                "TEMPLATE_LEGACY_PLACEHOLDER",
                "workspace settings template contains an unsupported `{{worker_*}}` placeholder"
                    .into(),
                Some("Run `shelbi reload` to refresh the lifecycle-owned template.".into()),
                Location { line: 1, column: 1 },
            ));
        }
        let rendered = text.replace("{{workspace_permissions_mode}}", "default");
        if rendered.contains("{{") {
            out.push(diag(
                entry,
                Severity::Error,
                "TEMPLATE_UNKNOWN_PLACEHOLDER",
                "settings template contains an unsupported or unclosed placeholder".into(),
                Some("Use only the supported `{{workspace_permissions_mode}}` placeholder.".into()),
                Location { line: 1, column: 1 },
            ));
        }
        rendered
    } else {
        text.to_string()
    };
    match serde_json::from_str::<serde_json::Value>(&rendered) {
        Ok(value) if value.is_object() => {}
        Ok(_) => out.push(diag(
            entry,
            Severity::Error,
            "CONFIG_JSON_CONTRACT",
            "settings JSON must be an object at the top level".into(),
            None,
            Location { line: 1, column: 1 },
        )),
        Err(e) => out.push(diag(
            entry,
            Severity::Error,
            "CONFIG_JSON_SYNTAX",
            e.to_string(),
            None,
            Location {
                line: e.line(),
                column: e.column(),
            },
        )),
    }
}

fn lint_markdown_surface(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    if text.trim().is_empty() {
        out.push(diag(
            entry,
            Severity::Error,
            "MARKDOWN_EMPTY",
            "Markdown configuration must not be empty".into(),
            None,
            Location { line: 1, column: 1 },
        ));
        return;
    }
    if entry.logical_id.ends_with(".zenmode") && text.lines().next().unwrap_or("").trim().is_empty()
    {
        out.push(diag(
            entry,
            Severity::Error,
            "ZENMODE_SUMMARY_MISSING",
            "zenmode.md must begin with a non-empty one-line summary".into(),
            Some(
                "Put the heartbeat summary on the first line; the remaining prose is free-form."
                    .into(),
            ),
            Location { line: 1, column: 1 },
        ));
    }
}

fn find_entry<'a>(entries: &'a [&InventoryEntry], logical_id: &str) -> Option<&'a InventoryEntry> {
    entries
        .iter()
        .copied()
        .find(|entry| entry.logical_id == logical_id)
}

/// The board-rule findings for a project (`Plans/tracker-matching-rules.md`
/// §4.5), from [`super::tracker_rules::lint_findings`]: the codes that need
/// nothing from the tracker, and the name checks against it.
#[allow(clippy::too_many_arguments)]
fn lint_board_rules(
    entry: &InventoryEntry,
    text: &str,
    project: &str,
    config: &Project,
    workflows: &[String],
    statuses: Option<&ProjectStatuses>,
    tracker: TrackerLint,
    out: &mut Vec<Diagnostic>,
) {
    use shelbi_core::matching::DiagnosticLevel;
    let findings = super::tracker_rules::lint_findings(
        project,
        config,
        Some(workflows),
        statuses,
        tracker == TrackerLint::Offline,
    );
    for finding in findings {
        let severity = match finding.level {
            DiagnosticLevel::Error => Severity::Error,
            DiagnosticLevel::Warning => Severity::Warning,
            DiagnosticLevel::Hint => Severity::Note,
        };
        // A hint is about the older Linear filters, not a rule.
        let key = if finding.level == DiagnosticLevel::Hint { "linear" } else { "rules" };
        let location = finding
            .rule
            .as_deref()
            .and_then(|rule| locate_rule(text, rule))
            .unwrap_or_else(|| locate_key(text, key));
        out.push(diag(entry, severity, finding.code, finding.message, None, location));
    }
}

/// The `- name: <rule>` line of a board rule, when the file has one.
fn locate_rule(text: &str, rule: &str) -> Option<Location> {
    text.lines().enumerate().find_map(|(i, line)| {
        let trimmed = line.trim_start();
        let rest = trimmed.strip_prefix("- ").unwrap_or(trimmed).trim_start();
        let value = rest.strip_prefix("name:")?.trim();
        let value = value.split(" #").next().unwrap_or(value).trim();
        let value = value.trim_matches(|c| c == '"' || c == '\'');
        value.eq_ignore_ascii_case(rule.trim()).then(|| Location {
            line: i + 1,
            column: line.len() - trimmed.len() + 1,
        })
    })
}

pub(crate) fn locate_key(text: &str, key: &str) -> Location {
    for (line_index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with(key)
            && trimmed
                .get(key.len()..)
                .is_some_and(|tail| tail.trim_start().starts_with(':'))
        {
            return Location {
                line: line_index + 1,
                column: line.len() - trimmed.len() + 1,
            };
        }
    }
    Location { line: 1, column: 1 }
}

/// [`locate_key`] for a key at the top of the file, passing over a nested key
/// of the same name.
fn locate_top_level_key(text: &str, key: &str) -> Location {
    text.lines()
        .position(|line| line.strip_prefix(key).is_some_and(|tail| tail.trim_start().starts_with(':')))
        .map_or_else(|| locate_key(text, key), |line| Location { line: line + 1, column: 1 })
}

/// Where item `index` of the top-level list `key` is, however the list is
/// written. The YAML parser says: it is made to refuse that item, and its
/// error carries the item's place.
fn locate_list_item(text: &str, key: &str, index: usize) -> Option<Location> {
    use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
    use std::fmt;

    /// The file: every key but `key` is passed over.
    struct File<'a>(&'a str, usize);
    /// The list: the items before the one wanted are passed over.
    struct List(usize);
    /// The item wanted. It takes no kind of value, so any is refused.
    struct Refuse;

    impl<'de> DeserializeSeed<'de> for File<'_> {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
            d.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for File<'_> {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a mapping")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<(), A::Error> {
            while let Some(name) = map.next_key::<yaml_serde::Value>()? {
                if name.as_str() == Some(self.0) {
                    map.next_value_seed(List(self.1))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(())
        }
    }
    impl<'de> DeserializeSeed<'de> for List {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
            d.deserialize_seq(self)
        }
    }
    impl<'de> Visitor<'de> for List {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a list")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<(), A::Error> {
            for _ in 0..self.0 {
                seq.next_element::<IgnoredAny>()?;
            }
            seq.next_element_seed(Refuse).map(|_| ())
        }
    }
    impl<'de> DeserializeSeed<'de> for Refuse {
        type Value = ();
        fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<(), D::Error> {
            d.deserialize_any(self)
        }
    }
    impl Visitor<'_> for Refuse {
        type Value = ();
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("nothing")
        }
    }

    let refused = File(key, index).deserialize(yaml_serde::Deserializer::from_str(text)).err()?;
    let at = refused.location()?;
    Some(Location { line: at.line(), column: at.column() })
}

fn push_yaml_error(
    entry: &InventoryEntry,
    code: &str,
    error: &yaml_serde::Error,
    out: &mut Vec<Diagnostic>,
) {
    let location = error
        .location()
        .map(|location| Location {
            line: location.line(),
            column: location.column(),
        })
        .unwrap_or(Location { line: 1, column: 1 });
    out.push(diag(
        entry,
        Severity::Error,
        code,
        error.to_string(),
        None,
        location,
    ));
}

fn push_parse(
    entry: &InventoryEntry,
    code: &str,
    error: impl std::fmt::Display,
    out: &mut Vec<Diagnostic>,
) {
    out.push(semantic(entry, code, error, None));
}

/// A malformed `releases:` block (a bad tag glob, an unknown label
/// placeholder). It never fails the project's load, so the Changelog page
/// still renders (and says so over its entries); lint is where it fails.
fn lint_releases(entry: &InventoryEntry, text: &str, project: &Project, out: &mut Vec<Diagnostic>) {
    let Some(releases) = &project.releases else {
        return;
    };
    if let Err(e) = releases.validate() {
        out.push(diag(
            entry,
            Severity::Error,
            "PROJECT_RELEASES_INVALID",
            e.to_string(),
            Some(
                "Set releases.tags to a git tag glob such as \"v*.*.*\", and use only {tag} and {version} in releases.label."
                    .into(),
            ),
            locate_key(text, "releases"),
        ));
    }
}

/// A `docs:` block whose branch git won't take or whose path leaves the
/// repo. Like `releases:`, it never fails the project's load; the hub won't
/// set such docs up, and lint says why.
fn lint_docs(entry: &InventoryEntry, text: &str, project: &Project, out: &mut Vec<Diagnostic>) {
    let Some(docs) = &project.docs else {
        return;
    };
    if let Err(e) = docs.validate() {
        out.push(diag(
            entry,
            Severity::Error,
            "PROJECT_DOCS_INVALID",
            e.to_string(),
            Some(
                "Set docs.branch to a branch name git takes (docs/planning by default) and docs.path to a folder inside the repo, relative to its root (docs by default)."
                    .into(),
            ),
            locate_key(text, "docs"),
        ));
    }
}

/// Whether `path` is a top-level project key read off the YAML tree rather
/// than into [`Project`]. [`lint_tree_keys`] checks its value.
fn is_tree_key(path: &str) -> bool {
    ProjectTreeKey::parse(path).is_some()
}

/// The values of the project keys that aren't [`Project`] fields. The match
/// has no wildcard arm, so a new key can't go without a check.
fn lint_tree_keys(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    let Ok(tree) = yaml_serde::from_str::<yaml_serde::Value>(text) else {
        return; // the parse into `Project` says why
    };
    for key in ProjectTreeKey::ALL {
        let Some(value) = key.get(&tree) else {
            continue;
        };
        match key {
            ProjectTreeKey::Nav => {
                lint_nav_list(entry, text, key, value, "the sidebar shows its default views", out)
            }
            ProjectTreeKey::NavOrder => {
                lint_nav_list(entry, text, key, value, "the sidebar keeps its usual order", out)
            }
        }
    }
}

/// A `nav:` or `nav_order:` that isn't a list (an error: the whole setting is
/// ignored, and `instead` happens), or a name in it that is no view's (a
/// warning: a newer Shelbi may have written it, and only it is skipped).
fn lint_nav_list(
    entry: &InventoryEntry,
    text: &str,
    key: ProjectTreeKey,
    value: &yaml_serde::Value,
    instead: &str,
    out: &mut Vec<Diagnostic>,
) {
    let key = key.as_str();
    let views = NavView::ALL.map(NavView::as_str).join(", ");
    let Some(list) = value.as_sequence() else {
        out.push(diag(
            entry,
            Severity::Error,
            "PROJECT_NAV_INVALID",
            format!("`{key}:` isn't a list of views, so {instead}"),
            Some(format!(
                "Write it as a list, such as `{key}: [orchestrator, issues]`, or remove it. The views are: {views}."
            )),
            locate_top_level_key(text, key),
        ));
        return;
    };
    for (index, item) in list.iter().enumerate() {
        let message = match item.as_str() {
            Some(name) if NavView::parse(name).is_some() => continue,
            Some(name) => format!("`{key}:` lists `{name}`, which isn't a view this Shelbi has, so it's skipped"),
            None => format!("`{key}:` lists something that isn't a view's name, so it's skipped"),
        };
        out.push(diag(
            entry,
            Severity::Warning,
            "PROJECT_NAV_VIEW_UNKNOWN",
            message,
            Some(format!("Use one of these views, or take it out of the list: {views}.")),
            locate_list_item(text, key, index).unwrap_or_else(|| locate_top_level_key(text, key)),
        ));
    }
}

/// A `changelog:` block that doesn't parse (an unknown `source:`), or whose
/// branch git won't take or whose path leaves the repo. It never fails the
/// project's load (a block that doesn't parse reads as none); setting the
/// changelog up refuses it, and lint says why.
fn lint_changelog(entry: &InventoryEntry, text: &str, out: &mut Vec<Diagnostic>) {
    let Ok(tree) = yaml_serde::from_str::<yaml_serde::Value>(text) else {
        return;
    };
    let Some(block) = tree.get("changelog").filter(|v| !v.is_null()) else {
        return;
    };
    let message = match yaml_serde::from_value::<shelbi_core::ChangelogConfig>(block.clone()) {
        Ok(cfg) => match cfg.validate() {
            Ok(()) => return,
            Err(e) => e.to_string(),
        },
        Err(e) => format!("changelog: {e}"),
    };
    out.push(diag(
        entry,
        Severity::Error,
        "PROJECT_CHANGELOG_INVALID",
        message,
        Some(
            "Set changelog.source to branch, folder or state, changelog.branch to a branch name git takes (docs/changelog by default) and changelog.path to a folder inside the repo, relative to its root (changelog by default)."
                .into(),
        ),
        locate_key(text, "changelog"),
    ));
}

/// The project's `icon:` block: an error when it isn't one, and a warning for
/// each of its files that's missing or can't be an icon, where the project has
/// a folder on this machine to look in.
fn lint_icon(entry: &InventoryEntry, text: &str, project: &Project, out: &mut Vec<Diagnostic>) {
    use shelbi_core::IconSetting;
    let Ok(tree) = yaml_serde::from_str::<yaml_serde::Value>(text) else {
        return;
    };
    let Some(block) = tree.get("icon").filter(|v| !v.is_null()) else {
        return;
    };
    let at = locate_top_level_key(text, "icon");
    let icon = match yaml_serde::from_value::<IconSetting>(block.clone()) {
        Ok(IconSetting::Icon(icon)) => icon,
        Ok(IconSetting::Removed) => return,
        Err(_) => {
            out.push(diag(
                entry,
                Severity::Error,
                "PROJECT_ICON_INVALID",
                format!("icon: {}", shelbi_core::icon::EXPECTED),
                Some("Set it with `shelbi project icon set <path>`, or take it away with `shelbi project icon clear`.".into()),
                at,
            ));
            return;
        }
    };
    let Ok(folder) = shelbi_app::project_icon::folder(project) else {
        return;
    };
    for (key, path) in [("light", Some(&icon.light)), ("dark", icon.dark.as_ref())] {
        let Some(path) = path else { continue };
        let Err(why) = shelbi_app::project_icon::check(&folder, path) else { continue };
        // Its own line in the block, when it has one.
        let line = text.lines().enumerate().skip(at.line).take_while(|(_, l)| l.starts_with([' ', '\t', '#']) || l.is_empty());
        let own = line
            .filter_map(|(n, l)| Some((n, l, l.trim_start().strip_prefix(key)?)))
            .find(|(_, _, tail)| tail.trim_start().starts_with(':'))
            .map(|(n, l, _)| Location { line: n + 1, column: l.len() - l.trim_start().len() + 1 });
        out.push(diag(
            entry,
            Severity::Warning,
            "PROJECT_ICON_UNUSABLE",
            format!("icon `{path}`: {why}"),
            Some(format!(
                "Use a {} file in the project's folder, with its path relative to that folder. Until then the desktop app shows the project without an icon.",
                shelbi_app::project_icon::FORMATS
            )),
            own.unwrap_or(at),
        ));
    }
}

fn semantic(
    entry: &InventoryEntry,
    code: &str,
    error: impl std::fmt::Display,
    remediation: Option<String>,
) -> Diagnostic {
    diag(
        entry,
        Severity::Error,
        code,
        error.to_string(),
        remediation,
        Location { line: 1, column: 1 },
    )
}

fn missing(entry: &InventoryEntry, code: &str) -> Diagnostic {
    diag(
        entry,
        Severity::Error,
        code,
        "required configuration file is missing from the candidate".into(),
        None,
        Location { line: 1, column: 1 },
    )
}

fn diag(
    entry: &InventoryEntry,
    severity: Severity,
    code: &str,
    message: String,
    remediation: Option<String>,
    location: Location,
) -> Diagnostic {
    Diagnostic {
        logical_id: entry.logical_id.clone(),
        file: entry.canonical_path.clone(),
        location,
        severity,
        code: code.to_string(),
        message,
        remediation,
    }
}

pub fn render_human(report: &LintReport) -> String {
    let mut out = String::new();
    for diagnostic in &report.diagnostics {
        let severity = match diagnostic.severity {
            Severity::Note => "note",
            Severity::Warning => "warning",
            Severity::Error => "error",
        };
        out.push_str(&format!(
            "{}:{}:{}: {severity}[{}] {} ({})\n",
            diagnostic.file.display(),
            diagnostic.location.line,
            diagnostic.location.column,
            diagnostic.code,
            diagnostic.message,
            diagnostic.logical_id,
        ));
        if let Some(remediation) = &diagnostic.remediation {
            out.push_str(&format!("  help: {remediation}\n"));
        }
    }
    if report.is_clean() {
        out.push_str("configuration valid: 0 warnings, 0 errors\n");
    } else {
        out.push_str(&format!(
            "{} warnings, {} errors\n",
            report.warnings, report.errors
        ));
    }
    out
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_board_rule_finding_points_at_its_name_line() {
        let text = concat!(
            "issue_tracker:\n  github:\n    rules:\n",
            "      - name: My work\n        match: { assignee: me }\n",
            "      - name: \"Private\" # hidden\n        exclude: true\n",
        );
        assert_eq!(locate_rule(text, "my work"), Some(Location { line: 4, column: 7 }));
        assert_eq!(locate_rule(text, "Private"), Some(Location { line: 6, column: 7 }));
        assert_eq!(locate_rule(text, "Nope"), None);
    }

    use super::*;

    fn fake_entry(id: &str, format: SurfaceFormat) -> InventoryEntry {
        InventoryEntry {
            logical_id: id.into(),
            scope: "global".into(),
            canonical_path: PathBuf::from("/tmp/config"),
            candidate_path: PathBuf::from("config"),
            format,
            exists: true,
            lifecycle_owned: false,
        }
    }

    #[test]
    fn unknown_user_config_field_is_stable_diagnostic() {
        let entry = fake_entry("global.preferences", SurfaceFormat::Yaml);
        let mut diagnostics = Vec::new();
        lint_typed_yaml::<UserConfig>(&entry, "editor: vim\nmystery: true\n", &mut diagnostics);
        assert!(diagnostics.iter().any(|d| d.code == "CONFIG_UNKNOWN_FIELD"));
    }

    #[test]
    fn theme_is_a_known_user_config_field_with_checked_values() {
        let entry = fake_entry("global.preferences", SurfaceFormat::Yaml);
        for value in ["auto", "dark", "light"] {
            let mut diagnostics = Vec::new();
            lint_typed_yaml::<UserConfig>(&entry, &format!("theme: {value}\n"), &mut diagnostics);
            assert!(diagnostics.is_empty(), "theme: {value}: {diagnostics:?}");
        }
        let mut diagnostics = Vec::new();
        lint_typed_yaml::<UserConfig>(&entry, "theme: purple\n", &mut diagnostics);
        assert!(diagnostics.iter().any(|d| d.code == "CONFIG_YAML_SYNTAX"));
    }

    #[test]
    fn an_unknown_theme_id_is_a_warning_at_its_key() {
        let entry = fake_entry("global.preferences", SurfaceFormat::Yaml);
        let text = "theme: dark\ntui:\n  appearance: dark\n  theme: ristretto\ndesktop:\n  theme: nord\n";
        let mut diagnostics = Vec::new();
        lint_typed_yaml::<UserConfig>(&entry, text, &mut diagnostics);
        lint_theme_ids(&entry, text, &mut diagnostics);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let d = &diagnostics[0];
        assert_eq!((d.code.as_str(), d.severity), ("CONFIG_THEME_UNKNOWN", Severity::Warning));
        assert!(d.message.contains("tui.theme: ristretto"), "{}", d.message);
        assert_eq!((d.location.line, d.location.column), (4, 3));
        assert!(d.remediation.as_deref().unwrap().contains("tokyo-night"));

        // A dark theme in light mode's slot, at its own key.
        let text = "desktop:\n  appearance: light\n  light_theme: nord\n  dark_theme: nord\n";
        let mut diagnostics = Vec::new();
        lint_theme_ids(&entry, text, &mut diagnostics);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let d = &diagnostics[0];
        assert!(d.message.contains("desktop.light_theme: nord") && d.message.contains("a light theme"), "{}", d.message);
        assert_eq!(d.location.line, 3);
        let remedy = d.remediation.as_deref().unwrap();
        assert!(remedy.contains("white") && !remedy.contains("tokyo-night"), "light ids only: {remedy}");

        for fine in [
            "tui:\n  theme: roadster\n",
            "desktop:\n  theme: omarchy\n",
            "theme: auto\n",
            "tui:\n  appearance: omarchy\n  light_theme: white\n  dark_theme: roadster\n",
            "",
        ] {
            let mut diagnostics = Vec::new();
            lint_theme_ids(&entry, fine, &mut diagnostics);
            assert!(diagnostics.is_empty(), "{fine:?}: {diagnostics:?}");
        }
        // The client keys are known fields with lenient values: no other finding.
        let mut diagnostics = Vec::new();
        lint_typed_yaml::<UserConfig>(&entry, "desktop:\n  theme: 7\n  appearance: purple\n", &mut diagnostics);
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
    }

    #[test]
    fn the_tailscale_block_is_checked() {
        let entry = fake_entry("global.preferences", SurfaceFormat::Yaml);
        let lint = |text: &str| {
            let mut diagnostics = Vec::new();
            lint_typed_yaml::<UserConfig>(&entry, text, &mut diagnostics);
            lint_tailscale_tag(&entry, text, &mut diagnostics);
            diagnostics
        };
        for fine in [
            "",
            "tailscale:\n  enabled: false\n  ssh: true\n  tag: tag:my-devices\ntools:\n  tailscale: /opt/ts/tailscale\n",
        ] {
            assert!(lint(fine).is_empty(), "{fine:?}: {:?}", lint(fine));
        }
        for (tag, remedy) in [("my-devices", "`tag:my-devices`"), ("'tag:my devices'", "letters, numbers and dashes")] {
            let found = lint(&format!("editor: vim\ntailscale:\n  enabled: false\n  tag: {tag}\n"));
            assert_eq!(found.len(), 1, "{found:?}");
            assert_eq!((found[0].code.as_str(), found[0].severity), ("CONFIG_TAILSCALE_TAG", Severity::Warning));
            assert_eq!((found[0].location.line, found[0].location.column), (4, 3));
            assert!(found[0].remediation.as_deref().unwrap().contains(remedy), "{found:?}");
        }
        let unknown = lint("tailscale:\n  enable: false\n");
        assert!(unknown.iter().any(|d| d.code == "CONFIG_UNKNOWN_FIELD"), "{unknown:?}");
        let wrong = lint("tailscale:\n  enabled: sometimes\n");
        assert!(wrong.iter().any(|d| d.code == "CONFIG_YAML_SYNTAX"), "{wrong:?}");
    }

    const PROJECT: &str = "name: Demo\nrepo: /tmp/demo\nmachines:\n  - { name: hub, kind: local, work_dir: /tmp }\n\
                           orchestrator: { runner: claude }\nagent_runners:\n  claude: { command: claude, flags: [] }\n";

    /// Every finding of a flat project file, `PROJECT` followed by `more`,
    /// with its line counted from the first of `more`.
    fn lint_flat_project(more: &str) -> Vec<Diagnostic> {
        let entry = fake_entry("project.demo.registration", SurfaceFormat::Yaml);
        let text = format!("{PROJECT}{more}");
        let texts = HashMap::from([(entry.logical_id.clone(), text)]);
        let mut out = Vec::new();
        lint_project("demo", &[&entry], &texts, TrackerLint::Offline, &mut out);
        for d in &mut out {
            d.location.line = d.location.line.saturating_sub(PROJECT.lines().count());
        }
        out
    }

    #[test]
    fn the_icon_is_known_and_a_file_that_cant_be_one_is_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.svg"), "<svg/>").unwrap();
        std::fs::write(dir.path().join("notes.png"), "hello").unwrap();
        // The project's folder is this one: a second `machines:` would be a
        // duplicate key, so the text's own is replaced.
        let lint = |icon: &str| {
            let entry = fake_entry("project.demo.registration", SurfaceFormat::Yaml);
            let mut tree: yaml_serde::Value = yaml_serde::from_str(PROJECT).unwrap();
            tree["machines"][0]["work_dir"] = dir.path().to_str().unwrap().into();
            let project = yaml_serde::to_string(&tree).unwrap();
            let above = project.lines().count();
            let texts = HashMap::from([(entry.logical_id.clone(), format!("{project}{icon}"))]);
            let mut out = Vec::new();
            lint_project("demo", &[&entry], &texts, TrackerLint::Offline, &mut out);
            out.retain(|d| d.code != "WORKFLOWS_MISSING");
            for d in &mut out {
                d.location.line = d.location.line.saturating_sub(above);
            }
            out
        };
        let clean = lint("");
        for good in ["icon: a.svg\n", "icon: none\n", "icon:\n  light: a.svg\n  dark: a.svg\n", "icon:\n"] {
            assert_eq!(places(&lint(good)), places(&clean), "{good}");
        }
        let new = |icon: &str| {
            let mut found = lint(icon);
            found.retain(|d| d.code.starts_with("PROJECT_ICON") || d.code.contains("UNKNOWN"));
            found
        };
        assert_eq!(places(&new("icon: gone.svg\n")), [("PROJECT_ICON_UNUSABLE", Severity::Warning, 1, 1)]);
        let both = new("icon:\n  light: ../a.svg\n  dark: notes.png\n");
        assert_eq!(
            places(&both),
            [("PROJECT_ICON_UNUSABLE", Severity::Warning, 2, 3), ("PROJECT_ICON_UNUSABLE", Severity::Warning, 3, 3)]
        );
        assert!(both[0].message.contains("outside the project") && both[1].message.contains("PNG, SVG, JPEG or ICO"));
        assert_eq!(places(&new("icon:\n  dark: a.svg\n")), [("PROJECT_ICON_INVALID", Severity::Error, 1, 1)]);
    }

    fn places(found: &[Diagnostic]) -> Vec<(&str, Severity, usize, usize)> {
        found.iter().map(|d| (d.code.as_str(), d.severity, d.location.line, d.location.column)).collect()
    }

    /// A value Shelbi writes for `key`, and one it can't use. A new key is a
    /// compile error here until it has both.
    fn tree_key_values(key: ProjectTreeKey) -> (&'static str, &'static str) {
        match key {
            ProjectTreeKey::Nav => ("[orchestrator, jobs]", "issues"),
            ProjectTreeKey::NavOrder => ("[changelog, orchestrator, issues, docs, jobs]", "{ issues: 1 }"),
        }
    }

    #[test]
    fn every_key_read_off_the_tree_is_known_and_its_value_is_checked() {
        for key in ProjectTreeKey::ALL {
            let (fine, wrong) = tree_key_values(key);
            let name = key.as_str();
            for text in [format!("{name}: {fine}\n"), format!("{name}:\n")] {
                let found = lint_flat_project(&text);
                assert!(found.is_empty(), "{text}: {found:?}");
            }
            let found = lint_flat_project(&format!("{name}: {wrong}\n"));
            assert_eq!(found.len(), 1, "{name}: {found:?}");
            assert_ne!(found[0].code, "CONFIG_UNKNOWN_FIELD");
            assert_eq!(found[0].location.line, 1);
            assert!(found[0].message.contains(&format!("`{name}:`")), "{found:?}");
        }
    }

    #[test]
    fn a_nav_that_is_not_a_list_is_an_error_on_its_line() {
        // A nested key of the same name first: the finding isn't on it.
        let found = lint_flat_project("git:\n  nav_order: 1\nnav: issues\nnav_order: 3\n");
        let [nested, nav, order] = &found[..] else {
            panic!("{found:?}");
        };
        assert!(nested.message.contains("`git.nav_order`"), "only the top-level key is known: {nested:?}");
        assert_eq!(nested.code, "CONFIG_UNKNOWN_FIELD");
        assert_eq!((nav.code.as_str(), nav.severity, nav.location.line), ("PROJECT_NAV_INVALID", Severity::Error, 3));
        assert_eq!(nav.message, "`nav:` isn't a list of views, so the sidebar shows its default views");
        assert!(nav.remediation.as_deref().unwrap().contains("orchestrator, issues, docs, changelog, jobs"));
        assert_eq!((order.code.as_str(), order.location.line), ("PROJECT_NAV_INVALID", 4));
        assert_eq!(order.message, "`nav_order:` isn't a list of views, so the sidebar keeps its usual order");
    }

    #[test]
    fn an_unknown_nav_view_is_a_warning_at_its_place_in_the_list() {
        let unknown = |line, column| ("PROJECT_NAV_VIEW_UNKNOWN", Severity::Warning, line, column);
        // As Settings writes a list, with a quoted name and a comment that
        // names the view first.
        let found = lint_flat_project("nav:\n# not boards\n- issues\n- docs # boards\n- 'boards'\nnav_order: []\n");
        assert_eq!(places(&found), [unknown(5, 3)], "{found:?}");
        assert_eq!(found[0].message, "`nav:` lists `boards`, which isn't a view this Shelbi has, so it's skipped");
        // On one line, and over several; each is its own finding.
        let found = lint_flat_project("nav: [issues, Issues]\nnav_order: [docs,\n  documents,\n  7]\n");
        assert_eq!(places(&found), [unknown(1, 15), unknown(3, 3), unknown(4, 3)], "{found:?}");
        assert_eq!(found[2].message, "`nav_order:` lists something that isn't a view's name, so it's skipped");
    }

    #[test]
    fn a_field_nothing_reads_is_still_an_error_beside_the_nav() {
        let found = lint_flat_project("nav: [issues]\nnavs: [issues]\n");
        assert_eq!(places(&found), [("CONFIG_UNKNOWN_FIELD", Severity::Error, 2, 1)], "{found:?}");
        assert!(found[0].message.contains("`navs`"), "{found:?}");
    }

    #[test]
    fn keybinding_collision_is_an_error() {
        let entry = fake_entry("global.keybindings", SurfaceFormat::Yaml);
        let mut diagnostics = Vec::new();
        lint_keybindings(
            &entry,
            "defaults:\n  sidebar:\n    nav_up: k\n    nav_down: k\n",
            &[],
            &mut diagnostics,
        );
        assert!(diagnostics
            .iter()
            .any(|d| d.code == "KEYBINDINGS_COLLISION"));
    }

    #[test]
    fn candidate_paths_cannot_escape_stage() {
        assert!(checked_candidate(Path::new("/tmp/stage"), Path::new("../live")).is_err());
    }
}
