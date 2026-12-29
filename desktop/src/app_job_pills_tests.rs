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

/// The job whose sheet the Jobs screen has open.
fn sheet(cx: &mut TestAppContext, h: Win) -> Option<String> {
    draw(cx, h);
    read(cx, h, |w, cx| w.offscreen_jobs(cx)?.read(cx).sheet_text(cx).map(|(id, _)| id))
}

/// Draw until the Jobs screen has a sheet open, and say whose.
fn sheet_opens(cx: &mut TestAppContext, h: Win) -> Option<String> {
    for _ in 0..500 {
        if let Some(id) = sheet(cx, h) {
            return Some(id);
        }
        // The view's poll is on the executor's clock, its reads on a thread.
        cx.executor().advance_clock(Duration::from_millis(250));
        std::thread::sleep(Duration::from_millis(10));
    }
    None
}

/// A click shows the Jobs screen with that job open: the first time, over
/// another job left open there, and for one that has just finished.
#[gpui::test]
fn a_pill_opens_its_own_job_on_the_jobs_screen(cx: &mut TestAppContext) {
    let _home = shelbi_app::settings::agents::fixture::Home::new("dt-job-pills", "alpha", crate::test_env::lock());
    let now = Utc::now();
    let job = |id: &str, by: Option<&str>| Job {
        id: id.into(),
        kind: JobKind::Pid,
        target: "1".into(),
        label: Some(format!("{id}'s label")),
        started_at: now - chrono::Duration::minutes(1),
        runner_pid: None,
        estimate: None,
        next_alert_at: None,
        started_by: by.map(|ws| JobStarter { workspace: ws.into(), agent: None, task: Some(task_of(ws)) }),
        started_in: None,
        remote: None,
    };
    let store = |list: Vec<Job>| {
        update_awareness("alpha", |s| {
            s.jobs = list;
            Ok(())
        })
        .unwrap()
    };
    store(vec![job("j1", None), job("j2", None)]);
    let (_f, h, _, _s) = pages(cx);
    jobs(cx, h, &[running("j1", "j1's label", None), running("j2", "j2's label", None)]);

    click_in(cx, h, "job-pill-j2");
    assert_eq!(at(cx, h), Some(Page::Jobs));
    assert_eq!(sheet_opens(cx, h).as_deref(), Some("j2"), "before the screen had read anything");

    go(cx, h, &Page::Orchestrator);
    click_in(cx, h, "job-pill-j1");
    assert_eq!(at(cx, h), Some(Page::Jobs));
    assert_eq!(sheet(cx, h).as_deref(), Some("j1"), "at once, in place of j2");

    // j3 started since the screen's last read, and finished since the
    // sidebar's: it is in the history.
    works_on(cx, h, "one", Some(&task_of("one")));
    go(cx, h, &ws("one"));
    jobs(cx, h, &[running("j3", "j3's label", Some("one"))]);
    store(vec![]);
    record_finished_jobs("alpha", vec![JobRecord::finished(&job("j3", Some("one")), JobStatus::Ok, now)], now).unwrap();
    click_in(cx, h, "job-pill-j3");
    assert_ne!(sheet(cx, h).as_deref(), Some("j1"), "not the job that was open");
    assert_eq!(sheet_opens(cx, h).as_deref(), Some("j3"));

    // A split pane's, on the first click though the pane isn't focused.
    go(cx, h, &Page::Orchestrator);
    let pane = shell_pane(cx, h);
    let main = bounds_in(cx, h, "pane-main").unwrap().center();
    vcx(cx, h).simulate_click(main, gpui::Modifiers::none());
    draw(cx, h);
    assert!(!pane_has_keys(cx, h, &pane), "the main pane has the keyboard");
    store(vec![job("j4", None)]);
    jobs(cx, h, &[in_pane("j4", "j4's label", &pane)]);
    click_in(cx, h, "job-pill-j4");
    assert_eq!(at(cx, h), Some(Page::Jobs));
    assert_eq!(sheet_opens(cx, h).as_deref(), Some("j4"));
}
