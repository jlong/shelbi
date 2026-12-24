//! Screens recorded from real sessions stopped at a limit (conversation text
//! replaced), and screens that only talk about limits.

use super::*;

/// Codex CLI 0.180.0, 2026-12-22: the end of a session's last screen.
const CODEX: &str = "\
• Ran git status --short
  └ (no output)

› Continue with the next step.


■ You’ve hit your usage limit. Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits
or try again at 1:41 PM.


› Ask Codex to do anything

  GPT-6.2-Sol medium · review · Context 100% left · 5h 86% left · weekly 26% left
  ← for agents · ? for shortcuts      ⚠ 1 warning · f2 to view
";

/// Claude Code, 2026-12-21: the menu a weekly limit opens.
const CLAUDE_MENU: &str = "\
  ⎿  You've hit your weekly limit · resets Dec 21 at 11pm (America/New_York) · out of usage credits

❯ /rate-limit-options

────────────────────────────────────────────────────────────
  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically shortly
    3. Add funds to continue with usage credits
    4. Upgrade your plan

  enter to confirm · esc to cancel
";

/// Claude Code, 2026-12-19: an orchestrator at its prompt, sent a handoff
/// request it couldn't answer.
const CLAUDE_FOOTER: &str = "\
❯ [shelbi handoff request] The orchestrator pane is about to be stopped or restarted.

⏺ Usage limit reached again · set to continue automatically at 11pm
  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits

────────────────────────────────────────────────────────────
❯ 
────────────────────────────────────────────────────────────
  ⚠ Usage limit reached · limit resets 11pm
    Continuing automatically at 11pm · Esc to cancel · /usage-credits to continue now
";

fn at(text: &str) -> NaiveDateTime {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M").unwrap()
}

#[test]
fn codex_stopped_at_its_limit_is_read_with_its_reset() {
    let found = detect_codex_limit(CODEX).unwrap();
    assert_eq!(found.resets.as_deref(), Some("1:41 PM"));

    let dated = CODEX.replace("1:41 PM", "Dec 22nd, 2026 12:48 AM");
    assert_eq!(detect_codex_limit(&dated).unwrap().resets.as_deref(), Some("Dec 22nd, 2026 12:48 AM"));

    // Narrower, the message wraps more; without a reset it names none.
    let narrow = CODEX.replace(
        "Upgrade to Pro (https://chatgpt.com/explore/pro), visit https://chatgpt.com/settings/usage to purchase more credits\nor try again at 1:41 PM.",
        "To get more access\nnow, send a request to your\nadmin",
    );
    assert!(narrow.contains("send a request"));
    assert_eq!(detect_codex_limit(&narrow), Some(SessionLimit::default()));
}

#[test]
fn codexs_other_out_of_usage_errors_count_too() {
    for message in [
        "Your workspace is out of credits. Ask your workspace owner to refill in order to continue.",
        "You hit your spend cap set in your workspace. Increase your spend cap to continue.",
    ] {
        let screen = format!("• Done.\n\n■ {message}\n\n› Ask Codex to do anything\n\n  GPT-6.2-Sol medium\n");
        assert!(detect_codex_limit(&screen).is_some(), "{message}");
    }
    let other = "• Done.\n\n■ stream disconnected before completion\n\n› Ask Codex to do anything\n";
    assert_eq!(detect_codex_limit(other), None);
}

#[test]
fn a_codex_screen_that_only_mentions_the_limit_isnt_stopped() {
    let error = "■ You’ve hit your usage limit. Try again at 1:41 PM.";
    let screens = [
        // In a reply, a command's output, a diff, and the user's own message.
        format!("• Codex prints this:\n\n  {error}\n\n› Ask Codex to do anything\n"),
        format!("• Ran cat fixture.txt\n  └ {error}\n\n› Ask Codex to do anything\n"),
        format!("• Edited detector.rs (+1 -0)\n    12 +{error}\n\n› Ask Codex to do anything\n"),
        format!("› {error}\n\n› Ask Codex to do anything\n"),
        format!("• Done.\n\n› {error}\n\n  GPT-6.2-Sol medium\n"),
        // Left behind by a session that carried on.
        format!("{error}\n\n› try again\n\n• Working on it now.\n\n› Ask Codex to do anything\n"),
        format!("{error}\n\n• Working (3s • esc to interrupt)\n\n› Ask Codex to do anything\n"),
    ];
    for screen in screens {
        assert_eq!(detect_codex_limit(&screen), None, "{screen}");
    }
}

#[test]
fn a_codex_limit_whose_reset_has_passed_is_lifted() {
    let now = at("2026-12-22 14:00");
    assert!(codex_limit_lifted("1:41 PM", None, now));
    assert!(!codex_limit_lifted("2:15 PM", None, now));
    // Printed yesterday, so its reset was yesterday too.
    assert!(codex_limit_lifted("2:15 PM", Some(at("2026-12-21 11:00")), now));
    assert!(codex_limit_lifted("Dec 22nd, 2026 12:48 AM", None, now));
    assert!(!codex_limit_lifted("Dec 23rd, 2026 1:48 AM", None, now));
    assert!(!codex_limit_lifted("some other wording", None, now));
}

#[test]
fn claude_stopped_at_its_limit_is_read_from_its_menu_and_its_footer() {
    let now = Utc::now();
    let menu = in_screen(RunnerKind::Claude, CLAUDE_MENU, None, now).unwrap();
    assert_eq!(menu.limit.as_deref(), Some("weekly"));
    assert_eq!(menu.resets.as_deref(), Some("Dec 21 at 11pm (America/New_York)"));
    let footer = in_screen(RunnerKind::Claude, CLAUDE_FOOTER, None, now).unwrap();
    assert_eq!(footer.limit.as_deref(), Some("weekly"));
    assert_eq!(footer.resets.as_deref(), Some("11pm (America/New_York)"));
}

#[test]
fn a_screen_is_read_as_its_own_runners() {
    // A Codex session showing Claude's words, and the other way round.
    let now = Utc::now();
    assert_eq!(in_screen(RunnerKind::Claude, CODEX, None, now), None);
    assert_eq!(in_screen(RunnerKind::Codex, CLAUDE_FOOTER, None, now), None);
    for kind in [RunnerKind::Grok, RunnerKind::Antigravity, RunnerKind::Pi, RunnerKind::Generic] {
        assert_eq!(in_screen(kind, CODEX, None, now), None);
    }
}

#[test]
fn opencode_reports_an_exhausted_provider_but_not_a_retry() {
    let report = |reason: &str, until: Option<DateTime<Utc>>| RunnerStateReport {
        state: RunnerState::Paused,
        reason: Some(reason.into()),
        until,
        task: Some("fix-login".into()),
        at: Utc::now(),
    };
    for reason in ["provider.free-limit", "provider.quota", "provider.chatgpt-workspace-limit"] {
        assert!(in_report(&report(reason, None), "fix-login").is_some(), "{reason}");
        assert!(in_report(&report(reason, None), "another").is_none(), "another issue's report");
    }
    assert!(in_report(&report("provider.rate-limit", None), "fix-login").is_none());
    assert!(in_report(&report("provider.overloaded", None), "fix-login").is_none());
    assert!(in_report(&report("provider.free-limit", Some(Utc::now())), "fix-login").is_none());
    let working = RunnerStateReport { state: RunnerState::Working, ..report("provider.free-limit", None) };
    assert!(in_report(&working, "fix-login").is_none());
}
