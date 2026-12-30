//! Set Up Simulators in the window (`sim-setup`): it opens over the window, says
//! what was found, downloads nothing until Install is clicked, and saves the
//! number only on Continue. Every test sets its own [`SimTools`], so nothing
//! looks at this machine, downloads or writes `config.yaml`.

use std::sync::{Arc, Mutex};

use gpui::TestAppContext;
use shelbi_app::sim_setup::{Install, Press};
use shelbi_state::simulators::{SimPlatform, SimSetupFacts, SimSupport, SupportLevel};

use super::smoke::Harness;
use super::*;
use crate::views::sim_setup::SimTools;

const GB: u64 = 1024 * 1024 * 1024;

/// What the fake tools were asked to do.
#[derive(Clone, Default)]
struct Asked {
    installs: Arc<Mutex<u32>>,
    saved: Arc<Mutex<Vec<u32>>>,
}

fn facts(installed: bool) -> SimSetupFacts {
    SimSetupFacts {
        ios: Some(SimSupport {
            platform: SimPlatform::Ios,
            level: if installed { SupportLevel::Live } else { SupportLevel::Screenshots },
            why: (!installed).then(|| "Live video needs `idb_companion`.".into()),
            tools: Some("Xcode 27.2".into()),
            wants_companion: !installed,
            wants_tools: false,
        }),
        ios_systems: vec!["iOS 27.2".into(), "iOS 26.3".into()],
        android: Some(SimSupport {
            platform: SimPlatform::Android,
            level: SupportLevel::None,
            why: Some("The Android tools aren't installed. Android Studio installs them.".into()),
            tools: None,
            wants_companion: false,
            wants_tools: true,
        }),
        memory: Some(16 * GB),
        ..Default::default()
    }
}

fn open(cx: &mut TestAppContext) -> (Harness, Asked) {
    let mut h = Harness::open(cx);
    let asked = Asked::default();
    let installed = Arc::new(Mutex::new(false));
    let (a, b, i) = (asked.clone(), asked.clone(), installed.clone());
    let tools = SimTools {
        gather: Arc::new(move || facts(*installed.lock().unwrap())),
        install: Arc::new(move |say| {
            *a.installs.lock().unwrap() += 1;
            say(Install::Checking);
            *i.lock().unwrap() = true;
            Ok("/tmp/idb_companion".into())
        }),
        remove: Arc::new(|| Ok(())),
        save_limit: Arc::new(move |n| {
            b.saved.lock().unwrap().push(n);
            Ok(())
        }),
    };
    h.cx.update(|_, cx| cx.set_global(tools));
    h.focus_window();
    let window = h.window.clone();
    h.cx.update(|w, cx| window.update(cx, |this, cx| this.open_sim_setup(w, cx)));
    h.draw();
    (h, asked)
}

fn dialog(h: &Harness) -> Option<Entity<crate::views::sim_setup::SimSetupDialog>> {
    h.window.read_with(&h.cx, |w, _| w.sim_setup_dialog())
}

fn press(h: &mut Harness, press: Press) {
    let d = dialog(h).expect("the setup is open");
    h.cx.update(|window, cx| d.update(cx, |d, cx| d.press(press, window, cx)));
    h.draw();
}

#[gpui::test]
fn the_setup_says_what_it_found_and_suggests_one_on_16_gb(cx: &mut TestAppContext) {
    let (mut h, asked) = open(cx);
    let d = dialog(&h).expect("it opens over the window");
    let (limit, lines) = h.cx.read(|cx| {
        let s = d.read(cx).setup();
        (s.limit(), s.lines(None).into_iter().map(|l| l.text).collect::<Vec<_>>())
    });
    assert_eq!(limit, 1);
    assert_eq!(
        lines,
        ["Xcode 27.2", "iOS 27.2, iOS 26.3", "idb_companion is needed for iOS", "Android tools not found"]
    );
    h.draw();
    for part in ["sim-setup-dialog", "sim-setup-line-companion", "sim-setup-companion-install", "sim-setup-line-android", "sim-setup-limit-2", "sim-setup-continue"] {
        assert!(h.cx.debug_bounds(part).is_some(), "{part} is drawn");
    }
    assert_eq!(*asked.installs.lock().unwrap(), 0, "nothing is downloaded without a click");
    assert!(asked.saved.lock().unwrap().is_empty());
}

#[gpui::test]
fn install_runs_only_on_its_click_and_continue_saves_the_number(cx: &mut TestAppContext) {
    let (mut h, asked) = open(cx);
    h.click_selector("sim-setup-companion-install");
    assert_eq!(*asked.installs.lock().unwrap(), 1);
    let d = dialog(&h).unwrap();
    let companion = h.cx.read(|cx| d.read(cx).setup().lines(None).into_iter().find(|l| l.id == "companion").unwrap());
    assert_eq!(companion.text, "idb_companion", "looked again once it was installed");
    h.click_selector("sim-setup-limit-3");
    h.click_selector("sim-setup-continue");
    assert_eq!(*asked.saved.lock().unwrap(), [3]);
    assert!(dialog(&h).is_none(), "setup is done");
}

#[gpui::test]
fn cancel_and_esc_leave_it_unset(cx: &mut TestAppContext) {
    let (mut h, asked) = open(cx);
    press(&mut h, Press::Limit(4));
    press(&mut h, Press::Cancel);
    assert!(dialog(&h).is_none());
    let window = h.window.clone();
    h.cx.update(|w, cx| window.update(cx, |this, cx| this.open_sim_setup(w, cx)));
    h.draw();
    assert!(dialog(&h).is_some(), "it shows again until a number is chosen");
    h.key("escape");
    assert!(dialog(&h).is_none());
    assert!(asked.saved.lock().unwrap().is_empty());
}
