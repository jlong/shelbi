//! The holder's clock, what it makes of `tailscale`'s words, and who it listens
//! to. The whole change is tested in `shelbi-cli`'s `tests/tailnet_lease.rs`.

use std::sync::Mutex;

use super::*;

fn request(turn: Turn, lease: Duration, most: Duration) -> Request {
    Request::new(turn, lease, most, 22).unwrap()
}

#[test]
fn a_lease_is_a_minute_and_ten_at_most() {
    let secs = Duration::from_secs;
    let start = Instant::now();
    let mut lease = Lease::new(&request(Turn::On, LEASE, MOST), start);
    assert_eq!(lease.ends(), start + secs(60));
    // Kept every 15 seconds, as while someone approves a sign-in.
    for kept in (15..=600).step_by(15) {
        lease.heard = start + secs(kept);
        assert_eq!(lease.ends(), start + secs((kept + 60).min(600)));
    }
    // No hub can ask for more.
    let greedy = Lease::new(&request(Turn::On, secs(9999), secs(9999)), start);
    assert_eq!((greedy.lease, greedy.most), (LEASE, MOST));
}

#[test]
fn every_request_has_a_token_of_its_own() {
    let token = || request(Turn::On, LEASE, MOST).token;
    let (one, other) = (token(), token());
    assert!(one != other && one.len() == 64);
    assert!(is_same_token(&one, &one.clone()));
    assert!(!is_same_token(&one, &other) && !is_same_token(&one, "") && !is_same_token(&one, &one[..63]));
}

#[test]
fn a_refusal_that_needs_sudo_is_told_apart() {
    let denied = "Access denied: prefs write access denied\n\nUse 'sudo tailscale set --ssh=false'.\n\
                  To not require root, use 'sudo tailscale set --operator=$USER' once.";
    assert_eq!(refusal(denied.into()), Cannot::NeedsSudo);
    let other = "tailscaled is restarting";
    assert_eq!(refusal(other.into()), Cannot::Failed { said: other.into() });
}

#[test]
fn an_answer_is_found_after_what_a_login_shell_prints() {
    let printed = "Welcome!\n{\"is\":\"cannot\",\"why\":\"mac-app\"}\r\n\n";
    assert_eq!(last_answer(printed), Some(Answer::Cannot(Cannot::MacApp)));
    // From a newer Shelbi.
    assert_eq!(last_answer(r#"{"is":"cannot","why":"moon-phase"}"#), Some(Answer::Cannot(Cannot::Other)));
    assert_eq!(last_answer::<Answer>("sh: shelbi: command not found"), None);
    let failed = Answer::Cannot(Cannot::Failed { said: "no".into() });
    assert_eq!(last_answer(&serde_json::to_string(&failed).unwrap()), Some(failed));
}

/// Run a holder against `set`, and say these words to it one after the other.
fn held(request: &Request, words: &[Word], set: &(dyn Fn(bool) -> Result<(), String> + Sync)) -> Vec<Option<Reply>> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let heard = listen(listener, request.token.clone());
    let never = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(move || run(request, &heard, set, &never));
        let say = |word: &Word| {
            let message = Message { token: request.token.clone(), word: *word };
            say(address, &message, Duration::from_secs(10)).ok()
        };
        words.iter().map(say).collect()
    })
}

#[test]
fn it_changes_nothing_before_it_is_told_to() {
    let sets = Mutex::new(Vec::new());
    let set = |on| {
        sets.lock().unwrap().push(on);
        Ok(())
    };
    let short = request(Turn::On, Duration::from_millis(300), MOST);
    assert_eq!(held(&short, &[Word::Hello], &set), [Some(Reply::Ok)]);
    assert_eq!(held(&short, &[Word::Hello, Word::Undo], &set), [Some(Reply::Ok), Some(Reply::Undone)]);
    assert!(sets.lock().unwrap().is_empty(), "the hub that never went on changed nothing");

    assert_eq!(held(&short, &[Word::Change, Word::Done], &set), [Some(Reply::Ok), Some(Reply::Ok)]);
    assert_eq!(std::mem::take(&mut *sets.lock().unwrap()), [true]);
    // Turning it off is undone by turning it on.
    let off = request(Turn::Off, Duration::from_millis(300), MOST);
    assert_eq!(held(&off, &[Word::Change], &set), [Some(Reply::Ok)]);
    assert_eq!(*sets.lock().unwrap(), [false, true]);
}

#[test]
fn it_tries_the_undo_until_that_works() {
    let sets = Mutex::new(Vec::new());
    let set = |on: bool| {
        let mut sets = sets.lock().unwrap();
        sets.push(on);
        let is_down = !on && sets.len() < 4;
        if is_down { Err("tailscaled isn't running".into()) } else { Ok(()) }
    };
    let on = request(Turn::On, LEASE, MOST);
    assert_eq!(held(&on, &[Word::Change, Word::Undo], &set), [Some(Reply::Ok), Some(Reply::Undone)]);
    assert_eq!(*sets.lock().unwrap(), [true, false, false, false]);
}

#[test]
fn a_change_that_failed_is_undone_too() {
    let sets = Mutex::new(Vec::new());
    let set = |on: bool| {
        sets.lock().unwrap().push(on);
        if on { Err("didn't finish within 15s".into()) } else { Ok(()) }
    };
    let on = request(Turn::On, LEASE, MOST);
    let said = "didn't finish within 15s".to_string();
    assert_eq!(held(&on, &[Word::Change], &set), [Some(Reply::Failed { said })]);
    assert_eq!(*sets.lock().unwrap(), [true, false], "it may have been done all the same");
}
