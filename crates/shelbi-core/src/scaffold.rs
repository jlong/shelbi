//! Self-documenting scaffolds for the config files `shelbi init` writes.
//!
//! Every file shelbi materializes — the project `<name>.yaml`, a project's
//! `workflows/default.yaml`, its `workflows/statuses.yaml`, and the hub-wide
//! `config.yaml` — ships with the required fields populated *and* a
//! commented-out example for every optional feature, each explained inline,
//! under a header comment pointing at the full reference docs. Opening the
//! file you want to edit is enough to see how each knob works; the docs stay
//! the deep reference.
//!
//! ## How the commenting works
//!
//! The active/required fields are rendered by serde (never string
//! interpolation) so a hostile value can't corrupt the file. Optional
//! sections are appended as static, hand-written YAML that is grounded in the
//! real serde structs and then commented with a single leading `#` per line
//! ([`comment_block`]); explanatory prose uses a double `##` so it survives
//! as a comment even after a section is uncommented. Because every optional
//! block is an *additive* key (or list item) that the required file doesn't
//! already carry, uncommenting any subset yields valid, parseable config —
//! the `uncomment`-round-trip tests in this module enforce exactly that.

use crate::statuses::default_project_statuses;
use crate::workflow::{default_workflow, research_workflow, subtask_workflow, task_workflow};
use crate::Result;

/// One optional, commented-out section: a short prose header (rendered as
/// `##` comment lines) followed by grounded example YAML (rendered as `#`
/// comment lines). The `yaml` must be valid on its own so that uncommenting
/// the section — alongside the file's required fields — parses.
struct Section {
    /// Explanatory lines shown above the example, without the `## ` prefix.
    prose: &'static [&'static str],
    /// Example YAML for the feature, exactly as it should read once
    /// uncommented (indentation included). Grounded in the serde structs.
    yaml: &'static str,
}

/// Prefix every line of `yaml` with a single `#` so the block reads as a
/// commented-out example. Blank lines become a bare `#`. Uncommenting is the
/// inverse: strip exactly one leading `#` (see the test helper).
fn comment_block(yaml: &str) -> String {
    let mut out = String::new();
    for line in yaml.lines() {
        if line.is_empty() {
            out.push('#');
        } else {
            out.push('#');
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Render `## prose` header lines for a section.
fn prose_block(prose: &[&str]) -> String {
    let mut out = String::new();
    for line in prose {
        if line.is_empty() {
            out.push_str("##");
        } else {
            out.push_str("## ");
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

/// Render a list of optional sections into a single trailing block:
/// each section is its prose header, its commented example, and a blank
/// separator line.
fn render_sections<'a>(sections: impl IntoIterator<Item = &'a Section>) -> String {
    let mut out = String::new();
    for s in sections {
        out.push_str(&prose_block(s.prose));
        out.push_str(&comment_block(s.yaml));
        out.push('\n');
    }
    out
}

// ---------------------------------------------------------------------------
// Project YAML

const PROJECT_HEADER: &str = "\
## Shelbi project config — full reference: https://shelbi.dev/docs/configuration/project
## Required fields are populated below. Every commented block beneath them is an
## optional feature: uncomment and edit it to turn the feature on.
## To run the orchestrator with Codex, edit the active `orchestrator.runner`
## value from `claude` to `codex`; keep the `agent_runners.codex` entry declared.
## Claude receives Shelbi's `--append-system-prompt` wiring; Codex receives
## an initial Shelbi startup prompt that embeds the rendered orchestrator
## instructions. Other runners launch as the configured command plus flags.

";

/// Commented example of a second, SSH machine — inserted into the required
/// `machines:` list so uncommenting it adds a sibling entry.
const MACHINES_SSH: Section = Section {
    prose: &[
        "Add more machines to the list above — e.g. a remote box reached over",
        "SSH. `host` is the ssh hostname (falls back to `name` when omitted);",
        "`work_dir` is where the checkout and worktrees live on that box.",
    ],
    yaml: "\
- name: devbox
  kind: ssh
  host: devbox.local
  work_dir: ~/work/myapp
",
};

/// Commented example of per-runner `dialog_signatures`, indented so it nests
/// under the last runner (`codex`) in the required `agent_runners:` map.
const RUNNER_DIALOG: Section = Section {
    prose: &[
        "Per-runner extras (add under a runner above). `flags:` appends args to",
        "every launch (e.g. flags: [\"--full-auto\"]); `dialog_signatures:` teaches",
        "the hub poller a new blocking-prompt string so a frozen pane surfaces.",
    ],
    // NB: written with explicit `\n` (not a `"\` block) so the leading
    // indent on the first line survives — a trailing backslash would strip it.
    yaml: "    dialog_signatures:\n      - { kind: trust, pattern: \"Do you trust the files\" }\n",
};

/// Commented example of an extra workspace — spliced into the active
/// `workspaces:` pool the scaffolder now emits, so uncommenting it adds a
/// sibling slot rather than a duplicate `workspaces:` key.
const WORKSPACES_EXTRA: Section = Section {
    prose: &[
        "Add more workspaces to the pool above. Each owns a worktree at",
        "<machine.work_dir>/.shelbi/wt/<name> and picks up tasks from the board.",
        "A workspace no longer selects a runner — the dispatched agent owns",
        "runner/model resolution (see the agents:/runners: reference). Tags route",
        "work: a status can require tags, and a slot tagged `review` is the surface",
        "the Reviewer agent loads a branch onto for a human to run (scalar `tag:`",
        "also accepted).",
    ],
    yaml: "- { name: bob, machine: hub, tags: [gpu] }\n",
};

/// [`WORKSPACES_EXTRA`] for a project without Git (`git.host: none`).
const WORKSPACES_NO_GIT: Section = Section {
    prose: &[
        "The first workspace above works right in the project's folder, so one issue",
        "changes files at a time. Any others work in a scratch directory, and take",
        "only issues that hand off a result (a workflow with `produces: result`).",
    ],
    yaml: "- { name: research, machine: hub }\n",
};

/// Optional keys that only do something in a project with Git.
const GIT_ONLY_KEYS: &[&str] = &["github_url", "github_reconcile_interval_secs"];

/// The pool example for a project with no workspaces yet (a new project:
/// the orchestrator's first boot provisions the pool). Uncommenting it adds
/// the `workspaces:` key the required file leaves out.
const WORKSPACES_POOL: Section = Section {
    prose: &[
        "Workspaces: the pool of slots agents work in. A new project starts empty",
        "and the orchestrator creates the pool on first boot (`shelbi workspace add`",
        "adds one by hand). Each owns a worktree at <machine.work_dir>/.shelbi/wt/<name>;",
        "a slot tagged `review` is where the Reviewer loads a branch for a human.",
    ],
    yaml: "workspaces:\n- { name: dev, machine: hub }\n- { name: review, machine: hub, tags: [review] }\n",
};

/// Optional top-level project keys, none of which the required file emits, so
/// each is additive and independently uncommentable.
const PROJECT_SECTIONS: &[Section] = &[
    Section {
        prose: &["Informational GitHub URL, recorded by the setup wizard."],
        yaml: "github_url: git@github.com:me/myapp.git\n",
    },
    Section {
        prose: &["How often (seconds) the hub poller samples each workspace pane. Default 5."],
        yaml: "workspace_poll_interval_secs: 5\n",
    },
    Section {
        prose: &[
            "How often (seconds) the hub poller reconciles review tasks whose PR",
            "was merged on GitHub out-of-band, advancing them to done (skipping",
            "the local merge). Runs on its own slow clock, never the workspace",
            "poll tick. Default 900 (15 min); 0 disables it.",
        ],
        yaml: "github_reconcile_interval_secs: 900\n",
    },
    Section {
        prose: &[
            "Optional project-wide permission ceiling for launched agents.",
            "Leave it unset (the default) to pass NO `--permission-mode` and",
            "let each agent run under your own ~/.claude permissions.defaultMode.",
            "Set it only to impose a concrete ceiling that clamps every agent's",
            "requested posture downward, never up: plan | default | acceptEdits |",
            "bypassPermissions (aliases: read-only, auto, full-access).",
        ],
        yaml: "# workspace_permissions_mode: acceptEdits\n",
    },
    Section {
        prose: &[
            "Recurring hub heartbeat written to events.log so the orchestrator's",
            "watch fires on a quiet board. This single tick is both the idle",
            "liveness signal and the reconcile trigger — the standalone keepalive",
            "is retired. The cadence is adaptive: it holds at `interval` while any",
            "work is in flight, then backs off exponentially (doubling each idle",
            "tick, capped at `max`) once the board is quiescent, and snaps back to",
            "`interval` on any event. A bare `heartbeat: 60s` (interval only,",
            "default cap) or `heartbeat: off` also work. Defaults: interval 60s,",
            "max 5m.",
        ],
        yaml: "\
heartbeat:
  interval: 60s              # standard cadence while work is in flight
  max: 5m                    # back-off cap once the board is quiescent
",
    },
    Section {
        prose: &["Base branch and merge strategy for `shelbi merge` and Zen auto-merge."],
        yaml: "\
git:
  base_branch: main          # defaults to default_branch when unset
  merge_strategy: squash     # squash | merge | rebase
",
    },
    Section {
        prose: &[
            "Zen Mode: local checks that gate a promotion, CI wait, and danger globs.",
            "Keep `local` checks fast and deterministic (a build + a lint). They run",
            "on every promotion and on each `shelbi zen probe`, so a slow or flaky",
            "full test suite here hangs workers under concurrent load. Let CI own the",
            "authoritative full suite; a wedged local check is bounded by",
            "SHELBI_LOCAL_CHECK_TIMEOUT_SECS (default 1200) and fails fast.",
            "On a Rust track, `shelbi msrv-check` builds on the declared minimum Rust",
            "(Cargo.toml `rust-version`) so an MSRV break is caught here, not in CI.",
        ],
        yaml: "\
zen:
  checks:
    local:
      - cargo build --workspace   # fast; full `cargo test` runs in CI
      - cargo clippy --workspace --all-targets -- -D warnings
      - shelbi msrv-check         # Rust only: build on the declared MSRV, mirroring CI's `msrv` job
  ci_timeout: 900            # seconds Zen waits for CI. Default 900 (15m)
  danger_paths:
    extend: [\".env\", \"infra/**\"]   # or `override: [...]`, or a bare list
",
    },
    Section {
        prose: &[
            "Hub disk management. Build output (Rust `target/`) accumulates in the",
            "hub checkout and fills the data volume over a week of Zen builds; a full",
            "volume looks like a wedged hub. Both knobs default to 20 GiB, so leaving",
            "this block out still protects the hub.",
            "`target_cap_gib` caps the hub checkout's shared cargo `target/`: a Zen",
            "probe clears it before building when it has grown past the cap (never",
            "while another probe is building into it). `low_free_gib` is the free-space",
            "threshold below which the heartbeat line and `shelbi status` warn.",
        ],
        yaml: "\
disk:
  target_cap_gib: 20         # clear the hub's shared cargo target/ above this. Default 20
  low_free_gib: 20           # warn when free space on the work_dir volume drops below this. Default 20
",
    },
];

/// Decorate the serde-rendered required project YAML (`active`) with a header
/// comment and commented-out examples for every optional feature. The SSH
/// machine example is spliced into the `machines:` list (before the
/// `orchestrator:` key); the runner-dialog example is appended so it nests
/// under the last runner; the remaining optional keys follow as an additive
/// trailing block.
pub fn decorate_project_yaml(active: &str) -> String {
    let mut out = String::new();
    out.push_str(PROJECT_HEADER);

    // Splice the SSH-machine example into the machines list, immediately
    // before the top-level `orchestrator:` key that serde always emits next.
    let machines_hint = {
        let mut s = prose_block(MACHINES_SSH.prose);
        s.push_str(&comment_block(MACHINES_SSH.yaml));
        s
    };
    // Splice the extra-workspace example into the active `workspaces:` list.
    // Serde emits `workspaces:` (when present) right before `agent_runners:`,
    // so the hint lands as an additional commented list item under the pool.
    let no_git = active.contains("\ngit:\n  host: none\n");
    let workspaces_hint = {
        let extra = if no_git { &WORKSPACES_NO_GIT } else { &WORKSPACES_EXTRA };
        let mut s = prose_block(extra.prose);
        s.push_str(&comment_block(extra.yaml));
        s
    };
    let mut spliced_machines = false;
    let mut saw_workspaces = false;
    let mut spliced_workspaces = false;
    for line in active.lines() {
        if line == "workspaces:" {
            saw_workspaces = true;
        }
        if !spliced_machines && line == "orchestrator:" {
            out.push_str(&machines_hint);
            spliced_machines = true;
        }
        if !spliced_workspaces && line == "agent_runners:" {
            if saw_workspaces {
                out.push_str(&workspaces_hint);
            } else {
                // An empty pool (a new project's): the orchestrator fills it
                // on first boot, and the example shows the shape.
                out.push_str(&prose_block(WORKSPACES_POOL.prose));
                out.push_str(&comment_block(WORKSPACES_POOL.yaml));
            }
            spliced_workspaces = true;
        }
        out.push_str(line);
        out.push('\n');
    }

    // Runner-level extras nest under the last runner rendered above.
    out.push_str(&prose_block(RUNNER_DIALOG.prose));
    out.push_str(&comment_block(RUNNER_DIALOG.yaml));
    out.push('\n');

    // A section whose key the required fields already carry (a recorded
    // `github_url:`) stays out: uncommenting it would duplicate the key.
    let present = |section: &&Section| {
        let key = section.yaml.split(':').next().unwrap_or_default();
        !(no_git && GIT_ONLY_KEYS.contains(&key))
            && !active.lines().any(|line| line.strip_prefix(key).is_some_and(|rest| rest.starts_with(':')))
    };
    out.push_str(&render_sections(PROJECT_SECTIONS.iter().filter(present)));
    out
}

// ---------------------------------------------------------------------------
// Workflow YAML

const WORKFLOW_HEADER: &str = "\
## Shelbi workflow — full reference: https://shelbi.dev/docs/configuration/workflow
## Statuses are reference-only (id + owner + optional agent); each status's
## display name & category live in workflows/statuses.yaml. Commented blocks
## below are optional: uncomment to enable.

";

const WORKFLOW_SECTIONS: &[Section] = &[
    Section {
        prose: &["Stable id a new task lands in. Defaults to the first status when unset."],
        yaml: "initial_status: backlog\n",
    },
    Section {
        prose: &[
            "How long a task on this workflow should stay active when it is started",
            "without `--estimate` (`45m`, `2h`, `1h30m`). Past it the hub tells the",
            "orchestrator the task is overdue. Unset: no estimate.",
        ],
        yaml: "default_estimate: 2h\n",
    },
    Section {
        prose: &[
            "Hub-side side-effects fired when a task crosses an edge. Moves are",
            "any-to-any; unlisted edges are pure status changes. Actions: push_branch,",
            "open_pr, merge, close_pr, delete_branch, restack.",
        ],
        yaml: "\
transitions:
  - { from: in-progress, to: review, actions: [push_branch, open_pr] }
  - { from: review, to: done, actions: [push_branch, merge] }
",
    },
    Section {
        prose: &["Per-workflow git override (inherits the project git: block when unset)."],
        yaml: "\
git:
  base_branch: main
  merge_strategy: squash
",
    },
    Section {
        prose: &[
            "Per-workflow Zen override — each subfield independently optional. The",
            "canonical use is a research workflow opting out of the project's checks.",
        ],
        yaml: "\
zen:
  checks:
    local: []                # replace the project's checks for this workflow
  ci_timeout: 900
",
    },
];

/// Commented optional blocks for the shipped `task` / `subtask` workflows.
/// Both already carry active `transitions:` and `git:` blocks, so — unlike
/// [`WORKFLOW_SECTIONS`] — this set omits those keys (a commented duplicate
/// would collide on uncomment). Only the two additive keys neither shipped
/// workflow sets are offered: `initial_status:` and a per-workflow `zen:`
/// override.
const SHIPPED_WORKFLOW_SECTIONS: &[Section] = &[
    Section {
        prose: &["Stable id a new task lands in. Defaults to the first status when unset."],
        yaml: "initial_status: backlog\n",
    },
    Section {
        prose: &[
            "How long a task on this workflow should stay active when it is started",
            "without `--estimate` (`45m`, `2h`, `1h30m`). Past it the hub tells the",
            "orchestrator the task is overdue. Unset: no estimate.",
        ],
        yaml: "default_estimate: 2h\n",
    },
    Section {
        prose: &[
            "Per-workflow Zen override — each subfield independently optional. The",
            "canonical use is a research workflow opting out of the project's checks.",
        ],
        yaml: "\
zen:
  checks:
    local: []                # replace the project's checks for this workflow
  ci_timeout: 900
",
    },
];

/// The self-documenting `workflows/default.yaml` written for a fresh project:
/// the serialized [`default_workflow`] plus a header and commented optional
/// blocks (initial_status, transitions, per-workflow git/zen).
pub fn default_workflow_yaml() -> Result<String> {
    let active = yaml_serde::to_string(&default_workflow())?;
    Ok(format!(
        "{WORKFLOW_HEADER}{active}\n{}",
        render_sections(WORKFLOW_SECTIONS)
    ))
}

/// The self-documenting `workflows/task.yaml` written for a fresh project: the
/// serialized [`task_workflow`] (active `transitions:` + `git:` included) plus
/// a header and the additive commented blocks that don't collide with them.
pub fn task_workflow_yaml() -> Result<String> {
    let active = yaml_serde::to_string(&task_workflow())?;
    Ok(format!(
        "{WORKFLOW_HEADER}{active}\n{}",
        render_sections(SHIPPED_WORKFLOW_SECTIONS)
    ))
}

/// The self-documenting `workflows/subtask.yaml` written for a fresh project:
/// the serialized [`subtask_workflow`] plus a header and the additive
/// commented blocks. Its `git.base_branch` is the templated `task/{{task}}`,
/// resolved from the subtask's `task:` frontmatter at dispatch.
pub fn subtask_workflow_yaml() -> Result<String> {
    let active = yaml_serde::to_string(&subtask_workflow())?;
    Ok(format!(
        "{WORKFLOW_HEADER}{active}\n{}",
        render_sections(SHIPPED_WORKFLOW_SECTIONS)
    ))
}

/// What `workflows/research.yaml` says above its fields: how the workflow
/// differs, and why it lists edges that run nothing.
const RESEARCH_NOTE: &str = "\
## An issue on this workflow hands off a written result instead of a branch:
## https://shelbi.dev/docs/guides/understanding-workflows/research
## The transitions run nothing. They are listed so that a Shelbi too old to
## know `produces:` still treats the file the same way, so keep them.

";

/// Commented optional blocks for the shipped `research` workflow: those of
/// [`SHIPPED_WORKFLOW_SECTIONS`] that apply to a result. Zen's checks and CI
/// wait act on a branch, so there is no `zen:` example.
const RESEARCH_WORKFLOW_SECTIONS: &[Section] = &[
    Section {
        prose: &["Stable id a new task lands in. Defaults to the first status when unset."],
        yaml: "initial_status: backlog\n",
    },
    Section {
        prose: &[
            "How long a task on this workflow should stay active when it is started",
            "without `--estimate` (`45m`, `2h`, `1h30m`). Past it the hub tells the",
            "orchestrator the task is overdue. Unset: no estimate.",
        ],
        yaml: "default_estimate: 2h\n",
    },
];

/// The self-documenting `workflows/research.yaml` written for a new project:
/// the serialized [`research_workflow`] plus a header, a note on what it hands
/// off, and the commented blocks that apply to it.
pub fn research_workflow_yaml() -> Result<String> {
    let active = yaml_serde::to_string(&research_workflow())?;
    Ok(format!(
        "{WORKFLOW_HEADER}{RESEARCH_NOTE}{active}\n{}",
        render_sections(RESEARCH_WORKFLOW_SECTIONS)
    ))
}

/// A workflow file for `wf`, created outside `shelbi init` (the desktop's
/// New workflow): the docs header over the serialized workflow. No commented
/// sections, since which of them would collide depends on what `wf` sets.
pub fn new_workflow_yaml(wf: &crate::Workflow) -> Result<String> {
    let active = yaml_serde::to_string(wf)?;
    Ok(format!("{WORKFLOW_HEADER}{active}"))
}

// ---------------------------------------------------------------------------
// statuses.yaml

const STATUSES_HEADER: &str = "\
## Shelbi statuses — full reference: https://shelbi.dev/docs/configuration/statuses
## The project-wide catalog of status identity (id, display name, category).
## Workflows reference these by id. Add your own below the defaults.

";

const STATUSES_SECTIONS: &[Section] = &[Section {
    prose: &[
        "Add custom statuses to the list above. `category` is a fixed vocabulary:",
        "backlog | ready | active | handoff | done | archived. Keep at least one",
        "terminal (done/archived) status so tasks can complete.",
    ],
    yaml: "\
- id: qa
  name: QA
  category: handoff
- id: blocked
  name: Blocked
  category: active
",
}];

/// The self-documenting `workflows/statuses.yaml` written for a fresh project:
/// the serialized [`default_project_statuses`] plus a header and a commented
/// example of adding custom statuses.
pub fn default_statuses_yaml() -> Result<String> {
    let active = yaml_serde::to_string(&default_project_statuses())?;
    Ok(format!(
        "{STATUSES_HEADER}{active}\n{}",
        render_sections(STATUSES_SECTIONS)
    ))
}

// ---------------------------------------------------------------------------
// Global config.yaml

/// The self-documenting hub-wide `~/.shelbi/config.yaml`, and the settings a
/// new install starts with: whichever path creates the file (`shelbi init`,
/// or a client's first settings write) starts from this text, and a client
/// reading no file at all reads these values. Everything here is optional
/// (absent/partial files fall back to built-in defaults), so the file ships
/// the knobs with the alternatives documented inline and a pointer to the
/// sibling `keys.yaml`. The theme and the desktop window's look are seeded
/// explicitly (dark, contrast 50, 85% opaque, blur 30) rather than by
/// changing what a
/// missing key means, so an existing file keeps its look.
pub const CONFIG_YAML: &str = "\
## Shelbi global config — full reference: https://shelbi.dev/docs/configuration/global
## Per-user UI preferences, applied across every project on this machine.
## Absent or partial files fall back to built-in defaults.

keymap:
  ## Chord that toggles Zen Mode. Legacy — prefer setting this in keys.yaml
  ## (defaults.global.zen_toggle). One of: alt-z (default), ctrl-backslash,
  ## ctrl-g, ctrl-shift-z, none.
  zen_toggle: alt-z

## Editor \"Edit in <editor>\" opens on a workspace or review worktree. A
## command (it may carry flags, e.g. code --wait) runs in a pane; an app opens
## the worktree in the app: editor: { app: /Applications/Zed.app }. Falls back
## to $EDITOR, then vim. The label is the editor's name (Edit in Neovim).
# editor: vim

## What View Diff shows over a branch's changes: builtin (Shelbi's own diff
## view, the default), git (git's configured difftool, diff.tool / diff.guitool),
## a command in a pane (difft, nvim -d) or an app:
## diff_tool: { app: /Applications/Kaleidoscope.app }. A project's
## review.diff_command takes precedence.
# diff_tool: builtin

## Color theme, set for the TUI (tui:) and the desktop app (desktop:) apart.
## theme is roadster (Shelbi's own), omarchy (follow Omarchy's active theme)
## or a theme's id (tokyo-night, catppuccin, nord, ...). Without it a client
## follows Omarchy on a machine that runs Omarchy and is roadster elsewhere.
## appearance is Roadster's mode: auto, dark, light. auto (what a config
## without the key gets) follows the system appearance in the desktop app and
## the terminal's background in the TUI.
tui:
  # theme: roadster
  appearance: dark

## The desktop app's windows. contrast is a percentage, 0 to 100, of how far
## apart surfaces and their text sit: 0 is the palette as designed and 100 the
## strongest step. window_opacity is a percentage, 30 to 100 (100 is opaque),
## and window_blur the blur radius in points (0 to 50) behind a translucent
## window. Without these keys the contrast is 0 and a window is opaque and
## clear. Reduce Transparency in macOS's Accessibility settings makes it opaque.
desktop:
  # theme: roadster
  appearance: dark
  contrast: 50
  window_opacity: 85
  window_blur: 30

## Keybinding overrides live in the sibling file ~/.shelbi/keys.yaml.
## See https://shelbi.dev/docs/configuration/global
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Project, ProjectStatuses, TransitionAction, Workflow};

    /// Strip exactly one leading `#` from every line — the inverse of
    /// [`comment_block`]. A `##` prose line becomes a plain `#` comment
    /// (still ignored by YAML); a `#`-commented example line becomes active.
    fn uncomment(s: &str) -> String {
        let mut out = String::new();
        for line in s.lines() {
            out.push_str(line.strip_prefix('#').unwrap_or(line));
            out.push('\n');
        }
        out
    }

    /// A minimal required project YAML mirroring what `shelbi init`'s serde
    /// renderer emits (name/repo/default_branch/default_workflow/machines/
    /// orchestrator/workspaces/agent_runners), used to exercise the decoration
    /// and uncomment round-trip. `workspaces:` sits between `orchestrator:` and
    /// `agent_runners:` so the extra-workspace splice lands in the pool. The
    /// two starter slots keep a legacy `runner:` key on purpose: `shelbi init`
    /// no longer emits it, but an existing project YAML that still carries it
    /// must decorate and parse (accepted-and-ignored) with no manual edit.
    const REQUIRED_PROJECT: &str = "\
name: myapp
repo: ''
default_branch: main
default_workflow: task
machines:
- name: hub
  kind: local
  work_dir: /tmp/myapp
orchestrator:
  runner: claude
workspaces:
- name: dev
  machine: hub
  runner: claude
- name: review
  machine: hub
  runner: claude
  tags:
  - review
agent_runners:
  claude:
    command: claude
    flags: []
  codex:
    command: codex
    flags: []
";

    #[test]
    fn decorated_project_parses_as_is_with_only_required_fields() {
        let decorated = decorate_project_yaml(REQUIRED_PROJECT);
        // Header link is present.
        assert!(decorated.contains("https://shelbi.dev/docs/configuration/project"));
        // As written, the optional blocks are inert comments.
        let p = Project::from_yaml_str(&decorated).expect("decorated project parses");
        // The YAML `name:` is the free-form label; the id is filename-derived.
        assert_eq!(p.label.as_deref(), Some("myapp"));
        assert_eq!(p.machines.len(), 1, "ssh example must stay commented");
        // The active starter pool ships (dev + review slot); the extra-workspace
        // example spliced into it stays commented.
        assert_eq!(p.workspaces.len(), 2, "extra-workspace example must stay commented");
        assert_eq!(p.default_workflow.as_deref(), Some("task"));
        assert!(
            p.workspaces.iter().any(|w| p.effective_tags(w).contains("review")),
            "the scaffolded pool must include a review-tagged slot"
        );
    }

    #[test]
    fn uncommenting_every_project_section_yields_valid_config() {
        let decorated = decorate_project_yaml(REQUIRED_PROJECT);
        let enabled = uncomment(&decorated);
        let p = Project::from_yaml_str(&enabled)
            .expect("every optional project section parses when uncommented");
        p.validate_workspaces()
            .expect("uncommented workspaces reference real machines/runners");
        // Spot-check that representative optional features actually turned on.
        assert_eq!(p.machines.len(), 2, "ssh machine example uncommented");
        assert!(p
            .machines
            .iter()
            .any(|m| m.host.as_deref() == Some("devbox.local")));
        // The two active slots (dev + review) plus the uncommented extra (bob).
        assert_eq!(p.workspaces.len(), 3);
        assert!(p
            .workspaces
            .iter()
            .any(|w| p.effective_tags(w).contains("gpu")));
        assert!(p
            .workspaces
            .iter()
            .any(|w| p.effective_tags(w).contains("review")));
        assert_eq!(p.github_url.as_deref(), Some("git@github.com:me/myapp.git"));
        // dialog_signatures nested under the codex runner.
        let codex = p.agent_runners.get("codex").expect("codex runner");
        assert!(!codex.dialog_signatures.is_empty());
    }

    #[test]
    fn a_project_without_git_gets_no_git_samples_and_its_own_workspace_one() {
        let active = REQUIRED_PROJECT.replacen("default_branch: main\n", "git:\n  host: none\n", 1);
        assert_ne!(active, REQUIRED_PROJECT);
        let decorated = decorate_project_yaml(&active);
        for git_only in ["github_url", "github_reconcile_interval_secs", "merge_strategy", "worktree at"] {
            assert!(!decorated.contains(git_only), "{git_only}: {decorated}");
        }
        assert!(decorated.contains("one issue\n## changes files at a time"), "{decorated}");
        let p = Project::from_yaml_str(&uncomment(&decorated)).expect("every sample parses");
        assert!(p.no_git() && p.workspaces.iter().any(|w| w.name == "research"));
    }

    #[test]
    fn decorated_workflow_parses_and_uncomments_cleanly() {
        let yaml = default_workflow_yaml().unwrap();
        assert!(yaml.contains("https://shelbi.dev/docs/configuration/workflow"));
        // As written: default six-status flow, no transitions.
        let wf = Workflow::from_yaml_str(&yaml).expect("decorated workflow parses");
        assert_eq!(wf.name, "default");
        assert!(
            wf.transitions.is_none(),
            "transitions example stays commented"
        );

        // Uncommented: transitions/git/zen/initial_status all turn on and validate.
        let wf = Workflow::from_yaml_str(&uncomment(&yaml))
            .expect("every optional workflow section parses when uncommented");
        let transitions = wf.transitions.expect("transitions uncommented");
        assert_eq!(transitions.len(), 2);
        assert!(wf.git.is_some());
        assert!(wf.zen.is_some());
        assert_eq!(wf.initial_status.as_deref(), Some("backlog"));
        assert_eq!(wf.default_estimate, Some(std::time::Duration::from_secs(2 * 60 * 60)));
    }

    #[test]
    fn scaffolded_workflows_are_tracked_with_no_tracked_line() {
        // Every shipped workflow defaults to tracked, and `tracked: true` is
        // never written (Plans/tracker-per-workflow.md D1).
        let shipped = [
            default_workflow_yaml().unwrap(),
            task_workflow_yaml().unwrap(),
            subtask_workflow_yaml().unwrap(),
            research_workflow_yaml().unwrap(),
            new_workflow_yaml(&crate::default_workflow()).unwrap(),
        ];
        for yaml in shipped {
            assert!(!yaml.contains("tracked:"), "{yaml}");
            assert!(Workflow::from_yaml_str(&yaml).unwrap().tracked, "{yaml}");
            assert!(Workflow::from_yaml_str(&uncomment(&yaml)).unwrap().tracked);
        }
    }

    #[test]
    fn task_workflow_yaml_ships_active_transitions_and_git_and_uncomments_cleanly() {
        let yaml = task_workflow_yaml().unwrap();
        assert!(yaml.contains("https://shelbi.dev/docs/configuration/workflow"));

        // As written: the review-gated `task` flow with ACTIVE transitions +
        // git (unlike the lean `default` scaffold, these are not commented).
        let wf = Workflow::from_yaml_str(&yaml).expect("decorated task workflow parses");
        assert_eq!(wf.name, "task");
        let transitions = wf.transitions.as_ref().expect("transitions are active");
        // Exactly one PR: a single edge fires open_pr (in-progress -> review).
        let open_prs = transitions
            .iter()
            .filter(|t| t.actions.contains(&TransitionAction::OpenPr))
            .count();
        assert_eq!(open_prs, 1, "task opens exactly one PR");
        let git = wf.git.as_ref().expect("git block is active");
        assert_eq!(git.base_branch.as_deref(), Some("main"));
        // The shipped task workflow names branches from a full template, not
        // a prefix; `branch_prefix` is unset (the two are mutually exclusive).
        assert_eq!(git.branch.as_deref(), Some("{{github_user}}/{{id}}"));
        assert_eq!(git.branch_prefix, None);

        // Uncommenting the additive blocks (initial_status, zen) must not
        // collide with the already-active transitions/git.
        let wf = Workflow::from_yaml_str(&uncomment(&yaml))
            .expect("uncommented task workflow parses without duplicate keys");
        assert_eq!(wf.initial_status.as_deref(), Some("backlog"));
        assert_eq!(wf.default_estimate, Some(std::time::Duration::from_secs(2 * 60 * 60)));
        assert!(wf.zen.is_some());
    }

    #[test]
    fn subtask_workflow_yaml_opens_no_pr_and_targets_parent_branch() {
        let yaml = subtask_workflow_yaml().unwrap();
        let wf = Workflow::from_yaml_str(&yaml).expect("decorated subtask workflow parses");
        assert_eq!(wf.name, "subtask");
        let transitions = wf.transitions.as_ref().expect("transitions are active");
        // A subtask never opens a PR — no open_pr anywhere (push_branch alone
        // only pushes the branch to origin, it opens no PR).
        assert!(transitions
            .iter()
            .all(|t| !t.actions.contains(&TransitionAction::OpenPr)));
        // in-progress -> done pushes first, then squash-merges — no eager
        // delete_branch on the done edge.
        let done = transitions
            .iter()
            .find(|t| t.from == "in-progress" && t.to == "done")
            .expect("in-progress -> done edge");
        assert_eq!(
            done.actions,
            vec![TransitionAction::PushBranch, TransitionAction::Merge]
        );
        let git = wf.git.as_ref().expect("git block is active");
        assert_eq!(git.base_branch.as_deref(), Some("task/{{task}}"));
        // Names branches from a full template (`subtask/<id>`, no github_user),
        // not a prefix; `branch_prefix` is unset (the two are mutually
        // exclusive).
        assert_eq!(git.branch.as_deref(), Some("subtask/{{id}}"));
        assert_eq!(git.branch_prefix, None);

        // Uncomment round-trip still valid.
        Workflow::from_yaml_str(&uncomment(&yaml))
            .expect("uncommented subtask workflow parses without duplicate keys");
    }

    #[test]
    fn research_workflow_yaml_hands_off_a_result_with_or_without_the_key() {
        let yaml = research_workflow_yaml().unwrap();
        let wf = Workflow::from_yaml_str(&yaml).expect("decorated research workflow parses");
        assert_eq!(wf.name, "research");
        assert_eq!(wf.produces, Some(crate::Produces::Result));
        assert!(wf.produces_no_branch());
        let edges = wf.transitions.as_ref().expect("transitions are active");
        assert!(edges.iter().all(|t| t.actions.is_empty() && t.run.is_empty()), "{edges:?}");

        // A Shelbi from before `produces:` ignores the key. Without it the file
        // reads the same: no branch, and a declared flow, so its handoff isn't
        // refused for having no commits.
        let before = yaml.replace("produces: result\n", "");
        assert_ne!(before, yaml, "{yaml}");
        let old = Workflow::from_yaml_str(&before).expect("parses without the key");
        assert_eq!(old.produces, None);
        assert!(old.produces_no_branch());
        assert!(!old.uses_implicit_flow());
        assert!(!old.fires_merge_bar("review"));

        let on = Workflow::from_yaml_str(&uncomment(&yaml))
            .expect("uncommented research workflow parses without duplicate keys");
        assert_eq!(on.initial_status.as_deref(), Some("backlog"));
        assert_eq!(on.default_estimate, Some(std::time::Duration::from_secs(2 * 60 * 60)));
    }

    #[test]
    fn decorated_statuses_parses_and_uncomments_cleanly() {
        let yaml = default_statuses_yaml().unwrap();
        assert!(yaml.contains("https://shelbi.dev/docs/configuration/statuses"));
        // As written: exactly the canonical six.
        let st = ProjectStatuses::from_yaml_str(&yaml).expect("decorated statuses parse");
        assert_eq!(st, default_project_statuses());

        // Uncommented: the custom-status example is appended and still valid.
        let st = ProjectStatuses::from_yaml_str(&uncomment(&yaml))
            .expect("custom-status example parses when uncommented");
        assert!(st.get("qa").is_some());
        assert!(st.get("blocked").is_some());
    }

    #[test]
    fn config_yaml_scaffold_parses_as_user_config_shape() {
        // The global config is owned by shelbi-state; here we only assert the
        // scaffold is valid YAML carrying the documented keymap key, plus the
        // docs pointer. shelbi-state's own test round-trips it through
        // UserConfig.
        assert!(CONFIG_YAML.contains("https://shelbi.dev/docs/configuration/global"));
        let v: yaml_serde::Value = yaml_serde::from_str(CONFIG_YAML).expect("config.yaml parses");
        let zen = v
            .get("keymap")
            .and_then(|k| k.get("zen_toggle"))
            .and_then(|z| z.as_str());
        assert_eq!(zen, Some("alt-z"));
        // The new-install look is seeded as explicit values.
        assert!(v.get("theme").is_none(), "no legacy shared theme");
        for client in ["tui", "desktop"] {
            let block = v.get(client).unwrap_or_else(|| panic!("{client} block"));
            assert_eq!(block.get("appearance").and_then(|t| t.as_str()), Some("dark"), "{client}");
            assert!(block.get("theme").is_none(), "{client}: the theme takes its default");
        }
        let desktop = v.get("desktop").expect("desktop block");
        assert_eq!(desktop.get("contrast").and_then(|c| c.as_u64()), Some(50));
        assert_eq!(desktop.get("window_opacity").and_then(|o| o.as_u64()), Some(85));
        assert_eq!(desktop.get("window_blur").and_then(|b| b.as_u64()), Some(30));
    }
}
