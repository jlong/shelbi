//! Settings ▸ Issues' Board rules through the shell's real key path
//! (`Plans/tracker-matching-rules.md` §4.4): the list under a GitHub
//! connection, the rule editor adding a rule, and the list's own move,
//! switch and delete, each written to the project's YAML by the hub's own
//! save. Counts and the pickers' values come from the shared fixture (no
//! `gh`).

use std::sync::{Arc, Mutex};

use super::*;
use settings::issues::board_rules::{Col, Stop};
use settings::issues::Item;
use shelbi_app::settings::board_rules::{fixture, RulesReply, RulesRequest};
use shelbi_app::settings::tracker::TrackerService;
use shelbi_core::matching::Field;

/// The project's rules as written: name and whether each is on.
fn names() -> Vec<(String, bool)> {
    let p = shelbi_state::load_project("proj").unwrap();
    p.issue_tracker.github.unwrap().rules.iter().map(|r| (r.name.clone(), r.enabled)).collect()
}

fn yaml() -> String {
    std::fs::read_to_string(shelbi_state::projects_dir().unwrap().join("proj.yaml")).unwrap()
}

/// The shell on Settings ▸ Issues for a GitHub project with two rules (one a
/// commented include rule, one exclude), its rules saved for real and
/// counted over the fixture's issues; the keys in the page.
fn rules_state() -> ShellState {
    rules_state_on(
        "issue_tracker:\n  backend: github\n  github:\n    repo: jlong/shelbi\n    rules:\n      \
         # Mine, always.\n      - name: Mine\n        match: { assignee: me }\n      - name: Private\n        \
         exclude: true\n        match: { label: private }\n",
    )
}

/// [`rules_state`] on the `issue_tracker:` block given.
fn rules_state_on(tracker: &str) -> ShellState {
    let file = shelbi_state::projects_dir().unwrap().join("proj.yaml");
    let text = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, format!("{text}{tracker}")).unwrap();
    let mut st = test_state_with(Arc::new(RecordingLifecycle::default()));
    st.workflows_reader = Arc::new(shelbi_app::settings::workflows::load);
    let base = recording_tracker(Arc::new(Mutex::new(Vec::new())));
    st.tracker_service = Arc::new(move |project: &str| {
        let service = base(project);
        let project = project.to_string();
        TrackerService {
            rules: Arc::new(move |req| match req {
                // No `touched` rule: its names would be checked against GitHub.
                RulesRequest::Save { rules, .. } => {
                    RulesReply::Saved(shelbi_orchestrator::board_rules_settings::save(&project, &rules, None))
                }
                other => fixture::answer(other),
            }),
            ..service
        }
    });
    st.dispatch_effect(Effect::OpenSettings);
    // Issues has no number: Agents' (9), then one down.
    type_key(&mut st, '9');
    press(&mut st, KeyCode::Down);
    press(&mut st, KeyCode::Enter);
    settle_agents(&mut st, "the rules load and are counted", |st| {
        st.settings.issues().board_shown() && st.settings.issues().board().list().total_line().is_some()
    });
    press(&mut st, KeyCode::Tab);
    st
}

/// Wait for the list's save to land (and the page to read the project again).
fn settle_save(st: &mut ShellState, what: &str) {
    settle_agents(st, what, |st| {
        let board = st.settings.issues().board();
        !board.list().saving() && board.editor().is_none()
    });
}

/// Move the open editor's cursor onto `stop`.
fn editor_to(st: &mut ShellState, stop: Stop) {
    for _ in 0..40 {
        let ed = st.settings.issues().board().editor().expect("the editor is open");
        let at = ed.stops().iter().position(|s| *s == stop).unwrap_or_else(|| panic!("{stop:?} isn't a stop"));
        match at.cmp(&ed.cursor()) {
            std::cmp::Ordering::Equal => return,
            std::cmp::Ordering::Greater => press(st, KeyCode::Down),
            std::cmp::Ordering::Less => press(st, KeyCode::Up),
        }
    }
    panic!("the editor's cursor never reached {stop:?}");
}

#[test]
fn the_issues_page_adds_reorders_turns_off_and_deletes_board_rules() {
    let home = agents_home("board-rules");
    let mut st = rules_state();

    // The list: one row a rule, the exclude rule marked, the counts in,
    // between the connection and the agent rules.
    let text = capture_screen(&mut st, "settings-board-rules");
    for want in ["Board rules", "issues on the board", "[x] Mine", "[x] Private", "Exclude", "[ Add rule ]", "D delete"] {
        assert!(text.contains(want), "{want:?} on the page:\n{text}");
    }
    let (board, agent) = (text.find("Board rules").unwrap(), text.find("Require review before work starts").unwrap());
    assert!(board < agent, "Board rules sit above the agent rules:\n{text}");
    let items = st.settings.issues().items();
    assert!(items.contains(&Item::Rule(0)) && items.contains(&Item::Rule(1)) && !items.contains(&Item::Rule(2)));

    // Add: `a` opens the editor; the name typed, a Label condition with
    // `bug` picked from the repository's labels, Save.
    cursor_to(&mut st, Item::Rule(0));
    type_key(&mut st, 'a');
    let ed = st.settings.issues().board().editor().expect("the editor opens");
    assert_eq!(ed.current(), Some(Stop::Name));
    press(&mut st, KeyCode::Enter);
    st.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL)));
    for c in "Bugs".chars() {
        type_key(&mut st, c);
    }
    press(&mut st, KeyCode::Enter);
    assert_eq!(st.settings.issues().board().editor().unwrap().builder().draft().name, "Bugs");
    settle_agents(&mut st, "the pickers' values load", |st| {
        st.settings.issues().board().editor().is_some_and(|e| e.builder().choices().loaded().is_some())
    });
    type_key(&mut st, 'n');
    let ed = st.settings.issues().board().editor().unwrap();
    let Some(Stop::Row(path)) = ed.current() else { panic!("n puts the cursor on the new row: {:?}", ed.current()) };
    assert_eq!(ed.builder().draft().row(path).unwrap().field, Field::Label);
    press(&mut st, KeyCode::Right);
    press(&mut st, KeyCode::Right);
    assert_eq!(st.settings.issues().board().editor().unwrap().col(), Col::Values);
    press(&mut st, KeyCode::Enter);
    for c in "bug".chars() {
        type_key(&mut st, c);
    }
    let text = capture_screen(&mut st, "settings-board-rule-picker");
    assert!(text.contains("/ bug") && text.contains("▸ ● bug"), "the picker lists the labels, filtered:\n{text}");
    press(&mut st, KeyCode::Enter);
    let ed = st.settings.issues().board().editor().unwrap();
    assert_eq!(ed.builder().draft().row(path).unwrap().values, [shelbi_core::matching::Value::name("bug")]);
    settle_agents(&mut st, "the preview lands", |st| {
        st.settings.issues().board().editor().is_some_and(|e| e.builder().preview_lines().is_some())
    });
    let text = capture_screen(&mut st, "settings-board-rule-editor");
    for want in ["New rule ── Bugs", "Match     all of these", "Label", "has any of", "bug", "This rule matches", "[ Save ]"] {
        assert!(text.contains(want), "{want:?} in the editor:\n{text}");
    }
    type_key(&mut st, 's');
    settle_save(&mut st, "the new rule is written");
    assert_eq!(names(), [("Mine".into(), true), ("Private".into(), true), ("Bugs".into(), true)]);
    let text = yaml();
    assert!(text.contains("# Mine, always.") && text.contains("name: Bugs") && text.contains("bug"), "{text}");

    // Reorder: `K` moves Bugs above Private; the cursor follows it.
    settle_agents(&mut st, "the page reads the new rule", |st| st.settings.issues().items().contains(&Item::Rule(2)));
    cursor_to(&mut st, Item::Rule(2));
    type_key(&mut st, 'K');
    settle_save(&mut st, "the move is written");
    assert_eq!(names(), [("Mine".into(), true), ("Bugs".into(), true), ("Private".into(), true)]);
    let p = st.settings.issues();
    assert_eq!(p.items()[p.cursor()], Item::Rule(1), "the cursor follows the rule");

    // Disable: space on Mine.
    cursor_to(&mut st, Item::Rule(0));
    type_key(&mut st, ' ');
    settle_save(&mut st, "the switch is written");
    assert_eq!(names(), [("Mine".into(), false), ("Bugs".into(), true), ("Private".into(), true)]);
    assert!(yaml().contains("enabled: false"), "{}", yaml());
    let text = capture_screen(&mut st, "settings-board-rules-off");
    assert!(text.contains("[ ] Mine"), "{text}");

    // Delete: `D` on Private asks first; Esc keeps it, Enter deletes it.
    cursor_to(&mut st, Item::Rule(2));
    type_key(&mut st, 'D');
    assert_eq!(st.settings.issues().board().confirming(), Some(2));
    let text = capture_screen(&mut st, "settings-board-rule-delete");
    assert!(text.contains("Delete Private?") && text.contains("[ Delete rule ]"), "{text}");
    press(&mut st, KeyCode::Esc);
    assert_eq!(st.settings.issues().board().confirming(), None);
    assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Issues, "Esc closed the confirm, not Settings");
    type_key(&mut st, 'D');
    press(&mut st, KeyCode::Enter);
    settle_save(&mut st, "the delete is written");
    assert_eq!(names(), [("Mine".into(), false), ("Bugs".into(), true)]);
    settle_agents(&mut st, "the page reads the list again", |st| !st.settings.issues().items().contains(&Item::Rule(2)));
    drop(home);
}

#[test]
fn the_rule_editor_edits_a_rule_and_esc_leaves_it_as_it_was() {
    let home = agents_home("board-rule-editor");
    let mut st = rules_state();

    // Enter on Mine opens it; Kind flips it to an exclude rule (whose
    // editor offers no attributes), then Esc drops the draft.
    cursor_to(&mut st, Item::Rule(0));
    press(&mut st, KeyCode::Enter);
    let ed = st.settings.issues().board().editor().expect("Enter edits the rule");
    assert_eq!(ed.builder().title(), "Edit rule");
    assert!(ed.stops().contains(&Stop::Workflow));
    editor_to(&mut st, Stop::Kind);
    press(&mut st, KeyCode::Right);
    let ed = st.settings.issues().board().editor().unwrap();
    assert!(ed.builder().draft().exclude && !ed.stops().contains(&Stop::Workflow));
    press(&mut st, KeyCode::Esc);
    assert!(st.settings.issues().board().editor().is_none());
    assert_eq!(st.settings.page(), shelbi_app::settings::SettingsPage::Issues, "Esc closed the editor, not Settings");
    assert_eq!(names(), [("Mine".into(), true), ("Private".into(), true)], "nothing written");

    // Again: a group of two, its join flipped, the workflow picked, saved.
    press(&mut st, KeyCode::Enter);
    settle_agents(&mut st, "the pickers' values load", |st| {
        st.settings.issues().board().editor().is_some_and(|e| e.builder().choices().loaded().is_some())
    });
    editor_to(&mut st, Stop::Grant);
    press(&mut st, KeyCode::Enter);
    assert!(std::mem::take(&mut st.pending_github_projects_grant));
    editor_to(&mut st, Stop::CheckAgain);
    press(&mut st, KeyCode::Enter);
    settle_agents(&mut st, "GitHub Projects access is checked again", |st| {
        st.settings.issues().board().editor().is_some_and(|e| e.builder().choices().loaded().is_some())
    });
    type_key(&mut st, 'g');
    type_key(&mut st, 'n');
    let ed = st.settings.issues().board().editor().unwrap();
    assert_eq!(ed.current(), Some(Stop::Row(shelbi_app::settings::board_rules::draft::RowPath::in_group(1, 1))));
    // The second row's field: Assignee, picked by typing.
    press(&mut st, KeyCode::Enter);
    for c in "assig".chars() {
        type_key(&mut st, c);
    }
    press(&mut st, KeyCode::Enter);
    // Its value: Me.
    press(&mut st, KeyCode::Right);
    press(&mut st, KeyCode::Right);
    press(&mut st, KeyCode::Enter);
    press(&mut st, KeyCode::Enter);
    // The first row's: a label.
    press(&mut st, KeyCode::Up);
    press(&mut st, KeyCode::Enter);
    for c in "triage".chars() {
        type_key(&mut st, c);
    }
    press(&mut st, KeyCode::Enter);
    editor_to(&mut st, Stop::Group(1));
    type_key(&mut st, ' ');
    editor_to(&mut st, Stop::Workflow);
    press(&mut st, KeyCode::Enter);
    for c in "bugfix".chars() {
        type_key(&mut st, c);
    }
    press(&mut st, KeyCode::Enter);
    let ed = st.settings.issues().board().editor().unwrap();
    assert_eq!(ed.builder().draft().workflow.as_deref(), Some("bugfix"));
    let text = capture_screen(&mut st, "settings-board-rule-group");
    assert!(text.contains("All of these"), "the group's join flipped from any to all:\n{text}");
    editor_to(&mut st, Stop::Save);
    press(&mut st, KeyCode::Enter);
    settle_save(&mut st, "the rule is written");
    let p = shelbi_state::load_project("proj").unwrap();
    let mine = p.issue_tracker.github.unwrap().rules.into_iter().next().unwrap();
    assert_eq!(mine.workflow.as_deref(), Some("bugfix"));
    let text = yaml();
    assert!(text.contains("needs-triage") && text.contains("workflow: bugfix"), "{text}");
    drop(home);
}

#[test]
fn the_older_linear_filters_show_as_a_rule_that_the_first_edit_saves() {
    let home = agents_home("board-rules-older");
    let filters = "  linear:\n    team: ENG\n    label: shelbi\n    assignee: me\n";
    let mut st = rules_state_on(&format!("issue_tracker:\n  backend: linear\n{filters}"));
    let text = capture_screen(&mut st, "settings-board-rules-older");
    for want in ["filters from before board rules", "Shelbi 0.17 and", "[x] Linear filters"] {
        assert!(text.contains(want), "{want:?} on the page:\n{text}");
    }
    assert!(yaml().contains(filters), "opening the page writes nothing:\n{}", yaml());

    cursor_to(&mut st, Item::Rule(0));
    type_key(&mut st, ' ');
    settle_save(&mut st, "the rule is off");
    let linear = || shelbi_state::load_project("proj").unwrap().issue_tracker.linear.unwrap();
    assert!(!linear().has_legacy_filters(), "{}", yaml());
    assert_eq!(linear().rules.iter().map(|r| (r.name.as_str(), r.enabled)).collect::<Vec<_>>(), [("Linear filters", false)]);
    settle_agents(&mut st, "the page reads the project again", |st| {
        st.settings.issues().board().list().older_filters_note().is_none()
    });
    let text = capture_screen(&mut st, "settings-board-rules-older-saved");
    assert!(!text.contains("filters from before board rules") && text.contains("now saved as board rules"), "{text}");
    drop(home);
}
