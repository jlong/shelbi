use super::*;

const LAPTOP: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH me@laptop";

struct Fixture {
    _dir: tempfile::TempDir,
    phones: Phones,
    keys: PathBuf,
    runner: Runner,
    reach: Reach,
}

fn fixture() -> Option<Fixture> {
    if shelbi_core::platform::command("ssh-keygen").arg("-?").output().is_err() {
        eprintln!("no ssh-keygen here; skipped");
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("shelbi");
    let keys = dir.path().join("ssh").join("authorized_keys");
    std::fs::create_dir_all(keys.parent().unwrap()).unwrap();
    std::fs::write(&keys, format!("# my keys\n{LAPTOP}\ncommand=\"backup\" {}\n", phone_key(7))).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&keys, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    Some(Fixture {
        phones: Phones::in_home(&home),
        runner: Runner { shelbi: PathBuf::from("/opt/shelbi/bin/shelbi"), home: Some(home) },
        keys,
        reach: Reach {
            machine: "devbox".into(),
            user: "jlong".into(),
            port: 22,
            addresses: vec!["192.168.1.20".into()],
            host_keys: vec![PublicKey::parse(LAPTOP).unwrap()],
            tailscale_ssh: false,
        },
        _dir: dir,
    })
}

/// An Ed25519 public key line, different for each `n`.
fn phone_key(n: u8) -> String {
    let mut blob = crate::base64::decode("AAAAC3NzaC1lZDI1NTE5AAAAIHiAbzKNxF6x7MyV7msAbTEysb9hlnTAGx0Bq5N6xYPH").unwrap();
    *blob.last_mut().unwrap() ^= n;
    format!("ssh-ed25519 {}", crate::base64::encode(&blob))
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 12, 0, 0).unwrap()
}

fn request(name: &str, n: u8) -> PairRequest {
    PairRequest { name: name.into(), key: format!("{} phone-comment", phone_key(n)) }
}

fn started(f: &Fixture) -> (Started, String) {
    let started = f.phones.start_pairing(&f.reach, &f.runner, &f.keys, now()).unwrap();
    let id = started.pairing.as_ref().unwrap().id.clone();
    (started, id)
}

/// `SHELBI_ROOT=<home>`, quoted for the shell as the line has it.
fn root_arg(f: &Fixture) -> String {
    authorized_keys::shell_quote(&format!("SHELBI_ROOT={}", f.runner.home.as_ref().unwrap().display()))
}

fn keys_text(f: &Fixture) -> String {
    std::fs::read_to_string(&f.keys).unwrap()
}

#[test]
fn a_code_holds_the_machine_and_a_one_time_key_limited_to_pairing() {
    let Some(f) = fixture() else { return };
    let (started, id) = started(&f);
    let code = PairingCode::parse(&started.url()).unwrap();
    assert_eq!((code.machine.as_str(), code.user.as_str(), code.port), ("devbox", "jlong", 22));
    assert_eq!(code.host_keys[0].openssh_fingerprint(), PublicKey::parse(LAPTOP).unwrap().fingerprint());
    assert_eq!(code.expires, (now().timestamp() + 600) as u64);
    assert_eq!(code.one_time_key.as_ref().map(String::len), Some(43));

    let line = keys_text(&f).lines().last().unwrap().to_string();
    let root = root_arg(&f);
    assert!(line.starts_with("restrict,expiry-time=\""), "{line}");
    assert!(
        line.contains(&format!(
            "command=\"/usr/bin/env {root} /opt/shelbi/bin/shelbi remote pair-accept {id}\""
        )),
        "{line}"
    );
    assert!(line.ends_with(" shelbi-pairing"));
    assert_eq!(started.pairing.unwrap().line, line);
}

#[test]
fn a_code_works_once_and_is_refused_afterward() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let (_, id) = started(&f);
    let answer = f.phones.accept(&id, &request("John's iPhone", 1), "jlong", now());
    assert!(answer.ok, "{answer:?}");
    assert_eq!((answer.device.as_str(), answer.user.as_str()), ("johns-iphone", "jlong"));

    // The one-time key's line gave way to the phone's, limited to the relay.
    let text = keys_text(&f);
    let phone_line = format!(
        "restrict,command=\"/usr/bin/env {} /opt/shelbi/bin/shelbi relay --device johns-iphone\" {} \
         shelbi-phone:johns-iphone\n",
        root_arg(&f),
        phone_key(1)
    );
    assert_eq!(text, format!("{before}{phone_line}"));
    let state = f.phones.pairing(&id, now()).unwrap().state;
    assert!(matches!(state, PairingState::Paired { ref device, .. } if device == "johns-iphone"), "{state:?}");

    let again = f.phones.accept(&id, &request("Other", 2), "jlong", now());
    assert!(!again.ok);
    assert_eq!(again.error, "This code was already used. Show a new one and scan it.");
    assert_eq!(keys_text(&f), text, "a refused code changes nothing");
    let unknown = f.phones.accept("0123abcd", &request("Other", 2), "jlong", now());
    assert!(unknown.error.starts_with("This machine doesn't know this code"));
}

#[test]
fn a_code_expires_after_ten_minutes_and_its_line_goes() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let (_, id) = started(&f);
    let late = now() + chrono::TimeDelta::seconds(600);
    let answer = f.phones.accept(&id, &request("iPhone", 1), "jlong", late);
    assert_eq!(answer.error, "This code expired. Show a new one and scan it.");
    assert_eq!(keys_text(&f), before);
    assert_eq!(f.phones.pairing(&id, late).unwrap().state, PairingState::Expired);
    assert!(f.phones.list().unwrap().is_empty());

    // One nobody asks about is swept out when the next code is shown.
    let (_, second) = started(&f);
    f.phones.sweep(now() + chrono::TimeDelta::minutes(11));
    assert_eq!(keys_text(&f), before);
    assert_eq!(f.phones.pairing(&second, now()).unwrap().state, PairingState::Expired);
}

#[test]
fn the_line_s_expiry_is_sshd_s_own_check_too() {
    // 12:10:00 UTC rounds up to the minute, in local time.
    let at = Utc.with_ymd_and_hms(2027, 1, 1, 12, 10, 0).unwrap();
    let local = Local.from_utc_datetime(&(at + chrono::TimeDelta::seconds(59)).naive_utc());
    assert_eq!(expiry_time(at), local.format("%Y%m%d%H%M").to_string());
    assert_eq!(expiry_time(at).len(), 12);
}

#[test]
fn a_closed_code_takes_its_line_away() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let (_, id) = started(&f);
    f.phones.cancel_pairing(&id).unwrap();
    assert_eq!(keys_text(&f), before);
    let answer = f.phones.accept(&id, &request("iPhone", 1), "jlong", now());
    assert_eq!(answer.error, "This code was closed on the machine. Show a new one and scan it.");
}

#[test]
fn everything_else_in_authorized_keys_and_its_mode_stay() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let (_, id) = started(&f);
    assert!(f.phones.accept(&id, &request("iPhone", 1), "jlong", now()).ok);
    assert!(keys_text(&f).starts_with(&before));
    f.phones.remove("iphone").unwrap();
    assert_eq!(keys_text(&f), before);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f.keys).unwrap().permissions().mode() & 0o777, 0o644);
    }
}

/// The lines of `authorized_keys` that hold `phone_key(n)`.
fn lines_with(f: &Fixture, n: u8) -> Vec<String> {
    keys_text(f).lines().filter(|l| l.contains(&phone_key(n))).map(str::to_string).collect()
}

#[test]
fn a_line_shelbi_left_for_the_phone_s_key_is_replaced_by_the_new_one() {
    let Some(f) = fixture() else { return };
    // A remove that couldn't edit the file, or a Shelbi home since replaced,
    // left a line for this key and no record of it.
    let before = keys_text(&f);
    let stale = format!("restrict,command=\"/old/shelbi relay --device iphone\" {} shelbi-phone:iphone", phone_key(1));
    std::fs::write(&f.keys, format!("{stale}\n{before}")).unwrap();
    let (_, id) = started(&f);
    let answer = f.phones.accept(&id, &request("iPhone", 1), "jlong", now());
    assert!(answer.ok, "{answer:?}");

    // One line for the key, the new one, at the end; the rest as it was.
    let lines = lines_with(&f, 1);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("/opt/shelbi/bin/shelbi relay --device iphone"), "{}", lines[0]);
    assert_eq!(keys_text(&f), format!("{before}{}\n", lines[0]));
}

#[test]
fn a_line_of_the_user_s_for_the_phone_s_key_stops_the_pairing_and_the_code_still_works() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let (_, id) = started(&f);
    let with_code = keys_text(&f);
    let mine = format!("{} me@phone\n", phone_key(1));
    std::fs::write(&f.keys, format!("{mine}{with_code}")).unwrap();

    let answer = f.phones.accept(&id, &request("iPhone", 1), "jlong", now());
    assert!(!answer.ok);
    assert!(answer.error.starts_with("This phone's key is already in "), "{}", answer.error);
    assert!(answer.error.contains("in a line Shelbi didn't add"), "{}", answer.error);
    assert_eq!(keys_text(&f), format!("{mine}{with_code}"), "nothing changed");
    assert_eq!(f.phones.pairing(&id, now()).unwrap().state, PairingState::Waiting);
    assert!(f.phones.list().unwrap().is_empty());

    // Once the user takes their line out, the same code pairs.
    std::fs::write(&f.keys, &with_code).unwrap();
    assert!(f.phones.accept(&id, &request("iPhone", 1), "jlong", now()).ok);
    assert!(keys_text(&f).starts_with(&before));
}

#[test]
fn removing_a_phone_leaves_a_line_of_the_user_s_with_its_key() {
    let Some(f) = fixture() else { return };
    let (_, id) = started(&f);
    assert!(f.phones.accept(&id, &request("iPhone", 1), "jlong", now()).ok);
    let mine = format!("from=\"10.0.0.0/8\" {} me@phone", phone_key(1));
    let paired = keys_text(&f);
    std::fs::write(&f.keys, format!("{paired}{mine}\n")).unwrap();

    let removed = f.phones.remove("iphone").unwrap();
    assert_eq!(removed.lines.len(), 1);
    assert!(removed.lines[0].ends_with("shelbi-phone:iphone"));
    assert_eq!(lines_with(&f, 1), vec![mine]);
}

#[test]
fn a_bad_key_or_one_already_paired_is_refused_and_the_code_still_works() {
    let Some(f) = fixture() else { return };
    let (_, id) = started(&f);
    let bad = f.phones.accept(&id, &PairRequest { name: "x".into(), key: "ssh-dss AAAA".into() }, "jlong", now());
    assert!(!bad.ok && !bad.error.is_empty());
    assert!(f.phones.accept(&id, &request("iPhone", 1), "jlong", now()).ok);
    let (_, second) = started(&f);
    let twice = f.phones.accept(&second, &request("Again", 1), "jlong", now());
    assert_eq!(twice.error, "This phone is already paired here, as iPhone.");
}

#[test]
fn phones_get_names_of_their_own() {
    let Some(f) = fixture() else { return };
    for (n, name) in [(1, "John's iPhone"), (2, "John’s iPhone"), (3, "  "), (4, "📱📱")] {
        let (_, id) = started(&f);
        assert!(f.phones.accept(&id, &request(name, n), "jlong", now()).ok);
    }
    let ids: Vec<String> = f.phones.list().unwrap().into_iter().map(|p| p.id).collect();
    assert_eq!(ids, vec!["johns-iphone", "johns-iphone-2", "phone", "phone-2"]);
}

#[test]
fn removing_a_phone_deletes_its_key_and_ends_its_relays() {
    let Some(f) = fixture() else { return };
    let (_, id) = started(&f);
    assert!(f.phones.accept(&id, &request("iPhone", 1), "jlong", now()).ok);
    f.phones.note_use("iphone", now());
    let listed = f.phones.list().unwrap();
    assert_eq!(listed[0].last_used, Some(now()));
    assert!(f.phones.is_paired("iphone"));

    let watching = {
        let phones = f.phones.clone();
        std::thread::spawn(move || phones.watch("iphone", Duration::from_millis(20)))
    };
    let removed = f.phones.remove("IPHONE").unwrap();
    assert_eq!(removed.lines.len(), 1);
    assert!(removed.lines[0].ends_with("shelbi-phone:iphone"));
    assert!(!keys_text(&f).contains(&phone_key(1)));
    assert!(!f.phones.is_paired("iphone"));
    watching.join().unwrap();
    assert_eq!(f.phones.remove("iphone").unwrap_err(), "No phone named iphone is paired here.");
}

#[test]
fn on_tailscale_ssh_nothing_is_written() {
    let Some(f) = fixture() else { return };
    let before = keys_text(&f);
    let reach = Reach { tailscale_ssh: true, ..f.reach.clone() };
    let started = f.phones.start_pairing(&reach, &f.runner, &f.keys, now()).unwrap();
    assert!(started.tailscale_ssh && started.pairing.is_none());
    let code = PairingCode::parse(&started.url()).unwrap();
    assert!(code.tailscale_ssh && code.one_time_key.is_none() && code.expires == 0);
    assert_eq!(keys_text(&f), before);
}

#[test]
fn the_default_home_needs_no_root_in_the_command() {
    let Some(home) = std::env::var_os("HOME") else { return };
    let default = PathBuf::from(home).join(".shelbi");
    assert!(Runner::new("/bin/shelbi".into(), &default).home.is_none());
    let other = Runner::new("/bin/shelbi".into(), Path::new("/tmp/elsewhere"));
    assert_eq!(other.argv(&["relay"]), vec!["/usr/bin/env", "SHELBI_ROOT=/tmp/elsewhere", "/bin/shelbi", "relay"]);
}
