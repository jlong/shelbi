//! Machines that only answer from a script, for this crate's tests and both
//! clients'. Nothing here reaches a machine.

use std::collections::VecDeque;
use std::time::Duration;

use super::*;

/// A row for a machine called `name`.
pub fn machine(name: &str, offers: Offers) -> Machine {
    Machine {
        id: format!("n-{name}"),
        host: name.into(),
        name: name.into(),
        offers,
        choice: None,
        is_ours: false,
        is_pending: false,
        busy: None,
        approval: None,
    }
}

/// A row in every state a machine can be in, each called by it.
pub fn every_row() -> Vec<Machine> {
    let busy = |name: &str| Some(format!("fix-login is running on {name} (delta)"));
    vec![
        machine("devbox", Offers::Yes),
        Machine { choice: Some(Use::On), is_ours: true, ..machine("ours", Offers::Yes) },
        Machine { is_pending: true, busy: busy("switching"), ..machine("switching", Offers::Yes) },
        Machine { busy: busy("busy"), ..machine("busy", Offers::Yes) },
        Machine { approval: ApprovalLink::read("https://login.tailscale.com/a/123"), ..machine("waits", Offers::Yes) },
        machine("ohmacky", Offers::No),
        Machine { busy: busy("busy-off"), ..machine("busy-off", Offers::No) },
        Machine { choice: Some(Use::On), ..machine("stopped", Offers::No) },
        machine("mac2", Offers::Cant(WhyNot::App)),
        machine("nas", Offers::Cant(WhyNot::Unsupported)),
        machine("own-port", Offers::OwnServer),
        machine("away", Offers::Offline("offline · last seen 2h ago".into())),
    ]
}

/// A refusal by the policy, with a rule for the tag every device has, and a
/// narrower one.
pub fn refused(name: &str) -> Failed {
    let rule = |from: &str, steps: &[&str], allows: &str, lets_in: &[&str]| tailnet::policy::Rule {
        text: format!(
            "\"ssh\": [{{\n  \"action\": \"accept\",\n  \"src\":    [\"{from}\"],\n  \"dst\":    [\"tag:my-devices\"],\n  \
             \"users\":  [\"jlong\"]\n}}]"
        ),
        steps: steps.iter().map(|s| s.to_string()).collect(),
        allows: allows.into(),
        lets_in: lets_in.iter().map(|s| s.to_string()).collect(),
    };
    let target = format!(
        "as jlong, with no key, on every machine that has tag:my-devices and accepts Tailscale SSH: devbox and {name}."
    );
    Failed {
        message: format!(
            "Your tailnet policy doesn't let this computer sign in to {name}. {name} turned Tailscale SSH back off."
        ),
        steps: Vec::new(),
        policy: Some(Box::new(Suggestion::Add {
            rule: rule(
                "tag:my-devices",
                &[],
                &format!(
                    "Every device that has tag:my-devices, your iphone-14-pro included, can then sign in {target} \
                     These are devbox, iphone-14-pro, mac1, mac2 and {name}."
                ),
                &["devbox", "iphone-14-pro", "mac1", "mac2", name],
            ),
            narrower: Some(rule(
                "tag:shelbi-hub",
                &["Add tag:shelbi-hub to the policy, then to mac1 only. It keeps its other tags.", "Add the rule."],
                &format!("Only mac1 can then sign in {target}"),
                &["mac1"],
            )),
        })),
        again: Again::Try,
        setup: None,
    }
}

/// What comes back where the machine couldn't undo the change.
pub fn by_hand(name: &str) -> Failed {
    let step = |text: String, copy| Step { text, copy };
    Failed {
        message: format!(
            "Changing Tailscale's settings on {name} needs sudo. The undo would too, with nobody there to type a \
             password."
        ),
        steps: vec![
            step("Add the rule to your tailnet policy first.".into(), None),
            step(
                format!("At {name} itself, or over a connection that isn't Tailscale, run this."),
                Some("sudo tailscale set --ssh"),
            ),
            step(
                format!(
                    "Press Check Again. If Shelbi can't sign in, run this at {name}. There's no automatic undo this \
                     way, so don't do it from far away."
                ),
                Some("sudo tailscale set --ssh=false"),
            ),
        ],
        again: Again::Check,
        ..refused(name)
    }
}

/// [`SshActions`] that answer from a script, and keep what they were asked.
#[derive(Default)]
pub struct FakeSsh {
    calls: Mutex<Vec<String>>,
    /// What runs on a host.
    pub busy: Mutex<Vec<(String, String)>>,
    /// What the next choice is refused with.
    pub refuse: Mutex<Option<String>>,
    #[allow(clippy::type_complexity)]
    answers: Mutex<VecDeque<(Vec<Progress>, Option<Result<(), Failed>>)>>,
}

impl FakeSsh {
    /// The next change or check says `progress`, then ends with `result`.
    pub fn answer(&self, progress: &[Progress], result: Result<(), Failed>) {
        self.answers.lock().unwrap().push_back((progress.to_vec(), Some(result)));
    }

    /// The next one says `progress`, then waits until it's cancelled. Needs a
    /// thread of its own.
    pub fn waits(&self, progress: &[Progress]) {
        self.answers.lock().unwrap().push_back((progress.to_vec(), None));
    }

    /// Everything asked of a machine so far, but for what runs there.
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn call(&self, what: String) {
        self.calls.lock().unwrap().push(what);
    }

    fn next(&self, name: &str, tell: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), Failed> {
        let (progress, result) = self.answers.lock().unwrap().pop_front().expect("an answer for this");
        progress.into_iter().for_each(tell);
        if let Some(result) = result {
            return result;
        }
        while !cancel.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
        tell(Progress::ChangingBack);
        self.call(format!("undone {name}"));
        Err(Failed {
            message: format!("Cancelled. {name} turned Tailscale SSH back off."),
            policy: None,
            ..refused(name)
        })
    }
}

impl SshActions for FakeSsh {
    fn busy(&self, host: &str, _: &str) -> Option<String> {
        self.busy.lock().unwrap().iter().find(|(h, _)| h == host).map(|(_, busy)| busy.clone())
    }

    fn choose(&self, choice: &Choice) -> Result<(), String> {
        self.call(format!("choose {} {}", choice.name, choice_label(choice.choice)));
        self.refuse.lock().unwrap().take().map_or(Ok(()), Err)
    }

    fn turn(
        &self,
        _: &str,
        name: &str,
        turn: Turn,
        tell: &dyn Fn(Progress),
        cancel: &AtomicBool,
    ) -> Result<(), Failed> {
        self.call(format!("turn {} {name}", if turn.is_on() { "on" } else { "off" }));
        self.next(name, tell, cancel)
    }

    fn check(&self, _: &str, name: &str, tell: &dyn Fn(Progress), cancel: &AtomicBool) -> Result<(), Failed> {
        self.call(format!("check {name}"));
        self.next(name, tell, cancel)
    }

    fn settle(&self) {
        self.call("settle".into());
    }
}
