//! Settings ▸ General ▸ Tailscale's "Connect with Tailscale SSH"
//! (`tn-ssh-ui`): the switch, what each machine's row says and can do, and the
//! dialog, which runs nothing before its own button is pressed. Nothing here
//! reaches a machine: [`FakeSsh`] answers.

use std::sync::Arc;

use gpui::TestAppContext;
use shelbi_app::launch::setup::SetupKind;
use shelbi_app::settings::tailscale::{Reading, Tailscale};
use shelbi_app::settings::tailscale_ssh::test_support::{by_hand, every_row, machine, refused, FakeSsh};
use shelbi_app::settings::tailscale_ssh::{
    Failed, Machine, Offers, Phase, Press, Progress, Turn, View as SshView, ACCESS_CONTROLS,
};
use shelbi_state::tailnet::ssh::Use;
#[cfg(unix)]
use shelbi_state::tailnet::ssh::WhyNot;
#[cfg(unix)]
use shelbi_app::settings::tailscale_ssh::Again;

use super::smoke::Harness;
use super::tailscale_tests::{config, general, saved};
use super::*;
use crate::links::staged_approval;
use crate::elements::select::SelectEvent;
use crate::platform::launch::StagedSsh;
use crate::views::settings::SettingsView;

const SWITCH: &str = "settings-tailscale-ssh-switch";
#[cfg(unix)]
const DIALOG: &str = "ssh-dialog";
const LINK: &str = "https://login.tailscale.com/a/123";

struct Rig {
    h: Harness,
    view: Entity<SettingsView>,
    ssh: Arc<FakeSsh>,
}

/// Settings ▸ General with `machines` in its table, scrolled to them.
fn rig(cx: &mut TestAppContext, machines: Vec<Machine>) -> Rig {
    let ssh = Arc::new(FakeSsh::default());
    let staged = ssh.clone();
    cx.update(|cx| cx.set_global(StagedSsh(staged)));
    let (h, view) = general(cx, config(true), Tailscale::Running);
    let mut rig = Rig { h, view, ssh };
    rig.set(machines);
    rig
}

impl Rig {
    fn set(&mut self, machines: Vec<Machine>) {
        let reading = Reading { found: Tailscale::Running, machines, again: std::time::Duration::from_secs(20) };
        self.view.update(&mut self.h.cx, |v, cx| v.tailscale_read(Some(reading), cx));
        self.h.draw();
        self.view.update(&mut self.h.cx, |v, cx| v.offscreen_scroll_to_end(cx));
        self.h.draw();
    }

    fn drawn(&mut self, selector: &str) -> bool {
        self.h.draw();
        self.h.cx.debug_bounds(String::leak(selector.to_string())).is_some()
    }

    fn click(&mut self, selector: &str) {
        self.h.click_selector(String::leak(selector.to_string()));
        self.h.draw();
    }

    /// The dialog's words, while it's open.
    fn dialog(&mut self) -> Option<SshView> {
        self.h.draw();
        let dialog = self.view.read_with(&self.h.cx, |v, _| v.ssh_dialog())?;
        Some(dialog.read_with(&self.h.cx, |d, _| d.view()))
    }

    fn ask(&mut self, id: &str, turn: Turn) {
        let view = self.view.clone();
        self.h.cx.update(|window, cx| view.update(cx, |v, cx| v.ask_ssh(id, turn, window, cx)));
        self.h.draw();
        assert!(self.dialog().is_some(), "{id}");
    }

    fn stage(&mut self, phase: Phase) {
        let dialog = self.view.read_with(&self.h.cx, |v, _| v.ssh_dialog()).expect("the dialog");
        dialog.update(&mut self.h.cx, |d, cx| d.stage(phase, cx));
        self.h.draw();
    }

    fn copied(&self) -> String {
        self.h.cx.read_from_clipboard().and_then(|c| c.text()).unwrap_or_default()
    }

    /// What a pick of `ix` in `id`'s menu does.
    fn pick(&mut self, id: &str, ix: usize) {
        let select = self.view.read_with(&self.h.cx, |v, _| v.ssh_select(id)).expect("its menu");
        select.update(&mut self.h.cx, |_, cx| cx.emit(SelectEvent::Picked(ix)));
        self.h.cx.run_until_parked();
        self.h.draw();
    }
}

/// What can be pressed in each row: a menu, Turn On…, or nothing, and whether
/// it's dimmed.
#[gpui::test]
fn each_row_offers_what_its_machine_can_do(cx: &mut TestAppContext) {
    let mut t = rig(cx, every_row());
    for (name, menu, turn_on, can) in [
        ("devbox", true, false, true),
        ("ours", true, false, true),
        ("switching", true, false, false),
        ("busy", true, false, false),
        ("waits", true, false, true),
        ("ohmacky", false, true, true),
        ("busy-off", false, true, false),
        ("stopped", false, true, true),
        ("mac2", false, false, false),
        ("nas", false, false, false),
        ("own-port", false, false, false),
        ("away", false, false, false),
    ] {
        let id = format!("n-{name}");
        assert!(t.drawn(&format!("settings-tailscale-ssh-row-{id}")), "{name}");
        assert_eq!(t.drawn(&format!("settings-tailscale-ssh-{id}-button")), menu, "{name}");
        assert_eq!(t.drawn(&format!("settings-tailscale-ssh-{id}")), turn_on, "{name}");
        // What isn't offered, or waits for a worker, asks nothing.
        let view = t.view.clone();
        t.h.cx.update(|window, cx| view.update(cx, |v, cx| v.ask_ssh(&id, Turn::On, window, cx)));
        let dimmed = t.view.read_with(&t.h.cx, |v, _| v.ssh_table().machine(&id).unwrap().dimmed().is_some());
        if menu || turn_on {
            assert_eq!(!dimmed, can, "{name}");
        }
        assert_eq!(t.dialog().is_some(), !dimmed, "{name}");
        if t.dialog().is_some() {
            t.h.key("escape");
            t.h.draw();
        }
        assert!(t.dialog().is_none(), "{name}");
    }
    assert_eq!(t.ssh.calls(), [""; 0]);
}

#[gpui::test]
fn the_switch_is_saved_and_settled_while_tailscale_runs(cx: &mut TestAppContext) {
    let mut t = rig(cx, Vec::new());
    assert!(t.drawn(SWITCH) && !t.drawn("settings-tailscale-ssh-note"), "no table without machines");
    t.click(SWITCH);
    assert!(saved(&mut t.h, &t.view.clone()).ssh());
    assert_eq!(t.ssh.calls(), ["settle"], "what is connected follows it");
    t.click(SWITCH);
    assert!(!saved(&mut t.h, &t.view.clone()).ssh());

    // It goes with the rest of the group.
    for found in [Tailscale::NotRunning, Tailscale::NotFound] {
        let (mut h, _) = general(cx, config(true), found);
        h.draw();
        assert!(h.cx.debug_bounds(SWITCH).is_none(), "{found:?}");
    }
}

/// The question names the command. Only its own button runs anything. (A
/// Windows hub doesn't ask: [`a_windows_hub_says_it_cant_and_runs_nothing`].)
#[cfg(unix)]
#[gpui::test]
fn nothing_runs_without_consent(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    // Return twice, as by habit, agrees to nothing.
    for dismiss in ["escape", "enter", "space"] {
        t.click("settings-tailscale-ssh-n-ohmacky");
        let asked = t.dialog().expect("it asks");
        assert_eq!((asked.phase, t.drawn("ssh-dialog-command")), (Phase::Ask, true));
        t.h.key(dismiss);
        assert!(t.dialog().is_none(), "{dismiss}");
    }
    t.click("settings-tailscale-ssh-n-ohmacky");
    t.click("ssh-dialog-cancel");
    assert!(t.dialog().is_none());
    assert_eq!(t.ssh.calls(), [""; 0]);

    // Nothing behind it can be pressed, and no other dialog opens over it.
    t.click("settings-tailscale-ssh-n-ohmacky");
    t.h.window.clone().update_in(&mut t.h.cx, |w, window, cx| w.open_feedback(window, cx));
    assert!(!t.drawn("feedback-dialog") && t.drawn(DIALOG));
    let (row, dialog) = (t.h.cx.debug_bounds(SWITCH).unwrap(), t.h.cx.debug_bounds(DIALOG).unwrap());
    let beside = gpui::point(row.left() + gpui::px(4.0), row.center().y);
    assert!(!dialog.contains(&beside));
    t.h.cx.simulate_click(beside, gpui::Modifiers::none());
    assert!(!saved(&mut t.h, &t.view.clone()).ssh(), "the scrim takes the click");
    assert_eq!(t.ssh.calls(), [""; 0]);

    t.ssh.answer(&[Progress::Changing, Progress::SigningIn], Ok(()));
    let has_keys = |t: &mut Rig| {
        let dialog = t.view.read_with(&t.h.cx, |v, _| v.ssh_dialog()).unwrap();
        t.h.cx.update(|window, cx| gpui::Focusable::focus_handle(dialog.read(cx), cx).is_focused(window))
    };
    assert!(has_keys(&mut t), "a click beside it leaves it the keys");
    t.h.key("tab enter");
    assert_eq!(t.ssh.calls(), ["turn on ohmacky"]);
    assert_eq!(t.dialog().unwrap().phase, Phase::Done);
    t.h.key("enter");
    assert!(t.dialog().is_none());
}

/// Before anyone asks, nothing tells mac2 from a machine that can.
#[cfg(unix)]
#[gpui::test]
fn mac2_says_why_it_cant_once_it_was_asked(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("mac2", Offers::No)]);
    let says = |t: &Rig| t.view.read_with(&t.h.cx, |v, _| v.ssh_table().machine("n-mac2").unwrap().says());
    assert_eq!(says(&t), "No");
    t.click("settings-tailscale-ssh-n-mac2");
    let app = Failed {
        message: "mac2 uses the Tailscale app, which can't accept Tailscale SSH.".into(),
        policy: None,
        again: Again::No,
        ..refused("mac2")
    };
    t.ssh.answer(&[Progress::Checking], Err(app));
    t.click("ssh-dialog-confirm");
    let failed = t.dialog().unwrap();
    assert!(failed.message().unwrap().contains("uses the Tailscale app"));
    assert_eq!(failed.buttons().len(), 1, "only Close");
    t.click("ssh-dialog-close");

    t.set(vec![machine("mac2", Offers::Cant(WhyNot::App))]);
    assert_eq!(says(&t), "No · uses the Tailscale app, which can't accept it");
    assert!(!t.drawn("settings-tailscale-ssh-n-mac2") && t.drawn("settings-tailscale-ssh-row-n-mac2"));
}

/// SSH remotes are off on a Windows hub, so the dialog says that at once, with
/// only Close, and nothing reaches the machine.
#[cfg(windows)]
#[gpui::test]
fn a_windows_hub_says_it_cant_and_runs_nothing(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    t.click("settings-tailscale-ssh-n-ohmacky");
    let said = t.dialog().expect("it opens");
    let message = said.message().unwrap_or_default();
    assert!(message.contains("not yet supported when the Shelbi hub runs on Windows"), "{message}");
    assert_eq!(said.buttons().iter().map(|b| b.press).collect::<Vec<_>>(), [Press::Close]);
    assert!(!t.drawn("ssh-dialog-confirm") && t.drawn("ssh-dialog-close"));
    t.click("ssh-dialog-close");
    assert!(t.dialog().is_none());
    assert_eq!(t.ssh.calls(), [""; 0]);
}

#[gpui::test]
fn a_menu_pick_is_saved_and_a_refusal_shows(cx: &mut TestAppContext) {
    let ours = Machine { is_ours: true, ..machine("devbox", Offers::Yes) };
    let mut t = rig(cx, vec![ours]);
    t.click("settings-tailscale-ssh-n-devbox-button");
    assert!(t.drawn("settings-tailscale-ssh-n-devbox-option-3"), "Automatic, On, Off, Turn Off");
    t.click("settings-tailscale-ssh-n-devbox-option-1");
    assert_eq!(t.ssh.calls(), ["choose devbox On"]);

    *t.ssh.refuse.lock().unwrap() = Some("fix-login is running on devbox (delta).".into());
    t.pick("n-devbox", 2);
    assert_eq!(t.ssh.calls().last().unwrap(), "choose devbox Off");
    assert!(t.drawn("settings-tailscale-ssh-refused-n-devbox"));
    let choice = t.view.read_with(&t.h.cx, |v, _| v.ssh_table().machine("n-devbox").unwrap().choice);
    assert_ne!(choice, Some(Use::Off), "back to what it was");

    // Turning it off at the machine asks.
    t.pick("n-devbox", 3);
    assert_eq!(t.dialog().unwrap().command(), "tailscale set --ssh=false");
    assert_eq!(t.ssh.calls().len(), 2);
}

#[gpui::test]
fn the_approval_opens_only_on_its_button(cx: &mut TestAppContext) {
    let waits = Machine { approval: Some(staged_approval(LINK)), ..machine("devbox", Offers::Yes) };
    let mut t = rig(cx, vec![waits, machine("ohmacky", Offers::No)]);
    assert!(t.drawn("settings-tailscale-ssh-approve-n-devbox"));
    assert_eq!(t.h.cx.opened_url(), None);
    t.click("settings-tailscale-ssh-open-n-devbox");
    assert_eq!(t.h.cx.opened_url().as_deref(), Some(LINK));
    t.ask("n-ohmacky", Turn::On);
    let progress = Progress::NeedsApproval { link: staged_approval(LINK) };
    t.stage(Phase::Running { progress, cancelled: false });
    assert!(t.drawn("ssh-dialog-link"));
    t.click("ssh-dialog-open-link");
    assert_eq!(t.h.cx.opened_url().as_deref(), Some(LINK));

    // Cancel stays until the machine has changed back, and can be closed.
    t.click("ssh-dialog-cancel");
    assert!(matches!(t.dialog().unwrap().phase, Phase::Running { cancelled: true, .. }));
    assert!(!t.drawn("ssh-dialog-link"));
    t.h.key("escape");
    assert!(t.dialog().is_none());
}

#[gpui::test]
fn a_link_that_isnt_tailscales_never_opens(cx: &mut TestAppContext) {
    let other = || staged_approval("https://login.tailscale.com.example.com/a/1");
    let waits = Machine { approval: Some(other()), ..machine("devbox", Offers::Yes) };
    let mut t = rig(cx, vec![waits, machine("ohmacky", Offers::No)]);
    t.click("settings-tailscale-ssh-open-n-devbox");
    t.ask("n-ohmacky", Turn::On);
    t.stage(Phase::Running { progress: Progress::NeedsApproval { link: other() }, cancelled: false });
    t.click("ssh-dialog-open-link");
    assert_eq!(t.h.cx.opened_url(), None);
}

/// The link can come before the dialog first looks at what it runs. The keys
/// go from the button that agreed to Cancel all the same.
#[gpui::test]
fn the_keys_are_on_cancel_however_soon_the_link_comes(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    t.ask("n-ohmacky", Turn::On);
    t.h.key("tab");
    t.stage(Phase::Running { progress: Progress::NeedsApproval { link: staged_approval(LINK) }, cancelled: false });
    t.h.key("tab enter");
    assert_eq!(t.h.cx.opened_url().as_deref(), Some(LINK), "{:?}", t.dialog().unwrap().phase);
}

/// Leaving the settings takes the dialog with it, which cancels the change.
#[gpui::test]
fn leaving_the_settings_cancels_it(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    t.ask("n-ohmacky", Turn::On);
    let dialog = t.view.read_with(&t.h.cx, |v, _| v.ssh_dialog()).unwrap().downgrade();
    t.h.window.clone().update_in(&mut t.h.cx, |w, window, cx| w.leave_settings(window, cx));
    let Rig { mut h, view, .. } = t;
    drop(view);
    h.draw();
    h.draw();
    assert!(dialog.upgrade().is_none(), "dropped, which is what cancels it (`SshDialog`'s own tests)");
}

/// Each step's command and each rule has its Copy, the rule says who it lets
/// in, and Check Again only signs in.
#[gpui::test]
fn the_steps_and_the_rules_are_copied_one_by_one(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    t.ask("n-ohmacky", Turn::On);
    t.stage(Phase::Failed(by_hand("ohmacky")));
    let view = t.dialog().unwrap();
    for part in ["step-1", "step-2", "rule-0", "rule-0-text", "rule-0-allows", "rule-1-allows"] {
        assert!(t.drawn(&format!("ssh-dialog-{part}")), "{part}");
    }
    // The keys go through the Copies first.
    for copy in view.copies() {
        t.h.key("enter");
        assert_eq!(t.copied(), copy);
        t.h.key("tab");
    }
    t.h.key("enter");
    assert_eq!(t.h.cx.opened_url().as_deref(), Some(ACCESS_CONTROLS));

    t.ssh.answer(&[], Ok(()));
    t.click("ssh-dialog-check-again");
    assert_eq!(t.ssh.calls(), ["check ohmacky"]);
    assert_eq!(t.dialog().unwrap().phase, Phase::Done);
}

/// Where there's no Shelbi, it can be installed from here, and then it asks
/// again.
#[gpui::test]
fn a_machine_without_shelbi_can_be_set_up(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    t.ask("n-ohmacky", Turn::On);
    t.stage(Phase::Failed(Failed { setup: Some(SetupKind::Install), ..by_hand("ohmacky") }));
    assert!(t.drawn("ssh-dialog-set-up"));
    assert!(t.dialog().unwrap().buttons().iter().any(|b| b.press == Press::SetUp));
    t.click("ssh-dialog-set-up");
    assert!(!matches!(t.dialog().unwrap().phase, Phase::Failed(_)));
    assert_eq!(t.ssh.calls(), [""; 0], "setting it up isn't agreeing to this");
}

/// Whether the settings sidebar and the page are each on the dark background,
/// as painted under the dialog's scrim.
fn dark(t: &mut Rig) -> (bool, bool) {
    use super::surface_host::painted;
    t.h.draw();
    let column = t.h.cx.debug_bounds("leading-column").expect("the sidebar shows");
    // Inside each region's edge, clear of the card's round corners and of
    // the gap between the two.
    let foot = column.bottom() - gpui::px(20.0);
    let gap = gpui::px(crate::theme::card::GAP);
    let [nav, page] = [column.left() + gpui::px(3.0), column.right() + gap + gpui::px(3.0)].map(|x| gpui::point(x, foot));
    let (nav, page, theme) = t.h.cx.update(|window, cx| {
        let at = |p| painted::fill(window, p).expect("painted");
        (at(nav), at(page), *cx.global::<Theme>())
    });
    let dark = |fill| {
        let dark = painted::same(fill, theme.canvas);
        assert!(dark || painted::same(fill, theme.sidebar), "neither surface: {fill:?}");
        dark
    };
    (dark(nav), dark(page))
}

/// The dialog is no region: the one that had the keys keeps the dark
/// background from its first frame until it closes, whatever it shows.
#[gpui::test]
fn the_dark_background_stays_where_it_was_under_the_dialog(cx: &mut TestAppContext) {
    let mut t = rig(cx, vec![machine("ohmacky", Offers::No)]);
    for in_page in [false, true] {
        if in_page {
            let tag = t.view.read_with(&t.h.cx, |v, _| v.tag_input());
            t.h.cx.update(|window, cx| window.focus(&gpui::Focusable::focus_handle(tag.read(cx), cx), cx));
            t.h.draw();
        } else {
            t.h.focus_window();
        }
        let was = dark(&mut t);
        assert_eq!(was, (!in_page, in_page), "whoever has the keys");
        t.ask("n-ohmacky", Turn::On);
        assert_eq!(dark(&mut t), was, "it asks");
        t.h.key("tab");
        assert_eq!(dark(&mut t), was, "its keys move");
        for phase in [
            Phase::Running { progress: Progress::Changing, cancelled: false },
            Phase::Failed(refused("ohmacky")),
            Phase::Done,
        ] {
            t.stage(phase.clone());
            assert_eq!(dark(&mut t), was, "{phase:?}");
        }
        t.h.key("escape");
        assert!(t.dialog().is_none());
        assert_eq!(dark(&mut t), was, "it closed");
    }
}
