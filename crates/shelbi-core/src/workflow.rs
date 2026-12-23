//! Workflow definitions: the per-project, YAML-declared status set that
//! supersedes the hardcoded five-column [`crate::Column`] enum.
//!
//! A workflow is the structure described in `Plans/workflows.md`: a named
//! list of statuses, each carrying a [`StatusCategory`] (the semantic
//! vocabulary the rest of the system reasons in), an [`Owner`] (who is
//! expected to act when automation is off), and an optional **`agent:`**
//! (which agent the orchestrator dispatches to when automation is on).
//! Workflows live at `~/.shelbi/projects/<project>/workflows/<name>.yaml`
//! and are loaded through [`Workflow::from_yaml_str`].
//!
//! ## The two-field owner / agent split
//!
//! - `owner` (strict `user | agent`) — who is responsible when Zen is
//!   off. `user` waits for a human; `agent` is dispatchable.
//! - `agent` (optional, a directory name under `agents/`) — which agent
//!   is empowered to act when Zen is on. A `user`-owned status with an
//!   `agent:` value means "under Zen, this agent can do the work without
//!   me." A status with no `agent:` has no automation path — even Zen
//!   leaves it alone.
//!
//! See `Plans/agents-workspaces.md` §4 and `Plans/workflows.md` §1 for
//! the full design.
//!
//! ## Legacy migration
//!
//! Existing workflows authored before the split keep loading:
//!
//! - `owner: agent` (no `agent:` field) → fills in `agent:` from
//!   category (`ready` → `orchestrator`, `active` → `developer`). Any
//!   other category with bare `owner: agent` is a hard error.
//! - `owner: <name>` (a never-shipped named-owner design that may exist
//!   in test fixtures) → rewrites to `owner: agent, agent: <name>`.
//!
//! Either form causes [`Workflow::from_yaml_str_with_diagnostics`] to
//! return one summary deprecation diagnostic per workflow, which the
//! state-layer loader surfaces to stderr once per workflow per process.
//!
//! This module is the schema + validator. Wiring workflows into the
//! orchestrator, TUI, events log, or task frontmatter happens elsewhere.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};

use crate::placeholders::substitute_placeholders;
use crate::{validate_branch_prefix, Error, GitConfig, ZenChecks, ZenDangerPaths};

// ---------------------------------------------------------------------------
// Workflow

/// A named workflow: the ordered list of statuses a task moves through,
/// plus the optional rules that constrain those moves. Round-trips through
/// YAML; call [`Workflow::validate`] (or the all-in-one
/// [`Workflow::from_yaml_str`]) before trusting the values.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Workflow {
    /// Workflow id. Conventionally matches the filename
    /// (`workflows/<name>.yaml`); used in task frontmatter to point a
    /// task at this workflow. Required.
    pub name: String,

    /// Free-form description, surfaced in CLI listings and the workflow
    /// picker. Optional.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,

    /// What this workflow's issues hand off (`produces: changes | result`).
    /// `None` when the file doesn't say: [`Workflow::produced`] then works it
    /// out from the transitions, as Shelbi did before the key existed. Kept as
    /// written, so an explicit `produces: changes` survives a round trip (it
    /// overrides the inference; an absent key doesn't).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produces: Option<Produces>,

    /// What the project must have for this workflow's issues to start
    /// (`requires: [github]`): checked when an issue is started, so nobody
    /// finds out at handoff. Without it, built-in actions the project can't
    /// run are skipped and recorded. Empty (the common case) is elided.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<Requirement>,

    /// Ordered list of statuses. Order matters: it's the left-to-right
    /// column order in the Kanban TUI and the implicit default for
    /// [`Workflow::initial_status`] when that field is absent. At least
    /// one status is required.
    pub statuses: Vec<Status>,

    /// Stable id of the status a freshly created task lands in. When
    /// `None`, the first status in [`Workflow::statuses`] is used. Must
    /// reference a status declared in this workflow by [`Status::id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_status: Option<String>,

    /// Action-based transition table: each entry declares which side-effect
    /// actions (`push_branch`, `open_pr`, `merge`, `close_pr`,
    /// `delete_branch`, `restack`) fire when a task crosses that edge.
    /// Transitions are **any-to-any** per `Plans/workflows.md` §11 — this
    /// block does *not* restrict which moves are legal, it only declares
    /// the side-effects to run on the edges where work needs to happen.
    /// Edges not listed are pure status moves with no actions. `None` isn't
    /// `Some(vec![])`: a workflow with no block runs the implicit flow
    /// ([`Workflow::uses_implicit_flow`]), whose handoff needs commits and
    /// pushes them, unless it says `produces: result`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transitions: Option<Vec<Transition>>,

    /// Issue frontmatter fields every task on this workflow must carry.
    ///
    /// This is the contract that makes a templated `git.base_branch` safe:
    /// a workflow whose `base_branch` is `task/{{task}}` declares
    /// `required_params: [task]` so [`Workflow::validate`] can reject the
    /// configuration up front if the two ever drift, instead of leaving an
    /// unresolved `{{task}}` to surface only at dispatch. Every `{{var}}`
    /// in `git.base_branch` must appear here (see the validation in
    /// [`Workflow::validate`]).
    ///
    /// Empty (the common case) for workflows whose `base_branch` is a
    /// literal like `main`. Elided from the wire form when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_params: Vec<String>,

    /// Per-workflow override of the project-level `git:` defaults. When
    /// `None`, callers inherit `Project::base_branch` and
    /// `Project::merge_strategy` unchanged. Field values may contain
    /// `{{var}}` placeholders that are resolved against the task's
    /// params at task-load time — see [`Workflow::resolve_git`] and
    /// `Plans/workflows.md` §12 "Parameterization".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitConfig>,

    /// Per-workflow override of project-level Zen Mode config.
    ///
    /// Each subfield is independently optional — a workflow can override
    /// just `checks`, just `ci_timeout`, just `danger_paths`, or any
    /// combination. Unset subfields fall back to the project's
    /// [`crate::ZenConfig`]. Resolution helpers
    /// ([`crate::ci_timeout_for_workflow`], [`crate::danger_paths_for_workflow`],
    /// [`crate::checks_for_task_in_workflow`]) do the merging — call sites
    /// shouldn't reach into this field directly.
    ///
    /// Letting a `research:` workflow opt out of code-style checks
    /// without affecting `default` is the canonical use case
    /// (`Plans/workflows.md` §Decisions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zen: Option<WorkflowZenConfig>,

    /// Workflow-scoped recipe for how the Review agent boots this project's
    /// branch so a human can run it. Workflow-scoped on purpose: in a monorepo
    /// the `app` / `site` / `docs` workflows each build and serve a different
    /// subdirectory, so the "how to boot this" knowledge belongs on the
    /// workflow, not guessed by a generic agent.
    ///
    /// shelbi resolves the recipe's `$SLOT` / `$PORT` placeholders against the
    /// review workspace's slot and injects the resolved recipe into the Review
    /// agent's dispatch prompt (see [`Workflow::resolved_review_recipe`]); the
    /// agent runs it verbatim and no longer auto-detects a framework or a port.
    /// `None` means a diff-only review — the agent reports the diff and does
    /// **not** boot a default-port server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<ReviewServe>,

    /// How long a task on this workflow is expected to stay in its `active`
    /// category when the orchestrator starts it without an explicit
    /// `--estimate` (`default_estimate: 90m`). Drives the awareness system's
    /// overdue alerts. `None` (the default) records no estimate.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::duration::serde_compact::option"
    )]
    pub default_estimate: Option<std::time::Duration>,

    /// Whether new issues on this workflow are filed in the project's issue
    /// tracker (Linear, GitHub) or kept on Shelbi's own board (`tracked:
    /// false`). Inert with no tracker connected, and kept in the file so
    /// connecting one later honours it. Defaults to `true`; only `false` is
    /// ever written (`Plans/tracker-per-workflow.md` [D1]).
    #[serde(
        default = "crate::model::default_true",
        skip_serializing_if = "crate::model::is_true"
    )]
    pub tracked: bool,
}

impl Workflow {
    /// Parse YAML and validate in one step. The convenience constructor
    /// callers should reach for; raw [`yaml_serde::from_str`] skips the
    /// semantic checks that catch broken cross-references.
    ///
    /// Legacy single-field owner forms migrate silently. Use
    /// [`Workflow::from_yaml_str_with_diagnostics`] when you need the
    /// deprecation warning to surface (the state-layer loader does).
    pub fn from_yaml_str(s: &str) -> crate::Result<Self> {
        let (wf, _diags) = Self::from_yaml_str_with_diagnostics(s)?;
        Ok(wf)
    }

    /// Parse, migrate legacy forms, and validate — returning the workflow
    /// plus any migration warnings as human-readable diagnostic strings.
    ///
    /// At most one diagnostic per workflow: the loader bundles every
    /// migrated status into a single multiline warning so the user sees
    /// one "please update this YAML" message regardless of how many
    /// statuses are legacy.
    pub fn from_yaml_str_with_diagnostics(s: &str) -> crate::Result<(Self, Vec<String>)> {
        let raw: RawWorkflow = yaml_serde::from_str(s)?;
        let (wf, migrations) = convert_raw_workflow(raw)?;
        wf.validate()?;
        let diagnostics = if migrations.is_empty() {
            Vec::new()
        } else {
            vec![format_legacy_warning(&wf.name, &migrations)]
        };
        Ok((wf, diagnostics))
    }

    /// Resolved initial status id — explicit `initial_status` if set,
    /// otherwise the id of the first status in the list. Returns `None`
    /// only if [`Workflow::statuses`] is empty (which a validated
    /// workflow never is).
    pub fn resolved_initial_status(&self) -> Option<&str> {
        if let Some(s) = self.initial_status.as_deref() {
            return Some(s);
        }
        self.statuses.first().map(|s| s.id.as_str())
    }

    /// Look up a status by its stable [`Status::id`]. Linear scan —
    /// workflows are tiny (<10 statuses in practice) so a hash map isn't
    /// worth the allocation.
    pub fn status(&self, id: &str) -> Option<&Status> {
        self.statuses.iter().find(|s| s.id == id)
    }

    /// The status a task moves *into* on a plain forward step out of
    /// `from` — the status immediately after `from` in declared
    /// (`statuses.yaml`) order. This is the "move the card one column
    /// right" step the Kanban board takes, so the review interface's
    /// **Approve** action reuses it to land on the normal accept target
    /// (`review -> done` in the default workflow) without duplicating the
    /// board's column-walk. Returns `None` when `from` isn't declared or
    /// is already the last status.
    pub fn forward_status(&self, from: &str) -> Option<&Status> {
        let pos = self.statuses.iter().position(|s| s.id == from)?;
        self.statuses.get(pos + 1)
    }

    /// The workflow's ready status — the first [`StatusCategory::Ready`]
    /// status in declared order (`todo` in the default workflow). The
    /// review interface's **Reject** action bounces a task here so normal
    /// auto-dispatch picks it back up. `None` when the workflow declares
    /// no ready status (a terminal-only or trunk workflow).
    pub fn ready_status(&self) -> Option<&Status> {
        self.statuses
            .iter()
            .find(|s| s.category == StatusCategory::Ready)
    }

    /// The reviewable URL declared for the server that stands `status_id`
    /// up, if any — the `url:` on an incoming transition into that status
    /// (the serve/ready block). Scans every declared transition whose
    /// `to` is `status_id` and returns the first `url:` found, so the
    /// review interface can decide whether to render the "Open Browser"
    /// action. Returns the raw string; `$PORT` / `$SLOT` substitution is
    /// the caller's job (see [`crate::substitute_review_url`]).
    pub fn review_url_for_status(&self, status_id: &str) -> Option<&str> {
        // The workflow's dedicated `review:` block is the canonical home for
        // the serve recipe (including its `url:`); prefer it. Fall back to a
        // `url:` on the incoming transition so a workflow that still declares
        // its serve recipe on the review-entering transition keeps rendering
        // the "Open Browser" action.
        if let Some(url) = self.review.as_ref().and_then(|r| r.url.as_deref()) {
            return Some(url);
        }
        self.transitions
            .as_ref()?
            .iter()
            .find(|t| t.to == status_id && t.url.is_some())
            .and_then(|t| t.url.as_deref())
    }

    /// Resolve this workflow's review serve recipe with `$SLOT` / `$PORT`
    /// (both `$X` and `${X}` spellings) substituted to the review slot's
    /// `port` — ready to inject verbatim into the Review agent's dispatch
    /// prompt so the agent runs it without re-deriving a port.
    ///
    /// Returns `None` when the workflow declares no `review:` block (a
    /// diff-only review). When a block *is* declared but `port` is `None`
    /// (the review workspace has no assigned slot), the placeholders are left
    /// unresolved and the carried [`ResolvedReviewRecipe::port`] is `None`, so
    /// the prompt renderer can tell the agent to stop and report the
    /// misconfiguration rather than guess a port.
    pub fn resolved_review_recipe(&self, port: Option<u16>) -> Option<ResolvedReviewRecipe> {
        let r = self.review.as_ref()?;
        let sub = |s: &str| substitute_review_url(s, port);
        Some(ResolvedReviewRecipe {
            workdir: r.workdir.clone(),
            setup: r.setup.as_deref().map(sub),
            serve: sub(&r.serve),
            ready: r.ready.as_deref().map(sub),
            url: r.url.as_deref().map(sub),
            port,
        })
    }

    /// True iff `from -> to` is a legal status move. Both arguments are
    /// status ids ([`Status::id`]). Per `Plans/workflows.md` §11,
    /// transitions are any-to-any: both ids just have to be declared in
    /// this workflow. Listing an edge in [`Workflow::transitions`] only
    /// declares its side-effects; it does not restrict which moves are
    /// legal.
    pub fn transition_allowed(&self, from: &str, to: &str) -> bool {
        self.status(from).is_some() && self.status(to).is_some()
    }

    /// Look up the [`Transition`] entry for `from -> to`, if one is
    /// declared. Returns `None` when no edge is declared (a pure status
    /// move with no side-effects).
    pub fn transition(&self, from: &str, to: &str) -> Option<&Transition> {
        self.transitions
            .as_ref()?
            .iter()
            .find(|t| t.from == from && t.to == to)
    }

    /// Action list to fire when a task moves `from -> to`. Empty when no
    /// edge is declared — that's the explicit "no side-effects" path,
    /// not an error.
    pub fn actions_for_transition(&self, from: &str, to: &str) -> &[TransitionAction] {
        self.transition(from, to)
            .map(|t| t.actions.as_slice())
            .unwrap_or(&[])
    }

    /// True iff the `from -> to` edge declares the `merge` action.
    ///
    /// Zen Mode's confidence bar fires on *any* transition whose actions
    /// include `merge`, regardless of source/target categories — see
    /// `Plans/workflows.md` §8 "The underlying rule is action-based, not
    /// category-pair-based." A trunk-based workflow that skips `Review`
    /// and merges straight from `InProgress -> Done` still trips the
    /// same high-bar probe.
    pub fn is_merge_transition(&self, from: &str, to: &str) -> bool {
        self.actions_for_transition(from, to)
            .contains(&TransitionAction::Merge)
    }

    /// The declared `from -> to` edge when a hand move across it runs the whole
    /// edge although it doesn't merge: the edge leads into a done or archived
    /// status, declares no `merge`, and has something to run (an action, a
    /// `run:` command or a `ready:` probe).
    ///
    /// A move made by hand (`shelbi issue move`, a board drag, Accept) only
    /// fires an edge's actions when the edge merges, or when it lands the card
    /// in a terminal status: canceling a card closes its PR and deletes its
    /// branch, and an accept can run a deploy. A merge edge is `None` here,
    /// because the gated merge already runs it in full.
    pub fn non_merge_terminal_edge(&self, from: &str, to: &str) -> Option<&Transition> {
        let edge = self.transition(from, to)?;
        let terminal = matches!(
            self.status(to).map(|s| s.category),
            Some(StatusCategory::Done | StatusCategory::Archived)
        );
        let runs_something =
            !edge.actions.is_empty() || !edge.run.is_empty() || edge.ready.is_some();
        (terminal && runs_something && !edge.actions.contains(&TransitionAction::Merge))
            .then_some(edge)
    }

    /// The status Zen accepts an issue into: the first
    /// [`StatusCategory::Done`] status in declared order (`done` in the
    /// default workflow). `None` when the workflow declares no done status.
    pub fn accept_status(&self) -> Option<&Status> {
        self.statuses
            .iter()
            .find(|s| s.category == StatusCategory::Done)
    }

    /// True iff the declared `from -> to` edge runs commands of its own (a
    /// `run:` list or a `ready:` probe), so accepting across it can deploy or
    /// change something outside the project. Git actions don't count.
    pub fn edge_runs_commands(&self, from: &str, to: &str) -> bool {
        self.transition(from, to)
            .is_some_and(|t| !t.run.is_empty() || t.ready.is_some())
    }

    /// True iff the workflow's `zen:` block says `accept_run: true`: Zen may
    /// accept across an edge that [runs commands](Self::edge_runs_commands).
    pub fn zen_accepts_run(&self) -> bool {
        self.zen.as_ref().is_some_and(|z| z.accept_run)
    }

    /// All outgoing edges from `from` that fire `merge`. The orchestrator
    /// uses this to ask "if I'm in status X, is there a merge target I
    /// should be probing toward?" — useful for the dry-run preview and
    /// reaction-rule logic where we have the current status but not yet
    /// the proposed `to`.
    pub fn outgoing_merge_transitions(&self, from: &str) -> Vec<&Transition> {
        let Some(ts) = &self.transitions else {
            return Vec::new();
        };
        ts.iter()
            .filter(|t| t.from == from && t.actions.contains(&TransitionAction::Merge))
            .collect()
    }

    /// The declared forward edge that routes a task in `from` *through* an
    /// agent-owned active **gate** — an intermediate automated review stage
    /// (e.g. `adversarial-review`) declared `owner: agent` + `category:
    /// active` — before the workflow's human handoff status.
    ///
    /// The ready-marker handoff calls this so a finished task follows the
    /// workflow's declared `in-progress -> adversarial-review` edge (running
    /// its `push_branch` / `open_pr` actions and letting the gate's agent
    /// auto-dispatch) instead of skipping straight to the first handoff
    /// status. See `Plans/workflows.md` and the [add-to-workflow] docs.
    ///
    /// Resolution is deliberately strict: it fires only when there is
    /// **exactly one** declared outgoing transition from `from` whose target
    /// is an agent-owned active status distinct from `from`. Zero such edges —
    /// the default `in-progress -> review` shape, where the only forward edge
    /// lands on a handoff status — returns `None` so existing workflows keep
    /// their current behavior. More than one (an ambiguous fan-out the author
    /// must disambiguate) also returns `None`, so we never guess which gate to
    /// route through. A workflow with no `transitions:` block declares no
    /// forward edge to follow and so returns `None` as well.
    pub fn forward_agent_active_gate(&self, from: &str) -> Option<&Transition> {
        let ts = self.transitions.as_ref()?;
        let mut gates = ts.iter().filter(|t| {
            t.from == from
                && t.to != from
                && self.status(&t.to).is_some_and(|s| {
                    s.category == StatusCategory::Active && matches!(s.owner, Owner::Agent)
                })
        });
        let first = gates.next()?;
        // Uniqueness: a second matching edge makes the gate ambiguous — refuse
        // to guess and fall back to the handoff status.
        if gates.next().is_some() {
            return None;
        }
        Some(first)
    }

    /// The workflow's **primary** active status — where a fresh dispatch of a
    /// `ready` task lands: the canonical `in-progress` if declared, else the
    /// first active-category status in declaration order. Mirrors the CLI's
    /// `start_destination_status` so the two can never disagree on which active
    /// status is the developer's and which are downstream gates.
    pub fn primary_active_status(&self) -> Option<&Status> {
        self.status(crate::Column::in_progress().as_str()).or_else(|| {
            self.statuses
                .iter()
                .find(|s| s.category == StatusCategory::Active)
        })
    }

    /// True iff `status_id` names an agent-owned active **gate** — an
    /// `owner: agent` + `category: active` status that is NOT the workflow's
    /// primary active dispatch target ([`Workflow::primary_active_status`]).
    ///
    /// A task parked in such a gate (e.g. an `adversarial-review` between
    /// `in-progress` and the human `review` handoff) with no live worker is
    /// auto-dispatched by the daemon's active-gate pass — the deterministic
    /// replacement for relying on the orchestrator model to act on a
    /// `to_category=active` wake. The **primary** active status (the
    /// developer's `in-progress`) is deliberately excluded: it is owned by the
    /// ready-dispatch and pane-supervisor paths, so treating it as a gate here
    /// would double-drive the developer slot. A `user`-owned active status is
    /// never a gate — a human drives that column.
    ///
    /// A dispatch onto a gate status is a *reviewer*, not a developer: the
    /// prompt composer in `shelbi-orchestrator` keys off this to give the gate
    /// review-completion guidance (pass forward / bounce back — see
    /// [`Workflow::gate_pass_status`] / [`Workflow::gate_reject_status`])
    /// instead of the developer's rebase + ready-marker handoff.
    pub fn is_agent_active_gate(&self, status_id: &str) -> bool {
        let Some(status) = self.status(status_id) else {
            return false;
        };
        if status.category != StatusCategory::Active || status.owner != Owner::Agent {
            return false;
        }
        self.primary_active_status()
            .map(|primary| primary.id != status_id)
            .unwrap_or(true)
    }

    /// The status an agent-owned active gate in `from` **passes** a task to on a
    /// clean verdict — the next stage on the way to human review:
    ///
    /// 1. The target of `from`'s declared outgoing transition into a
    ///    [`StatusCategory::Handoff`] status (the human review stage), when one
    ///    is declared.
    /// 2. Otherwise the target of `from`'s declared outgoing transition into the
    ///    **next agent-owned active gate** ([`Workflow::is_agent_active_gate`]).
    ///    This is what carries a task across *consecutive* active gates before
    ///    the human handoff (e.g. `adversarial-review -> review-app`): the
    ///    downstream gate is another active status, so without this step the
    ///    handoff-only rule would skip past it to the first handoff status. The
    ///    gate's *backward* bounce edge points at the developer's primary active
    ///    column, which `is_agent_active_gate` excludes, so only a genuine
    ///    forward gate matches here.
    ///
    /// Falls back to the workflow's first handoff status when `from` declares no
    /// such edge, and returns `None` only when the workflow has no handoff
    /// status at all.
    pub fn gate_pass_status(&self, from: &str) -> Option<&Status> {
        if let Some(ts) = &self.transitions {
            if let Some(to) = ts
                .iter()
                .filter(|t| t.from == from)
                .map(|t| t.to.as_str())
                .find(|to| {
                    self.status(to)
                        .is_some_and(|s| s.category == StatusCategory::Handoff)
                })
            {
                return self.status(to);
            }
            // No handoff edge: advance to the next agent-owned active gate.
            if let Some(to) = ts
                .iter()
                .filter(|t| t.from == from && t.to != from)
                .map(|t| t.to.as_str())
                .find(|to| self.is_agent_active_gate(to))
            {
                return self.status(to);
            }
        }
        self.statuses
            .iter()
            .find(|s| s.category == StatusCategory::Handoff)
    }

    /// The status an agent-owned active gate in `from` **bounces** a rejected
    /// task back to — an earlier active stage, toward the developer:
    ///
    /// 1. The declared outgoing edge into the workflow's **primary** active
    ///    column ([`Workflow::primary_active_status`], the developer's working
    ///    status), when one is declared.
    /// 2. Otherwise the first declared outgoing edge into an
    ///    [`StatusCategory::Active`] status distinct from `from` that is **not**
    ///    the forward pass target ([`Workflow::gate_pass_status`]). Excluding the
    ///    pass target is what keeps consecutive gates from rejecting *forward*:
    ///    when a gate chains into a downstream active gate, that downstream gate
    ///    is also an active outgoing edge, so a naive "first active edge" rule
    ///    would pick it as both pass and reject.
    ///
    /// Falls back to the workflow's first active status other than `from`, and
    /// returns `None` when there is none.
    pub fn gate_reject_status(&self, from: &str) -> Option<&Status> {
        if let Some(ts) = &self.transitions {
            let primary_id = self.primary_active_status().map(|s| s.id.as_str());
            // Prefer the declared bounce edge back to the developer's column.
            if let Some(to) = ts
                .iter()
                .filter(|t| t.from == from && t.to != from)
                .map(|t| t.to.as_str())
                .find(|to| {
                    Some(*to) == primary_id
                        && self
                            .status(to)
                            .is_some_and(|s| s.category == StatusCategory::Active)
                })
            {
                return self.status(to);
            }
            // Otherwise the first active edge that isn't the forward pass target,
            // so a gate chained before another gate never rejects forward.
            let pass_id = self.gate_pass_status(from).map(|s| s.id.as_str());
            if let Some(to) = ts
                .iter()
                .filter(|t| t.from == from && t.to != from)
                .map(|t| t.to.as_str())
                .find(|to| {
                    Some(*to) != pass_id
                        && self
                            .status(to)
                            .is_some_and(|s| s.category == StatusCategory::Active)
                })
            {
                return self.status(to);
            }
        }
        self.statuses
            .iter()
            .find(|s| s.category == StatusCategory::Active && s.id != from)
    }

    /// True iff a task in `from` is on a transition that fires `merge` —
    /// i.e., Zen Mode's confidence bar should apply.
    ///
    /// When this workflow follows the implicit flow
    /// ([`Workflow::uses_implicit_flow`]: no `transitions:` block and no
    /// `produces: result`), fall back to the legacy convention: a task in the
    /// workflow's **handoff** status triggers the bar. This back-compat path
    /// keeps existing projects (whose migrated `default.yaml` carries no
    /// transitions block) on the same trigger they had before workflows
    /// landed; new projects that opt into the action-based bar by
    /// declaring transitions get the action-based semantic exclusively.
    ///
    /// The fallback keys off the [`StatusCategory::Handoff`] category, not
    /// the hardcoded `review` id — a project that renames its handoff
    /// status (e.g. `qa`) still trips the bar, consistent with the
    /// category-not-name contract every other generic consumer honors.
    pub fn fires_merge_bar(&self, from: &str) -> bool {
        if self.uses_implicit_flow() {
            return self
                .status(from)
                .is_some_and(|s| s.category == StatusCategory::Handoff);
        }
        !self.outgoing_merge_transitions(from).is_empty()
    }

    /// True iff the workflow runs the implicit flow: it declares no
    /// `transitions:` block, so nothing says what its edges do. A handoff on it
    /// needs commits and pushes them, but opens no PR, and no edge merges.
    ///
    /// `produces: result` opts out: such a workflow has said that it hands off
    /// no branch, so a file with neither block nor edge is complete.
    pub fn uses_implicit_flow(&self) -> bool {
        self.transitions.is_none() && self.produces != Some(Produces::Result)
    }

    /// What this workflow's issues hand off: the declared [`Workflow::produces`]
    /// or, in a file without the key, what [`Workflow::inferred_produces`]
    /// works out.
    pub fn produced(&self) -> Produces {
        self.produces.unwrap_or_else(|| self.inferred_produces())
    }

    /// What the workflow hands off judging by its transitions alone: a result
    /// when it has a `transitions:` block and no edge in it pushes, opens a PR,
    /// merges, or restacks ([`TransitionAction::needs_branch`]), else changes.
    ///
    /// Judged across the whole workflow, not one edge: a pure status-move
    /// handoff followed by `review -> done: [merge]` still needs a branch.
    /// `close_pr` and `delete_branch` only clean up, so they don't count. A
    /// workflow with no `transitions:` block is the implicit flow, whose handoff
    /// pushes the branch (it opens no PR), so it reads as changes.
    pub fn inferred_produces(&self) -> Produces {
        match &self.transitions {
            Some(ts) if !ts.iter().flat_map(|t| &t.actions).any(|a| a.needs_branch()) => Produces::Result,
            _ => Produces::Changes,
        }
    }

    /// True iff this workflow's issues hand off no branch
    /// ([`Workflow::produced`] is a result). The deliverable lives outside the
    /// repo (a plan in the docs, a deployment), so a worker hands off with zero
    /// commits and the review card has nothing to merge.
    pub fn produces_no_branch(&self) -> bool {
        self.produced() == Produces::Result
    }

    /// Full semantic check. Run after deserialization to catch the
    /// cross-reference errors that serde alone can't see: duplicate
    /// status ids, an `initial_status` pointing at nothing, a transition
    /// that references an id the workflow doesn't declare, and the
    /// two-field rule that `owner: agent` requires an explicit `agent:`.
    pub fn validate(&self) -> crate::Result<()> {
        if self.name.trim().is_empty() {
            return Err(workflow_err("workflow name must not be empty"));
        }

        if self.statuses.is_empty() {
            return Err(workflow_err(format!(
                "workflow `{}`: must declare at least one status",
                self.name
            )));
        }

        // Status ids: non-empty + unique. Linear-scan dup detection keeps
        // the error message deterministic (first dup wins). Names are the
        // user-facing display label — required non-empty but allowed to
        // collide between statuses since they aren't referenced by
        // anything stable.
        let mut seen: Vec<&str> = Vec::with_capacity(self.statuses.len());
        for st in &self.statuses {
            if st.id.trim().is_empty() {
                return Err(workflow_err(format!(
                    "workflow `{}`: status id must not be empty",
                    self.name
                )));
            }
            if st.name.trim().is_empty() {
                return Err(workflow_err(format!(
                    "workflow `{}`: status `{}`: name must not be empty",
                    self.name, st.id
                )));
            }
            if seen.contains(&st.id.as_str()) {
                return Err(workflow_err(format!(
                    "workflow `{}`: duplicate status id `{}`",
                    self.name, st.id
                )));
            }
            seen.push(st.id.as_str());

            // The two-field rule: a status owned by `agent` must name the
            // agent that runs it. Bare `owner: agent` is migrated by
            // [`convert_raw_workflow`] for the categories where a default
            // exists (`ready`, `active`) — anything that reaches `validate`
            // without an `agent:` set is an authoring bug.
            if matches!(st.owner, Owner::Agent) && st.agent.is_none() {
                return Err(workflow_err(format!(
                    "workflow `{}`: status `{}` has owner: agent but no agent: field \
                     — which agent should run here?",
                    self.name, st.id,
                )));
            }
        }

        if let Some(init) = self.initial_status.as_deref() {
            if self.status(init).is_none() {
                return Err(workflow_err(format!(
                    "workflow `{}`: initial_status `{}` does not match any declared status id",
                    self.name, init
                )));
            }
        }

        if let Some(tr) = &self.transitions {
            let mut seen: BTreeMap<(&str, &str), ()> = BTreeMap::new();
            for t in tr {
                if self.status(&t.from).is_none() {
                    return Err(workflow_err(format!(
                        "workflow `{}`: transition `{} -> {}` from undeclared status id `{}`",
                        self.name, t.from, t.to, t.from
                    )));
                }
                if self.status(&t.to).is_none() {
                    return Err(workflow_err(format!(
                        "workflow `{}`: transition `{} -> {}` targets undeclared status id `{}`",
                        self.name, t.from, t.to, t.to
                    )));
                }
                let key = (t.from.as_str(), t.to.as_str());
                if seen.insert(key, ()).is_some() {
                    return Err(workflow_err(format!(
                        "workflow `{}`: duplicate transition `{} -> {}`",
                        self.name, t.from, t.to
                    )));
                }
                // A result workflow has no branch for these actions to act on.
                if self.produces == Some(Produces::Result) {
                    if let Some(action) = t.actions.iter().find(|a| a.needs_branch()) {
                        return Err(workflow_err(format!(
                            "workflow `{}`: transition `{} -> {}` runs `{action}`, but \
                             `produces: result` hands off no branch. Remove `{action}` from the \
                             transition, or set `produces: changes`",
                            self.name, t.from, t.to
                        )));
                    }
                }
            }
        }

        if let Some(git) = &self.git {
            git.validate_branch_exclusivity(&format!("workflow `{}`", self.name))?;
            if let Some(prefix) = &git.branch_prefix {
                if !prefix.contains("{{") {
                    validate_branch_prefix(prefix).map_err(|e| {
                        workflow_err(format!(
                            "workflow `{}`: git.branch_prefix `{}` is invalid: {e}",
                            self.name, prefix
                        ))
                    })?;
                }
            }
            // A literal `git.branch` (no `{{var}}`) is validated here; a
            // template is checked after rendering in the branch resolver.
            if let Some(branch) = &git.branch {
                if !branch.contains("{{") {
                    crate::validate_branch(branch).map_err(|e| {
                        workflow_err(format!(
                            "workflow `{}`: git.branch `{}` is invalid: {e}",
                            self.name, branch
                        ))
                    })?;
                }
            }

            // Every `{{var}}` in `base_branch` resolves against the task's
            // frontmatter params at dispatch (see [`Workflow::resolve_git`]):
            // unlike `git.branch`, no `{{id}}` / `{{github_user}}` context is
            // injected. So each placeholder MUST be a declared required task
            // field, or a task that omits it silently produces an unresolved
            // base branch at dispatch. Reject the mismatch here — the static
            // counterpart to the runtime dispatch-refuse.
            if let Some(base_branch) = &git.base_branch {
                for var in crate::extract_placeholders(base_branch) {
                    if !self.required_params.iter().any(|p| p == &var) {
                        return Err(workflow_err(format!(
                            "workflow `{}`: git.base_branch references `{{{{{var}}}}}` but `{var}` \
                             is not a required task field — add `{var}` to the workflow's \
                             `required_params:` so tasks must carry it",
                            self.name,
                        )));
                    }
                }
            }
        }

        Ok(())
    }

    /// Resolve a parsed-but-unfilled workflow against a [`ProjectStatuses`]
    /// loaded from `workflows/statuses.yaml`. Fills in each status's
    /// `name` + `category` from the project-wide source of truth, errors
    /// if a workflow declares an `id` the project doesn't know about, and
    /// runs [`Workflow::validate`] afterward.
    ///
    /// The error for an unknown id includes the full list of available
    /// ids — the user contract documented in `Plans/shared-statuses.md`
    /// (Loader validation rules).
    pub fn resolve_against(mut self, statuses: &crate::ProjectStatuses) -> crate::Result<Self> {
        for st in &mut self.statuses {
            let known = statuses.get(&st.id).ok_or_else(|| {
                let available = statuses
                    .ids()
                    .iter()
                    .map(|s| format!("`{s}`"))
                    .collect::<Vec<_>>()
                    .join(", ");
                match statuses.managed_by {
                    // The catalog is a tracker's states: the fix is the
                    // workflow, not statuses.yaml (which a re-sync rewrites).
                    Some(tracker) => workflow_err(format!(
                        "workflow `{wf}`: status `{id}` is not one of the {tracker} team's \
                         statuses (statuses are managed by {tracker}; available: {available}). \
                         Point the workflow at one of those, or run `shelbi tracker {token} \
                         sync --rewrite-workflows` to map it by category",
                        wf = self.name,
                        id = st.id,
                        token = tracker.as_str(),
                    )),
                    None => workflow_err(format!(
                        "workflow `{wf}`: status id `{id}` is not declared in \
                         `workflows/statuses.yaml` (available: {available})",
                        wf = self.name,
                        id = st.id,
                    )),
                }
            })?;
            st.name = known.name.clone();
            st.category = known.category;
        }
        self.validate()?;
        Ok(self)
    }

    /// Probe the raw YAML form of this workflow for inline `name:` or
    /// `category:` fields under any `statuses:` entry. Used by the
    /// loader to enforce "once `statuses.yaml` is in place, workflow
    /// files must use the reference-only form."
    ///
    /// Returns the list of status ids that still carry inline identity
    /// fields, paired with which field(s) were present. Empty when the
    /// file is in the new (reference-only) form.
    pub fn inline_identity_fields(yaml: &str) -> crate::Result<Vec<InlineIdentityField>> {
        let value: yaml_serde::Value = yaml_serde::from_str(yaml)?;
        let mut out = Vec::new();
        let Some(statuses) = value
            .get(yaml_serde::Value::String("statuses".into()))
            .and_then(|v| v.as_sequence())
        else {
            return Ok(out);
        };
        for entry in statuses {
            let (has_name, has_category) = Status::parse_presence(entry);
            if !has_name && !has_category {
                continue;
            }
            let id = entry
                .get(yaml_serde::Value::String("id".into()))
                .and_then(|v| v.as_str())
                .or_else(|| {
                    entry
                        .get(yaml_serde::Value::String("name".into()))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("?")
                .to_string();
            out.push(InlineIdentityField {
                id,
                has_name,
                has_category,
            });
        }
        Ok(out)
    }

    /// Resolve this workflow's `git:` block against a task's
    /// frontmatter params, returning a fully substituted [`GitConfig`].
    ///
    /// Returns `Ok(None)` when the workflow has no `git:` block — the
    /// caller should fall back to project-level git defaults.
    /// Returns `Err(Error::MissingTaskParams)` listing every unresolved
    /// `{{key}}` across every git field (one error per workflow, even
    /// when multiple keys are missing) so the user can fix the task's
    /// frontmatter in a single edit. See `Plans/workflows.md` §12.
    pub fn resolve_git(
        &self,
        params: &BTreeMap<String, String>,
    ) -> crate::Result<Option<GitConfig>> {
        let Some(git) = &self.git else {
            return Ok(None);
        };
        let mut missing: Vec<String> = Vec::new();
        let base_branch = git
            .base_branch
            .as_ref()
            .map(|s| substitute_placeholders(s, params, &mut missing));
        let branch_prefix = git
            .branch_prefix
            .as_ref()
            .map(|s| substitute_placeholders(s, params, &mut missing));
        if !missing.is_empty() {
            return Err(Error::MissingTaskParams {
                workflow: self.name.clone(),
                params: missing,
            });
        }
        Ok(Some(GitConfig {
            base_branch,
            // `branch` is a full-name template that resolves against an
            // augmented context (`{{github_user}}`, `{{id}}`) the branch
            // resolver supplies — not just the task params available here.
            // Pass it through raw so this substitution pass never records
            // those vars as "missing"; `branch::branch_name_for_task`
            // renders it with the full context.
            branch: git.branch.clone(),
            branch_prefix,
            merge_strategy: git.merge_strategy,
            // The host is the project's to say (see `GitConfig::host`).
            host: None,
        }))
    }

    /// Resolve the `target:` override on the `from -> to` transition,
    /// substituting `{{key}}` placeholders from the task's frontmatter
    /// params — the branch a `merge` / `open_pr` action on this edge
    /// should land on.
    ///
    /// Returns `Ok(None)` when the edge is undeclared or declares no
    /// `target:`; the caller then falls back to the merge/open_pr default
    /// (the workflow's resolved `git.base_branch`, or the project base).
    /// Returns `Err(Error::MissingTaskParams)` listing every unresolved
    /// `{{key}}` when the target names a param the task doesn't provide,
    /// mirroring [`Workflow::resolve_git`] so a caller can report the git
    /// block and the transition target with one error shape.
    pub fn resolve_transition_target(
        &self,
        from: &str,
        to: &str,
        params: &BTreeMap<String, String>,
    ) -> crate::Result<Option<String>> {
        let Some(target) = self.transition(from, to).and_then(|t| t.target.as_deref()) else {
            return Ok(None);
        };
        let mut missing: Vec<String> = Vec::new();
        let resolved = substitute_placeholders(target, params, &mut missing);
        if !missing.is_empty() {
            return Err(Error::MissingTaskParams {
                workflow: self.name.clone(),
                params: missing,
            });
        }
        Ok(Some(resolved))
    }

    /// The branch a `merge` / `open_pr` on the `from -> to` edge lands on:
    /// the edge's own `target:`, else the workflow's resolved
    /// `git.base_branch`. `Ok(None)` means the primitive's own default (the
    /// project base) wins. The `git.base_branch` fallback is resolved only
    /// when the edge declares an action that takes a target, so an
    /// unresolvable placeholder can't fail an edge that never needed it.
    ///
    /// The transition executor uses this for every edge it runs; the diff
    /// view asks [`Self::merge_target`], which is this on the merge edge.
    pub fn effective_target(
        &self,
        from: &str,
        to: &str,
        params: &BTreeMap<String, String>,
    ) -> crate::Result<Option<String>> {
        if let Some(target) = self.resolve_transition_target(from, to, params)? {
            return Ok(Some(target));
        }
        let needs_target = self
            .actions_for_transition(from, to)
            .iter()
            .any(|a| matches!(a, TransitionAction::Merge | TransitionAction::OpenPr));
        if !needs_target {
            return Ok(None);
        }
        Ok(self.resolve_git(params)?.and_then(|g| g.base_branch))
    }

    /// The branch a task on this workflow merges into: [`Self::effective_target`]
    /// on the first edge that merges (or, with none, the first that opens a
    /// PR), else the resolved `git.base_branch`. `Ok(None)`: the project's base
    /// branch.
    pub fn merge_target(&self, params: &BTreeMap<String, String>) -> crate::Result<Option<String>> {
        let transitions = self.transitions.as_deref().unwrap_or(&[]);
        let edge = [TransitionAction::Merge, TransitionAction::OpenPr]
            .iter()
            .find_map(|action| transitions.iter().find(|t| t.actions.contains(action)));
        match edge {
            Some(t) => self.effective_target(&t.from, &t.to, params),
            None => Ok(self.resolve_git(params)?.and_then(|g| g.base_branch)),
        }
    }
}

/// What a workflow's issues hand off for review: the `produces:` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Produces {
    /// Changes to the project's files.
    Changes,
    /// A written result: no branch, commit, PR or merge.
    Result,
}

impl Produces {
    /// The spelling in a workflow file.
    pub fn as_str(self) -> &'static str {
        match self {
            Produces::Changes => "changes",
            Produces::Result => "result",
        }
    }
}

impl std::fmt::Display for Produces {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Something a workflow can't do without: one entry of its `requires:` list.
/// Ordered from least to most, as each implies the ones before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Requirement {
    /// A Git repository: branches and merges.
    Git,
    /// A remote to push branches to.
    Remote,
    /// GitHub: pull requests and CI.
    Github,
}

impl Requirement {
    /// The spelling in a workflow file.
    pub fn as_str(self) -> &'static str {
        match self {
            Requirement::Git => "git",
            Requirement::Remote => "remote",
            Requirement::Github => "github",
        }
    }

    /// What it is, for a sentence: "needs GitHub".
    pub fn label(self) -> &'static str {
        match self {
            Requirement::Git => "Git",
            Requirement::Remote => "a remote",
            Requirement::Github => "GitHub",
        }
    }
}

impl std::fmt::Display for Requirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for Workflow {
    /// Custom deserializer: route through [`RawWorkflow`] so the lenient
    /// status schema (legacy `owner: <name>` rewrites, optional id/name
    /// fallback) applies whenever a Workflow is read from YAML —
    /// including the `yaml_serde::to_string` → `yaml_serde::from_str`
    /// round-trip the round-trip tests rely on. Direct callers that
    /// want the migration warning surfaced must use
    /// [`Workflow::from_yaml_str_with_diagnostics`]; this path runs the
    /// migration silently.
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let raw = RawWorkflow::deserialize(d)?;
        let (wf, _diags) = convert_raw_workflow(raw).map_err(serde::de::Error::custom)?;
        Ok(wf)
    }
}

/// The canonical six-status default workflow shipped with every new
/// project. The constructor that drops `workflows/default.yaml` into a
/// fresh project should serialize this. Matches the table in
/// `Plans/agents-workspaces.md` §4 — Backlog/Review delegate to the
/// orchestrator agent when Zen is on, Todo always dispatches to the
/// orchestrator, InProgress hands off to the developer agent, and the
/// terminal Done/Canceled lanes have no automation path.
pub fn default_workflow() -> Workflow {
    Workflow {
        name: "default".to_string(),
        description: Some("The standard one-track flow shipped with every project.".to_string()),
        produces: None,
        requires: Vec::new(),
        statuses: vec![
            Status {
                id: "backlog".into(),
                name: "Backlog".into(),
                category: StatusCategory::Backlog,
                owner: Owner::User,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "todo".into(),
                name: "Todo".into(),
                category: StatusCategory::Ready,
                owner: Owner::Agent,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "in-progress".into(),
                name: "In Progress".into(),
                category: StatusCategory::Active,
                owner: Owner::Agent,
                agent: Some("developer".into()),
                tags: Vec::new(),
            },
            Status {
                id: "review".into(),
                name: "Review".into(),
                category: StatusCategory::Handoff,
                owner: Owner::User,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "done".into(),
                name: "Done".into(),
                category: StatusCategory::Done,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
            Status {
                id: "canceled".into(),
                name: "Canceled".into(),
                category: StatusCategory::Archived,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
        ],
        initial_status: None,
        // Default workflow ships *without* explicit transitions so the
        // on-disk `default.yaml` stays lean and matches what existing
        // projects already have after Phase 1's migration. Generic code
        // (Zen Mode, action-based confidence bar) treats a workflow with
        // no transitions declared as the legacy 5-status flow — see
        // [`Workflow::fires_merge_bar`].
        transitions: None,
        required_params: Vec::new(),
        git: None,
        zen: None,
        review: None,
        default_estimate: None,
        tracked: true,
    }
}

/// The default shipped workflow: normal branch work with a review gate.
///
/// A task branches off `main` as `task/<id>`, moves
/// backlog → todo → in-progress → review → done, and squash-merges to `main`
/// on accept. The `review` status is served on a `review`-tagged workspace by
/// the Reviewer agent (the `review` loader), which stands up the running app
/// for a human to click through. It opens exactly **one** PR — on
/// `in-progress -> review` — which is the review surface and, when accepted,
/// what lands on `main`.
///
/// A `task`'s own branch (`task/<id>`) doubles as the parent branch that
/// [`subtask_workflow`] subtasks target and merge into, so no separate
/// umbrella workflow is needed. Serialized to `workflows/task.yaml` by
/// `shelbi init`; see `Plans/default-install-experience-workflows-and-agents.md`.
pub fn task_workflow() -> Workflow {
    Workflow {
        name: crate::TASK_WORKFLOW_NAME.to_string(),
        description: Some(
            "Branch work with a review gate: the default track shipped with every project."
                .to_string(),
        ),
        produces: None,
        requires: Vec::new(),
        statuses: vec![
            Status {
                id: "backlog".into(),
                name: "Backlog".into(),
                category: StatusCategory::Backlog,
                owner: Owner::User,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "todo".into(),
                name: "Todo".into(),
                category: StatusCategory::Ready,
                owner: Owner::Agent,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "in-progress".into(),
                name: "In Progress".into(),
                category: StatusCategory::Active,
                owner: Owner::Agent,
                agent: Some("developer".into()),
                tags: Vec::new(),
            },
            Status {
                id: "review".into(),
                name: "Review".into(),
                category: StatusCategory::Handoff,
                owner: Owner::User,
                // The Reviewer agent (the `review` loader) serves the branch on
                // a `review`-tagged workspace so a human can run it.
                agent: Some("review".into()),
                tags: vec!["review".into()],
            },
            Status {
                id: "done".into(),
                name: "Done".into(),
                category: StatusCategory::Done,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
            Status {
                id: "canceled".into(),
                name: "Canceled".into(),
                category: StatusCategory::Archived,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
        ],
        initial_status: None,
        transitions: Some(vec![
            transition(
                "in-progress",
                "review",
                &[TransitionAction::PushBranch, TransitionAction::OpenPr],
            ),
            // Push the branch to origin first (recoverable if the merge is
            // wrong-base, and satisfies `merge`'s origin requirement), then
            // squash-merge to main. No eager `delete_branch` — the merged
            // branch is swept separately, so a bad merge stays recoverable.
            transition(
                "review",
                "done",
                &[TransitionAction::PushBranch, TransitionAction::Merge],
            ),
            transition(
                "in-progress",
                "canceled",
                &[TransitionAction::ClosePr, TransitionAction::DeleteBranch],
            ),
            transition(
                "review",
                "canceled",
                &[TransitionAction::ClosePr, TransitionAction::DeleteBranch],
            ),
        ]),
        // `base_branch: main` is a literal — no `{{var}}`, so no required
        // task fields.
        required_params: Vec::new(),
        git: Some(GitConfig {
            host: None,
            base_branch: Some("main".into()),
            // Full-name template: `<github_user>/<id>`, e.g. `jlong/fix-login`.
            // Rendered by the branch resolver against `{{github_user}}` (the
            // authenticated GitHub login) and `{{id}}` (the task id).
            branch: Some("{{github_user}}/{{id}}".into()),
            branch_prefix: None,
            merge_strategy: crate::MergeStrategy::Squash,
        }),
        zen: None,
        review: None,
        default_estimate: None,
        tracked: true,
    }
}

/// The shipped subtask workflow: a piece of a parent [`task_workflow`] task,
/// done on its own branch with **no PR and no review**.
///
/// A subtask names its parent task's id in its `task:` frontmatter field; the
/// templated `base_branch: task/{{task}}` resolves to the parent task's branch
/// so the subtask branches from — and squash-merges directly into — that
/// branch, never `main`. Its work surfaces only on the parent task's single
/// PR. Handoff-less by design: it declares no `handoff` status, so the hub
/// poller auto-advances a finished worker straight to `done`, firing the merge
/// into the parent branch. Serialized to `workflows/subtask.yaml` by
/// `shelbi init`; see `Plans/default-install-experience-workflows-and-agents.md`.
pub fn subtask_workflow() -> Workflow {
    Workflow {
        name: crate::SUBTASK_WORKFLOW_NAME.to_string(),
        description: Some(
            "A piece of a parent task, squash-merged into the parent's branch with no PR or review."
                .to_string(),
        ),
        produces: None,
        requires: Vec::new(),
        statuses: vec![
            Status {
                id: "backlog".into(),
                name: "Backlog".into(),
                category: StatusCategory::Backlog,
                owner: Owner::User,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "todo".into(),
                name: "Todo".into(),
                category: StatusCategory::Ready,
                owner: Owner::Agent,
                agent: Some("orchestrator".into()),
                tags: Vec::new(),
            },
            Status {
                id: "in-progress".into(),
                name: "In Progress".into(),
                category: StatusCategory::Active,
                owner: Owner::Agent,
                agent: Some("developer".into()),
                tags: Vec::new(),
            },
            Status {
                id: "done".into(),
                name: "Done".into(),
                category: StatusCategory::Done,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
            Status {
                id: "canceled".into(),
                name: "Canceled".into(),
                category: StatusCategory::Archived,
                owner: Owner::User,
                agent: None,
                tags: Vec::new(),
            },
        ],
        initial_status: None,
        transitions: Some(vec![
            // Push the branch to origin first (recoverable if the merge is
            // wrong-base, and satisfies `merge`'s origin requirement), then
            // squash-merge into the parent task's branch. `push_branch` only
            // pushes — it opens no PR — so a subtask still never opens its own
            // PR. No eager `delete_branch`: the merged subtask branch is swept
            // when the umbrella task merges, keeping a bad merge recoverable.
            transition(
                "in-progress",
                "done",
                &[TransitionAction::PushBranch, TransitionAction::Merge],
            ),
            transition("in-progress", "canceled", &[TransitionAction::DeleteBranch]),
        ]),
        // `base_branch: task/{{task}}` interpolates the parent task's id from
        // the subtask's `task:` frontmatter — declare it required so a subtask
        // that omits it is caught up front, and so [`Workflow::validate`]
        // accepts the templated base branch.
        required_params: vec!["task".into()],
        git: Some(GitConfig {
            host: None,
            // Interpolated from the subtask's `task:` frontmatter (the parent
            // task's id) at dispatch — see [`Workflow::resolve_git`].
            base_branch: Some("task/{{task}}".into()),
            // Full-name template: `subtask/<id>`, e.g. `subtask/add-csv-export`.
            // Deliberately omits `{{github_user}}` — the old `branch_prefix`
            // path never prepended the login, so the generated branch stays
            // `subtask/<id>`. Rendered by the branch resolver against `{{id}}`.
            branch: Some("subtask/{{id}}".into()),
            branch_prefix: None,
            merge_strategy: crate::MergeStrategy::Squash,
        }),
        zen: None,
        review: None,
        default_estimate: None,
        tracked: true,
    }
}

/// The shipped research workflow: a question, an investigation or a plan, whose
/// issues hand off a written result (`produces: result`) with **no branch,
/// commit, PR or merge**.
///
/// Its two forward edges are declared with nothing to run. `produces: result`
/// needs no `transitions:`, but a Shelbi from before that key ignores it and
/// reads the edges instead: a block where none pushes, opens a PR or merges
/// means the same thing there ([`Workflow::inferred_produces`]), while a missing
/// block would refuse the handoff for having no commits.
///
/// `review` names no agent and no tags, because a result opens as a card, not
/// on a review workspace. It sets no `git:` block, so the workspace checks out
/// the project's own base. Serialized to `workflows/research.yaml` when a
/// project is created; see `Plans/standalone-project-workflows.md`.
pub fn research_workflow() -> Workflow {
    let status = |id: &str, name: &str, category, owner, agent: Option<&str>| Status {
        id: id.into(),
        name: name.into(),
        category,
        owner,
        agent: agent.map(Into::into),
        tags: Vec::new(),
    };
    Workflow {
        name: crate::RESEARCH_WORKFLOW_NAME.to_string(),
        description: Some(
            "Questions, investigations and plans: hands off a written result, with no branch, PR or merge."
                .to_string(),
        ),
        produces: Some(Produces::Result),
        requires: Vec::new(),
        statuses: vec![
            status("backlog", "Backlog", StatusCategory::Backlog, Owner::User, Some("orchestrator")),
            status("todo", "Todo", StatusCategory::Ready, Owner::Agent, Some("orchestrator")),
            status("in-progress", "In Progress", StatusCategory::Active, Owner::Agent, Some("developer")),
            status("review", "Review", StatusCategory::Handoff, Owner::User, None),
            status("done", "Done", StatusCategory::Done, Owner::User, None),
            status("canceled", "Canceled", StatusCategory::Archived, Owner::User, None),
        ],
        initial_status: None,
        transitions: Some(vec![
            transition("in-progress", "review", &[]),
            transition("review", "done", &[]),
        ]),
        required_params: Vec::new(),
        git: None,
        zen: None,
        review: None,
        default_estimate: None,
        tracked: true,
    }
}

/// Build a [`Transition`] with just `from`/`to`/`actions` set — the shipped
/// workflows declare no `target:`, `run:`, or `ready:` overrides, so this
/// keeps [`task_workflow`] / [`subtask_workflow`] / [`research_workflow`]
/// readable.
fn transition(from: &str, to: &str, actions: &[TransitionAction]) -> Transition {
    Transition {
        from: from.to_string(),
        to: to.to_string(),
        actions: actions.to_vec(),
        target: None,
        run: Vec::new(),
        ready: None,
        ready_timeout: None,
        url: None,
    }
}

// ---------------------------------------------------------------------------
// Status

/// One step in a workflow.
///
/// `id` is the stable identifier — referenced from task frontmatter and
/// from [`Workflow::transitions`]; conventional form is lowercase
/// kebab-case (`backlog`, `in-progress`). Renaming `id` invalidates
/// every transition and task that references it, so it's intended to be
/// frozen at workflow-creation time.
///
/// `name` is the user-facing display label rendered in CLI listings and
/// the Kanban column header. Free to change without invalidating any
/// references — display lives here, stable references live in `id`.
///
/// `owner` is whose responsibility this status is when automation is
/// off — strict `user | agent`. `agent` is the optional name of the
/// agent the orchestrator dispatches to when automation is on; it
/// references a directory under the project's `agents/` workspace. A
/// `user`-owned status may still set `agent:` to declare "under Zen,
/// this agent can do the work without me"; a terminal status (Done /
/// Canceled) leaves it `None` to declare "no automation here, period."
///
/// On the wire `id` and `name` are both first-class fields. For
/// backward compatibility with workflow YAMLs that pre-date the split,
/// the deserializer accepts either field alone and uses it for both —
/// see [`convert_raw_workflow`].
///
/// `agent` is the optional per-workflow agent assignment — when set,
/// the orchestrator dispatches a task in this status to a worker
/// running that agent's prompt. The same status id can carry different
/// `agent` values across workflows; identity (`name`, `category`,
/// ordering) is project-wide and lives in `workflows/statuses.yaml`
/// (loaded via [`Workflow::resolve_against`] when the loader joins the
/// two files).
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Status {
    pub id: String,
    pub name: String,
    pub category: StatusCategory,
    pub owner: Owner,
    /// Which agent runs this status when automation is on. `None` means
    /// no automation path even under Zen. See module-level docs for the
    /// owner / agent split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Required workspace tags for this status: the orchestrator/dispatch
    /// and review-load routing pick a *free* workspace whose
    /// [effective tags](crate::Project::effective_tags) are a superset of
    /// this set (set-AND). An empty set means "any free workspace" — the
    /// historical default. Accepts a scalar `tag:` alias and a bare-string
    /// `tags:` value as shorthand for a one-element list. Elided from the
    /// wire form when empty.
    #[serde(
        default,
        alias = "tag",
        deserialize_with = "crate::model::de_string_or_seq",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub tags: Vec<String>,
}

impl serde::Serialize for Status {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        // Post-migration on-disk shape: `id` + `owner` + optional
        // `agent` only. `name` and `category` belong to
        // `workflows/statuses.yaml`; emitting them here would duplicate
        // the source of truth and re-introduce the conflict class the
        // split was designed to eliminate. The loader's
        // [`Workflow::resolve_against`] step fills both back in on
        // read.
        use serde::ser::SerializeMap;
        let len = 2 + usize::from(self.agent.is_some()) + usize::from(!self.tags.is_empty());
        let mut m = s.serialize_map(Some(len))?;
        m.serialize_entry("id", &self.id)?;
        // `owner` round-trips through the `Owner` enum's snake_case
        // representation — call the existing Serialize impl by
        // reference so we don't have to duplicate the wire form here.
        m.serialize_entry("owner", &self.owner)?;
        if let Some(agent) = &self.agent {
            m.serialize_entry("agent", agent)?;
        }
        // Required routing tags — emitted only when non-empty so a
        // tag-less status round-trips to the same lean `id`/`owner` form.
        if !self.tags.is_empty() {
            m.serialize_entry("tags", &self.tags)?;
        }
        m.end()
    }
}

impl Status {
    /// Re-parse the raw on-disk form of a single status entry so the
    /// loader can detect "this workflow file still carries inline `name:`
    /// or `category:` after migration" — see
    /// [`Workflow::inline_identity_fields`]. The check needs the
    /// presence bits the regular [`Deserialize`] impl throws away.
    pub(crate) fn parse_presence(value: &yaml_serde::Value) -> (bool, bool) {
        let m = match value {
            yaml_serde::Value::Mapping(m) => m,
            _ => return (false, false),
        };
        let has_name = m
            .get(yaml_serde::Value::String("name".into()))
            .map(|v| !v.is_null())
            .unwrap_or(false);
        let has_category = m
            .get(yaml_serde::Value::String("category".into()))
            .map(|v| !v.is_null())
            .unwrap_or(false);
        (has_name, has_category)
    }
}

// ---------------------------------------------------------------------------
// StatusCategory

/// Closed semantic vocabulary the orchestrator, Zen Mode, and event-log
/// reactions speak in. Status *names* are user-customizable; categories
/// are not — generic code keys off the category so a workflow that
/// renames `Review` to `QA` still triggers the auto-merge rule.
///
/// See `Plans/workflows.md` §1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatusCategory {
    /// Not yet ready for work — triage stage.
    Backlog,
    /// Ready to be picked up by whoever owns it.
    Ready,
    /// Owner is working on it now.
    Active,
    /// One owner has finished their part; another's input is required next.
    Handoff,
    /// Terminal state — accepted, shipped.
    Done,
    /// Terminal — closed without shipping (cancelled, won't fix, duplicate, etc.).
    Archived,
}

impl StatusCategory {
    /// Stable snake_case spelling used on the wire (events log line shape,
    /// YAML config). Matches the serde rename so callers don't have to
    /// round-trip through serde to format a single value.
    pub fn as_str(self) -> &'static str {
        match self {
            StatusCategory::Backlog => "backlog",
            StatusCategory::Ready => "ready",
            StatusCategory::Active => "active",
            StatusCategory::Handoff => "handoff",
            StatusCategory::Done => "done",
            StatusCategory::Archived => "archived",
        }
    }
}

impl std::fmt::Display for StatusCategory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for StatusCategory {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s.trim() {
            "backlog" => Ok(StatusCategory::Backlog),
            "ready" => Ok(StatusCategory::Ready),
            "active" => Ok(StatusCategory::Active),
            "handoff" => Ok(StatusCategory::Handoff),
            "done" => Ok(StatusCategory::Done),
            "archived" => Ok(StatusCategory::Archived),
            other => Err(crate::Error::Other(format!(
                "unknown status category: {other}"
            ))),
        }
    }
}

// ---------------------------------------------------------------------------
// Owner

/// Who is expected to act when a task sits in a given status — when
/// automation is *off*.
///
/// - `User` keeps the task waiting; the orchestrator does not dispatch.
/// - `Agent` makes the task eligible for auto-dispatch onto a free workspace.
///
/// The closed vocabulary is intentional. The orthogonal "which agent
/// runs this when Zen is on" question lives in [`Status::agent`] — see
/// module-level docs for the split.
///
/// `Plans/workflows.md` §6 explicitly rejects a third "either" value — a
/// task is either work for a workspace or work for the user. If the user
/// wants to grab an agent-owned task, they reassign it through the
/// normal CLI/TUI; no schema field is needed for that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Owner {
    User,
    Agent,
}

/// Default agent name dispatched for a status whose legacy YAML used
/// bare `owner: agent` on a `ready`-category status. Matches the
/// `agents/orchestrator/` workspace materialized by `shelbi init`.
const DEFAULT_READY_AGENT: &str = "orchestrator";

/// Same idea as [`DEFAULT_READY_AGENT`] but for `active`-category
/// statuses, where the developer agent does the work.
const DEFAULT_ACTIVE_AGENT: &str = "developer";

/// One status entry in a workflow file that still carries pre-migration
/// inline identity fields (`name:` and/or `category:`). Returned by
/// [`Workflow::inline_identity_fields`] so the loader can build a "you
/// haven't migrated this status yet" error with the specific fields
/// listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineIdentityField {
    /// Status id (or `name`, if `id` wasn't supplied — pre-split YAMLs
    /// used `name` as the stable identifier).
    pub id: String,
    /// True iff this entry carries a top-level `name:` key.
    pub has_name: bool,
    /// True iff this entry carries a top-level `category:` key.
    pub has_category: bool,
}

// ---------------------------------------------------------------------------
// Transition + TransitionAction

/// One edge in a workflow's action graph. Declares the side-effects that
/// fire when a task moves from `from` to `to`, plus an optional `target:`
/// override for `merge` and `open_pr` actions that should land somewhere
/// other than the workflow's resolved `git.base_branch`. See
/// `Plans/workflows.md` §12.
///
/// The executor that walks a transition's [`actions`](Self::actions) and
/// fires the matching [`crate::TransitionAction`] primitives lives in
/// `shelbi-orchestrator` (`transition::execute_transition`, surfaced as
/// `shelbi action apply-transition`); the [`target`](Self::target)
/// override is substituted for `{{var}}` placeholders by
/// [`Workflow::resolve_transition_target`] before it reaches the
/// `merge` / `open_pr` primitives. Consumers that only read this block
/// (e.g. [`Workflow::is_merge_transition`]) still treat it as a static
/// description of intent, not something that has already run.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Transition {
    /// Stable id ([`Status::id`]) a task moves out of. Must match a
    /// declared status in the enclosing workflow.
    pub from: String,

    /// Stable id ([`Status::id`]) a task moves into. Must match a
    /// declared status in the enclosing workflow.
    pub to: String,

    /// Hub-side actions to run when this transition fires. Order is the
    /// order they execute; failures short-circuit the rest. Empty
    /// (omitted on the wire) means the edge declares no side-effects —
    /// the move is a pure status change.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<TransitionAction>,

    /// Per-transition `merge` / `open_pr` target override. When `None`,
    /// the workflow's resolved `git.base_branch` (or the project
    /// fallback) wins. Useful for multi-hop pipelines: a feature
    /// workflow that merges intermediate work into `develop` here but
    /// ships to `main` on a later transition.
    ///
    /// Stored verbatim; `{{var}}` placeholders are resolved against the
    /// task's frontmatter params by
    /// [`Workflow::resolve_transition_target`] when the executor fires
    /// this edge's `merge` / `open_pr` actions (see the struct-level
    /// note).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,

    /// Shell commands to run, in order, when this edge fires. They execute
    /// in the task's worktree, host-routed via
    /// [`shelbi_ssh::run`](https://docs.rs) on the assigned workspace's
    /// machine, with `$SLOT` / `$SHELBI_TASK` / `$SHELBI_BRANCH` /
    /// `$SHELBI_WORKTREE` / `$SHELBI_MACHINE` exported. They compose with —
    /// and run after — this edge's git [`actions`](Self::actions); a
    /// non-zero exit short-circuits the edge just as a failing action does.
    /// On a hand move along a [non-merge terminal
    /// edge](Workflow::non_merge_terminal_edge) they run first instead, and
    /// gate the move. Teardown is expressed as the `run:` of an exit transition; there is
    /// no separate teardown hook. Empty (omitted on the wire) means no
    /// commands.
    ///
    /// **Blocking mechanic:** each command is run synchronously and must
    /// return promptly. A long-running server therefore has to background
    /// itself (`… &`, `nohup`, a detached tmux pane); the edge is treated
    /// as entered the moment the launcher returns, and [`ready`](Self::ready)
    /// is what marks the server actually up. See the executor in
    /// `shelbi-orchestrator::transition`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run: Vec<String>,

    /// Optional readiness probe: a shell command polled (in the same
    /// worktree/env as [`run`](Self::run)) until it exits 0, or until
    /// [`ready_timeout`](Self::ready_timeout) elapses. Used after a `run:`
    /// launches a server to block until it answers. `None` means no probe —
    /// the edge is done as soon as the `run:` commands return.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<String>,

    /// How long to poll [`ready`](Self::ready) before giving up, in
    /// seconds on the wire. `None` (the default) means
    /// [`Transition::ready_timeout_or_default`] — 90s. Ignored when `ready`
    /// is unset.
    #[serde(
        default,
        with = "opt_duration_secs",
        skip_serializing_if = "Option::is_none"
    )]
    pub ready_timeout: Option<Duration>,

    /// Reviewable URL for the server this transition's [`run`](Self::run)
    /// stands up — the address the "Open Browser" action in the review
    /// interface opens (e.g. `https://localhost:3000`, or
    /// `http://localhost:$PORT` with the review slot's port substituted).
    /// Sits in the same serve/ready block as `run:`/`ready:` because that's
    /// where the review server is declared; only web projects set it, and
    /// the review sidebar renders the browser action only when it's present.
    /// `$PORT` / `$SLOT` placeholders are substituted against the review
    /// workspace's slot when the action fires (see
    /// [`crate::substitute_review_url`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl Transition {
    /// Default readiness-probe timeout when [`ready_timeout`](Self::ready_timeout)
    /// is unset: 90 seconds.
    pub const DEFAULT_READY_TIMEOUT: Duration = Duration::from_secs(90);

    /// The effective readiness-probe timeout — the explicit
    /// [`ready_timeout`](Self::ready_timeout) or
    /// [`DEFAULT_READY_TIMEOUT`](Self::DEFAULT_READY_TIMEOUT).
    pub fn ready_timeout_or_default(&self) -> Duration {
        self.ready_timeout.unwrap_or(Self::DEFAULT_READY_TIMEOUT)
    }
}

/// One of the six hub-side action primitives the workflow engine can
/// fire. Matches the action set in `Plans/workflows.md` §12 and the
/// functions in `shelbi-orchestrator::actions`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitionAction {
    /// Push the task's branch to origin.
    PushBranch,
    /// Open a PR for the task's branch.
    OpenPr,
    /// Merge the task's branch into its target.
    Merge,
    /// Close any open PR without merging.
    ClosePr,
    /// Delete the local + remote branch.
    DeleteBranch,
    /// Rebase the task's branch onto its parent's current branch.
    Restack,
}

impl TransitionAction {
    /// Whether the action works on commits the issue handed off: pushing,
    /// opening a PR for, merging or rebasing its branch. `close_pr` and
    /// `delete_branch` only clean up.
    pub fn needs_branch(self) -> bool {
        match self {
            TransitionAction::PushBranch
            | TransitionAction::OpenPr
            | TransitionAction::Merge
            | TransitionAction::Restack => true,
            TransitionAction::ClosePr | TransitionAction::DeleteBranch => false,
        }
    }

    /// Stable wire-format spelling. Matches the serde rename so callers
    /// don't need to round-trip through serde to format a single value.
    pub fn as_str(self) -> &'static str {
        match self {
            TransitionAction::PushBranch => "push_branch",
            TransitionAction::OpenPr => "open_pr",
            TransitionAction::Merge => "merge",
            TransitionAction::ClosePr => "close_pr",
            TransitionAction::DeleteBranch => "delete_branch",
            TransitionAction::Restack => "restack",
        }
    }

    /// Every action, in the order the docs list them.
    pub const ALL: [TransitionAction; 6] = [
        TransitionAction::PushBranch,
        TransitionAction::OpenPr,
        TransitionAction::Merge,
        TransitionAction::ClosePr,
        TransitionAction::DeleteBranch,
        TransitionAction::Restack,
    ];

    /// The action read from its [`TransitionAction::as_str`] spelling.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.as_str() == s)
    }

    /// What it does, for a sentence: "Skipped: open pull request".
    pub fn label(self) -> &'static str {
        match self {
            TransitionAction::PushBranch => "push branch",
            TransitionAction::OpenPr => "open pull request",
            TransitionAction::Merge => "merge",
            TransitionAction::ClosePr => "close pull request",
            TransitionAction::DeleteBranch => "delete branch",
            TransitionAction::Restack => "restack",
        }
    }
}

impl std::fmt::Display for TransitionAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

// ---------------------------------------------------------------------------
// WorkflowZenConfig

/// Per-workflow override of the project-level [`crate::ZenConfig`]. Every
/// field is optional so a workflow can pick which dimensions to override
/// — typically `checks:` for a workflow that needs a different test
/// suite, `danger_paths:` to widen or replace the danger-glob set, and
/// `ci_timeout:` for pipelines whose CI takes substantially longer (or
/// shorter) than the project default.
///
/// Use the resolution helpers — [`crate::checks_for_task_in_workflow`],
/// [`crate::ci_timeout_for_workflow`],
/// [`crate::danger_paths_for_workflow`] — to look up the effective value
/// for a (project, workflow, task) triple. Callers should not pattern-
/// match on this struct directly; the helpers handle the "unset → fall
/// back to project" rule in one place.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkflowZenConfig {
    /// Local checks to run before the merge bar — overrides
    /// `project.zen.checks` outright when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checks: Option<ZenChecks>,

    /// CI watch timeout for this workflow — overrides
    /// `project.zen.ci_timeout` when set. Serialized as a number of
    /// seconds, matching the project-level field's wire format.
    #[serde(
        default,
        with = "opt_duration_secs",
        skip_serializing_if = "Option::is_none"
    )]
    pub ci_timeout: Option<Duration>,

    /// Danger-glob list for this workflow — overrides
    /// `project.zen.danger_paths` (including its `extend` / `override`
    /// semantics) when set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub danger_paths: Option<ZenDangerPaths>,

    /// `accept_run: true` lets Zen accept a result issue across an edge that
    /// runs commands (`run:` or `ready:`), such as an approve-then-deploy
    /// `review -> done` edge. Unset (the default), Zen leaves such a card for
    /// a person to accept, because accepting it runs the commands. It has no
    /// project-level counterpart: whether an accept may deploy is the
    /// workflow's call.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub accept_run: bool,
}

impl WorkflowZenConfig {
    /// True iff every override field is unset. A workflow with an
    /// `zen: {}` block parses to this — semantically identical to omitting
    /// the block entirely, but cheap to detect for diagnostics ("you
    /// declared `zen:` but didn't override anything").
    pub fn is_empty(&self) -> bool {
        self.checks.is_none()
            && self.ci_timeout.is_none()
            && self.danger_paths.is_none()
            && !self.accept_run
    }
}

/// Serde adapter for `Option<Duration>` stored as an optional integer
/// number of seconds. Used by [`WorkflowZenConfig::ci_timeout`] so the
/// wire format matches the project-level `zen.ci_timeout` field.
mod opt_duration_secs {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(d: &Option<Duration>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(d) => s.serialize_u64(d.as_secs()),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Duration>, D::Error> {
        let opt = Option::<u64>::deserialize(d)?;
        Ok(opt.map(Duration::from_secs))
    }
}

// ---------------------------------------------------------------------------
// ReviewServe + ResolvedReviewRecipe

/// The workflow-scoped recipe the Review agent runs to boot a branch for a
/// human to click through. Declared under `review:` on the workflow.
///
/// Every command may reference the review slot's port as `$SLOT` (or `$PORT`);
/// shelbi substitutes it before injecting the recipe into the Review agent's
/// dispatch prompt (see [`Workflow::resolved_review_recipe`]). The agent runs
/// the recipe verbatim — it does not auto-detect a framework or re-derive a
/// port.
///
/// Monorepo support falls out for free: each workflow declares its own
/// `workdir` + commands, so two workflows in one repo can serve different
/// subdirectories on the same review slot.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReviewServe {
    /// Subdirectory to run the recipe in, relative to the worktree root
    /// (e.g. `site`). `None` runs at the worktree root.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workdir: Option<String>,

    /// One-shot install/build command that must exit 0 before serving
    /// (e.g. `npm install --no-audit --no-fund`). `None` skips setup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub setup: Option<String>,

    /// The command that starts the dev server, bound to the slot's port via
    /// `$SLOT` (e.g. `npm run dev -- -p $SLOT`). Required — a `review:` block
    /// with no way to serve is meaningless.
    pub serve: String,

    /// Optional readiness probe polled until it exits 0 (e.g.
    /// `curl -sf http://localhost:$SLOT`). `None` means no HTTP probe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ready: Option<String>,

    /// The reviewable URL handed to the human once the server is up (e.g.
    /// `http://localhost:$SLOT`). Also what gates the review interface's
    /// "Open Browser" action (see [`Workflow::review_url_for_status`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// A [`ReviewServe`] recipe with `$SLOT` / `$PORT` substituted to a concrete
/// `port` — the shape injected into the Review agent's dispatch prompt.
/// Produced by [`Workflow::resolved_review_recipe`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedReviewRecipe {
    /// Subdirectory to run in, relative to the worktree root. `None` = root.
    pub workdir: Option<String>,
    /// One-shot setup command (must exit 0 before serving). `None` = skip.
    pub setup: Option<String>,
    /// The resolved serve command.
    pub serve: String,
    /// Optional resolved readiness probe.
    pub ready: Option<String>,
    /// Optional resolved reviewable URL.
    pub url: Option<String>,
    /// The port the placeholders were resolved to, or `None` when the review
    /// workspace had no assigned slot (in which case the strings above still
    /// carry unresolved `$SLOT` / `$PORT` and the agent must stop and report
    /// rather than guess a port).
    pub port: Option<u16>,
}

// ---------------------------------------------------------------------------
// Raw parsing types + legacy migration

/// Lenient raw shape used for YAML deserialization. Every field that
/// went through a legacy form before the two-field split is widened
/// here, then narrowed in [`convert_raw_workflow`]. Direct callers must
/// not depend on this type — it's an internal staging buffer.
#[derive(Deserialize)]
struct RawWorkflow {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    produces: Option<Produces>,
    #[serde(default)]
    requires: Vec<Requirement>,
    statuses: Vec<RawStatus>,
    #[serde(default)]
    initial_status: Option<String>,
    #[serde(default)]
    transitions: Option<Vec<Transition>>,
    #[serde(default)]
    required_params: Vec<String>,
    #[serde(default)]
    git: Option<GitConfig>,
    #[serde(default)]
    zen: Option<WorkflowZenConfig>,
    #[serde(default)]
    review: Option<ReviewServe>,
    #[serde(default, with = "crate::duration::serde_compact::option")]
    default_estimate: Option<std::time::Duration>,
    #[serde(default = "crate::model::default_true")]
    tracked: bool,
}

#[derive(Deserialize)]
struct RawStatus {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// Optional at the wire layer so post-migration workflow YAMLs
    /// (which carry only `id` + `owner` + optional `agent`) parse
    /// without erroring. When missing, [`convert_raw_workflow`]
    /// leaves a `Backlog` sentinel; the loader replaces it with the
    /// real value from `workflows/statuses.yaml` via
    /// [`Workflow::resolve_against`].
    #[serde(default)]
    category: Option<StatusCategory>,
    /// Accepted as any string so legacy named-owner YAMLs can migrate
    /// rather than fail at the type layer. Anything other than `user` /
    /// `agent` becomes `Owner::Agent` + `agent: <raw>` in the conversion
    /// step.
    owner: String,
    #[serde(default)]
    agent: Option<String>,
    /// Required routing tags. Accepts the scalar `tag:` alias and the
    /// bare-string shorthand via [`crate::model::de_string_or_seq`], same
    /// as the machine/workspace tag fields.
    #[serde(
        default,
        alias = "tag",
        deserialize_with = "crate::model::de_string_or_seq"
    )]
    tags: Vec<String>,
    /// Accepted-and-discarded for legacy YAML compatibility; serde reads
    /// it but the conversion step doesn't need it.
    #[serde(default)]
    #[allow(dead_code)]
    description: Option<String>,
}

/// Per-status migration record captured during [`convert_raw_workflow`].
/// Used to format the single bundled deprecation diagnostic returned by
/// [`Workflow::from_yaml_str_with_diagnostics`].
struct StatusMigration {
    status_id: String,
    kind: MigrationKind,
}

enum MigrationKind {
    /// Bare `owner: agent` with no `agent:` field — derived from
    /// category. Only `ready` (→ orchestrator) and `active` (→ developer)
    /// have defaults; other categories error out.
    BareAgentOwner { derived_agent: String },
    /// Legacy `owner: <name>` where `<name>` is something other than
    /// `user` / `agent`. Rewrites to `owner: agent, agent: <name>`.
    NamedOwner { original: String },
}

/// Convert a [`RawWorkflow`] into the public [`Workflow`], applying
/// legacy migrations and collecting per-status diagnostics. The caller
/// is responsible for running [`Workflow::validate`] on the result —
/// `convert_raw_workflow` only handles the parse-layer reshaping, not
/// the cross-reference checks.
fn convert_raw_workflow(raw: RawWorkflow) -> crate::Result<(Workflow, Vec<StatusMigration>)> {
    let mut statuses = Vec::with_capacity(raw.statuses.len());
    let mut migrations = Vec::new();

    for st in raw.statuses {
        let (id, name) = resolve_id_name(st.id, st.name)?;
        // Sentinel when `category:` is absent on the wire — the loader
        // fills it in from `workflows/statuses.yaml` via
        // [`Workflow::resolve_against`] before any validation that
        // depends on the real value runs.
        // Pass the *wire* category (which may be absent) to the owner
        // migration so it can tell "no default for this real category"
        // apart from "category not yet resolved" — see below. The Status
        // struct still gets the sentinel-filled value.
        let (owner, agent, migration) = resolve_owner_agent(&id, &st.owner, st.agent, st.category)?;
        let category = st.category.unwrap_or(StatusCategory::Backlog);
        if let Some(m) = migration {
            migrations.push(m);
        }
        statuses.push(Status {
            id,
            name,
            category,
            owner,
            agent,
            tags: st.tags,
        });
    }

    Ok((
        Workflow {
            name: raw.name,
            description: raw.description,
            produces: raw.produces,
            requires: raw.requires,
            statuses,
            initial_status: raw.initial_status,
            transitions: raw.transitions,
            required_params: raw.required_params,
            git: raw.git,
            zen: raw.zen,
            review: raw.review,
            default_estimate: raw.default_estimate,
            tracked: raw.tracked,
        },
        migrations,
    ))
}

/// Fill in the id↔name fallback for legacy workflow YAMLs that only
/// carried one of the two before the split.
fn resolve_id_name(id: Option<String>, name: Option<String>) -> crate::Result<(String, String)> {
    match (id, name) {
        (Some(id), Some(name)) => Ok((id, name)),
        (Some(id), None) => {
            let n = id.clone();
            Ok((id, n))
        }
        (None, Some(name)) => {
            let i = name.clone();
            Ok((i, name))
        }
        (None, None) => Err(workflow_err(
            "status requires at least one of `id` or `name`",
        )),
    }
}

/// Classify `raw_owner` and decide the post-migration `(owner, agent,
/// migration?)` tuple. The status `id` and `category` are needed for
/// the category-default migration and for diagnostic messages.
fn resolve_owner_agent(
    status_id: &str,
    raw_owner: &str,
    raw_agent: Option<String>,
    category: Option<StatusCategory>,
) -> crate::Result<(Owner, Option<String>, Option<StatusMigration>)> {
    match raw_owner {
        "user" => Ok((Owner::User, raw_agent, None)),
        "agent" => match raw_agent {
            Some(agent) => Ok((Owner::Agent, Some(agent), None)),
            None => {
                // Legacy single-field design. Derive `agent:` from
                // category for the two categories where a default makes
                // sense; everything else is an authoring bug we surface
                // immediately.
                let derived = match category {
                    Some(StatusCategory::Ready) => DEFAULT_READY_AGENT,
                    Some(StatusCategory::Active) => DEFAULT_ACTIVE_AGENT,
                    Some(other) => {
                        return Err(workflow_err(format!(
                            "status `{status_id}` has owner: agent but no agent: field \
                             — which agent should run here? (no category default for `{other}`)",
                        )));
                    }
                    // `category:` was absent on the wire (it gets filled in
                    // later from `workflows/statuses.yaml`), so we can't
                    // derive a default yet and must not blame the sentinel
                    // `backlog` category the loader uses as a placeholder.
                    None => {
                        return Err(workflow_err(format!(
                            "status `{status_id}` has owner: agent but neither an `agent:` \
                             field nor a `category:` to derive a default from — add one",
                        )));
                    }
                };
                Ok((
                    Owner::Agent,
                    Some(derived.to_string()),
                    Some(StatusMigration {
                        status_id: status_id.to_string(),
                        kind: MigrationKind::BareAgentOwner {
                            derived_agent: derived.to_string(),
                        },
                    }),
                ))
            }
        },
        other => {
            // Legacy named-owner design (`owner: alice`). Rewrite to
            // `owner: agent, agent: <name>` so the in-memory
            // representation is strict. A conflicting explicit `agent:`
            // is an authoring bug — refuse to silently pick a winner.
            if let Some(explicit) = raw_agent {
                if explicit != other {
                    return Err(workflow_err(format!(
                        "status `{status_id}`: legacy named owner `{other}` conflicts with \
                         explicit `agent: {explicit}` — drop one",
                    )));
                }
            }
            Ok((
                Owner::Agent,
                Some(other.to_string()),
                Some(StatusMigration {
                    status_id: status_id.to_string(),
                    kind: MigrationKind::NamedOwner {
                        original: other.to_string(),
                    },
                }),
            ))
        }
    }
}

/// Bundle every per-status migration into one human-readable warning
/// the loader can drop straight onto stderr. One warning per workflow
/// — even if multiple statuses migrated — keeps the noise floor low.
fn format_legacy_warning(workflow_name: &str, migrations: &[StatusMigration]) -> String {
    let mut buf = format!(
        "workflow `{workflow_name}` uses the legacy single-field owner form; \
         update to the two-field form (`owner: <user|agent>` + optional `agent: <name>`):"
    );
    for m in migrations {
        match &m.kind {
            MigrationKind::BareAgentOwner { derived_agent } => {
                buf.push_str(&format!(
                    "\n  - status `{id}`: bare `owner: agent` migrated to `owner: agent, agent: {derived_agent}` (derived from category)",
                    id = m.status_id,
                ));
            }
            MigrationKind::NamedOwner { original } => {
                buf.push_str(&format!(
                    "\n  - status `{id}`: legacy `owner: {original}` rewrote to `owner: agent, agent: {original}`",
                    id = m.status_id,
                ));
            }
        }
    }
    buf
}

// ---------------------------------------------------------------------------
// Review URL substitution

/// Resolve the concrete URL the review interface's "Open Browser" action
/// should open, given a configured [`Transition::url`] template and the
/// review slot's port. Substitutes the `$PORT` / `$SLOT` / `${PORT}` /
/// `${SLOT}` placeholders (both spellings) with `port`; a `None` port
/// leaves any placeholder untouched (the literal template is returned, so
/// a fixed URL like `https://localhost:3000` round-trips unchanged).
pub fn substitute_review_url(template: &str, port: Option<u16>) -> String {
    let Some(port) = port else {
        return template.to_string();
    };
    let p = port.to_string();
    template
        .replace("${PORT}", &p)
        .replace("$PORT", &p)
        .replace("${SLOT}", &p)
        .replace("$SLOT", &p)
}

// ---------------------------------------------------------------------------
// Error helper

fn workflow_err(msg: impl Into<String>) -> Error {
    Error::InvalidWorkflow(msg.into())
}

// ---------------------------------------------------------------------------
// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MergeStrategy;

    const DEFAULT_YAML: &str = r#"
name: default
description: |
  Six-status default.
statuses:
  - { id: backlog,     name: Backlog,    category: backlog,  owner: user,  agent: orchestrator }
  - { id: todo,        name: Todo,       category: ready,    owner: agent, agent: orchestrator }
  - { id: in-progress, name: InProgress, category: active,   owner: agent, agent: developer    }
  - { id: review,      name: Review,     category: handoff,  owner: user,  agent: orchestrator }
  - { id: done,        name: Done,       category: done,     owner: user  }
  - { id: canceled,    name: Canceled,   category: archived, owner: user  }
"#;

    #[test]
    fn tracked_defaults_true_and_only_false_is_written() {
        let wf = Workflow::from_yaml_str(DEFAULT_YAML).unwrap();
        assert!(wf.tracked, "an absent key reads as tracked");
        let yaml = yaml_serde::to_string(&wf).unwrap();
        assert!(!yaml.contains("tracked"), "{yaml}");

        let untracked = DEFAULT_YAML.replace("statuses:\n", "tracked: false\nstatuses:\n");
        let wf = Workflow::from_yaml_str(&untracked).unwrap();
        assert!(!wf.tracked);
        let yaml = yaml_serde::to_string(&wf).unwrap();
        assert!(yaml.contains("\ntracked: false\n"), "{yaml}");
        assert!(!Workflow::from_yaml_str(&yaml).unwrap().tracked);

        let explicit = DEFAULT_YAML.replace("statuses:\n", "tracked: true\nstatuses:\n");
        let wf = Workflow::from_yaml_str(&explicit).unwrap();
        assert!(wf.tracked);
        assert!(!yaml_serde::to_string(&wf).unwrap().contains("tracked"));
    }

    #[test]
    fn parses_the_default_workflow_yaml() {
        let wf = Workflow::from_yaml_str(DEFAULT_YAML).expect("parse default");
        assert_eq!(wf.name, "default");
        assert_eq!(wf.statuses.len(), 6);
        assert_eq!(wf.statuses[0].id, "backlog");
        assert_eq!(wf.statuses[0].name, "Backlog");
        assert_eq!(wf.statuses[0].category, StatusCategory::Backlog);
        assert_eq!(wf.statuses[0].owner, Owner::User);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("orchestrator"));
        assert_eq!(wf.statuses[2].id, "in-progress");
        assert_eq!(wf.statuses[2].category, StatusCategory::Active);
        assert_eq!(wf.statuses[2].owner, Owner::Agent);
        assert_eq!(wf.statuses[2].agent.as_deref(), Some("developer"));
        assert_eq!(wf.statuses[5].id, "canceled");
        assert_eq!(wf.statuses[5].name, "Canceled");
        assert_eq!(wf.statuses[5].category, StatusCategory::Archived);
        assert_eq!(wf.statuses[5].owner, Owner::User);
        assert!(wf.statuses[5].agent.is_none());
        assert!(wf.initial_status.is_none());
        assert!(wf.transitions.is_none());
    }

    /// The documented [add-to-workflow] gated topology: an agent-owned active
    /// `adversarial-review` gate between `in-progress` and the human `review`
    /// handoff, wired with the declared transitions the fix routes through.
    const GATED_YAML: &str = r#"
name: default
statuses:
  - { id: backlog,            name: Backlog,           category: backlog, owner: user }
  - { id: todo,               name: Todo,              category: ready,   owner: agent, agent: orchestrator }
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial-review }
  - { id: review,             name: Review,            category: handoff, owner: user }
  - { id: done,               name: Done,              category: done,    owner: user }
transitions:
  - { from: in-progress,        to: adversarial-review, actions: [push_branch, open_pr] }
  - { from: adversarial-review, to: review,             actions: [] }
  - { from: adversarial-review, to: in-progress,        actions: [] }
  - { from: review,             to: done,               actions: [merge, delete_branch] }
"#;

    #[test]
    fn forward_agent_active_gate_follows_the_declared_gate_edge() {
        let wf = Workflow::from_yaml_str(GATED_YAML).unwrap();
        // A finished `in-progress` task follows its declared forward edge into
        // the agent-owned active gate, with the edge's actions attached.
        let gate = wf
            .forward_agent_active_gate("in-progress")
            .expect("gate edge");
        assert_eq!(gate.to, "adversarial-review");
        assert_eq!(
            gate.actions,
            vec![TransitionAction::PushBranch, TransitionAction::OpenPr]
        );
    }

    #[test]
    fn forward_agent_active_gate_is_none_for_the_default_direct_shape() {
        // The default six-status workflow (no transitions block, no gate) has
        // nothing to route through — the caller must fall back to the handoff
        // status so `in-progress -> review` stays unchanged.
        let wf = Workflow::from_yaml_str(DEFAULT_YAML).unwrap();
        assert!(wf.forward_agent_active_gate("in-progress").is_none());

        // Even a workflow that *declares* the direct edge but no agent-owned
        // active gate must not resolve one: the only forward edge lands on the
        // handoff status, which is user-owned handoff, not an agent gate.
        let direct = r#"
name: default
statuses:
  - { id: in-progress, name: InProgress, category: active,  owner: agent, agent: developer }
  - { id: review,      name: Review,     category: handoff, owner: user }
  - { id: done,        name: Done,       category: done,    owner: user }
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review,      to: done,   actions: [merge, delete_branch] }
"#;
        let wf = Workflow::from_yaml_str(direct).unwrap();
        assert!(wf.forward_agent_active_gate("in-progress").is_none());
    }

    #[test]
    fn forward_agent_active_gate_ignores_user_owned_active_and_backward_edges() {
        // A `staging` active status owned by the *user* is not a gate: only
        // agent-owned active targets short-circuit. And the gate's own
        // backward edge (`adversarial-review -> in-progress`) must never be
        // mistaken for a forward gate when resolving from the gate.
        let yaml = r#"
name: default
statuses:
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: staging,            name: Staging,           category: active,  owner: user }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial-review }
  - { id: review,             name: Review,            category: handoff, owner: user }
transitions:
  - { from: in-progress,        to: staging, actions: [] }
  - { from: staging,            to: adversarial-review, actions: [] }
  - { from: adversarial-review, to: in-progress, actions: [] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        // From `in-progress` the only outgoing edge lands on the user-owned
        // `staging` — no agent gate to follow.
        assert!(wf.forward_agent_active_gate("in-progress").is_none());
        // From the gate, its only outgoing edge is the backward bounce to
        // `in-progress` (agent-owned active, but that's `from` itself, so the
        // `to != from` guard doesn't even apply — the edge targets a *different*
        // active status). It is still not resolved as a gate because
        // `in-progress` is where we came from, not a forward gate.
        assert_eq!(
            wf.forward_agent_active_gate("adversarial-review")
                .map(|t| t.to.as_str()),
            Some("in-progress"),
        );
    }

    #[test]
    fn forward_agent_active_gate_refuses_an_ambiguous_fan_out() {
        // Two declared forward edges to agent-owned active gates — the author
        // must disambiguate. We refuse to guess and return None so the caller
        // falls back to the handoff status.
        let yaml = r#"
name: default
statuses:
  - { id: in-progress, name: InProgress, category: active,  owner: agent, agent: developer }
  - { id: gate-a,      name: GateA,      category: active,  owner: agent, agent: adversarial-review }
  - { id: gate-b,      name: GateB,      category: active,  owner: agent, agent: qa }
  - { id: review,      name: Review,     category: handoff, owner: user }
transitions:
  - { from: in-progress, to: gate-a, actions: [] }
  - { from: in-progress, to: gate-b, actions: [] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert!(wf.forward_agent_active_gate("in-progress").is_none());
    }

    #[test]
    fn is_agent_active_gate_distinguishes_the_gate_from_the_developer_column() {
        let wf = Workflow::from_yaml_str(GATED_YAML).unwrap();
        // The gate itself is an agent-owned active status that is not the
        // workflow's first active status.
        assert!(wf.is_agent_active_gate("adversarial-review"));
        // The developer's own working column (the first active status) is never
        // a gate, even though it is also `owner: agent` + `category: active`.
        assert!(!wf.is_agent_active_gate("in-progress"));
        // Non-active statuses and unknown ids are never gates.
        assert!(!wf.is_agent_active_gate("review"));
        assert!(!wf.is_agent_active_gate("done"));
        assert!(!wf.is_agent_active_gate("nonexistent"));
        // The default direct workflow has no gate at all.
        let default = Workflow::from_yaml_str(DEFAULT_YAML).unwrap();
        assert!(!default.is_agent_active_gate("in-progress"));
    }

    #[test]
    fn is_agent_active_gate_classifies_only_downstream_agent_active_statuses() {
        let wf = Workflow::from_yaml_str(GATED_YAML).unwrap();
        // The downstream agent-owned active status IS a gate.
        assert!(wf.is_agent_active_gate("adversarial-review"));
        // The primary active status (the developer's) is NOT a gate — it is the
        // ready-dispatch / pane-supervisor's slot, not the active-gate pass's.
        assert!(!wf.is_agent_active_gate("in-progress"));
        assert_eq!(
            wf.primary_active_status().map(|s| s.id.as_str()),
            Some("in-progress"),
        );
        // Non-active and user-owned statuses are never gates.
        assert!(!wf.is_agent_active_gate("review")); // handoff, user-owned
        assert!(!wf.is_agent_active_gate("todo")); // ready
        assert!(!wf.is_agent_active_gate("done")); // done, user-owned
        assert!(!wf.is_agent_active_gate("nonexistent"));
    }

    #[test]
    fn is_agent_active_gate_ignores_a_user_owned_active_status() {
        // A `staging` active column owned by the *user* is a human-driven gate,
        // never auto-dispatched. Only agent-owned downstream active statuses are.
        let yaml = r#"
name: default
statuses:
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: staging,            name: Staging,           category: active,  owner: user }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial-review }
  - { id: review,             name: Review,            category: handoff, owner: user }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert!(!wf.is_agent_active_gate("staging"));
        assert!(wf.is_agent_active_gate("adversarial-review"));
        assert!(!wf.is_agent_active_gate("in-progress"));
    }

    #[test]
    fn is_agent_active_gate_falls_back_to_first_active_when_no_in_progress() {
        // A workflow whose primary active status isn't the canonical
        // `in-progress`: the first active status in declaration order is the
        // primary (not a gate); a later agent-owned active status still is.
        let yaml = r#"
name: default
statuses:
  - { id: todo,     name: Todo,     category: ready,   owner: agent, agent: orchestrator }
  - { id: building, name: Building, category: active,  owner: agent, agent: developer }
  - { id: gate,     name: Gate,     category: active,  owner: agent, agent: adversarial-review }
  - { id: review,   name: Review,   category: handoff, owner: user }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert_eq!(
            wf.primary_active_status().map(|s| s.id.as_str()),
            Some("building"),
        );
        assert!(!wf.is_agent_active_gate("building"));
        assert!(wf.is_agent_active_gate("gate"));
    }

    #[test]
    fn gate_pass_and_reject_follow_the_declared_gate_edges() {
        let wf = Workflow::from_yaml_str(GATED_YAML).unwrap();
        // A pass advances along the declared `adversarial-review -> review`
        // edge into the human handoff status.
        assert_eq!(
            wf.gate_pass_status("adversarial-review").map(|s| s.id.as_str()),
            Some("review"),
        );
        // A rejection bounces along the declared `adversarial-review ->
        // in-progress` edge back to the developer's active status.
        assert_eq!(
            wf.gate_reject_status("adversarial-review")
                .map(|s| s.id.as_str()),
            Some("in-progress"),
        );
    }

    #[test]
    fn consecutive_active_gates_pass_forward_and_reject_backward() {
        // Two agent-owned active gates chained before the human handoff:
        //   in-progress -> adversarial-review -> review-app -> review
        //                        \-> in-progress   \-> in-progress
        // Each gate must pass FORWARD to the next stage (the downstream gate,
        // then the handoff) and reject BACKWARD to the developer's column —
        // never confuse the forward gate for the rejection target.
        let yaml = r#"
name: default
statuses:
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial }
  - { id: review-app,         name: ReviewApp,         category: active,  owner: agent, agent: review-app }
  - { id: review,             name: Review,            category: handoff, owner: user }
transitions:
  - { from: in-progress,        to: adversarial-review, actions: [] }
  - { from: adversarial-review, to: review-app,         actions: [push_branch, open_pr] }
  - { from: adversarial-review, to: in-progress,        actions: [] }
  - { from: review-app,         to: review,             actions: [] }
  - { from: review-app,         to: in-progress,        actions: [] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        // The first gate passes forward to the *next active gate*, not straight
        // to the human handoff, and rejects back to the developer.
        assert_eq!(
            wf.gate_pass_status("adversarial-review").map(|s| s.id.as_str()),
            Some("review-app"),
        );
        assert_eq!(
            wf.gate_reject_status("adversarial-review")
                .map(|s| s.id.as_str()),
            Some("in-progress"),
        );
        // The second gate passes forward to the human handoff and also rejects
        // back to the developer.
        assert_eq!(
            wf.gate_pass_status("review-app").map(|s| s.id.as_str()),
            Some("review"),
        );
        assert_eq!(
            wf.gate_reject_status("review-app").map(|s| s.id.as_str()),
            Some("in-progress"),
        );
        // The pass edge onto `review-app` is the one carrying the declared
        // `push_branch` / `open_pr` actions, so a clean pass runs them.
        let pass_edge = wf
            .transitions
            .as_ref()
            .unwrap()
            .iter()
            .find(|t| t.from == "adversarial-review" && t.to == "review-app")
            .expect("declared pass edge");
        assert_eq!(
            pass_edge.actions,
            vec![TransitionAction::PushBranch, TransitionAction::OpenPr],
        );
    }

    #[test]
    fn gate_pass_and_reject_fall_back_to_categories_without_declared_edges() {
        // A gate with no outgoing transitions declared still resolves its
        // pass/reject targets by category: the first handoff status and the
        // first active status other than itself.
        let yaml = r#"
name: default
statuses:
  - { id: in-progress,        name: InProgress,        category: active,  owner: agent, agent: developer }
  - { id: adversarial-review, name: AdversarialReview, category: active,  owner: agent, agent: adversarial-review }
  - { id: qa,                 name: QA,                category: handoff, owner: user }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert_eq!(
            wf.gate_pass_status("adversarial-review").map(|s| s.id.as_str()),
            Some("qa"),
        );
        assert_eq!(
            wf.gate_reject_status("adversarial-review")
                .map(|s| s.id.as_str()),
            Some("in-progress"),
        );
    }

    #[test]
    fn two_field_form_parses_without_diagnostics() {
        // The canonical new shape — every `agent: ...` declared explicitly —
        // is the silent path. No deprecation warning fires.
        let (_, diags) = Workflow::from_yaml_str_with_diagnostics(DEFAULT_YAML).unwrap();
        assert!(diags.is_empty(), "expected no diagnostics, got: {diags:?}");
    }

    #[test]
    fn user_owned_status_with_agent_field_parses() {
        // A user-owned status MAY name an agent: under Zen that agent can
        // act without the user's hand. The new schema permits this even
        // though `owner: user` doesn't require an agent.
        let yaml = r#"
name: w
statuses:
  - { id: review, name: Review, category: handoff, owner: user, agent: orchestrator }
  - { id: done,   name: Done,   category: done,    owner: user                       }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert!(diags.is_empty());
        assert_eq!(wf.statuses[0].owner, Owner::User);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("orchestrator"));
        assert_eq!(wf.statuses[1].owner, Owner::User);
        assert!(wf.statuses[1].agent.is_none());
    }

    #[test]
    fn terminal_statuses_with_no_agent_parse_cleanly() {
        // Acceptance test (e): Done / Canceled are terminal — they
        // legitimately have no automation path. The schema must accept
        // them without complaint.
        let yaml = r#"
name: w
statuses:
  - { id: done,     name: Done,     category: done,     owner: user }
  - { id: canceled, name: Canceled, category: archived, owner: user }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert!(diags.is_empty());
        assert!(wf.statuses.iter().all(|s| s.agent.is_none()));
    }

    #[test]
    fn legacy_yaml_without_id_falls_back_to_name() {
        // Workflow YAML authored before the id/name split (and the
        // built-in fixtures the original tests relied on) only carries
        // `name:`. The deserializer must fill `id` from `name` so old
        // files keep loading — the alternative would be silently
        // rejecting every existing on-disk workflow.
        let yaml = r#"
name: legacy
statuses:
  - { name: Backlog, category: backlog, owner: user }
  - { name: Review,  category: handoff, owner: user }
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("legacy yaml parses");
        assert_eq!(wf.statuses[0].id, "Backlog");
        assert_eq!(wf.statuses[0].name, "Backlog");
        assert_eq!(wf.statuses[1].id, "Review");
        assert_eq!(wf.statuses[1].name, "Review");
    }

    #[test]
    fn yaml_with_only_id_uses_id_for_name() {
        // The mirror case of the legacy fallback — a workflow that
        // declares `id:` but leaves `name:` off uses the id as the
        // display label until a user picks a better one.
        let yaml = r#"
name: w
statuses:
  - { id: backlog, category: backlog, owner: user }
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("yaml parses");
        assert_eq!(wf.statuses[0].id, "backlog");
        assert_eq!(wf.statuses[0].name, "backlog");
    }

    #[test]
    fn rejects_status_with_neither_id_nor_name() {
        let yaml = r#"
name: w
statuses:
  - { category: backlog, owner: user }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("at least one of `id` or `name`")),
            "missing id/name should be an invalid-workflow error, got: {err}"
        );
    }

    #[test]
    fn default_workflow_helper_matches_documented_table() {
        let wf = default_workflow();
        wf.validate().expect("built-in default validates");

        let ids: Vec<_> = wf.statuses.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                "backlog",
                "todo",
                "in-progress",
                "review",
                "done",
                "canceled"
            ]
        );

        let names: Vec<_> = wf.statuses.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "Backlog",
                "Todo",
                "In Progress",
                "Review",
                "Done",
                "Canceled"
            ]
        );

        let cats: Vec<_> = wf.statuses.iter().map(|s| s.category).collect();
        assert_eq!(
            cats,
            vec![
                StatusCategory::Backlog,
                StatusCategory::Ready,
                StatusCategory::Active,
                StatusCategory::Handoff,
                StatusCategory::Done,
                StatusCategory::Archived,
            ]
        );

        let owners: Vec<_> = wf.statuses.iter().map(|s| s.owner).collect();
        assert_eq!(
            owners,
            vec![
                Owner::User,
                Owner::Agent,
                Owner::Agent,
                Owner::User,
                Owner::User,
                Owner::User,
            ]
        );

        // The two-field design: each non-terminal status names the agent
        // that runs it under Zen. Terminal Done / Canceled stay None.
        let agents: Vec<Option<&str>> = wf.statuses.iter().map(|s| s.agent.as_deref()).collect();
        assert_eq!(
            agents,
            vec![
                Some("orchestrator"),
                Some("orchestrator"),
                Some("developer"),
                Some("orchestrator"),
                None,
                None,
            ]
        );
    }

    #[test]
    fn non_merge_terminal_edge_picks_the_edges_a_hand_move_runs_in_full() {
        let wf = task_workflow();
        // Canceling runs `close_pr` and `delete_branch`.
        for from in ["in-progress", "review"] {
            let edge = wf
                .non_merge_terminal_edge(from, "canceled")
                .expect("cancel edge runs in full");
            assert_eq!(
                edge.actions,
                vec![TransitionAction::ClosePr, TransitionAction::DeleteBranch]
            );
        }
        // The accept edge merges, so the gated merge runs it instead.
        assert!(wf.non_merge_terminal_edge("review", "done").is_none());
        // A handoff isn't terminal: a hand move there still runs nothing.
        assert!(wf.non_merge_terminal_edge("in-progress", "review").is_none());
        // An undeclared edge has nothing to run.
        assert!(wf.non_merge_terminal_edge("todo", "canceled").is_none());

        // A `run:`-only accept edge (approve, then deploy) runs too, and an
        // edge that declares nothing at all doesn't.
        let wf = Workflow::from_yaml_str(
            "name: deploy\n\
             statuses:\n\
             \x20 - { id: todo, category: ready, owner: agent, agent: orchestrator }\n\
             \x20 - { id: review, category: handoff, owner: user }\n\
             \x20 - { id: done, category: done, owner: user }\n\
             \x20 - { id: canceled, category: archived, owner: user }\n\
             transitions:\n\
             \x20 - { from: review, to: done, run: [./deploy.sh] }\n\
             \x20 - { from: review, to: canceled }\n",
        )
        .unwrap();
        let edge = wf.non_merge_terminal_edge("review", "done").expect("deploy edge");
        assert_eq!(edge.run, vec!["./deploy.sh".to_string()]);
        assert!(wf.non_merge_terminal_edge("review", "canceled").is_none());
    }

    #[test]
    fn task_workflow_is_the_review_gated_default() {
        let wf = task_workflow();
        wf.validate().expect("shipped task workflow validates");
        assert_eq!(wf.name, "task");

        // Six statuses ending in the terminal pair; `review` is the handoff.
        let ids: Vec<_> = wf.statuses.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            vec!["backlog", "todo", "in-progress", "review", "done", "canceled"]
        );
        let review = wf.status("review").expect("review status");
        assert_eq!(review.category, StatusCategory::Handoff);
        // Served by the Reviewer agent on a review-tagged workspace.
        assert_eq!(review.agent.as_deref(), Some("review"));
        assert_eq!(review.tags, vec!["review".to_string()]);

        // Git: branch off main as <github_user>/<id>, squash-merge back.
        let git = wf.git.as_ref().expect("git block");
        assert_eq!(git.base_branch.as_deref(), Some("main"));
        assert_eq!(git.branch.as_deref(), Some("{{github_user}}/{{id}}"));
        assert_eq!(git.branch_prefix, None);
        assert_eq!(git.merge_strategy, MergeStrategy::Squash);

        // Exactly one PR — a single open_pr edge, on in-progress -> review.
        let transitions = wf.transitions.as_ref().expect("transitions");
        let open_pr_edges: Vec<_> = transitions
            .iter()
            .filter(|t| t.actions.contains(&TransitionAction::OpenPr))
            .collect();
        assert_eq!(open_pr_edges.len(), 1);
        assert_eq!(open_pr_edges[0].from, "in-progress");
        assert_eq!(open_pr_edges[0].to, "review");
        // review -> done pushes the branch first (recoverable + satisfies
        // merge's origin requirement), then squash-merges to main — no eager
        // delete_branch on the done edge.
        assert!(wf.is_merge_transition("review", "done"));
        let done = transitions
            .iter()
            .find(|t| t.from == "review" && t.to == "done")
            .expect("review -> done edge");
        assert_eq!(
            done.actions,
            vec![TransitionAction::PushBranch, TransitionAction::Merge]
        );
        // The canceled edges still delete the abandoned branch.
        for from in ["in-progress", "review"] {
            let canceled = transitions
                .iter()
                .find(|t| t.from == from && t.to == "canceled")
                .expect("canceled edge");
            assert!(canceled.actions.contains(&TransitionAction::DeleteBranch));
        }
        // The review handoff has the outgoing merge edge, so it trips the
        // confidence bar; in-progress (no merge edge) does not.
        assert!(wf.fires_merge_bar("review"));
        assert!(!wf.fires_merge_bar("in-progress"));
    }

    #[test]
    fn subtask_workflow_has_no_review_and_opens_no_pr() {
        let wf = subtask_workflow();
        wf.validate().expect("shipped subtask workflow validates");
        assert_eq!(wf.name, "subtask");

        // No review/handoff status at all — the poller auto-advances to done.
        let ids: Vec<_> = wf.statuses.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["backlog", "todo", "in-progress", "done", "canceled"]);
        assert!(wf
            .statuses
            .iter()
            .all(|s| s.category != StatusCategory::Handoff));

        // Branches from and merges into the parent task's branch, templated.
        let git = wf.git.as_ref().expect("git block");
        assert_eq!(git.base_branch.as_deref(), Some("task/{{task}}"));
        // Names branches from a full template (`subtask/<id>`, no github_user),
        // not a prefix; `branch_prefix` is unset (the two are mutually
        // exclusive).
        assert_eq!(git.branch.as_deref(), Some("subtask/{{id}}"));
        assert_eq!(git.branch_prefix, None);
        assert_eq!(git.merge_strategy, MergeStrategy::Squash);

        // Never opens a PR: no open_pr on any edge (push_branch alone only
        // pushes the branch to origin, it opens no PR).
        let transitions = wf.transitions.as_ref().expect("transitions");
        assert!(transitions
            .iter()
            .all(|t| !t.actions.contains(&TransitionAction::OpenPr)));
        // in-progress -> done pushes the branch first (recoverable + satisfies
        // merge's origin requirement), then squash-merges — no eager
        // delete_branch on the done edge.
        assert!(wf.is_merge_transition("in-progress", "done"));
        let done = transitions
            .iter()
            .find(|t| t.from == "in-progress" && t.to == "done")
            .expect("in-progress -> done edge");
        assert_eq!(
            done.actions,
            vec![TransitionAction::PushBranch, TransitionAction::Merge]
        );
        // The canceled edge still deletes the abandoned branch.
        let canceled = transitions
            .iter()
            .find(|t| t.from == "in-progress" && t.to == "canceled")
            .expect("in-progress -> canceled edge");
        assert!(canceled.actions.contains(&TransitionAction::DeleteBranch));
    }

    #[test]
    fn subtask_git_base_branch_resolves_parent_task_id() {
        // The templated base_branch resolves against the subtask's `task:`
        // frontmatter param at dispatch (the fix in
        // bug-dispatch-ignores-templated-base-branch relies on this).
        let wf = subtask_workflow();
        let mut params = std::collections::BTreeMap::new();
        params.insert("task".to_string(), "add-auth".to_string());
        let git = wf.resolve_git(&params).unwrap().expect("git block present");
        assert_eq!(git.base_branch.as_deref(), Some("task/add-auth"));
    }

    #[test]
    fn round_trips_through_yaml_via_resolve_against() {
        // Post-migration round-trip: serialize the compact form, parse
        // it back, resolve against the canonical `statuses.yaml`. The
        // wire form drops `name:`/`category:` from each status entry —
        // identity lives in `workflows/statuses.yaml` after migration.
        let wf = default_workflow();
        let y = yaml_serde::to_string(&wf).unwrap();
        // Identity fields are absent on the wire — that's the contract.
        assert!(!y.contains("category:"), "unexpected category: in {y}");
        // `name:` only appears as the top-level workflow name, never on
        // a status entry.
        for line in y.lines() {
            assert!(
                !line.trim_start().starts_with("name:")
                    || !line.starts_with("  -") && !line.starts_with("    name:"),
                "unexpected per-status name: in {y}",
            );
        }
        let back = Workflow::from_yaml_str(&y)
            .unwrap()
            .resolve_against(&crate::default_project_statuses())
            .unwrap();
        assert_eq!(wf, back);
    }

    #[test]
    fn optional_fields_omitted_when_absent() {
        let wf = default_workflow();
        let y = yaml_serde::to_string(&wf).unwrap();
        // Nothing was set, so neither key should appear on the wire.
        assert!(!y.contains("initial_status"));
        assert!(!y.contains("transitions"));
    }

    #[test]
    fn archived_category_round_trips_through_yaml_and_from_str() {
        use std::str::FromStr;

        // YAML deserialization (serde rename_all = "snake_case") accepts
        // `archived` as a category — a workflow with a `Canceled`/`Won't
        // Fix` terminal status needs this to land on disk via
        // `workflows/statuses.yaml`.
        let yaml = r#"
statuses:
  - { id: canceled, name: Canceled, category: archived }
"#;
        let ps = crate::ProjectStatuses::from_yaml_str(yaml).unwrap();
        assert_eq!(ps.statuses[0].category, StatusCategory::Archived);

        // Round-trip back out — wire form is the snake_case spelling.
        let y = yaml_serde::to_string(&ps).unwrap();
        assert!(y.contains("category: archived"));

        // FromStr (used by the events-log parser to lift
        // `from_category=`/`to_category=` tokens) accepts it too.
        assert_eq!(
            StatusCategory::from_str("archived").unwrap(),
            StatusCategory::Archived,
        );
        assert_eq!(StatusCategory::Archived.as_str(), "archived");
        assert_eq!(StatusCategory::Archived.to_string(), "archived");
    }

    #[test]
    fn either_owner_migrates_to_named_agent() {
        // Plans/workflows.md §6 closes the in-memory Owner vocabulary to
        // `user` / `agent`. A YAML that says `owner: either` (or any
        // other non-standard name) is the legacy named-owner design —
        // the loader rewrites it to `owner: agent, agent: either` and
        // surfaces a deprecation diagnostic. The downstream agent-
        // existence check (in the state-layer loader) then catches that
        // `either` isn't a real agent.
        let yaml = r#"
name: w
statuses:
  - { id: open, name: Open, category: ready, owner: either }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert_eq!(wf.statuses[0].owner, Owner::Agent);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("either"));
        assert_eq!(
            diags.len(),
            1,
            "expected one bundled diagnostic, got {diags:?}"
        );
        assert!(diags[0].contains("legacy"));
        assert!(diags[0].contains("either"));
    }

    #[test]
    fn rejects_empty_status_list() {
        let yaml = r#"
name: w
statuses: []
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("at least one status")),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_blank_workflow_name() {
        let yaml = r#"
name: "   "
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("name must not be empty"))
        );
    }

    #[test]
    fn rejects_blank_status_id() {
        let yaml = r#"
name: w
statuses:
  - { id: "", name: Todo, category: ready, owner: agent, agent: orchestrator }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("status id must not be empty"))
        );
    }

    #[test]
    fn rejects_blank_status_name_when_id_is_set() {
        // Both id and name are required non-empty after the split. A
        // workflow that nulls out name (`name: ""`) while keeping a real
        // id still has to render a header somewhere — surface the error
        // at validation time.
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: "", category: ready, owner: agent, agent: orchestrator }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("name must not be empty")),
            "got: {err}",
        );
    }

    #[test]
    fn rejects_duplicate_status_ids() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo,    category: ready,  owner: agent, agent: orchestrator }
  - { id: todo, name: TodoTwo, category: active, owner: agent, agent: developer    }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("duplicate status id")),
            "got: {err}",
        );
    }

    #[test]
    fn duplicate_names_are_allowed_when_ids_differ() {
        // Names are display-only; two distinct ids may render the same
        // human-readable label without that being a validation failure.
        // (Likely unusual in practice — but it's the user's call, not
        // ours.)
        let yaml = r#"
name: w
statuses:
  - { id: review-a, name: Review, category: handoff, owner: user, agent: orchestrator }
  - { id: review-b, name: Review, category: handoff, owner: user, agent: orchestrator }
"#;
        Workflow::from_yaml_str(yaml).expect("distinct ids with same name validate");
    }

    #[test]
    fn rejects_unknown_initial_status() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
initial_status: backlog
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(matches!(err, Error::InvalidWorkflow(ref m) if m.contains("initial_status")));
    }

    #[test]
    fn accepts_known_initial_status_and_resolves_it() {
        let yaml = r#"
name: w
statuses:
  - { id: backlog, name: Backlog, category: backlog, owner: user                       }
  - { id: todo,    name: Todo,    category: ready,   owner: agent, agent: orchestrator }
initial_status: todo
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert_eq!(wf.resolved_initial_status(), Some("todo"));
    }

    #[test]
    fn resolved_initial_status_falls_back_to_first_status_id() {
        let wf = default_workflow();
        // First status's `id`, not `name` — the resolved value feeds
        // transition lookups and task frontmatter, both keyed by id.
        assert_eq!(wf.resolved_initial_status(), Some("backlog"));
    }

    #[test]
    fn rejects_transition_from_undeclared_status() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
transitions:
  - { from: bogus, to: todo, actions: [push_branch] }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("undeclared status id `bogus`")),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_transition_to_undeclared_status() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
  - { id: done, name: Done, category: done,  owner: user                       }
transitions:
  - { from: todo, to: phantom, actions: [merge] }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("undeclared status id `phantom`")),
            "got: {err}"
        );
    }

    #[test]
    fn rejects_duplicate_transition_edge() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
  - { id: done, name: Done, category: done,  owner: user                       }
transitions:
  - { from: todo, to: done, actions: [merge] }
  - { from: todo, to: done, actions: [close_pr] }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(
            matches!(err, Error::InvalidWorkflow(ref m) if m.contains("duplicate transition")),
            "got: {err}"
        );
    }

    #[test]
    fn transition_run_ready_parse_and_round_trip() {
        let yaml = r#"
name: w
statuses:
  - { id: todo,  name: Todo,  category: ready,   owner: agent, agent: orchestrator }
  - { id: serve, name: Serve, category: handoff, owner: user                        }
transitions:
  - from: todo
    to: serve
    actions: [push_branch]
    run:
      - "npm ci"
      - "npm run dev -- --port $SLOT &"
    ready: "curl -sf http://localhost:$SLOT"
    ready_timeout: 30
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("parse");
        let t = wf.transition("todo", "serve").expect("edge present");
        assert_eq!(t.actions, vec![TransitionAction::PushBranch]);
        assert_eq!(
            t.run,
            vec![
                "npm ci".to_string(),
                "npm run dev -- --port $SLOT &".to_string()
            ]
        );
        assert_eq!(t.ready.as_deref(), Some("curl -sf http://localhost:$SLOT"));
        assert_eq!(t.ready_timeout, Some(Duration::from_secs(30)));
        assert_eq!(t.ready_timeout_or_default(), Duration::from_secs(30));

        // Round-trip: run/ready survive; ready_timeout is seconds on the wire.
        let out = yaml_serde::to_string(&wf).unwrap();
        assert!(out.contains("npm ci"), "run should serialize: {out}");
        assert!(out.contains("ready_timeout: 30"), "timeout secs: {out}");

        // An edge that declares neither run nor ready keeps the default
        // 90s and stays lean on the wire.
        let bare = Transition {
            from: "a".into(),
            to: "b".into(),
            actions: Vec::new(),
            target: None,
            run: Vec::new(),
            ready: None,
            ready_timeout: None,
            url: None,
        };
        assert_eq!(bare.ready_timeout_or_default(), Duration::from_secs(90));
        let out = yaml_serde::to_string(&bare).unwrap();
        assert!(!out.contains("run"), "no run key: {out}");
        assert!(!out.contains("ready"), "no ready key: {out}");
    }

    #[test]
    fn transition_allowed_is_any_to_any_between_declared_statuses() {
        let wf = default_workflow();
        // Both endpoints exist → allowed, no whitelist semantic. The
        // lookup is keyed by `id`, so the kebab-case stable identifiers
        // are what cross the wire — the PascalCase display names are
        // not addressable here.
        assert!(wf.transition_allowed("backlog", "done"));
        assert!(wf.transition_allowed("done", "backlog"));
        // PascalCase names (the old hardcoded form) no longer resolve —
        // they aren't ids anymore.
        assert!(!wf.transition_allowed("Backlog", "Done"));
        // Unknown id is never reachable.
        assert!(!wf.transition_allowed("ghost", "done"));
        assert!(!wf.transition_allowed("backlog", "ghost"));
    }

    #[test]
    fn transition_allowed_does_not_restrict_when_transitions_declared() {
        // §11 in the workflows plan: declaring a `transitions:` block only
        // adds *side-effects* to edges. It does NOT restrict which moves
        // are legal — any declared status can move to any other.
        let yaml = r#"
name: w
statuses:
  - { name: Todo,    category: ready,  owner: agent, agent: orchestrator }
  - { name: Doing,   category: active, owner: agent, agent: developer    }
  - { name: Done,    category: done,   owner: user                       }
transitions:
  - { from: Doing, to: Done, actions: [merge] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert!(wf.transition_allowed("Todo", "Doing"));
        assert!(wf.transition_allowed("Todo", "Done"));
        // Backwards is just as legal — the edge is just "an edge."
        assert!(wf.transition_allowed("Done", "Todo"));
    }

    #[test]
    fn transition_action_helpers_match_declared_edges() {
        let yaml = r#"
name: w
statuses:
  - { name: Doing,  category: active,  owner: agent, agent: developer    }
  - { name: Review, category: handoff, owner: user                       }
  - { name: Done,   category: done,    owner: user                       }
transitions:
  - { from: Doing,  to: Review, actions: [push_branch, open_pr] }
  - { from: Review, to: Done,   actions: [merge, delete_branch] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();

        assert_eq!(
            wf.actions_for_transition("Doing", "Review"),
            &[TransitionAction::PushBranch, TransitionAction::OpenPr]
        );
        assert_eq!(
            wf.actions_for_transition("Review", "Done"),
            &[TransitionAction::Merge, TransitionAction::DeleteBranch]
        );
        // Unlisted edges have no actions — the move is a pure status change.
        assert!(wf.actions_for_transition("Doing", "Done").is_empty());

        assert!(wf.is_merge_transition("Review", "Done"));
        assert!(!wf.is_merge_transition("Doing", "Review"));

        let outgoing: Vec<&str> = wf
            .outgoing_merge_transitions("Review")
            .into_iter()
            .map(|t| t.to.as_str())
            .collect();
        assert_eq!(outgoing, vec!["Done"]);
    }

    #[test]
    fn produces_no_branch_reads_every_edge_of_the_workflow() {
        let shaped = |edges: &str| {
            Workflow::from_yaml_str(&format!(
                "name: w\nstatuses:\n  \
                 - {{ name: Doing,  category: active,   owner: agent, agent: developer }}\n  \
                 - {{ name: Review, category: handoff,  owner: user }}\n  \
                 - {{ name: Done,   category: done,     owner: user }}\n  \
                 - {{ name: Gone,   category: archived, owner: user }}\n\
                 transitions:\n{edges}"
            ))
            .unwrap()
        };
        // The plan shape, with and without an edge that only cleans up.
        assert!(shaped("  - { from: Doing, to: Review }\n  - { from: Review, to: Done }\n")
            .produces_no_branch());
        assert!(shaped("  - { from: Doing, to: Gone, actions: [close_pr, delete_branch] }\n")
            .produces_no_branch());
        // Any edge doing branch work rules it out, even past the handoff edge.
        for action in ["push_branch", "open_pr", "merge", "restack"] {
            let edges = format!(
                "  - {{ from: Doing, to: Review }}\n  \
                 - {{ from: Review, to: Done, actions: [{action}] }}\n"
            );
            assert!(!shaped(&edges).produces_no_branch(), "{action} needs a branch");
        }
        // The shipped workflows and the legacy implicit flow all need one.
        assert!(!task_workflow().produces_no_branch());
        assert!(!subtask_workflow().produces_no_branch());
        assert!(!default_workflow().produces_no_branch());
    }

    /// `edges` as a whole workflow, with `head` (more top-level keys) above it.
    fn handoff_shape(head: &str, edges: &str) -> crate::Result<Workflow> {
        Workflow::from_yaml_str(&format!(
            "name: w\n{head}statuses:\n  \
             - {{ name: Doing,  category: active,   owner: agent, agent: developer }}\n  \
             - {{ name: Review, category: handoff,  owner: user }}\n  \
             - {{ name: Done,   category: done,     owner: user }}\n{edges}"
        ))
    }

    const NO_BRANCH_EDGES: &str = "transitions:\n  - { from: Review, to: Done, actions: [delete_branch] }\n";
    const PUSHING_EDGES: &str = "transitions:\n  - { from: Doing, to: Review, actions: [push_branch, open_pr] }\n  \
                                 - { from: Review, to: Done, actions: [merge] }\n";

    #[test]
    fn a_file_without_produces_behaves_as_it_did_before_the_key() {
        // The three shapes on disk today: git actions, transitions that use no
        // branch, and no transitions at all.
        for (edges, no_branch, implicit, bar) in
            [(PUSHING_EDGES, false, false, true), (NO_BRANCH_EDGES, true, false, false), ("", false, true, true)]
        {
            let wf = handoff_shape("", edges).unwrap();
            assert_eq!(wf.produces, None);
            assert_eq!(wf.produces_no_branch(), no_branch, "{edges}");
            assert_eq!(wf.uses_implicit_flow(), implicit, "{edges}");
            assert_eq!(wf.fires_merge_bar("Review"), bar, "{edges}");
            assert!(!yaml_serde::to_string(&wf).unwrap().contains("produces"), "no key is written: {edges}");
        }
    }

    #[test]
    fn produces_overrides_what_the_transitions_say_and_round_trips() {
        for (value, produces) in [("changes", Produces::Changes), ("result", Produces::Result)] {
            for edges in [NO_BRANCH_EDGES, ""] {
                let wf = handoff_shape(&format!("produces: {value}\n"), edges).unwrap();
                assert_eq!(wf.produces, Some(produces));
                assert_eq!(wf.produced(), produces);
                assert_eq!(wf.produces_no_branch(), produces == Produces::Result, "{value} {edges}");
                let yaml = yaml_serde::to_string(&wf).unwrap();
                assert!(yaml.contains(&format!("\nproduces: {value}\n")), "{yaml}");
                assert_eq!(yaml_serde::from_str::<Workflow>(&yaml).unwrap().produces, Some(produces));
            }
        }
        // A short result file is complete: no transitions, and still no
        // implicit push and no merge to gate.
        let short = handoff_shape("produces: result\n", "").unwrap();
        assert!(!short.uses_implicit_flow() && !short.fires_merge_bar("Review"));
        let changes = handoff_shape("produces: changes\n", "").unwrap();
        assert!(changes.uses_implicit_flow() && changes.fires_merge_bar("Review"));
    }

    #[test]
    fn requires_lists_what_a_workflow_cant_do_without_and_round_trips() {
        let wf = handoff_shape("requires: [github, git]\n", PUSHING_EDGES).unwrap();
        assert_eq!(wf.requires, vec![Requirement::Github, Requirement::Git]);
        let yaml = yaml_serde::to_string(&wf).unwrap();
        assert!(yaml.contains("\nrequires:\n- github\n- git\n"), "{yaml}");
        assert_eq!(yaml_serde::from_str::<Workflow>(&yaml).unwrap().requires, wf.requires);
        // Without the key nothing is required, and nothing is written.
        let none = handoff_shape("", PUSHING_EDGES).unwrap();
        assert!(none.requires.is_empty());
        assert!(!yaml_serde::to_string(&none).unwrap().contains("requires"));
        assert!(task_workflow().requires.is_empty(), "the shipped workflow runs in every project");
        // Only the three things a project can have.
        assert!(handoff_shape("requires: [gitlab]\n", PUSHING_EDGES).is_err());
        assert_eq!(Requirement::Remote.as_str(), "remote");
        assert!(Requirement::Git < Requirement::Remote && Requirement::Remote < Requirement::Github);
    }

    #[test]
    fn every_action_reads_back_from_its_spelling_and_has_a_label() {
        for action in TransitionAction::ALL {
            assert_eq!(TransitionAction::parse(action.as_str()), Some(action));
            assert!(!action.label().contains('_'), "{action}");
        }
        assert_eq!(TransitionAction::OpenPr.label(), "open pull request");
        assert_eq!(TransitionAction::parse("deploy"), None);
    }

    #[test]
    fn produces_result_refuses_an_edge_that_needs_a_branch_and_names_it() {
        for action in ["push_branch", "open_pr", "merge", "restack"] {
            let edges = format!(
                "transitions:\n  - {{ from: Doing, to: Review }}\n  \
                 - {{ from: Review, to: Done, actions: [delete_branch, {action}] }}\n"
            );
            let err = handoff_shape("produces: result\n", &edges).unwrap_err().to_string();
            assert!(err.contains("`Review -> Done`") && err.contains(&format!("`{action}`")), "{err}");
            assert!(handoff_shape("produces: changes\n", &edges).is_ok());
            assert!(handoff_shape("", &edges).is_ok());
        }
        assert!(handoff_shape(
            "produces: result\n",
            "transitions:\n  - { from: Review, to: Done, actions: [close_pr, delete_branch] }\n"
        )
        .is_ok());
    }

    #[test]
    fn produces_takes_only_its_two_values() {
        let err = handoff_shape("produces: commits\n", "").unwrap_err().to_string();
        assert!(err.contains("changes") && err.contains("result"), "{err}");
    }

    #[test]
    fn fires_merge_bar_uses_actions_when_transitions_declared() {
        // Workflow has an explicit transitions block → action-based: only
        // statuses with an outgoing merge edge fire the bar.
        let yaml = r#"
name: w
statuses:
  - { name: Doing,  category: active,  owner: agent, agent: developer    }
  - { name: Review, category: handoff, owner: user                       }
  - { name: Done,   category: done,    owner: user                       }
transitions:
  - { from: Doing,  to: Review, actions: [push_branch] }
  - { from: Review, to: Done,   actions: [merge] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert!(wf.fires_merge_bar("Review"));
        assert!(!wf.fires_merge_bar("Doing"));
        // Unknown statuses don't trip the bar.
        assert!(!wf.fires_merge_bar("Ghost"));
    }

    #[test]
    fn fires_merge_bar_falls_back_to_handoff_category_when_no_transitions() {
        // A workflow with no `transitions:` block (the default, what
        // existing projects have on disk) keeps the historic "handoff →
        // Done" trigger. Lets existing zen users not have to edit YAML to
        // keep the bar firing. The trigger is keyed by the *category*, so
        // the canonical `review` id (category handoff) trips it — display
        // labels (`Review`) and non-handoff statuses never do.
        let wf = default_workflow();
        assert!(
            wf.transitions.is_none(),
            "default ships without transitions"
        );
        assert!(wf.fires_merge_bar("review"));
        assert!(!wf.fires_merge_bar("Review"), "name is not an id");
        assert!(!wf.fires_merge_bar("in-progress"));
        assert!(!wf.fires_merge_bar("backlog"));
        // Unknown ids don't trip the bar.
        assert!(!wf.fires_merge_bar("ghost"));
    }

    #[test]
    fn fires_merge_bar_honors_renamed_handoff_id_when_no_transitions() {
        // A project renames its handoff status id from `review` to `qa`
        // and keeps a default-style workflow with no `transitions:` block.
        // The merge-bar fallback keys off the handoff *category*, not the
        // literal `review` id, so `qa` still trips the bar — the caller's
        // `category == Handoff` gate in the Zen dry-run probe is honored
        // rather than silently defeated.
        let statuses = crate::ProjectStatuses::from_yaml_str(
            "statuses:\n  \
             - { id: doing, name: Doing, category: active }\n  \
             - { id: qa,    name: QA,    category: handoff }\n  \
             - { id: done,  name: Done,  category: done }\n",
        )
        .unwrap();
        let wf = Workflow::from_yaml_str(
            "name: w\nstatuses:\n  \
             - { id: doing, owner: agent, agent: developer }\n  \
             - { id: qa,    owner: user }\n  \
             - { id: done,  owner: user }\n",
        )
        .unwrap()
        .resolve_against(&statuses)
        .unwrap();
        assert!(wf.transitions.is_none());
        assert!(wf.fires_merge_bar("qa"), "renamed handoff id trips the bar");
        assert!(!wf.fires_merge_bar("doing"));
        assert!(!wf.fires_merge_bar("done"));
    }

    #[test]
    fn trunk_based_workflow_fires_bar_on_active_to_done() {
        // Worked example from `Plans/workflows.md` §8: a workflow that
        // skips `Review` and goes straight `InProgress -> Done` with a
        // merge action gets the same high bar — no special-casing.
        let yaml = r#"
name: trunk
statuses:
  - { name: Doing, category: active, owner: agent, agent: developer }
  - { name: Done,  category: done,   owner: user                    }
transitions:
  - { from: Doing, to: Done, actions: [merge, delete_branch] }
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert!(wf.fires_merge_bar("Doing"));
    }

    #[test]
    fn rejects_status_with_unknown_category() {
        let yaml = r#"
name: w
statuses:
  - { name: Todo, category: pending, owner: agent, agent: orchestrator }
"#;
        // serde rejects this at the type level — InvalidWorkflow is for
        // semantic errors, parse-time errors surface as Error::Yaml.
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        assert!(matches!(err, Error::Yaml(_)), "got: {err}");
    }

    // ---------------------------------------------------------------------
    // Two-field owner/agent design — strict + legacy migration

    #[test]
    fn owner_agent_with_explicit_agent_field_parses_without_warning() {
        let yaml = r#"
name: w
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert!(
            diags.is_empty(),
            "explicit two-field form should not warn: {diags:?}"
        );
        assert_eq!(wf.statuses[0].owner, Owner::Agent);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("orchestrator"));
    }

    #[test]
    fn owner_agent_without_agent_field_in_done_category_hard_errors() {
        // Acceptance test (b): bare `owner: agent` on a category that has
        // no default migration target must surface immediately with a
        // diagnostic that names the status and explains the rule.
        let yaml = r#"
name: w
statuses:
  - { id: ship, name: Ship, category: done, owner: agent }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        match &err {
            Error::InvalidWorkflow(msg) => {
                assert!(msg.contains("`ship`"), "msg: {msg}");
                assert!(msg.contains("owner: agent"), "msg: {msg}");
                assert!(msg.contains("agent:"), "msg: {msg}");
            }
            other => panic!("expected InvalidWorkflow, got {other:?}"),
        }
    }

    #[test]
    fn legacy_bare_owner_agent_migrates_by_category_with_one_warning() {
        // Acceptance test (d): bare `owner: agent` on the two categories
        // that have defaults (ready → orchestrator, active → developer)
        // migrates silently in-memory and surfaces a single bundled
        // deprecation diagnostic.
        let yaml = r#"
name: legacy
statuses:
  - { id: todo,     name: Todo,     category: ready,  owner: agent }
  - { id: doing,    name: Doing,    category: active, owner: agent }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert_eq!(wf.statuses[0].owner, Owner::Agent);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("orchestrator"));
        assert_eq!(wf.statuses[1].owner, Owner::Agent);
        assert_eq!(wf.statuses[1].agent.as_deref(), Some("developer"));
        // Exactly one diagnostic, even though two statuses migrated.
        assert_eq!(
            diags.len(),
            1,
            "expected one bundled diagnostic, got: {diags:?}"
        );
        let msg = &diags[0];
        assert!(msg.contains("legacy"), "msg: {msg}");
        assert!(msg.contains("`todo`"), "msg: {msg}");
        assert!(msg.contains("`doing`"), "msg: {msg}");
        assert!(msg.contains("orchestrator"), "msg: {msg}");
        assert!(msg.contains("developer"), "msg: {msg}");
    }

    #[test]
    fn legacy_named_owner_rewrites_to_owner_agent_plus_agent_field() {
        let yaml = r#"
name: legacy
statuses:
  - { id: design, name: Design, category: active, owner: alice }
"#;
        let (wf, diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert_eq!(wf.statuses[0].owner, Owner::Agent);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("alice"));
        assert_eq!(diags.len(), 1);
        assert!(diags[0].contains("alice"));
    }

    #[test]
    fn named_owner_conflicting_with_explicit_agent_errors() {
        // Authoring bug: someone wrote both `owner: alice` (legacy named
        // owner that would migrate to `agent: alice`) AND `agent: bob`
        // (explicit two-field form). The two disagree — refuse rather
        // than silently picking one.
        let yaml = r#"
name: w
statuses:
  - { id: design, name: Design, category: active, owner: alice, agent: bob }
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        match &err {
            Error::InvalidWorkflow(msg) => {
                assert!(msg.contains("alice"), "msg: {msg}");
                assert!(msg.contains("bob"), "msg: {msg}");
                assert!(
                    msg.contains("conflict") || msg.contains("drop one"),
                    "msg: {msg}"
                );
            }
            other => panic!("expected InvalidWorkflow, got {other:?}"),
        }
    }

    #[test]
    fn named_owner_matching_explicit_agent_accepts_silently_via_migration() {
        // Redundant-but-consistent legacy form: same name on both fields.
        // The migration still rewrites owner to `agent`, keeping the agent
        // name; this is not an error.
        let yaml = r#"
name: w
statuses:
  - { id: design, name: Design, category: active, owner: alice, agent: alice }
"#;
        let (wf, _diags) = Workflow::from_yaml_str_with_diagnostics(yaml).unwrap();
        assert_eq!(wf.statuses[0].owner, Owner::Agent);
        assert_eq!(wf.statuses[0].agent.as_deref(), Some("alice"));
    }

    #[test]
    fn validate_rejects_owner_agent_without_agent_field_for_directly_constructed_workflow() {
        // Direct construction (bypassing convert_raw_workflow) is the path
        // a programmatic builder might take. validate() is the safety net.
        let wf = Workflow {
            name: "w".into(),
            description: None,
            produces: None,
            requires: Vec::new(),
            statuses: vec![Status {
                id: "todo".into(),
                name: "Todo".into(),
                category: StatusCategory::Ready,
                owner: Owner::Agent,
                agent: None,
                tags: Vec::new(),
            }],
            initial_status: None,
            transitions: None,
            required_params: Vec::new(),
            git: None,
            zen: None,
            review: None,
            default_estimate: None,
            tracked: true,
        };
        let err = wf.validate().unwrap_err();
        match &err {
            Error::InvalidWorkflow(msg) => {
                assert!(msg.contains("`todo`"), "msg: {msg}");
                assert!(msg.contains("owner: agent"), "msg: {msg}");
            }
            other => panic!("expected InvalidWorkflow, got {other:?}"),
        }
    }

    // ---------------------------------------------------------------------
    // git: block + {{var}} parameterization

    fn params(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
            .collect()
    }

    #[test]
    fn workflow_git_block_parses_with_placeholders() {
        let yaml = r#"
name: feature-task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}
  branch_prefix: app/{{team}}
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("parse");
        let git = wf.git.expect("git block parsed");
        assert_eq!(git.base_branch.as_deref(), Some("feature/{{feature}}"));
        assert_eq!(git.branch_prefix.as_deref(), Some("app/{{team}}"));
    }

    // ---------------------------------------------------------------------
    // base_branch placeholder ↔ required_params invariant

    #[test]
    fn validate_rejects_base_branch_placeholder_without_required_field() {
        // A `{{feature}}` in base_branch that isn't a declared required task
        // field is a misconfiguration: any task omitting `feature:` produces
        // an unresolved base branch at dispatch. Reject up front, naming the
        // var and the workflow.
        let yaml = r#"
name: feature-track
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  base_branch: feature/{{feature}}
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        match &err {
            Error::InvalidWorkflow(msg) => {
                assert!(msg.contains("feature-track"), "msg: {msg}");
                assert!(msg.contains("feature"), "msg: {msg}");
                assert!(msg.contains("required_params"), "msg: {msg}");
            }
            other => panic!("expected InvalidWorkflow, got {other:?}"),
        }
    }

    #[test]
    fn validate_names_the_first_unmatched_placeholder() {
        // Only one of the two placeholders is declared; the undeclared one
        // (`region`) must be the one surfaced.
        let yaml = r#"
name: stacked
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}-{{region}}
"#;
        let err = Workflow::from_yaml_str(yaml).unwrap_err();
        match &err {
            Error::InvalidWorkflow(msg) => {
                assert!(msg.contains("region"), "msg: {msg}");
            }
            other => panic!("expected InvalidWorkflow, got {other:?}"),
        }
    }

    #[test]
    fn validate_accepts_base_branch_when_every_placeholder_is_required() {
        // Every `{{var}}` in base_branch maps to a required field → clean.
        let yaml = r#"
name: feature-track
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature, region]
git:
  base_branch: feature/{{feature}}-{{region}}
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("valid workflow");
        assert_eq!(wf.required_params, vec!["feature", "region"]);
    }

    #[test]
    fn validate_ignores_placeholders_outside_base_branch() {
        // The invariant is scoped to base_branch. `branch_prefix` resolves
        // against the same params but isn't gated here, so `{{team}}` needs
        // no required-field declaration.
        let yaml = r#"
name: feature-track
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}
  branch_prefix: team/{{team}}
"#;
        Workflow::from_yaml_str(yaml).expect("branch_prefix placeholder is not gated");
    }

    #[test]
    fn validate_literal_base_branch_needs_no_required_params() {
        // The shipped `task` workflow: `base_branch: main`, no placeholders,
        // no required fields.
        let yaml = r#"
name: plain
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  base_branch: main
"#;
        Workflow::from_yaml_str(yaml).expect("literal base_branch validates");
    }

    #[test]
    fn shipped_workflows_satisfy_the_base_branch_invariant() {
        // The three shipped/documented subtask shapes all declare the field
        // their templated base_branch references, so each validates cleanly:
        // subtask/{{task}}, and the app-feature ({{feature}}) / site-update
        // ({{update}}) variants built the same way.
        default_workflow().validate().expect("default validates");
        task_workflow().validate().expect("task validates");
        subtask_workflow().validate().expect("subtask validates");

        for (wf_name, field) in [("app-feature-subtask", "feature"), ("site-update-subtask", "update")]
        {
            let yaml = format!(
                r#"
name: {wf_name}
statuses:
  - {{ name: Todo, category: ready, owner: agent, agent: orchestrator }}
required_params: [{field}]
git:
  base_branch: {field}/{{{{{field}}}}}
"#
            );
            Workflow::from_yaml_str(&yaml)
                .unwrap_or_else(|e| panic!("{wf_name} should validate: {e}"));
        }
    }

    #[test]
    fn workflow_with_no_git_block_resolves_to_none() {
        // `default` workflow has no `git:`, so callers fall back to the
        // project-level `Project::base_branch` / `merge_strategy` without
        // any per-task substitution.
        let wf = default_workflow();
        let out = wf.resolve_git(&params(&[])).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn workflow_git_omits_when_none_on_the_wire() {
        // A round trip of `default_workflow()` (no `git:`) must not emit
        // an empty `git:` key — the field has to be entirely absent so
        // legacy workflow YAMLs keep their existing shape.
        let wf = default_workflow();
        let y = yaml_serde::to_string(&wf).unwrap();
        assert!(!y.contains("git:"), "unexpected git: in {y}");
    }

    #[test]
    fn resolve_git_substitutes_placeholders_from_params() {
        let yaml = r#"
name: feature-task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}
  branch_prefix: app/{{team}}
  merge_strategy: merge
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let resolved = wf
            .resolve_git(&params(&[("feature", "auth-rewrite"), ("team", "web")]))
            .unwrap()
            .expect("git block present");
        assert_eq!(
            resolved.base_branch.as_deref(),
            Some("feature/auth-rewrite")
        );
        assert_eq!(resolved.branch_prefix.as_deref(), Some("app/web"));
        assert_eq!(resolved.merge_strategy, MergeStrategy::Merge);
    }

    #[test]
    fn resolve_git_errors_with_actionable_message_when_param_missing() {
        // The error wording is the user contract — `Plans/workflows.md`
        // §12 quotes the message verbatim so the hint matches whatever
        // a confused user pastes into a search.
        let yaml = r#"
name: feature-task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let err = wf.resolve_git(&params(&[])).unwrap_err();
        match err {
            Error::MissingTaskParams {
                ref workflow,
                ref params,
            } => {
                assert_eq!(workflow, "feature-task");
                assert_eq!(params, &vec!["feature".to_string()]);
            }
            other => panic!("expected MissingTaskParams, got {other:?}"),
        }
        let msg = err.to_string();
        assert!(msg.contains("workflow `feature-task`"), "msg: {msg}");
        assert!(msg.contains("parameter `feature`"), "msg: {msg}");
        assert!(msg.contains("`feature: <value>`"), "msg: {msg}");
        assert!(msg.contains("frontmatter"), "msg: {msg}");
    }

    #[test]
    fn resolve_git_lists_every_missing_param_in_one_error() {
        let yaml = r#"
name: stack
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature, region]
git:
  base_branch: feature/{{feature}}-{{region}}
  branch_prefix: app/{{team}}
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let err = wf.resolve_git(&params(&[("feature", "auth")])).unwrap_err();
        match err {
            Error::MissingTaskParams { params, .. } => {
                assert_eq!(params, vec!["region".to_string(), "team".to_string()]);
            }
            other => panic!("expected MissingTaskParams, got {other:?}"),
        }
    }

    #[test]
    fn resolve_git_preserves_branches_without_placeholders() {
        // A plain (non-templated) `git:` block resolves to itself, so
        // the call site can use `resolve_git` unconditionally.
        let yaml = r#"
name: feature-release
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  base_branch: main
  branch_prefix: releases
  merge_strategy: squash
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let resolved = wf.resolve_git(&params(&[])).unwrap().unwrap();
        assert_eq!(resolved.base_branch.as_deref(), Some("main"));
        assert_eq!(resolved.branch_prefix.as_deref(), Some("releases"));
        assert_eq!(resolved.merge_strategy, MergeStrategy::Squash);
    }

    #[test]
    fn resolve_git_passes_branch_template_through_raw() {
        // `git.branch` resolves against `{{github_user}}`/`{{id}}`, which are
        // supplied by the branch resolver — not the task params here. So
        // `resolve_git` must pass the template through untouched rather than
        // report those vars as missing (which would break base_branch-only
        // callers like the poller under the shipped `task` workflow).
        let yaml = r#"
name: task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  base_branch: main
  branch: '{{github_user}}/{{id}}'
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let resolved = wf
            .resolve_git(&params(&[]))
            .expect("no missing-param error for branch template")
            .expect("git block present");
        assert_eq!(resolved.base_branch.as_deref(), Some("main"));
        assert_eq!(resolved.branch.as_deref(), Some("{{github_user}}/{{id}}"));
    }

    #[test]
    fn workflow_git_branch_and_branch_prefix_are_mutually_exclusive() {
        let yaml = r#"
name: task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  branch: '{{github_user}}/{{id}}'
  branch_prefix: task
"#;
        // `from_yaml_str` runs `validate`, so the conflict surfaces at parse.
        let err = Workflow::from_yaml_str(yaml).expect_err("branch + branch_prefix must conflict");
        let msg = err.to_string();
        assert!(msg.contains("git.branch"), "got: {msg}");
        assert!(msg.contains("git.branch_prefix"), "got: {msg}");
        assert!(msg.contains("workflow `task`"), "got: {msg}");
    }

    #[test]
    fn workflow_git_literal_branch_is_validated() {
        // A non-templated `branch` is charset-checked at validate time (run by
        // `from_yaml_str`).
        let yaml = r#"
name: task
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
git:
  branch: 'bad branch'
"#;
        assert!(
            Workflow::from_yaml_str(yaml).is_err(),
            "invalid literal branch must fail"
        );
    }

    fn transition_target_workflow(target: &str) -> Workflow {
        let yaml = format!(
            r#"
name: feature-release
statuses:
  - {{ id: review, name: Review, category: handoff, owner: user, agent: orchestrator }}
  - {{ id: done,   name: Done,   category: done,    owner: user                       }}
transitions:
  - {{ from: review, to: done, actions: [merge], target: "{target}" }}
"#
        );
        Workflow::from_yaml_str(&yaml).unwrap()
    }

    #[test]
    fn resolve_transition_target_returns_none_for_undeclared_edge() {
        // No `target:` on the edge → None (caller falls back to base).
        let wf = Workflow::from_yaml_str(
            r#"
name: default
statuses:
  - { id: review, name: Review, category: handoff, owner: user, agent: orchestrator }
  - { id: done,   name: Done,   category: done,    owner: user                       }
transitions:
  - { from: review, to: done, actions: [merge] }
"#,
        )
        .unwrap();
        assert_eq!(
            wf.resolve_transition_target("review", "done", &params(&[]))
                .unwrap(),
            None
        );
        // A completely undeclared edge is also None, not an error.
        assert_eq!(
            wf.resolve_transition_target("review", "nowhere", &params(&[]))
                .unwrap(),
            None
        );
    }

    #[test]
    fn resolve_transition_target_substitutes_placeholders() {
        let wf = transition_target_workflow("release/{{version}}");
        let resolved = wf
            .resolve_transition_target("review", "done", &params(&[("version", "2.1")]))
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("release/2.1"));
    }

    #[test]
    fn resolve_transition_target_preserves_plain_target() {
        let wf = transition_target_workflow("develop");
        let resolved = wf
            .resolve_transition_target("review", "done", &params(&[]))
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("develop"));
    }

    #[test]
    fn resolve_transition_target_errors_on_missing_param() {
        let wf = transition_target_workflow("release/{{version}}");
        let err = wf
            .resolve_transition_target("review", "done", &params(&[]))
            .unwrap_err();
        match err {
            Error::MissingTaskParams { workflow, params } => {
                assert_eq!(workflow, "feature-release");
                assert_eq!(params, vec!["version".to_string()]);
            }
            other => panic!("expected MissingTaskParams, got {other:?}"),
        }
    }

    #[test]
    fn workflow_git_round_trips_through_yaml() {
        // Post-migration round-trip: identity fields (`name`, `category`)
        // live in `workflows/statuses.yaml`, so the workflow YAML round-trip
        // goes through `resolve_against` to refill them.
        let yaml = r#"
name: feature-task
statuses:
  - { id: todo, name: Todo, category: ready, owner: agent, agent: orchestrator }
required_params: [feature]
git:
  base_branch: feature/{{feature}}
  branch_prefix: app
  merge_strategy: merge
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let statuses = crate::ProjectStatuses::from_yaml_str(
            "statuses:\n  \
             - { id: todo, name: Todo, category: ready }\n  \
             - { id: done, name: Done, category: done }\n",
        )
        .unwrap();
        let serialized = yaml_serde::to_string(&wf).unwrap();
        let back = Workflow::from_yaml_str(&serialized)
            .unwrap()
            .resolve_against(&statuses)
            .unwrap();
        assert_eq!(wf, back);
    }

    // ---------------------------------------------------------------------
    // zen: block (per-workflow override of project zen config)

    #[test]
    fn workflow_zen_block_parses_all_three_overrides() {
        let yaml = r#"
name: research
statuses:
  - { name: Drafting, category: active, owner: agent, agent: developer }
zen:
  checks:
    local:
      - 'pytest -k research'
  ci_timeout: 600
  danger_paths:
    override:
      - 'fixtures/**'
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let z = wf.zen.as_ref().expect("zen block parsed");
        let checks = z.checks.as_ref().expect("checks set");
        assert_eq!(checks.local, vec!["pytest -k research".to_string()]);
        assert_eq!(z.ci_timeout, Some(Duration::from_secs(600)));
        assert!(matches!(
            z.danger_paths.as_ref().unwrap(),
            ZenDangerPaths::Override(v) if v == &vec!["fixtures/**".to_string()]
        ));
    }

    #[test]
    fn workflow_zen_danger_paths_accepts_bare_sequence_as_extend() {
        // The intuitive list form `danger_paths: [..]` is shorthand for
        // `extend:` — it must not fail the whole workflow load.
        let yaml = r#"
name: research
statuses:
  - { name: Drafting, category: active, owner: agent, agent: developer }
zen:
  danger_paths:
    - 'fixtures/**'
    - '.env'
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let z = wf.zen.as_ref().expect("zen block parsed");
        assert!(matches!(
            z.danger_paths.as_ref().unwrap(),
            ZenDangerPaths::Extend(v)
                if v == &vec!["fixtures/**".to_string(), ".env".to_string()]
        ));
    }

    #[test]
    fn workflow_zen_subfields_independently_optional() {
        // A workflow can override just one dimension and leave the others
        // to fall back to the project default.
        let yaml = r#"
name: long-ci
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
zen:
  ci_timeout: 3600
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let z = wf.zen.expect("zen block parsed");
        assert!(z.checks.is_none());
        assert_eq!(z.ci_timeout, Some(Duration::from_secs(3600)));
        assert!(z.danger_paths.is_none());
        assert!(!z.is_empty());
    }

    #[test]
    fn workflow_zen_empty_block_is_recognized_as_empty() {
        // `zen: {}` parses and is structurally equivalent to omitting the
        // block — every override unset.
        let yaml = r#"
name: w
statuses:
  - { name: Todo, category: ready, owner: agent, agent: orchestrator }
zen: {}
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let z = wf.zen.expect("zen block parsed");
        assert!(z.is_empty());
    }

    #[test]
    fn workflow_with_no_zen_block_omits_field_on_the_wire() {
        let wf = default_workflow();
        let y = yaml_serde::to_string(&wf).unwrap();
        assert!(!y.contains("zen:"), "unexpected zen: in {y}");
    }

    #[test]
    fn workflow_zen_round_trips_through_yaml() {
        let yaml = r#"
name: research
statuses:
  - { id: drafting, name: Drafting, category: active, owner: agent, agent: developer }
zen:
  checks:
    local:
      - 'pytest -k research'
  ci_timeout: 600
  danger_paths:
    extend:
      - 'fixtures/**'
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        let statuses = crate::ProjectStatuses::from_yaml_str(
            "statuses:\n  \
             - { id: drafting, name: Drafting, category: active }\n  \
             - { id: done, name: Done, category: done }\n",
        )
        .unwrap();
        let serialized = yaml_serde::to_string(&wf).unwrap();
        let back = Workflow::from_yaml_str(&serialized)
            .unwrap()
            .resolve_against(&statuses)
            .unwrap();
        assert_eq!(wf, back);
        // ci_timeout serializes as a bare integer (no struct form).
        assert!(
            serialized.contains("ci_timeout: 600"),
            "expected `ci_timeout: 600` in serialized form, got:\n{serialized}"
        );
    }

    #[test]
    fn workflow_zen_accept_run_parses_round_trips_and_defaults_off() {
        let off = Workflow::from_yaml_str(
            "name: research\nstatuses:\n  - { id: todo, category: ready, owner: user }\nzen:\n  ci_timeout: 60\n",
        )
        .unwrap();
        assert!(!off.zen_accepts_run());
        let y = yaml_serde::to_string(&off).unwrap();
        assert!(!y.contains("accept_run"), "unset accept_run stays off the wire: {y}");

        let on = Workflow::from_yaml_str(
            "name: deploy\nstatuses:\n  - { id: todo, category: ready, owner: user }\nzen:\n  accept_run: true\n",
        )
        .unwrap();
        assert!(on.zen_accepts_run());
        assert!(!on.zen.as_ref().unwrap().is_empty(), "accept_run alone is an override");
        let y = yaml_serde::to_string(&on).unwrap();
        assert!(y.contains("accept_run: true"), "{y}");
        assert_eq!(Workflow::from_yaml_str(&y).unwrap().zen, on.zen);
    }

    #[test]
    fn accept_status_and_edge_runs_commands() {
        let wf = Workflow::from_yaml_str(
            "name: deploy\n\
             statuses:\n\
             \x20 - { id: todo, category: ready, owner: agent, agent: orchestrator }\n\
             \x20 - { id: review, category: handoff, owner: user }\n\
             \x20 - { id: done, category: done, owner: user }\n\
             \x20 - { id: canceled, category: archived, owner: user }\n\
             transitions:\n\
             \x20 - { from: review, to: done, run: [./deploy.sh] }\n\
             \x20 - { from: review, to: canceled, actions: [delete_branch] }\n",
        )
        .unwrap();
        assert_eq!(wf.accept_status().map(|s| s.id.as_str()), Some("done"));
        assert!(wf.edge_runs_commands("review", "done"));
        // Git actions alone aren't commands; an undeclared edge runs nothing.
        assert!(!wf.edge_runs_commands("review", "canceled"));
        assert!(!wf.edge_runs_commands("todo", "done"));

        let no_done = Workflow::from_yaml_str(
            "name: x\nstatuses:\n  - { id: todo, category: ready, owner: user }\n",
        )
        .unwrap();
        assert!(no_done.accept_status().is_none());
    }

    // ---------------------------------------------------------------------
    // resolve_against + inline-identity probe (statuses.yaml)

    #[test]
    fn resolve_against_fills_name_and_category_from_project_statuses() {
        // Workflow declares status ids only — identity comes from the
        // canonical `statuses.yaml`. The resolver fills `name` +
        // `category` from there.
        let workflow_yaml = r#"
name: app
statuses:
  - { id: backlog, owner: user  }
  - { id: review,  owner: user, agent: orchestrator }
  - { id: done,    owner: user  }
"#;
        let wf = Workflow::from_yaml_str(workflow_yaml).unwrap();
        let resolved = wf
            .resolve_against(&crate::default_project_statuses())
            .unwrap();
        assert_eq!(resolved.statuses[0].name, "Backlog");
        assert_eq!(resolved.statuses[0].category, StatusCategory::Backlog);
        assert_eq!(resolved.statuses[1].name, "Review");
        assert_eq!(resolved.statuses[1].category, StatusCategory::Handoff);
        assert_eq!(resolved.statuses[1].agent.as_deref(), Some("orchestrator"));
        assert_eq!(resolved.statuses[2].name, "Done");
        assert_eq!(resolved.statuses[2].category, StatusCategory::Done);
    }

    #[test]
    fn resolve_against_rejects_unknown_status_id_and_lists_available() {
        // The error must echo the full available list — the contract in
        // `Plans/shared-statuses.md` (Loader validation rules) so the
        // user can immediately see what they probably meant to type.
        let workflow_yaml = r#"
name: app
statuses:
  - { id: ghost, owner: user }
"#;
        let wf = Workflow::from_yaml_str(workflow_yaml).unwrap();
        let err = wf
            .resolve_against(&crate::default_project_statuses())
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("workflow `app`"), "msg: {msg}");
        assert!(msg.contains("status id `ghost`"), "msg: {msg}");
        assert!(msg.contains("`backlog`"), "msg: {msg}");
        assert!(msg.contains("`todo`"), "msg: {msg}");
        assert!(msg.contains("`in-progress`"), "msg: {msg}");
        assert!(msg.contains("`review`"), "msg: {msg}");
        assert!(msg.contains("`done`"), "msg: {msg}");
        assert!(msg.contains("`canceled`"), "msg: {msg}");
    }

    #[test]
    fn resolve_against_a_linear_catalog_names_linear_and_the_rewrite() {
        // A Linear-managed catalog: the fix is the workflow (or the
        // rewrite command), never a hand edit of statuses.yaml.
        let mut catalog = crate::ProjectStatuses::new(vec![
            crate::ProjectStatus::new("todo", "Todo", StatusCategory::Ready),
            crate::ProjectStatus::new("in-review", "In Review", StatusCategory::Handoff),
            crate::ProjectStatus::new("done", "Done", StatusCategory::Done),
        ]);
        catalog.managed_by = Some(crate::TrackerName::Linear);
        let wf = Workflow::from_yaml_str(
            "name: task\nstatuses:\n  - { id: todo, owner: user }\n  - { id: review, owner: user }\n",
        )
        .unwrap();
        let msg = wf.resolve_against(&catalog).unwrap_err().to_string();
        assert!(msg.contains("workflow `task`: status `review`"), "msg: {msg}");
        assert!(msg.contains("managed by Linear"), "msg: {msg}");
        assert!(msg.contains("available: `todo`, `in-review`, `done`"), "msg: {msg}");
        assert!(
            msg.contains("shelbi tracker linear sync --rewrite-workflows"),
            "msg: {msg}"
        );
    }

    #[test]
    fn inline_identity_fields_detects_legacy_form() {
        // The loader uses this probe to refuse a workflow that still
        // carries inline `name:` / `category:` after `statuses.yaml` is
        // already on disk — the post-migration "mixed forms" hard-fail.
        let yaml = r#"
name: w
statuses:
  - { id: backlog, name: Backlog, category: backlog, owner: user }
  - { id: review,  owner: user }
"#;
        let found = Workflow::inline_identity_fields(yaml).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, "backlog");
        assert!(found[0].has_name);
        assert!(found[0].has_category);
    }

    #[test]
    fn inline_identity_fields_returns_empty_for_reference_form() {
        let yaml = r#"
name: w
statuses:
  - { id: backlog, owner: user }
  - { id: review,  owner: user, agent: orchestrator }
"#;
        let found = Workflow::inline_identity_fields(yaml).unwrap();
        assert!(found.is_empty(), "expected empty, got: {found:?}");
    }

    #[test]
    fn status_serializes_only_id_owner_and_agent() {
        // Post-migration on-disk shape contract: never emit `name:` or
        // `category:` inside a status entry. Anything that does would
        // re-introduce the conflict class the split eliminated.
        let s = Status {
            id: "review".into(),
            name: "Review".into(),
            category: StatusCategory::Handoff,
            owner: Owner::User,
            agent: Some("orchestrator".into()),
            tags: Vec::new(),
        };
        let y = yaml_serde::to_string(&s).unwrap();
        assert!(y.contains("id: review"), "got: {y}");
        assert!(y.contains("owner: user"), "got: {y}");
        assert!(y.contains("agent: orchestrator"), "got: {y}");
        assert!(!y.contains("name:"), "unexpected name: in {y}");
        assert!(!y.contains("category:"), "unexpected category: in {y}");
    }

    #[test]
    fn status_tags_parse_scalar_seq_and_alias_and_round_trip() {
        // Bare-string `tags:`, scalar `tag:` alias, and the seq form all
        // land in the same `Vec<String>`; a tag-less status stays lean.
        let yaml = r#"
name: w
statuses:
  - { id: a, owner: agent, agent: dev, category: active, tags: gpu }
  - { id: b, owner: agent, agent: dev, category: active, tag: [gpu, review] }
  - { id: c, owner: user, category: done }
"#;
        let wf = Workflow::from_yaml_str(yaml).expect("parse");
        assert_eq!(wf.statuses[0].tags, vec!["gpu".to_string()]);
        assert_eq!(
            wf.statuses[1].tags,
            vec!["gpu".to_string(), "review".to_string()]
        );
        assert!(wf.statuses[2].tags.is_empty());

        // Round-trip: tags serialize as a sequence, tag-less stays absent.
        let out = yaml_serde::to_string(&wf.statuses[0]).unwrap();
        assert!(out.contains("tags"), "tags should serialize: {out}");
        let out = yaml_serde::to_string(&wf.statuses[2]).unwrap();
        assert!(
            !out.contains("tags"),
            "tag-less status must stay lean: {out}"
        );
    }

    #[test]
    fn status_serializes_without_agent_when_none() {
        let s = Status {
            id: "todo".into(),
            name: "Todo".into(),
            category: StatusCategory::Ready,
            owner: Owner::Agent,
            agent: None,
            tags: Vec::new(),
        };
        let y = yaml_serde::to_string(&s).unwrap();
        assert!(!y.contains("agent:"), "unexpected agent: in {y}");
    }

    #[test]
    fn forward_status_is_the_next_declared_status() {
        let wf = default_workflow();
        // The default track is backlog → todo → in-progress → review → done;
        // Approve steps review forward to done (the accept target).
        assert_eq!(wf.forward_status("review").map(|s| s.id.as_str()), Some("done"));
        assert_eq!(
            wf.forward_status("in-progress").map(|s| s.id.as_str()),
            Some("review")
        );
        // The very last declared status has nowhere forward to go.
        let last = wf.statuses.last().unwrap().id.clone();
        assert_eq!(wf.forward_status(&last), None);
        // An unknown status resolves to nothing rather than panicking.
        assert_eq!(wf.forward_status("nope"), None);
    }

    #[test]
    fn ready_status_is_the_first_ready_category_status() {
        let wf = default_workflow();
        // `todo` is the ready-category status Reject bounces to.
        assert_eq!(wf.ready_status().map(|s| s.id.as_str()), Some("todo"));
    }

    #[test]
    fn review_url_is_read_from_the_incoming_transition_serve_block() {
        let yaml = r#"
name: web
statuses:
  - { id: in-progress, name: In progress, category: active, owner: agent, agent: developer }
  - { id: review, name: Review, category: handoff, owner: user, agent: review, tags: [review] }
  - { id: done, name: Done, category: done, owner: user }
transitions:
  - from: in-progress
    to: review
    run: ["npm run dev -- --port $PORT &"]
    ready: "curl -sf http://localhost:$PORT"
    url: "http://localhost:$PORT"
  - from: review
    to: done
    actions: [merge, delete_branch]
"#;
        let wf = Workflow::from_yaml_str(yaml).unwrap();
        assert_eq!(
            wf.review_url_for_status("review"),
            Some("http://localhost:$PORT")
        );
        // A status with no incoming url transition has none.
        assert_eq!(wf.review_url_for_status("done"), None);
    }

    #[test]
    fn substitute_review_url_fills_port_placeholders_both_spellings() {
        assert_eq!(
            substitute_review_url("http://localhost:$PORT", Some(3010)),
            "http://localhost:3010"
        );
        assert_eq!(
            substitute_review_url("http://localhost:${PORT}/app", Some(3010)),
            "http://localhost:3010/app"
        );
        // A literal URL round-trips untouched.
        assert_eq!(
            substitute_review_url("https://localhost:3000", Some(3010)),
            "https://localhost:3000"
        );
        // No port → placeholder left as-is (best-effort literal).
        assert_eq!(
            substitute_review_url("http://localhost:$PORT", None),
            "http://localhost:$PORT"
        );
    }

    const REVIEW_BLOCK_YAML: &str = r#"
name: site
statuses:
  - { id: in-progress, name: InProgress, category: active,  owner: agent, agent: developer }
  - { id: review,      name: Review,     category: handoff, owner: user,  agent: orchestrator }
  - { id: done,        name: Done,       category: done,    owner: user }
review:
  workdir: site
  setup: npm install --no-audit --no-fund
  serve: npm run dev -- -p $SLOT
  ready: curl -sf http://localhost:$SLOT
  url: http://localhost:$SLOT
"#;

    #[test]
    fn review_block_parses_and_round_trips() {
        let wf = Workflow::from_yaml_str(REVIEW_BLOCK_YAML).expect("parse review block");
        let review = wf.review.as_ref().expect("review block present");
        assert_eq!(review.workdir.as_deref(), Some("site"));
        assert_eq!(review.setup.as_deref(), Some("npm install --no-audit --no-fund"));
        assert_eq!(review.serve, "npm run dev -- -p $SLOT");
        assert_eq!(review.ready.as_deref(), Some("curl -sf http://localhost:$SLOT"));
        assert_eq!(review.url.as_deref(), Some("http://localhost:$SLOT"));

        // Round-trips through serde without losing the block.
        let yaml = yaml_serde::to_string(&wf).unwrap();
        let back = Workflow::from_yaml_str(&yaml).unwrap();
        assert_eq!(back.review, wf.review);
    }

    #[test]
    fn resolved_review_recipe_substitutes_slot() {
        let wf = Workflow::from_yaml_str(REVIEW_BLOCK_YAML).unwrap();
        let recipe = wf.resolved_review_recipe(Some(4310)).expect("recipe resolved");
        assert_eq!(recipe.workdir.as_deref(), Some("site"));
        assert_eq!(recipe.setup.as_deref(), Some("npm install --no-audit --no-fund"));
        assert_eq!(recipe.serve, "npm run dev -- -p 4310");
        assert_eq!(recipe.ready.as_deref(), Some("curl -sf http://localhost:4310"));
        assert_eq!(recipe.url.as_deref(), Some("http://localhost:4310"));
        assert_eq!(recipe.port, Some(4310));
    }

    #[test]
    fn resolved_review_recipe_is_none_without_a_block() {
        // The shipped task workflow declares no `review:` block → diff-only.
        assert!(task_workflow().resolved_review_recipe(Some(4310)).is_none());
    }

    #[test]
    fn resolved_review_recipe_leaves_placeholders_unresolved_without_a_port() {
        // A declared block but no slot: placeholders stay literal and `port`
        // is None, the signal the prompt renderer uses to make the agent stop
        // and report rather than guess a port.
        let wf = Workflow::from_yaml_str(REVIEW_BLOCK_YAML).unwrap();
        let recipe = wf.resolved_review_recipe(None).expect("recipe still present");
        assert_eq!(recipe.serve, "npm run dev -- -p $SLOT");
        assert_eq!(recipe.port, None);
    }

    #[test]
    fn review_url_for_status_prefers_the_review_block() {
        let wf = Workflow::from_yaml_str(REVIEW_BLOCK_YAML).unwrap();
        assert_eq!(
            wf.review_url_for_status("review"),
            Some("http://localhost:$SLOT")
        );
    }
}
