//! `shelbi tailscale ssh`: the global switch, and one machine's choice.
//!
//! It shows and runs what the dialog in Settings does
//! ([`shelbi_app::settings::tailscale_ssh`]). **Nothing is changed at a machine
//! before the user agrees**, at the prompt or with `--yes`.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
#[cfg(unix)]
use signal_hook::consts::SIGHUP;
use signal_hook::consts::{SIGINT, SIGTERM};

use shelbi_app::settings::tailscale::{Tailscale, NOT_FOUND, NOT_RUNNING};
use shelbi_app::settings::tailscale_ssh::{
    choice_label, read_machines, rules, Choice, Control, Failed, Machine, Offers, Phase, Progress, SshActions, Turn,
    View, ACCEPT_NOTE, ACCESS_CONTROLS, POLICY_NOTE,
};
use shelbi_orchestrator::tailscale_ssh;
use shelbi_state::tailnet::ssh::Use;
use shelbi_state::tailnet::{self, Refresh};

use crate::commands::can_prompt;

/// What runs on a machine, as the boards here say.
pub(super) fn busy(host: &str, name: &str) -> Option<String> {
    tailscale_ssh::working(host).map(|busy| busy.sentence(name))
}

/// For the report: what each machine offers, and the user's own choice for it.
pub(super) fn rows(machines: &[Machine]) -> Vec<(String, String)> {
    let row = |m: &Machine| {
        let choice = m.choice.map(|c| format!(" · set to {}", lower(Some(c)))).unwrap_or_default();
        (m.name.clone(), format!("{}{choice}", m.says()))
    };
    machines.iter().map(row).collect()
}

fn lower(choice: Option<Use>) -> String {
    choice_label(choice).to_lowercase()
}

/// `shelbi tailscale ssh <what>`. Whether the report says what it did.
pub(super) fn run(what: &[String], yes: bool) -> Result<bool> {
    let parse = |word: &str| match word {
        "on" => Ok(Some(Use::On)),
        "off" => Ok(Some(Use::Off)),
        "auto" => Ok(None),
        _ => Err(anyhow!("`{word}` isn't on, off or auto")),
    };
    if !shelbi_state::load_user_config()?.tailscale.enabled() {
        bail!("Tailscale is off in Shelbi. Run `shelbi tailscale on` first.");
    }
    let [machine, choice] = what else {
        let Some(choice) = parse(&what[0])? else {
            bail!("`auto` is for one machine: `shelbi tailscale ssh devbox auto`");
        };
        shelbi_state::update_user_config(|c| c.tailscale.set_ssh(choice == Use::On))?;
        tailscale_ssh::settle_without_daemon();
        return Ok(true);
    };
    let choice = parse(choice)?;
    let machine = find(machine)?;

    // Ctrl+C undoes it instead of leaving the machine to find out.
    let cancel = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    let signals = [SIGINT, SIGTERM, SIGHUP];
    #[cfg(windows)]
    let signals = [SIGINT, SIGTERM];
    for signal in signals {
        signal_hook::flag::register(signal, cancel.clone())?;
    }
    let asks = Asks { yes, can_prompt: can_prompt(), prompt: &prompt };
    let said = change(&tailscale_ssh::command_actions(), &machine, choice, &asks, &|line| eprintln!("{line}"), &cancel);
    println!("{}", said?);
    Ok(false)
}

/// The machine called `name`, on the tailnet or by what Shelbi gives `ssh`.
fn find(name: &str) -> Result<Machine> {
    // What the machine offers decides what is asked, so it is what is so now.
    let refresh = tailnet::refresh_if_older_than(Duration::ZERO)?;
    let file = match &refresh {
        Refresh::Recent(file) | Refresh::Ran(file) if Tailscale::from(file) == Tailscale::Running => file,
        Refresh::NotFound => bail!(NOT_FOUND),
        _ => bail!(NOT_RUNNING),
    };
    let is_it = |m: &Machine| m.name == name || tailnet::ssh::is_same_machine(&m.host, name);
    read_machines(file, &busy).into_iter().find(is_it).ok_or_else(|| {
        anyhow!("{name} isn't a machine on your tailnet that Shelbi connects to. `shelbi tailscale` lists them.")
    })
}

/// How the user agrees to a change at a machine.
struct Asks<'a> {
    yes: bool,
    can_prompt: bool,
    /// Whether they agreed to this question.
    prompt: &'a dyn Fn(&str) -> Result<bool>,
}

fn prompt(question: &str) -> Result<bool> {
    Ok(inquire::Confirm::new(question).with_default(false).prompt()?)
}

/// Do what the user asked for `machine`, and say how that ended.
fn change(
    actions: &dyn SshActions,
    machine: &Machine,
    choice: Option<Use>,
    asks: &Asks,
    tell: &dyn Fn(String),
    cancel: &AtomicBool,
) -> Result<String> {
    let name = &machine.name;
    let progress = |turn, progress| tell(progress_line(name, turn, progress));
    let turned = |turn, result: Result<(), Failed>| match result {
        Ok(()) => Ok(View { phase: Phase::Done, ..View::ask(name, turn, 0) }.message().unwrap_or_default()),
        Err(failed) => Err(anyhow!(failure(name, &failed))),
    };
    let turn = |turn| turned(turn, actions.turn(&machine.host, name, turn, &|p| progress(turn, p), cancel));
    let choose = || {
        let choice = Choice { host: machine.host.clone(), name: name.clone(), choice };
        actions.choose(&choice).map_err(|e| anyhow!(e))?;
        Ok(format!("{name}: {}", lower(choice.choice)))
    };

    match (choice, &machine.offers) {
        // Signing in is how to know that it works.
        (Some(Use::On), Offers::Yes) => {
            turned(Turn::On, actions.check(&machine.host, name, &|p| progress(Turn::On, p), cancel))
        }
        (Some(Use::On), _) if machine.control() != Control::TurnOn => bail!("{name}: {}", machine.says()),
        (Some(Use::On), _) => {
            if let Some(why) = machine.dimmed() {
                bail!(why);
            }
            match agrees(asks, &View::ask(name, Turn::On, 0), tell)? {
                Some(true) => turn(Turn::On),
                Some(false) => Ok("Nothing was changed.".into()),
                None => bail!("Nothing was changed. Add --yes to agree to this without a terminal."),
            }
        }
        (Some(Use::Off), Offers::Yes) if machine.is_ours => {
            // As for on: nothing to agree to while it couldn't be done.
            if let Some(busy) = &machine.busy {
                bail!("{busy}. Turn this off when it's done.");
            }
            match agrees(asks, &View::ask(name, Turn::Off, 0), tell)? {
                Some(true) => turn(Turn::Off),
                _ => Ok(format!("{}. {name} still accepts Tailscale SSH, which Shelbi turned on there.", choose()?)),
            }
        }
        _ => choose(),
    }
}

/// Show what would be done, and ask. `None` when nobody can be.
fn agrees(asks: &Asks, view: &View, tell: &dyn Fn(String)) -> Result<Option<bool>> {
    let means: Vec<String> = view.means().iter().map(|line| format!("  - {line}")).collect();
    tell(format!("{}\n\n{}\n  {}\n\n{}\n", view.title(), view.will_run(), view.command(), means.join("\n")));
    match (asks.yes, asks.can_prompt) {
        (true, _) => Ok(Some(true)),
        (false, true) => (asks.prompt)(&view.title()).map(Some),
        (false, false) => Ok(None),
    }
}

fn progress_line(name: &str, turn: Turn, progress: Progress) -> String {
    match progress {
        Progress::ChangingBack => format!("{name} is changing it back…"),
        Progress::NeedsApproval { link } => {
            format!("{name} needs you to approve the sign-in on Tailscale: {link}\nCtrl+C cancels it.")
        }
        progress => {
            let phase = Phase::Running { progress, cancelled: false };
            View { phase, ..View::ask(name, turn, 0) }.message().unwrap_or_default()
        }
    }
}

/// What went wrong, what to do by hand, and the rule. `name` is the machine's
/// name in the project.
fn failure(name: &str, failed: &Failed) -> String {
    let mut out = failed.message.clone();
    // The clients' Set Up and Update buttons.
    if failed.setup.is_some() {
        out += &format!("\n\nRun `shelbi machine setup {name}`, then this again.");
    }
    for (n, step) in failed.steps.iter().enumerate() {
        out += &format!("\n\n{}. {}", n + 1, step.text);
        if let Some(copy) = step.copy {
            out += &format!("\n     {copy}");
        }
    }
    match failed.policy.as_deref().map(rules) {
        None => {}
        Some(Err(why)) => out += &format!("\n\n{why}"),
        Some(Ok(rules)) => {
            for (title, rule) in rules {
                out += &format!("\n\n{title}:\n");
                rule.steps.iter().for_each(|step| out += &format!("  - {step}\n"));
                rule.text.lines().for_each(|line| out += &format!("\n    {line}"));
                out += &format!("\n\n{}", rule.allows);
            }
            out += &format!("\n\n{POLICY_NOTE} {ACCEPT_NOTE}\n{ACCESS_CONTROLS}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use shelbi_app::launch::setup::SetupKind;
    use shelbi_app::settings::tailscale_ssh::test_support::{by_hand, machine, refused, FakeSsh};

    use super::*;
    use shelbi_state::tailnet::ssh::ApprovalLink;

    struct Ran {
        said: Result<String, String>,
        /// What was told on the way.
        told: String,
        calls: Vec<String>,
        asked: Vec<String>,
    }

    /// `answer` is what the user says at a prompt, `None` without a terminal.
    fn run(fake: FakeSsh, machine: &Machine, choice: Option<Use>, yes: bool, answer: Option<bool>) -> Ran {
        let (told, asked) = (RefCell::new(String::new()), RefCell::new(Vec::new()));
        let prompt = |question: &str| {
            asked.borrow_mut().push(question.to_string());
            Ok(answer.expect("no prompt without a terminal"))
        };
        let asks = Asks { yes, can_prompt: answer.is_some(), prompt: &prompt };
        let tell = |line: String| *told.borrow_mut() += &(line + "\n");
        let said = change(&fake, machine, choice, &asks, &tell, &AtomicBool::new(false)).map_err(|e| e.to_string());
        Ran { said, told: told.take(), calls: fake.calls(), asked: asked.take() }
    }

    #[test]
    fn turning_it_on_asks_first_and_needs_yes_without_a_terminal() {
        let ohmacky = machine("ohmacky", Offers::No);
        let on = Some(Use::On);

        let no_terminal = run(FakeSsh::default(), &ohmacky, on, false, None);
        assert!(no_terminal.said.unwrap_err().contains("--yes"));
        assert!(no_terminal.told.contains("Shelbi will run this on ohmacky:\n  tailscale set --ssh\n"));
        assert!(no_terminal.calls.is_empty() && no_terminal.asked.is_empty());

        let no = run(FakeSsh::default(), &ohmacky, on, false, Some(false));
        assert_eq!(no.asked, ["Turn on Tailscale SSH on ohmacky?"]);
        assert!(no.calls.is_empty() && no.said.unwrap() == "Nothing was changed.");

        for (yes, answer) in [(false, Some(true)), (true, None)] {
            let fake = FakeSsh::default();
            let link = ApprovalLink::read("https://login.tailscale.com/a/1").unwrap();
            fake.answer(&[Progress::Checking, Progress::NeedsApproval { link }], Ok(()));
            let ran = run(fake, &ohmacky, on, yes, answer);
            assert_eq!(ran.said.unwrap(), "Shelbi signs in to ohmacky with Tailscale SSH now.");
            assert_eq!(ran.calls, ["turn on ohmacky"]);
            assert!(ran.told.contains("Anyone your tailnet policy allows"), "what it means is said with --yes too");
            assert!(ran.told.contains("approve the sign-in on Tailscale: https://login.tailscale.com/a/1"));
        }
    }

    #[test]
    fn what_cant_be_turned_on_is_refused_before_it_asks() {
        let busy = Machine { busy: Some("fix-login is running on ohmacky (delta)".into()), ..machine("ohmacky", Offers::No) };
        let said = run(FakeSsh::default(), &busy, Some(Use::On), true, None).said.unwrap_err();
        assert_eq!(said, "fix-login is running on ohmacky (delta). Turn this on when it's done.");
        let mac2 = machine("mac2", Offers::Cant(tailnet::ssh::WhyNot::App));
        let said = run(FakeSsh::default(), &mac2, Some(Use::On), true, None).said.unwrap_err();
        assert_eq!(said, "mac2: No · uses the Tailscale app, which can't accept it");

        // Found live: off said what it would do, and only then that it couldn't.
        let ours = Machine { is_ours: true, ..machine("ohmacky", Offers::Yes) };
        let busy = Machine { busy: Some("fix-login is running on ohmacky (delta)".into()), ..ours };
        let ran = run(FakeSsh::default(), &busy, Some(Use::Off), true, None);
        assert_eq!(ran.said.unwrap_err(), "fix-login is running on ohmacky (delta). Turn this off when it's done.");
        assert_eq!((ran.told.as_str(), ran.calls), ("", Vec::<String>::new()));
    }

    #[test]
    fn off_at_the_machine_itself_is_asked_about_only_where_shelbi_turned_it_on() {
        let devbox = machine("devbox", Offers::Yes);
        let theirs = run(FakeSsh::default(), &devbox, Some(Use::Off), true, None);
        assert_eq!((theirs.said.unwrap().as_str(), theirs.calls), ("devbox: off", vec!["choose devbox Off".into()]));

        let ours = Machine { is_ours: true, ..devbox };
        for answer in [None, Some(false)] {
            let kept = run(FakeSsh::default(), &ours, Some(Use::Off), false, answer);
            assert!(kept.said.unwrap().starts_with("devbox: off. devbox still accepts Tailscale SSH"));
            assert_eq!(kept.calls, ["choose devbox Off"]);
        }
        let fake = FakeSsh::default();
        fake.answer(&[], Ok(()));
        let off = run(fake, &ours, Some(Use::Off), false, Some(true));
        assert_eq!(off.said.unwrap(), "Shelbi signs in to devbox with your SSH key now.");
        assert_eq!(off.calls, ["turn off devbox"]);
    }

    #[test]
    fn a_failure_says_the_steps_and_the_rules() {
        let ohmacky = machine("ohmacky", Offers::No);
        for (failed, parts) in [
            (refused("ohmacky"), vec!["Or allow only this computer", "tag:shelbi-hub", "iphone-14-pro"]),
            (by_hand("ohmacky"), vec!["2. At ohmacky itself", "     sudo tailscale set --ssh\n", ACCESS_CONTROLS]),
            (
                Failed { setup: Some(SetupKind::Update { from: "0.17.0".into() }), ..by_hand("ohmacky") },
                vec!["\n\nRun `shelbi machine setup ohmacky`, then this again.\n\n1. Add the rule"],
            ),
        ] {
            let fake = FakeSsh::default();
            fake.answer(&[], Err(failed));
            let said = run(fake, &ohmacky, Some(Use::On), true, None).said.unwrap_err();
            for part in parts {
                assert!(said.contains(part), "{part}: {said}");
            }
        }
    }
}
