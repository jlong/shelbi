//! Jobs in a remote project's window (`job-pill-panel`): a pill from the
//! host's sidebar opens the host's job over its pane, live over the window's
//! own link.
//!
//! The host's relay, store, answers and job sessions are the real ones; the
//! job itself is `cat` ([`FarHost::run_job`]).

use super::*;

/// The open panel's job and what its terminal shows.
fn shows(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, want: &str) -> bool {
    let text = read(cx, h, |w, cx| w.offscreen_job_panel()?.read(cx).text(cx)?.1);
    text.is_some_and(|t| t.contains(want))
}

/// Read the host's jobs now, rather than when the panel next would.
fn read_now(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    update(cx, h, |w, _, cx| {
        if let Some(panel) = w.offscreen_job_panel() {
            panel.update(cx, |p, _| p.refresh());
        }
    });
}

fn status(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<String> {
    read(cx, h, |w, cx| w.offscreen_job_panel()?.read(cx).row().map(|r| r.status_label()))
}

#[gpui::test]
fn a_pill_opens_the_hosts_job_live_and_it_ends_there(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "j-lv", FarSims::None);
    let job = far.run_job("j1", "Far build", JobPlace::Orchestrator);
    job.print("compiling\r");
    feed_once(cx, h);
    let page = read(cx, h, |w, _| w.pane_home());
    click_on(cx, h, "job-pill-j1");
    until(cx, h, "the host's output", |cx| shows(cx, h, "compiling"));
    assert_eq!(read(cx, h, |w, _| w.pane_home()), page, "over the page");
    job.print("linking\r");
    until(cx, h, "what it prints next", |cx| shows(cx, h, "linking"));

    // The link drops: the panel keeps what it had, and has the job again
    // once the host answers.
    far.cut_link();
    read_now(cx, h);
    cx.executor().advance_clock(Duration::from_millis(250));
    draw(cx, h);
    assert!(read(cx, h, |w, _| w.offscreen_job_panel()).is_some() && status(cx, h).is_some());
    far.restore_link();
    // As the window's own watch on the host does.
    far.link.connect(&|| Ok(())).expect("the host answers again");
    job.print("signing\r");
    until(cx, h, "it is live again", |cx| {
        read_now(cx, h);
        shows(cx, h, "signing")
    });

    // It ends there: no pill, and the panel says how it went.
    job.finish(3);
    feed_once(cx, h);
    assert!(bounds_in(cx, h, "job-pill-j1").is_none());
    until(cx, h, "the result", |cx| {
        read_now(cx, h);
        status(cx, h).as_deref() == Some("Failed · exit 3")
    });
    assert!(shows(cx, h, "signing"), "over its output");
}

#[gpui::test]
fn cancel_stops_the_job_on_the_host(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "j-cn", FarSims::None);
    let _job = far.run_job("j1", "Far build", JobPlace::Orchestrator);
    feed_once(cx, h);
    click_on(cx, h, "job-pill-j1");
    until(cx, h, "its row", |cx| status(cx, h).as_deref() == Some("Running"));
    click_on(cx, h, "job-sheet-cancel");
    until(cx, h, "canceled", |cx| {
        read_now(cx, h);
        status(cx, h).as_deref() == Some("Canceled")
    });
    let left = shelbi_state::awareness::read_awareness(PROJECT).unwrap().jobs;
    assert!(left.is_empty(), "gone from the host's store: {left:?}");
}

/// The Jobs screen in that window lists the host's jobs, and opens them.
#[gpui::test]
fn the_jobs_screen_lists_the_hosts(cx: &mut TestAppContext) {
    let (_f, far, _scratch, h) = remote(cx, "j-sc", FarSims::None);
    let job = far.run_job("j1", "Far build", JobPlace::Orchestrator);
    job.print("compiling\r");
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.perform(HostCall::ShowView(View::Jobs), window, cx)
    });
    until(cx, h, "the job's row", |cx| bounds_in(cx, h, "job-row-j1").is_some());
    click_on(cx, h, "job-row-j1");
    until(cx, h, "its output", |cx| {
        let text = read(cx, h, |w, cx| w.offscreen_jobs(cx)?.read(cx).panel().read(cx).text(cx)?.1);
        text.is_some_and(|t| t.contains("compiling"))
    });
}
