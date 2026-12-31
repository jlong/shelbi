//! The running jobs along the bottom of the pane they belong to
//! (`pane-job-pills`): whose pane, what they do to its layout, and the click.

use chrono::Utc;
use shelbi_app::view::RunningJob;
use shelbi_state::awareness::{
    record_finished_jobs, update_awareness, Job, JobKind, JobPlace, JobRecord, JobStarter, JobStatus,
};

use super::super::super::window_tests::click_in;
use super::*;

/// Job `id`, called `label`, started by the orchestrator, or by workspace
/// `by`'s worker for [`task_of`] it.
fn running(id: &str, label: &str, by: Option<&str>) -> RunningJob {
    match by {
        Some(workspace) => for_task(id, label, workspace, &task_of(workspace)),
        None => RunningJob { started_in: Some(JobPlace::Orchestrator), ..nobodys(id, label) },
    }
}

/// The issue `workspace` works on in these tests, unless one says otherwise.
fn task_of(workspace: &str) -> String {
    format!("{workspace}-task")
}

/// Job `id` started by `workspace`'s worker for `task`.
fn for_task(id: &str, label: &str, workspace: &str, task: &str) -> RunningJob {
    let by = JobStarter { workspace: workspace.into(), agent: Some("developer".into()), task: Some(task.into()) };
    RunningJob { started_by: Some(by), ..nobodys(id, label) }
}

/// Job `id` started in split pane `pane`.
fn in_pane(id: &str, label: &str, pane: &PaneId) -> RunningJob {
    RunningJob { started_in: Some(JobPlace::Pane(pane.to_string())), ..nobodys(id, label) }
}

/// Job `id`, which doesn't say who started it.
fn nobodys(id: &str, label: &str) -> RunningJob {
    RunningJob { id: id.into(), label: label.into(), started_by: None, started_in: None }
}

/// Workspace `name` works on `task` from the hub's next sidebar on.
fn works_on(cx: &mut TestAppContext, h: Win, name: &str, task: Option<&str>) {
    update(cx, h, |w, _, _| {
        let row = w.model.workspaces.iter_mut().find(|r| r.name == name).unwrap();
        row.current_task = task.map(str::to_string);
    });
}

/// The hub's next sidebar has `jobs` running.
fn jobs(cx: &mut TestAppContext, h: Win, jobs: &[RunningJob]) {
    update(cx, h, |w, window, cx| {
        let mut model = w.model.clone();
        model.active_jobs = jobs.len();
        model.running_jobs = jobs.to_vec();
        w.apply_feed(FeedEvent::Snapshot(Box::new(Snapshot { sidebar: Some(model), ..Default::default() })), window, cx);
    });
    draw(cx, h);
}

/// Which of jobs j1 to j9 have a pill on screen, in any pane.
fn anywhere(cx: &mut TestAppContext, h: Win) -> Vec<String> {
    let ids: Vec<String> = (1..10).map(|n| format!("j{n}")).collect();
    ids.into_iter().filter(|id| bounds_in(cx, h, leak(format!("job-pill-{id}"))).is_some()).collect()
}

/// [`anywhere`], with the main pane's row there only with pills in it. For a
/// page with no jobs in its splits.
fn shown(cx: &mut TestAppContext, h: Win) -> Vec<String> {
    let pills = anywhere(cx, h);
    assert_eq!(bounds_in(cx, h, "job-pills").is_some(), !pills.is_empty(), "a row only with pills in it");
    pills
}

/// Each job is on the pane it was started from and no other, there while it
/// runs, and a pane with none has no row under it.
#[gpui::test]
fn each_pane_has_its_own_running_jobs(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = pages(cx);
    update(cx, h, |w, _, _| {
        let slot = w.model.reviews[0].workspace.clone();
        assert!(slot.is_some(), "r-1 is loaded on a slot");
        w.model.reviews[1].workspace = None;
    });
    let slot = read(cx, h, |w, _| w.model.reviews[0].workspace.clone()).unwrap();
    for name in ["one", "two"] {
        works_on(cx, h, name, Some(&task_of(name)));
    }
    assert!(shown(cx, h).is_empty(), "nothing runs");
    let area = bounds_in(cx, h, "main-area").unwrap();
    let all = [
        running("j1", "Desktop build", None),
        running("j2", "one's tests", Some("one")),
        running("j3", "Watch CI", None),
        running("j4", "two's tests", Some("two")),
        for_task("j5", "review build", &slot, "r-1"),
        nobodys("j6", "from the user's own shell"),
    ];
    jobs(cx, h, &all);
    assert_eq!(shown(cx, h), ["j1", "j3"], "the orchestrator's");
    let (row, first, second) = (
        bounds_in(cx, h, "job-pills").unwrap(),
        bounds_in(cx, h, "job-pill-j1").unwrap(),
        bounds_in(cx, h, "job-pill-j3").unwrap(),
    );
    assert_eq!((row.left(), row.right(), row.bottom()), (area.left(), area.right(), area.bottom()), "along its bottom");
    assert_eq!(first.top(), second.top(), "side by side");
    assert!(first.right() < second.left() && first.left() > area.left(), "oldest first");

    for (page, want) in [
        (ws("one"), vec!["j2"]),
        (ws("two"), vec!["j4"]),
        (rv("r-1"), vec!["j5"]),
        (rv("r-2"), vec![]),
        (Page::Issues, vec![]),
        (Page::Docs, vec![]),
        (Page::Jobs, vec![]),
        (Page::Orchestrator, vec!["j1", "j3"]),
    ] {
        go(cx, h, &page);
        assert_eq!(shown(cx, h), want, "{page:?}");
    }

    // One settles, then the other.
    jobs(cx, h, &all[1..]);
    assert_eq!(shown(cx, h), ["j3"]);
    jobs(cx, h, &all[1..2]);
    assert!(shown(cx, h).is_empty(), "no empty row");
}

/// A job outlives the issue it was started for: the workspace's next issue
/// doesn't take it over, and neither does the next review on its slot.
#[gpui::test]
fn a_reused_workspace_doesnt_show_the_last_ones_jobs(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = pages(cx);
    let slot = read(cx, h, |w, _| w.model.reviews[0].workspace.clone()).expect("r-1 is loaded on a slot");
    let all = [
        for_task("j1", "A's tests", "one", "issue-a"),
        for_task("j2", "B's tests", "one", "issue-b"),
        for_task("j3", "the last review's build", &slot, "r-0"),
        for_task("j4", "r-1's build", &slot, "r-1"),
    ];
    for (task, want) in [(Some("issue-a"), vec!["j1"]), (Some("issue-b"), vec!["j2"]), (None, vec![])] {
        works_on(cx, h, "one", task);
        jobs(cx, h, &all);
        go(cx, h, &ws("one"));
        assert_eq!(shown(cx, h), want, "one works on {task:?}");
        for page in [ws("two"), Page::Orchestrator] {
            go(cx, h, &page);
            assert!(shown(cx, h).is_empty(), "{page:?}: a job nobody has now isn't its");
        }
    }
    go(cx, h, &rv("r-1"));
    assert_eq!(shown(cx, h), ["j4"]);
}

/// A job started in a split pane, by its agent or its shell, is on that pane:
/// not on the page's, nor on another split's. Closed, the pane takes the pill
/// with it.
#[gpui::test]
fn a_split_panes_jobs_are_on_that_pane(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = pages(cx);
    let (first, second) = (shell_pane(cx, h), shell_pane(cx, h));
    let region = |id: &PaneId| leak(format!("pane-{id}"));
    let before = bounds_in(cx, h, region(&first)).unwrap();
    jobs(cx, h, &[in_pane("j1", "Pane build", &first), running("j2", "Watch CI", None)]);
    assert_eq!(anywhere(cx, h), ["j1", "j2"]);
    let (pane, main) = (bounds_in(cx, h, region(&first)).unwrap(), bounds_in(cx, h, "pane-main").unwrap());
    assert_eq!(pane, before, "the pane keeps its size");
    let row = bounds_in(cx, h, leak(format!("job-pills-{first}"))).unwrap();
    assert_eq!((row.left(), row.right(), row.bottom()), (pane.left(), pane.right(), pane.bottom()), "along its bottom");
    assert!(pane.contains(&bounds_in(cx, h, "job-pill-j1").unwrap().center()));
    assert!(main.contains(&bounds_in(cx, h, "job-pill-j2").unwrap().center()), "the orchestrator's stays its own");
    assert!(bounds_in(cx, h, leak(format!("job-pills-{second}"))).is_none(), "no empty row in the other");

    // Its terminal ends above them.
    let view = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[&first].view.read(cx).pane().unwrap().clone());
    let (grid, ..) = view.read_with(cx, |p, _| p.last_frame()).expect("it is drawn");
    assert!(grid.bottom() <= row.top(), "{grid:?} over {row:?}");

    // On another page neither shows; back on this one the pane has it again.
    go(cx, h, &ws("one"));
    assert!(anywhere(cx, h).is_empty());
    go(cx, h, &Page::Orchestrator);
    assert_eq!(anywhere(cx, h), ["j1", "j2"]);

    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &first, window, cx)
    });
    draw(cx, h);
    draw(cx, h);
    assert_eq!(anywhere(cx, h), ["j2"], "nobody else takes it over");
}

/// In a split the pills are in the page's own pane, inside it however narrow
/// it is, and the shell beside it keeps its size.
#[gpui::test]
fn the_pills_stay_in_their_pane_of_a_split(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    let region = leak(format!("pane-{shell}"));
    let beside = bounds_in(cx, h, region).unwrap();
    let long = "Build every crate, the desktop app and the site, then run all of their tests";
    jobs(cx, h, &[running("j1", long, None), running("j2", long, None), running("j3", long, None)]);
    assert_eq!(bounds_in(cx, h, region).unwrap(), beside, "the shell's pane is as it was");

    // As narrow as the main pane goes.
    for _ in 0..40 {
        chord(cx, h, PaneCommand::Resize(Direction::Left));
    }
    let main = bounds_in(cx, h, "pane-main").unwrap();
    assert!(main.size.width < px(420.0), "narrow: {main:?}");
    assert_eq!(shown(cx, h), ["j1", "j2", "j3"], "each has a pill");
    let (row, first, second) = (
        bounds_in(cx, h, "job-pills").unwrap(),
        bounds_in(cx, h, "job-pill-j1").unwrap(),
        bounds_in(cx, h, "job-pill-j2").unwrap(),
    );
    assert_eq!((row.left(), row.right(), row.bottom()), (main.left(), main.right(), main.bottom()));
    assert!(row.size.height < px(48.0), "one line: {row:?}");
    assert!(first.right() < main.right(), "the first is whole: {first:?} in {main:?}");
    assert!(second.left() < main.right(), "the next shows there is more");

    // What doesn't fit scrolls into view.
    let at = row.center();
    vcx(cx, h).simulate_event(gpui::ScrollWheelEvent {
        position: at,
        delta: gpui::ScrollDelta::Pixels(point(px(-2000.0), px(0.0))),
        ..Default::default()
    });
    let last = bounds_in(cx, h, "job-pill-j3").unwrap();
    assert!(last.right() <= main.right() && last.left() >= main.left(), "{last:?} in {main:?}");

    // The shell zoomed over the page hides its pills with it.
    chord(cx, h, PaneCommand::Zoom);
    assert!(shown(cx, h).is_empty(), "zoomed");
}

/// Another project's jobs are its own, whatever its workspaces are called.
#[gpui::test]
fn a_project_switch_changes_the_pills_with_it(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = pages(cx);
    works_on(cx, h, "one", Some(&task_of("one")));
    let alphas = [running("j1", "alpha's build", None), running("j2", "alpha's tests", Some("one"))];
    jobs(cx, h, &alphas);
    assert_eq!(shown(cx, h), ["j1"]);
    let switch = |cx: &mut TestAppContext, to: &'static str| {
        update(cx, h, |w, window, cx| w.switch_to(to, window, cx));
        draw(cx, h);
        draw(cx, h);
    };
    switch(cx, "beta");
    rows(cx, h, &["one"], &[]);
    works_on(cx, h, "one", Some(&task_of("one")));
    for page in [Page::Orchestrator, ws("one")] {
        go(cx, h, &page);
        assert!(shown(cx, h).is_empty(), "{page:?}: beta runs nothing");
    }
    jobs(cx, h, &[running("j3", "beta's tests", Some("one"))]);
    assert_eq!(shown(cx, h), ["j3"]);
    switch(cx, "alpha");
    for page in [ws("one"), Page::Orchestrator] {
        go(cx, h, &page);
        assert!(shown(cx, h).is_empty(), "{page:?}: beta's job stayed behind, alpha's sidebar isn't read yet");
    }
    rows(cx, h, &["one", "two"], &[]);
    works_on(cx, h, "one", Some(&task_of("one")));
    jobs(cx, h, &alphas);
    assert_eq!(shown(cx, h), ["j1"]);
    go(cx, h, &ws("one"));
    assert_eq!(shown(cx, h), ["j2"]);
}

/// A home whose project alpha has jobs in its store.
fn job_home() -> shelbi_app::settings::agents::fixture::Home {
    shelbi_app::settings::agents::fixture::Home::new("dt-job-pills", "alpha", crate::test_env::lock())
}

/// Command job `id` in alpha's store, having printed `out`.
fn stored(id: &str, out: &str) -> Job {
    let log = shelbi_state::awareness::job_output_path("alpha", id).unwrap();
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(log, format!("{out}\n")).unwrap();
    Job {
        id: id.into(),
        kind: JobKind::Command,
        target: "make".into(),
        label: Some(format!("{id}'s label")),
        started_at: Utc::now() - chrono::Duration::minutes(1),
        runner_pid: None,
        estimate: None,
        next_alert_at: None,
        started_by: None,
        started_in: None,
        remote: None,
    }
}

fn store(list: Vec<Job>) {
    update_awareness("alpha", |s| {
        s.jobs = list;
        Ok(())
    })
    .unwrap()
}

/// The job whose panel is open over a pane.
fn panel(cx: &mut TestAppContext, h: Win) -> Option<String> {
    draw(cx, h);
    read(cx, h, |w, cx| w.offscreen_job_panel()?.read(cx).open_job().map(str::to_string))
}

/// Draw until the panel's job shows `want` in its terminal.
fn panel_shows(cx: &mut TestAppContext, h: Win, want: &str) -> bool {
    until(cx, h, |cx| {
        let text = read(cx, h, |w, cx| w.offscreen_job_panel()?.read(cx).text(cx)?.1);
        text.is_some_and(|t| t.contains(want))
    })
}

fn until(cx: &mut TestAppContext, h: Win, mut done: impl FnMut(&mut TestAppContext) -> bool) -> bool {
    for _ in 0..500 {
        draw(cx, h);
        if done(cx) {
            return true;
        }
        // The panel's poll is on the executor's clock, its reads on a thread.
        cx.executor().advance_clock(Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(10));
    }
    false
}

/// Let its slide finish, in or out.
fn slid(cx: &mut TestAppContext, h: Win) {
    draw(cx, h);
    cx.executor().advance_clock(crate::views::column_swap::SLIDE * 2);
    cx.run_until_parked();
    draw(cx, h);
}

/// What has the keyboard.
fn keyboard(cx: &mut TestAppContext, h: Win) -> Option<gpui::FocusHandle> {
    update(cx, h, |_, window, cx| window.focused(cx))
}

fn in_panel(cx: &mut TestAppContext, h: Win) -> bool {
    update(cx, h, |w, window, cx| w.job_panel_has_keys(window, cx))
}

fn click_at(cx: &mut TestAppContext, h: Win, at: gpui::Point<gpui::Pixels>) {
    vcx(cx, h).simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

/// On the orchestrator, a workspace and a review slot: the panel opens over
/// the page, which stays with its place in the sidebar, and takes the
/// keyboard until it is closed.
#[gpui::test]
fn a_pill_opens_its_jobs_panel_over_the_page_it_is_on(cx: &mut TestAppContext) {
    let _home = job_home();
    store(["j1", "j2", "j3"].map(|id| stored(id, &format!("{id} printed this"))).to_vec());
    let (_f, h, _, _s) = pages(cx);
    let slot = read(cx, h, |w, _| w.model.reviews[0].workspace.clone()).expect("r-1 is loaded on a slot");
    works_on(cx, h, "one", Some(&task_of("one")));
    let all = [running("j1", "orch's", None), running("j2", "one's", Some("one")), for_task("j3", "review's", &slot, "r-1")];
    jobs(cx, h, &all);
    for (page, id, pill) in
        [(Page::Orchestrator, "j1", "job-pill-j1"), (ws("one"), "j2", "job-pill-j2"), (rv("r-1"), "j3", "job-pill-j3")]
    {
        go(cx, h, &page);
        assert!(read(cx, h, |w, _| w.offscreen_job_panel()).is_none(), "{page:?}: nothing reads before a click");
        let area = bounds_in(cx, h, "main-area").unwrap();
        let row = bounds_in(cx, h, "job-pills").unwrap();
        let (selected, keys_were) = (read(cx, h, |w, cx| w.selected(cx)), keyboard(cx, h));
        assert!(selected.is_some() && keys_were.is_some());

        click_in(cx, h, pill);
        assert_eq!(panel(cx, h).as_deref(), Some(id), "{page:?}: at once");
        assert_eq!(at(cx, h).as_ref(), Some(&page), "the page stays");
        assert_eq!(read(cx, h, |w, cx| w.selected(cx)), selected, "and its row in the sidebar");
        assert!(in_panel(cx, h), "{page:?}: it has the keyboard");
        assert!(panel_shows(cx, h, &format!("{id} printed this")));
        slid(cx, h);
        let sheet = bounds_in(cx, h, "job-sheet").unwrap();
        let edge = px(crate::views::floating_pane::EDGE);
        assert_eq!((sheet.top(), sheet.right()), (area.top() + edge, area.right() - edge), "{page:?}");
        assert_eq!(sheet.bottom(), row.top() - edge, "clear of the pills");
        assert_eq!(bounds_in(cx, h, "job-pills").unwrap(), row, "which stay where they were");
        assert!(bounds_in(cx, h, "job-sheet-cancel").is_some() && bounds_in(cx, h, "job-sheet-status").is_some());

        // The palette takes the keyboard for a while, and gives it back.
        update(cx, h, |w, window, cx| w.open_palette(window, cx));
        keys(cx, h, "escape");
        assert!(in_panel(cx, h) && panel(cx, h).is_some(), "Escape was the palette's");

        // ✕ on one page, Escape on the others.
        if page == Page::Orchestrator {
            click_in(cx, h, "job-sheet-close");
        } else {
            keys(cx, h, "escape");
        }
        assert_eq!(panel(cx, h), None);
        assert_eq!(keyboard(cx, h), keys_were, "{page:?}: the keyboard is the page's again");
        assert!(bounds_in(cx, h, "job-sheet-closing").is_some(), "it slides out");
        slid(cx, h);
        assert!(bounds_in(cx, h, "job-sheet-closing").is_none());
        assert!(read(cx, h, |w, _| w.offscreen_job_panel()).is_none(), "gone, and its reads with it");
        assert_eq!(at(cx, h).as_ref(), Some(&page));
    }
}

/// Over a split pane it is inside that pane, whose session keeps its size,
/// its scroll and its connection under it. Another pill shows its job there;
/// the open job's closes it.
#[gpui::test]
fn a_split_panes_pill_opens_the_panel_over_that_pane(cx: &mut TestAppContext) {
    let _home = job_home();
    store(["j1", "j2", "j3"].map(|id| stored(id, &format!("{id} printed this"))).to_vec());
    let (_f, h, state, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    let region = leak(format!("pane-{shell}"));
    jobs(cx, h, &[in_pane("j1", "one", &shell), in_pane("j2", "two", &shell), running("j3", "three", None)]);
    for n in 0..200 {
        state.output(&shell, &format!("line {n}\r\n"));
    }
    cx.run_until_parked();
    draw(cx, h);
    let pane = bounds_in(cx, h, region).unwrap();
    let view = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[&shell].view.read(cx).pane().unwrap().clone());
    let (grid, ..) = view.read_with(cx, |p, _| p.last_frame()).expect("it is drawn");
    let over = grid.origin + point(px(40.0), px(40.0));
    // Nothing is hovered until the pointer moves: the last input was a key.
    vcx(cx, h).simulate_mouse_move(over, None, gpui::Modifiers::none());
    vcx(cx, h).simulate_event(gpui::ScrollWheelEvent {
        position: over,
        delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(300.0))),
        ..Default::default()
    });
    let session = |cx: &mut TestAppContext| {
        draw(cx, h);
        let (frame, rows) = view.read_with(cx, |p, _| (p.last_frame().map(|(b, size, ..)| (b, size)), p.shown_rows()));
        (frame, rows, state.connects(&shell), state.resizes())
    };
    // The split's own resize goes out a moment after its slide.
    slid(cx, h);
    slid(cx, h);
    let before = session(cx);
    assert!(before.0.is_some() && !before.1.iter().any(|r| r == "line 199"), "scrolled back: {:?}", before.1);

    // On the first click, though the pane isn't the focused one.
    let main = bounds_in(cx, h, "pane-main").unwrap();
    click_at(cx, h, main.center());
    assert!(!pane_has_keys(cx, h, &shell), "the main pane has the keyboard");
    click_in(cx, h, "job-pill-j1");
    assert_eq!(panel(cx, h).as_deref(), Some("j1"));
    assert_eq!((focused(cx, h), in_panel(cx, h)), (shell.clone(), true));
    slid(cx, h);
    let sheet = bounds_in(cx, h, "job-sheet").unwrap();
    assert!(pane.contains(&sheet.origin) && sheet.right() < pane.right(), "{sheet:?} in {pane:?}");
    assert!(sheet.bottom() < bounds_in(cx, h, "job-pill-j1").unwrap().top());
    assert_eq!(session(cx), before, "the session under it is as it was");

    // Another's, in the same place without sliding again.
    click_in(cx, h, "job-pill-j2");
    assert_eq!(panel(cx, h).as_deref(), Some("j2"));
    assert_eq!(bounds_in(cx, h, "job-sheet").unwrap(), sheet);
    assert!(panel_shows(cx, h, "j2 printed this") && in_panel(cx, h));
    // Its own closes it.
    click_in(cx, h, "job-pill-j2");
    assert_eq!(panel(cx, h), None);
    assert!(pane_has_keys(cx, h, &shell), "the shell has the keyboard again");
    // Opened again before it has slid out, it stays.
    click_in(cx, h, "job-pill-j1");
    slid(cx, h);
    assert_eq!(panel(cx, h).as_deref(), Some("j1"));
    assert_eq!(session(cx), before);

    // The other pane's pill moves it there, and only there.
    click_in(cx, h, "job-pill-j3");
    slid(cx, h);
    assert_eq!(panel(cx, h).as_deref(), Some("j3"));
    let sheet = bounds_in(cx, h, "job-sheet").unwrap();
    assert!(main.contains(&sheet.origin) && sheet.right() < main.right(), "{sheet:?} in {main:?}");
    assert!(!pane_has_keys(cx, h, &shell) && in_panel(cx, h));

    // The keyboard goes where the user presses, the panel staying up: to the
    // other pane, back into the panel, and Escape is whoever's has it.
    click_at(cx, h, pane.center());
    assert!(pane_has_keys(cx, h, &shell) && panel(cx, h).is_some());
    assert_eq!(session(cx), before);
    keys(cx, h, "escape");
    assert_eq!(panel(cx, h).as_deref(), Some("j3"), "the shell's Escape");
    click_in(cx, h, "job-sheet-title");
    assert!(in_panel(cx, h) && focused(cx, h) == main_id(cx, h));
    keys(cx, h, "escape");
    assert_eq!(panel(cx, h), None);
    assert_eq!(state.resizes(), before.3, "nothing was ever resized for it");
}

/// As narrow as a pane goes, the panel is as wide as it has room for.
#[gpui::test]
fn the_panel_shrinks_into_a_narrow_pane(cx: &mut TestAppContext) {
    let _home = job_home();
    store(vec![stored("j1", "out")]);
    let (_f, h, _, _s) = pages(cx);
    let _shell = shell_pane(cx, h);
    for _ in 0..40 {
        chord(cx, h, PaneCommand::Resize(Direction::Left));
    }
    jobs(cx, h, &[running("j1", "one", None)]);
    click_in(cx, h, "job-pill-j1");
    slid(cx, h);
    let (sheet, main) = (bounds_in(cx, h, "job-sheet").unwrap(), bounds_in(cx, h, "pane-main").unwrap());
    let edge = px(crate::views::floating_pane::EDGE);
    assert_eq!((sheet.left(), sheet.right()), (main.left() + edge, main.right() - edge));
}

/// Its job ends: the pill goes, the panel stays and says how.
#[gpui::test]
fn the_panel_outlives_its_jobs_pill_and_shows_the_result(cx: &mut TestAppContext) {
    let _home = job_home();
    let job = stored("j1", "halfway");
    store(vec![job.clone()]);
    let (_f, h, _, _s) = pages(cx);
    let keys_were = keyboard(cx, h);
    jobs(cx, h, &[running("j1", "j1's label", None)]);
    click_in(cx, h, "job-pill-j1");
    assert!(panel_shows(cx, h, "halfway"));

    let now = Utc::now();
    store(vec![]);
    let failed = JobRecord { exit_code: Some(3), ..JobRecord::finished(&job, JobStatus::Failed, now) };
    record_finished_jobs("alpha", vec![failed], now).unwrap();
    slid(cx, h);
    let sheet = bounds_in(cx, h, "job-sheet").unwrap();
    cx.update(|cx| cx.set_reduce_motion(false));
    jobs(cx, h, &[]);
    assert!(anywhere(cx, h).is_empty(), "no pill");
    // It takes the row's room without jumping there.
    let edge = px(crate::views::floating_pane::EDGE);
    let end = bounds_in(cx, h, "main-area").unwrap().bottom() - edge;
    let mut bottom = bounds_in(cx, h, "job-sheet").unwrap().bottom();
    assert_eq!(bottom, sheet.bottom(), "where it was, at first");
    let mut steps = 0;
    while bottom < end && steps < 60 {
        cx.executor().advance_clock(Duration::from_millis(16));
        let next = bounds_in(cx, h, "job-sheet").unwrap();
        assert!(next.bottom() >= bottom && next.bottom() <= end, "{:?} after {bottom:?}, to {end:?}", next.bottom());
        assert_eq!((next.origin, next.right()), (sheet.origin, sheet.right()), "only its bottom moves");
        (bottom, steps) = (next.bottom(), steps + 1);
    }
    assert!(bottom == end && steps > 3, "{bottom:?} of {end:?} in {steps} frames");
    let status = |cx: &mut TestAppContext| {
        read(cx, h, |w, cx| w.offscreen_job_panel().and_then(|p| p.read(cx).row().map(|r| r.status_label())))
    };
    update(cx, h, |w, _, cx| w.offscreen_job_panel().unwrap().update(cx, |p, _| p.refresh()));
    assert!(until(cx, h, |cx| status(cx).as_deref() == Some("Failed · exit 3")), "{:?}", status(cx));
    assert!(bounds_in(cx, h, "job-sheet-cancel").is_none(), "nothing to cancel");
    assert!(panel_shows(cx, h, "halfway") && in_panel(cx, h));
    keys(cx, h, "escape");
    assert_eq!((panel(cx, h), keyboard(cx, h)), (None, keys_were));
}

/// A job that finished between the sidebar's read and the click is found in
/// the history; one that is nowhere says so.
#[gpui::test]
fn a_pill_of_a_job_that_just_ended_still_opens(cx: &mut TestAppContext) {
    let _home = job_home();
    let (job, now) = (stored("j1", "all done"), Utc::now());
    record_finished_jobs("alpha", vec![JobRecord::finished(&job, JobStatus::Ok, now)], now).unwrap();
    let (_f, h, _, _s) = pages(cx);
    jobs(cx, h, &[running("j1", "one", None), running("j2", "two", None)]);
    click_in(cx, h, "job-pill-j1");
    assert!(panel_shows(cx, h, "all done"));
    click_in(cx, h, "job-pill-j2");
    let title = read(cx, h, |w, cx| w.offscreen_job_panel().unwrap().read(cx).title());
    assert_eq!(title.as_deref(), Some("j2 · two"), "by its pill's label");
    let said = |cx: &mut TestAppContext| read(cx, h, |w, cx| w.offscreen_job_panel().unwrap().read(cx).message());
    // The next read is a few real seconds off.
    let again = |cx: &mut TestAppContext| {
        update(cx, h, |w, _, cx| w.offscreen_job_panel().unwrap().update(cx, |p, _| p.refresh()))
    };
    assert!(until(cx, h, |cx| {
        again(cx);
        said(cx).as_deref() == Some(shelbi_app::jobs::GONE_TEXT)
    }));
}

/// It goes with what it is over, as an issue's pane does, and isn't there on
/// the way back: another page, another project, its split pane closing.
#[gpui::test]
fn the_panel_goes_when_its_page_or_pane_does(cx: &mut TestAppContext) {
    let _home = job_home();
    store(vec![stored("j1", "one"), stored("j2", "two")]);
    let (_f, h, _, _s) = pages(cx);
    let shell = shell_pane(cx, h);
    let both = [running("j1", "one", None), in_pane("j2", "two", &shell)];
    jobs(cx, h, &both);
    let gone = |cx: &mut TestAppContext| {
        draw(cx, h);
        read(cx, h, |w, _| w.offscreen_job_panel()).is_none()
    };
    for pill in ["job-pill-j1", "job-pill-j2"] {
        click_in(cx, h, pill);
        assert!(panel(cx, h).is_some());
        go(cx, h, &ws("one"));
        assert!(gone(cx), "{pill}: with its page");
        go(cx, h, &Page::Orchestrator);
        assert!(gone(cx), "{pill}: and it doesn't come back");
    }

    click_in(cx, h, "job-pill-j2");
    update(cx, h, |w, window, cx| {
        let at = w.pane_home().unwrap();
        w.pane_close(&at, &shell, window, cx)
    });
    draw(cx, h);
    assert!(gone(cx), "with its pane");
    assert!(keyboard(cx, h).is_some(), "the keyboard isn't lost with it");

    click_in(cx, h, "job-pill-j1");
    assert!(panel(cx, h).is_some());
    update(cx, h, |w, window, cx| w.switch_to("beta", window, cx));
    draw(cx, h);
    assert!(gone(cx), "with its project");
    update(cx, h, |w, window, cx| w.switch_to("alpha", window, cx));
    draw(cx, h);
    draw(cx, h);
    assert!(gone(cx));
}

/// Its width is the window's, like every floating pane's.
#[gpui::test]
fn a_drag_of_the_panels_edge_is_the_windows_width(cx: &mut TestAppContext) {
    let _home = job_home();
    store(vec![stored("j1", "one")]);
    let (_f, h, _, _s) = pages(cx);
    update(cx, h, |w, _, _| w.window_state.task_pane_width = 600.0);
    jobs(cx, h, &[running("j1", "one", None)]);
    click_in(cx, h, "job-pill-j1");
    slid(cx, h);
    assert_eq!(bounds_in(cx, h, "job-sheet").unwrap().size.width, px(600.0));
    let edge = bounds_in(cx, h, "job-sheet-resize").unwrap().center();
    let to = point(edge.x - px(100.0), edge.y);
    let mut v = vcx(cx, h);
    v.simulate_mouse_down(edge, gpui::MouseButton::Left, gpui::Modifiers::none());
    v.simulate_mouse_move(to, Some(gpui::MouseButton::Left), gpui::Modifiers::none());
    v.simulate_mouse_up(to, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(bounds_in(cx, h, "job-sheet").unwrap().size.width, px(700.0));
    assert_eq!(read(cx, h, |w, _| w.window_state.task_pane_width), 700.0);
}
