
use crossterm::event::{
    KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind,
};
use shelbi_state::keymap::{GlobalAction, KanbanAction, Keymaps, PopoverAction};

use crate::kanban::KanbanApp;



/// What the kanban handler signals back to its event loop. Mirrors the
/// sidebar handler's [`crate::handlers::sidebar::Outcome`]: `Quit` ends
/// the loop, `OpenPalette` is currently a no-op (tmux intercepts Ctrl+P
/// at the multiplexer level before it reaches the TUI) but is surfaced
/// as its own variant so a future move of the palette into the TUI can
/// drop in without re-plumbing the dispatch site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Continue,
    Quit,
    OpenPalette,
    /// `n`: open New task (the single-process shell's dialog).
    NewIssue,
}

pub fn handle_kanban_key(app: &mut KanbanApp, key: KeyEvent, km: &Keymaps) -> Outcome {
    // Modal stacking: the task popover swallows input — board nav keys
    // would otherwise move the cursor underneath while the user is
    // reading. The popover does NOT consult `km.global`; global chords
    // (Ctrl+P open palette, Alt+Z zen toggle) are swallowed under the
    // modal too. Close the popover first to use them again.
    if app.popover_is_open() {
        handle_popover_key(app, key, km);
        return Outcome::Continue;
    }

    // Filter dropdowns are also modal — same precedence reason as the
    // popover. Sits below the popover so a card detail open over the
    // dropdown still routes input to the card view.
    if app.workspace_dropdown_is_open() {
        handle_workspace_dropdown_key(app, key.code);
        return Outcome::Continue;
    }
    if app.workflow_dropdown_is_open() {
        handle_workflow_dropdown_key(app, key.code);
        return Outcome::Continue;
    }
    // Typing the search query (`/`): printable keys edit it, Enter keeps it
    // and hands the keys back to the board, Esc clears it. Modal like the
    // dropdowns, so a typed `j` or `q` lands in the query.
    if app.search_editing {
        handle_search_key(app, key);
        return Outcome::Continue;
    }

    // Global chords fire next so a remapped Ctrl+C / Alt+Z can't be
    // shadowed by a kanban binding sharing the same chord.
    let chord = crate::keymap::chord_from_event(key);
    if let Some(global) = chord.and_then(|c| km.global.dispatch(c)) {
        return match global {
            GlobalAction::Quit => Outcome::Quit,
            // Zen toggle is sidebar-owned (the kanban view doesn't carry
            // the zen-state machinery), so it's a no-op here.
            GlobalAction::ZenToggle => Outcome::Continue,
            GlobalAction::OpenPalette => Outcome::OpenPalette,
            // Sidebar and pane focus moves belong to the single-process shell,
            // which intercepts them before the key reaches this handler. The
            // standalone board process has no such split, so they're no-ops.
            GlobalAction::FocusSidebar
            | GlobalAction::FocusMain
            | GlobalAction::FocusBelow
            | GlobalAction::FocusAbove => Outcome::Continue,
            // The provider switch is the shell's, over the session it shows.
            GlobalAction::SwitchProvider => Outcome::Continue,
            // The tab steps are the desktop app's: the TUI has no tabs.
            GlobalAction::NextTab | GlobalAction::PreviousTab => Outcome::Continue,
            // Print is the desktop app's: a terminal prints nothing.
            GlobalAction::Print => Outcome::Continue,
        };
    }

    match chord.and_then(|c| km.kanban.dispatch(c)) {
        Some(KanbanAction::NavLeft) => app.nav_left(),
        Some(KanbanAction::NavRight) => app.nav_right(),
        Some(KanbanAction::NavUp) => app.nav_up(),
        Some(KanbanAction::NavDown) => app.nav_down(),
        Some(KanbanAction::MoveCardLeft) => app.move_card_left(),
        Some(KanbanAction::MoveCardRight) => app.move_card_right(),
        Some(KanbanAction::ReorderUp) => app.reorder_up(),
        Some(KanbanAction::ReorderDown) => app.reorder_down(),
        Some(KanbanAction::OpenPopover) => app.open_popover(),
        Some(KanbanAction::Refresh) => app.refresh(),
        Some(KanbanAction::CycleWorkflowFilter) => app.cycle_workflow_filter(),
        Some(KanbanAction::OpenWorkspace) => {
            let ws = app.selected_task().and_then(|tf| tf.task.assigned_to.clone());
            app.open_assigned_workspace(ws);
        }
        None => {
            // The dropdown toggles live outside the action enum for now —
            // dropdown-open is a transient UI mode, not a stand-alone
            // action a user would meaningfully rebind. A future task can
            // promote them; until then, route `f` / `w` directly so
            // parity with the pre-refactor handler holds.
            match key.code {
                KeyCode::Char('f') => app.toggle_workspace_dropdown(),
                KeyCode::Char('w') => app.toggle_workflow_dropdown(),
                // Load the next page of terminal `done`/`canceled` history — the
                // on-demand done column's "load more" (§4). Routed directly like
                // the dropdown toggles rather than through the action enum: it is
                // a transient board affordance, not a chord worth rebinding, and
                // keeping it out of the keymap avoids touching the shipped
                // `keys.yaml` default (and its config-upgrade surface).
                KeyCode::Char('m') => app.load_more_done(),
                // The text search, as the desktop board's `/` and Esc: routed
                // directly like the keys above, so `keys.yaml` is untouched.
                KeyCode::Char('/') => app.begin_search(),
                // New task, as the desktop board's `n`: routed directly like
                // the keys above, so `keys.yaml` is untouched.
                KeyCode::Char('n') if key.modifiers.is_empty() => return Outcome::NewIssue,
                KeyCode::Esc if app.search.is_active() => app.clear_search(),
                _ => {}
            }
        }
    }
    Outcome::Continue
}

/// A key while the search query is being typed.
fn handle_search_key(app: &mut KanbanApp, key: KeyEvent) {
    use crossterm::event::KeyModifiers;
    let mut query = app.search.query().to_string();
    match key.code {
        KeyCode::Esc => {
            app.clear_search();
            return;
        }
        KeyCode::Enter => {
            app.end_search_editing();
            return;
        }
        KeyCode::Backspace => {
            query.pop();
        }
        KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => query.clear(),
        KeyCode::Char(c)
            if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
        {
            query.push(c);
        }
        _ => return,
    }
    app.set_search(&query);
}

/// Left-click on a card opens its popover — same path as ENTER/SPACE on the
/// keyboard. Clicks outside any card are a no-op. With the popover open the
/// modal captures all mouse input: wheel events scroll the popover body and
/// everything else (clicks included) is swallowed, so the board underneath
/// never scrolls or reacts — the popover has its own dismiss keys. With only
/// the workspace filter dropdown open, a click on an option commits it; a
/// click anywhere outside the dropdown closes it (drop-to-dismiss pattern
/// that matches what users expect from native dropdowns).
pub fn handle_kanban_mouse(app: &mut KanbanApp, mouse: MouseEvent) {
    if app.popover_is_open() {
        match mouse.kind {
            MouseEventKind::ScrollUp => app.popover_scroll_up(),
            MouseEventKind::ScrollDown => app.popover_scroll_down(),
            MouseEventKind::Down(MouseButton::Left)
                if app.popover_pr_row_at(mouse.column, mouse.row) =>
            {
                app.open_popover_pr();
            }
            _ => {}
        }
        return;
    }
    if let MouseEventKind::Down(MouseButton::Left) = mouse.kind {
        if app.workspace_dropdown_is_open() {
            if let Some(idx) = app.dropdown_option_at(mouse.column, mouse.row) {
                if let Some(d) = app.workspace_dropdown.as_mut() {
                    d.cursor = idx;
                }
                app.dropdown_select();
            } else if app.filter_chip_at(mouse.column, mouse.row) {
                // Click on the chip while open → close. Mirrors a
                // native dropdown's "click the trigger again to dismiss"
                // behavior.
                app.close_workspace_dropdown();
            } else {
                // Click outside the dropdown and outside the chip →
                // dismiss without changing the filter.
                app.close_workspace_dropdown();
            }
            return;
        }
        if app.workflow_dropdown_is_open() {
            if let Some(idx) = app.workflow_dropdown_option_at(mouse.column, mouse.row) {
                if let Some(d) = app.workflow_dropdown.as_mut() {
                    d.cursor = idx;
                }
                app.workflow_dropdown_select();
            } else {
                // Click on the chip → close. Click outside → close.
                // Both paths collapse to the same dismiss behaviour;
                // the chip branch exists only so the chip's click
                // routes here instead of bubbling to a kanban card.
                app.close_workflow_dropdown();
            }
            return;
        }
        if app.workflow_chip_at(mouse.column, mouse.row) {
            app.open_workflow_dropdown();
            return;
        }
        if app.filter_chip_at(mouse.column, mouse.row) {
            app.open_workspace_dropdown();
            return;
        }
        if let Some(col_idx) = app.header_at(mouse.column, mouse.row) {
            app.toggle_column(col_idx);
            return;
        }
        if let Some((col, row)) = app.card_at(mouse.column, mouse.row) {
            app.open_popover_at(col, row);
        }
    }
}

pub fn handle_popover_key(app: &mut KanbanApp, key: KeyEvent, km: &Keymaps) {
    // The popover is a modal — `km.global` is intentionally NOT consulted
    // so a Ctrl+P or Alt+Z from inside the popover does not leak through
    // to the global handlers. Close the popover first to use them.
    match crate::keymap::chord_from_event(key).and_then(|c| km.popover.dispatch(c)) {
        Some(PopoverAction::Close) => app.close_popover(),
        Some(PopoverAction::ScrollUp) => app.popover_scroll_up(),
        Some(PopoverAction::ScrollDown) => app.popover_scroll_down(),
        Some(PopoverAction::PageUp) => app.popover_scroll_page_up(),
        Some(PopoverAction::PageDown) => app.popover_scroll_page_down(),
        Some(PopoverAction::ScrollHome) => app.popover_scroll_home(),
        Some(PopoverAction::MoveLeft) => app.popover_move_left(),
        Some(PopoverAction::MoveRight) => app.popover_move_right(),
        // Jump to the open card's assigned workspace. Close the modal on a
        // successful switch so returning to the board lands on a clean view;
        // a card with no workspace keeps the popover open (the header already
        // shows it has none, and the `o` hint is suppressed there).
        Some(PopoverAction::OpenWorkspace) => {
            let ws = app.popover_task().and_then(|tf| tf.task.assigned_to.clone());
            if app.open_assigned_workspace(ws) {
                app.close_popover();
            }
        }
        // Stays open: the browser takes over, and the sheet is still here on
        // the way back. A card with no PR says so (the hint is suppressed).
        Some(PopoverAction::OpenPr) => app.open_popover_pr(),
        // `t`: Move to Linear / Make local. A fixed key outside keys.yaml
        // (as the board's `m` and `/` are), so no config upgrade is needed;
        // a binding the user gave `t` wins.
        None if key.code == KeyCode::Char('t') && key.modifiers.is_empty() => app.popover_move_home(),
        // `w`: why the card is on the board, rule by rule. Fixed like `t`.
        None if key.code == KeyCode::Char('w') && key.modifiers.is_empty() => app.toggle_popover_why(),
        None => {}
    }
}

/// Keys consumed while the workspace filter dropdown is open. Enter /
/// Space commit the cursor's option; Esc dismisses without changing
/// the filter; `c` clears the filter back to "All" without needing to
/// navigate. `f` toggles the dropdown so the same key opens and closes
/// it.
pub fn handle_workspace_dropdown_key(app: &mut KanbanApp, code: KeyCode) {
    match code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('f') => app.close_workspace_dropdown(),
        KeyCode::Up | KeyCode::Char('k') => app.dropdown_nav_up(),
        KeyCode::Down | KeyCode::Char('j') => app.dropdown_nav_down(),
        KeyCode::Enter | KeyCode::Char(' ') => app.dropdown_select(),
        KeyCode::Char('c') => app.dropdown_clear(),
        _ => {}
    }
}

/// Sibling of [`handle_workspace_dropdown_key`] — same shape, `w` toggles
/// the workflow dropdown so the same key opens and closes it.
pub fn handle_workflow_dropdown_key(app: &mut KanbanApp, code: KeyCode) {
    match code {
        KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('w') => app.close_workflow_dropdown(),
        KeyCode::Up | KeyCode::Char('k') => app.workflow_dropdown_nav_up(),
        KeyCode::Down | KeyCode::Char('j') => app.workflow_dropdown_nav_down(),
        KeyCode::Enter | KeyCode::Char(' ') => app.workflow_dropdown_select(),
        KeyCode::Char('c') => app.workflow_dropdown_clear(),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kanban::{CardHit, HeaderHit, TaskPopover};
    use crate::test_support::ENV_LOCK;
    use crossterm::event::KeyModifiers;
    use ratatui::layout::Rect;
    use shelbi_core::Column;
    use shelbi_state::keymap::load_keymaps;
    use shelbi_state::IssueFile;

    /// Load a default `Keymaps` from a temp `$SHELBI_HOME` so a stray
    /// real `~/.shelbi/keys.yaml` can't pollute the test. Caller holds
    /// `ENV_LOCK` because we mutate the process env.
    fn fresh_keymaps() -> Keymaps {
        let home = std::env::temp_dir().join(format!(
            "shelbi-kanban-handler-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);
        let (km, _diags) = load_keymaps(None);
        km
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn key_with(code: KeyCode, mods: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, mods)
    }

    fn left_click(column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn wheel(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        }
    }

    fn task_file(id: &str, column: Column) -> IssueFile {
        let now = chrono::DateTime::parse_from_rfc3339("2026-06-20T10:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        IssueFile {
            task: shelbi_core::Issue {
                id: id.to_string(),
                title: id.to_string(),
                column,
                priority: 0,
                assigned_to: None,
                workflow: None,
                branch: None,
                pr: None,
                depends_on: Vec::new(),
                prefers_machine: None,
                zen: None,
                launch: None,
                created_at: now,
                updated_at: now,
                params: std::collections::BTreeMap::new(),
            },
            body: String::new(),
            tracker_assignees: Vec::new(),
            home: shelbi_state::IssueHome::Local,
        }
    }

    #[test]
    fn o_on_board_without_workspace_reports_and_opens_no_popover() {
        // `o` jumps to the selected card's workspace. For a card with none,
        // the wire must stay on the board (no popover), take the
        // no-workspace branch (status line set), and not shell out. We only
        // assert the None path here — the switch itself spawns `shelbi open`.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("task-1", Column::backlog())];
        app.selected_column = 0;
        app.selected_row = 0;
        app.status_line.clear();
        let out = handle_kanban_key(&mut app, key(KeyCode::Char('o')), &km);
        assert_eq!(out, Outcome::Continue);
        assert!(!app.popover_is_open(), "the jump never opens the popover");
        assert_eq!(app.status_line, "no workspace assigned to this card");
    }

    #[test]
    fn header_click_wins_over_overlapping_card_hit() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-kanban-header-click-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("task-1", Column::backlog())];
        app.selected_column = 1;
        app.selected_row = 2;
        app.header_hits = vec![HeaderHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 1,
            },
            col_idx: 0,
        }];
        app.card_hits = vec![CardHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 3,
            },
            col_idx: 0,
            row_idx: 0,
        }];

        handle_kanban_mouse(&mut app, left_click(5, 1));

        assert!(
            !app.popover_is_open(),
            "header click must not open card popover"
        );
        assert_eq!(app.selected_column, 1);
        assert_eq!(app.selected_row, 2);
        assert!(
            app.is_column_collapsed(0),
            "header click should still toggle the column"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn collapsed_header_click_expands_without_card_fallthrough() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-kanban-collapsed-header-click-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        let mut app = KanbanApp::new("demo");
        assert!(
            app.is_column_collapsed(0),
            "empty backlog starts auto-collapsed"
        );
        app.selected_column = 1;
        app.selected_row = 2;
        app.header_hits = vec![HeaderHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 3,
                height: 12,
            },
            col_idx: 0,
        }];
        app.card_hits = vec![CardHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 3,
            },
            col_idx: 0,
            row_idx: 0,
        }];

        handle_kanban_mouse(&mut app, left_click(1, 4));

        assert!(
            !app.popover_is_open(),
            "collapsed header click must not open a stale card popover"
        );
        assert_eq!(app.selected_column, 1);
        assert_eq!(app.selected_row, 2);
        assert!(
            !app.is_column_collapsed(0),
            "collapsed header click should expand the column once"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn first_card_click_still_opens_popover() {
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("task-1", Column::backlog())];
        app.selected_column = 1;
        app.selected_row = 2;
        app.header_hits = vec![HeaderHit {
            area: Rect {
                x: 0,
                y: 1,
                width: 20,
                height: 1,
            },
            col_idx: 0,
        }];
        app.card_hits = vec![CardHit {
            area: Rect {
                x: 0,
                y: 2,
                width: 20,
                height: 3,
            },
            col_idx: 0,
            row_idx: 0,
        }];

        handle_kanban_mouse(&mut app, left_click(5, 2));

        assert_eq!(app.selected_column, 0);
        assert_eq!(app.selected_row, 0);
        assert!(app.popover_is_open());
    }

    fn app_with_pr_card(pr: Option<shelbi_core::IssuePr>) -> KanbanApp {
        let mut app = KanbanApp::new("demo");
        let tf: IssueFile = shelbi_state::parse_task_file(
            "---\nid: task-1\ntitle: T\ncolumn: review\npriority: 0\n\
             created_at: 2026-10-01T10:00:00Z\nupdated_at: 2026-10-01T10:00:00Z\n---\nbody\n",
        )
        .unwrap();
        let mut tf = tf;
        tf.task.pr = pr;
        app.tasks = vec![tf];
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 0,
            pr_row: Some(Rect { x: 2, y: 6, width: 40, height: 1 }),
        });
        app
    }

    #[test]
    fn p_asks_to_open_the_popover_tasks_pr_and_the_sheet_stays() {
        let url = "https://github.com/o/r/pull/2137";
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = app_with_pr_card(Some(shelbi_core::IssuePr::new(2137, Some(url.into()))));
        handle_popover_key(&mut app, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), &km);
        assert_eq!(app.take_open_url().as_deref(), Some(url));
        assert_eq!(app.take_open_url(), None, "asked once");
        assert!(app.popover_is_open());
    }

    /// A Linear board with `tasks`, the popover open on `open`.
    fn linear_board(tasks: Vec<IssueFile>, open: &str) -> KanbanApp {
        use shelbi_app::board::{BoardOutcome, BoardProject, BoardRead};
        let mut app = KanbanApp::new("demo");
        app.input.apply_open(BoardRead {
            project: Some(BoardProject {
                default_workflow_name: "default".into(),
                display_name: None,
                workspaces: Vec::new(),
                ownership: shelbi_state::OwnershipGate::Unrestricted,
                start_rules: Default::default(),
                remote_search: false,
                tracker: shelbi_core::IssueTrackerBackend::Linear,
                connection: None,
                new_issue: None,
            }),
            state_snapshot: None,
            workflows: Ok(vec![shelbi_core::default_workflow()]),
            project_statuses: Ok(shelbi_core::default_project_statuses()),
            board: BoardOutcome::Warm { banner: None, base_tasks: tasks },
            estimates: None,
            sessions: None,
            membership: None,
        });
        app.tasks = app.input.tasks();
        app.popover = Some(TaskPopover { task_id: open.into(), scroll: 0, pr_row: None });
        app
    }

    #[test]
    fn t_moves_the_popovers_card_between_linear_and_the_local_board() {
        use shelbi_app::issue_home::IssueHomeTarget;
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut linear = task_file("eng-4", Column::todo());
        linear.home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Linear,
            identifier: Some("ENG-4".into()),
            url: None,
            rank: None,
        };
        let mut busy = task_file("busy", Column::in_progress());
        busy.task.assigned_to = Some("alpha".into());
        let tasks = vec![task_file("lab", Column::todo()), linear, busy];

        let mut app = linear_board(tasks.clone(), "lab");
        handle_popover_key(&mut app, key(KeyCode::Char('t')), &km);
        assert_eq!(
            app.take_command(),
            Some(shelbi_app::CommandKind::MoveIssueHome { id: "lab".into(), to: IssueHomeTarget::Tracker })
        );
        assert_eq!(app.take_command(), None, "asked once");

        let mut app = linear_board(tasks.clone(), "eng-4");
        handle_popover_key(&mut app, key(KeyCode::Char('t')), &km);
        assert_eq!(
            app.take_command(),
            Some(shelbi_app::CommandKind::MoveIssueHome { id: "eng-4".into(), to: IssueHomeTarget::Local })
        );

        // A card a workspace is working on stays, and says why.
        let mut app = linear_board(tasks, "busy");
        handle_popover_key(&mut app, key(KeyCode::Char('t')), &km);
        assert_eq!(app.take_command(), None);
        assert!(app.status_line.contains("Stop alpha first"), "{}", app.status_line);
        assert!(app.popover_is_open());

        // Without a tracker there's nowhere to move.
        let mut app = app_with_pr_card(None);
        handle_popover_key(&mut app, key(KeyCode::Char('t')), &km);
        assert_eq!(app.take_command(), None);
    }

    /// What the board rules made of a board: `mine` is on it through "My
    /// work"; the issue with no facts joined since the publish.
    fn ruled(mine: &str) -> shelbi_state::board_rules::BoardMembership {
        use shelbi_core::matching::{BoardRule, Condition, Field, FieldCondition, IssueFacts, FactRef, Resolution, Value};
        let rule = BoardRule::include("My work", Condition::field(FieldCondition::any_of(Field::Assignee, [Value::Me])));
        shelbi_state::board_rules::BoardMembership {
            settings: Default::default(),
            rules: vec![rule],
            resolution: Resolution { me: Some("ada".into()), ..Resolution::default() },
            facts: [(mine.to_string(), IssueFacts { assignees: vec![FactRef::new("ada", "ada")], ..IssueFacts::default() })]
                .into_iter()
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn w_shows_and_hides_why_the_popovers_card_is_on_the_board() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut mine = task_file("mine", Column::todo());
        mine.home = shelbi_state::IssueHome::Tracker {
            backend: shelbi_core::IssueTrackerBackend::Github,
            identifier: Some("#1".into()),
            url: None,
            rank: None,
        };
        let mut late = mine.clone();
        late.task.id = "late".into();
        let mut app = linear_board(vec![mine, late], "mine");
        app.input.membership = Some(ruled("mine"));

        assert!(!app.popover_why);
        handle_popover_key(&mut app, key(KeyCode::Char('w')), &km);
        assert!(app.popover_why, "w opens the trace");
        handle_popover_key(&mut app, key(KeyCode::Char('w')), &km);
        assert!(!app.popover_why, "and closes it");
        assert!(app.popover_is_open());

        // A card with no facts yet has nothing to trace.
        app.popover = Some(TaskPopover { task_id: "late".into(), scroll: 0, pr_row: None });
        handle_popover_key(&mut app, key(KeyCode::Char('w')), &km);
        assert!(!app.popover_why);
        assert_eq!(app.status_line, "late: this board has no board rules to explain");
    }

    #[test]
    fn p_on_a_card_with_no_pr_says_so() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = app_with_pr_card(None);
        handle_popover_key(&mut app, KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE), &km);
        assert_eq!(app.take_open_url(), None);
        assert_eq!(app.status_line, "this card has no pull request to open");
    }

    #[test]
    fn a_click_on_the_pr_row_opens_it_and_one_elsewhere_does_not() {
        let url = "https://github.com/o/r/pull/2137";
        let mut app = app_with_pr_card(Some(shelbi_core::IssuePr::new(2137, Some(url.into()))));
        handle_kanban_mouse(&mut app, left_click(10, 9));
        assert_eq!(app.take_open_url(), None);
        handle_kanban_mouse(&mut app, left_click(10, 6));
        assert_eq!(app.take_open_url().as_deref(), Some(url));
    }

    #[test]
    fn wheel_scrolls_open_popover_and_clamps_at_top() {
        let mut app = KanbanApp::new("demo");
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 0,
            pr_row: None,
        });

        handle_kanban_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
        handle_kanban_mouse(&mut app, wheel(MouseEventKind::ScrollDown));
        assert_eq!(app.popover.as_ref().unwrap().scroll, 2);

        handle_kanban_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
        handle_kanban_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
        handle_kanban_mouse(&mut app, wheel(MouseEventKind::ScrollUp));
        assert_eq!(
            app.popover.as_ref().unwrap().scroll,
            0,
            "wheel up clamps at the top"
        );
    }

    #[test]
    fn open_popover_swallows_clicks_without_falling_through_to_board() {
        let mut app = KanbanApp::new("demo");
        app.tasks = vec![task_file("task-1", Column::backlog())];
        app.selected_column = 1;
        app.selected_row = 2;
        app.card_hits = vec![CardHit {
            area: Rect {
                x: 0,
                y: 2,
                width: 20,
                height: 3,
            },
            col_idx: 0,
            row_idx: 0,
        }];
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 3,
            pr_row: None,
        });

        handle_kanban_mouse(&mut app, left_click(5, 2));

        let p = app.popover.as_ref().expect("popover stays open");
        assert_eq!(p.task_id, "task-1");
        assert_eq!(p.scroll, 3, "click must not touch the scroll offset");
        assert_eq!(app.selected_column, 1, "board selection untouched");
        assert_eq!(app.selected_row, 2);
    }

    #[test]
    fn default_kanban_chords_dispatch_to_expected_methods() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = KanbanApp::new("demo");

        // Navigation
        handle_kanban_key(&mut app, key(KeyCode::Left), &km);
        handle_kanban_key(&mut app, key(KeyCode::Char('h')), &km);
        handle_kanban_key(&mut app, key(KeyCode::Right), &km);
        handle_kanban_key(&mut app, key(KeyCode::Char('l')), &km);
        handle_kanban_key(&mut app, key(KeyCode::Up), &km);
        handle_kanban_key(&mut app, key(KeyCode::Char('k')), &km);
        handle_kanban_key(&mut app, key(KeyCode::Down), &km);
        handle_kanban_key(&mut app, key(KeyCode::Char('j')), &km);

        // Open popover (Enter and Space)
        handle_kanban_key(&mut app, key(KeyCode::Enter), &km);
        assert!(
            !app.popover_is_open(),
            "open_popover on an empty board is a no-op (no card selected)"
        );

        // Refresh — exercises the dispatch path without asserting an
        // observable side effect (refresh just reloads tasks).
        handle_kanban_key(&mut app, key(KeyCode::Char('r')), &km);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn reorder_up_fires_on_both_shift_up_and_capital_k() {
        // The dual binding the task notes called out: `K` and `Shift+Up`
        // must both reach `reorder_up`. We can't observe the call
        // directly without state, so we check that the dispatcher
        // resolves the chord — both must dispatch via `km.kanban`.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();

        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('K'), KeyModifiers::SHIFT)).unwrap()),
            Some(KanbanAction::ReorderUp)
        );
        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Up, KeyModifiers::SHIFT)).unwrap()),
            Some(KanbanAction::ReorderUp)
        );
        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('J'), KeyModifiers::SHIFT)).unwrap()),
            Some(KanbanAction::ReorderDown)
        );
        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Down, KeyModifiers::SHIFT)).unwrap()),
            Some(KanbanAction::ReorderDown)
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn popover_swallows_global_chords() {
        // Acceptance criterion: Ctrl+P while popover is open does NOT
        // open the palette. The popover dispatcher uses km.popover only.
        // We can't open the palette from in-process (tmux owns Ctrl+P
        // globally), but the contract under test is "no global side
        // effect" — we verify the popover dispatcher only consults
        // km.popover by checking that a global chord (Alt+Z) does not
        // close the popover, while a bound popover chord (Esc) does.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();

        let mut app = KanbanApp::new("demo");
        app.popover = Some(TaskPopover {
            task_id: "task-1".into(),
            scroll: 0,
            pr_row: None,
        });
        assert!(app.popover_is_open());

        // Alt+Z (a `km.global` chord) must NOT close the popover.
        handle_popover_key(
            &mut app,
            key_with(KeyCode::Char('z'), KeyModifiers::ALT),
            &km,
        );
        assert!(app.popover_is_open(), "Alt+Z must not close the popover");

        // Ctrl+P likewise.
        handle_popover_key(
            &mut app,
            key_with(KeyCode::Char('p'), KeyModifiers::CONTROL),
            &km,
        );
        assert!(app.popover_is_open(), "Ctrl+P must not close the popover");

        // Esc — a `km.popover` chord — closes.
        handle_popover_key(&mut app, key(KeyCode::Esc), &km);
        assert!(!app.popover_is_open(), "Esc closes the popover");

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn popover_move_chords_dispatch_to_move_actions() {
        // Same capital H / L the board's move_card_* uses, plus the
        // shift+arrow pair, so the move gesture is one muscle memory
        // whether the popover is open or not.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();

        assert_eq!(
            km.popover
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('H'), KeyModifiers::SHIFT)).unwrap()),
            Some(PopoverAction::MoveLeft)
        );
        assert_eq!(
            km.popover
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Left, KeyModifiers::SHIFT)).unwrap()),
            Some(PopoverAction::MoveLeft)
        );
        assert_eq!(
            km.popover
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('L'), KeyModifiers::SHIFT)).unwrap()),
            Some(PopoverAction::MoveRight)
        );
        assert_eq!(
            km.popover
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Right, KeyModifiers::SHIFT)).unwrap()),
            Some(PopoverAction::MoveRight)
        );

        // Plain arrows / h / l stay unbound in the popover — nav must
        // not accidentally relocate a task while the user is reading.
        assert_eq!(km.popover.dispatch(crate::keymap::chord_from_event(key(KeyCode::Left)).unwrap()), None);
        assert_eq!(km.popover.dispatch(crate::keymap::chord_from_event(key(KeyCode::Right)).unwrap()), None);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn quit_global_chord_signals_outcome_quit() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = KanbanApp::new("demo");

        let out = handle_kanban_key(
            &mut app,
            key_with(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &km,
        );
        assert_eq!(out, Outcome::Quit);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn open_palette_global_chord_signals_outcome_open_palette() {
        // Ctrl+P is intercepted by tmux in production, but the dispatcher
        // still surfaces it as its own variant so a future move of the
        // palette inside the TUI doesn't need to re-plumb the handler.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = KanbanApp::new("demo");

        let out = handle_kanban_key(
            &mut app,
            key_with(KeyCode::Char('p'), KeyModifiers::CONTROL),
            &km,
        );
        assert_eq!(out, Outcome::OpenPalette);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn unbound_chord_falls_through_without_panicking() {
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        let mut app = KanbanApp::new("demo");

        let out = handle_kanban_key(&mut app, key(KeyCode::Char('x')), &km);
        assert_eq!(out, Outcome::Continue);

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn default_tab_chord_dispatches_to_cycle_workflow_filter() {
        // Acceptance criterion: a keybinding cycles through the
        // available workflows + an "All" state, going through the
        // KanbanAction enum (not the ad-hoc match the dropdown uses).
        // Tab is the default chord; this pins the route from the
        // dispatcher to the action so a future rebinding only changes
        // the chord, not the wiring.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let km = fresh_keymaps();
        assert_eq!(
            km.kanban.dispatch(crate::keymap::chord_from_event(key(KeyCode::Tab)).unwrap()),
            Some(KanbanAction::CycleWorkflowFilter)
        );

        // And the handler routes that action to the cycle method —
        // observe the side effect on `workflow_filter` via the
        // KanbanApp's pre-seeded default workflow.
        let mut app = KanbanApp::new("demo");
        assert!(app.workflow_filter.is_none(), "fresh app starts at All");
        handle_kanban_key(&mut app, key(KeyCode::Tab), &km);
        assert_eq!(
            app.workflow_filter.as_deref(),
            Some("default"),
            "Tab advances filter past All into the first loaded workflow"
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn project_override_move_card_left_to_an_alt_chord() {
        // Acceptance criterion: a project override of move_card_left
        // to an Alt chord (`alt-y`; `alt-h` is Focus Pane Left now) makes
        // Alt+Y fire MoveCardLeft and bare `H` no longer.
        let _g = ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let home = std::env::temp_dir().join(format!(
            "shelbi-kanban-handler-override-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&home).unwrap();
        std::env::set_var("SHELBI_HOME", &home);

        std::fs::write(
            home.join("keys.yaml"),
            "defaults:\n  kanban:\n    move_card_left: alt-y\n",
        )
        .unwrap();

        let (km, diags) = load_keymaps(None);
        assert!(diags.is_empty(), "{diags:?}");

        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('y'), KeyModifiers::ALT)).unwrap()),
            Some(KanbanAction::MoveCardLeft)
        );
        // Bare `H` is no longer the binding.
        assert_eq!(
            km.kanban
                .dispatch(crate::keymap::chord_from_event(key_with(KeyCode::Char('H'), KeyModifiers::SHIFT)).unwrap()),
            None
        );

        std::env::remove_var("SHELBI_HOME");
    }

    #[test]
    fn slash_types_a_search_that_narrows_the_board() {
        let mut app = KanbanApp::new("demo");
        let mut a = task_file("t-1", Column::from_status_id("todo"));
        a.task.title = "Restyle the palette".into();
        let b = task_file("t-2", Column::from_status_id("todo"));
        app.apply_board_data(shelbi_app::board::BoardRead {
            project: None,
            state_snapshot: None,
            workflows: Ok(vec![shelbi_core::default_workflow()]),
            project_statuses: Ok(shelbi_core::default_project_statuses()),
            board: shelbi_app::board::BoardOutcome::Warm {
                banner: None,
                base_tasks: vec![a, b],
            },
            estimates: None,
            sessions: None,
            membership: None,
        });
        let km = Keymaps::default();
        let press = |app: &mut KanbanApp, code: KeyCode| {
            handle_kanban_key(app, KeyEvent::from(code), &km);
        };
        press(&mut app, KeyCode::Char('/'));
        assert!(app.search_editing);
        for c in "pal".chars() {
            press(&mut app, KeyCode::Char(c));
        }
        let todo = app.all_columns.iter().position(|c| c.status_id == "todo").unwrap();
        let ids = |app: &KanbanApp| -> Vec<String> {
            app.column_tasks(todo).iter().map(|tf| tf.task.id.clone()).collect()
        };
        assert_eq!(ids(&app), ["t-1"]);
        // `j` while typing is part of the query, not a board move.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.search.query(), "palj");
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Enter);
        assert!(!app.search_editing, "Enter hands the keys back to the board");
        assert_eq!(ids(&app), ["t-1"], "and keeps the search");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.search.query(), "");
        assert_eq!(ids(&app), ["t-1", "t-2"]);
    }
}
