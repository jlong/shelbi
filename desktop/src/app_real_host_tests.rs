//! The machine switcher against real hosts (`ms-qa`, plan
//! `Plans/desktop-machine-switcher.md` section 9's real-host check): the
//! app's own ssh connector ([`shelbi_app::launch::SshRemote`]) and shared
//! links ([`HostLink::shared`]), through the registry and a real window, as
//! the app runs them. Ignored by default: each reaches the network.
//!
//! `TMPDIR=/tmp` keeps the test home short: ssh's ControlPath (the home's
//! `ssh/r-%C`) must fit a socket path (104 bytes on macOS), and the default
//! `/var/folders/…` temp dir doesn't.
//!
//! ```sh
//! # A host name that doesn't resolve: red with ssh's own reason.
//! TMPDIR=/tmp cargo test real_host -- --ignored --nocapture
//! # A real host, and the state it should land in (`connected`, the default,
//! # or `daemon-stopped` for a host whose Shelbi isn't running).
//! TMPDIR=/tmp SHELBI_REAL_HOST=devbox SHELBI_REAL_HOST_EXPECT=daemon-stopped \
//!   cargo test real_host -- --ignored --nocapture
//! ```
//!
//! They only read the far host: nothing here starts or stops its daemon
//! (Start Shelbi is never pressed), and the links end with the test.

use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::TestAppContext;
use shelbi_app::launch::machines::{Dot, MachineError, MachineId, MachineStatus};
use shelbi_app::launch::{RecentRemotes, SshRemote};

use super::machine_tests::{machines, reg};
use super::window_tests::{draw, frame, open_at, read, shown, tearoff_fixture, update, Fixture};
use super::*;
use boot_view::{MachineAction, MachineScreen, MachineScreenKind};

/// The app's real connector and links, with recents in a temp file.
fn real_services(cx: &mut TestAppContext, tag: &str) -> std::path::PathBuf {
    let recents = std::env::temp_dir().join(format!("ms-real-{tag}-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&recents);
    cx.update(|cx| {
        cx.set_global(crate::platform::launch::LaunchServices {
            remote: Arc::new(SshRemote::new()),
            recents: RecentRemotes::at(&recents),
        });
        cx.set_global(crate::views::remote_session::HostLinks(Arc::new(HostLink::shared)));
    });
    recents
}

/// Let real ssh run until `host` is no longer connecting, or `limit` passes.
pub(super) fn settle(cx: &mut TestAppContext, host: &str, limit: Duration) -> MachineStatus {
    let start = Instant::now();
    loop {
        cx.run_until_parked();
        let status = reg(cx, |r| r.status(host));
        if !matches!(status, MachineStatus::Connecting) || start.elapsed() > limit {
            eprintln!("{host}: {status:?} after {:.1}s", start.elapsed().as_secs_f32());
            return status;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn screen(cx: &mut TestAppContext, h: WindowHandle<ShelbiWindow>) -> Option<MachineScreen> {
    read(cx, h, |w, cx| w.machine_screen(cx))
}

/// A local window on alpha, switched to `host` from the switcher, landed.
pub(super) fn switched_to(cx: &mut TestAppContext, host: &str, tag: &str) -> (Fixture, WindowHandle<ShelbiWindow>, MachineStatus) {
    let f = tearoff_fixture(cx, &["alpha"]);
    real_services(cx, tag);
    let a = open_at(cx, &f, "alpha", 0, frame(0.0, 0.0), &["alpha"]);
    let to = MachineId::Host(host.to_string());
    update(cx, a, |w, window, cx| w.pick_from_switcher(to, window, cx));
    // On its way at once: the window is on the machine, the dot yellow.
    assert_eq!(read(cx, a, |w, _| w.machine.clone()), MachineId::Host(host.to_string()));
    let status = settle(cx, host, Duration::from_secs(90));
    draw(cx, a);
    if let Some(s) = screen(cx, a) {
        eprintln!("screen: {:?} {:?}\n  {}\n  action {:?}", s.kind, s.title, s.body.join("\n  "), s.action);
    }
    (f, a, status)
}

/// Back home with Switch to This Mac, as the screen's second button does.
fn go_home(cx: &mut TestAppContext, a: WindowHandle<ShelbiWindow>) {
    update(cx, a, |w, window, cx| w.machine_click(boot_view::MachineClick::Home, window, cx));
    draw(cx, a);
    assert!(read(cx, a, |w, _| w.machine.is_local() && !w.is_remote()));
    assert_eq!(shown(cx, a), "alpha");
}

/// Catalog row 1 over real ssh: a host that can't be reached is red with
/// ssh's own reason, Try Again and Switch to This Mac, and nothing retries
/// on its own.
#[gpui::test]
#[ignore = "runs the real ssh: cargo test real_host -- --ignored"]
fn real_host_unreachable_is_red_with_the_ssh_reason(cx: &mut TestAppContext) {
    let host = "ms-qa-no-such-host.invalid";
    let (_f, a, status) = switched_to(cx, host, "unreachable");
    assert!(
        matches!(status, MachineStatus::Error(MachineError::Unreachable { retrying: false })),
        "{status:?}"
    );
    assert_eq!(reg(cx, |r| r.dot(&MachineId::Host(host.into()))), Dot::Red);
    let s = screen(cx, a).expect("the machine screen");
    assert_eq!(s.kind, MachineScreenKind::Unreachable);
    assert_eq!(s.action, Some(MachineAction::TryAgain));
    assert!(
        s.body.iter().any(|l| l.contains("resolve") || l.contains("not known")),
        "ssh's reason: {:?}",
        s.body
    );
    assert_eq!(reg(cx, |r| r.connects(host)), 1);
    go_home(cx, a);
    // Left, it was never held: hollow again.
    assert_eq!(reg(cx, |r| r.status(host)), MachineStatus::Recent);
}

/// The real host named by `SHELBI_REAL_HOST`, from the switcher: it lands
/// in the state `SHELBI_REAL_HOST_EXPECT` names, with that state's screen;
/// home and back again never connects twice.
#[gpui::test]
#[ignore = "reaches SHELBI_REAL_HOST over ssh: cargo test real_host -- --ignored"]
fn real_host_from_the_switcher(cx: &mut TestAppContext) {
    let Ok(host) = std::env::var("SHELBI_REAL_HOST") else {
        eprintln!("SHELBI_REAL_HOST unset: skipped");
        return;
    };
    let expect = std::env::var("SHELBI_REAL_HOST_EXPECT").unwrap_or_else(|_| "connected".into());
    let (_f, a, status) = switched_to(cx, &host, "named");
    let id = MachineId::Host(host.clone());
    match expect.as_str() {
        "daemon-stopped" => {
            assert_eq!(status, MachineStatus::Error(MachineError::DaemonStopped), "{status:?}");
            assert_eq!(reg(cx, |r| r.dot(&id)), Dot::Red);
            let s = screen(cx, a).expect("the machine screen");
            assert_eq!(s.kind, MachineScreenKind::Stopped);
            assert_eq!(s.action, Some(MachineAction::StartShelbi));
            // Nothing starts it but the click: still stopped a while later.
            std::thread::sleep(Duration::from_secs(5));
            cx.run_until_parked();
            assert_eq!(reg(cx, |r| r.status(&host)), MachineStatus::Error(MachineError::DaemonStopped));
            go_home(cx, a);
        }
        "connected" => {
            assert_eq!(status, MachineStatus::Connected, "{status:?}");
            assert_eq!(reg(cx, |r| r.dot(&id)), Dot::Green);
            assert!(reg(cx, |r| r.is_held(&host)));
            let connects = reg(cx, |r| r.connects(&host));
            // Home and back: the link is the registry's, so no second connect.
            go_home(cx, a);
            update(cx, a, |w, window, cx| w.pick_from_switcher(id.clone(), window, cx));
            settle(cx, &host, Duration::from_secs(30));
            assert_eq!(read(cx, a, |w, _| w.machine.clone()), id);
            assert_eq!(reg(cx, |r| r.connects(&host)), connects, "back again rides the held link");
            assert_eq!(reg(cx, |r| r.status(&host)), MachineStatus::Connected);
            // Disconnect lets it go: home, hollow.
            let registry = machines(cx);
            cx.update(|cx| registry.update(cx, |r, cx| r.disconnect(&host, cx)));
            cx.run_until_parked();
            assert!(read(cx, a, |w, _| w.machine.is_local()));
            assert_eq!(reg(cx, |r| r.dot(&id)), Dot::Hollow);
        }
        other => panic!("SHELBI_REAL_HOST_EXPECT={other}: connected or daemon-stopped"),
    }
}
