mod hosts;
mod ping;
mod ssh;
mod state;

use std::net::TcpListener;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::MutexGuard;

use super::cli::{find_in, is_up, mac_build, port_answers, run, MacBuild, RunError};
use super::*;
use crate::test_lock::LOCK;
use crate::test_support::write_executable;

fn fixture(name: &str) -> Vec<u8> {
    let path = format!("{}/tests/fixtures/tailnet/{name}.json", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn status(name: &str) -> Status {
    Status::parse(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"))
}

/// What Tailscale says about the peer called `name`.
fn state(status: &Status, name: &str) -> PeerState {
    let peer = status.peers.iter().find(|p| p.name() == name).unwrap_or_else(|| panic!("no {name}"));
    status.state_of(peer)
}

fn at(time: &str) -> DateTime<Utc> {
    format!("2026-12-15T{time}Z").parse().unwrap()
}

/// The file a reading of `status` at `now` makes, with no file before it.
fn file_of(status: &Status, now: DateTime<Utc>) -> TailnetFile {
    TailnetFile::after(None, status, Routes::default(), now, Duration::from_millis(40))
}

/// Routes that found each host to be the peer with this id.
fn routes(found: &[(&str, &str)]) -> Routes {
    let mut routes = Routes::default();
    for (host, peer) in found {
        routes.hosts.entry(host.to_string()).or_default().peer = Some(peer.to_string());
    }
    routes
}

/// A Shelbi home of its own, whose `tools.tailscale` is a script that counts
/// its runs. Holds the suite's lock, since the home is an environment
/// variable.
struct Home {
    dir: PathBuf,
    _lock: MutexGuard<'static, ()>,
}

impl Home {
    fn empty() -> Home {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let lock = LOCK.lock().unwrap();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("shelbi-tailnet-{}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::remove_var("SHELBI_ROOT");
        std::env::set_var("SHELBI_HOME", &dir);
        Home { dir, _lock: lock }
    }

    /// With a `tailscale` that prints `fixture`.
    fn with(name: &str) -> Home {
        let home = Home::empty();
        home.config("");
        home.prints(&fixture(name));
        home
    }

    fn config(&self, more: &str) {
        let cli = self.dir.join("tailscale");
        std::fs::write(self.dir.join("config.yaml"), format!("tools:\n  tailscale: {}\n{more}", cli.display())).unwrap();
    }

    fn prints(&self, output: &[u8]) {
        std::fs::write(self.dir.join("status.json"), output).unwrap();
        self.script("cat \"$dir/status.json\"");
    }

    fn script(&self, body: &str) {
        let text = format!("#!/bin/sh\ndir='{}'\necho \"$*\" >> \"$dir/runs\"\n{body}\n", self.dir.display());
        write_executable(self.dir.join("tailscale"), text);
    }

    fn runs(&self) -> usize {
        self.lines("runs")
    }

    fn lines(&self, name: &str) -> usize {
        std::fs::read_to_string(self.dir.join(name)).map_or(0, |s| s.lines().count())
    }

    /// `hosts` are recent machines.
    fn uses(&self, hosts: &[&str]) {
        let machines: Vec<_> = hosts.iter().map(|host| serde_json::json!({ "host": host })).collect();
        let recent = serde_json::json!({ "machines": machines }).to_string();
        std::fs::write(self.dir.join(RECENT_REMOTES_FILE), recent).unwrap();
    }

    fn has(&self, name: &str) -> bool {
        self.dir.join(name).exists()
    }

    /// Store `file` as if an earlier refresh had.
    fn store(&self, file: &TailnetFile) {
        rewrite(|_| Some(file.clone())).unwrap();
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        std::env::remove_var("SHELBI_HOME");
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn ran(refresh: Refresh) -> TailnetFile {
    match refresh {
        Refresh::Ran(file) => file,
        other => panic!("didn't run: {other:?}"),
    }
}

// --- Reading the status -----------------------------------------------------

#[test]
fn a_running_tailnet_reads_as_it_is() {
    let s = status("running");
    assert_eq!(s.backend, Backend::Running);
    assert_eq!(s.tailnet.as_deref(), Some("tStable1"));
    assert_eq!(s.me.as_ref().unwrap().name(), "mac1");
    assert!(s.allows_ssh);
    // By MagicDNS name: never the `HostName`, which is `localhost` for the phone.
    let names: Vec<_> = s.peers.iter().map(Node::name).collect();
    assert_eq!(names, ["devbox", "iphone-14-pro", "mac2", "ohmacky"]);
    let devbox = s.peer("nDevbox").unwrap();
    assert_eq!(devbox.dns_name, "devbox.tail0000.ts.net");
    assert_eq!(devbox.ips[0], "100.64.0.3".parse::<IpAddr>().unwrap());
    assert!(devbox.offers_ssh() && !s.peer("nMac2").unwrap().offers_ssh());
    assert_eq!(devbox.last_seen, None, "Go's zero time is no time");
    assert_eq!(state(&s, "devbox"), PeerState::Online);
    // `Active` is true for it all the same.
    assert_eq!(state(&s, "ohmacky"), PeerState::Offline);
}

#[test]
fn stopped_and_logged_out_read_as_unknown() {
    assert_eq!(status("stopped").backend, Backend::Stopped);
    let stopped = status("stopped_with_peers");
    assert_eq!(stopped.backend, Backend::Stopped);
    assert!(!stopped.peers.is_empty(), "a stopped Tailscale can still list them");
    assert!(stopped.peers.iter().all(|p| stopped.state_of(p) == PeerState::Unknown));
    let file = file_of(&stopped, at("15:00:00"));
    assert!(file.peers.is_empty(), "nothing to offer");
    assert_eq!(file.every(), IDLE_POLL);

    let logged_out = status("needs_login");
    assert_eq!((logged_out.backend, logged_out.peers.len()), (Backend::NeedsLogin, 0));
    assert_eq!(file_of(&logged_out, at("15:00:00")).every(), IDLE_POLL);
}

#[test]
fn a_derp_only_peer_is_online() {
    let s = status("derp_only");
    assert_eq!(state(&s, "devbox"), PeerState::Online);
    assert_eq!(state(&s, "mac2"), PeerState::Online, "an exit node in use changes nothing");
}

#[test]
fn an_offline_hub_trusts_no_peer() {
    let s = status("self_offline");
    assert_eq!(s.backend, Backend::Running);
    assert!(s.peers.iter().all(|p| s.state_of(p) == PeerState::Unknown));
    let file = file_of(&s, at("15:00:00"));
    assert!(!file.me.as_ref().unwrap().online);
    assert!(file.peers.iter().all(|p| p.tailscale == PeerState::Unknown && p.last_seen.is_none()));
}

#[test]
fn an_expired_peer_is_offline() {
    let s = status("expired");
    assert_eq!(state(&s, "mac2"), PeerState::Offline, "though it still says online");
    let file = TailnetFile::after(None, &s, routes(&[("mac2", "nMac2")]), at("15:00:20"), Duration::ZERO);
    assert!(file.peers.iter().all(|p| p.name != "mac2"), "the picker leaves it out");
    let host = &file.hosts["mac2"];
    assert!(host.expired && host.tailscale == PeerState::Offline && host.last_seen.is_none());
}

#[test]
fn unknown_fields_and_types_are_tolerated() {
    let parse = |json: serde_json::Value| Status::parse(json.to_string().as_bytes());
    let peer = serde_json::json!({
        "ID": "n1", "DNSName": "box.tail0000.ts.net.", "OS": 7, "Online": "yes", "LastSeen": 12, "Tags": "tag:a",
        "TailscaleIPs": ["not an ip", 4, "100.64.0.9"], "Expired": null, "sshHostKeys": {}, "Brand": ["new"],
    });
    let s = parse(serde_json::json!({
        "BackendState": "Running", "Self": { "ID": "me", "Online": true, "CapMap": [] }, "CurrentTailnet": "renamed",
        "Peer": { "a": peer, "no id": { "DNSName": "x." }, "not a peer": 3 },
    }))
    .unwrap();
    assert_eq!(s.peers.len(), 1);
    assert_eq!(s.peers[0].ips, ["100.64.0.9".parse::<IpAddr>().unwrap()]);
    assert_eq!(s.state_of(&s.peers[0]), PeerState::Unknown, "an online that isn't a bool says nothing");
    assert!(!s.allows_ssh && s.tailnet.is_none());

    // Offline since an unknown time is a peer Tailscale doesn't know about.
    let mut s = status("running");
    s.peers.iter_mut().for_each(|p| (p.online, p.last_seen) = (Some(false), None));
    assert!(s.peers.iter().all(|p| s.state_of(p) == PeerState::Unknown));

    // Nothing usable left.
    assert!(parse(serde_json::json!({ "BackendState": 4 })).is_err());
    assert!(parse(serde_json::json!([])).is_err());
    assert!(Status::parse(&fixture("garbage")).is_err());
    // A state from a later Tailscale isn't running.
    assert_eq!(parse(serde_json::json!({ "BackendState": "Paused" })).unwrap().backend, Backend::Other);
}

#[test]
fn a_tailnet_without_an_id_is_told_apart_without_its_name() {
    let of = |name: &str| {
        let json = serde_json::json!({ "BackendState": "Running", "CurrentTailnet": { "Name": name } });
        Status::parse(json.to_string().as_bytes()).unwrap().tailnet.unwrap()
    };
    assert_ne!(of("someone@example.com"), of("other@example.com"));
    assert!(!of("someone@example.com").contains("someone"));
}

#[test]
fn only_machines_shelbi_can_run_on_are_offered() {
    let names = |fixture: &str| -> Vec<String> {
        file_of(&status(fixture), at("15:00:00")).peers.into_iter().map(|p| p.name).collect()
    };
    assert_eq!(names("running"), ["devbox", "mac2", "ohmacky"], "no phone, and offline ones stay");
    assert_eq!(names("mullvad"), ["devbox", "mac2", "ohmacky"], "no exit node, no shared machine");
    assert_eq!(names("renamed"), ["devbox", "ohmacky", "studio"]);
}

// --- The file ---------------------------------------------------------------

#[test]
fn the_file_keeps_the_published_format() {
    let text = r#"{
      "version": 1, "checked_at": "2026-12-15T14:55:20Z", "every_secs": 20, "backend": "running",
      "self": { "name": "mac1", "online": true },
      "peers": [{ "id": "nA1", "name": "devbox", "dns_name": "devbox.tail0000.ts.net", "ips": ["100.64.0.12"],
                  "os": "linux", "tailscale": "online", "tags": ["tag:shelbi"], "offers_ssh": true }],
      "hosts": { "ohmacky": { "peer": "nC3", "tailscale": "offline", "last_seen": "2026-12-15T14:50:00Z",
                 "last_ssh_ok": "2026-12-15T14:49:40Z", "next_real_attempt": "2026-12-15T14:58:20Z" } }
    }"#;
    let file: TailnetFile = serde_json::from_str(text).unwrap();
    let written: serde_json::Value = serde_json::to_value(&file).unwrap();
    assert_eq!(written, serde_json::from_str::<serde_json::Value>(text).unwrap());
    // A value this build doesn't know isn't a broken file.
    let newer = text.replace("\"offline\"", "\"resting\"").replace("\"running\"", "\"paused\"");
    let file: TailnetFile = serde_json::from_str(&newer).unwrap();
    assert_eq!((file.backend, file.hosts["ohmacky"].tailscale), (Backend::Other, PeerState::Unknown));
}

#[test]
fn nothing_private_is_published() {
    let text = serde_json::to_string(&file_of(&status("running"), at("15:00:00"))).unwrap();
    for private in ["nodekey", "example.com", "MacBook", "192.0.2.", "ssh-ed25519"] {
        assert!(!text.contains(private), "{private} in {text}");
    }
}

#[test]
fn an_old_snapshot_is_ignored() {
    let home = Home::with("running");
    let mut reader = TailnetReader::default();
    home.store(&file_of(&status("running"), at("15:00:00")));
    assert!(reader.read_at(at("15:00:59")).is_some());
    assert!(reader.read_at(at("15:01:00")).is_none(), "three intervals old");
    assert!(reader.read_at(at("14:59:57")).is_some(), "a clock nudged back");
    assert!(reader.read_at(at("14:50:00")).is_none(), "from the future");
    // The interval it was written with counts, not the usual one.
    let slow = TailnetFile { every_secs: 120, ..file_of(&status("running"), at("15:00:00")) };
    home.store(&slow);
    assert!(reader.read_at(at("15:05:59")).is_some());
}

#[test]
fn an_unchanged_file_is_not_parsed() {
    let home = Home::with("running");
    let mut reader = TailnetReader::default();
    assert!(reader.read_at(at("15:00:00")).is_none());
    home.store(&file_of(&status("running"), at("15:00:00")));
    for _ in 0..50 {
        assert!(reader.read_at(at("15:00:01")).is_some());
    }
    assert_eq!((reader.file.parses, reader.config.parses), (2, 1), "once missing, once written");
    home.store(&file_of(&status("stopped"), at("15:00:20")));
    assert_eq!(reader.read_at(at("15:00:21")).unwrap().backend, Backend::Stopped);
    assert_eq!(reader.file.parses, 3);
}

#[test]
fn a_broken_or_newer_file_is_no_file() {
    let home = Home::with("running");
    let path = home.dir.join("tailnet.json");
    std::fs::write(&path, "{ \"version\": 1, \"check").unwrap();
    assert!(read().is_none());
    std::fs::write(&path, r#"{ "version": 2, "checked_at": "2999-01-01T00:00:00Z", "every_secs": 20, "backend": "running" }"#)
        .unwrap();
    assert!(read().is_none());
    ran(refresh_if_due().unwrap());
    assert_eq!(read().unwrap().backend, Backend::Running);
}

#[test]
fn a_refresh_keeps_what_shelbi_learned_about_a_host() {
    let mut before = file_of(&status("running"), at("15:00:00"));
    let devbox = TailnetHost {
        peer: "nDevbox".into(),
        last_ssh_ok: Some(at("14:59:50")),
        next_real_attempt: Some(at("15:04:00")),
        ..Default::default()
    };
    before.hosts.insert("jlong@devbox".into(), devbox.clone());
    let found = routes(&[("jlong@devbox", "nDevbox"), ("gone", "nGone")]);

    let after = TailnetFile::after(Some(&before), &status("running"), found.clone(), at("15:00:20"), Duration::ZERO);
    let now = TailnetHost { ip: "100.64.0.3".parse().ok(), tailscale: PeerState::Online, ..devbox.clone() };
    assert_eq!(after.hosts["jlong@devbox"], now);
    let unknown = TailnetHost { tailscale: PeerState::Unknown, ..now };
    assert_eq!(after.hosts["gone"].tailscale, PeerState::Unknown);

    // The same spelling, and now another machine.
    let moved = routes(&[("jlong@devbox", "nMac2")]);
    let moved = TailnetFile::after(Some(&after), &status("running"), moved, at("15:00:40"), Duration::ZERO);
    assert_eq!((moved.hosts["jlong@devbox"].last_ssh_ok, moved.hosts.len()), (None, 1));

    let failed = TailnetFile::after_failure(Some(&after), found.clone(), at("15:00:40"));
    assert_eq!(failed.hosts["jlong@devbox"], unknown, "nothing from Tailscale, and the rest kept");
    assert_eq!(failed.tailnet.as_deref(), Some("tStable1"));

    let elsewhere = TailnetFile::after(Some(&after), &status("other_tailnet"), found, at("15:00:40"), Duration::ZERO);
    assert_eq!(elsewhere.hosts["jlong@devbox"].tailscale, PeerState::Unknown, "another tailnet's machines");
    assert_eq!(elsewhere.tailnet.as_deref(), Some("tStable2"));
}

/// mac2 was quit at 16:15:56 and Tailscale said it was last seen at 16:20.
#[test]
fn a_last_seen_rounded_into_the_future_settles_on_when_it_was_noticed() {
    let mut s = status("running");
    s.peers.iter_mut().filter(|p| p.name() == "mac2").for_each(|p| {
        (p.online, p.last_seen) = (Some(false), Some(at("16:20:00.1")));
    });
    let mac2 = |f: &TailnetFile| f.peers.iter().find(|p| p.name == "mac2").unwrap().last_seen.unwrap();
    let mut file = file_of(&status("running"), at("16:15:50"));
    for now in ["16:16:10", "16:16:30", "16:25:00", "18:00:00"] {
        file = TailnetFile::after(Some(&file), &s, Routes::default(), at(now), Duration::ZERO);
        assert_eq!(mac2(&file), at("16:16:10"), "at {now}");
    }
    // It came back and dropped again while nobody was looking.
    s.peers.iter_mut().for_each(|p| p.last_seen = p.last_seen.map(|_| at("20:00:00")));
    file = TailnetFile::after(Some(&file), &s, Routes::default(), at("20:30:00"), Duration::ZERO);
    assert_eq!(mac2(&file), at("20:00:00"));
}

#[test]
fn a_large_tailnet_backs_off() {
    let mut json: serde_json::Value = serde_json::from_slice(&fixture("running")).unwrap();
    let devbox = json["Peer"].as_object().unwrap().values().find(|p| p["ID"] == "nDevbox").unwrap().clone();
    for i in 0..1200 {
        let mut peer = devbox.clone();
        peer["ID"] = format!("nBig{i}").into();
        peer["DNSName"] = format!("big{i}.tail0000.ts.net.").into();
        json["Peer"][format!("nodekey:big{i}")] = peer;
    }
    let large = Status::parse(json.to_string().as_bytes()).unwrap();
    assert_eq!(large.peers.len(), 1204);
    let every = |took| {
        TailnetFile::after(None, &large, Routes::default(), at("15:00:00"), Duration::from_millis(took)).every()
    };
    assert_eq!(every(40), POLL);
    assert_eq!(every(600), Duration::from_secs(60), "100 times what the read took");
    assert_eq!(every(5000), SLOWEST_POLL);
}

// --- Refreshing -------------------------------------------------------------

#[test]
fn a_refresh_publishes_what_tailscale_says() {
    let home = Home::with("running");
    let file = ran(refresh_if_due().unwrap());
    assert_eq!((file.backend, file.peers.len()), (Backend::Running, 3));
    assert_eq!(*read().unwrap(), file);
    assert_eq!(std::fs::read_to_string(home.dir.join("runs")).unwrap(), "status --json\n");

    assert_eq!(refresh_if_due().unwrap(), Refresh::Recent(file.clone()));
    assert_eq!(refresh_if_older_than(Duration::from_secs(5)).unwrap(), Refresh::Recent(file));
    assert_eq!(home.runs(), 1);
    ran(refresh_after_wake().unwrap());
    assert_eq!(home.runs(), 2, "a wake asks at once");
}

#[test]
fn no_tailscale_changes_nothing() {
    // No CLI: nothing runs, and nothing is left behind, not even a lock.
    let home = Home::empty();
    assert_eq!(refresh_if_due().unwrap(), Refresh::NotFound);
    assert!(read().is_none());
    assert_eq!(std::fs::read_dir(&home.dir).unwrap().count(), 0);
    drop(home);

    // Turned off: what it had found is deleted, and it never runs.
    let home = Home::with("running");
    ran(refresh_if_due().unwrap());
    let mut reader = TailnetReader::default();
    assert!(reader.read().is_some());
    home.config("tailscale:\n  enabled: false\n");
    assert!(reader.read().is_none(), "off counts before anyone deletes the file");
    for _ in 0..3 {
        assert_eq!(refresh_if_older_than(Duration::ZERO).unwrap(), Refresh::Off);
    }
    assert!(!home.has("tailnet.json") && home.runs() == 1);

    // A config that doesn't read might have said off.
    std::fs::write(home.dir.join("config.yaml"), "tailscale: [").unwrap();
    assert_eq!(refresh_if_due().unwrap(), Refresh::Off);
    drop(home);

    // Uninstalled: as if it had never been there.
    let home = Home::with("running");
    ran(refresh_if_due().unwrap());
    std::fs::remove_file(home.dir.join("tailscale")).unwrap();
    assert_eq!(refresh_if_due().unwrap(), Refresh::NotFound);
    assert!(!home.has("tailnet.json"));
}

#[test]
fn turning_it_off_during_a_run_publishes_nothing() {
    let home = Home::with("running");
    let outcome = refresh(None, false, |_| {
        home.config("tailscale:\n  enabled: false\n");
        Ok(status("running"))
    });
    assert_eq!(outcome.unwrap(), Refresh::Off);
    assert!(!home.has("tailnet.json"));
}

#[test]
fn three_failures_in_a_row_slow_it_down() {
    let home = Home::with("running");
    home.script("echo 'is Tailscale running?' >&2; exit 1");
    let now = Duration::ZERO;
    let every: Vec<_> = (0..4).map(|_| ran(refresh_if_older_than(now).unwrap()).every()).collect();
    assert_eq!(every, [POLL, POLL, IDLE_POLL, IDLE_POLL]);
    assert_eq!(read().unwrap().backend, Backend::Failing);
    home.prints(&fixture("running"));
    let back = ran(refresh_if_older_than(now).unwrap());
    assert_eq!((back.backend, back.failures), (Backend::Running, 0));
}

/// The second process of [`two_processes_refreshing_together_run_it_once`]: a
/// no-op in an ordinary run of the suite.
#[test]
fn refresh_in_a_second_process() {
    if std::env::var_os("SHELBI_TEST_TAILNET_REFRESH").is_some() {
        refresh_if_due().unwrap();
    }
}

#[test]
fn two_processes_refreshing_together_run_it_once() {
    let home = Home::with("running");
    home.script("sleep 1; cat \"$dir/status.json\"");
    let others: Vec<_> = (0..3)
        .map(|_| {
            std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "tailnet::tests::refresh_in_a_second_process"])
                .env("SHELBI_TEST_TAILNET_REFRESH", "1")
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap()
        })
        .collect();
    let mine = refresh_if_due().unwrap();
    assert!(matches!(mine, Refresh::Ran(_) | Refresh::Recent(_)));
    for mut other in others {
        assert!(other.wait().unwrap().success());
    }
    assert_eq!(home.runs(), 1);
}

#[test]
fn a_writer_never_waits_for_a_run() {
    let home = Home::with("running");
    home.uses(&["100.64.0.3"]);
    ran(refresh_if_due().unwrap());
    let mid_run = refresh(Some(Duration::ZERO), false, |_| {
        note_answer("100.64.0.3");
        Ok(status("running"))
    });
    assert!(ran(mid_run.unwrap()).hosts["100.64.0.3"].last_ssh_ok.is_some(), "noted during the run, and kept");
    drop(home);
}

// --- The CLI ----------------------------------------------------------------

#[test]
fn a_hung_cli_is_killed() {
    let home = Home::with("running");
    let cli = home.dir.join("tailscale");
    let limited = |cap| {
        let started = Instant::now();
        let out = run(&cli, &["status"], Duration::from_millis(500), cap);
        assert!(started.elapsed() < crate::TEST_WAIT, "took {:?}", started.elapsed());
        out
    };
    // One that ends by itself, before any limit.
    let ends = |cap| run(&cli, &["status"], crate::TEST_WAIT, cap);
    // A child that ignores the polite signal and holds the pipe.
    home.script("trap '' TERM; sleep 300 & echo $! > \"$dir/child\"; wait");
    // On a slow machine the limit can pass before the script has named its
    // child: run it again until it has.
    let until = Instant::now() + crate::TEST_WAIT;
    let child: i32 = loop {
        assert_eq!(limited(1 << 20), Err(RunError::TimedOut(Duration::from_millis(500))));
        let named = std::fs::read_to_string(home.dir.join("child")).unwrap_or_default();
        if let Ok(child) = named.trim().parse() {
            break child;
        }
        assert!(Instant::now() < until, "the script never named its child");
    };
    let gone = || unsafe { libc::kill(child, 0) } != 0;
    let until = Instant::now() + crate::TEST_WAIT;
    while !gone() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(gone(), "its child outlived it");

    // It closed its output and stayed.
    home.script("exec >&- 2>&-; sleep 300");
    assert_eq!(limited(1 << 20), Err(RunError::TimedOut(Duration::from_millis(500))));

    home.script("yes");
    assert_eq!(ends(1 << 16), Err(RunError::TooMuchOutput(1 << 16)));

    home.script("echo one >&2; echo 'is Tailscale running?' >&2; exit 3");
    assert_eq!(ends(1 << 16), Err(RunError::Failed(Some(3), "is Tailscale running?".into())));
    // Stdin is closed, and the app's binary is told to be the CLI.
    home.script("cat; echo \"$TAILSCALE_BE_CLI\"");
    assert_eq!(ends(1 << 16), Ok(b"1\n".to_vec()));
}

#[test]
fn no_test_runs_the_real_tailscale() {
    let home = Home::empty();
    // Whatever this machine has installed, a test finds only its own.
    assert_eq!(find_cli(), None);
    std::fs::write(home.dir.join("config.yaml"), "tools:\n  tailscale: /bin/echo\n").unwrap();
    assert_eq!(find_cli(), None);
    let refused = run(Path::new("/bin/echo"), &[], Duration::from_secs(1), 10);
    assert_eq!(refused, Err(RunError::NotInATest("/bin/echo".into())));
}

#[test]
fn the_cli_is_found_in_order() {
    let home = Home::empty();
    let place = |name: &str| {
        let dir = home.dir.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        write_executable(dir.join("tailscale"), "#!/bin/sh\n");
        dir
    };
    let (set, login, usual, app) = (place("set"), place("login"), place("usual"), place("app"));
    let cli = |dir: &Path| Some(dir.join("tailscale"));
    let find = |set: Option<PathBuf>, login: Vec<PathBuf>, usual: &[PathBuf]| {
        find_in(set.as_deref(), || login, usual, cli(&app).as_deref())
    };
    assert_eq!(find(cli(&set), vec![login.clone()], std::slice::from_ref(&usual)), cli(&set));
    assert_eq!(find(None, vec![login.clone()], std::slice::from_ref(&usual)), cli(&login));
    assert_eq!(find(None, vec![], std::slice::from_ref(&usual)), cli(&usual));
    assert_eq!(find(None, vec![], &[]), cli(&app));
    // A path that isn't there any more falls through.
    assert_eq!(find(cli(&home.dir.join("gone")), vec![login.clone()], &[]), cli(&login));
}

#[test]
fn a_quit_mac_app_is_never_asked() {
    let home = Home::empty();
    let app = home.dir.join("Tailscale.app");
    let binary = app.join("Contents/MacOS/Tailscale");
    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
    write_executable(&binary, "#!/bin/sh\n");
    let link = home.dir.join("linked");
    std::os::unix::fs::symlink(&binary, &link).unwrap();
    // As the app writes it, and quoted.
    let script = home.dir.join("script");
    write_executable(&script, format!("#!/bin/sh\n{}/Contents/MacOS/tailscale \"$@\"\n", app.display()));
    let quoted = home.dir.join("quoted");
    write_executable(&quoted, format!("#!/bin/sh\nexec \"{}/Contents/MacOS/Tailscale\" \"$@\"\n", app.display()));
    for cli in [&binary, &link, &script, &quoted] {
        assert_eq!(mac_build(cli), MacBuild::Standalone, "{}", cli.display());
    }
    std::fs::create_dir_all(app.join("Contents/_MASReceipt")).unwrap();
    for cli in [&binary, &link, &script, &quoted] {
        assert_eq!(mac_build(cli), MacBuild::AppStore, "{}", cli.display());
        assert!(!is_up(cli), "untested, so unused");
    }
    let other = home.dir.join("other");
    write_executable(&other, "#!/bin/sh\nexec /opt/tailscale/bin/tailscale \"$@\"\n");
    assert!(mac_build(&other) == MacBuild::None && is_up(&other));

    // The link to the app's port outlives the app.
    let port = home.dir.join("ipnport");
    assert!(!port_answers(&port));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    std::os::unix::fs::symlink(listener.local_addr().unwrap().port().to_string(), &port).unwrap();
    assert!(port_answers(&port));
    drop(listener);
    assert!(!port_answers(&port));

    let file = file_of(&Status::not_running(), at("15:00:00"));
    assert_eq!((file.backend, file.every()), (Backend::Stopped, IDLE_POLL));
}
