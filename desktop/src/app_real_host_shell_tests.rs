//! Remote shells against a real relay (`remote-shells`): the app's own ssh
//! connector and shared links, through the registry and a real window, onto
//! a host whose Shelbi is running. A shell tab opens there, splits, outlives
//! a dropped connection and closes. Ignored by default, as
//! [`super::real_host_tests`] is.
//!
//! ```sh
//! TMPDIR=/tmp SHELBI_REAL_HOST=devbox \
//!   SHELBI_REAL_HOST_DROP='…' SHELBI_REAL_HOST_RESTORE='…' \
//!   cargo test real_host_shells -- --ignored --nocapture
//! ```
//!
//! `DROP` and `RESTORE` are commands (run by `sh`) that take the connection
//! away and bring it back; without them that step is skipped. The only
//! sessions started and ended there are the test's own shells.

use std::time::{Duration, Instant};

use gpui::TestAppContext;
use shelbi_app::launch::machines::MachineStatus;
use shelbi_app::panes::{LaunchKind, PaneCommand, PaneId};

use super::machine_tests::reg;
use super::new_tab_tests::click;
use super::real_host_tests::{settle, switched_to};
use super::window_tests::{draw, read, tabs_of, update, vcx};
use super::*;
use crate::project_tabs::is_shell_tab;
use crate::views::overlay::OverlayEvent;
use crate::views::session_view::SessionPhase;

type Win = WindowHandle<ShelbiWindow>;

/// Real time and the window's own, until `done`.
fn wait(cx: &mut TestAppContext, h: Win, what: &str, mut done: impl FnMut(&mut TestAppContext) -> bool) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(60) {
        cx.executor().advance_clock(Duration::from_millis(100));
        cx.run_until_parked();
        draw(cx, h);
        if done(cx) {
            eprintln!("{what}: {:.1}s", start.elapsed().as_secs_f32());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}: {:?}", texts(cx, h));
}

fn panes(cx: &mut TestAppContext, h: Win) -> Vec<(PaneId, SessionPhase, String)> {
    read(cx, h, |w, cx| {
        let Some(set) = w.shown_panes() else {
            return Vec::new();
        };
        let ids: Vec<PaneId> = set.layout().panes().map(|(id, _)| id.clone()).collect();
        ids.into_iter()
            .filter_map(|id| {
                let view = set.sessions.get(&id)?.view.read(cx);
                let text = view.pane().map(|t| t.read(cx).terminal_text()).unwrap_or_default();
                Some((id, view.phase(), text))
            })
            .collect()
    })
}

fn texts(cx: &mut TestAppContext, h: Win) -> Vec<String> {
    panes(cx, h).into_iter().map(|(_, phase, text)| format!("{phase:?}: {}", text.trim())).collect()
}

fn live(cx: &mut TestAppContext, h: Win, n: usize) {
    wait(cx, h, "the shells", |cx| {
        let panes = panes(cx, h);
        panes.len() == n && panes.iter().all(|(_, phase, _)| *phase == SessionPhase::Live)
    });
}

/// Type `line` in the focused pane, and wait for it to show `answer`.
fn run(cx: &mut TestAppContext, h: Win, line: &str, answer: &str) {
    vcx(cx, h).simulate_input(line);
    vcx(cx, h).simulate_keystrokes("enter");
    wait(cx, h, line, |cx| {
        let focused = read(cx, h, |w, _| w.shown_panes().unwrap().layout().focused().clone());
        panes(cx, h).iter().any(|(id, _, text)| *id == focused && text.contains(answer))
    });
}

fn hook(var: &str) -> bool {
    let Ok(line) = std::env::var(var) else {
        eprintln!("{var} unset: skipped");
        return false;
    };
    assert!(std::process::Command::new("sh").args(["-c", &line]).status().unwrap().success(), "{line}");
    true
}

#[gpui::test]
#[ignore = "reaches SHELBI_REAL_HOST over ssh: cargo test real_host_shells -- --ignored"]
fn real_host_shells_open_split_outlive_a_drop_and_close(cx: &mut TestAppContext) {
    let Ok(host) = std::env::var("SHELBI_REAL_HOST") else {
        eprintln!("SHELBI_REAL_HOST unset: skipped");
        return;
    };
    cx.executor().allow_parking();
    let (_f, h, status) = switched_to(cx, &host, "shells");
    assert_eq!(status, MachineStatus::Connected, "{status:?}");
    super::new_tab_tests::launch_deps(cx);
    vcx(cx, h).simulate_resize(gpui::size(px(1600.0), px(1000.0)));
    update(cx, h, |w, window, cx| {
        w.tap = None;
        w.open_new_tab(window, cx)
    });
    draw(cx, h);
    click(cx, h, "launch-open-shell");
    let id = read(cx, h, |w, _| w.shell.clone()).expect("its tab, at once");
    live(cx, h, 1);
    eprintln!("tab: {}", read(cx, h, |w, _| w.shells[&id].label().to_string()));
    run(cx, h, "echo up-$((6*7)) in $PWD", "up-42 in /");
    run(cx, h, "cd /usr/lib && echo at-$((1+1))", "at-2");
    run(cx, h, "MARK=kept-$((40+2)); echo ok-$((1+2))", "ok-3");
    let first = read(cx, h, |w, _| w.shown_panes().unwrap().layout().focused().clone());

    // It splits there, both ways, in the focused pane's folder.
    for (cmd, n) in [(PaneCommand::SplitRight, 2), (PaneCommand::SplitDown, 3)] {
        vcx(cx, h).simulate_keystrokes(&crate::keys::test_keys::pane_spec(cmd));
        wait(cx, h, "the split", |cx| read(cx, h, |w, _| w.shown_panes().unwrap().layout().len() == n));
        update(cx, h, |w, window, cx| w.apply_overlay_event(OverlayEvent::LoadPane(LaunchKind::Shell), window, cx));
        live(cx, h, n);
        run(cx, h, "echo in-$PWD", "in-/usr/lib");
    }

    if hook("SHELBI_REAL_HOST_DROP") {
        wait(cx, h, "the drop", |cx| panes(cx, h).iter().all(|(_, phase, _)| *phase != SessionPhase::Live));
        assert!(read(cx, h, |w, _| w.shown_panes().unwrap().sessions.values().all(|s| s.ended.is_none())));
        assert!(hook("SHELBI_REAL_HOST_RESTORE"), "set both");
        live(cx, h, 3);
        // The same shells: the first still has what it was told.
        update(cx, h, |w, window, cx| {
            let at = w.pane_home().unwrap();
            w.panes.get_mut(&at).unwrap().layout.focus_pane(&first);
            w.focus_main_view(window, cx);
        });
        run(cx, h, "echo still-$MARK", "still-kept-42");
    }

    // Its tab closes, and nothing is left running there.
    let sessions = read(cx, h, |w, _| match &w.panes[&crate::panes::PaneHome::shell(&id)].machine {
        crate::panes::set::PaneMachine::Remote(far) => far.clone(),
        crate::panes::set::PaneMachine::Local => panic!("a shell on this Mac"),
    });
    let ids: Vec<PaneId> = panes(cx, h).into_iter().map(|(id, ..)| id).collect();
    update(cx, h, |w, window, cx| w.close_shell_tab(&id, window, cx));
    assert!(!tabs_of(cx, h).iter().any(|t| is_shell_tab(t)));
    wait(cx, h, "the end", |_| {
        ids.iter().all(|id| matches!(sessions.probe(id, None), Ok(crate::panes::store::Found::Gone(_))))
    });
    assert!(read(cx, h, |w, _| w.far_ends.owed().is_empty()));
    assert_eq!(settle(cx, &host, Duration::from_secs(1)), MachineStatus::Connected);
    assert!(reg(cx, |r| r.is_held(&host)));
}
