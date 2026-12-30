use super::*;
use crate::backend::android::pretend_sdk as pretend;
use shelbi_state::simulators::SimDevice;

struct Place {
    _dir: tempfile::TempDir,
    sdk: Sdk,
    own: Own,
}

impl Place {
    fn new() -> Place {
        let dir = tempfile::tempdir().unwrap();
        let (sdk, own) = (Sdk { root: dir.path().join("sdk") }, Own { root: dir.path().join("own") });
        pretend::install(&sdk.root);
        Place { _dir: dir, sdk, own }
    }

    fn runs(&self) -> Runs<'_> {
        Runs { own: &self.own }
    }

    fn make(&self, name: &str) -> String {
        let like = SimDevice { model: "1080x2400@420".into(), runtime: pretend::IMAGE.into(), ..Default::default() };
        self.own.make(&self.sdk, &like, name).unwrap()
    }

    fn wrote(&self, file: &str) -> String {
        std::fs::read_to_string(self.sdk.root.join(file)).unwrap_or_default()
    }
}

/// Ends the emulators a test started, however it ends.
impl Drop for Place {
    fn drop(&mut self) {
        for file in crate::backend::android::sdk::names(&self.own.runs()) {
            let _ = self.runs().shutdown(Some(&self.sdk), file.trim_end_matches(".json"));
        }
    }
}

fn has(args: &str, pair: &str) -> bool {
    format!(" {args} ").contains(&format!(" {pair} "))
}

#[test]
fn an_emulator_is_always_drawn_by_the_mac_and_locked_and_ends_when_left_alone() {
    let args = arguments("Phone", 5600, 8600).join(" ");
    for pair in ["-gpu host", "-grpc-use-token", "-grpc 8600", "-idle-grpc-timeout 60", "-no-window", "-no-snapshot", "-avd Phone"] {
        assert!(has(&args, pair), "{pair}: {args}");
    }
}

/// The SDK's `emulator` becomes another program as it starts. Seen just then, a
/// run was taken for one that had ended, and was left running.
#[test]
fn an_emulator_that_becomes_another_program_is_the_same_run() {
    // The last one waits for this test to end, by the same name.
    let becomes = r#"[ "$1" -gt 0 ] && exec /bin/sh -c "$0" "$0" $(($1 - 1)) -avd Phone; exec /bin/sh -c 'read end' sh -avd Phone"#;
    let mut sh = Command::new("/bin/sh");
    let mut child = sh.args(["-c", becomes, becomes, "5000", "-avd", "Phone"]).stdin(Stdio::piped()).spawn().unwrap();
    let (started, _) = process(child.id()).unwrap();
    let run = Run { pid: child.id(), started, console: 5600, grpc: 8600, token: String::new() };
    let taken_for_ended = (0..100).filter(|_| !is_it(&run, "Phone")).count();
    let _ = child.kill();
    let _ = child.wait();
    assert_eq!(taken_for_ended, 0);
    assert!(!is_it(&run, "Phone"), "it has ended now");
}

#[test]
fn a_device_is_started_known_again_and_ended() {
    let place = Place::new();
    let (runs, udid) = (place.runs(), place.make("Phone"));
    assert_eq!(runs.now(&udid), None);
    assert_eq!(runs.boot(&place.sdk, &udid).unwrap(), Boot::Started);
    // What it was really started with, not just what was meant.
    let args = place.wrote("emulator.args");
    for pair in ["-gpu host", "-grpc-use-token", "-idle-grpc-timeout 60", "-avd Phone"] {
        assert!(has(args.trim(), pair), "{pair}: {args}");
    }
    let run = runs.now(&udid).unwrap();
    assert_eq!(run.token, "sesame");
    assert!(run.console > 5585 && run.console % 2 == 0, "where Android Studio's adb doesn't look: {}", run.console);
    let kept = std::fs::metadata(place.own.runs().join("Phone.json")).unwrap();
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&kept.permissions()) & 0o777, 0o600, "it has the password");

    assert_eq!(runs.boot(&place.sdk, &udid).unwrap(), Boot::AlreadyOn);
    assert_eq!(runs.now(&udid).unwrap().id(), run.id(), "and it is still the same run");
    runs.shutdown(Some(&place.sdk), &udid).unwrap();
    assert_eq!(runs.now(&udid), None);
    assert!(!platform::pid_alive(run.pid));
    runs.shutdown(Some(&place.sdk), &udid).unwrap();

    runs.boot(&place.sdk, &udid).unwrap();
    assert_ne!(runs.now(&udid).unwrap().id(), run.id(), "another run");
}

#[test]
fn the_tools_are_kept_to_shelbis_own_folder_and_adb() {
    let place = Place::new();
    let udid = place.make("Phone");
    place.runs().boot(&place.sdk, &udid).unwrap();
    let env = place.wrote("emulator.env");
    let root = place.own.root.display().to_string();
    for key in ["HOME", "TMPDIR", "ANDROID_AVD_HOME", "ANDROID_USER_HOME", "ANDROID_EMULATOR_HOME"] {
        let line = env.lines().find(|l| l.starts_with(&format!("{key}="))).unwrap_or_else(|| panic!("no {key}"));
        assert!(line.contains(&root), "{line}");
    }
    place.runs().shutdown(Some(&place.sdk), &udid).unwrap();
    let asked = place.wrote("adb.log");
    let ports: Vec<&str> = asked.lines().map(|l| l.split(' ').take(2).last().unwrap()).collect();
    assert!(!ports.is_empty() && ports.iter().all(|p| *p == ports[0]), "{asked}");
    assert!(asked.lines().all(|l| l.starts_with("-P 15")), "never the one on 5037: {asked}");
    assert!(env.contains(&format!("ANDROID_ADB_SERVER_PORT={}", ports[0])), "the emulator calls on the same one");
    assert!(asked.contains("start-server") && asked.trim_end().ends_with("kill-server"), "it goes with the last: {asked}");
}

#[test]
fn two_at_once_get_ports_of_their_own_and_share_adb() {
    let place = Place::new();
    let (a, b) = (place.make("A"), place.make("B"));
    std::thread::scope(|s| {
        for udid in [&a, &b] {
            s.spawn(|| place.runs().boot(&place.sdk, udid).unwrap());
        }
    });
    let (runs, adb) = (place.runs(), "adb.log");
    let (first, second) = (runs.now(&a).unwrap(), runs.now(&b).unwrap());
    assert!(first.console != second.console && first.grpc != second.grpc, "{first:?} {second:?}");
    runs.shutdown(Some(&place.sdk), &a).unwrap();
    assert!(runs.now(&b).is_some() && !place.wrote(adb).contains("kill-server"));
    runs.shutdown(Some(&place.sdk), &b).unwrap();
    assert!(place.wrote(adb).contains("kill-server"));
}

#[test]
fn an_emulator_is_ended_without_its_system_image_or_the_sdk() {
    let place = Place::new();
    let (runs, a, b) = (place.runs(), place.make("A"), place.make("B"));
    for udid in [&a, &b] {
        runs.boot(&place.sdk, udid).unwrap();
    }
    let pids = [&a, &b].map(|udid| runs.now(udid).unwrap().pid);
    std::fs::remove_dir_all(place.sdk.root.join(pretend::IMAGE)).unwrap();
    runs.shutdown(Some(&place.sdk), &a).unwrap();
    assert!(!platform::pid_alive(pids[0]) && platform::pid_alive(pids[1]));
    // Nor does it take the device's own files.
    std::fs::remove_dir_all(place.own.avds()).unwrap();
    runs.shutdown(None, &b).unwrap();
    assert!(!platform::pid_alive(pids[1]));
    assert_eq!(crate::backend::android::sdk::names(&place.own.runs()), [""; 0]);
}

/// The number of an emulator that has ended may be another program's.
#[test]
fn a_process_that_isnt_the_run_is_never_ended() {
    let place = Place::new();
    let (runs, udid) = (place.runs(), place.make("Phone"));
    let mut other = Command::new("sleep").arg("60").spawn().unwrap();
    let started = process(other.id()).unwrap().0;
    let mut run = Run { pid: other.id(), started, console: 5600, grpc: 8600, token: String::new() };
    place.own.make_dirs().unwrap();
    runs.write(&udid, &run).unwrap();
    assert_eq!(runs.now(&udid), None, "it isn't an emulator");
    runs.shutdown(Some(&place.sdk), &udid).unwrap();
    assert!(other.try_wait().unwrap().is_none(), "it was ended");
    other.kill().unwrap();
    other.wait().unwrap();

    // An emulator of the same device, but not the run that was written down.
    runs.boot(&place.sdk, &udid).unwrap();
    run = runs.now(&udid).unwrap();
    runs.write(&udid, &Run { started: "Thu Jan 1 00:00:00 1970".into(), ..run.clone() }).unwrap();
    assert_eq!(runs.now(&udid), None);
    runs.shutdown(Some(&place.sdk), &udid).unwrap();
    assert!(platform::pid_alive(run.pid));
    runs.write(&udid, &run).unwrap();
}

#[test]
fn a_device_that_isnt_shelbis_is_neither_started_nor_ended() {
    let place = Place::new();
    let users = place._dir.path().join("users");
    pretend::device(&users, "Mine", "Mine", pretend::IMAGE);
    let theirs = users.join("Mine.avd").display().to_string();
    for udid in ["Mine", theirs.as_str(), "../../users/Mine"] {
        assert!(place.runs().boot(&place.sdk, udid).is_err() && place.runs().shutdown(Some(&place.sdk), udid).is_err(), "{udid}");
    }
    assert_eq!(place.wrote("emulator.args") + &place.wrote("adb.log"), "", "nothing was run");
}

#[test]
fn an_emulator_that_ends_at_once_says_what_it_said() {
    let place = Place::new();
    pretend::emulator(&place.sdk.root, "37.3.10", "echo 'INFO | hello'; echo 'FATAL | Not enough memory'; echo bye; exit 1");
    let udid = place.make("Phone");
    let e = place.runs().boot(&place.sdk, &udid).unwrap_err().to_string();
    assert!(e.contains("It said: FATAL | Not enough memory"), "{e}");
    assert_eq!(place.runs().now(&udid), None);
}
