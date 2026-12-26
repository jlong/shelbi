//! Evidence, the verdict on it, and the words.

use super::*;

/// A file from 15:00:00 in which `devbox` has this evidence.
fn file_with(host: TailnetHost) -> TailnetFile {
    let mut file = file_of(&status("running"), at("15:00:00"));
    file.hosts.insert("devbox".into(), TailnetHost { peer: "nDevbox".into(), ..host });
    file
}

fn refused(part: FailedPart) -> Failure {
    Failure { part, line: Some("Connection refused".into()), approval: None }
}

/// What `state` is, without its details.
fn kind(state: &MachineState) -> &'static str {
    match state {
        MachineState::Reachable => "reachable",
        MachineState::Offline(_) => "offline",
        MachineState::Unreachable(_) => "unreachable",
        MachineState::Unknown => "unknown",
    }
}

#[test]
fn every_combination_of_evidence_has_one_answer() {
    let now = at("15:00:10");
    let seen = at("14:59:30");
    // (when it answered, whether that counts, whether it's after `seen`)
    let answers = [
        (None, false, false),
        (Some(at("14:50:00")), false, false),
        (Some(at("14:59:09")), false, false),
        (Some(at("14:59:10")), true, false),
        (Some(seen), true, false),
        (Some(at("14:59:31")), true, true),
        (Some(now), true, true),
        (Some(at("15:30:00")), false, true),
    ];
    let mut checked = 0;
    for tailscale in [PeerState::Online, PeerState::Offline, PeerState::Unknown] {
        for expired in [false, true] {
            for last_seen in [None, Some(seen)] {
                for (last_ssh_ok, lately, after_seen) in answers {
                    for failed in [false, true] {
                        let host = TailnetHost { tailscale, expired, last_seen, last_ssh_ok, ..Default::default() };
                        let file = file_with(host.clone());
                        let failure = failed.then(|| refused(FailedPart::Ssh));
                        let state = machine_state(Some(&file), "devbox", failure, now);
                        let expected = if lately && (last_seen.is_none() || after_seen) {
                            "reachable"
                        } else if tailscale == PeerState::Offline {
                            "offline"
                        } else if failed {
                            "unreachable"
                        } else {
                            "unknown"
                        };
                        assert_eq!(kind(&state), expected, "failed: {failed}, {host:?}");
                        match state {
                            MachineState::Offline(it) => assert_eq!((it.last_seen, it.expired), (last_seen, expired)),
                            MachineState::Unreachable(it) => assert_eq!(it.online, tailscale == PeerState::Online),
                            _ => {}
                        }
                        checked += 1;
                    }
                }
            }
        }
    }
    assert_eq!(checked, 3 * 2 * 2 * 8 * 2);
}

/// No file, an old one, or a host that isn't on the tailnet: only the caller's
/// own attempt says anything, and Tailscale adds nothing to it.
#[test]
fn without_tailscales_word_it_is_as_if_it_were_not_there() {
    let offline = TailnetHost {
        tailscale: PeerState::Offline,
        last_seen: Some(at("14:50:00")),
        last_ssh_ok: Some(at("15:00:30")),
        ..Default::default()
    };
    let file = file_with(offline);
    for (file, host, now) in [
        (None, "devbox", at("15:00:40")),
        (Some(&file), "devbox", at("15:01:00")),
        (Some(&file), "jlong@devbox", at("15:00:40")),
    ] {
        assert_eq!(machine_state(file, host, None, now), MachineState::Unknown);
        for part in [FailedPart::Ssh, FailedPart::Shelbi] {
            let MachineState::Unreachable(it) = machine_state(file, host, Some(refused(part)), now) else { panic!() };
            assert_eq!((it.sentence("devbox"), it.failure), (None, refused(part)));
        }
    }
}

#[test]
fn online_and_refused_blames_ssh() {
    let file = file_with(TailnetHost { tailscale: PeerState::Online, ..Default::default() });
    let says = |failure| match machine_state(Some(&file), "devbox", Some(failure), at("15:00:10")) {
        MachineState::Unreachable(it) => it.sentence("devbox").unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(says(refused(FailedPart::Ssh)), "devbox is online, but SSH didn't connect: Connection refused");
    let relay = Failure { part: FailedPart::Shelbi, line: Some("shelbi: command not found".into()), approval: None };
    assert_eq!(says(relay), "devbox is online, but Shelbi's connection didn't start: shelbi: command not found");
    assert_eq!(says(Failure { part: FailedPart::Ssh, line: None, approval: None }), "devbox is online, but SSH didn't connect");
}

/// In this home's file `devbox` is offline, last seen 5 seconds after it last
/// answered.
fn home_with_an_offline_devbox() -> Home {
    let home = Home::with("running");
    home.store(&file_with(TailnetHost {
        tailscale: PeerState::Offline,
        last_seen: Some(at("15:00:00")),
        last_ssh_ok: Some(at("14:59:55")),
        ..Default::default()
    }));
    home
}

fn stored() -> TailnetFile {
    load(&file_path().unwrap()).unwrap()
}

fn verdict(now: &str) -> &'static str {
    kind(&machine_state(Some(&stored()), "devbox", None, at(now)))
}

#[test]
fn an_ssh_success_beats_an_older_last_seen() {
    let _home = home_with_an_offline_devbox();
    assert_eq!(verdict("15:00:05"), "offline");
    // Only 10 seconds after the stored answer, and noted all the same.
    note_answer_at("devbox", at("15:00:05"));
    assert_eq!(verdict("15:00:05"), "reachable");
    assert_eq!(stored().hosts["devbox"].tailscale, PeerState::Offline, "what Tailscale says is kept");
}

#[test]
fn a_live_link_beats_an_offline_peer() {
    let home = home_with_an_offline_devbox();
    let polled = |now: &str| {
        let file = stored();
        home.store(&TailnetFile { checked_at: at(now), ..file });
    };
    // A link that answers every 7 seconds, through five minutes of polls.
    for tick in 0..43 {
        let now = at("15:00:07") + TimeDelta::seconds(7 * tick);
        if tick % 3 == 0 {
            polled(&now.format("%H:%M:%S").to_string());
        }
        note_answer_at("devbox", now);
        let state = machine_state(Some(&stored()), "devbox", None, now);
        assert_eq!(state, MachineState::Reachable, "at {now}");
    }
    // The link went quiet, so Tailscale is right after all.
    polled("15:06:30");
    assert_eq!(verdict("15:06:30"), "offline");
}

#[test]
fn a_busy_link_writes_three_times_a_minute() {
    let home = Home::with("running");
    home.store(&file_with(TailnetHost { tailscale: PeerState::Online, ..Default::default() }));
    let written = || stamp(&home.dir.join("tailnet.json")).unwrap();
    let mut writes = 0;
    for second in 0..60 {
        let before = written();
        note_answer_at("devbox", at("15:00:00") + TimeDelta::seconds(second));
        writes += usize::from(written() != before);
    }
    assert_eq!(writes, 3);
    assert_eq!(stored().hosts["devbox"].last_ssh_ok, Some(at("15:00:40")));
    // The clock was set back: the stored time means nothing now.
    note_answer_at("devbox", at("12:00:00"));
    assert_eq!(stored().hosts["devbox"].last_ssh_ok, Some(at("12:00:00")));
}

#[test]
fn an_answer_is_noted_only_for_a_tailnet_machine() {
    // Without Tailscale there's nothing to write in, and none is made.
    let home = Home::empty();
    note_answer("devbox");
    assert_eq!(std::fs::read_dir(&home.dir).unwrap().count(), 0);
    drop(home);

    let home = home_with_an_offline_devbox();
    let before = stored();
    note_answer_at("github.com", at("15:00:30"));
    assert_eq!(stored(), before);
    home.config("tailscale:\n  enabled: false\n");
    note_answer_at("devbox", at("15:00:30"));
    assert_eq!(stored(), before, "off means off");
}

#[test]
fn an_offline_machine_is_described_the_same_everywhere() {
    let now = at("17:00:00");
    let seen = Offline { last_seen: Some(at("15:00:00")), expired: false };
    assert_eq!(seen.sentence("devbox", now), "devbox is offline · last seen 2h ago");
    assert_eq!(seen.short(now), "offline · last seen 2h ago");
    assert_eq!(seen.detail(now).unwrap(), "last seen 2h ago");
    let unseen = Offline { last_seen: None, expired: false };
    assert_eq!((unseen.sentence("devbox", now), unseen.detail(now)), ("devbox is offline".into(), None));
    let expired = Offline { expired: true, ..seen };
    assert_eq!(expired.sentence("devbox", now), "devbox is offline · its Tailscale key has expired");
}

#[test]
fn ages_read_the_same_everywhere() {
    let now = at("12:00:00");
    for (age, text) in [
        (TimeDelta::seconds(-200), "just now"),
        (TimeDelta::seconds(59), "just now"),
        (TimeDelta::seconds(60), "1m ago"),
        (TimeDelta::minutes(59), "59m ago"),
        (TimeDelta::minutes(60), "1h ago"),
        (TimeDelta::hours(23), "23h ago"),
        (TimeDelta::hours(24), "1d ago"),
        (TimeDelta::days(29), "29d ago"),
        (TimeDelta::days(30), "Nov 15"),
        (TimeDelta::days(400), "Nov 10, 2025"),
    ] {
        assert_eq!(ago(now - age, now), text);
    }
}

#[test]
fn an_offline_machine_is_tried_for_real_every_five_minutes() {
    let home = home_with_an_offline_devbox();
    let claimed = |now: &str| {
        let file = stored();
        home.store(&TailnetFile { checked_at: at(now), ..file });
        !claim_real_attempts(at(now)).is_empty()
    };
    // It just went offline: Tailscale is checked at once, then left alone, by
    // a daemon that restarts too.
    assert!(claimed("15:01:00"));
    assert_eq!(stored().hosts["devbox"].next_real_attempt, Some(at("15:06:00")));
    for soon in ["15:01:01", "15:03:00", "15:05:59"] {
        assert!(!claimed(soon), "{soon}");
    }
    assert!(claimed("15:06:00"));
    // It answered, so there's nothing to check.
    note_answer_at("devbox", at("15:11:00"));
    assert!(!claimed("15:11:30"));
    assert!(claimed("15:12:30"));
    // The clock was set back: the stored time means nothing now.
    assert!(claimed("15:02:00"));
    // A refresh keeps it.
    let next = TailnetFile::after(Some(&stored()), &status("running"), routes(&[("devbox", "nDevbox")]), at("15:02:20"), Duration::ZERO);
    assert_eq!(next.hosts["devbox"].next_real_attempt, Some(at("15:07:00")));
}

#[test]
fn only_an_offline_machine_is_tried_for_real() {
    for tailscale in [PeerState::Online, PeerState::Unknown] {
        let home = Home::with("running");
        home.store(&file_with(TailnetHost { tailscale, ..Default::default() }));
        let before = stored();
        assert_eq!(claim_real_attempts(at("15:00:10")), [""; 0]);
        assert_eq!(stored(), before);
    }
    // An old file says nothing about now, and off means off.
    let home = home_with_an_offline_devbox();
    assert_eq!(claim_real_attempts(at("15:10:00")), [""; 0]);
    home.config("tailscale:\n  enabled: false\n");
    assert_eq!(claim_real_attempts(at("15:00:30")), [""; 0]);
}

#[test]
fn a_host_offers_tailscale_ssh_when_its_machine_does() {
    let file = TailnetFile::after(
        None,
        &status("offers_ssh"),
        routes(&[("devbox", "nDevbox"), ("mac2", "nMac2")]),
        at("15:00:00"),
        Duration::ZERO,
    );
    let offering = |host| file.offers_ssh(host);
    assert_eq!(["devbox", "mac2", "github.com"].map(offering), [true, false, false]);
}
