# Projects without Git, and issues without commits

Status: approved 2026-12-22, all eight decisions as recommended. In progress. Issue `standalone-project-workflows` (GitHub #2865). Builds on [`Plans/workflows.md`](workflows.md), [`Plans/tracker-per-workflow.md`](tracker-per-workflow.md), [`Plans/workflow-transition-hooks.md`](workflow-transition-hooks.md) and [`Plans/default-install-experience-workflows-and-agents.md`](default-install-experience-workflows-and-agents.md). Code references were read at commit `62b409d1`; `orch/` is `crates/shelbi-orchestrator/src/`, `core/`, `state/`, `app/` and `cli/` are the matching crates' `src/`.

## Summary

Two features, one idea: a workflow says what an issue hands off, and a project says what it has to work with. Neither should be guessed from the other.

1. **Issues that don't produce commits** (feature 2). A workflow declares `produces: result`. The worker writes a short result instead of commits, Shelbi stores it, and the reviewer sees it where the diff would be.
2. **Projects without Git or GitHub** (feature 1). A project can be set to "No Git". One workspace works directly in the folder, Git and GitHub actions are skipped and say so, and nothing asks for a repository.

**Ship them separately, commit-free issues first.** Most of it already works, it helps every existing project, and a plain folder needs it: without Git, every handoff is commit-free. Local Git projects mostly work since #2862 and need one fix (repositories with no commits), which can ship on its own at any time.

Four things found on the way that you may not expect:

- **A plain folder is treated as a GitHub project today**, then fails at its first dispatch.
- **"Initialize a Git repository here" leads to the same failure.** It runs `git init` with no commit, so there is no `main` to cut a branch from.
- **Moving a card by hand runs an edge's actions only if the edge has `merge`.** A `delete_branch` or a `run: [deploy]` on any other edge silently does nothing. Accepted research issues in this project still have their branches because of it.
- **[`Plans/workflows.md`](workflows.md) is wrong about workflows with no `transitions:`.** It says they have no side effects. They still refuse a handoff with no commits, and they still push the branch.

## What happens today

### Commit-free issues

| Case | Today | Where |
|---|---|---|
| `transitions:` present, no edge pushes, opens a PR, merges or restacks | Works. Zero-commit handoff is accepted, nothing is pushed, done merges nothing | `Workflow::produces_no_branch` `core/workflow.rs:567`; `handoff_has_no_branch_work` `orch/poller.rs:4342`; test at `orch/poller.rs:12771` |
| No `transitions:` block | Zero-commit handoff refused (`no-commits-ahead`). With commits, the branch is pushed, but no PR is opened and nothing merges at done | `touches_git` `orch/poller.rs:4249`; empty action list `core/workflow.rs:314` |
| No review status and no `merge` edge | The ready marker is thrown away (`no-forward-target`) and the issue stays in progress | `orch/poller.rs:3351` |
| Edge without `merge`, moved by hand or accepted | Status changes, `actions:` and `run:` don't run. A test pins this | `declares_merge` `orch/transition_move.rs:342`; `approve_review_task` `orch/review_ui.rs:371`; test `orch/transition_move_tests.rs:491` |

[`Plans/workflows.md`](workflows.md) sections 2 and 12 describe the second row as "pure bookkeeping". The public docs are right (`site/content/docs/configuration/workflow.mdx`, "Work with no branch"). The doc comment on `produces_no_branch` is half right: that flow still pushes, but no longer opens a PR.

What is missing even where it works:

- **The intent is inferred**, from which actions happen to be listed. Adding one `push_branch` flips the meaning of the whole workflow.
- **No result is recorded.** The prompt (`compose_prompt`, `orch/workspace.rs:6737`) asks for the ready marker "when the deliverable is finished" and never asks where the deliverable is. The reviewer gets an empty diff ("No changes on this branch").
- **A branch is still cut and saved on the issue** (`ensure_branch_for_in_progress`, `orch/lifecycle.rs:321`).
- **Leftover files are missed.** The clean-worktree check is skipped for these handoffs, then the next dispatch to that workspace is refused by `require_clean_worktree` (`orch/workspace.rs:7327`, `7431`).
- **Zen has no path.** `probe_in_workflow` (`orch/zen.rs:8115`) needs a branch and a repository. The orchestrator improvises instead: `events.log` has reasons like `orchestrator:zen-accept_plan_docs:Plans/split-panes.md`.
- **Missed-marker recovery can't work.** The orchestrator's heartbeat and overdue rules require "Branch is ahead of `main`" (`state/default_orchestrator.md.template:850-856`, `939-945`).

### Projects without Git or GitHub

| Project | Today |
|---|---|
| Plain folder | Can be created (a warning, not an error: `orch/project_create/mod.rs:538`). First dispatch fails with `branch-cut: ... base main does not exist` (`orch/lifecycle.rs:160`) |
| `git init`, no commits yet | Same failure. `git_init` (`orch/project_create/mod.rs:1000`) makes no commit |
| Local Git, at least one commit, no remote | Works: branches, worktrees, review, plain-git merge (#2862) |
| Git with a remote elsewhere | Works, no PRs |
| GitHub | Works |

`state/git_host.rs` has two answers, GitHub and local. When Git can't read the folder it answers GitHub on purpose, so an outage never silently changes a project's behavior. A plain folder falls into that case. Any fix has to keep the protection.

### Everything that assumes Git, a remote, `gh` or a branch

| Area | Assumption | Where |
|---|---|---|
| Creating a project | Git is recommended; `git init` offered and on by default; declining gives a project that can't dispatch | `app/new_project.rs:105`, `294`, `324`, `639`; `app/overlay/add_project.rs`; `desktop/src/views/add_project.rs:1097`; `cli/wizard.rs:220` |
| Project file | Always writes `default_branch` and `default_workflow: task` | `orch/project_create/mod.rs:687` |
| Dispatch | Cuts a branch before the card moves | `orch/mutate/start.rs:160`; `orch/lifecycle.rs:75`, `152`, `321` |
| Branch names | Ask `gh` for the login, else `user/` | `orch/branch.rs:112` |
| Worktrees | `git worktree add`; with an `origin`, a failed fetch is a hard error | `orch/workspace.rs:7197`, `7260`, `7579`, `7936`, `7967` |
| Worktree repair and removal | `rm -rf` on a workspace directory with no `.git` | `orch/workspace.rs:7250`, `7406`, `7799`, `8006`, `8051` |
| Workspace pool | Add, rename and remove use Git worktree commands | `orch/pool_admin.rs:1027`, `1059`, `1125` |
| Handoff | Checks commits, rebases, pushes, detaches | `orch/poller.rs:3217`, `4225`, `4996` |
| Actions | `push_branch`, `merge`, `restack`, `delete_branch` need a repository; PR actions check for GitHub | `orch/actions.rs:281`, `474`, `645`, `968`, `1779`, `1823` |
| Review workspaces | Check out a branch and always run the Review agent. Auto-loading only applies to statuses tagged `review` | `orch/load.rs:721`, `905`, `925` |
| Review and diff views | Compare a branch with its base | `orch/review_ui.rs`; `app/diff/git.rs`; `app/review.rs:42` |
| Zen | Branch, worktree and repository for the probe; GitHub for PR and CI steps (checked) | `orch/zen.rs:1063`, `8115` |
| PR and CI polling, status | GitHub only, already checked | `orch/ci_poll.rs:120`; `orch/pr_record.rs:100`; `cli/commands/status.rs:229` |
| Docs | `branch` or `folder` of the repository, no other choice | `core/docs.rs`; `orch/docs.rs:174`, `184`; `crates/shelbi-docs/src/sync/mod.rs` |
| Changelog | Already has a `state` source that needs no Git | `core/changelog.rs:185` |
| Remote machines | Readiness check requires a Git checkout there | `orch/machine_readiness.rs:534` |
| Startup tools check | Git and GitHub CLI are always listed as missing | `app/prereqs.rs:164`, `208` |

## Design: issues that don't produce commits

### 1. The workflow says what it hands off

```yaml
name: research
produces: result        # changes (default) | result
```

- `changes`: the issue changes the project's files. Today's behavior.
- `result`: the issue hands off a written result. No branch, commit, PR or merge.

With no `produces:` key, `produces_no_branch()` decides as it does now, so no existing file changes meaning. `produces: result` together with `push_branch`, `open_pr`, `merge` or `restack` is a validation error that names the edge. It overrides the missing-`transitions:` rule, so a short workflow file is enough.

An older Shelbi ignores the key (workflow files don't reject unknown keys), so shipped `result` workflows also declare `transitions:` and behave the same on both.

*Alternatives.* Keep inferring: no new key, but one added action silently changes the workflow, and there is nowhere to hang "a result is required". A flag on each issue: flexible, but the issue asks for the workflow to decide, and people would have to remember it every time. Making a missing `transitions:` mean "no side effects", as the old plan says: old projects on the `default` workflow would stop pushing and could lose work.

### 2. The worker writes a result

The worker writes `.shelbi/result.md` in its workspace, then the ready marker. This is the pattern `pr-body.md` and `review-path` already use, and it works over SSH.

```markdown
---
outcome: succeeded            # succeeded | failed | partial
links:
  - https://status.example.com/deploys/812
  - docs:Plans/auth.md
---
Deployed v1.8.2 to production. Health checks pass.

- Previous version: v1.8.1 (roll back with `make rollback`)
```

The first line is the summary. Frontmatter is optional and `outcome` defaults to `succeeded`.

At handoff the hub:

1. **Refuses, with one message to the worker,** if there is no result (`no-result`), or if the workspace has changed files or commits (`unexpected-changes`). Nothing is deleted. The message says to put the content in the result or the docs, or ask for the issue to move to a workflow that produces changes.
2. **Saves the result** at `~/.shelbi/projects/<name>/results/<issue>/<n>.md`, one file per round, so a bounced issue keeps its history.
3. **Posts it as a comment** when the issue lives on GitHub or Linear. If posting fails, it retries later and never blocks the handoff.
4. **Moves the issue** to its review status. With no review status, it goes to done when the outcome is `succeeded`; otherwise it stays in progress and the orchestrator is told.

Rule 1 applies only to workflows that say `produces: result`. An inferred one is asked for a result, never refused, and still pushes any commits as today.

*Where to keep it: alternatives.*

| Option | For | Against |
|---|---|---|
| **Hub file, plus a comment on tracker issues** (recommended) | Works offline and with any tracker; a tracker outage can't block a handoff; teammates still see it | Two copies; the hub's is the real one |
| Comment only | One copy | Every review needs a tracker read, and no Shelbi screen shows comments today |
| Issue field or body | Travels with the issue | Long text in frontmatter; rewrites the user's own text |
| Project docs | Good for long writing | Not every project has docs; a deploy record isn't a document |

Long deliverables still belong in the docs. The result links to them.

### 3. The reviewer sees the result

A result issue in review opens straight from its row, with no review workspace and no Review agent. The row's second line shows the summary where the branch name goes.

```
 READY FOR REVIEW
 ▸ Deploy v1.8.2                          #412
   ✓ Deployed v1.8.2 to production.

┌ Deploy v1.8.2 ───────────────────────────────────────────┐
│ Result · succeeded · bravo · 4 min ago        Round 1 of 1│
│                                                          │
│ Deployed v1.8.2 to production. Health checks pass.       │
│                                                          │
│ - Previous version: v1.8.1 (roll back with               │
│   `make rollback`)                                       │
│                                                          │
│ Links                                                    │
│   status.example.com/deploys/812                         │
│   docs: Plans/auth.md                                    │
│                                                          │
│ [ Accept ]   [ Send Back… ]   [ Open Workspace ]          │
└──────────────────────────────────────────────────────────┘
```

A failed outcome reads `✗ Result · failed` in the error color, and Accept asks first: "This result says it failed. Accept it anyway?" View Diff, the branch row and the PR row are hidden. `shelbi issue result <id>` prints the same text.

The model lives in `shelbi-app` and both clients draw it. Each new view field gets its row in `desktop/docs/parity.md`.

### 4. No branch is cut

For `produces: result` in a Git project, dispatch skips the branch cut and leaves `branch:` empty. The worktree is checked out detached at the fresh base, as review workspaces already are. The worker can read the code and run tools, and accepting leaves nothing to clean up. An issue that depends on a result issue is cut from the normal base.

### 5. Edges run when a card reaches done or canceled

A hand move, a board drag or an Accept into a **done or archived** status runs that edge in full, whether or not it merges:

- `run:` commands go first and gate the move, as `merge` does. A failed deploy leaves the card in review with the error shown.
- `close_pr` and `delete_branch` run after the move, best effort.
- `delete_branch` on a cancel skips a branch whose commits exist nowhere else, and says so.

Other hand moves stay as they are: dragging a card to review still doesn't push or open a PR, which is what the existing test protects.

This gives deployment workflows two shapes:

| Shape | Flow | Needs |
|---|---|---|
| Deploy, then confirm | The agent deploys while in progress and records the outcome; you review it | Sections 1 to 3 |
| Approve, then deploy | The agent checks the revision and records a plan; Accept runs `run: [./deploy.sh]` | Section 5 as well |

`run:` uses the assigned workspace's directory, which may have moved on to another issue by the time you accept. For a `result` workflow it runs in the hub's project folder instead, with the result file's path in `SHELBI_RESULT`.

### 6. Zen and the orchestrator

- `shelbi zen probe` on a result issue returns a small report (`kind: result`, the outcome and summary) instead of an error.
- Zen may accept a `succeeded` research or planning result after reading it. It never accepts `failed` or `partial`, and never accepts across an edge with `run:` unless the workflow's `zen:` block allows it.
- Missed-marker rules use "a result file exists" in place of "branch is ahead".

## Design: projects without Git or GitHub

### 7. One answer to "what does this project have?"

`GitHosting` becomes a `Capabilities` value with four states, and everything in the table above asks it.

| State | When | Shown as |
|---|---|---|
| No Git | `git.host: none`, set on purpose | "No Git". Quiet, no warnings |
| Local Git | Repository, no GitHub origin | "Local git", as today |
| GitHub | GitHub origin, or `git.host: github` | "GitHub", as today |
| Problem | Expected Git or GitHub, but it can't be used | Warning that names the cause and the fix |

**No Git is never detected, only chosen.** If a project that expects a repository finds none (drive not mounted, `.git` deleted), that is a problem to report. The existing protection stays: a failed read never changes how a project behaves.

An older Shelbi refuses to load a project with `git.host: none`, because that key's values are strict. That is the right failure: ignoring it would treat the folder as a GitHub project.

Settings ▸ Project:

```
  Code host                              [ No Git               ⇅ ]
  Workspaces share this folder. No branches, pull requests or merges.

  Code host                              [ Automatic            ⇅ ]
  ⚠ No Git repository found in ~/Work/handbook.
    Initialize one, or choose No Git.

  Code host                              [ GitHub               ⇅ ]
  ⚠ Not signed in to GitHub. Run `gh auth login`, then check again.
```

### 8. Skipped and required actions

Built-in actions are skipped when the project doesn't have what they need. `open_pr` already does this. The others follow, so the shipped `task` workflow runs unchanged in every kind of project.

| Action | No Git | Local Git, no remote | GitHub |
|---|---|---|---|
| `push_branch` | skipped | skipped | runs |
| `open_pr`, `close_pr` | skipped | skipped | runs |
| `merge` | skipped, changes are already in the folder | plain-git merge | runs |
| `delete_branch`, `restack` | skipped | runs | runs |
| `run:` | runs | runs | runs |

A skip is recorded once per edge in the issue's activity: `Skipped: open pull request (this project isn't on GitHub)`. A configured integration that fails is never a skip. It keeps today's error and retry.

A workflow that can't do without an integration says so:

```yaml
requires: [github]      # git | remote | github
```

It is checked when an issue is started, not at handoff, so nobody finds out after the work is done:

```
Can't start `release-notes`: its workflow `release` needs GitHub, and
this project has no Git repository.

  Use another workflow:  shelbi issue edit release-notes --workflow task
  Or connect GitHub:     Settings ▸ Project ▸ Code host
```

*Alternative:* marking single actions as required (`open_pr: required`). More precise, but it fails after the work is finished. It can be added later without conflict.

### 9. Workspaces in a plain folder

| Option | Parallel changes | Review and undo | Cost and risk |
|---|---|---|---|
| **A. One folder workspace** (recommended) | One issue at a time | List of changed files, no undo | Small. Changes are live at once |
| B. Take turns: any workspace, one at a time | One at a time | Same as A | Agents' hook files collide in one folder; needs a new lock |
| C. A copy per workspace, copied back | Yes | Compare copies | Large folders; Shelbi has to write its own merge |
| D. A hidden Git repository in Shelbi's state | Yes | Full diff, merge and undo | Needs Git installed; copies every file, secrets and large media included; merges into a folder you may be editing; every Git call that uses the project folder has to change |

**Recommendation: A.** One workspace, the first by default, runs in the project folder and takes every issue that produces changes. The others run `result` issues in their own scratch directories and can read the folder. "One issue at a time" needs no new lock, because a workspace already holds one active issue.

D is the only option with real parallel work and undo. If people ask for that, the honest first answer is "initialize Git", which gives the same thing in the open. D stays possible later without changing anything here.

Details:

- **Safety.** Today a workspace is one path, and several functions `rm -rf` it. It becomes a type with two cases, `Worktree` and `Folder { folder, scratch }`. Delete and repair functions accept only a worktree or the scratch directory, so passing the user's folder doesn't compile.
- **Where files go.** The scratch directory stays at `<folder>/.shelbi/wt/<workspace>/`. The ready marker and result keep their paths, and they are inside the agent's working directory, so no extra permission prompts.
- **Hooks.** The folder workspace uses `<folder>/.claude/settings.local.json`. The existing merge that preserves a user's own file applies. Shelbi's entries are removed when the workspace is.
- **Handoff.** A `changes` issue has no commits to check, so the ready marker is enough. A result file is asked for and shown, but not required.
- **What changed.** Shelbi lists the folder (path, size, modified time) at start and at handoff, and the review shows the difference. It skips `.shelbi/`, `node_modules` and similar, and gives up above 50,000 files with a note. Your own edits in that time appear too, and the screen says so.
- **Bouncing.** The issue goes back to the folder workspace when it is free. Accepting moves the card and changes no files.
- **Machines.** Local only. There is no way to sync a plain folder, so adding a remote machine is refused with "This project has no Git repository, so other machines can't get its files."

```
┌ Update the onboarding checklist ─────────────────────────┐
│ Changed files · 3               Already in ~/Work/handbook│
│   M  onboarding/checklist.md                              │
│   A  onboarding/laptop-setup.md                           │
│   D  onboarding/old-checklist.md                          │
│ Includes any edits you made while this was in progress.  │
│                                                          │
│ [ Accept ]   [ Send Back… ]   [ Open Folder ]             │
└──────────────────────────────────────────────────────────┘
```

### 10. Creating a project

The checkbox becomes a choice. Git stays the default.

```
  Folder   ~/Work/handbook                          [ Browse… ]
  This folder isn't a Git repository.

  (•) Initialize Git here
      Issues can run in parallel, and you review each one's diff.
      Commits the 42 files already here.
  ( ) Use it without Git
      One issue changes files at a time, right in this folder.

                                                  [ Continue ]
```

- **Initialize Git makes the first commit.** An empty first commit isn't enough: the files would stay untracked and every worktree would be empty. If the folder has no `.gitignore`, or has files that look like secrets or are over 50 MB, the page lists them and asks before committing. If Git has no name or email set, it says how to set them.
- **Without Git** writes `git.host: none`, uses local issues, and leaves out `default_branch`.
- **CLI:** `shelbi init --no-git`. With `--yes` and no flag it still initializes Git, as today.
- **An existing repository with no commits** gets a clear message at dispatch: "This repository has no commits yet, so a workspace would be empty. Commit your files, then start the issue again."

### 11. Docs, changelog and tools

- **Docs** gain `source: state`, a plain directory in Shelbi's project state, matching the changelog's. No history or sync in the first version. It is the default for No Git projects, because result issues often need somewhere to write.
- **Changelog** already works with `state`; No Git projects default to it.
- **Tools check.** A missing Git or GitHub CLI is listed as optional and doesn't hold up startup. Each is asked for when a project needs it. On Windows, Git stays required, because Git for Windows provides the shell Shelbi uses.

## Existing projects and workflow files

| Existing setup | What changes |
|---|---|
| GitHub project, shipped or custom workflows | Handoff, PRs, merges and CI stay the same. Canceling a card now runs the `close_pr` and `delete_branch` its workflow already lists |
| Workflow with commit-free `transitions:` (like `research` here) | Works as before. The worker is now asked for a result. `delete_branch` on done starts working |
| Workflow with no `transitions:` | No change, plus an upgrade finding |
| Local Git | No change |
| Plain folder that never worked | Now reports the problem and offers No Git or `git init` |

Upgrade findings (`cli/commands/config_upgrade.rs`). All are `NeedsJudgment`: they touch files people edit, or change when a handoff is accepted.

| Code | Finds | Asks for |
|---|---|---|
| `WORKFLOW_PRODUCES_UNDECLARED` | Commit-free by inference | Add `produces: result` |
| `WORKFLOW_TRANSITIONS_MISSING` | No `transitions:` and no `produces:` | Declare the edges, or `produces: result` |
| `WORKFLOW_TERMINAL_EDGE_ACTIONS` | A `run:` on a done or canceled edge without `merge` | Confirm it should run, since it never did on a hand move |
| `ORCH_RESULT_ISSUES_MISSING` | Orchestrator copy without the result rules | Add them, and fix the missed-marker rules |
| `ZEN_RESULT_ISSUES_MISSING` | `zenmode.md` without the result path | Add the shipped paragraph |

The developer instructions need no finding, because the dispatch prompt carries the result steps. [`Plans/workflows.md`](workflows.md) sections 2 and 12 are corrected with the first issue.

## Work breakdown

Each issue merges on its own. Work on shared crates runs the root and the desktop checks.

### Track A: issues that don't produce commits

- [x] **A1. `result-workflow-field`** (no dependencies)
  - `produces:` parses, validates and round-trips; a conflicting edge is an error naming it.
  - Files without the key behave exactly as before (tests for all three existing shapes).
  - The workflow editor shows it in both clients. `WORKFLOW_PRODUCES_UNDECLARED` and `WORKFLOW_TRANSITIONS_MISSING` ship.
  - Site docs and [`Plans/workflows.md`](workflows.md) corrected.
- [x] **A2. `result-handoff`** (after A1)
  - The prompt asks for a result; the hub reads, saves and comments, locally and over SSH.
  - A declared workflow refuses `no-result` and `unexpected-changes` once per reason, deleting nothing.
  - With no review status, a succeeded result reaches done; a failed one stays and tells the orchestrator.
  - A tracker outage doesn't block the handoff. `shelbi issue result` prints it.
- [x] **A3. `result-review-ui`** (after A2)
  - Both clients show the result, outcome, links and rounds, and hide the diff, branch and PR rows.
  - Opening one uses no review workspace, even if the status is tagged `review`.
  - Accept on a failed result confirms first.
- [x] **A4. `terminal-edges-run`** (no dependencies)
  - CLI move, board drag and Accept into done or archived run the whole edge; a failed `run:` leaves the card in place.
  - Hand moves to other statuses still run nothing. `delete_branch` never removes the only copy of commits.
  - `WORKFLOW_TERMINAL_EDGE_ACTIONS` ships.
- [x] **A5. `result-no-branch`** (after A2)
  - No branch is created or saved; the worktree is detached at a fresh base.
  - Resume, provider switch and machine views work with no branch. Dependents use the normal base.
- [x] **A6. `result-zen-instructions`** (after A2, A4)
  - The probe reports `kind: result`; Zen never accepts a failed result, or a `run:` edge without permission.
  - Orchestrator and Zen templates updated, with their two findings.
- [x] **A7. `result-shipped-workflow`** (after A3, A5, A6)
  - New projects get `research`. The site has a guide for it and for both deployment shapes.
  - End-to-end test: deploy an existing revision, record it, accept, done, with no commit or branch.

### Track B: projects without Git or GitHub

- [x] **B1. `first-commit`** (no dependencies; a bug fix that can go first)
  - "Initialize Git" commits the existing files, after the check for secrets and large files.
  - A repository with no commits gives the clear message at dispatch.
- [x] **B2. `project-capabilities`** (no dependencies)
  - The four states, `git.host: none`, and the Settings messages in both clients.
  - A missing or unreadable repository is reported as a problem and never read as No Git. A No Git folder inside someone else's repository doesn't pick up that repository.
  - GitHub and local Git routing tests pass unchanged.
- [x] **B3. `skipped-and-required-actions`** (after A1, B2)
  - Skips are recorded once per edge. `requires:` is checked at start, with the message above.
  - A GitHub sign-in or network failure is never recorded as a skip.
- [x] **B4. `folder-workspace`** (after A2, B3)
  - The two-case workspace type; no delete function accepts the project folder.
  - An issue in a plain folder goes from todo to done with no `git` or `gh` on `PATH`.
  - A second `changes` issue waits; `result` issues run alongside. Remote machines are refused.
- [x] **B5. `folder-review`** (after A3, B4)
  - The changed-files list in both clients, with its limits and the note about your own edits.
- [x] **B6. `docs-state-source`** (no dependencies)
  - `docs.source: state` works in the CLI and both clients, with history and sync hidden.
- [x] **B7. `create-without-git`** (after B1, B4, B6)
  - The new choice in the desktop app, the TUI and the CLI, plus `--no-git`.
- [x] **B8. `optional-tools`** (after B7)
  - Missing Git or GitHub CLI doesn't hold up startup, and is asked for when needed.
- [x] **B9. `standalone-qa`** (after everything)
  - One workflow file run in a plain folder, a local repository and a GitHub project, on macOS, Linux and Windows.

Suggested order: B1, A1, A2, A3, A4, A5, A6, A7, then B2, B3, B4, B5, B6, B7, B8, B9. A4, B2 and B6 can run in parallel with anything.

## Risks

- **Canceling starts deleting branches and closing PRs.** The workflow files always said so, but nobody has seen it happen on a hand move. The rule about the only copy of commits and the changelog entry are the protection.
- **Results on public issues are public.** Deploy output can contain hostnames or tokens. The prompt says so, and an untracked workflow keeps the result local.
- **Work in a plain folder is live and has no undo.** The create page says this before the user chooses it.
- **Not checked yet:** how the orchestrator's own hooks share `.claude/settings.local.json` with a folder workspace. B4 starts by checking it.

This plan is from reading the code. I ran Git by hand to confirm how a plain folder and an empty repository respond, and checked that accepted research issues still have branches. I didn't run Shelbi in either kind of project.

## Decisions

Settled by the user on 2026-12-22: every recommendation below was accepted ("yes to all").

1. **Ship separately, commit-free issues first?** Decided: yes, with B1 pulled forward as a bug fix.
2. **How should a plain folder isolate work?** Decided: one folder workspace (option A). The alternative is a hidden Git repository (D): parallel work and undo, for much more code and risk.
3. **Should canceling and accepting run edges that have no `merge`?** Decided: yes, for done and archived statuses. This is the one change GitHub projects would notice: canceling a card would close its PR and delete its branch, as the shipped `task` workflow already lists. The smaller alternative is to run only `run:` commands and leave `close_pr` and `delete_branch` as they are.
4. **Post results as comments on GitHub and Linear issues?** Decided: yes by default, with untracked workflows staying local. The alternative is to ask per project.
5. **Is a result required?** Decided: yes for `produces: result`, only requested for older inferred workflows.
6. **Is `produces: changes | result` the right name?** Decided: yes. `changes` also fits a plain folder, where `commits` or `branch` wouldn't.
7. **Ship a third default workflow, `research`?** Decided: yes, for new projects only. [`Plans/default-install-experience-workflows-and-agents.md`](default-install-experience-workflows-and-agents.md) settled on two, so this reopens that. Deployment stays a documented recipe, because it differs in every project.
8. **Should Git stay the default for a folder without it?** Decided: yes, with "Use it without Git" one click away.
