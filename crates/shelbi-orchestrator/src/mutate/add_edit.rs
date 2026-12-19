//! `add` and `edit`, ported from `shelbi-cli`'s `commands/issue.rs`.
//!
//! The client resolves everything that needs its own filesystem/stdin/`$EDITOR`
//! — reading piped stdin or `--body-file`, choosing the single body source, and
//! launching `$EDITOR` for a flagless `edit` — and hands the already-resolved
//! text to [`AddSpec`]/[`EditSpec`]. Everything else (id generation, body
//! composition, substitutions, field validation, the store write, and the wake
//! event) lives here, so the daemon and the in-process path behave identically.

use std::collections::BTreeMap;
use std::str::FromStr;

use shelbi_core::{
    validate_branch, validate_task_id, validate_workflow_name, Column, Issue, StatusCategory,
    Workflow, MAX_TASK_ID_LEN,
};
use shelbi_proto::control::{AddSpec, EditSpec, SubOp};

use super::{issue_store, load_issue, MutateError, OutputSink, Recheck};

/// The `reason=` on an add's creation event when the request names none: the
/// CLI's `shelbi issue add` (the desktop app and the TUI send `user:app:add`).
const CLI_ADD_REASON: &str = "user:cli:add";

/// Create a new issue. Returns the created id (for the change notification).
pub(crate) fn add(
    project: &str,
    spec: &AddSpec,
    sink: &mut dyn OutputSink,
    _recheck: Recheck<'_>,
) -> Result<String, MutateError> {
    let column = Column::from_str(&spec.status).map_err(MutateError::backend)?;
    if let Some(name) = spec.workflow.as_deref() {
        validate_workflow_name(name).map_err(MutateError::backend)?;
    }
    let store = issue_store(project)?;
    // Where the issue goes (`Plans/tracker-per-workflow.md` D10): `--local` /
    // `--tracked`, else the workflow's `tracked` setting. With no tracker every
    // issue is local and both flags are accepted and ignored.
    let tracker_connected = shelbi_state::load_project(project)
        .is_ok_and(|p| p.issue_tracker.backend.is_remote());
    let tracked = tracker_connected
        .then(|| {
            spec.tracked
                .unwrap_or_else(|| shelbi_state::new_issue_tracked(project, spec.workflow.as_deref()))
        });
    // A new local issue on a tracker project may not take the tracker's own id
    // shapes (D8): the tracker could mint the same id for an issue later.
    let reserved = |id: &str| tracked == Some(false) && store.is_native_id(id);
    let id = match &spec.id {
        Some(id) => {
            validate_task_id(id).map_err(MutateError::backend)?;
            if reserved(id) {
                return Err(MutateError::Backend(format!(
                    "issue id `{id}` has the shape of an issue tracker id, which a local issue \
                     can't take; use `{id}-local`"
                )));
            }
            if id_taken(project, store.as_ref(), tracker_connected, id)? {
                return Err(MutateError::Backend(format!("issue id `{id}` already exists")));
            }
            id.clone()
        }
        None => generate_unique_id(project, store.as_ref(), tracker_connected, &spec.title, &reserved)?,
    };
    // Body precedence is resolved on the client into `spec.body`; here it is
    // simply "use it, or default to the title".
    let body = match &spec.body {
        Some(b) => format!("{}\n", b.trim_end()),
        None => format!("{}\n", spec.title),
    };

    let mut params = std::collections::BTreeMap::new();
    if let Some(raw) = spec.review_path.as_deref() {
        if let Some(path) = checked_review_path(raw)? {
            params.insert(
                shelbi_core::ISSUE_REVIEW_PATH_KEY.to_string(),
                yaml_serde::Value::String(path),
            );
        }
    }

    let rule_ask = rule_ask(&spec.rule_ask, spec.reason.as_deref())?;
    if tracked == Some(false) && !spec.rule_ask.is_empty() {
        sink.warn("warning: --rule and the tracker fields (--label, --assignee, ...) only apply to an issue created in the issue tracker; ignored for this local issue");
    }
    let new = shelbi_state::NewIssue {
        id: id.clone(),
        title: spec.title.clone(),
        column: column.clone(),
        body,
        workflow: spec.workflow.clone(),
        branch: spec.branch.clone(),
        depends_on: dedup_preserving_order(spec.depends_on.clone()),
        prefers_machine: spec.prefers_machine.clone(),
        zen: None,
        pr: None,
        launch: None,
        params,
        priority: None,
        tracked,
        rule_ask: Some(rule_ask),
    };
    let added = store.add_with_assignees(new).map_err(MutateError::backend)?;
    let (created, tracker_assignees) = (added.issue, added.tracker_assignees);
    for w in &added.warnings {
        sink.warn(&format!("warning: {w}"));
    }
    // On a remote tracker the create assigns the issue to the user; when that
    // didn't take (an unresolved login, or the tracker dropped the assignee) the
    // issue still exists, but say so: the orchestrator won't start it. An
    // issue created local (kept off the tracker) is always the user's.
    let local = shelbi_state::issue_is_local(project, &created.id);
    if let (false, Ok(project_yaml)) = (local, shelbi_state::load_project(project)) {
        if let Some(warning) = shelbi_state::ownership::creation_warning(
            &project_yaml.issue_tracker,
            store.as_ref(),
            &created.id,
            &tracker_assignees,
        ) {
            sink.warn(&warning);
        }
    }

    // Record the creation as a `column -> column` line, whatever the status:
    // into an agent-owned status it wakes the orchestrator to act on the card,
    // and into `backlog` it is what makes a Zen orchestrator scan it (the
    // awareness digest that follows carries the new `zen_eligible`). It is also
    // the record that keeps the poller's issue reconcile from reporting the
    // same card again as a `poller:issue-adopt` first sighting. Best-effort:
    // the card is already persisted, so a failed append only loses the wake.
    let workflow_name = shelbi_state::load_project(project)
        .ok()
        .map(|p| shelbi_state::resolve_task_workflow_name(&p, &created).to_string())
        .unwrap_or_else(|| created.workflow_or_default().to_string());
    if let Err(e) = shelbi_state::append_task_event(
        project,
        &created.id,
        &workflow_name,
        column.clone(),
        column.clone(),
        spec.reason.as_deref().unwrap_or(CLI_ADD_REASON),
    ) {
        sink.warn(&format!("warning: append_task_event failed: {e}"));
    }

    // An add lands at the end of its status's queue; `top` moves it to the
    // front, through the same reorder `issue prioritize --top` runs.
    if spec.top {
        store
            .set_priority(&created.id, shelbi_state::PrioMove::Top)
            .map_err(MutateError::backend)?;
        sink.out(&format!("✓ {} created in {column} (top of the queue)", created.id));
    } else {
        sink.out(&format!(
            "✓ {} created in {column} (priority {})",
            created.id, created.priority
        ));
    }
    for note in &added.notes {
        sink.out(&format!("  {note}"));
    }
    Ok(created.id)
}

/// The board-rule ask a create carries: its rule and field values, parsed,
/// and how a refusal names the fix (the CLI's flags, or the app's words for a
/// request from the New task dialog, whose `reason` is `user:app:add`).
pub(crate) fn rule_ask(
    ask: &shelbi_proto::control::RuleAsk,
    reason: Option<&str>,
) -> Result<shelbi_state::RuleAsk, MutateError> {
    use shelbi_core::matching::{HintStyle, Pick};
    let picks = ask
        .picks
        .iter()
        .map(|p| Pick::parse_keyed(&p.field, &p.value))
        .collect::<Result<Vec<_>, _>>()
        .map_err(MutateError::Backend)?;
    let style = if reason.is_some_and(|r| r.starts_with("user:app")) { HintStyle::App } else { HintStyle::Cli };
    Ok(shelbi_state::RuleAsk { rule: ask.rule.clone(), picks, style })
}

/// Revise an issue's content (non-interactive). The `$EDITOR` path stays on the
/// client; this is only reached once the client has resolved body sources.
///
/// A title or body equal to the stored one is no change. After the write the
/// issue is read back: a title or body the tracker didn't keep as sent is
/// refused with the reason (never reported as edited), and the `edited` event
/// names only the fields whose stored value changed. Returns that read, the
/// issue as it now stands, or `None` when nothing was written.
pub(crate) fn edit(
    project: &str,
    id: &str,
    spec: &EditSpec,
    sink: &mut dyn OutputSink,
    recheck: Recheck<'_>,
) -> Result<Option<shelbi_state::IssueFile>, MutateError> {
    let has_body_source = spec.body_replace.is_some() || spec.body_append.is_some();
    if !spec.subs.is_empty() && has_body_source {
        return Err(MutateError::Backend(
            "--sub/--sub-regex operate in place and can't be combined with a whole-body \
             edit (--body/--body-file/stdin/--append)"
                .to_string(),
        ));
    }

    let store = issue_store(project)?;
    let mut tf = load_issue(store.as_ref(), id)?;
    let mut fields: Vec<&str> = Vec::new();

    // Validate every touched field BEFORE mutating, so invalid input leaves the
    // issue untouched.
    if let Some(name) = spec.workflow.as_deref() {
        validate_workflow(project, name)?;
    }
    if let Some(branch) = spec.branch.as_deref() {
        validate_branch(branch).map_err(MutateError::backend)?;
    }
    let frontmatter = decode_frontmatter(project, store.as_ref(), &tf, &spec.frontmatter)?;

    // Recheck before any write (edit has no irreversible git step, but a queued
    // edit that raced an out-of-band move is refused rather than clobbering).
    recheck()?;

    // An app editor's save names the title / body it replaces (`EditSpec::
    // expect_title` / `expect_body`): refuse it as stale when the stored one
    // changed since the editor read it, so the save never overwrites an edit
    // it hasn't seen. The revision can't always tell (a remote tracker's moves
    // past the same-status gate above), the content can.
    let title_moved = spec
        .expect_title
        .as_deref()
        .is_some_and(|t| t.trim() != tf.task.title.trim());
    let body_moved = spec
        .expect_body
        .as_deref()
        .is_some_and(|b| b.trim_end() != tf.body.trim_end());
    if title_moved || body_moved {
        let actual = super::state_of(&tf.task);
        return Err(MutateError::Stale {
            expected: actual.clone(),
            actual,
        });
    }

    let before_title = tf.task.title.clone();
    let before_body = tf.body.clone();

    // Compute the new body (substitutions OR a whole-body source).
    let new_body = if !spec.subs.is_empty() {
        let (new_body, report) = apply_substitutions(&tf.body, &spec.subs, spec.allow_no_match)?;
        for (label, count) in &report {
            sink.out(&format!("  {label}: {count} replacement(s)"));
        }
        Some(new_body)
    } else if let Some(raw) = &spec.body_replace {
        Some(format!("{}\n", raw.trim_end()))
    } else {
        spec.body_append.as_ref().map(|raw| append_body(&tf.body, raw))
    };
    if let Some(new_body) = new_body {
        if !same_text(&new_body, &tf.body) {
            tf.body = new_body;
            fields.push("body");
        }
    }

    // Apply the frontmatter field edits.
    if let Some(title) = &spec.title {
        if !same_text(title, &tf.task.title) {
            tf.task.title = title.clone();
            fields.push("title");
        }
    }
    if let Some(name) = &spec.workflow {
        tf.task.workflow = Some(name.clone());
        fields.push("workflow");
    }
    if let Some(branch) = &spec.branch {
        tf.task.branch = Some(branch.clone());
        fields.push("branch");
    }
    match &spec.prefers_machine {
        Some(Some(machine)) => {
            tf.task.prefers_machine = Some(machine.clone());
            fields.push("prefers_machine");
        }
        Some(None) => {
            tf.task.prefers_machine = None;
            fields.push("prefers_machine");
        }
        None => {}
    }

    fields.extend(&frontmatter.fields);

    if fields.is_empty() {
        sink.out("(no change)");
        return Ok(None);
    }

    let mut updates = frontmatter.updates;
    if fields.contains(&"title") {
        updates.title = Some(tf.task.title.clone());
    }
    if spec.workflow.is_some() {
        updates.workflow = Some(tf.task.workflow.clone());
    }
    if spec.branch.is_some() {
        updates.branch = Some(tf.task.branch.clone());
    }
    if spec.prefers_machine.is_some() {
        updates.prefers_machine = Some(tf.task.prefers_machine.clone());
    }
    if fields.contains(&"body") {
        updates.body = Some(tf.body.clone());
    }
    store.set_fields(id, updates).map_err(MutateError::backend)?;

    // Read the issue back: a tracker can answer a write and keep something
    // other than what was sent (or nothing at all), and a save reported as
    // landed when it didn't leaves the app's editor waiting for a copy that
    // never comes.
    let after = load_issue(store.as_ref(), id)?;
    let mut lost: Vec<(&str, bool)> = Vec::new();
    fields.retain(|field| {
        let (sent, before, stored) = match *field {
            "title" => (&tf.task.title, &before_title, &after.task.title),
            "body" => (&tf.body, &before_body, &after.body),
            _ => return true,
        };
        if !same_text(sent, stored) {
            lost.push((field, same_text(before, stored)));
        }
        !same_text(before, stored)
    });

    let fields_csv = fields.join(",");
    if !fields.is_empty() {
        let reason = spec.reason.as_deref().unwrap_or("user:cli");
        if let Err(e) = shelbi_state::append_task_edit_event(project, id, &fields_csv, reason) {
            sink.warn(&format!("warning: append_task_edit_event failed: {e}"));
        }
    }
    if let Some((field, unchanged)) = lost.first() {
        let what = if *field == "body" { "description" } else { "title" };
        let holds = if *unchanged { "the old one" } else { "a different one" };
        return Err(MutateError::Backend(format!(
            "the issue tracker didn't keep the {what} as sent: it still has {holds}"
        )));
    }

    sink.out(&format!("✓ {id} edited ({fields_csv})"));
    // A workflow never moves an issue between the tracker and Shelbi's board
    // (`Plans/tracker-per-workflow.md` D11): say so when the new one's
    // setting disagrees with where the issue lives.
    if fields.contains(&"workflow") {
        if let Some(note) = shelbi_state::issue_move::workflow_change_note(project, &after, after.task.workflow.as_deref()) {
            let verb = if after.home.is_local() { "track" } else { "untrack" };
            sink.warn(&format!("note: {note} (`shelbi issue {verb} {id}`)"));
        }
    }
    if spec.frontmatter.get("task").is_some_and(Option::is_some) {
        if let Some(warning) = shelbi_state::split_store::local_parent_warning(project, &after) {
            sink.warn(&warning);
        }
    }
    if task_column_is_active(project, &tf.task) {
        sink.warn(&format!(
            "warning: `{id}` is in an active status ({}) — this edit will NOT reach the \
             running worker until the issue is re-dispatched (`shelbi issue start`)",
            tf.task.column
        ));
    }
    Ok(Some(after))
}

/// Whether two titles or bodies store as the same text: what the stores fold
/// (line endings, whitespace around the text) is not a difference.
fn same_text(a: &str, b: &str) -> bool {
    let fold = |s: &str| s.replace("\r\n", "\n");
    fold(a).trim() == fold(b).trim()
}

/// Refuse a workflow name that is malformed or has no file.
fn validate_workflow(project: &str, name: &str) -> Result<(), MutateError> {
    validate_workflow_name(name).map_err(MutateError::backend)?;
    let path = shelbi_state::workflow_path(project, name).map_err(MutateError::backend)?;
    if !path.exists() {
        return Err(MutateError::Backend(format!(
            "workflow `{name}` does not exist (no {}) — create it first or pick an \
             existing workflow",
            path.display()
        )));
    }
    Ok(())
}

/// A validated [`EditSpec::frontmatter`]: the store write, and the field names
/// the `edited` event and the confirmation line report.
#[derive(Default)]
struct FrontmatterEdit {
    updates: shelbi_state::IssueFields,
    fields: Vec<&'static str>,
}

/// Validate [`EditSpec::frontmatter`] against the issue, writing nothing. A key
/// with a typed field is held to that field's rules, the ones with a dedicated
/// command are refused, and any other key is a free-form param. A param change
/// that matches what is stored isn't reported as an edit.
fn decode_frontmatter(
    project: &str,
    store: &dyn shelbi_state::IssueStore,
    tf: &shelbi_state::IssueFile,
    changes: &BTreeMap<String, Option<serde_json::Value>>,
) -> Result<FrontmatterEdit, MutateError> {
    let mut edit = FrontmatterEdit::default();
    for (key, value) in changes {
        match key.as_str() {
            "workflow" => {
                let name: Option<String> = decode_field(key, value)?;
                if let Some(name) = name.as_deref() {
                    validate_workflow(project, name)?;
                }
                edit.updates.workflow = Some(name);
                edit.fields.push("workflow");
            }
            "branch" => {
                let branch: Option<String> = decode_field(key, value)?;
                if let Some(branch) = branch.as_deref() {
                    validate_branch(branch).map_err(MutateError::backend)?;
                }
                edit.updates.branch = Some(branch);
                edit.fields.push("branch");
            }
            "prefers_machine" => {
                edit.updates.prefers_machine = Some(decode_field(key, value)?);
                edit.fields.push("prefers_machine");
            }
            "depends_on" => {
                let deps: Option<Vec<String>> = decode_field(key, value)?;
                let mut candidate = tf.task.clone();
                candidate.depends_on = deps.unwrap_or_default();
                // Only a non-empty list needs the board, a full sweep on a
                // remote tracker.
                if !candidate.depends_on.is_empty() {
                    let board = store.list().map_err(MutateError::backend)?;
                    shelbi_state::validate_depends_on(&candidate, &board)
                        .map_err(MutateError::backend)?;
                }
                edit.updates.depends_on = Some(candidate.depends_on);
                edit.fields.push("depends_on");
            }
            "pr" => {
                edit.updates.pr = Some(decode_field(key, value)?);
                edit.fields.push("pr");
            }
            "zen" => {
                edit.updates.zen = Some(decode_field(key, value)?);
                edit.fields.push("zen");
            }
            "launch" => {
                edit.updates.launch = Some(decode_field(key, value)?);
                edit.fields.push("launch");
            }
            shelbi_core::ISSUE_REVIEW_PATH_KEY => {
                // The review entry point: a path on the review server, checked
                // and tidied here so no client can store another origin.
                let raw: Option<String> = decode_field(key, value)?;
                let path = match raw.as_deref() {
                    Some(raw) => checked_review_path(raw)?,
                    None => None,
                };
                let value = path.map(yaml_serde::Value::String);
                if tf.task.params.get(key) != value.as_ref() {
                    edit.updates.params.insert(key.to_string(), value);
                    if !edit.fields.contains(&"params") {
                        edit.fields.push("params");
                    }
                }
            }
            key if Issue::FIELD_KEYS.contains(&key) => {
                return Err(MutateError::Backend(format!(
                    "`{key}` can't be changed by an edit"
                )));
            }
            key => {
                let value: Option<yaml_serde::Value> = decode_field(key, value)?;
                if tf.task.params.get(key) != value.as_ref() {
                    edit.updates.params.insert(key.to_string(), value);
                    if !edit.fields.contains(&"params") {
                        edit.fields.push("params");
                    }
                }
            }
        }
    }
    Ok(edit)
}

/// A review path as given, checked and tidied
/// ([`shelbi_core::normalize_review_path`]); `None` when blank (clear it).
fn checked_review_path(raw: &str) -> Result<Option<String>, MutateError> {
    shelbi_core::normalize_review_path(raw)
        .map_err(|e| MutateError::Backend(format!("invalid review path `{}`: {e}", raw.trim())))
}

/// Decode one [`EditSpec::frontmatter`] value into its field's type; `None`
/// (remove the key) decodes as the type's empty value.
fn decode_field<T: serde::de::DeserializeOwned + Default>(
    key: &str,
    value: &Option<serde_json::Value>,
) -> Result<T, MutateError> {
    match value {
        Some(value) => serde_json::from_value(value.clone())
            .map_err(|e| MutateError::Backend(format!("invalid value for `{key}`: {e}"))),
        None => Ok(T::default()),
    }
}

/// Append `text` to `existing`, with a blank-line separator (the `--append`
/// composition from the former `resolve_body_edit`).
fn append_body(existing: &str, text: &str) -> String {
    let text = text.trim_end();
    let mut b = existing.to_string();
    if !b.is_empty() {
        if !b.ends_with('\n') {
            b.push('\n');
        }
        if !b.ends_with("\n\n") {
            b.push('\n');
        }
    }
    b.push_str(text);
    b.push('\n');
    b
}

/// Apply ordered literal/regex substitutions to `body`, returning the new body
/// plus a per-op replacement count. Errors (writing nothing) on an invalid
/// regex, an empty literal/pattern, or — unless `allow_no_match` — a zero-match
/// substitution.
fn apply_substitutions(
    body: &str,
    ops: &[SubOp],
    allow_no_match: bool,
) -> Result<(String, Vec<(String, usize)>), MutateError> {
    let mut current = body.to_string();
    let mut report: Vec<(String, usize)> = Vec::new();
    for op in ops {
        let (label, count, next) = match op {
            SubOp::Literal { from, to } => {
                if from.is_empty() {
                    return Err(MutateError::Backend("--sub OLD must not be empty".to_string()));
                }
                let count = current.matches(from.as_str()).count();
                let next = current.replace(from.as_str(), to);
                (format!("`{from}` → `{to}`"), count, next)
            }
            SubOp::Regex {
                pattern,
                replacement,
            } => {
                if pattern.is_empty() {
                    return Err(MutateError::Backend(
                        "--sub-regex PATTERN must not be empty".to_string(),
                    ));
                }
                let re = regex::Regex::new(pattern).map_err(|e| {
                    MutateError::Backend(format!("invalid --sub-regex pattern `{pattern}`: {e}"))
                })?;
                let count = re.find_iter(&current).count();
                let next = re.replace_all(&current, replacement.as_str()).into_owned();
                (format!("/{pattern}/ → `{replacement}`"), count, next)
            }
        };
        if count == 0 && !allow_no_match {
            return Err(MutateError::Backend(format!(
                "substitution {label} matched zero occurrences — the issue body is \
                 unchanged (pass --allow-no-match to permit a no-op substitution)"
            )));
        }
        current = next;
        report.push((label, count));
    }
    Ok((current, report))
}

/// Whether the issue's current column is an `active`-category status.
fn task_column_is_active(project: &str, issue: &Issue) -> bool {
    if Column::core().contains(&issue.column) {
        return issue.column.category() == StatusCategory::Active;
    }
    resolve_workflow_quiet(project, issue)
        .and_then(|wf| {
            wf.status(issue.column.as_str())
                .map(|s| s.category == StatusCategory::Active)
        })
        .unwrap_or(false)
}

/// Load the issue's workflow without emitting a warning (the active-status hint
/// is advisory; a load failure just makes it read as non-active).
fn resolve_workflow_quiet(project: &str, issue: &Issue) -> Option<Workflow> {
    let project_yaml = shelbi_state::load_project(project).ok();
    let name = project_yaml
        .as_ref()
        .map(|p| shelbi_state::resolve_task_workflow_name(p, issue))
        .unwrap_or_else(|| issue.workflow_or_default());
    shelbi_state::load_workflow(project, name).ok()
}

/// Whether `id` is already an issue: a card on Shelbi's board, or (with a
/// tracker connected) an issue in the tracker. One id namespace across both
/// (`Plans/tracker-per-workflow.md` D8).
fn id_taken(
    project: &str,
    store: &dyn shelbi_state::IssueStore,
    tracker_connected: bool,
    id: &str,
) -> Result<bool, MutateError> {
    if shelbi_state::task_path(project, id)
        .map_err(MutateError::backend)?
        .exists()
    {
        return Ok(true);
    }
    Ok(tracker_connected && store.get(id).map_err(MutateError::backend)?.is_some())
}

/// Slugify a title to a kebab-case id, appending `-2`, `-3`, … on collision
/// with an issue in either half of the board. A slug `reserved` says has a
/// tracker's id shape gets `-local` first.
fn generate_unique_id(
    project: &str,
    store: &dyn shelbi_state::IssueStore,
    tracker_connected: bool,
    title: &str,
    reserved: &dyn Fn(&str) -> bool,
) -> Result<String, MutateError> {
    let mut base = slugify(title);
    if base.is_empty() {
        return Err(MutateError::Backend(format!(
            "could not generate id from title `{title}` — pass --id explicitly"
        )));
    }
    if reserved(&base) {
        base.push_str("-local");
    }
    let mut candidate = base.clone();
    let mut n: u32 = 2;
    while id_taken(project, store, tracker_connected, &candidate)? {
        candidate = format!("{base}-{n}");
        n += 1;
    }
    if candidate.len() > MAX_TASK_ID_LEN {
        return Err(MutateError::Backend(format!(
            "title is too long: it slugifies to a {}-byte id (max {MAX_TASK_ID_LEN}) — \
             the generated workspace branch would exceed GitHub's 255-byte ref limit. \
             Shorten the title or pass --id with an explicit shorter id.",
            candidate.len(),
        )));
    }
    Ok(candidate)
}

fn slugify(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_was_hyphen = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_was_hyphen = false;
        } else if !last_was_hyphen {
            out.push('-');
            last_was_hyphen = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// Stable de-dup preserving first-occurrence order.
fn dedup_preserving_order(items: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugify_basic() {
        assert_eq!(slugify("Hello, World!"), "hello-world");
        assert_eq!(slugify("  --Trim--  "), "trim");
        assert_eq!(slugify("a_b c"), "a-b-c");
    }

    #[test]
    fn dedup_preserves_first_occurrence_order() {
        assert_eq!(
            dedup_preserving_order(vec!["a".into(), "a".into(), "b".into(), "a".into()]),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn apply_substitutions_literal_then_regex_in_order() {
        let (body, report) = apply_substitutions(
            "foo foo bar",
            &[
                SubOp::Literal {
                    from: "foo".into(),
                    to: "baz".into(),
                },
                SubOp::Regex {
                    pattern: r"ba(\w)".into(),
                    replacement: "B$1".into(),
                },
            ],
            false,
        )
        .unwrap();
        assert_eq!(body, "Bz Bz Br");
        assert_eq!(report[0].1, 2);
        assert_eq!(report[1].1, 3);
    }

    #[test]
    fn apply_substitutions_rejects_zero_match_unless_allowed() {
        let ops = [SubOp::Literal {
            from: "nope".into(),
            to: "x".into(),
        }];
        assert!(apply_substitutions("abc", &ops, false).is_err());
        assert!(apply_substitutions("abc", &ops, true).is_ok());
    }

    #[test]
    fn append_body_adds_blank_line_separator() {
        assert_eq!(append_body("Line one", "Added"), "Line one\n\nAdded\n");
        assert_eq!(append_body("", "Added"), "Added\n");
        assert_eq!(append_body("Para\n\n", "Added"), "Para\n\nAdded\n");
    }
}
