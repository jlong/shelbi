# Tracker per workflow (keep some issues local)

Status: draft for review, 2026-12-02. Task `tracker-per-workflow-plan`. Builds on [`Plans/linear-integration.md`](linear-integration.md), [`Plans/pluggable-task-stores.md`](pluggable-task-stores.md) and [`Plans/workflows.md`](workflows.md).

Decisions this plan makes are marked **[D#]**. Decisions that belong to the user are collected under **For the user** with a recommendation each; the plan is written to the recommendation, so a different answer changes only the named phase.

## Why

From someone running Shelbi with Linear: once Linear is connected, Shelbi runs everything through it. For a quick bit of design-lab work the orchestrator wanted to create a Linear issue just to manage it, and without one the work could not be tracked on Shelbi's board at all.

They like Linear for the work that belongs there. GitHub's integration moves those issues through Linear's statuses as PRs open and become ready for review, they want that state synced, and they want to choose to create an issue as a Linear one. Tracking in Linear should be optional per piece of work, not every issue.

What they asked for:

- A setting on each workflow, shown when Linear or GitHub is the tracker, that toggles whether that workflow's issues are tracked there.
- On by default for every workflow; can be set to false.
- The use: track top-level tasks in Linear, keep subtasks (or a scratch / design-lab workflow) local.

## Today

- `issue_tracker.backend` picks one store per project: `build_store` (`crates/shelbi-state/src/issue_store.rs:80`) returns `FileSystemStore`, `GitHubStore` or `LinearStore`, and `resolve_issue_store` (`:52`) wraps a remote one in `CachedIssueStore`. Every caller (`issue_store_for`, `issue_store_for_project`, `raw_issue_store_for`, `mutate::issue_store`) gets that single store.
- The board read is one store too: `read_board_with_cfg` (`board_index.rs:558`) scans `tasks/` for a filesystem project, else reads the daemon-published `board-index.json`.
- Nothing on `Issue` or `IssueFile` (`shelbi-state/src/lib.rs:3130`) says which store an issue came from. Every backend decision is `project.issue_tracker.backend` (`is_remote()`), about 30 files.
- Ownership is project-wide: `dispatch_gate` / `gate_from_index` (`ownership.rs:269/284`) return `Unrestricted` on a filesystem board, else `RequireAssignee(login)`. The orchestrator template already treats a task line with no `owner=` as a filesystem issue that is always the user's (`default_orchestrator.md.template:590-605`).
- A subtask names its parent through the `task` param (`required_params: [task]`); its workflow's `base_branch` templates it (`jlong/{{task}}` here, `task/{{task}}` in the scaffold) and squash-merges into the parent's branch with no PR. `resolve_pr_target` (`actions.rs:505`) and restack look parents up by id through the store. No code computes a parent's progress.
- Ids: a Shelbi-created issue gets a title slug or `--id`, de-duplicated against `tasks/*.md` only (`mutate/add_edit.rs:516`). A GitHub issue's id comes from its metadata block, then its `shelbi:id/<slug>` label, then the bare number (`"123"`). A Linear issue's id comes from its Shelbi attachment metadata, else the lowercased identifier (`eng-123`). Today a local title "ENG 123" would slug to `eng-123`.
- Moving issues between stores exists only for a whole board: `issue_migrate.rs` (`plan_issue_migration`, `apply_issue_migration`), `shelbi issue-store migrate`, and tracker-connect's `move_issues` (`tracker_connect.rs:164`, far `Request::MoveIssues`).
- With Linear connected, `workflows/statuses.yaml` is Linear's catalog (`managed_by: linear`), read-only in Settings except for categories.

## Design in one paragraph

An issue gets a **home**: `local` (the filesystem store, `tasks/<id>.md`) or `tracker` (Linear or GitHub). The home is a fact about each issue, read from where it lives. A workflow's `tracked` setting only decides the home of **new** issues created on it; a per-issue move changes an existing issue's home. When a tracker is connected, `build_store` returns a `SplitStore` that holds both stores and routes each call by the issue's home, so the ~30 call sites that take "the store" keep working, and the ones that branch on the backend switch from "the project's backend" to "this issue's home".

## 1. Config shape

**[D1] Key.** `tracked: bool` on the workflow YAML, default `true`, omitted from the file when true (serde `default`, `skip_serializing_if`). It lives on `shelbi_core::Workflow` beside `default_estimate`.

```yaml
name: design-lab
description: Quick exploration; never filed in Linear.
tracked: false
statuses: [...]
```

- A boolean, not `store: local|tracker`: there is only ever one tracker per project (the Linear plan's rule 5), so "tracked or not" is the whole question, and it reads the same for Linear, GitHub and a future Jira.
- With no tracker connected the key is inert: every issue is local. It is kept in the file, so connecting a tracker later honours it.
- `Workflow::validate` needs no new rule. **[D2]** The default workflow may be untracked: a tracker-native issue with no Shelbi metadata falls back to `default_workflow` for its *workflow*, but its *home* is still the tracker, because the home is read from where the issue lives, not from the workflow.

**[D3] Editor placement and label.** A switch row at the end of the workflow editor's **Details** card (after Initial status), shared copy in `shelbi_app::settings::workflow_editor`:

- Label: `Track in Linear` / `Track in GitHub`, named for the connected backend.
- Description: on: `New issues on this workflow are created in Linear.`; off: `New issues on this workflow stay on Shelbi's board. Nobody else on the Linear team sees them.`
- **Hidden** (not disabled) when the project has no tracker: a disabled switch for a tracker that does not exist explains nothing.
- When the switch is off and open issues on this workflow still live in the tracker, a muted note under it: `2 open issues on this workflow are in Linear. Move one from its card's menu.` (See section 5.)
- The Settings ▸ Workflows list gets a `Linear` / `GitHub` column showing `Tracked` or `Local` per workflow, hidden with no tracker.
- `shelbi workflow list` and `workflow show` print the same (`tracked` / `local`).
- New `Change::Tracked(bool)` and `Field::Tracked` in the shared editor state; the TUI's workflow editor gets the same row (a `[x] Track in Linear` toggle).

Wireframe, desktop workflow editor:

```
 Settings ▸ Workflows ▸ subtask                          [Duplicate]  [Save]
 ───────────────────────────────────────────────────────────────────────────
   Details
   ┌───────────────────────────────────────────────────────────────────────┐
   │ Name              [ subtask                                         ] │
   │ Description       [ A piece of a parent task, squash-merged into…   ] │
   │ Initial status    [ Backlog                                       ▾ ] │
   │ ───────────────────────────────────────────────────────────────────── │
   │ Track in Linear                                               ( ○── ) │
   │ New issues on this workflow stay on Shelbi's board. Nobody else on    │
   │ the Linear team sees them.                                            │
   │ 2 open issues on this workflow are in Linear. Move one from its       │
   │ card's menu.                                                          │
   └───────────────────────────────────────────────────────────────────────┘

   Statuses  5                                  [Manage statuses] [+ Add]
   ...
```

Wireframe, Settings ▸ Workflows list:

```
   Workflows                                                   [+ New]
   ┌───────────────────────────────────────────────────────────────────┐
   │ Name          Description                         Linear          │
   │ task      ★   Branch work with a review gate      Tracked         │
   │ subtask       A piece of a parent task…           Local           │
   │ design-lab    Quick exploration                   Local           │
   │ research      Notes and findings                  Tracked         │
   └───────────────────────────────────────────────────────────────────┘
```

## 2. Storage: one board from two stores

**[D4] An untracked issue lives in the existing filesystem store** (`~/.shelbi/projects/<name>/tasks/<id>.md`, the same files a no-tracker project uses). No new format, and disconnecting the tracker later leaves those issues exactly where they are.

**[D5] `IssueHome` on `IssueFile`.** A new field, set by every store on read:

```rust
pub enum IssueHome {
    Local,
    Tracker { backend: IssueTrackerBackend, identifier: Option<String>, url: Option<String> },
}
```

`identifier` is `ENG-123` / `#123`, `url` the tracker link. It rides `board-index.json` and `done-history.json` (serde default `Local` for a filesystem file, a schema-version bump on the index so a pre-field index reads cold). It is never written into a task's frontmatter or the tracker metadata: like `tracker_assignees`, it is read-side truth.

**[D6] `SplitStore`.** `build_store` returns, for a tracker project, `SplitStore { tracker: CachedIssueStore<GitHub|Linear>, local: FileSystemStore }` implementing `IssueStore`:

| Call | Routing |
|---|---|
| `list`, `list_open`, `list_closed`, `list_in_status`, `list_state`, `closed_page` | Union of both; freshness is the tracker half's (Warm only if the tracker half is Warm; the local half is always Warm). |
| `get`, `fetch_many*` | Local first (a file-exists check), then tracker. |
| `add` | Home from the spec (section 7's `--local` / `--tracked`), else the resolved workflow's `tracked`. |
| `move_status`, `set_fields`, `cancel`, `delete`, `claim`, `park_review`, `clear_parked`, `reject_review`, `list_comments`, `add_comment`, `move_status_and_unassign` | The issue's home. |
| `set_priority`, `renumber` | Merged column; see below. |
| `poll_changes` | Both halves; a composite cursor (tracker cursor, local watermark). |
| `viewer_login` | The tracker's. |

Readers that bypass the store:

- `read_board_with_cfg` (`board_index.rs:558`): the tracker half from `board-index.json` as today, the local half from a `tasks/` scan, unioned.
- `fold_assignment_overlay` (`board_index.rs:582`) folds **tracker-home issues only**. Today it overwrites every issue's `assigned_to` from `assignments/<id>`, which on a mixed board would wipe the local issues' frontmatter assignment. The TUI's review sidebar (`shelbi-tui/src/app.rs:680`) and `load.rs` review auto-load go through it.
- `occupancy.rs` and `mutate.rs:582` (`workspace_busy_with_other`) union frontmatter occupancy (local) with the overlay (tracker).
- The daemon's refresh loop keeps publishing a **tracker-only** index: `raw_issue_store_for` returns the tracker half, never the `SplitStore`. `board-snapshot.json` (the process cache) stays tracker-only too.
- The project change watch on `tasks/` must run for tracker projects as well, so a local card's move reaches the clients as fast as it does on a filesystem project. (Phase 3 verifies which watcher that is and that it is not gated on the backend.)

Readers that need no change because they read through the store or `read_board`: `issue list`, the awareness digest (`orchestrator/awareness.rs:600/628`), `zen.rs` `board_from_caches` / `open_board`, the GitHub merge reconcile's candidate read (`zen.rs:1551`), `pr_record.rs` `record_durable`, `resolve_pr_target`.

**[D7] Ordering a mixed column.** Dispatch takes the top of `ready`, so a local card must be rankable above a Linear one. The merged column has one order; `SplitStore::set_priority` computes the destination in the merged list, then writes each store's own rank so that sorting the union by `(rank, id)` reproduces it:

- Tracker issues keep the tracker's rank (Linear `sortOrder`, GitHub metadata `priority`).
- A local issue in a tracker project stores `rank: <f64>` in its frontmatter, in the tracker's rank space: the midpoint of its merged neighbours.
- Moving a tracker issue calls the tracker's `set_priority` with its position among tracker issues; local cards keep their ranks.
- GitHub renumbers a column to 0..N on every reorder; when `SplitStore` drives that renumber, it rewrites local ranks to stay between the same neighbours.
- A teammate reordering Linear can move tracker cards past local ones. That is acceptable: the local cards keep their place relative to the ranks they were given.

`renumber` on the local half is unchanged for a no-tracker project, which never sees `rank`.

**Search.** `github_store.rs:718` `search_issues` / Linear `searchIssues` cover the tracker half; the local half is filtered in-process with the same matcher the filesystem board uses. Union.

## 3. Ids

**[D8] One id namespace across both stores, enforced at creation; an id never changes when an issue moves.** Ids key the overlay (`assignments/<id>`), awareness estimates, the events log, branch names (`{{github_user}}/{{id}}`) and a subtask's `task` param, so a move that renamed an issue would break all of them.

- `issue add`'s uniqueness check (`mutate/add_edit.rs:516`) checks both halves, and `-2`, `-3` suffixing considers both.
- **Reserved shapes for new local ids**: a slug or `--id` may not match the tracker's native fallback ids, `^\d+$` (GitHub numbers) or `^<team-key>-\d+$` (Linear, case-insensitive). The slugger appends `-local` (`eng-123-local`); an explicit `--id` in that shape is refused with that suggestion. The rule applies only when a tracker is connected and only to new ids.
- A move keeps the id: local to tracker writes the Shelbi id into the tracker metadata (Linear attachment, GitHub fenced block), as every Shelbi-created tracker issue already does. Tracker to local keeps whatever id it had, including a native `eng-123`, so reserved shapes are not enforced on moved issues.
- **Collision on read** (only possible through out-of-band edits, such as two Shelbi projects sharing one Linear team with overlapping ids): the local issue wins, the tracker copy is left off the board, and `shelbi doctor` plus the error log name both. The local copy is the one Shelbi's routing state was made for, and a tracker issue is never edited by mistake.
- **Display.** A tracked card shows its tracker identifier (`ENG-482`); the Shelbi id stays the handle in the CLI, events and branches. `issue show` prints both (`id: tracker-per-workflow  linear: ENG-482  <url>`). Events carry the Shelbi id only, as today.

## 4. Mixed parents

**[D9] Both directions are allowed; nothing about merge-into-parent changes.**

- **Local subtask under a tracked parent** (the motivating case): the subtask's `task: <parent-id>` and `depends_on` resolve through `SplitStore::get`, which finds the parent in the tracker. `base_branch: jlong/{{task}}` resolves from the parent id, which is the same whichever store holds it. The squash-merge into the parent's branch is git-only. Linear sees only the parent and the PR, and its GitHub integration moves the parent through Linear's statuses as before.
- **Tracked subtask under a local parent**: allowed, with a creation warning (`creation_warning`, `ownership.rs:360`): `The parent design-lab-header is local; teammates on Linear will see a dependency they can't open.`
- **Dependency validation** moves from `FileSystemStore::add` (`validate_depends_on`, checks only `tasks/`) to `SplitStore::add` / `set_fields`, which check the union. Without this, a local issue that depends on a tracker id is refused today.
- **Parent progress.** No code computes it today, so nothing breaks. Linear shows tracked children only; that is the point of keeping subtasks local. A rollup (`3 of 5 subtasks done`, a comment on the tracked parent when a local child merges) is deferred, see For the user U3.
- **Native Linear sub-issues** (`parentId`) are not mapped today and stay unmapped. Deferred.

## 5. Flipping the setting, and moving one issue

**[D10] The workflow setting is the default for new issues only. Flipping it moves nothing.** An existing issue keeps its home until it is moved. Bulk-moving on save would create or cancel tracker issues as a side effect of a settings toggle, which is hard to undo and visible to a whole team.

**[D11] Changing an issue's workflow never changes its home.** A Linear issue moved onto `design-lab` stays a Linear issue. The board's workflow picker and `issue edit --workflow` say so when the two disagree (`ENG-482 stays in Linear. Make it local from its menu.`), and the issue pane shows both facts.

**[D12] Per-issue move, both directions.** This is the user's "choose to make one a Linear issue":

- CLI: `shelbi issue track <id>` (make it a tracker issue) and `shelbi issue untrack <id>` (make it local). The verbs match the setting's name.
- Desktop and TUI: a card-menu and issue-pane action, `Move to Linear` / `Make local` (named for the backend), from `BoardState::actions(id)` so the More menu and the card's context menu share it.
- Daemon: a new `MutationKind::MoveHome { to }` (control protocol bump), so a far client's move runs on the hub like `Delete` does.
- Mechanics reuse `issue_migrate.rs` for a single id (`new_issue_from`, the comment copy):
  - **Local to tracker**: create the tracker issue with the project's filters applied (team, project, label, assignee: the Linear plan's rule 3), the Shelbi metadata carrying the same id, status mapped by `external_id`, comments copied, `pr` carried; then delete `tasks/<id>.md` and its comments directory. If the create fails, nothing is deleted.
  - **Tracker to local**: write `tasks/<id>.md` (body, status, params, `pr`, `rank`, comments; `assigned_to` from the overlay), then **cancel** the tracker issue (Linear: canceled state; GitHub: close as not planned) with a comment `Moved to a local Shelbi board by <viewer>.`, and stamp `moved: local` into its Shelbi metadata. The tracker store filters `moved: local` issues off the board, so the canceled copy never shows beside the local one. See U1.
  - A move refuses an `active` issue (a worker is on it) with `Stop <workspace> first`, the same way delete refuses.
- **Tracker connect** (`tracker_connect.rs:164`) moves only issues whose workflow is tracked; issues on an untracked workflow stay local. Its preview count says so (`Moves 12 issues to Linear; 3 on local workflows stay on Shelbi's board.`).
- `shelbi issue-store migrate` keeps its whole-board meaning. Migrating a mixed project to `file_system` (disconnecting) moves the tracker half only; the local half is already there.

## 6. Everything that branches on the backend

The rule: **a decision about one issue follows its home; a decision about the project (budget, index freshness, status catalog) follows "a tracker is connected".** `Backend::is_remote()` on the project stays correct for the second kind.

| Area | Site | Today | Change |
|---|---|---|---|
| Ownership gate | `ownership.rs:269/284/313/394` | Project-wide `Unrestricted` vs `RequireAssignee` | **[D13]** `OwnershipGate::for_issue(&IssueFile)`: local is `Unrestricted`, tracker keeps the login gate. `event_owner_token` returns `None` for local, so local task lines carry no `owner=`, which the template already reads as "yours". |
| "Only work on issues assigned to me" | `zen.rs:15825`, `mutate/start.rs:131`, `issue.rs:1256`, `load.rs:1015/525`, `poller.rs:5641` | Project gate | Per-issue gate. A local issue is always the user's; the agent rule doesn't apply to it. |
| Zen `require_review` | `zen.rs:~15800` | Forced on for the whole project when the gate is not `Unrestricted` | Per issue: local issues follow filesystem-board semantics. |
| `zen scan` eligibility | `zen.rs:15693-15830` | Project gate | Per-issue gate; the board is the union. |
| Poller reconcile / status sync | `poller.rs:1172` `maybe_reconcile_issues` | Skipped on filesystem | Runs whenever a tracker is connected, over the tracker half (`poll_changes` of the tracker only). Local moves already write their own events. Linear's GitHub integration moving a tracked issue to In Review still arrives here. |
| Review slot owner | `poller.rs:6158/6164`, `review_ui.rs:621/631`, `review_session.rs:91` | Overlay when remote, else `assigned_to` | By home. |
| Concurrency token | `mutate.rs:216` `revision_is_authoritative` | `updated_at` trusted only on a filesystem board | By home. |
| Delete vs cancel | `issue_delete.rs:31` `DeleteEffect::for_tracker`, desktop `board_state.rs:951` | Per board | **[D14]** Per card: local is `Delete` (removes the file), Linear `Cancel`, GitHub `CloseNotPlanned`. |
| Edit | `issue.rs:1508` | `$EDITOR` on file vs `edit_on_tracker` | By home. |
| List / show owner column | `issue.rs:672/812` | Project gate | Per issue; plus a `BOARD` column (`linear` / `local`) and JSON `home`, shown only when a tracker is connected. |
| Activity open ids | `activity.rs:581` | Index for remote projects | Index for tracker ids, disk for local. |
| Board model | `shelbi-app/board.rs:825-831, 1099-1162` | `BoardProject` holds one gate, `remote_search`, backend | Per card: `IssueCard.home` and `tracker_owner` (already `None` for a filesystem card, so `startable()` is right for local cards once the gate is per issue). |
| PR creation / linking | `pr_record.rs`, `actions.rs` | Store-agnostic | No change to recording. Any tracker reference written into a PR body ([`Plans/pr-issue-linking.md`](pr-issue-linking.md)) is added only for tracker-home issues; a local issue's PR names no tracker issue. |
| GitHub merge reconcile | `zen.rs:1367` | Git hosting pass over `open_board` | No change; it reads the union and moves through the store. |
| Overdue / estimates | `awareness.json`, keyed by id | Store-agnostic | No change (ids are unique, D8). |
| Done history | `done-history.json` | Tracker closed issues | Tracker half only; local done issues come from disk. |
| Status / doctor | `status.rs:358/491/498`, `doctor.rs:62` | Budget sections when remote | Unchanged ("a tracker is connected"); doctor adds the id-collision check (D8). |
| Daemon refresh | `daemon/board.rs:114/148/246/706/826` | Remote projects only | Unchanged; publishes the tracker half. |
| Status catalog | `linear_statuses.rs`, `workflow_config.rs:332/566/1414` | Linear-managed, read-only | **[D15]** Unchanged: local issues use the same catalog. A local issue's status is a catalog id, so a move maps it by `external_id` with no translation table. See U4. |
| "Connect to issue tracker" | desktop `board_state.rs:861` | Shown when filesystem | Unchanged. |

Not tracker-related despite `is_remote()`: `review.rs:243`, `state_write.rs:25`, `diff/backend.rs:457/480`, desktop `review.rs:1521`, `workflow_editor.rs:769`, TUI `app.rs:56/1586` (all about a remote machine or host link).

### The board

**[D16]** A tracked card shows the tracker's mark and identifier on its meta line; a local card shows a muted `Local` tag. Both are marked so neither reads as the default (see U5). `IssueCard` gains `home`, with a row in `desktop/docs/parity.md` (TUI: the identifier or `local` before the workflow on the meta line).

```
 BACKLOG              TODO                  IN PROGRESS             REVIEW
 ┌──────────────────┐ ┌───────────────────┐ ┌──────────────────────┐ ┌──────────────────┐
 │ ◆ ENG-482        │ │ ◆ ENG-470         │ │ ⌂ Local              │ │ ◆ ENG-455        │
 │ Tracker per      │ │ Linear status     │ │ Header glow, design  │ │ Board filters    │
 │ workflow         │ │ sync on connect   │ │ lab                  │ │                  │
 │ task · me        │ │ task · me         │ │ design-lab · alpha   │ │ task · review    │
 └──────────────────┘ └───────────────────┘ │ ▓▓▓▓▓░░░ 40m / 90m   │ └──────────────────┘
 ┌──────────────────┐ ┌───────────────────┐ └──────────────────────┘
 │ ◆ ENG-490        │ │ ⌂ Local           │ ┌──────────────────────┐
 │ Docs sidebar     │ │ tpw-split-store   │ │ ◆ ENG-471            │
 │ task · other:sam │ │ subtask · ENG-482 │ │ Remote tabs          │
 └──────────────────┘ └───────────────────┘ │ task · bravo         │
                                             └──────────────────────┘
  ◆ = Linear (GitHub shows its mark and #123)   ⌂ Local = on Shelbi's board only

 Card menu (local card):   Start · Edit · Move to Linear · Delete
 Card menu (Linear card):  Start · Edit · Make local · Cancel in Linear
```

The `subtask · ENG-482` meta shows a local subtask's parent by the parent's identifier. A board filter by home (All / Linear / Local) is deferred.

## 7. The orchestrator's side

**How it chooses.** The workflow decides by default; the orchestrator picks the workflow, and can override per issue.

- `shelbi issue add` gains `--local` and `--tracked` (mutually exclusive) to override the workflow's setting for this one issue. With neither, the workflow's `tracked` decides (D10). With no tracker connected, both flags are accepted and ignored, so instructions work in any project.
- `shelbi workflow list` prints `tracked` / `local` (section 1), so the orchestrator sees which workflows keep work local.
- Task lines for local issues carry no `owner=` (D13), which the template already defines as "yours". No new event token.

**Template changes** (`crates/shelbi-state/src/default_orchestrator.md.template`):

- `## How to decide`, **New work request**: add a paragraph. When the project has an issue tracker, file work the user hasn't asked to track there (a quick experiment, design-lab work, scratch work, your own notes) on a workflow that `shelbi workflow list` marks `local`, or with `shelbi issue add --local`. Don't create a tracker issue only to have something to manage. File work the user wants tracked, and anything they named a tracker issue for, as tracked. When unsure which they want, ask once.
- Subtasks: the subtask workflow's own setting decides; don't pass `--tracked` to a subtask unless the user asked for it.
- `## Reaction rules`, the ownership paragraph (`:590-605`): reword "A line with no `owner=` is from a filesystem board" to "A line with no `owner=` is a local issue (a filesystem board, or an issue kept off the tracker), and every local issue is yours."
- `## Tool surface`: list `--local` / `--tracked` on `issue add`, and `shelbi issue track|untrack <id>` ("only when the user asks").
- Review `default_zenmode.md.template:31` ("on an external issue tracker the scan also already excludes any issue not assigned to you"): add that local issues on a tracker project are always eligible.

## 8. Existing installs

- **Workflows: no sniffer.** `tracked` defaults to true, so every existing workflow behaves exactly as today, and a no-tracker project never reads it. No shipped workflow template changes: per the request, every workflow is on by default, including `subtask`. Users who want local subtasks flip that one switch.
- **Orchestrator instructions: one `NeedsJudgment` sniffer**, `ORCH_LOCAL_ISSUES_GUIDANCE_MISSING`, modelled on `sniff_claim_on_start_dispatch` (`config_upgrade.rs:1453`). It fires on an orchestrator `instructions.md` that lacks the marker `issue add --local`, and the finding text names the three template edits in section 7. NeedsJudgment because it is user-customizable prose.
- **Zen mode file: folded into the same finding** (it names `zenmode.md`'s line) rather than a second sniffer, since the change there is one sentence.
- **Data**: `board-index.json` schema bump (D5) forces one cold read on upgrade, which the daemon refills on its next tick. Local `rank` (D7) is written only when a tracker project reorders a local card.

## 9. Phasing

Umbrella **`tracker-per-workflow`** on the `task` workflow (branch `jlong/tracker-per-workflow`, one PR, reviewed as a whole). Children on `subtask` (param `task: tracker-per-workflow`), squash-merged into the umbrella's branch in order. Each child builds, passes clippy for both workspaces where it touches shared crates, and keeps the existing suites green; the root `Cargo.lock` does not move.

The umbrella's own body is the integration pass: run an end-to-end mixed board against `FakeLinear` and the `gh` stub, then hand off.

- [x] **tpw-config**: the `tracked` workflow setting, no behaviour yet.
  - `Workflow.tracked: bool` (default true, omitted when true) in `shelbi-core`, round-trips through `WorkflowConfig` and `save_workflows`; an absent key reads true; `tracked: true` is never written.
  - `shelbi workflow list` / `show` print `tracked` / `local` when the project has a tracker.
  - Tests: YAML round-trip both ways; a scaffolded project's workflows have no `tracked:` line.
- [x] **tpw-home**: every issue knows its home, no routing yet.
  - `IssueHome` on `IssueFile` (D5); `FileSystemStore`, `GitHubStore` and `LinearStore` set it on every read path (`list*`, `get`, `fetch_many*`, `closed_page`, `poll_changes`), with identifier and url for tracker issues.
  - `board-index.json` schema bump; a pre-bump index reads cold.
  - `IssueCard.home` in `shelbi_app::view`, a `desktop/docs/parity.md` row (`parity_doc.rs` passes).
  - `issue show` prints the identifier and url; `issue list --format json` has `home`.
  - Tests per store; FakeLinear and gh-stub fixtures assert identifier and url.
- [x] **tpw-split-store**: one board from two stores (needs tpw-config, tpw-home).
  - `SplitStore` per the D6 table; `build_store` returns it when a tracker is connected; `raw_issue_store_for` and the daemon keep the tracker half only.
  - `read_board_with_cfg` unions; `fold_assignment_overlay` folds tracker-home issues only (a test that a local issue's `assigned_to` survives the fold); occupancy unions.
  - `issue add`: home from `--local` / `--tracked`, else the workflow's `tracked`; id uniqueness over both halves; reserved local id shapes (D8); dependency validation over the union (D9).
  - Merged ordering (D7): `issue prio` on a mixed column puts a local card above a Linear one and back, and survives a GitHub renumber.
  - Composite `poll_changes` cursor; search unions.
  - The `tasks/` change watch runs for tracker projects (a local move reaches a client without a restart).
  - Doctor reports an id held by both halves; the board shows the local one.
  - Tests: a mixed project on FakeLinear and on the gh stub: add one of each, list, move, prioritize, comment, subtask (local) under a tracked parent resolves `base_branch` and `resolve_pr_target`.
- [x] **tpw-ownership**: every per-issue decision follows the home (needs tpw-split-store).
  - `OwnershipGate::for_issue`; the sites in section 6's table (zen scan, `require_review`, start, resume, review load, active-gate pass, review slot owner, `revision_is_authoritative`, list/show owner, activity ids) use it.
  - Local task lines carry no `owner=`; a local `ready` issue is dispatched with the "Only work on issues assigned to me" rule on.
  - Delete vs cancel per card (CLI, desktop, TUI); `issue edit` opens `$EDITOR` for a local issue in a tracker project.
  - Poller reconcile runs over the tracker half and emits no line for local issues.
  - Tests: zen scan on a mixed board admits the local issue and a `me` tracker issue, skips an `other:` one; deleting a local card removes its file and leaves the tracker untouched.
- [x] **tpw-move**: move one issue between homes (needs tpw-ownership).
  - `shelbi issue track <id>` / `untrack <id>`; `MutationKind::MoveHome` (protocol bump; far clients route through the hub).
  - Local to tracker: filters applied, id kept, comments and `pr` carried, local file removed only after the create succeeds.
  - Tracker to local: file written first, then the tracker issue canceled / closed with the comment and `moved: local` metadata; the tracker store hides it.
  - Refuses an `active` issue.
  - Card menu and issue pane action in both clients from `BoardState::actions`; if it becomes a registry command, the `CommandKind` gets its effect, a `command_scenarios.rs` scenario and both clients' arms.
  - Tracker connect moves only tracked-workflow issues and says how many stay local.
  - `issue edit --workflow` / the board's workflow picker warn when the new workflow's setting disagrees with the issue's home (D11).
  - Tests: a round trip local, Linear, local keeps id, branch, comments and status.
- [x] **tpw-ui**: the setting and the marks in both clients (needs tpw-config, tpw-home; can land beside tpw-split-store).
  - Workflow editor switch row (D3) in desktop and TUI, hidden without a tracker, label named for the backend; the "N open issues are in Linear" note.
  - Settings ▸ Workflows list column; desktop and TUI.
  - Card marks (D16) in both clients; desktop visual check in light and dark.
  - Each client's registry smoke test still passes.
- [x] **tpw-orchestrator**: instructions and upgrade (needs tpw-split-store).
  - Template edits in section 7; `--local` / `--tracked` documented in `issue add --help`.
  - `ORCH_LOCAL_ISSUES_GUIDANCE_MISSING` NeedsJudgment sniffer with a test that it fires on the old template and not the new one.
  - The awareness-instructions marker blocks stay balanced (the template's existing marker-block tests pass).
- [x] **tpw-docs**: site docs (after the rest).
  - `site/content/docs/concepts/linear.mdx` and the GitHub concept page: a "Keeping work local" section; the workflow configuration reference gains `tracked`; CLI pages for `issue track|untrack` and the new `issue add` flags. No em dashes. `npm run lint && npm run build` pass.

## For the user

Answered by the user on 2026-12-02. The phases below follow these answers.

- **U1. Making a tracker issue local: cancel it and hide it.** It's canceled in Linear (closed as not planned on GitHub) with a comment saying it moved, stamped `moved: local`, and hidden from Shelbi's board. This was the recommendation; tpw-move does it as planned.
- **U2. Bulk move: add one.** The user chose to have it, which changes the recommendation. When a workflow's `tracked` setting is flipped and open issues on that workflow live in the other place, the workflow editor offers **Move these N issues** (to local when turned off, to the tracker when turned on). It runs the same per-issue move (D12) over each issue in turn, skips `active` issues (a worker is on them) and reports which ones it skipped, and never fires without that explicit action: flipping the switch alone still moves nothing (D10 stands). The CLI gets `shelbi workflow move-issues <workflow> --to local|tracker`. This is part of **tpw-move** (CLI and core) and **tpw-ui** (the editor action).
- **U3. A local subtask leaves no trace on its Linear parent.** This was the recommendation; no rollup and no comment.
- **U4. Local workflows can't use statuses the tracker doesn't have.** The user didn't answer this one, so the recommendation stands (D15).
- **U5. Cards: only tracked cards are marked.** This changes D16. Tracked cards show the tracker's mark and identifier (`◆ ENG-482`, GitHub's mark and `#123`). Local cards look exactly as filesystem cards do today, with no `Local` tag. Remove the `⌂ Local` tags from the board wireframe in section 6; the card menu actions are unchanged.

## Deferred

- Board filter by home (All / Linear / Local).
- Mapping a tracked subtask under a tracked parent to Linear's native sub-issue `parentId`.
- Bulk move on a workflow flip (U2), a parent progress rollup (U3), local-only statuses (U4).
