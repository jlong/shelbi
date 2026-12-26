//! `tailscale ping`: what is made of its text, and when it runs.

use super::super::ping::{self, ping_address};
use super::*;

const REFUSED: &str = "Connection refused";
const TIMED_OUT: &str = "Operation timed out";

fn text(name: &str) -> String {
    let path = format!("{}/tests/fixtures/tailnet/ping_{name}.txt", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn ssh_said(line: &str) -> Failure {
    Failure { part: FailedPart::Ssh, line: Some(line.into()), approval: None }
}

fn explained(printed: &str, line: &str) -> Option<String> {
    Pong::read(printed).explain("devbox", &ssh_said(line))
}

/// Row 22.
#[test]
fn ping_text_becomes_a_line() {
    let check = "Check its SSH server, its firewall, and that your tailnet policy allows port 22.";
    for (name, pong, reaches, short) in [
        ("direct", Pong::Direct { ms: 7 }, "directly (7 ms)", "direct, 7 ms"),
        (
            "derp",
            Pong::Relay { region: "iad".into(), ms: 32 },
            "through its relay in iad (32 ms)",
            "relayed through iad, 32 ms",
        ),
        (
            "peer_relay",
            Pong::PeerRelay { ms: 12 },
            "through another machine on your tailnet (12 ms)",
            "relayed through your tailnet, 12 ms",
        ),
    ] {
        assert_eq!(Pong::read(&text(name)), pong);
        assert_eq!(
            explained(&text(name), REFUSED).unwrap(),
            format!(
                "Tailscale reaches devbox {reaches}, but nothing accepted SSH there. \
                 Check that its SSH server is running."
            )
        );
        for line in [TIMED_OUT, "No route to host", "command did not finish within 10s"] {
            assert_eq!(
                explained(&text(name), line).unwrap(),
                format!("Tailscale reaches devbox {reaches}, but SSH got no answer. {check}")
            );
        }
        assert_eq!(pong.short().unwrap(), short);
    }
    assert_eq!(
        explained(&text("no_reply"), TIMED_OUT).unwrap(),
        "Tailscale lists devbox as online, but it didn't answer. It may have just gone to sleep."
    );
    // Relays answer first; the way it settled on is the last one.
    let settled = format!("{}\n{}", text("derp"), text("direct"));
    assert_eq!(Pong::read(&settled), Pong::Direct { ms: 7 });
    let odd = |via: &str, took: &str| Pong::read(&format!("pong from a via b in c (100.64.0.3) via {via} in {took}\n"));
    assert_eq!(odd("192.0.2.3:41641", "1.234s"), Pong::Direct { ms: 1234 });
    assert_eq!(odd("[2001:db8::1]:41641", "0s").short().unwrap(), "direct, under 1 ms");
}

/// Row 23.
#[test]
fn unreadable_ping_adds_nothing() {
    for printed in [
        "",
        "devbox answered in 7ms",
        "pong from devbox (100.64.0.3) via carrier pigeon in 7ms",
        "pong from devbox (100.64.0.3) via 192.0.2.3:41641 in a while",
        "pong from devbox (100.64.0.3) via 192.0.2.3:41641 in -7ms",
        "ping \"100.64.0.4\" timed out",
        "ping \"100.64.0.4\" timed out\nping \"100.64.0.4\" wurde abgebrochen",
        "no matching peer",
    ] {
        let pong = Pong::read(printed);
        assert_eq!(pong, Pong::Unreadable, "{printed}");
        assert_eq!((explained(printed, REFUSED), pong.short()), (None, None));
    }
}

#[test]
fn no_line_says_the_network_is_fine() {
    for name in ["direct", "derp", "peer_relay", "no_reply"] {
        for line in [REFUSED, TIMED_OUT] {
            let said = explained(&text(name), line).unwrap().to_lowercase();
            for claim in ["network is", "fine", "works", "ok"] {
                assert!(!said.split_whitespace().any(|w| w == claim) && !said.contains("network is"), "{said}");
            }
        }
    }
}

#[test]
fn only_ssh_that_didnt_connect_is_worth_a_ping() {
    assert!(ssh_said(REFUSED).is_worth_a_ping() && ssh_said(TIMED_OUT).is_worth_a_ping());
    for part in [FailedPart::SignIn, FailedPart::Shelbi] {
        let failure = Failure { part, line: Some(TIMED_OUT.into()), approval: None };
        assert!(!failure.is_worth_a_ping());
        assert_eq!(Pong::NoReply.explain("devbox", &failure), None);
    }
    // It connected, or never got as far as an address.
    for line in ["Connection reset by peer", "Could not resolve hostname devbox: nodename nor servname provided"] {
        assert!(!ssh_said(line).is_worth_a_ping(), "{line}");
    }
    assert!(!Failure { part: FailedPart::Ssh, line: None, approval: None }.is_worth_a_ping());
}

impl Home {
    /// A tailnet where `hosts` are in use, whose `tailscale ping` prints
    /// `answer` after `first`.
    fn answering(hosts: &[&str], first: &str, answer: &str) -> Home {
        let home = Home::with("running");
        home.uses(hosts);
        std::fs::write(home.dir.join("pong"), answer).unwrap();
        home.script(&format!(
            "case \"$1\" in\nping) echo \"$*\" >> \"$dir/pings\"; {first}\ncat \"$dir/pong\"; exit 1;;\n\
             *) cat \"$dir/status.json\";;\nesac"
        ));
        ran(refresh_if_due().unwrap());
        home
    }

    fn pings(&self) -> usize {
        self.lines("pings")
    }

    /// Change the file as it stands.
    fn change(&self, change: impl Fn(&mut TailnetFile)) {
        rewrite(|file| {
            let mut file = file.unwrap().clone();
            change(&mut file);
            Some(file)
        })
        .unwrap();
    }
}

#[test]
fn a_machine_is_pinged_once_in_five_minutes() {
    let home = Home::answering(&["100.64.0.3", "jlong@100.64.0.3"], ":", &text("direct"));
    let direct = Some(Pong::Direct { ms: 7 });
    assert_eq!(ping("100.64.0.3", false), direct);
    let ran_with = std::fs::read_to_string(home.dir.join("pings")).unwrap();
    assert_eq!(ran_with, "ping --c 3 --timeout 2s 100.64.0.3\n");
    // Again, and by another name for it.
    assert_eq!((ping("100.64.0.3", false), ping("jlong@100.64.0.3", false)), (direct.clone(), direct.clone()));
    assert_eq!(home.pings(), 1);
    // Try Again asks again.
    assert_eq!((ping("100.64.0.3", true), home.pings()), (direct.clone(), 2));
    // A refresh keeps the result, one that failed too, until it's old.
    ran(refresh_if_older_than(Duration::ZERO).unwrap());
    assert_eq!((ping("100.64.0.3", false), home.pings()), (direct.clone(), 2));
    home.change(|f| f.pings.get_mut("nDevbox").unwrap().at -= PING_AGAIN);
    assert_eq!((ping("100.64.0.3", false), home.pings()), (direct, 3));
    home.change(|f| f.pings.get_mut("nDevbox").unwrap().at -= PING_AGAIN);
    assert!(ran(refresh_if_older_than(Duration::ZERO).unwrap()).pings.is_empty(), "and then drops it");
}

/// One that told us nothing counts too, or an error on screen would run it on
/// every look.
#[test]
fn an_unreadable_ping_counts_toward_the_limit() {
    let home = Home::answering(&["100.64.0.3"], ":", "devbox says hello\n");
    assert_eq!(ping("100.64.0.3", false), Some(Pong::Unreadable));
    assert_eq!((ping("100.64.0.3", false), home.pings()), (Some(Pong::Unreadable), 1));
}

#[test]
fn a_ping_never_runs_when_it_cant_help() {
    let home = Home::answering(&["100.64.0.3", "100.64.0.4"], ":", &text("direct"));
    // Offline, not on the tailnet, and unknown.
    assert_eq!((ping("100.64.0.4", true), ping("192.0.2.7", true)), (None, None));
    home.change(|f| f.hosts.get_mut("100.64.0.3").unwrap().tailscale = PeerState::Unknown);
    assert_eq!(ping("100.64.0.3", true), None);
    // Online, but renamed: its new name is the answer.
    home.change(|f| {
        let host = f.hosts.get_mut("100.64.0.3").unwrap();
        (host.tailscale, host.renamed_to) = (PeerState::Online, Some("devbox2".into()));
    });
    assert_eq!(ping("100.64.0.3", true), None);
    home.change(|f| f.hosts.get_mut("100.64.0.3").unwrap().renamed_to = None);
    // What it knew is too old to go by.
    home.change(|f| f.checked_at -= TimeDelta::hours(1));
    assert_eq!(ping("100.64.0.3", true), None);
    home.change(|f| f.checked_at = Utc::now());
    // Turned off.
    home.config("tailscale:\n  enabled: false\n");
    assert_eq!(ping("100.64.0.3", true), None);
    assert_eq!(home.pings(), 0);
    home.config("");
    assert!(ping("100.64.0.3", true).is_some());
}

#[test]
fn turning_it_off_during_a_ping_says_nothing() {
    let home = Home::answering(&["100.64.0.3"], ": > \"$dir/started\"; sleep 1;", &text("direct"));
    std::thread::scope(|s| {
        let pinging = s.spawn(|| ping("100.64.0.3", false));
        while !home.has("started") {
            std::thread::sleep(Duration::from_millis(5));
        }
        home.config("tailscale:\n  enabled: false\n");
        assert_eq!(pinging.join().unwrap(), None);
    });
}

/// A machine being typed into a form isn't in use yet.
#[test]
fn a_host_not_in_use_is_looked_up() {
    let home = Home::answering(&[], ":", &text("direct"));
    assert!(read().unwrap().hosts.is_empty());
    assert_eq!(ping("100.64.0.3", false), Some(Pong::Direct { ms: 7 }));
    assert_eq!((ping("100.64.0.4", false), ping("192.0.2.7", false)), (None, None));
    assert_eq!(home.pings(), 1);
}

/// A machine that doesn't answer takes the whole six seconds, and the CLI is
/// killed before its last line.
#[test]
fn a_ping_killed_at_its_deadline_still_counts() {
    let home = Home::answering(&["100.64.0.3"], "head -2 \"$dir/pong\"; sleep 60;", &text("no_reply"));
    let started = Instant::now();
    assert_eq!(ping("100.64.0.3", false), Some(Pong::NoReply));
    assert!(started.elapsed() < Duration::from_secs(9), "took {:?}", started.elapsed());
    drop(home);
}

/// The other processes of [`processes_share_one_ping`]: a no-op in an ordinary
/// run of the suite.
#[test]
fn ping_in_a_second_process() {
    if std::env::var_os("SHELBI_TEST_TAILNET_PING").is_some() {
        assert_eq!(ping("100.64.0.3", false), Some(Pong::Direct { ms: 7 }));
    }
}

#[test]
fn processes_share_one_ping() {
    let home = Home::answering(&["100.64.0.3"], ": > \"$dir/started\"; sleep 2;", &text("direct"));
    std::thread::scope(|s| {
        let mine = s.spawn(|| ping("100.64.0.3", false));
        while !home.has("started") {
            std::thread::sleep(Duration::from_millis(5));
        }
        let others: Vec<_> = (0..3)
            .map(|_| {
                std::process::Command::new(std::env::current_exe().unwrap())
                    .args(["--exact", "tailnet::tests::ping::ping_in_a_second_process"])
                    .env("SHELBI_TEST_TAILNET_PING", "1")
                    .stdout(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            })
            .collect();
        // Someone who asks again joins it as well.
        assert_eq!(ping("100.64.0.3", true), Some(Pong::Direct { ms: 7 }));
        assert_eq!(mine.join().unwrap(), Some(Pong::Direct { ms: 7 }));
        for mut other in others {
            assert!(other.wait().unwrap().success());
        }
    });
    assert_eq!(home.pings(), 1);
}

/// What `workspace list` shows: the last result while it counts, never a run.
#[test]
fn the_last_ping_is_shown_while_it_counts() {
    let home = Home::answering(&["100.64.0.3"], ":", &text("direct"));
    let line = || last_diagnosis("100.64.0.3", "devbox", &ssh_said(REFUSED));
    assert_eq!(line(), None);
    ping("100.64.0.3", false);
    assert!(line().unwrap().starts_with("Tailscale reaches devbox directly (7 ms)"));
    assert_eq!(last_diagnosis("100.64.0.3", "devbox", &Failure { part: FailedPart::Shelbi, line: None, approval: None }), None);
    // It answered since.
    std::thread::sleep(Duration::from_millis(5));
    note_answer("100.64.0.3");
    assert_eq!(line(), None);
    home.change(|f| f.hosts.get_mut("100.64.0.3").unwrap().last_ssh_ok = None);
    assert!(line().is_some());
    home.change(|f| f.hosts.get_mut("100.64.0.3").unwrap().tailscale = PeerState::Offline);
    assert_eq!(line(), None);
    home.change(|f| f.hosts.get_mut("100.64.0.3").unwrap().tailscale = PeerState::Online);
    home.change(|f| f.pings.get_mut("nDevbox").unwrap().at -= PING_AGAIN);
    assert_eq!((line(), home.pings()), (None, 1));
}

#[test]
fn pings_go_to_the_ipv4_address() {
    let ips = ["fd7a:115c:a1e0::3", "100.64.0.3"].map(|ip| ip.parse().unwrap());
    assert_eq!(ping_address(&ips).unwrap(), ips[1]);
    assert_eq!((ping_address(&ips[..1]), ping_address(&[])), (Some(ips[0]), None));
    // What a newer Shelbi writes isn't a broken file.
    let newer: ping::Ping = serde_json::from_str(r#"{"at":"2026-12-15T15:00:00Z","answer":{"via":"moon","ms":3}}"#).unwrap();
    assert_eq!(newer.answer, Some(Pong::Unreadable));
}
