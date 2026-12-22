use std::cell::RefCell;

use shelbi_core::{task_workflow, StatusCategory, Workflow};

use super::*;
use crate::exec::Mutation;

/// A workflow `name` with `statuses` (`(id, category)`), starting in
/// `initial` when given (else its first status).
fn workflow(name: &str, statuses: &[(&str, StatusCategory)], initial: Option<&str>) -> Workflow {
    let mut wf = task_workflow();
    let template = wf.statuses[0].clone();
    wf.name = name.to_string();
    wf.statuses = statuses
        .iter()
        .map(|(id, category)| {
            let mut s = template.clone();
            s.id = id.to_string();
            s.name = title_case(id);
            s.category = *category;
            s
        })
        .collect();
    wf.initial_status = initial.map(str::to_string);
    wf.transitions = None;
    wf
}

/// `task` (backlog, todo, in-progress, review, done), `research` (idea,
/// todo, done; starts in idea) and `triage` (todo, review; starts in
/// review). The project's default is `task`.
fn workflows() -> Vec<Workflow> {
    vec![
        workflow(
            "task",
            &[
                ("backlog", StatusCategory::Backlog),
                ("todo", StatusCategory::Ready),
                ("in-progress", StatusCategory::Active),
                ("review", StatusCategory::Handoff),
                ("done", StatusCategory::Done),
            ],
            None,
        ),
        workflow(
            "research",
            &[
                ("idea", StatusCategory::Backlog),
                ("todo", StatusCategory::Ready),
                ("done", StatusCategory::Done),
            ],
            Some("idea"),
        ),
        workflow(
            "triage",
            &[("todo", StatusCategory::Ready), ("review", StatusCategory::Handoff)],
            Some("review"),
        ),
    ]
}

fn form() -> NewTaskForm {
    NewTaskForm::new(&workflows(), "task")
}

fn created(action: Action) -> CreateRequest {
    match action {
        Action::Create(req) => req,
        other => panic!("expected a create, got {other:?}"),
    }
}

#[test]
fn a_new_draft_defaults_to_the_project_workflow_its_initial_status_and_the_end() {
    let f = form();
    assert_eq!(f.workflow().name, "task");
    assert_eq!(f.status().id, "backlog");
    assert_eq!(f.position(), Position::End);
    assert!(!f.write_up(), "the switch starts off");
    assert_eq!(f.focus(), Field::Title);

    // The project's default isn't always the first workflow, and a declared
    // initial status wins over the first.
    let f = NewTaskForm::new(&workflows(), "research");
    assert_eq!(f.workflow().name, "research");
    assert_eq!(f.status().id, "idea");
    let f = NewTaskForm::new(&workflows(), "triage");
    assert_eq!(f.status().id, "review");

    // An unknown default falls back to the first; none loaded, the shipped
    // default stands in.
    assert_eq!(NewTaskForm::new(&workflows(), "nope").workflow().name, "task");
    let f = NewTaskForm::new(&[], "default");
    assert_eq!(f.workflow().name, "default");
    assert_eq!(f.status().id, "backlog");
}

#[test]
fn the_model_carries_the_values_rows_and_status_glyph() {
    let mut f = form();
    f.set_title("Write docs");
    let m = f.model();
    assert_eq!(m.title, "Write docs");
    assert_eq!(m.workflow, "Task");
    assert_eq!(
        m.workflows.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
        ["Task", "Research", "Triage"]
    );
    assert!(m.workflows[0].selected && !m.workflows[1].selected);
    assert_eq!(m.status, "Backlog");
    assert_eq!(m.status_category, StatusCategory::Backlog);
    assert_eq!(m.statuses.len(), 5);
    assert_eq!(m.statuses[3].category, Some(StatusCategory::Handoff));
    assert_eq!(m.priority, "End of queue");
    assert_eq!(
        m.priorities.iter().map(|o| (o.label.as_str(), o.selected)).collect::<Vec<_>>(),
        [("Top of queue", false), ("End of queue", true)]
    );
    assert!(m.can_create && !m.creating && m.menu.is_none());
}

#[test]
fn changing_the_workflow_keeps_a_status_it_declares_and_resets_one_it_doesnt() {
    let mut f = form();
    f.pick_status(1); // todo
    f.pick_workflow(1); // research declares todo: kept
    assert_eq!(f.status().id, "todo");

    f.pick_status(0); // idea
    f.pick_workflow(2); // triage has no idea: its initial, review
    assert_eq!(f.workflow().name, "triage");
    assert_eq!(f.status().id, "review");
    assert_eq!(f.model().statuses.len(), 2, "the Status picker follows the workflow");

    f.pick_workflow(0); // task declares review: kept
    assert_eq!(f.status().id, "review");
}

#[test]
fn the_title_is_required() {
    let mut f = form();
    assert!(!f.can_create(), "blank: Create Task is disabled");
    f.set_title("   ");
    assert!(!f.can_create(), "whitespace is blank");
    f.set_focus(Field::Description);
    assert_eq!(f.key(Key::CmdEnter), Action::Stay, "nothing is created");
    assert_eq!(f.focus(), Field::Title, "the keyboard goes to the title");
    assert_eq!(f.press(Field::Create), Action::Stay);

    f.set_title("Ship it");
    assert!(f.can_create());
}

#[test]
fn the_create_request_carries_every_field_as_one_add_issue() {
    let mut f = form();
    f.set_title("  Restore the last project  ");
    f.set_description("Reopen it on launch.\n\n- And the picker\n\n");
    f.pick_workflow(1);
    f.pick_status(1);
    f.pick_position(Position::Top);
    f.toggle_write_up();
    let req = created(f.press(Field::Create));
    assert!(f.creating());
    assert_eq!(
        req.command,
        CommandKind::AddIssue {
            title: "Restore the last project".into(),
            body: Some("Reopen it on launch.\n\n- And the picker".into()),
            workflow: Some("research".into()),
            status: Some("todo".into()),
            top: true,
            rule_ask: Default::default(),
        }
    );
    assert!(req.write_up);
    // The registry turns it into the daemon's add.
    assert_eq!(
        req.mutation("alpha"),
        Mutation::AddIssue {
            project: "alpha".into(),
            title: "Restore the last project".into(),
            body: Some("Reopen it on launch.\n\n- And the picker".into()),
            workflow: Some("research".into()),
            status: Some("todo".into()),
            top: true,
            rule_ask: Default::default(),
        }
    );

    // The defaults: no body, the default workflow left to follow the
    // project's, the initial status, the end of the queue, no write-up.
    let mut f = form();
    f.set_title("Plain");
    let req = created(f.key(Key::Enter));
    assert_eq!(
        req.command,
        CommandKind::AddIssue {
            title: "Plain".into(),
            body: None,
            workflow: None,
            status: Some("backlog".into()),
            top: false,
            rule_ask: Default::default(),
        }
    );
    assert!(!req.write_up);
}

#[test]
fn while_the_create_is_out_nothing_acts_and_its_answer_closes_or_keeps_the_draft() {
    let mut f = form();
    f.set_title("Once");
    created(f.key(Key::CmdEnter));
    assert_eq!(f.key(Key::CmdEnter), Action::Stay, "no second create");
    assert_eq!(f.key(Key::Esc), Action::Stay, "can't cancel mid-create");
    f.toggle_write_up();
    assert!(!f.write_up());
    assert!(!f.model().can_create);

    assert_eq!(f.finished(Err("daemon down".into())), Action::Stay);
    assert_eq!(f.error(), Some("daemon down"));
    assert_eq!(f.title(), "Once", "the draft is kept");
    f.set_title("Once more");
    assert_eq!(f.error(), None, "editing clears it");
    created(f.key(Key::CmdEnter));
    assert_eq!(f.finished(Ok(())), Action::Close);
}

#[test]
fn keys_walk_the_controls_open_pickers_and_cancel() {
    let mut f = form();
    let mut seen = vec![f.focus()];
    for _ in 0..8 {
        f.key(Key::Tab);
        seen.push(f.focus());
    }
    let order: Vec<Field> = Field::ALL.into_iter().filter(|f| *f != Field::Rule).collect();
    assert_eq!(seen[..8], order[..], "Tab walks in visual order, no Board rule without rules");
    assert_eq!(seen[8], Field::Title, "and wraps");
    f.key(Key::BackTab);
    assert_eq!(f.focus(), Field::Create);

    // Return on a picker opens it on the current value; ↓ and Return pick.
    f.set_focus(Field::Status);
    f.key(Key::Enter);
    assert_eq!(f.menu(), Some((Menu::Status, 0)));
    f.key(Key::Down);
    f.key(Key::Down);
    f.key(Key::Enter);
    assert_eq!(f.status().id, "in-progress");
    assert_eq!(f.menu(), None);

    // Esc closes an open picker, not the dialog; then it cancels.
    f.key(Key::Space);
    assert!(f.menu().is_some());
    assert_eq!(f.key(Key::Esc), Action::Stay);
    assert_eq!(f.menu(), None);
    assert_eq!(f.key(Key::Esc), Action::Close);

    // Space toggles the switch; Return on Cancel cancels.
    let mut f = form();
    f.set_focus(Field::WriteUp);
    f.key(Key::Space);
    assert!(f.write_up());
    f.set_focus(Field::Cancel);
    assert_eq!(f.key(Key::Enter), Action::Close);
    // Return in the Description is its new line, not a create.
    let mut f = form();
    f.set_title("T");
    f.set_focus(Field::Description);
    assert_eq!(f.key(Key::Enter), Action::Stay);
}

#[test]
fn a_picker_opened_by_click_closes_on_a_second_click_or_another_field() {
    let mut f = form();
    f.toggle_menu(Menu::Priority);
    assert_eq!(f.menu(), Some((Menu::Priority, 1)), "the cursor on End of queue");
    assert_eq!(f.focus(), Field::Priority);
    f.hover_menu(0);
    assert_eq!(f.menu(), Some((Menu::Priority, 0)));
    f.toggle_menu(Menu::Priority);
    assert_eq!(f.menu(), None);
    f.toggle_menu(Menu::Workflow);
    f.set_focus(Field::Title);
    assert_eq!(f.menu(), None);
    f.toggle_menu(Menu::Workflow);
    f.choose(Menu::Workflow, 2);
    assert_eq!(f.workflow().name, "triage");
}

/// Records what it was asked to send, and answers as configured.
struct Recorder {
    answer: Result<(), HandoffError>,
    sent: RefCell<Vec<(String, String)>>,
}

impl Recorder {
    fn answering(answer: Result<(), HandoffError>) -> Self {
        Recorder {
            answer,
            sent: RefCell::new(Vec::new()),
        }
    }
}

impl OrchestratorMessenger for Recorder {
    fn send(&self, project: &str, text: &str) -> Result<(), HandoffError> {
        self.sent.borrow_mut().push((project.to_string(), text.to_string()));
        self.answer.clone()
    }
}

fn request(write_up: bool) -> CreateRequest {
    let mut f = form();
    f.set_title("Write docs");
    if write_up {
        f.toggle_write_up();
    }
    created(f.key(Key::CmdEnter))
}

#[test]
fn create_runs_one_add_and_asks_the_orchestrator_only_when_switched_on() {
    let mut adds = Vec::new();
    let messenger = Recorder::answering(Ok(()));
    let out = create(
        "alpha",
        &request(false),
        |m| {
            adds.push(m.clone());
            Ok(Some("write-docs".into()))
        },
        &messenger,
    )
    .unwrap();
    assert_eq!(adds.len(), 1, "one mutation");
    assert!(matches!(&adds[0], Mutation::AddIssue { project, title, .. } if project == "alpha" && title == "Write docs"));
    assert_eq!(out.write_up, WriteUp::NotAsked);
    assert!(messenger.sent.borrow().is_empty(), "switch off: nothing sent");
    assert_eq!(out.message(), "Created write-docs");

    let out = create("alpha", &request(true), |_| Ok(Some("write-docs".into())), &messenger).unwrap();
    assert_eq!(out.write_up, WriteUp::Requested);
    let sent = messenger.sent.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "alpha");
    assert_eq!(sent[0].1, write_up_message("write-docs"));
    assert!(sent[0].1.contains("write-docs"), "the message names the new id");
    assert!(sent[0].1.contains("acceptance criteria") && sent[0].1.contains("task templates"));
    assert_eq!(out.message(), "Created write-docs; the Orchestrator is writing it up");
}

#[test]
fn the_task_is_created_even_when_the_orchestrator_isnt_running_and_the_user_is_told() {
    let messenger = Recorder::answering(Err(HandoffError::NotRunning));
    let out = create("alpha", &request(true), |_| Ok(Some("write-docs".into())), &messenger).unwrap();
    assert_eq!(out.id.as_deref(), Some("write-docs"));
    assert_eq!(out.write_up, WriteUp::NotRunning);
    assert!(out.message().contains("isn\u{2019}t running"), "{}", out.message());
    assert!(out.message().contains("wasn\u{2019}t requested"));

    let failing = Recorder::answering(Err(HandoffError::Failed("broken pipe".into())));
    let out = create("alpha", &request(true), |_| Ok(Some("w".into())), &failing).unwrap();
    assert_eq!(out.write_up, WriteUp::Failed("broken pipe".into()));

    // No id reported: nothing to name, so nothing is sent.
    let quiet = Recorder::answering(Ok(()));
    let out = create("alpha", &request(true), |_| Ok(None), &quiet).unwrap();
    assert!(matches!(out.write_up, WriteUp::Failed(_)));
    assert!(quiet.sent.borrow().is_empty());
    assert_eq!(out.message().split('.').next(), Some("Created \u{201c}Write docs\u{201d}"));
}

#[test]
fn a_failed_add_is_an_error_and_sends_nothing() {
    let messenger = Recorder::answering(Ok(()));
    let err = create(
        "alpha",
        &request(true),
        |_| Err(ExecError::Backend("daemon down".into())),
        &messenger,
    )
    .unwrap_err();
    assert!(err.contains("daemon down"), "{err}");
    assert!(messenger.sent.borrow().is_empty());
}

// ---- board rules (Plans/tracker-matching-rules.md U7) ---------------------

/// The user's rules on GitHub, as the board read offers them: "My work"
/// (needs project Shelbi or Desktop), "Triage", "Bugs from support", and
/// "From Sam", which no creator can hold.
fn board_rules() -> NewIssueOptions {
    let rules: Vec<shelbi_core::matching::BoardRule> = serde_json::from_str(
        r#"[
          {"name": "My work", "match": {"assignee": "me", "project": ["Shelbi", "Desktop"], "label": {"none": ["wontfix"]}}},
          {"name": "Triage", "match": {"assignee": "unassigned", "label": "needs-triage"}},
          {"name": "Bugs from support", "match": {"label": {"all": ["bug", "from-support"]}}},
          {"name": "From Sam", "match": {"author": "sam"}}
        ]"#,
    )
    .unwrap();
    let mut res = shelbi_core::matching::Resolution { me: Some("ada".into()), ..Default::default() };
    for (field, name) in shelbi_core::matching::rule_names(&rules) {
        res.insert(field, &name, [name.to_lowercase()]);
    }
    shelbi_core::matching::new_issue_options(&rules, &res, shelbi_core::IssueTrackerBackend::Github)
}

/// The workflows (all tracked, the default) with `rules`.
fn tracked_form(rules: NewIssueOptions) -> NewTaskForm {
    NewTaskForm::new(&workflows(), "task").with_rules(Some(rules))
}

#[test]
fn the_rule_picker_offers_each_rule_and_its_either_or_and_needs_a_pick() {
    let mut f = tracked_form(board_rules());
    f.set_title("Board rules in Settings");
    let m = f.model();
    assert_eq!(m.rule.as_deref(), Some(RULE_PLACEHOLDER), "My work needs a choice: nothing preselected");
    assert!(m.rule_needed);
    let rows: Vec<&str> = m.rules.iter().map(|o| o.label.as_str()).collect();
    assert_eq!(
        rows,
        vec!["My work \u{b7} project Shelbi", "My work \u{b7} project Desktop", "Triage", "Bugs from support"]
    );
    assert_eq!(
        m.rule_note.as_deref(),
        Some("\u{201c}My work\u{201d} needs project Shelbi or project Desktop. Pick one.")
    );
    assert!(!m.can_create, "blocked until a choice is made");
    // Create Task sends the keyboard to the picker instead.
    assert_eq!(f.key(Key::CmdEnter), Action::Stay);
    assert_eq!(f.focus(), Field::Rule);

    f.choose(Menu::Rule, 1);
    let m = f.model();
    assert_eq!(m.rule.as_deref(), Some("My work \u{b7} project Desktop"));
    assert!(!m.rule_needed);
    assert_eq!(m.rule_note.as_deref(), Some("New issues get: assigned to you \u{b7} not label wontfix \u{b7} project Desktop"));
    assert!(m.can_create);
    let req = created(f.key(Key::CmdEnter));
    let CommandKind::AddIssue { rule_ask, .. } = &req.command else { panic!() };
    assert_eq!(
        rule_ask,
        &RuleAsk {
            rule: Some("My work".into()),
            picks: vec![FieldPick { field: "project".into(), value: "Desktop".into() }],
        }
    );
    assert_eq!(req.handoff, None);
}

#[test]
fn a_default_rule_with_no_choice_is_preselected_and_prefilled() {
    let mut rules = board_rules();
    rules.rules.remove(0);
    let mut f = tracked_form(rules);
    f.set_title("Triage me");
    let m = f.model();
    assert_eq!(m.rule.as_deref(), Some("Triage"));
    assert_eq!(m.rule_note.as_deref(), Some("New issues get: unassigned \u{b7} label needs-triage"));
    assert!(m.can_create);
    let req = created(f.key(Key::CmdEnter));
    let CommandKind::AddIssue { rule_ask, .. } = &req.command else { panic!() };
    assert_eq!(rule_ask.rule.as_deref(), Some("Triage"));
    assert!(rule_ask.picks.is_empty());
}

#[test]
fn the_rule_picker_shows_only_for_a_tracked_workflow_with_rules() {
    // A local workflow (`tracked: false`): no picker, nothing asked.
    let mut wfs = workflows();
    wfs[0].tracked = false;
    let mut f = NewTaskForm::new(&wfs, "task").with_rules(Some(board_rules()));
    assert_eq!(f.model().rule, None);
    assert!(!Field::ALL.is_empty() && !f.tab_order().contains(&Field::Rule));
    f.set_title("Local");
    let req = created(f.key(Key::CmdEnter));
    let CommandKind::AddIssue { rule_ask, .. } = &req.command else { panic!() };
    assert!(rule_ask.is_empty());
    // No rules: no picker either.
    let f = tracked_form(NewIssueOptions::default());
    assert_eq!(f.model().rule, None);
    // Tracked with rules: in the tab order after Priority.
    let mut f = tracked_form(board_rules());
    f.set_focus(Field::Priority);
    f.key(Key::Tab);
    assert_eq!(f.focus(), Field::Rule);
}

#[test]
fn no_rule_that_can_hold_a_new_issue_blocks_create_with_the_reason() {
    let mut rules = board_rules();
    rules.rules.drain(..3);
    let mut f = tracked_form(rules);
    f.set_title("Nope");
    let m = f.model();
    assert!(m.rules.is_empty());
    assert_eq!(
        m.rule_note.as_deref(),
        Some("No board rule can hold a new issue: \u{201c}From Sam\u{201d} needs author `sam`. Change the rules in Settings \u{25b8} Issues.")
    );
    assert!(!m.can_create);
    f.toggle_write_up();
    assert!(!f.model().can_create, "the Orchestrator can't either");
}

#[test]
fn with_the_write_up_on_the_orchestrator_fills_in_an_unpicked_choice() {
    let mut f = tracked_form(board_rules());
    f.set_title("Board rules in Settings");
    f.set_description("Let me edit them.");
    f.toggle_write_up();
    let m = f.model();
    assert!(m.can_create, "the Orchestrator settles it");
    assert_eq!(
        m.rule_note.as_deref(),
        Some("\u{201c}My work\u{201d} needs project Shelbi or project Desktop. Pick one, or the Orchestrator will.")
    );
    let req = created(f.key(Key::CmdEnter));
    let text = req.handoff.clone().expect("handed to the Orchestrator");
    assert!(text.contains("Title: \u{201c}Board rules in Settings\u{201d}"), "{text}");
    assert!(text.contains("Let me edit them."), "{text}");
    assert!(text.contains("`shelbi issue add --rule \"My work\" --status backlog \"<title>\"`"), "{text}");
    assert!(
        text.contains(
            "The rule also needs one of: project Shelbi (`--tracker-project Shelbi`), project Desktop (`--tracker-project Desktop`)"
        ),
        "{text}"
    );

    // The hand-off is the create: no add, the Orchestrator asked.
    let messenger = Recorder::answering(Ok(()));
    let out = create("alpha", &req, |_| panic!("no add"), &messenger).unwrap();
    assert!(out.handed_off);
    assert_eq!(out.id, None);
    assert_eq!(messenger.sent.borrow()[0].1, text);
    assert_eq!(
        out.message(),
        "Asked the Orchestrator to create and write up \u{201c}Board rules in Settings\u{201d} under the board rules"
    );
    // Not running: nothing created, and the dialog says what to do instead.
    let err = create("alpha", &req, |_| panic!("no add"), &Recorder::answering(Err(HandoffError::NotRunning)))
        .unwrap_err();
    assert!(err.contains("Pick a Board rule option"), "{err}");

    // Picked: an ordinary create, then the ordinary write-up.
    let mut f = tracked_form(board_rules());
    f.set_title("Picked");
    f.toggle_write_up();
    f.choose(Menu::Rule, 0);
    let req = created(f.key(Key::CmdEnter));
    assert_eq!(req.handoff, None);
    assert!(req.write_up);
}

#[test]
fn a_rule_needing_a_value_the_dialog_cant_offer_needs_the_write_up() {
    let rules: Vec<shelbi_core::matching::BoardRule> =
        serde_json::from_str(r#"[{"name": "Planned", "match": {"milestone": "any"}}]"#).unwrap();
    let options = shelbi_core::matching::new_issue_options(
        &rules,
        &shelbi_core::matching::Resolution::default(),
        shelbi_core::IssueTrackerBackend::Github,
    );
    let mut f = tracked_form(options);
    f.set_title("Plan");
    let m = f.model();
    assert_eq!(m.rule.as_deref(), Some("Planned"));
    assert!(!m.can_create);
    assert!(m.rule_note.as_deref().unwrap().contains("also needs some milestone"), "{:?}", m.rule_note);
    f.toggle_write_up();
    assert!(f.model().can_create);
    let req = created(f.key(Key::CmdEnter));
    assert!(req.handoff.unwrap().contains("some milestone (`--milestone <name>`)"));
}
