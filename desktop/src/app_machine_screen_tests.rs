//! Every error state has its screen and action (`ms-machine-screens`, plan
//! `Plans/desktop-machine-switcher.md` sections 3.1 and 4.3): a window on a
//! remote machine that isn't up for it shows the machine's state in place of
//! its shell, with the one button that fits it, and always Switch to This
//! Mac. Catalog rows (section 9) 1, 2, 3, 4, 5, 6 and 8's first-connect half
//! (the held half is `machine_tests::a_stopped_far_daemon_is_red_and_starts_only_on_click`),
//! a link down past the grace (Try Now), and Change Host….
//!
//! Each window is restored onto the far project's tab, as at launch, so its
//! machine's first connect runs through the registry; [`FakeRemote::fail_host`]
//! makes that connect fail the way a real host would.

use gpui::TestAppContext;
use shelbi_app::launch::machines::{Dot, MachineError, MachineId, MachineStatus, RECONNECT_GRACE};
use shelbi_app::launch::setup::{DaemonRefresh, FakeInstaller, SetupPress};
use shelbi_app::launch::NativeCapability;

use super::machine_tests::{far_key, machines, open_far_in, reg, restored_on, status_of, tick, watch_with_clock, FAR};
use super::remote_tests::reach;
use super::window_tests::{draw, frame, open_at, read, shown, tabs_of, tearoff_fixture, update, vcx, Fixture};
use super::*;
use crate::links::staged_approval;
use crate::remote_fixture::{FarHost, HOST, PROJECT, USER};
use boot_view::{MachineAction, MachineScreen, MachineScreenKind};

/// A window restored onto devbox's far tab whose first connect fails with
/// `error` (its listing refuses, as ssh would), landed.
fn first_connect_fails(cx: &mut TestAppContext, tag: &str, error: RemoteError) -> (Fixture, FarHost, WindowHandle<ShelbiWindow>) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new(tag);
    reach(cx, &far);
    far.remote.fail_host(HOST, error);
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    draw(cx, a);
    draw(cx, a);
    (f, far, a)
}

fn screen(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> MachineScreen {
    read(cx, h, |w, cx| w.machine_screen(cx)).expect("the machine screen shows")
}

fn drawn(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) -> bool {
    draw(cx, h);
    vcx(cx, h).debug_bounds(selector).is_some()
}

/// Click `selector` on window `h` as the user would.
fn click(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, selector: &'static str) {
    draw(cx, h);
    let at = vcx(cx, h)
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
        .center();
    vcx(cx, h).simulate_click(at, gpui::Modifiers::none());
}

fn dot(cx: &mut TestAppContext) -> Dot {
    reg(cx, |r| r.dot(&MachineId::Host(HOST.into())))
}

/// Press the screen's button without letting anything run yet (a click
/// runs its work to the end): what the screen shows meanwhile.
fn press_without_running(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>, action: MachineAction) -> MachineScreen {
    cx.update(|cx| {
        h.update(cx, |w, window, cx| w.machine_click(boot_view::MachineClick::Action(action), window, cx))
            .unwrap()
    });
    screen(cx, h)
}

/// The screen every error shares: the tabs stay, and the way home shows.
fn assert_leaves_home_and_keeps_tabs(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) {
    assert!(drawn(cx, h, "machine-screen"));
    assert!(drawn(cx, h, "machine-screen-local"), "Switch to This Mac");
    assert!(drawn(cx, h, "tab-devbox:far"), "the tabs stay");
    assert_eq!(tabs_of(cx, h), [FAR]);
}

#[gpui::test]
fn an_unreachable_machine_turns_red_and_drops_to_recent_when_left(cx: &mut TestAppContext) {
    // Row 1.
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-unreachable");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    far.remote.fail_host(
        HOST,
        RemoteError::Unreachable {
            host: HOST.into(),
            reason: "ssh: Could not resolve hostname devbox".into(),
        },
    );
    let a = restored_on(cx, &f, &far_key(), 0);
    // On its way: Connecting, with the way home already there.
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::Connecting);
    assert_eq!(s.title, "Connecting to devbox…");
    assert!(s.body.iter().any(|l| l.contains("far opens here")), "{:?}", s.body);
    assert_eq!(s.action, None);
    assert_eq!(dot(cx), Dot::Yellow);
    cx.run_until_parked();

    // Red, with ssh's reason and Try Again.
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::Unreachable { retrying: false }));
    assert_eq!(dot(cx), Dot::Red);
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::Unreachable);
    assert_eq!(s.title, "Can’t reach devbox");
    assert!(s.body.iter().any(|l| l.contains("Could not resolve hostname devbox")), "{:?}", s.body);
    assert_eq!(s.action, Some(MachineAction::TryAgain));
    assert!(!s.change_host && !s.busy);
    assert_leaves_home_and_keeps_tabs(cx, a);
    assert!(drawn(cx, a, "machine-screen-action"));

    // No retry loop: nothing connects again on its own.
    let connects = reg(cx, |r| r.connects(HOST));
    assert_eq!(connects, 1);
    tick(cx, &clock, 5);
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no retry until Try Again");

    // Try Again: the button waits while it runs, the error stays until it
    // lands, and it lands red again.
    let s = press_without_running(cx, a, MachineAction::TryAgain);
    assert_eq!((s.kind, s.busy), (MachineScreenKind::Unreachable, true), "{s:?}");
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects + 1);
    assert!(!screen(cx, a).busy);

    // The window leaves: the machine drops back to recent (hollow).
    click(cx, a, "machine-screen-local");
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.machine.is_local()));
    assert_eq!(shown(cx, a), "alpha");
    assert!(read(cx, a, |w, cx| w.machine_screen(cx)).is_none());
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    assert_eq!(dot(cx), Dot::Hollow);
}

#[gpui::test]
fn a_refused_sign_in_is_red_until_sign_in_is_pressed(cx: &mut TestAppContext) {
    // Row 2.
    let refused = RemoteError::AuthFailed {
        host: HOST.into(),
        reason: "Permission denied (publickey,password)".into(),
        asked: true,
    };
    let clock = watch_with_clock(cx);
    let (_f, far, a) = first_connect_fails(cx, "msc-sign-in", refused);
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::SignIn { asked: true }));
    assert_eq!(dot(cx), Dot::Red);
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::SignIn);
    assert_eq!(s.title, "Sign in to devbox");
    assert_eq!(s.action, Some(MachineAction::SignIn));
    assert!(s.body.iter().any(|l| l.contains("ssh-copy-id devbox")), "{:?}", s.body);
    assert!(!s.change_host);
    assert_leaves_home_and_keeps_tabs(cx, a);

    // Nothing asks again on its own.
    let connects = reg(cx, |r| r.connects(HOST));
    tick(cx, &clock, 5);
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects, "no sign-in asked until Sign In");

    // Sign In: it connects again (the link may ask), and the project shows.
    far.remote.add_host(HOST, USER, &[(PROJECT, "~/Workspaces/far")]);
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.connects(HOST)), connects + 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert!(read(cx, a, |w, cx| w.machine_screen(cx)).is_none());
}

#[gpui::test]
fn a_host_needing_a_key_says_so_and_offers_change_host(cx: &mut TestAppContext) {
    // Row 3.
    let no_key = RemoteError::AuthFailed {
        host: HOST.into(),
        reason: "Permission denied (publickey)".into(),
        asked: false,
    };
    let (_f, far, a) = first_connect_fails(cx, "msc-no-key", no_key);
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::SignIn { asked: false }));
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::NeedsKey);
    assert_eq!(s.title, "devbox needs an SSH key");
    assert!(s.body.iter().any(|l| l.contains("add an SSH key") && l.contains("ssh-copy-id devbox")), "{:?}", s.body);
    assert_eq!(s.action, Some(MachineAction::TryAgain));
    assert!(s.change_host);
    assert_leaves_home_and_keeps_tabs(cx, a);
    assert!(drawn(cx, a, "machine-screen-action"));
    assert!(drawn(cx, a, "machine-screen-change-host"));
}

#[gpui::test]
fn an_untrusted_host_key_is_never_accepted(cx: &mut TestAppContext) {
    // Row 4.
    let opens = |far: &FarHost| far.link.opens();
    let (_f, far, a) = first_connect_fails(cx, "msc-host-key", RemoteError::HostKey { host: HOST.into() });
    let before = opens(&far);
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::HostKey));
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::HostKey);
    assert_eq!(s.title, "devbox’s host key isn’t trusted");
    assert!(s.body.iter().any(|l| l.contains("never accepts a host key")), "{:?}", s.body);
    assert_eq!(s.command.as_deref(), Some("ssh devbox"), "how to check it");
    assert_eq!(s.action, Some(MachineAction::TryAgain));
    assert!(s.change_host);
    assert_leaves_home_and_keeps_tabs(cx, a);
    assert!(drawn(cx, a, "copy-command-0"), "the command copies");

    // Try Again while the key is still refused: still red, still asking the
    // user to check it, and Shelbi accepted nothing (no connect, no channel).
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::HostKey));
    assert_eq!(screen(cx, a).kind, MachineScreenKind::HostKey);
    assert!(far.remote.connected().is_empty(), "no session connected");
    assert_eq!(opens(&far), before, "no channel opened");
}

#[gpui::test]
fn a_host_without_shelbi_shows_install(cx: &mut TestAppContext) {
    // Row 5 (the relay's exit 127 is `NoShelbi`: ms-model's
    // `classify_relay_exit_127_as_no_shelbi`).
    let (_f, far, a) = first_connect_fails(cx, "msc-no-shelbi", RemoteError::NoShelbi { host: HOST.into() });
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::NoShelbi));
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::NoShelbi);
    assert_eq!(s.title, "Shelbi isn’t installed on devbox");
    assert!(s.install);
    assert_eq!(s.action, Some(MachineAction::InstallShelbi));
    assert_eq!(s.body[1], "Installs Shelbi in ~/.shelbi/bin on devbox.");
    assert!(s.change_host);
    assert_leaves_home_and_keeps_tabs(cx, a);
    assert!(drawn(cx, a, "machine-screen-install"));

    // Installed, on the click: it connects and the tab opens.
    let remote = far.remote.clone();
    let installer = install_with(
        cx,
        FakeInstaller::default()
            .installs(DaemonRefresh::Current)
            .on_call(move |_| remote.add_host(HOST, USER, &[(PROJECT, "~/Workspaces/far")])),
    );
    draw(cx, a);
    cx.run_until_parked();
    assert!(installer.calls().is_empty(), "nothing installs without the click");
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    assert_eq!(installer.calls(), ["install devbox"]);
    draw(cx, a);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

/// Set what Install Shelbi and Update Shelbi run.
fn install_with(cx: &mut TestAppContext, installer: FakeInstaller) -> Arc<FakeInstaller> {
    let installer = Arc::new(installer);
    let set = installer.clone();
    cx.update(|cx| cx.set_global(crate::platform::launch::HostInstall(set)));
    installer
}

#[gpui::test]
fn an_install_that_loses_the_connection_says_so_and_tries_again(cx: &mut TestAppContext) {
    let (_f, far, a) = first_connect_fails(cx, "msc-install-drop", RemoteError::NoShelbi { host: HOST.into() });
    let dropped = "The connection dropped. Try again, it’s safe to repeat.";
    let remote = far.remote.clone();
    let tries = std::sync::atomic::AtomicUsize::new(0);
    let installer = install_with(
        cx,
        FakeInstaller::default().fails(dropped).installs(DaemonRefresh::Current).on_call(move |_| {
            if tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 1 {
                remote.add_host(HOST, USER, &[(PROJECT, "~/Workspaces/far")]);
            }
        }),
    );
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::SettingUp);
    assert_eq!(s.setup.as_ref().and_then(|f| f.message()).as_deref(), Some(dropped));
    assert!(s.change_host && s.install, "the other ways on are still there");
    assert!(drawn(cx, a, "host-setup-message"));
    assert_leaves_home_and_keeps_tabs(cx, a);

    click(cx, a, "host-setup-copy");
    let copied = cx.update(|cx| cx.read_from_clipboard().and_then(|c| c.text())).unwrap();
    assert!(copied.contains(dropped), "{copied}");

    click(cx, a, "host-setup-retry");
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(installer.calls(), ["install devbox", "install devbox"]);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

#[gpui::test]
fn a_cancelled_install_stops_and_connects_to_nothing(cx: &mut TestAppContext) {
    let (_f, far, a) = first_connect_fails(cx, "msc-install-cancel", RemoteError::NoShelbi { host: HOST.into() });
    let before = reg(cx, |r| r.connects(HOST));
    install_with(cx, FakeInstaller::default().installs(DaemonRefresh::Current));
    let s = press_without_running(cx, a, MachineAction::InstallShelbi);
    assert_eq!(s.kind, MachineScreenKind::SettingUp);
    assert!(s.setup.as_ref().unwrap().running() && !s.change_host);
    cx.update(|cx| {
        a.update(cx, |w, window, cx| w.machine_click(boot_view::MachineClick::Setup(SetupPress::Cancel), window, cx))
            .unwrap()
    });
    cx.run_until_parked();
    let s = screen(cx, a);
    let message = s.setup.as_ref().and_then(|f| f.message()).unwrap();
    assert!(message.starts_with("Stopped."), "{message}");
    assert!(drawn(cx, a, "host-setup-retry"));
    assert_eq!(reg(cx, |r| r.connects(HOST)), before, "its late answer connects nothing");
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::NoShelbi));
}

#[gpui::test]
fn an_older_managed_shelbi_updates_on_the_click_and_waits_to_restart(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-update");
    reach(cx, &far);
    far.remote.set_far_version(HOST, "0.0.1", Some(NativeCapability::current()));
    far.remote.set_managed(HOST);
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    let s = screen(cx, a);
    assert_eq!((s.kind, s.action), (MachineScreenKind::NotNative, Some(MachineAction::UpdateShelbi)));
    assert_eq!(s.projects.len(), 1, "the terminal view is still offered");

    // Updated, with an issue in progress there: it isn't restarted.
    let remote = far.remote.clone();
    let busy = DaemonRefresh::Stale { running: vec!["fix-login (delta)".into()] };
    let idle = DaemonRefresh::Stale { running: Vec::new() };
    let installer = install_with(
        cx,
        FakeInstaller::default().installs(busy).daemon(Ok(idle)).daemon(Ok(DaemonRefresh::Restarted)).on_call(move |call| {
            if call.starts_with("restart") {
                remote.set_far_version(HOST, env!("CARGO_PKG_VERSION"), Some(NativeCapability::current()));
            }
        }),
    );
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    assert_eq!(installer.calls(), ["update devbox"], "never restarted silently");
    let flow = screen(cx, a).setup.unwrap();
    assert!(!flow.can_restart(), "{flow:?}");
    assert!(flow.message().unwrap().contains("fix-login"), "{:?}", flow.message());
    click(cx, a, "host-setup-restart");
    assert_eq!(installer.calls(), ["update devbox"], "the button is off while it's busy");

    // It looks again by itself; once idle the button is on, and a press of
    // it restarts Shelbi and connects.
    reg_setup_looks(cx);
    assert!(screen(cx, a).setup.unwrap().can_restart());
    assert_eq!(installer.calls(), ["update devbox", "check devbox"]);
    click(cx, a, "host-setup-restart");
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(installer.calls().last().unwrap(), "restart devbox");
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

/// The setup's clock found its last look old.
fn reg_setup_looks(cx: &mut TestAppContext) {
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, _| r.setup_look_now(HOST)));
    cx.run_until_parked();
}

#[gpui::test]
fn a_machine_on_another_version_offers_terminal_view_per_project(cx: &mut TestAppContext) {
    // Row 6.
    use crate::views::remote_session::tests::TERMINAL_OPENED;
    TERMINAL_OPENED.with(|o| o.borrow_mut().clear());
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-not-native");
    reach(cx, &far);
    far.remote.set_far_version(HOST, "0.0.1", Some(NativeCapability::current()));
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    draw(cx, a);
    let MachineStatus::Error(MachineError::NotNative { .. }) = status_of(cx, &far) else {
        panic!("expected NotNative, got {:?}", status_of(cx, &far));
    };
    assert_eq!(dot(cx), Dot::Red);
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::NotNative);
    let here = shelbi_app::settings::workspaces::LOCAL_PHRASE;
    let version_line = format!("Shelbi on devbox is 0.0.1 and {here} has {}.", env!("CARGO_PKG_VERSION"));
    assert!(s.body.contains(&version_line), "{:?}", s.body);
    assert_eq!(s.projects.len(), 1);
    assert_eq!((s.projects[0].project.as_str(), s.projects[0].user.as_str()), (PROJECT, USER));
    assert_leaves_home_and_keeps_tabs(cx, a);

    // Each project opens in its terminal view; the window and its tabs stay.
    click(cx, a, "machine-screen-terminal-0");
    cx.run_until_parked();
    let opened = TERMINAL_OPENED.with(|o| o.borrow().clone());
    assert_eq!(opened.len(), 1);
    assert_eq!((opened[0].host.as_str(), opened[0].project.as_str()), (HOST, PROJECT));
    assert_eq!(tabs_of(cx, a), [FAR]);
    assert_eq!(screen(cx, a).kind, MachineScreenKind::NotNative);
}

#[gpui::test]
fn a_first_connect_to_a_stopped_daemon_starts_it_only_on_click(cx: &mut TestAppContext) {
    // Row 8, a first connect (the held half: `machine_tests`).
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-stopped");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    // The link is down and the far daemon stopped: the connect's check finds it.
    far.drop_link();
    far.remote.set_stopped(HOST, true);
    far.restore_link();
    let a = restored_on(cx, &f, &far_key(), 0);
    cx.run_until_parked();
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::DaemonStopped));
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::Stopped);
    assert_eq!(s.title, "Shelbi isn’t running on devbox");
    assert_eq!(s.action, Some(MachineAction::StartShelbi));
    assert_leaves_home_and_keeps_tabs(cx, a);
    tick(cx, &clock, 5);
    assert!(far.remote.started().is_empty(), "started only on the click");

    // Start Shelbi: started, then connected, and the project shows.
    let s = press_without_running(cx, a, MachineAction::StartShelbi);
    assert!(s.busy, "the button waits while it starts: {s:?}");
    cx.run_until_parked();
    assert_eq!(far.remote.started(), [HOST]);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
    assert!(read(cx, a, |w, cx| w.machine_screen(cx)).is_none());
}

#[gpui::test]
fn a_link_down_past_the_grace_covers_the_project_with_try_now(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-try-now");
    reach(cx, &far);
    let clock = watch_with_clock(cx);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);

    // Within the grace the project stays as last drawn (yellow, no screen).
    far.drop_link();
    tick(cx, &clock, 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Reconnecting);
    assert!(read(cx, a, |w, cx| w.machine_screen(cx)).is_none(), "the project as last drawn");

    // Past it: red, the machine screen over the project, still trying.
    let looks = (RECONNECT_GRACE.as_secs() / crate::machine_registry::REMOTE_WATCH.as_secs()) as usize;
    tick(cx, &clock, looks + 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Error(MachineError::Unreachable { retrying: true }));
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::Unreachable);
    assert_eq!(s.action, Some(MachineAction::TryNow));
    assert!(s.body.iter().any(|l| l.contains("a minute ago and is still trying")), "{:?}", s.body);
    assert!(drawn(cx, a, "machine-screen-local"));
    assert!(read(cx, a, |w, _| w.chat.is_some()), "the panes wait under it");

    // Try Now probes at once; once the host answers it's back.
    far.restore_link();
    let probes = reg(cx, |r| r.probes(HOST));
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    assert_eq!(reg(cx, |r| r.probes(HOST)), probes + 1);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, cx| w.machine_screen(cx)).is_none(), "the project again");
}

#[gpui::test]
fn change_host_prefills_the_connect_dialog_with_the_error(cx: &mut TestAppContext) {
    let (_f, _far, a) = first_connect_fails(cx, "msc-change-host", RemoteError::HostKey { host: HOST.into() });
    let cause = RemoteError::HostKey { host: HOST.into() }.to_string();
    click(cx, a, "machine-screen-change-host");
    cx.run_until_parked();
    let dialog = read(cx, a, |w, _| w.connect_dialog()).expect("the Connect dialog opens");
    let (stage, error, text) = cx.update(|cx| {
        let d = dialog.read(cx);
        (d.flow().stage(), d.flow().error().map(str::to_string), d.host_text(cx))
    });
    assert_eq!(stage, shelbi_app::launch::connect::Stage::Host);
    assert_eq!(text, HOST, "the field holds the host");
    assert_eq!(error.as_deref(), Some(cause.as_str()), "and its error under it");
    // The window stays on devbox behind it.
    assert!(read(cx, a, |w, _| w.machine == MachineId::Host(HOST.into())));
}

#[gpui::test]
fn every_machine_screen_has_switch_to_this_mac(cx: &mut TestAppContext) {
    // A screen per error, each drawn with the way home, in one window: the
    // registry's state drives it (`fail_now`), whatever the error.
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-every");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    open_far_in(cx, &far, a);
    let errors = [
        RemoteError::DaemonStopped { host: HOST.into() },
        RemoteError::AuthFailed { host: HOST.into(), reason: "Permission denied".into(), asked: true },
        RemoteError::HostKey { host: HOST.into() },
        RemoteError::NeedsApproval { host: HOST.into(), link: staged_approval("https://login.tailscale.com/a/123") },
        RemoteError::NoShelbi { host: HOST.into() },
        RemoteError::NoLongerNative { host: HOST.into(), message: "Shelbi on devbox is now 0.0.2.".into() },
    ];
    for error in errors {
        let machines = machines(cx);
        cx.update(|cx| machines.update(cx, |r, cx| r.connected_now(HOST, cx)));
        update(cx, a, |w, _, cx| w.set_machine_error(error.clone(), cx));
        let s = screen(cx, a);
        assert!(s.action.is_some(), "{error:?}: {s:?}");
        assert!(drawn(cx, a, "machine-screen-local"), "{error:?}: Switch to This Mac");
        assert!(drawn(cx, a, "machine-screen-action"), "{error:?}: its action");
    }
    // Open Link opens Tailscale's page, and no other.
    for (link, opens) in [("https://example.com/a/123", false), ("https://login.tailscale.com/a/123", true)] {
        let error = RemoteError::NeedsApproval { host: HOST.into(), link: staged_approval(link) };
        update(cx, a, |w, _, cx| w.set_machine_error(error, cx));
        click(cx, a, "machine-screen-open-link");
        assert_eq!(cx.opened_url().as_deref(), opens.then_some(link));
    }
    // And it takes the window home.
    let machines = machines(cx);
    cx.update(|cx| machines.update(cx, |r, cx| r.connected_now(HOST, cx)));
    update(cx, a, |w, _, cx| w.set_machine_error(RemoteError::DaemonStopped { host: HOST.into() }, cx));
    click(cx, a, "machine-screen-local");
    cx.run_until_parked();
    assert!(read(cx, a, |w, _| w.machine.is_local()));
    assert_eq!(shown(cx, a), "alpha");
}

/// Catalog row 1 from the switcher (no tab to retry for, `ms-qa`): a
/// recent machine picked in the switcher whose first connect fails is red
/// with Try Again, not a screen whose only way out is home, and Try Again
/// connects it and lands the window on its projects.
#[gpui::test]
fn a_failed_switcher_pick_offers_try_again_and_it_connects(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-pick-retry");
    reach(cx, &far);
    far.remote.fail_host(
        HOST,
        RemoteError::Unreachable {
            host: HOST.into(),
            reason: "ssh: connect to host devbox port 22: Operation timed out".into(),
        },
    );
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    update(cx, a, |w, window, cx| w.pick_from_switcher(MachineId::Host(HOST.into()), window, cx));
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(dot(cx), Dot::Red);
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::Unreachable);
    assert!(s.body.iter().any(|l| l.contains("Operation timed out")), "{:?}", s.body);
    assert_eq!(s.action, Some(MachineAction::TryAgain), "a way to try again, not only home");
    assert!(drawn(cx, a, "machine-screen-local"));
    assert_eq!(reg(cx, |r| r.connects(HOST)), 1);

    // devbox answers again: Try Again connects it and the window lands.
    far.remote.add_host(HOST, USER, &[(PROJECT, "~/Workspaces/far")]);
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(reg(cx, |r| r.connects(HOST)), 2);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert_eq!(dot(cx), Dot::Green);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}

/// A window on a machine nothing is connecting (let go elsewhere while it
/// waited, say) says so with Try Again, which connects it.
#[gpui::test]
fn not_connected_offers_try_again(cx: &mut TestAppContext) {
    let f = tearoff_fixture(cx, &["alpha"]);
    let far = FarHost::new("msc-not-connected");
    reach(cx, &far);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    // On devbox with nothing asked: what `switch_machine` alone leaves.
    update(cx, a, |w, window, cx| w.switch_machine(MachineId::Host(HOST.into()), window, cx));
    draw(cx, a);
    assert_eq!(status_of(cx, &far), MachineStatus::Recent);
    let s = screen(cx, a);
    assert_eq!(s.kind, MachineScreenKind::NotConnected);
    assert_eq!(s.action, Some(MachineAction::TryAgain));
    click(cx, a, "machine-screen-action");
    cx.run_until_parked();
    draw(cx, a);
    assert_eq!(status_of(cx, &far), MachineStatus::Connected);
    assert!(read(cx, a, |w, _| w.shows_key(&far_key()) && w.is_remote()));
}
