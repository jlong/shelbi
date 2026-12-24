//! The review-workspace gate: Shelbi's defaults used to make Zen leave every
//! handoff for a person in a project with a review workspace, so nothing merged
//! there. Under Zen the orchestrator now does the human's part of the workflow,
//! review workspace or not, and holds an issue only when the user asked to
//! review it themselves.
//!
//! `zenmode.md` and the orchestrator's `instructions.md` are prose the project
//! owns, so a copy that still carries the gate is a
//! [`Classification::NeedsJudgment`] finding: the orchestrator edits its own
//! copy and keeps the customizations.

use super::{finding, Classification, InventoryEntry, Location, UpgradeFinding};

/// Code for orchestrator instructions that still carry the shipped gate.
pub(super) const ORCH_CODE: &str = "ORCH_ZEN_REVIEW_WORKSPACE_GATE";

/// Code for a `zenmode.md` that still carries the shipped gate.
pub(super) const ZEN_CODE: &str = "ZEN_REVIEW_WORKSPACE_GATE";

/// Phrases of the shipped gate, as [`flat`] writes them: every place either
/// file stated it. `<issue>` stands for `issue`, or `task` before the rename.
/// The bare words "review-workspace gate" aren't one, because a copy can name
/// the gate to say it doesn't have it.
const GATE_PHRASES: &[&str] = &[
    // zenmode.md, and the merge conditions older instructions inlined.
    "first, the review-workspace gate.",
    "do not run the merge-conditions flow on it, and do not merge it",
    "zen never auto-merges a review-routed <issue>",
    "only when the project has no review workspace does handoff mean",
    "and zen is on (and the project has no review workspaces)",
    // The orchestrator instructions, in the order they appear.
    "(the review-workspace gate still applies)",
    "never auto-merge a review-routed <issue> under zen",
    "never auto-merge one under zen",
    "you must not merge it yourself under zen",
    "applying the same review-workspace gate first",
    "skip review-workspace-routed <issue>s",
    "your only job is to not auto-merge it under zen",
    "for auto-merging a handoff <issue> with no review workspace",
    "apply the review-workspace gate first",
];

/// Ways a copy says the orchestrator owns review-routed handoffs. A project
/// that overrode the gate in its own words, without taking out the shipped
/// text, already has the behavior, so any of these keeps the finding away.
/// None may appear in a file that shipped with the gate, or in a section an
/// auto-heal adds to an old copy, or that copy would never be flagged.
const OWNERSHIP_PHRASES: &[&str] = &[
    "own every handoff",
    "owns every handoff",
    "own each handoff",
    "owns each handoff",
    "own all handoffs",
    "owns all handoffs",
    "review workspaces included",
    "including review-workspace",
    "including review-routed",
    "including review workspaces",
    "with or without a review workspace",
    "review workspace or not",
    "even when the project declares a review workspace",
    "even when the project has a review workspace",
    "even when there is a review workspace",
    "even with a review workspace",
    "whether or not the project has a review workspace",
    "regardless of whether a review workspace",
    "delegated human reviewer",
    "acts as the human reviewer",
    "human parts of the workflow",
    "human's part of the workflow",
    "gate above does not apply while zen",
    "gate does not apply while zen",
    "gate doesn't apply while zen",
    "gate does not apply under zen",
    "gate doesn't apply under zen",
];

/// Prose on one line: lowercase, emphasis and code marks dropped, whitespace
/// collapsed, so a phrase matches however a copy wraps or marks it.
fn flat(text: &str) -> String {
    let plain = text.replace(['*', '`'], "").replace('\u{2019}', "'").to_lowercase();
    plain.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first of [`GATE_PHRASES`] in `flat`, spelled the way it has it.
fn gate_phrase(flat: &str) -> Option<String> {
    GATE_PHRASES
        .iter()
        .flat_map(|phrase| ["issue", "task"].map(|word| phrase.replace("<issue>", word)))
        .find(|phrase| flat.contains(phrase))
}

/// The line `text` first states the shipped gate on. `None` when it doesn't, or
/// when it says somewhere that the orchestrator owns review-routed handoffs.
fn shipped_gate(text: &str) -> Option<Location> {
    let whole = flat(text);
    gate_phrase(&whole)?;
    if OWNERSHIP_PHRASES.iter().any(|phrase| whole.contains(phrase)) {
        return None;
    }
    // A phrase wraps over a few lines at most: take the first few lines that
    // hold one, then the last line it can start on.
    let lines: Vec<&str> = text.lines().collect();
    let from = |at: usize| flat(&lines[at..lines.len().min(at + 4)].join("\n"));
    let (mut at, phrase) = (0..lines.len())
        .find_map(|at| gate_phrase(&from(at)).map(|phrase| (at, phrase)))
        .unwrap_or_default();
    while at + 1 < lines.len() && from(at + 1).contains(&phrase) {
        at += 1;
    }
    Some(Location { line: at + 1, column: 1 })
}

/// Flag a `zenmode.md` that still leaves every review-routed issue for a
/// person. The gate also contradicts the file's own first line.
pub(super) fn sniff_zenmode(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Some(location) = shipped_gate(text) else {
        return;
    };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ZEN_CODE,
        "the merge conditions carry the review-workspace gate, which makes Zen leave every \
         handoff for a person when the project has a review workspace; under Zen the \
         orchestrator does the human's part of the workflow, review workspace or not",
        "In `## Merge conditions`, replace the paragraph that starts \"First, the \
         review-workspace gate\" with the shipped default's two: under Zen (on or paused) you own \
         every handoff, review workspaces included, and run the flow on it whether or not the \
         project has a review workspace, never waiting for one to load the issue; and hold an \
         issue for the user only when they asked to review that one themselves, and say so. In \
         the paragraph after it, drop the condition that the project has no review workspaces. In \
         `## Issues that hand off a result`, drop the words saying the gate doesn't apply. In \
         the opening, say `paused` covers handoffs with or without a review workspace, and add \
         \"review workspaces included\" to the summary on the first line. Leave the danger-path, \
         check, conflict, size and result limits as they are. If the project means to keep the \
         gate, ask the user first. Fix the orchestrator's `instructions.md` too. Mirror the \
         shipped default `zenmode.md`.",
        location,
    ));
}

/// Flag orchestrator instructions that still carry the gate. Every rule that
/// reacts to a handoff repeats it, so a copy whose `zenmode.md` was fixed still
/// holds review-routed issues.
pub(super) fn sniff_orchestrator(entry: &InventoryEntry, text: &str, out: &mut Vec<UpgradeFinding>) {
    let Some(location) = shipped_gate(text) else {
        return;
    };
    out.push(finding(
        entry,
        Classification::NeedsJudgment,
        ORCH_CODE,
        "orchestrator instructions still carry the review-workspace gate, which makes Zen leave \
         every handoff for a person when the project has a review workspace; under Zen the \
         orchestrator does the human's part of the workflow, review workspace or not",
        "Take the gate out everywhere it appears (a copy may lack some of these). (1) \
         `## Projects without Git or GitHub`, the \"No remote\" paragraph: drop \"(the \
         review-workspace gate still applies)\". (2) `## Review workspaces`: replace the \"one \
         hard rule\" against merging with who resolves the issue (the human while Zen is off, \
         you under Zen), and say the slot frees when either does. (3) The `to_category=handoff` \
         ready-marker rule, step 2: while Zen is off leave the issue for the human; under Zen run the \
         merge-conditions flow at once, without waiting for a review slot. (4) The result \
         paragraph after it: drop the words saying the gate doesn't apply. (5) The `ci pr=` rule: \
         while Zen is off only note the result; under Zen merge or bounce, on a review workspace or \
         not. (6) The heartbeat's \"Reconcile in-review CI\" step: cover every `handoff` issue \
         with an open PR, and leave it for the human only while Zen is off. (7) The \"Workspace hands \
         off\" request rule: drop \"your only job is to not auto-merge it\". (8) \"`zenmode.md` \
         is the source of truth\": drop \"with no review workspace\" from the auto-merge \
         thresholds. (9) `### Reaction rules under Zen`: replace \"apply the review-workspace \
         gate first\" with running the flow whether or not the project has a review workspace. \
         (10) An inlined `### Merge conditions` section, in an older copy: drop its gate \
         paragraph. Everywhere, the only review-related exception is an issue the user explicitly \
         asked to review themselves: hold it in `handoff` and say so. If the project means to \
         keep the gate, ask the user first. Fix `zenmode.md` too. Mirror the shipped default \
         template.",
        location,
    ));
}

#[cfg(test)]
mod tests {
    use super::super::{append_project_kinds_section, needs_judgment_rationale, sniff_entry};
    use super::*;
    use crate::commands::config_surfaces::SurfaceFormat;

    const ORCH_ID: &str = "project.demo.agent.orchestrator.instructions";
    const ZEN_ID: &str = "project.demo.zenmode";

    /// The gate as `zenmode.md` shipped it.
    const OLD_ZENMODE: &str = "\
# Zen Mode policy

Run `shelbi zen probe`.

## Merge conditions

**First, the review-workspace gate.** If the project declares review
workspaces, an issue reaching `handoff` is destined for a **human** to inspect on
a running server, that's the entire point of the review workspace. So do
**not** run the merge-conditions flow on it, and do **not** merge it: leave it
in the review status for the human to load from the sidebar and resolve (there
is no `shelbi review` command for you to run). The human accepts by moving it
to `done` (which is when it merges per existing rules) or bounces it back to
`ready`. Zen never auto-merges a review-routed issue out from under the human.
Only when the project has **no** review workspace does `handoff` mean \"ready to
auto-merge\", the case the rest of this section covers.

When an issue that produces changes enters `handoff` and Zen is on (and the
project has no review workspaces), run `shelbi zen probe <task-id>`.
";

    /// Every rule of the orchestrator instructions that stated the gate, as
    /// shipped.
    const OLD_ORCHESTRATOR_RULES: &[&str] = &[
        "Under Zen, an issue that passes the probe and your review goes straight to\n\
         `done`, where its workflow merges it with git (the review-workspace gate still\n\
         applies).\n",
        "human loads *pending-load* issues from the sidebar as slots free. Your one hard\n\
         rule here: never auto-merge a review-routed issue under Zen — a review workspace\n\
         is the human path by definition (see the review-workspace gate in `## Zen\n\
         Mode`).\n",
        "     running app — there is **no `shelbi review` command** for you to run, and\n     \
         you must not merge it yourself under Zen (the review-workspace gate in\n     \
         `## Zen Mode`).\n",
        "  → CI reached a terminal verdict for an in-review PR. React the same way you\n  \
         would to that issue's review marker, applying the **same review-workspace\n  \
         gate** first: if the project declares review workspaces the issue is\n  \
         human-bound — do not merge it on a green CI\n",
        "     equivalent single sample) and apply the `ci` reaction rule's merge/bounce.\n     \
         Skip review-workspace-routed issues — those are the human's to merge.\n",
        "  sidebar (there's no `shelbi review` command) and inspects it; your only job is\n  \
         to not auto-merge it under Zen. Don't wait for the human to finish before\n",
        "  thresholds for auto-merging a `handoff` issue with no review workspace (the\n  \
         `review -> done` transition owns the merge).\n",
        "  other issue, apply the review-workspace gate first — if the project has review\n  \
         workspaces, this issue is human-bound, so do **not** merge it\n",
    ];

    fn sniff(id: &str, text: &str) -> Vec<UpgradeFinding> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("copy.md");
        std::fs::write(&path, text).unwrap();
        let entry = InventoryEntry {
            logical_id: id.to_string(),
            scope: "project:demo".to_string(),
            canonical_path: path.clone(),
            candidate_path: path,
            format: SurfaceFormat::Markdown,
            exists: true,
            lifecycle_owned: false,
        };
        // Through the real pass, so an unwired sniffer fails too.
        let mut out = Vec::new();
        sniff_entry(&entry, &mut out);
        out.retain(|f| f.code == ORCH_CODE || f.code == ZEN_CODE);
        out
    }

    /// `text` before issues were renamed from tasks.
    fn task_wording(text: &str) -> String {
        text.replace("issue", "task")
    }

    #[test]
    fn an_old_zenmode_is_needs_judgment() {
        for text in [OLD_ZENMODE.to_string(), task_wording(OLD_ZENMODE)] {
            let found = sniff(ZEN_ID, &text);
            assert_eq!(found.len(), 1, "{text}");
            assert_eq!(found[0].code, ZEN_CODE);
            assert_eq!(found[0].classification, Classification::NeedsJudgment);
            assert_eq!(found[0].location.line, 7, "it points at the gate's first line");
            assert_eq!(found[0].rationale, needs_judgment_rationale(ZEN_CODE));
            assert_ne!(found[0].rationale, needs_judgment_rationale("NO_SUCH_CODE"));
            for place in ["## Merge conditions", "## Issues that hand off a result", "`paused`", "first line"] {
                assert!(found[0].proposed_fix.contains(place), "the fix doesn't name {place:?}");
            }
        }
    }

    /// Each rule fires alone: a copy where only some were fixed is still flagged.
    #[test]
    fn every_old_orchestrator_rule_is_needs_judgment() {
        for rule in OLD_ORCHESTRATOR_RULES {
            for text in [rule.to_string(), task_wording(rule)] {
                let found = sniff(ORCH_ID, &format!("# Orchestrator\n\n{text}"));
                assert_eq!(found.len(), 1, "{text}");
                assert_eq!(found[0].code, ORCH_CODE);
                assert_eq!(found[0].classification, Classification::NeedsJudgment);
                assert!(found[0].location.line >= 3, "{:?}", found[0].location);
                assert_ne!(found[0].rationale, needs_judgment_rationale("NO_SUCH_CODE"));
            }
        }
        // Older instructions inlined the merge conditions, gate and all.
        assert_eq!(sniff(ORCH_ID, OLD_ZENMODE).len(), 1);

        let fix = &sniff(ORCH_ID, OLD_ORCHESTRATOR_RULES[0])[0].proposed_fix;
        for place in [
            "## Projects without Git or GitHub",
            "## Review workspaces",
            "`to_category=handoff`",
            "result paragraph",
            "`ci pr=` rule",
            "Reconcile in-review CI",
            "Workspace hands off",
            "source of truth",
            "### Reaction rules under Zen",
            "### Merge conditions",
        ] {
            assert!(fix.contains(place), "the fix doesn't name {place:?}");
        }
    }

    /// The section an auto-heal appends to an old copy must not read as the
    /// project owning review-routed handoffs, which would hide the gate.
    #[test]
    fn an_auto_healed_old_copy_is_still_flagged() {
        let old = format!("# Orchestrator\n\n- `to_category=handoff`\n\n{}", OLD_ORCHESTRATOR_RULES[1]);
        let healed = append_project_kinds_section(&old);
        assert_ne!(healed, old);
        assert_eq!(sniff(ORCH_ID, &healed).len(), 1);
    }

    #[test]
    fn the_shipped_defaults_are_clean() {
        for (id, text) in [
            (ORCH_ID, shelbi_state::DEFAULT_ORCHESTRATOR_INSTRUCTIONS),
            (ZEN_ID, shelbi_state::DEFAULT_ZENMODE),
        ] {
            assert!(sniff(id, text).is_empty(), "{id}");
            // On its own merits, not because it also claims ownership.
            assert_eq!(gate_phrase(&flat(text)), None, "{id} states the gate");
        }
    }

    #[test]
    fn a_copy_that_already_owns_review_routed_handoffs_is_clean() {
        let own_words = [
            // Took the gate out and wrote its own rule.
            "**Website and doc issues are Zen-merged too.** Issues on the `site` workflow still\n\
             load onto the review workspace (so the user can look), but don't wait for the user.\n",
            "There is no review-workspace gate here: review-routed issues are yours to merge.\n",
            "With Zen off, review-routed issues are human-bound. With Zen on, merge them yourself.\n",
        ];
        for text in own_words {
            assert!(sniff(ZEN_ID, text).is_empty(), "{text}");
            assert!(sniff(ORCH_ID, text).is_empty(), "{text}");
        }
        // Kept the shipped text and overrode it.
        let overrides = [
            "**Under Zen, you own every handoff — review workspaces included.**\n",
            "**First, the self-review gate.** In Zen Mode the orchestrator acts as the human\n\
             reviewer for ordinary review-routed tasks, even when the project declares a\n\
             review workspace.\n",
            "- **In Zen, the orchestrator is the delegated human reviewer for ordinary\n  \
             handoffs.** The generic review-workspace gate above does not apply while Zen\n  is on.\n",
            "It is your job to do the human parts of the workflow even when there is a review\n\
             workspace.\n",
        ];
        for text in overrides {
            assert!(sniff(ZEN_ID, &format!("{OLD_ZENMODE}\n{text}")).is_empty(), "{text}");
            let orchestrator = format!("{}\n{text}", OLD_ORCHESTRATOR_RULES.concat());
            assert!(sniff(ORCH_ID, &orchestrator).is_empty(), "{text}");
        }
    }
}
