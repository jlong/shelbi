# Tracker matching rules (which GitHub and Linear issues are on the board)

Status: draft for review, 2026-12-18. Task `tracker-matching-rules-plan`. Builds on [`Plans/linear-integration.md`](linear-integration.md), [`Plans/tracker-per-workflow.md`](tracker-per-workflow.md), [`Plans/github-issue-caching-and-rate-limits.md`](github-issue-caching-and-rate-limits.md), [`Plans/github-issues-robustness-and-performance.md`](github-issues-robustness-and-performance.md) (its 2026-09-14 decisions stand) and [`Plans/pr-issue-linking.md`](pr-issue-linking.md).

Decisions this plan makes are marked **[D#]**. Decisions that belong to the user are collected under **For the user** at the end, each with a recommendation; the plan is written to the recommendation, so a different answer changes only the named phase.

## Why

The user, 2026-12-18:

> For GitHub and Linear allow me to define more robust rules for how issues are matched on the board. For instance, I should be able to say that something has this label or does not have this label. Match on assignee. Support for multiple projects and labels. And match on all rules or any. Think about this holistically and make it awesome.

And, the same day: **multiple rules must be allowed**, a list of named rules rather than one rule with conditions. Their examples:

- "My work": assigned to me, in project A or B, not labelled `wontfix`.
- "Triage": unassigned, labelled `needs-triage`.
- "Bugs from support": labelled `bug` and `from-support`.

## Today

Verified against `origin/main` at `182b437a`.

- `IssueTrackerConfig` (`crates/shelbi-core/src/model.rs:1020`) holds `backend`, one connection block, `refresh_secs`, `budget` and `agent_rules`.
- **GitHub** (`GithubConnection`, `model.rs:919`) has only `repo`. The board is every open issue in the repo: `BOARD_INDEX_QUERY` (`crates/shelbi-state/src/github_store.rs:4238`) reads `repository.issues(states: [OPEN])` 100 at a time with `body`, `assignees(first: 10)` and `labels(first: 10)`; `BOARD_INDEX_DELTA_QUERY` (`:4260`) reads every issue touched since the watermark (`filterBy: { since }`, all states); `BOARD_CLOSED_QUERY` (`:4283`) pages closed history on demand. Shelbi's own `shelbi:status/*` and `shelbi:id/*` labels carry status and identity. Pull requests never appear (`repository.issues` excludes them).
- **Linear** (`LinearConnection`, `model.rs:957`) has a required `team` and optional single `project`, `label`, `assignee`, implicitly ANDed. `resolve_filters` (`linear_client/filters.rs:103`) turns them into ids, cached in `linear.json` keyed by the filters as written. `visible_filter` (`linear_store/mapping.rs:231`) builds the server-side `IssueFilter` for cold reads, closed pages, search and `poll_changes`; the warm delta reads **every team issue** touched since the watermark (`team_filter`) and `matches_filters` (`mapping.rs:281`) decides client-side which are on the board, so an issue that leaves the filters leaves the board. `add_with_assignees` (`linear_store/mod.rs:855`) applies project, label and assignee (else the viewer) to every new issue.
- **Agent rules** (`AgentRules`, `model.rs:1077`): `require_review` (Zen never promotes a tracker issue out of backlog) and `assigned_only` (only the user's issues may be started). Since `tracker-per-workflow` the ownership gate is per issue (`OwnershipGate::for_issue`).
- **Tracker per workflow**: an issue has a home (`IssueHome::Local` or `Tracker`); `SplitStore` unions the local `tasks/` board with the tracker's. Local issues are not the tracker's to filter.
- CLI: `shelbi tracker linear login|status|sync|connect|teams|projects|labels|users`, `shelbi tracker disconnect`, `shelbi config lint`.
- Desktop: Settings ▸ Issues (`desktop/src/views/issues_settings.rs`, `tracker_section.rs`, `linear_fields.rs`), the Connect to Issue Tracker window (`tracker_connect.rs`, `tracker_steps.rs`), shared state in `shelbi-app/src/settings/tracker.rs`. The Linear connect flow already shows a first-import preview (`linear_store/preview.rs`, `import_counts`).

## Design in one paragraph

A project has an ordered list of **board rules** under `issue_tracker.rules`. Each rule has a name, can be turned off without deleting it, and is either an **include** rule or an **exclude** rule. A rule's `match` is a small condition tree: field conditions (labels, assignee, author, project, team, milestone, status, issue type, priority, cycle) combined with `all` / `any` groups. An issue is on the board when it is in the connection's **scope** (the repo, or the Linear teams), matches at least one enabled include rule, and matches no enabled exclude rule. A rule can also say which workflow and which agent rules apply to the issues it brings in, and the first matching rule is the one new issues are created under. One evaluator in `shelbi-core` decides membership and explains it; each backend compiles the rule list into as few server-side queries as it can (one, almost always) and runs the same evaluator client-side on deltas, so a rule list costs about what today's single filter costs.

## 1. The rule model

### 1.1 Rules, scope and membership

**[D1] A list of named rules, not one rule.** `issue_tracker.rules` is an ordered list. Each entry:

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string, required | | Shown in Settings, `issue why`, events. Unique in the project (case-insensitive). |
| `enabled` | bool | `true` (omitted) | `false` keeps the rule but it matches nothing. |
| `exclude` | bool | `false` (omitted) | An exclude rule removes what it matches from the board. |
| `match` | condition | matches everything in scope | The condition tree (1.2). |
| `workflow` | workflow id | unset | Workflow for matched issues that carry no Shelbi metadata (1.4). |
| `agent_rules` | `{require_review?, assigned_only?}` | unset | Per-rule overrides of the project's agent rules (1.4). |

**[D2] Membership.** An issue is on the board when all three hold:

1. It is in the connection's **scope**: GitHub, the repo; Linear, the scope teams (`linear.team` plus optional `linear.teams`, section 3.6).
2. It matches **any** enabled include rule, or there are **no** enabled include rules.
3. It matches **no** enabled exclude rule.

So exclude rules always win, whatever their place in the list, and a project whose only rule is `exclude: label private` sees everything except private issues. "No enabled include rules means everything in scope" keeps a rule-less GitHub project (today's every-open-issue board) meaning exactly what it means now, and makes "turn every rule off" a safe state rather than an empty board. Settings says it in words under the list.

Why "any" and not a project-level all/any switch: the user's three examples are alternatives ("my work, or triage, or support bugs"); "all of these rules" is already expressible inside one rule's `all` group. A top-level all/any switch over rules would give two ways to say one thing.

**[D3] Order matters, for attributes only.** Membership doesn't depend on order. Order decides (a) which rule's `workflow` and `agent_rules` an issue gets when several match (1.4), and (b) which rule new issues are created under by default (section 3.2). Settings shows the list in this order with drag handles.

### 1.2 Conditions

A condition is either a **group** or a **field condition**.

- Group: `all: [ ... ]` or `any: [ ... ]`, each item a condition. Groups nest.
- Field condition: a map of field keys. Several keys in one map are ANDed, so the common case needs no group at all.

Field value forms:

| Form | Meaning | Example |
|---|---|---|
| scalar | is / has this one | `label: bug` |
| list | is / has **any of** | `project: [Shelbi, Desktop]` |
| `{ any: [..] }` | has any of | `label: { any: [bug, regression] }` |
| `{ all: [..] }` | has all of (set-valued fields) | `label: { all: [bug, from-support] }` |
| `{ none: [..] }` | has none of / is not | `label: { none: [wontfix] }` |
| `{ any: [..], none: [..] }` | keys are ANDed | `label: { any: [bug], none: [wontfix] }` |
| `{ at_least: x }` / `{ at_most: x }` | ordered fields only | `priority: { at_least: high }` |

Reserved scalar words: `me` (the connected account), `unassigned` (assignee), `anyone` (assignee: assigned to someone), `none` and `any` (project, milestone, cycle, type: has none / has some). A real label or project with one of those names is written inside an explicit list: `label: { any: ["none"] }` (inside `any`/`all`/`none` lists every value is a name, except `me`).

**[D4] Negation lives on fields and on rules; there is no generic `not` group.** `none:` covers "doesn't have", `assignee: { none: [me] }` covers "not mine", and an exclude rule covers "never show". A generic `not: { any: [...] }` adds nothing the user asked for and is the one construct that doesn't compile cleanly to GitHub search (which negates qualifiers, not groups), so every rule stays server-side compilable on both backends. See U9.

**[D5] Nesting is allowed but bounded.** YAML accepts groups four levels deep (`config lint` errors past that); the UI edits a rule's top group plus one level of nested groups and shows a deeper rule as read-only YAML with an "Edit as YAML" button. Two levels covers "A and (B or C)", which is every realistic case we found.

### 1.3 Fields

| Field | Values | GitHub | Linear |
|---|---|---|---|
| `label` | label names; any / all / none | yes (Shelbi's `shelbi:*` labels are refused) | yes (a group label matches its children) |
| `assignee` | `me`, `unassigned`, `anyone`, user, list; `none:` | yes (any of the issue's assignees) | yes |
| `author` | `me`, user, list; `none:` | yes | yes (`creator`) |
| `project` | names, `none`, `any`; `none:` | GitHub Projects (v2) by `owner/number` or title; needs the `read:project` token scope (U6) | yes |
| `team` | team keys; `none:` | no (lint error) | yes, within scope |
| `milestone` | titles, `none`, `any`; `none:` | yes | project milestone |
| `status` | Shelbi status ids or tracker state names; `none:` | Shelbi status label | workflow state name |
| `type` | issue type names, `none`, `any` | yes (issue types exist on organization repos) | no (lint error; use labels) |
| `priority` | `urgent` `high` `medium` `low` `none`; list; `at_least` / `at_most` | no (lint error) | yes |
| `cycle` | `current` `next` `previous` `none` `any`, or a cycle number | no (lint error) | yes |

Not in v1 (deferred): title or text contains, linked PR, sub-issue parent, due date, estimate, GitHub's preview issue fields (`issueFieldValues`), Linear customer needs.

Open/closed is deliberately not a field. The board always covers open issues plus the Done history of the matched set; a `state: open` rule would empty the Done column. A `status` condition that lists only terminal statuses positively is a lint error for the same reason.

### 1.4 What a rule carries beyond its filter

The user asked whether a rule should carry more than a filter. What's worth it:

- **Name: yes.** It is the rule's identity in Settings, `issue why` and events.
- **Enabled: yes.** Cheap and the natural way to try a rule out.
- **Workflow: yes** [D6]. Native tracker issues (ones Shelbi didn't create) have no workflow and fall back to `default_workflow` today. "Bugs from support" landing on a `bugfix` workflow is exactly what the rule is for. The rule's workflow applies only when the issue carries no Shelbi metadata; an issue Shelbi created, or one whose workflow someone set, keeps its own. It is a read-side default and is written into the tracker metadata on the first Shelbi write, like any other field. It never changes an issue's home (tracker-per-workflow D11).
- **Agent rules: yes** [D7]. `require_review` and `assigned_only` per rule, layered on the project's `agent_rules`. "Triage" issues can be on the board for visibility with `require_review: true` so Zen never starts them, and with `assigned_only: false` so taking one assigns it. The gate is already per issue (`OwnershipGate::for_issue`), so this is a lookup, not a new mechanism.
- **Starting status: no.** On Linear the status is the issue's state, which Shelbi syncs; on GitHub it's the `shelbi:status/*` label. A rule that "lands issues in Todo" would either lie (show a status the tracker doesn't have) or write a status change to every matched issue on every refresh, which is a team-visible side effect of a settings rule. If a native GitHub issue with no status label should start in a ready column, that's a property of the workflow's initial status, which already exists.
- **Card color or tag: not now.** The board already marks tracker cards (tracker-per-workflow D16); a second badge per rule is noise. The issue pane names the matching rules (section 5), and a board filter by rule is deferred.

**[D8] Attribute resolution.** For each attribute separately (`workflow`, `agent_rules.require_review`, `agent_rules.assigned_only`), the first enabled include rule in list order that matches the issue **and sets that attribute** supplies it; otherwise the project default applies. `issue why` names which rule supplied each one.

### 1.5 YAML examples

"My issues in projects A or B, not labelled `wontfix`" (Linear):

```yaml
issue_tracker:
  backend: linear
  linear:
    team: ENG
  rules:
    - name: My work
      match:
        assignee: me
        project: [Shelbi, Desktop]
        label: { none: [wontfix] }
```

"Anything labelled `shelbi` or assigned to me" (GitHub), as one rule with an `any` group:

```yaml
issue_tracker:
  backend: github
  github:
    repo: jlong/shelbi
  rules:
    - name: Shelbi work
      match:
        any:
          - label: shelbi
          - assignee: me
```

The same as two rules (equivalent; two rules show separately in Settings and in `issue why`):

```yaml
  rules:
    - name: Labelled shelbi
      match: { label: shelbi }
    - name: Mine
      match: { assignee: me }
```

The user's three rules plus an exclusion and a parked rule:

```yaml
issue_tracker:
  backend: linear
  linear:
    team: ENG
  agent_rules:
    require_review: false
  rules:
    - name: My work
      match:
        assignee: me
        project: [Shelbi, Desktop]
        label: { none: [wontfix] }
    - name: Triage
      match:
        assignee: unassigned
        label: needs-triage
      agent_rules: { require_review: true, assigned_only: false }
    - name: Bugs from support
      match:
        label: { all: [bug, from-support] }
      workflow: bugfix
    - name: Private
      exclude: true
      match:
        label: private
    - name: Q1 experiment
      enabled: false
      match:
        label: experiment
```

A nested group, "in project Shelbi, and either mine or an unassigned good first issue":

```yaml
    - name: Shelbi pickups
      match:
        all:
          - project: Shelbi
          - any:
              - assignee: me
              - all:
                  - assignee: unassigned
                  - label: good-first-issue
```

"Everything except private" (no include rules, so scope is the default):

```yaml
  rules:
    - name: Private
      exclude: true
      match: { label: private }
```

Linear, the current cycle's high-priority work across two teams (section 3.6):

```yaml
  linear:
    team: ENG
    teams: [ENG, PLAT]
  rules:
    - name: This cycle
      match:
        cycle: current
        priority: { at_least: high }
        status: { none: [Triage] }
```

### 1.6 Where it lives, and the Rust shape

**[D9]** `issue_tracker.rules`, a sibling of `agent_rules`, not inside the `github:` / `linear:` blocks. The model is tracker-neutral; a field a backend lacks is a lint error, not a different schema. With `backend: file_system` the list is kept (like a staged connection block) and ignored.

In `shelbi-core` (new module `matching`):

```rust
pub struct BoardRule {
    pub name: String,
    pub enabled: bool,                    // default true, omitted when true
    pub exclude: bool,                    // default false, omitted when false
    pub matcher: Condition,               // serde "match"
    pub workflow: Option<String>,
    pub agent_rules: Option<AgentRulesOverride>,
}
pub enum Condition { All(Vec<Condition>), Any(Vec<Condition>), Field(FieldCondition) }
pub struct FieldCondition { pub field: Field, pub any: Vec<Value>, pub all: Vec<Value>, pub none: Vec<Value>, pub range: Option<Range> }
pub enum Value { Me, Unassigned, Anyone, NoneSet, AnySet, Name(String) }

pub struct IssueFacts { labels, assignees, author, projects, team, milestone, status, issue_type, priority, cycle }  // ids and names
pub struct MatchResult { pub on_board: bool, pub included_by: Vec<String>, pub excluded_by: Vec<String>, pub attrs: ResolvedAttrs }
pub fn evaluate(rules: &[BoardRule], facts: &IssueFacts, resolved: &Resolution) -> MatchResult;
pub fn explain(rules: &[BoardRule], facts: &IssueFacts, resolved: &Resolution) -> MatchTrace;  // per rule, per condition
```

`Deserialize` accepts the shorthand forms of 1.2; `Serialize` writes the shortest form (a single `any` value back to a scalar, a single-key `all` back to a map). Config writes go through `yaml_edit` as today, so comments and unrelated keys survive.

`Resolution` maps every name in the rules to the tracker's ids (label, user, project, milestone, team, cycle), built by a per-backend resolver and cached per project keyed by the rules as written (Linear's existing `linear.json` cache generalized; GitHub gets `github-rules.json`). Evaluation compares ids, so a label renamed on the tracker keeps matching until the next resolve; names are matched case-insensitively at resolution.

### 1.7 Today's fields: they keep working, unchanged

**[D10] Legacy Linear filters are an implicit rule.** When `issue_tracker.rules` is absent, `IssueTrackerConfig::effective_rules()` synthesizes, from `linear.project` / `label` / `assignee`, at most one include rule named `Linear filters` whose `match` is those set fields ANDed. With none set it returns no rules (everything in the team). That rule compiles to exactly today's `visible_filter`, evaluates exactly like `matches_filters`, and derives exactly today's create input (project, label, assignee else the viewer). A test asserts all three on a truth table of legacy configs.

- GitHub has no legacy filter: no rules is every open issue, as today.
- **Both present** (`rules:` and a legacy field): a `config lint` error naming the legacy field ("move `linear.label: shelbi` into a rule; `shelbi tracker rules migrate` does it"). At runtime Shelbi doesn't guess: the legacy fields are ANDed into every include rule (their old meaning, "narrow the board"), and Settings shows the lint error above the rule list.
- **Config upgrade: no rewrite.** Nothing changes meaning, so there is nothing to heal, and rewriting a user's project YAML on boot to an equivalent form is churn. No `AutoHeal` sniffer. The legacy fields become `rules:` only by an explicit act: `shelbi tracker rules migrate`, or the first save from the Settings rule builder (which shows "Your Linear filters become the rule *Linear filters*" before saving). `config lint` gives a hint-level note ("legacy Linear filters; `shelbi tracker rules migrate` converts them") so lint stays clean of errors for untouched installs.
- `shelbi tracker linear connect --linear-project/--label/--assignee` keep working and now write a `rules:` entry named `Linear filters` instead of the legacy fields. The legacy fields stay readable indefinitely.

## 2. Backend translation

The principle: **one server-side read for the whole rule list, the same client-side evaluator everywhere else.** The client-side evaluator is mandatory in any case, because deltas are read wide (so an issue that stops matching is seen leaving) and because `issue why` must explain without a query.

### 2.1 What each backend can do server-side (confirmed live 2026-12-18)

| Condition | GitHub `repository.issues(filterBy:)` | GitHub search (`ISSUE_ADVANCED`) | Linear `IssueFilter` | Client-side |
|---|---|---|---|---|
| label has any of | yes (`labels: [..]` is OR, case-insensitive) | `label:a,b` or `(label:a OR label:b)` | `labels: { some: { id: { in } } }` | always available |
| label has all of | no | `label:a label:b` | `and: [{labels:{some:{id:{eq:a}}}}, ...]` | always |
| label has none of | no | `-label:x` | `labels: { every: { id: { nin } } }` (true for unlabelled issues) | always |
| assignee is X | one user only (`assignee: "login"`) | `assignee:x`, `assignee:@me` | `assignee: { id: { eq } }`, `{ isMe: { eq: true } }` | always |
| assignee any of a list | no | `(assignee:a OR assignee:b)` | `assignee: { id: { in } }` | always |
| unassigned / anyone | `assignee: null` / `"*"` | `no:assignee` / `assignee:*` | `assignee: { null: true / false }` | always |
| assignee none of | no | `-assignee:x` | `assignee: { id: { nin } }` (includes unassigned) | always |
| author | one user (`createdBy`) | `author:x`, `-author:x` | `creator: { id: { in / nin } }` | needs `author` in the node (0 points) |
| project | no | `project:owner/N` | `project: { id: { in / nin } }`, `{ null: true }` (nin includes no-project) | GitHub needs `projectItems` in the node and `read:project` |
| team | n/a | n/a | `team: { id: { in } }` | always |
| milestone | `milestone:` (one) | `milestone:"x"`, `no:milestone` | `projectMilestone: { id: { in } }` | needs `milestone` in the node (0 points) |
| status | label (OR) | `label:shelbi:status/x` | `state: { name / id: { in / nin } }` | always |
| issue type | `type:` | `type:Bug` | n/a | needs `issueType` in the node (0 points) |
| priority | n/a | n/a | `priority: { lte / gte / in }` | Linear node has it |
| cycle | n/a | n/a | `cycle: { isActive / isNext / isPrevious / number }`, `{ null }` | needs `cycle` in the node |
| any / all groups | no OR across fields | `AND`, `OR`, parentheses | `and`, `or`, nested | always |

### 2.2 GitHub: two read strategies, chosen per project

GitHub's `repository.issues` connection can't express rules (no OR across fields, no negation, one assignee), and search can but has a 1,000-result cap, index lag, and is a second system to keep consistent. The board index already reads every open issue in the repo, so the cheapest correct design on a normal repo is to keep doing that and evaluate rules locally.

**[D11] Repo scan (default).** The daemon's index refresh keeps today's queries and adds three zero-cost fields to the node (`author { login }`, `milestone { id title number }`, `issueType { id name }`), plus `projectItems(first: 10) { nodes { project { id number title } } }` only when a rule uses `project`. Every open issue is fetched as now; the evaluator decides membership; `board-index.json` publishes only the matched (and held, 3.1) rows, so every consumer that reads the index is unchanged. The full open set is kept beside it in a scan cache (`<project_dir>/tracker-scan.json`, same writer, same lock), which makes a rule edit take effect with zero API calls (re-evaluate, republish) and powers the live preview (4.3).

- Deltas: unchanged (`filterBy: { since }`, all states, repo-wide). Each touched issue is evaluated; one that now fails leaves the board, one that now passes joins it. Labels, assignees, milestone and type changes bump `updatedAt`, so the delta sees them.
- Done history: `BOARD_CLOSED_QUERY` pages are filtered by the evaluator. A strict rule can make a page of 50 yield few cards, so the done loader keeps paging until it has 50 matched cards or has read 4 pages (200 issues), then offers "load more". The page cap bounds cost on a repo with a long closed history and a narrow rule.
- Projects (v2) membership is read from `projectItems`. Whether adding an issue to a project bumps the issue's `updatedAt` could not be confirmed (the hub's `gh` token lacks `read:project`); the periodic full reconcile (every 10 minutes, robustness plan §6.7) bounds the lag either way.

**[D12] Search pushdown (large repos).** When the repo has more than 1,000 open issues (`totalCount` on the cold read) and every enabled rule compiles to search syntax (all of them do, by D4), the cold read and the reconcile use one `search(type: ISSUE_ADVANCED)` query instead of the repo scan, and the scan cache holds only what search returned. The compiled query is

```
repo:OWNER/NAME is:issue is:open ((<rule 1>) OR (<rule 2>) OR ...) -<exclude 1 terms> ...
```

where an exclude rule with one condition becomes negated qualifiers, and an exclude rule with several ANDed conditions (which `-(...)` can't express) is applied client-side only. Deltas stay repo-wide `filterBy: { since }` evaluated client-side, so search's index lag never delays a change, and search is touched only on the cold read and the 10-minute reconcile. Limits:

- **1,000 results.** If `issueCount` exceeds 1,000, the board shows the first 1,000 (most recently updated) with a banner "Your rules match 1,340 issues; Shelbi shows the 1,000 most recently updated. Narrow the rules." `config lint` can't know this; `shelbi doctor` and Settings' preview report it.
- **Nesting.** GitHub documents five levels of parentheses. A rule list that compiles past five levels, or past 1,000 characters, splits into one search per include rule, unioned and de-duplicated by node id (still bounded by the number of rules, typically 2 to 5). Our live probe accepted seven levels and twelve `OR`s, so the split is a guard, not the expected path.
- Pull requests are excluded by `is:issue` (confirmed: `is:pr is:open` returns the repo's 7 open PRs; `is:issue` none of them).
- This is not the per-id label search the robustness plan found to be 77 percent of idle traffic: it runs only on the cold read and the 10-minute reconcile, never per issue.

A repo between strategies (the count crosses 1,000) switches on the next reconcile and logs one `board-strategy` event; nothing else changes.

**GitHub budget** (GraphQL points; measured with `rateLimit.cost` on `jlong/shelbi`):

| Read | Points today | Points with rules |
|---|---|---|
| Cold read, per 100 open issues | 2 | 2 (author, milestone, issueType add 0); 3 with `projectItems` |
| Warm delta, quiet | 1 | 1 |
| Reconcile every 10 min | `2 × ceil(open/100)` | same (scan) or `1–2 × ceil(matches/100)` (search) |
| Number of rules | n/a | 0 extra (scan); 0 extra unless split (search) |
| Rule edit, preview | n/a | 0 (scan cache); one search page with pushdown |
| Resolving names (labels, users, milestones, projects) | n/a | a few one-point reads on save; labels by `labels(query:)` so the repo's 1,484 `shelbi:id/*` labels are never paged |

### 2.3 Linear: one compiled filter

**[D13]** The rule list compiles to one `IssueFilter`:

```json
{
  "team": { "id": { "in": ["<scope team ids>"] } },
  "or": [ <rule 1>, <rule 2>, ... ],
  "and": [ <exclude 1, negated>, ... ]
}
```

- Each include rule compiles its condition tree directly (`and` / `or` nest freely).
- An exclude rule is negated by De Morgan into field negations: `label private` becomes `labels: { every: { id: { nin: [private] } } }`; an exclude with several ANDed conditions becomes an `or` of the negated fields. Every field in 1.3 has a negated form (`nin`, `every`, `null`), confirmed live, and `neq` / `nin` on a nullable relation include the null (an unassigned issue passes `assignee: { id: { nin: [me] } }`; an issue with no project passes `project: { id: { nin: [P] } }`).
- No enabled include rules: the `or` is omitted (scope only).
- The cold read, closed pages (`with terminal_filter(true)`), search (`searchIssues(term, filter)`) and `poll_changes` all use the compiled filter where they use `visible_filter` today.
- The warm delta stays scope-wide (`team in scope`, `updatedAt > watermark`, archived included) and runs the evaluator, generalizing today's `matches_filters`. An issue that leaves the rules leaves the board on the next tick, as now.

**Time-dependent conditions.** `cycle: current` changes truth when a cycle rolls over, without the issue's `updatedAt` moving. The resolver records the active cycle's `endsAt`; the daemon schedules a cold re-read at that moment (plus the regular reconcile). No other field is time-dependent.

**Linear budget** (live headers on the hub's key: 2,500 requests and 3,000,000 complexity points per hour, matching Linear's rate-limiting page):

| Read | Today | With rules |
|---|---|---|
| Cold read | one paginated query | one paginated query, any number of rules |
| Warm delta | one query per tick | one query per tick (scope may be several teams) |
| Preview (Settings, `rules test`) | `import_counts`: open + closed pages | one paginated query for the union of the include rules, exclusions not applied, then per-rule and combined counts locally; ids-and-facts only (complexity 2 to 3 per page measured) |
| Resolve names | 1 to 4 small list reads on edit | the same, per list a rule needs (teams, projects, labels, members, cycles), cached in `linear.json` |

Linear caps one query at 10,000 complexity; a filter's size barely moves complexity (the node selection does), so even a long rule list fits.

### 2.4 De-duplication

An issue matching several rules is one issue. Linear's single query returns it once. GitHub's scan has one row per issue; the split-search fallback de-duplicates by node id. The index row records every rule it matched (`matched: ["My work", "Triage"]`), which is what `issue why`, the preview's overlap count and attribute resolution use.

## 3. Semantics at the edges

### 3.1 An issue that stops matching

**[D14] It leaves the board, unless work is under way on it.** An issue is **held** on the board, still shown, when it stops matching while any of these is true:

- a workspace is assigned to it (the assignment overlay) and its status isn't terminal;
- it's loaded in a review slot;
- its status category is `active` or `handoff`.

A held card shows a muted line, "No longer matches your board rules · kept while work is under way", and its context menu offers "Remove from board" (which just stops holding it; nothing is written to the tracker). When the hold ends (the issue reaches done or canceled, or the user removes it) it leaves. A held issue that closes is still written through to the Done column of the open session (the existing close write-through), so finished work doesn't vanish the moment it lands.

Why hold: removing an issue under a running worker would make every downstream reader (review load, ready-marker handoff, the reaper, `events next`) see a card that disappeared, which the robustness plan's rule, "render stale, never act stale", exists to prevent. **[D15]** And the reaper and every other destructive poller path treat "not in the index because unmatched" as distinct from "gone": the index carries the held rows, and a row that left by unmatching is recorded in the index's `left` list for one reconcile period, so nothing reads it as deleted.

Events: the refresh loop writes `issue-left-board id=<id> reason=unmatched` and `issue-joined-board id=<id> rule="<name>"` lines, change-only, so the orchestrator (and the awareness digest) learns when work appears or disappears without polling. A rule edit that changes membership writes one summary line (`board-rules changed joined=4 left=2`) instead of a line per issue.

### 3.2 Issues created from Shelbi

**[D16] A new tracker issue is created to match a rule.** `issue add` (and the board's New Issue, and `issue track` moving a local issue to the tracker) picks a rule:

1. `--rule <name>` if given (the UI has a rule picker in New Issue's "More" section);
2. else the first enabled include rule that is **creatable**.

From that rule's condition, Shelbi derives the fields to set: every positive requirement in an `all` (labels to add, the assignee, project, milestone, team, cycle, priority, issue type), and for an `any` the first branch it can satisfy. Negative conditions are satisfied by not adding what they forbid. A rule that says nothing about the assignee gets the viewer, today's behavior. Fields the user sets explicitly win, and if they break the chosen rule (`--label wontfix` under "My work") the CLI says so and suggests the rule that would still match.

A rule is **not creatable** when a positive requirement can't be set by the creator: `author` other than `me`, a `status` the creation column isn't, a `team` outside scope, or a GitHub project without `read:project` scope. With no creatable rule, `issue add` refuses: "No board rule can hold a new issue: *Support bugs* needs author `sam`. Use `--rule`, add a rule, or pass `--allow-unmatched` (the issue won't appear on the board)." The UI shows the same message under New Issue's Create button. Pre-flight against exclude rules: if the derived fields match an exclude rule, refuse the same way.

After the create, Shelbi evaluates the returned issue (the tracker can drop a label or assignee for lack of permission). If it doesn't match, the create stands and a warning in the shape of today's `creation_warning` explains why it isn't on the board and what to fix.

With no rules (GitHub default, or Linear with no filters) nothing changes: every new issue is in scope.

Settings shows, under each rule, what new issues get ("New issues get: assigned to you · project Shelbi"), and marks the default one ("New issues ★"). Reordering changes the default.

### 3.3 A rule naming something that doesn't exist

- **At save** (Settings, `tracker rules add/edit`, `tracker linear connect`): refused. The pickers only offer real values; typed values are resolved and an unknown one is an error with a suggestion ("No label `wontfixx` in jlong/shelbi. Did you mean `wontfix`?"). GitHub search silently returns nothing for a misspelt label or project, which is why resolution happens before any query is built.
- **On a hand edit**: `config lint` errors (section 4.5). The board treats it as below.
- **Later** (deleted or renamed on the tracker): renames keep working because evaluation uses resolved ids; the next resolve updates the cache and lint suggests the new name for the YAML. A deleted reference in an **include** rule makes that condition false (it matches nothing it needed), with a warning badge on the rule in Settings and a `board-rules warning` event once. A deleted reference in an **exclude** rule **fails closed** [D17]: the refresh keeps the last good board, marked stale with the reason ("Rule *Private* names label `private`, which no longer exists in jlong/shelbi"), until the rule is fixed or disabled. Showing issues the user explicitly hid is the worse failure.
- Ambiguous names (two Linear labels differing only in case, or a team label and a workspace label with one name) are an error listing both with their ids; the YAML can use an id.

### 3.4 Case sensitivity

Names are matched case-insensitively everywhere: GitHub's own label and login matching is case-insensitive (confirmed: `SHELBI:STATUS/DONE` and `JLONG` match), and Linear names are resolved with `eqIgnoreCase` before compiling to ids (Linear's `name: { eq }` is case-sensitive, confirmed, which is one more reason the compiled filter uses ids). Rule names are unique case-insensitively.

### 3.5 Pull requests

Rules only ever match issues. GitHub's `repository.issues` excludes pull requests; the search strategy adds `is:issue`; deltas read the issues connection. A PR's own labels or assignees never put it on the board. Matching on a linked PR (a "has an open PR" condition) is deferred.

### 3.6 Several Linear teams

Today a project connects to exactly one team, and that team's workflow states are the project's status catalog. Rules naming other teams need the scope to include them:

- `linear.team` stays required: the **primary team**, whose states are the status catalog and which new issues go to unless a rule's `team` says otherwise.
- `linear.teams`, optional, is the full scope list; default `[team]`; it must include `team` (lint error otherwise). A `team` condition in a rule must name scope teams.
- **Statuses of other teams** [D18]: an issue in a non-primary team maps to the primary catalog by its state's name (case-insensitive), then by state type through the existing type-to-category default (`started` to `active`, and so on). Moving such an issue picks, in its own team, the state with the target status's name, else the first state of the target status's type. `shelbi tracker linear sync` reports each scope team's states that have no same-named primary state; `config lint` warns. This is U5; until it's answered the phase that adds `teams` (`tmr-linear-teams`) is last and separable.

### 3.7 Tracker per workflow

Rules govern **tracker-home** issues only. A local issue (`IssueHome::Local`) is always on the board; rules don't see it. `issue track <id>` (local to tracker) creates under a rule as in 3.2, and refuses the same way when no rule is creatable. `issue untrack` is unaffected. A rule's `workflow` attribute is a read-side default for native issues and never moves an issue's home (tracker-per-workflow D11); if a rule assigns an untracked workflow, the issue still lives in the tracker, and `issue why` says so.

### 3.8 Matching versus agent rules

They answer different questions and stay separate: **matching** decides what is on the board (visibility); **agent rules** decide which of those issues agents may start (permission). Agents only ever see the board: `zen scan`, dispatch and the digest read the index, so an unmatched issue is never auto-started. A human or the orchestrator can still `shelbi issue start <ref>` an unmatched issue by id (an explicit act); while active it is held (3.1). The per-rule `agent_rules` (1.4) is the bridge: a rule can bring issues onto the board for visibility while keeping them off-limits to agents.

## 4. UI

### 4.1 Settings ▸ Issues (desktop)

A **Board rules** card sits between Connection and Agent rules. It replaces the Linear Project / Label / Assignee selects (`linear_fields.rs`), whose values migrate into a rule on first save (1.7).

```
 Settings ▸ Issues
 ────────────────────────────────────────────────────────────────────────────
   Tracker         [◆ Linear]  [ GitHub ]  [ Shelbi board ]
   Connection      Team ENG · Engineering                       [Change…]

   Board rules                                         38 issues on the board
   An issue is on the board when it matches any rule below, unless an
   exclude rule matches it.
   ┌──────────────────────────────────────────────────────────────────────┐
   │ ⋮⋮ (●) My work           Assigned to me · Shelbi or Desktop ·    24  │
   │                          not wontfix                  New issues ★   │
   │ ⋮⋮ (●) Triage            Unassigned · needs-triage               11  │
   │                          Review before agents start                  │
   │ ⋮⋮ (●) Bugs from support bug and from-support · workflow bugfix   6  │
   │ ⋮⋮ (●) Private  Exclude  Label private                    hides  2   │
   │ ⋮⋮ (○) Q1 experiment     Label experiment                 off   (5)  │
   └──────────────────────────────────────────────────────────────────────┘
   [+ Add rule]  [+ Add exclude rule]         3 issues match more than one rule

   Agent rules  (defaults; a rule can override them)
   Require review before work starts                                ( ○── )
   Only issues assigned to me                                       ( ──● )
```

- Each row: drag handle, an on/off switch, the name, a one-line plain-English summary generated from the condition (shared copy in `shelbi_app::settings::board_rules`), the attributes it sets, and its live match count (a disabled rule shows what it *would* match in parentheses; an exclude rule shows how many it hides).
- Click a row to open the rule builder. Row menu (right-click or `⋯`): Edit, Duplicate, Turn off / on, Move up, Move down, Delete. Delete asks once when the rule currently brings issues in ("*Triage* brings 11 issues onto the board; they'll leave unless another rule matches them").
- Reorder by drag or ↑↓ with ⌥. The list saves itself on each change (the settings redesign's "changes save themselves"), with a 5-second Undo toast for delete.
- The header count is the board total; the footer counts overlap.
- A warning badge on a rule with a missing reference (3.3), or an exclude rule failing closed (red, with the reason).

### 4.2 The rule builder (desktop)

A sheet over Settings:

```
 ┌ Edit rule ─────────────────────────────────────────────────────────────┐
 │ Name  [ My work                       ]   [ Include ▾ ]   On ( ──● )   │
 │                                                                        │
 │ Match  [ all ▾ ]  of these                                             │
 │  [ Assignee ▾ ]  [ is ▾          ]  [ ◉ Me                    ▾ ]  (−) │
 │  [ Project  ▾ ]  [ is any of ▾   ]  [ Shelbi × ] [ Desktop × ] [+] (−) │
 │  [ Label    ▾ ]  [ has none of ▾ ]  [ ● wontfix × ]              [+] (−) │
 │  ┌ any of ──────────────────────────────────────────────────────┐ (−) │
 │  │ [ Priority ▾ ]  [ is at least ▾ ]  [ High ▾ ]              (−) │     │
 │  │ [ Cycle    ▾ ]  [ is ▾          ]  [ Current ▾ ]           (−) │     │
 │  │ [+ Condition]                                                  │     │
 │  └────────────────────────────────────────────────────────────────┘     │
 │  [+ Condition]  [+ Group]                                              │
 │                                                                        │
 │ ▸ For issues this rule brings in                                       │
 │     Workflow (issues Shelbi didn't create)    [ Project default ▾ ]    │
 │     Require review before work starts         [ Project default ▾ ]    │
 │     Only issues assigned to me                [ Project default ▾ ]    │
 │                                                                        │
 │ New issues created under this rule get: assigned to you · Shelbi       │
 │ ────────────────────────────────────────────────────────────────────── │
 │ This rule matches 24 issues · with your other rules: 38 on the board   │
 │   ENG-482  Tracker per workflow                          My work       │
 │   ENG-470  Linear status sync on connect                 My work, Triage│
 │   ENG-455  Board filters                                 My work       │
 │   ENG-449  Docs sidebar flicker                          My work       │
 │   …and 20 more                                2 hidden by Private      │
 │                                                                        │
 │ [Edit as YAML]                                    [Cancel]  [Save]     │
 └────────────────────────────────────────────────────────────────────────┘
```

- **Field picker** lists only the fields the connected tracker supports (1.3); an unsupported one isn't offered.
- **Operator picker** per field: `is` / `is any of` / `is not` / `is none of` for single-valued fields; `has` / `has any of` / `has all of` / `has none of` for labels (and GitHub projects); `is at least` / `is at most` for priority.
- **Value pickers** list the tracker's real values: labels with their colors (searchable; GitHub's `shelbi:*` labels hidden), users with avatar and name with **Me** first plus Unassigned and Anyone, projects, teams in scope, milestones, cycles (Current, Next, Previous, then numbers), issue types, workflow states. Lists load through the hub (the existing `tracker linear teams|projects|labels|users` reads, and their GitHub equivalents), cached for the sheet's life.
- **Group** adds a nested `any of` (its own all/any switch); one level in the builder (D5).
- **Live preview**, debounced 400 ms after each change: the rule's own count, the board total with it, a sample of the first 5 issues with the rules each matches, and how many an exclude rule hides. On GitHub repo-scan it's local and instant; on Linear and GitHub search it's one query, with a spinner, and stops counting at 250 ("250+"). Errors show inline ("Rate limited; preview resumes at 16:03").
- **Save** validates and writes through `TrackerService` (shared in `shelbi-app`). An exclude rule's sheet title reads "Edit exclude rule", and its preview reads "Hides 2 issues that other rules match".
- **Edit as YAML** opens the rule's YAML in the existing editor with validation on save; a rule deeper than the builder can show opens there directly.

### 4.3 The connect flow

The Connect to Issue Tracker window's filter step (Linear: after Team; GitHub: after Repository) becomes "Which issues belong on this board?":

```
  Which issues belong on this board?

  ( ) Everything in ENG                                  142 open
  (●) Assigned to me                                      12 open
  ( ) Labelled …  [ shelbi ▾ ]                            31 open
  ( ) Custom rules…

  You can add and change rules any time in Settings ▸ Issues.
                                                  [Back]  [Continue]
```

Each preset is a rule (`Everything` is no rules). "Custom rules…" opens the rule builder inline. The next step, the first-import review (`import_counts`), counts from the chosen rules. GitHub's default preset is "Everything in jlong/shelbi", today's behavior.

### 4.4 TUI

Settings ▸ Issues gets the same Board rules list; the TUI's keys follow its Settings pages (`↑↓` select, `space` toggle, `enter` edit, `a` add, `x` add exclude, `d` duplicate, `D` delete, `K`/`J` move).

```
 Settings ▸ Issues                                         38 on the board
 ─────────────────────────────────────────────────────────────────────────
  Tracker      Linear · team ENG
  Board rules  (any rule, unless an exclude rule matches)
  > [x] My work            me · Shelbi|Desktop · -wontfix        24  ★
    [x] Triage             unassigned · needs-triage · review    11
    [x] Bugs from support  bug+from-support · bugfix              6
    [x] Private      EXCL  private                         hides  2
    [ ] Q1 experiment      experiment                            (5)
  3 issues match more than one rule
 ─────────────────────────────────────────────────────────────────────────
  enter edit · space on/off · a add · x exclude · d dup · D delete · K/J move
```

The rule editor, one condition per row:

```
 Edit rule ── My work ──────────────────────────────── include · on
   match  all
 > assignee   is             me
   project    is any of      Shelbi, Desktop
   label      has none of    wontfix
   + any of
       priority  at least    high
       cycle     is          current
   + condition   + group
   workflow       (project default)
   agent rules    (project default)
   new issues get: assigned to you · Shelbi
 ─────────────────────────────────────────────────────────────────────────
  24 match · 38 on the board · 2 hidden by Private
   ENG-482  Tracker per workflow                 My work
   ENG-470  Linear status sync on connect        My work, Triage
 ─────────────────────────────────────────────────────────────────────────
  enter change · tab next field · n condition · g group · - remove · s save · esc
```

`enter` on a field, operator or value opens a fuzzy picker (the palette's list widget) over the same values as the desktop.

Parity (`desktop/docs/parity.md`): the new view-model fields (`IssueCard.held`, the issue pane's `matched_rules`, the settings rule list) get rows. The rule list is a Settings page, not registry commands; "Explain why on board" is an issue-pane section, not a `CommandKind`. If either later becomes a command, it gets its effect, a `command_scenarios.rs` scenario and both clients' arms.

### 4.5 CLI and lint

Under `shelbi tracker`, which already holds the connection commands:

```
shelbi tracker rules list [--format json]          # order, on/off, kind, match count, summary
shelbi tracker rules show <name>                   # YAML, plain English, attributes, new-issue fields
shelbi tracker rules add <name> [--exclude] [--any]
      [--label X]... [--all-labels X,Y] [--no-label X]...
      [--assignee me|unassigned|anyone|USER]... [--no-assignee USER]...
      [--author me|USER]... [--project P]... [--no-project P]... [--team T]...
      [--milestone M] [--status S]... [--no-status S]... [--type T]
      [--priority P | --priority-at-least P] [--cycle current|next|N]
      [--workflow W] [--require-review | --no-require-review]
      [--assigned-only | --no-assigned-only]
      [--first | --before R | --after R] [--off]
shelbi tracker rules edit <name>                   # $EDITOR on the rule's YAML; validated before save
shelbi tracker rules on|off <name>
shelbi tracker rules mv <name> --first|--last|--before R|--after R
shelbi tracker rules rename <name> <new>
shelbi tracker rules cp <name> <new>
shelbi tracker rules rm <name>
shelbi tracker rules test [<name>] [--file draft.yaml] [--limit 10] [--format json]
shelbi tracker rules migrate                       # legacy linear.project/label/assignee to a rule
shelbi issue why <ref> [--format json]             # section 5
shelbi issue add ... [--rule <name>] [--allow-unmatched]
```

Flags build one rule whose conditions are ANDed (`--any` makes them ORed); anything richer goes through `edit` or the YAML. Every write validates and resolves names first, and prints the new match count. `rules test` is the preview: counts per rule, total, overlap, a sample, without saving; `--file` tests a draft.

`shelbi config lint` codes (errors fail lint; warnings and hints don't):

| Code | Level | When |
|---|---|---|
| `rules.name-missing` / `rules.name-duplicate` | error | a rule without a name; two rules with the same name (case-insensitive) |
| `rules.field-unsupported` | error | `priority` / `cycle` / `team` on GitHub, `type` on Linear |
| `rules.reference-unknown` | error | a name the tracker doesn't have (with a suggestion); needs the resolver, so it runs when lint can reach the tracker or a fresh resolution cache, else downgrades to a warning naming that it couldn't check |
| `rules.reference-ambiguous` | error | a name matching two objects |
| `rules.too-deep` | error | groups more than four levels deep |
| `rules.terminal-status` | error | a positive `status` condition naming only terminal statuses |
| `rules.workflow-unknown` | error | `workflow:` naming a missing workflow |
| `rules.team-out-of-scope` | error | a `team` condition naming a team not in `linear.teams` |
| `rules.legacy-and-rules` | error | `rules:` together with `linear.project/label/assignee` |
| `rules.empty-group` | warning | an `all: []` or `any: []` |
| `rules.matches-everything` | warning | an enabled include rule with no conditions (the other rules then do nothing) |
| `rules.exclude-everything` | warning | an enabled exclude rule with no conditions (empty board) |
| `rules.unreachable` | warning | an include rule whose every match an exclude rule hides (when the resolver can tell statically: same single label) |
| `rules.not-creatable` | warning | no enabled include rule can hold a new issue (3.2) |
| `rules.projects-scope` | warning | a GitHub `project` condition and the token lacks `read:project` |
| `rules.legacy-filters` | hint | legacy Linear fields with no `rules:` |
| `rules.team-states-differ` | warning | a scope team has states with no same-named primary state (3.6) |

`shelbi doctor` adds: the GitHub read strategy (scan or search) and why, the 1,000-result banner condition, a failing-closed exclude rule, and the resolution cache's age.

## 5. Explainability

**[D19] Every board row knows which rules matched it, and any issue can be explained on demand.**

`shelbi issue why <ref>` (a Shelbi id, `#123`, `ENG-123`, or a URL) prints each rule with each condition's outcome and the issue's actual value:

```
$ shelbi issue why ENG-482
ENG-482  Tracker per workflow                                on the board
  ✓ My work             assignee is me                     ✓ (John Long)
                        project is any of Shelbi, Desktop  ✓ (Shelbi)
                        label has none of wontfix          ✓ (bug)
  ✗ Triage              assignee is unassigned             ✗ (John Long)
  ✗ Bugs from support   label has all of bug, from-support ✗ (missing from-support)
  · Private  exclude    label has private                  ✗ not hidden
  ○ Q1 experiment  off
  Workflow: task (its own)   Review before start: project default (off)
  New issues like this one are created under: My work
```

```
$ shelbi issue why 1412
#1412  Crash on resume                                       not on the board
  ✓ Mine                assignee is me                     ✓ (jlong)
  ✓ Private  exclude    label has private                  ✓  → hidden by Private
```

Other outcomes it names: "held: no longer matches, kept while alpha is working on it"; "out of scope: in team DES, which this project doesn't read"; "a local issue: board rules don't apply"; "a pull request: the board shows issues only".

It reads the board index row when the issue is there (no API call) and otherwise fetches the one issue fresh (one REST GET on GitHub, one query on Linear), then runs `explain`. `--format json` emits the `MatchTrace`.

In both clients the issue pane gains a line under the tracker identifier, "On the board through *My work*" (or "*My work*, *Triage*"), which expands to the same per-condition trace. A held card's pane says why it's held. The board-index row's `matched` list makes the line free.

## 6. Phased implementation

Umbrella **`tracker-matching-rules`** on the `task` workflow (branch `jlong/tracker-matching-rules`, one PR reviewed as a whole). Children on `subtask` (`task: tracker-matching-rules`), squash-merged into the umbrella's branch in order. Each child builds, passes clippy for both workspaces where it touches shared crates, keeps existing suites green, and does not move the root `Cargo.lock`. The umbrella's own body is the integration pass: the user's three rules plus an exclusion, end to end on the `gh` stub and on `FakeLinear`, then hand off.

**Why GitHub first:** the repo-scan strategy needs no query compilation, so the first backend proves the model, the index changes, holding and explaining with the least new API surface, and it's the tracker this project runs on. Linear second keeps its legacy-compatibility proof in one focused child.

- [x] **tmr-model**: the rule model, no behavior change.
  - `shelbi_core::matching`: `BoardRule`, `Condition`, `FieldCondition`, `Value`, shorthand `Deserialize` and shortest-form `Serialize`; `IssueTrackerConfig.rules` (omitted when empty; `is_default` unchanged for configs without it).
  - Validation for every `config lint` code that doesn't need the tracker; field availability per backend.
  - `effective_rules()` with the legacy Linear normalization (D10).
  - `evaluate`, `explain`, attribute resolution (D8), creation-field derivation and "creatable" (3.2), all over `IssueFacts` + `Resolution`.
  - Tests: YAML round trips of every 1.5 example (shorthand in, same shorthand out); legacy configs normalize to rules whose evaluation equals today's `matches_filters` on a truth table; a property test that `evaluate` equals a naive interpreter; D2 membership cases (no include rules; exclude wins regardless of order; disabled rules ignored).
- [x] **tmr-github-board**: rules on GitHub, repo-scan strategy (needs tmr-model).
  - Node fields `author`, `milestone`, `issueType` (and `projectItems` when a rule uses `project`); the GitHub resolver (labels by `labels(query:)`, assignable users, milestones, projects, issue types) with `github-rules.json` cache keyed by the rules.
  - Scan cache `tracker-scan.json`; `board-index.json` rows gain `matched` and `held`; the index identity gains a rules fingerprint (a rules change re-evaluates from the scan cache, no API call; a scan cache from another repo or schema reads cold).
  - Deltas and reconcile evaluate; done history paging with the 4-page cap; holding (D14) from the assignment overlay, review slots and status category; `left` list; reaper and destructive poller paths treat unmatched as distinct from gone (D15).
  - `issue-joined-board` / `issue-left-board` / `board-rules changed` events; failing-closed exclude rules (D17).
  - Acceptance: with the user's rules on the `gh` stub, the index holds exactly the expected issues; relabelling an issue out of a rule removes it on the next delta; an active one is held and released on done; a rules edit republishes without a `gh` call; an idle board's `gh-requests.log` rate is unchanged from before (one point per quiet tick).
- [x] **tmr-why**: explain (needs tmr-github-board).
  - `shelbi issue why` with every outcome in section 5, text and JSON; the issue pane line and expandable trace in both clients; `parity.md` rows.
  - Acceptance: each 3.x edge (held, excluded, out of scope, local, PR, unknown reference) has a test asserting its wording.
- [x] **tmr-cli**: `shelbi tracker rules …` and lint (needs tmr-github-board).
  - Every subcommand in 4.5, writing through `yaml_edit` (comments preserved); `rules test` preview; tracker-backed lint codes with the offline downgrade; `doctor` additions.
  - Acceptance: `add`, `mv`, `off`, `cp`, `rm`, `rename` round-trip a hand-commented `project.yaml` without losing comments; `rules test` on the stub prints per-rule, total and overlap counts.
- [x] **tmr-create**: new issues match their rule (needs tmr-model; GitHub here, Linear in tmr-linear).
  - `issue add --rule`, `--allow-unmatched`; derivation applied to the GitHub create (labels, assignee, milestone, type, project add when scoped); pre-flight refusal; post-create evaluation warning; `issue track` uses the same path; New Issue's rule picker and refusal message in both clients.
  - Acceptance: creating under each of the user's rules yields an issue that matches it; a rule with `author: sam` is skipped for the default and refused with `--rule`; a stub that drops the label produces the warning.
- [x] **tmr-linear**: rules on Linear (needs tmr-model, tmr-create).
  - Compiler to one `IssueFilter` (D13) including exclusions by De Morgan; the resolver generalized from `resolve_filters` (projects, labels incl. groups, members, cycles, states, milestones) and the `linear.json` cache keyed by rules; cold, closed, search, `poll_changes` use it; the delta evaluates; cycle rollover re-read; Linear creation derivation (today's create input for legacy configs, asserted).
  - `tracker linear connect` writes a rule instead of legacy fields; `tracker rules migrate`.
  - Acceptance: for every legacy config shape, the compiled filter is equivalent to today's `visible_filter` (FakeLinear returns the same issue set), and the create input is identical; the user's rules compile to one query (a FakeLinear call count of 1 per cold read).
- [x] **tmr-settings-desktop**: the Board rules card, rule builder, pickers, live preview, connect-flow presets (needs tmr-why, tmr-cli, tmr-linear).
  - Shared state and summaries in `shelbi_app::settings::board_rules`; `TrackerService` operations for add, edit, reorder, toggle, duplicate, delete; Linear filter selects removed with first-save migration notice.
  - Acceptance: visual check light and dark of the list, builder, an exclude rule, a failing-closed rule; the registry smoke test passes; a desktop test drives add, reorder, disable, delete and asserts the YAML.
- [x] **tmr-settings-tui**: the same in the TUI (can land beside tmr-settings-desktop; shares `board_rules`).
  - Acceptance: `every_registry_command_runs_from_the_palette` passes; a TUI test drives the same add, reorder, disable, delete.
- [x] **tmr-github-search**: search pushdown for repos over 1,000 open issues (needs tmr-github-board).
  - Compiler to `ISSUE_ADVANCED`; strategy switch on reconcile with a `board-strategy` event; the 1,000-result banner; split-per-rule fallback with node-id de-duplication; doctor line.
  - Acceptance: a stub repo with 1,500 open issues uses one search per cold read; a rule list past five nesting levels splits; the 1,000 cap shows the banner.
- [ ] **tmr-linear-teams**: several Linear teams (needs tmr-linear; waits on U5).
  - `linear.teams` scope; status mapping by name then type (D18); moves in non-primary teams; `tracker linear sync` reporting; `rules.team-states-differ` lint.
- [x] **tmr-orchestrator**: instructions and upgrade (needs tmr-create, tmr-why).
  - `default_orchestrator.md.template`: in "New work request", tracker issues are created under a board rule (`issue add --rule <name>` when the user names one, and what to do when `issue add` refuses); `## Reaction rules` reads `issue-joined-board` / `issue-left-board`; `## Tool surface` lists `issue why` and `tracker rules list`.
  - `ORCH_BOARD_RULES_GUIDANCE_MISSING`, a `NeedsJudgment` sniffer (customizable prose) firing on an orchestrator `instructions.md` without the marker `issue add --rule`, with a test that it fires on the old template and not the new; awareness marker blocks stay balanced.
- [x] **tmr-docs**: site docs (after the rest).
  - Concept pages for GitHub and Linear gain "Choosing which issues are on the board"; the project configuration reference documents `issue_tracker.rules`, `linear.teams` and the legacy fields; CLI pages for `tracker rules` and `issue why`. No em dashes. `npm run lint && npm run build` pass.

## 7. Confirmed live (2026-12-18)

GitHub, with the hub's authenticated `gh` against `jlong/shelbi`:

- `IssueFilters` input fields by introspection: `assignee`, `createdBy`, `labels`, `mentioned`, `milestone`, `milestoneNumber`, `since`, `states`, `type`, `issueFieldValues`, `viewerSubscribed`.
- `filterBy.labels` is **OR** (done 1,460 + canceled 8 = both 1,468) and case-insensitive; `assignee` takes one login, case-insensitive; `assignee: null` is unassigned, `"*"` any.
- `search(type: ISSUE_ADVANCED)` exists and accepts `OR`, parentheses, `-label:`, `no:assignee`, `assignee:@me`, `updated:>=`; seven nesting levels and twelve `OR`s were accepted (GitHub documents five levels). `is:issue` excludes PRs. A nonexistent label or project returns zero results with no error.
- Board-node cost: 2 points per 100 issues with labels and assignees; adding `author`, `milestone`, `issueType` costs 0; one more nested connection costs 1.
- `projectItems` / Projects (v2) fields fail with `INSUFFICIENT_SCOPES`: the hub's `gh` token has `repo, read:org, gist, admin:public_key`, not `read:project`.
- The repo has 1,484 labels, almost all `shelbi:id/*`; `labels(query:)` finds `wontfix` in one point.

Linear, with the hub's Shelbi key from the keychain (workspace team `PIX`, 42 issues; read-only queries; the `shelbi` project itself is on GitHub, not Linear):

- `IssueFilter` has `and` / `or` at every level, `labels` (`some`, `every`, `length`, `null`), `assignee` (`id`, `isMe`, `null`), `creator`, `project`, `team`, `cycle` (`isActive`, `isNext`, `isPrevious`, `number`), `projectMilestone`, `priority` (`lt`…`gte`, `in`), `state` (`name`, `type`).
- `labels: { every: { name: { nin: [Bug] } } }` returned 35 of 42 (all non-Bug, unlabelled included); `labels: { null: true }` returned 0 (it doesn't mean "no labels"; `length: { eq: 0 }` does); label `name: { eq: "bug" }` returned 0 and `eqIgnoreCase` 7 (names are case-sensitive).
- `assignee: { id: { neq / nin: [me] } }` and `project: { id: { nin: [P] } }` include issues with no assignee / no project.
- An `or` across assignee and labels returned the union (3 + 7 = 10).
- Rate-limit headers: 2,500 requests and 3,000,000 complexity per hour; an ids-only page of issues cost complexity 2 to 3.

Not confirmed: whether GitHub Projects (v2) membership changes bump an issue's `updatedAt` (no `read:project` scope); Linear across several teams (the key's workspace has one team).

Docs used: [GitHub GraphQL issue filters](https://docs.github.com/en/graphql/reference/input-objects#issuefilters), [filtering and searching issues](https://docs.github.com/en/issues/tracking-your-work-with-issues/using-issues/filtering-and-searching-issues-and-pull-requests), [advanced issue search in the API](https://github.blog/changelog/2025-03-06-github-issues-projects-api-support-for-issues-advanced-search-and-more/), [GitHub GraphQL rate limits](https://docs.github.com/en/graphql/overview/rate-limits-and-query-limits-for-the-graphql-api), [Linear rate limiting](https://linear.app/developers/rate-limiting).

## For the user

Each has a recommendation; the plan is written to it.

- **U1. Where rules live.** Recommend `issue_tracker.rules`, tracker-neutral, beside `agent_rules` (D9). Alternative: inside `github:` / `linear:`, which would make switching trackers drop the rules.
- **U2. How rules combine.** Recommend: on the board if any enabled include rule matches and no enabled exclude rule does; exclude rules win regardless of order; with no include rules, everything in scope (D2). Alternative: a project-level all/any switch over rules (not recommended: "all" is already a rule's `all` group).
- **U3. What a rule carries.** Recommend name, on/off, workflow for native issues and agent-rule overrides; not a starting status and not a card badge (1.4). Say if you want any of the "no"s.
- **U4. An issue that stops matching while work is under way.** Recommend holding it on the board with a "No longer matches" note until it's done or you remove it (D14). Alternative: drop it at once (risks stranding a running worker's card).
- **U5. Several Linear teams.** Recommend allowing them, with the primary team's statuses as the catalog and other teams mapped by state name then type (D18). Alternative: one team per project for now (`tmr-linear-teams` drops out).
- **U6. GitHub Projects need the `read:project` scope.** Your hub's `gh` token doesn't have it. Recommend offering project conditions with a one-click "Grant access" that runs `gh auth refresh -s read:project`, and hiding the field until granted. Alternative: leave GitHub Projects out of v1.
- **U7. Creating an issue no rule can hold.** Recommend refusing with a message and an `--allow-unmatched` override (3.2). Alternative: create it and warn (it would silently not appear on the board).
- **U8. Existing Linear filters.** Recommend leaving them as they are and converting only on an explicit `rules migrate` or the first save in Settings (1.7). Alternative: an `AutoHeal` sniffer that rewrites them into a rule on next boot.
- **U9. A generic `not` group.** Recommend no: `none:` on fields plus exclude rules cover it and keep every rule compilable on both trackers (D4).
- **U10. Exclude rule naming a deleted label.** Recommend failing closed: keep the last good board, marked stale with the reason, until the rule is fixed (D17). Alternative: ignore the broken exclude rule (could show issues you hid).

## Deferred

- A board filter by rule (the index's `matched` list makes it cheap).
- Title / text conditions, "has an open PR", sub-issue parent, due date, estimate, GitHub issue fields.
- Importing a Linear custom view as a rule (Linear views carry a filter).
- Several GitHub repos per project.
- Webhooks to replace polling (the robustness plan's position stands).
## Decisions (user, 2026-12-18)

These override the recommendations above where they differ. Sections 1–6 still describe the recommended design; implementation follows these answers.

- **U1. Where rules live: inside each tracker's block** (`issue_tracker.github.rules`, `issue_tracker.linear.rules`), not a tracker-neutral `issue_tracker.rules`. Switching trackers doesn't carry rules over. The evaluator and condition model stay tracker-neutral in `shelbi-core`; only the storage location changes.
- **U2. How rules combine: as recommended.** On the board if any enabled include rule matches and no enabled exclude rule does; exclude rules win regardless of order; with no include rules, everything in scope.
- **U3. What a rule carries: as recommended.** Name, on/off, workflow for native issues, agent-rule overrides. No starting status, no card badge.
- **U4. An issue that stops matching: hold it only once work has started.** If it's in an active-category status or later (in progress, review, any gate after), it stays on the board with a "No longer matches" note until it's done or removed. If it's still in backlog or ready, it drops off at once.
- **U5. Several Linear teams: yes, as recommended** (primary team's statuses are the catalog; other teams map by state name, then type).
- **U6. GitHub Projects: as recommended.** Offer project conditions with a one-click "Grant access" running `gh auth refresh -s read:project`; hide the field until granted.
- **U7. Creating an issue no rule would show:**
  - **CLI:** refuse, with a good error message that names the rules and what the issue is missing (and how to fix it). (The plan's `--allow-unmatched` override is not part of this answer; leave it out unless a later decision adds it.)
  - **Board (new-issue flow in the desktop app and TUI):** new issues are created to match the rules by default: prefill the labels, project, assignee, team etc. the matching rule requires.
  - **When a rule needs one of several options** (e.g. project A or B), the issue can't be saved until one is picked.
  - **"Have the orchestrator write it up"** in the new-issue flow fills in whatever the rules require that the user didn't pick.
- **U8. Existing Linear filters: rewrite automatically.** A config-upgrade AutoHeal sniffer rewrites `linear.project` / `label` / `assignee` into an equivalent rule on the next launch (not a manual `rules migrate`).
- **U9. No generic `not` group, as recommended.**
- **U10. An exclude rule naming something that no longer exists: ignore that rule** (not fail closed). The board keeps refreshing without the broken exclude rule; surface the problem clearly (Settings ▸ Issues marks the rule broken with the reason, `shelbi config lint` reports it, and the board shows a non-blocking notice) so the user can fix it.
- **U5 update (later the same day):** the user is now **not sure about several Linear teams**. Treat U5 as open: `tmr-linear-teams` is not filed, and nothing else may depend on multi-team support. Keep `linear.team` single in the model, but leave room to add a `teams` scope later without a breaking change.
- **U5 final (2026-12-18): no several Linear teams.** One Linear team per project. `tmr-linear-teams` is dropped, not deferred.
