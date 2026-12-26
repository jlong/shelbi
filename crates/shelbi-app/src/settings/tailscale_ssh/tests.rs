use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::test_support::*;
use super::*;
use crate::launch::setup::{spawn_thread, DaemonRefresh, FakeInstaller};
use crate::launch::test_support::Sandbox;

// --- The rows ---------------------------------------------------------------

/// A home with this `tailnet.json`: every host is in use, as a recent remote.
struct Tailnet {
    _home: Sandbox,
    path: PathBuf,
    file: Value,
}

impl Tailnet {
    fn new() -> Tailnet {
        let home = Sandbox::new("tailscale-ssh");
        let path = home.home().to_path_buf();
        let file = json!({
            "version": 1, "checked_at": Utc::now(), "every_secs": 20, "backend": "running",
            "self": { "name": "mac1", "online": true }, "peers": [], "hosts": {},
        });
        Tailnet { _home: home, path, file }
    }

    /// The machine `name`, which Shelbi connects to as `host`.
    fn add(&mut self, host: &str, name: &str, offers: bool, known: Value) {
        let id = format!("n-{name}");
        let mut entry = json!({ "peer": id, "tailscale": "online" });
        entry.as_object_mut().unwrap().extend(known.as_object().unwrap().clone());
        self.file["hosts"][host] = entry;
        let peers = self.file["peers"].as_array_mut().unwrap();
        peers.retain(|p| p["id"] != id.as_str());
        peers.push(json!({
            "id": id, "name": name, "dns_name": format!("{name}.tail0000.ts.net"), "ips": ["100.64.0.3"],
            "tailscale": "online", "offers_ssh": offers,
        }));
        self.write();
    }

    fn write(&self) {
        let hosts = self.file["hosts"].as_object().unwrap().keys();
        let recent: Vec<Value> = hosts.map(|host| json!({ "host": host })).collect();
        std::fs::write(self.path.join("recent-remotes.json"), json!({ "machines": recent }).to_string()).unwrap();
        let next = self.path.join("tailnet.json.new");
        std::fs::write(&next, self.file.to_string()).unwrap();
        std::fs::rename(next, self.path.join("tailnet.json")).unwrap();
    }

    fn global_switch(&self, on: bool) {
        std::fs::write(self.path.join("config.yaml"), format!("tailscale:\n  ssh: {on}\n")).unwrap();
    }

    fn rows(&self, busy: &[&str]) -> Vec<Machine> {
        let file = serde_json::from_value(self.file.clone()).unwrap();
        read_machines(&file, &|host, name| {
            busy.contains(&host).then(|| format!("fix-login is running on {name} (delta)"))
        })
    }

    fn row(&self, name: &str, busy: &[&str]) -> Machine {
        self.rows(busy).into_iter().find(|m| m.name == name).expect(name)
    }
}

#[test]
fn a_row_for_each_tailnet_machine_shelbi_connects_to() {
    let mut tailnet = Tailnet::new();
    tailnet.add("jlong@ohmacky", "ohmacky", false, json!({}));
    tailnet.add("devbox", "devbox", true, json!({}));
    // Another name of the same machine, and one that nothing connects to.
    tailnet.add("jlong@devbox", "devbox", true, json!({}));
    tailnet.add("iphone", "iphone-14-pro", false, json!({}));
    std::fs::write(
        tailnet.path.join("recent-remotes.json"),
        r#"{ "machines": [{ "host": "jlong@ohmacky" }, { "host": "devbox" }, { "host": "jlong@devbox" },
            { "host": "gpu.lan" }] }"#,
    )
    .unwrap();

    let rows = tailnet.rows(&[]);
    let names: Vec<_> = rows.iter().map(|m| (m.name.as_str(), m.says(), m.control())).collect();
    assert_eq!(names, [("devbox", "Yes".into(), Control::Choose), ("ohmacky", "No".into(), Control::TurnOn)]);
    assert_eq!(rows[1].host, "jlong@ohmacky", "what `ssh` is given");
    assert!(rows.iter().all(|m| m.dimmed().is_none() && m.choice.is_none() && !m.is_ours));
}

/// The plan's mac2: before and after Turn On… was pressed there.
#[test]
fn a_mac_with_the_app_says_so_once_it_was_asked() {
    let mut tailnet = Tailnet::new();
    tailnet.add("mac2", "mac2", false, json!({}));
    let before = tailnet.row("mac2", &[]);
    assert_eq!((before.says().as_str(), before.control()), ("No", Control::TurnOn));

    ssh::note_cannot_serve("mac2", WhyNot::App).unwrap();
    let after = tailnet.row("mac2", &[]);
    assert_eq!(after.says(), "No · uses the Tailscale app, which can't accept it");
    assert_eq!(after.control(), Control::None);

    ssh::note_cannot_serve("mac2", WhyNot::Unsupported).unwrap();
    assert_eq!(tailnet.row("mac2", &[]).says(), "No · Tailscale doesn't support it there");

    // It runs the open-source one now.
    tailnet.add("mac2", "mac2", true, json!({}));
    let now = tailnet.row("mac2", &[]);
    assert_eq!((now.says().as_str(), now.control()), ("Yes", Control::Choose));
}

#[test]
fn a_busy_machine_says_what_it_waits_for() {
    let mut tailnet = Tailnet::new();
    tailnet.add("devbox", "devbox", true, json!({}));
    tailnet.add("ohmacky", "ohmacky", false, json!({}));

    let row = tailnet.row("devbox", &["devbox"]);
    assert_eq!(row.says(), "Yes · fix-login is running on devbox (delta)");
    assert_eq!(row.dimmed().unwrap(), "fix-login is running on devbox (delta). Change this when it's done.");
    let row = tailnet.row("ohmacky", &["ohmacky"]);
    assert_eq!((row.says().as_str(), row.control()), ("No · fix-login is running on ohmacky (delta)", Control::TurnOn));
    assert_eq!(row.dimmed().unwrap(), "fix-login is running on ohmacky (delta). Turn this on when it's done.");

    // The global switch is saved, and waits for the worker.
    tailnet.global_switch(true);
    let row = tailnet.row("devbox", &["devbox"]);
    assert_eq!(row.says(), "Yes · switches when its workers finish");
    assert!(row.is_pending && row.dimmed().is_some());
    let row = tailnet.row("devbox", &[]);
    assert_eq!(row.says(), "Yes · switching");
    assert!(row.dimmed().is_none());

    let to = ssh::Connection::Tailscale { host_name: "devbox.tail0000.ts.net".into() };
    ssh::set_connection("devbox", &to, false).unwrap();
    assert_eq!(tailnet.row("devbox", &[]).says(), "Yes");
}

#[test]
fn offline_own_server_no_longer_and_waiting() {
    let mut tailnet = Tailnet::new();
    let seen = Utc::now() - chrono::TimeDelta::hours(2);
    tailnet.add("devbox", "devbox", false, json!({ "tailscale": "offline", "last_seen": seen }));
    let row = tailnet.row("devbox", &["devbox"]);
    assert_eq!((row.says().as_str(), row.control()), ("Offline · last seen 2h ago", Control::None));
    assert_eq!(row.busy, None, "nothing can be done there anyway");

    // What was chosen still shows, and can't be changed until it's back.
    ssh::set_choice("devbox", Some(Use::On)).unwrap();
    let row = tailnet.row("devbox", &[]);
    assert_eq!((row.control(), row.choice), (Control::Choose, Some(Use::On)));
    assert_eq!(row.dimmed().unwrap(), "devbox is offline. Change this when it's back.");

    tailnet.add("devbox", "devbox", true, json!({ "own_server": true }));
    let row = tailnet.row("devbox", &[]);
    assert_eq!(row.says(), "No · your SSH config uses another SSH server there");
    assert_eq!(row.control(), Control::None);

    tailnet.add("devbox", "devbox", false, json!({}));
    let row = tailnet.row("devbox", &[]);
    assert_eq!((row.says().as_str(), row.control()), ("No longer", Control::TurnOn));

    let approval = json!({ "link": "https://login.tailscale.com/a/1", "asked": Utc::now(), "pid": std::process::id() });
    tailnet.add("devbox", "devbox", true, json!({ "approval": approval }));
    let row = tailnet.row("devbox", &[]);
    assert_eq!(row.says(), "Yes · needs you to approve the sign-in");
    assert_eq!(row.approval, ApprovalLink::read("https://login.tailscale.com/a/1"));
}

#[test]
fn only_what_shelbi_turned_on_can_be_turned_off_there() {
    let mut tailnet = Tailnet::new();
    tailnet.add("ohmacky", "ohmacky", true, json!({}));
    let labels = |row: &Machine| row.picks().iter().map(|p| p.label(&row.name)).collect::<Vec<_>>();
    assert_eq!(labels(&tailnet.row("ohmacky", &[])), ["Automatic", "On", "Off"]);
    ssh::note_turned("ohmacky", true).unwrap();
    let row = tailnet.row("ohmacky", &[]);
    assert_eq!(labels(&row), ["Automatic", "On", "Off", "Turn Off on ohmacky…"]);
    assert_eq!(row.choice, Some(Use::On));
}

// --- The table --------------------------------------------------------------

#[test]
fn a_choice_shows_at_once_and_a_refused_one_goes_back() {
    let mut table = SshTable::default();
    table.set_machines(every_row());
    let shown = |table: &SshTable| table.machine("n-devbox").unwrap().choice;

    assert_eq!(table.choose("n-devbox", None), None, "it's that already");
    let choice = table.choose("n-devbox", Some(Use::Off)).unwrap();
    assert_eq!((choice.host.as_str(), choice.choice), ("devbox", Some(Use::Off)));
    assert_eq!(shown(&table), Some(Use::Off));
    // A look that ends meanwhile doesn't know of it yet.
    table.set_machines(every_row());
    assert_eq!(shown(&table), Some(Use::Off));
    assert_eq!(table.choose("n-ours", Some(Use::Off)), None, "one at a time");

    table.chosen(Err("fix-login is running on devbox (delta). Turn this off when it's done.".into()));
    assert_eq!(shown(&table), None);
    assert!(table.refused("n-devbox").unwrap().starts_with("fix-login is running"));
    assert_eq!(table.refused("n-ours"), None);

    table.choose("n-devbox", Some(Use::On)).unwrap();
    assert_eq!(table.refused("n-devbox"), None);
    table.chosen(Ok(()));
    assert_eq!((shown(&table), table.is_saving()), (Some(Use::On), false));

    for dimmed in ["n-busy", "n-switching", "n-ohmacky", "n-mac2", "n-away"] {
        assert_eq!(table.choose(dimmed, Some(Use::On)), None, "{dimmed}");
    }
}

// --- The dialog -------------------------------------------------------------

struct Dialog {
    fake: Arc<FakeSsh>,
    dialog: SshDialog,
}

fn ask(turn: Turn, fake: FakeSsh, installer: FakeInstaller) -> Dialog {
    let fake = Arc::new(fake);
    let machine = machine("ohmacky", if turn.is_on() { Offers::No } else { Offers::Yes });
    let dialog =
        SshDialog::ask_on(None, &machine, turn, 1, fake.clone(), Arc::new(installer), spawn_thread(), Arc::new(|| {}));
    Dialog { fake, dialog }
}

impl Dialog {
    fn until(&self, what: &str, is_so: impl Fn(&View) -> bool) -> View {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let view = self.dialog.view();
            if is_so(&view) {
                return view;
            }
            assert!(Instant::now() < until, "{what}: {view:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn labels(&self) -> Vec<String> {
        self.dialog.view().buttons().into_iter().map(|b| b.label).collect()
    }
}

#[test]
fn nothing_runs_without_consent() {
    let mut d = ask(Turn::On, FakeSsh::default(), FakeInstaller::default());
    let view = d.dialog.view();
    assert_eq!(view.title(), "Turn on Tailscale SSH on ohmacky?");
    assert_eq!((view.will_run().as_str(), view.command()), ("Shelbi will run this on ohmacky:", "tailscale set --ssh"));
    let means = view.means().join("\n");
    for said in [
        "Anyone your tailnet policy allows",
        "will hang, yours included. 1 shell is open there.",
        "approve the sign-in in a browser",
        "ohmacky turns it back off by itself within a minute",
    ] {
        assert!(means.contains(said), "{said}: {means}");
    }
    assert!(!View::ask("ohmacky", Turn::On, 0).means().join("\n").contains("open there"));
    assert!(View::ask("ohmacky", Turn::On, 3).means().join("\n").contains("3 shells are open there."));
    assert_eq!(d.labels(), ["Cancel", "Turn On Tailscale SSH"]);

    // Nothing but the button that agrees does anything.
    for press in [Press::OpenLink, Press::TryAgain, Press::CheckAgain, Press::SetUp, Press::Close] {
        assert_eq!(d.dialog.press(press), Pressed::Stay);
    }
    assert_eq!(d.dialog.escape(), Pressed::Close);
    assert_eq!(d.dialog.press(Press::Cancel), Pressed::Close);
    let fake = d.fake.clone();
    drop(d);
    assert!(fake.calls().is_empty());
}

#[test]
fn it_turns_on_after_an_approval_whose_link_only_a_press_opens() {
    let fake = FakeSsh::default();
    let link = ApprovalLink::read("https://login.tailscale.com/a/123").unwrap();
    fake.waits(&[Progress::Checking, Progress::Changing, Progress::NeedsApproval { link: link.clone() }]);
    let mut d = ask(Turn::On, fake, FakeInstaller::default());
    assert_eq!(d.dialog.press(Press::Confirm), Pressed::Stay);
    let view = d.until("the link", |v| v.link().is_some());
    assert!(view.message().unwrap().starts_with("ohmacky needs you to approve the sign-in on Tailscale"));
    assert_eq!(d.labels(), ["Cancel", "Open Link"]);
    assert_eq!(d.dialog.press(Press::Confirm), Pressed::Stay, "it runs already");
    assert_eq!(d.dialog.press(Press::OpenLink), Pressed::Open(link.to_string()));

    // Cancel undoes it, and says how that ended.
    assert_eq!(d.dialog.press(Press::Cancel), Pressed::Stay);
    let view = d.until("it's undone", |v| matches!(v.phase, Phase::Failed(_)));
    assert_eq!(view.message().unwrap(), "Cancelled. ohmacky turned Tailscale SSH back off.");
    assert_eq!(d.fake.calls(), ["turn on ohmacky", "undone ohmacky"]);

    d.fake.answer(&[Progress::Checking, Progress::SigningIn], Ok(()));
    d.dialog.press(Press::TryAgain);
    let view = d.until("done", |v| v.phase == Phase::Done);
    assert_eq!(view.message().unwrap(), "Shelbi signs in to ohmacky with Tailscale SSH now.");
    assert_eq!((d.labels(), d.dialog.escape()), (vec!["Done".to_string()], Pressed::Close));
}

#[test]
fn closing_it_midway_undoes_the_change() {
    for closes in ["dropped", "cancelled, then closed"] {
        let fake = FakeSsh::default();
        fake.waits(&[Progress::Changing]);
        let mut d = ask(Turn::On, fake, FakeInstaller::default());
        d.dialog.press(Press::Confirm);
        d.until(closes, |v| matches!(v.phase, Phase::Running { progress: Progress::Changing, .. }));
        if closes != "dropped" {
            d.dialog.press(Press::Cancel);
            assert!(d.dialog.view().phase != Phase::Done);
        }
        let fake = d.fake.clone();
        drop(d);
        let until = Instant::now() + Duration::from_secs(10);
        while fake.calls().last().unwrap() != "undone ohmacky" {
            assert!(Instant::now() < until, "{closes}: {:?}", fake.calls());
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

#[test]
fn a_cancel_before_anything_changed_just_closes() {
    let fake = FakeSsh::default();
    fake.waits(&[]);
    let mut d = ask(Turn::On, fake, FakeInstaller::default());
    d.dialog.press(Press::Confirm);
    assert_eq!(d.labels(), ["Cancel"]);
    assert_eq!(d.dialog.escape(), Pressed::Close);
}

#[test]
fn a_refusal_shows_both_rules_and_whom_they_let_in() {
    let fake = FakeSsh::default();
    fake.answer(&[], Err(refused("ohmacky")));
    let mut d = ask(Turn::On, fake, FakeInstaller::default());
    d.dialog.press(Press::Confirm);
    let view = d.until("refused", |v| v.policy().is_some());
    let rules = rules(view.policy().unwrap()).unwrap();
    assert_eq!(rules.iter().map(|(title, _)| *title).collect::<Vec<_>>(), [
        "Add this rule to your tailnet policy",
        "Or allow only this computer",
    ]);
    assert!(rules[0].1.allows.contains("iphone-14-pro") && rules[1].1.allows.starts_with("Only mac1"));
    assert_eq!(d.labels(), ["Close", "Try Again"]);
    let none = Suggestion::None("No rule can allow it.".into());
    assert_eq!(super::rules(&none), Err("No rule can allow it."));
}

#[test]
fn check_again_only_signs_in() {
    let fake = FakeSsh::default();
    fake.answer(&[], Err(by_hand("ohmacky")));
    fake.answer(&[Progress::SigningIn], Ok(()));
    let mut d = ask(Turn::On, fake, FakeInstaller::default());
    d.dialog.press(Press::Confirm);
    let view = d.until("the steps", |v| !v.steps().is_empty());
    assert_eq!(view.steps().iter().filter_map(|s| s.copy).collect::<Vec<_>>(), [
        "sudo tailscale set --ssh",
        "sudo tailscale set --ssh=false",
    ]);
    assert_eq!(d.labels(), ["Close", "Check Again"]);
    d.dialog.press(Press::CheckAgain);
    d.until("done", |v| v.phase == Phase::Done);
    assert_eq!(d.fake.calls(), ["turn on ohmacky", "check ohmacky"]);
}

#[test]
fn a_machine_without_shelbi_is_set_up_and_then_asked_about_again() {
    let fake = FakeSsh::default();
    fake.answer(&[], Err(Failed { setup: Some(SetupKind::Install), ..by_hand("ohmacky") }));
    let mut d = ask(Turn::On, fake, FakeInstaller::default().installs(DaemonRefresh::Current));
    d.dialog.press(Press::Confirm);
    d.until("the steps", |v| !v.steps().is_empty());
    assert_eq!(d.labels(), ["Close", "Install Shelbi", "Check Again"]);
    d.dialog.press(Press::SetUp);
    d.until("the question", |v| v.phase == Phase::Ask);
    assert_eq!(d.fake.calls(), ["turn on ohmacky"], "setting it up isn't agreeing to this");

    d.fake.answer(&[], Ok(()));
    d.dialog.press(Press::Confirm);
    d.until("done", |v| v.phase == Phase::Done);
}

#[test]
fn turning_it_off_asks_too() {
    let d = ask(Turn::Off, FakeSsh::default(), FakeInstaller::default());
    let view = d.dialog.view();
    assert_eq!(view.title(), "Turn off Tailscale SSH on ohmacky?");
    assert_eq!(view.command(), "tailscale set --ssh=false");
    assert!(view.means().join("\n").contains("ohmacky turns it back on by itself within a minute"));
    assert_eq!(d.labels(), ["Cancel", "Turn Off Tailscale SSH"]);
}

/// The keys are never on what changes a machine unless the user put them there.
#[test]
fn the_keys_start_on_what_is_safe() {
    let ask = View::ask("devbox", Turn::On, 0);
    assert_eq!(ask.first_place(), Place::Press(Press::Cancel));
    assert_eq!(ask.places(), [Place::Press(Press::Cancel), Place::Press(Press::Confirm)]);

    let running = |progress| View { phase: Phase::Running { progress, cancelled: false }, ..ask.clone() };
    // Open Link came while they were on Cancel.
    let waits = running(Progress::NeedsApproval { link: ApprovalLink::read("https://login.tailscale.com/a/1").unwrap() });
    assert_eq!(waits.place_after(Place::Press(Press::Cancel)), Place::Press(Press::Cancel));
    assert_eq!(running(Progress::Changing).place_after(Place::Press(Press::Confirm)), Place::Press(Press::Cancel));
    // It came before the client looked, so they were still on the button that
    // agreed. They end up in the same place.
    for agreed in [Press::Confirm, Press::TryAgain, Press::CheckAgain] {
        assert_eq!(waits.place_after(Place::Press(agreed)), Place::Press(Press::Cancel), "{agreed:?}");
    }

    let failed = View { phase: Phase::Failed(test_support::by_hand("devbox")), ..ask };
    assert_eq!(failed.copies().len(), 4, "two commands and two rules");
    assert_eq!(failed.place_after(Place::Press(Press::Close)), Place::Copy(0));
    let copies = (0..4).map(Place::Copy);
    let rest = [Place::Policy, Place::Press(Press::Close), Place::Press(Press::CheckAgain)];
    assert_eq!(failed.places(), copies.chain(rest).collect::<Vec<_>>());
}

/// A Windows hub reaches no machine over SSH, so the dialog says that at once,
/// with nothing to agree to; elsewhere it asks.
#[test]
fn a_hub_without_ssh_says_so_instead_of_asking() {
    let refused = unsupported_here();
    assert_eq!(refused.is_some(), cfg!(windows));
    let machine = machine("ohmacky", Offers::No);
    let fake = Arc::new(FakeSsh::default());
    let dialog = SshDialog::ask(&machine, Turn::On, 0, fake.clone(), Arc::new(FakeInstaller::default()), spawn_thread(), Arc::new(|| {}));
    let view = dialog.view();
    if cfg!(windows) {
        let message = view.message().unwrap_or_default();
        assert!(message.contains("not yet supported when the Shelbi hub runs on Windows"), "{message}");
        let presses: Vec<Press> = view.buttons().iter().map(|b| b.press).collect();
        assert_eq!(presses, [Press::Close]);
    } else {
        assert_eq!(view.phase, Phase::Ask);
    }
}
