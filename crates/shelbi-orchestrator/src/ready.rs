//! Shared "wait for claude to be ready to type" helpers.
//!
//! Both the workspace dispatch path and the review-pane launch face the
//! same hazard: after we `send_line` the launch command, claude takes a
//! variable amount of time to draw its input box, and on first entry to an
//! untrusted directory tree it interposes a "trust this folder" dialog. A
//! fixed sleep either wastes time on a fast host or — worse — types the
//! prompt into the trust dialog / scrollback on a slow/fresh/remote pane,
//! where the first Enter just confirms trust and the prompt is lost.
//!
//! So instead of sleeping we poll the pane until it shows the input box,
//! accepting the trust dialog along the way (on "Yes", wherever its cursor
//! starts: [`TrustAnswerer`]). Extracted here so the
//! review flow reuses exactly the same detection the dispatch flow uses.

use shelbi_core::{Host, Result};

use crate::session_backend::{backend, Key, SessionBackend, SessionTarget};

/// How long to wait for claude's input box to appear before giving up and
/// sending the prompt anyway.
pub const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// How often to re-capture the pane while waiting for readiness.
pub const READY_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(250);

/// Extra window granted *after* the resume-from-summary dialog is answered, so
/// the compaction it kicks off has room to finish before the input box appears.
///
/// A `claude --continue` resume of an old/large session (the bug scenario ran
/// ~240k tokens) interposes a "resume from summary vs full session" dialog and
/// then, on the recommended choice, compacts the conversation — which can take
/// well over the base [`READY_TIMEOUT`] on its own. Counting that compaction
/// against the 30s readiness budget is exactly what read as a `readiness_timeout`
/// stall and aborted the dispatch with the prompt un-sent. Once we've answered
/// the dialog we know a compaction is running, so we push the deadline out by
/// this much and keep polling for the input box the compaction ends at.
pub const RESUME_COMPACTION_GRACE: std::time::Duration = std::time::Duration::from_secs(180);

/// Poll the pane until claude's input box is on screen and ready to accept
/// the initial prompt. Returns `Ok(true)` once ready, `Ok(false)` on
/// timeout. Pane-injection callers abort on timeout so they never type into an
/// unknown startup or modal screen.
///
/// ## Why this exists / what the bug actually was
///
/// The original code slept a fixed 1500ms then typed. That fails on a
/// fresh devbox workspace for a reason that is *not* terminal encoding:
/// investigation on a Linux workspace showed claude emits the `❯` prompt glyph
/// (`e2 9d af`) under both `en_US.UTF-8` and the bare `C` locale, and
/// `tmux capture-pane` preserves those bytes intact. So a single-glyph probe
/// matches fine on Linux — encoding is a red herring.
///
/// The real fragility is twofold:
///  1. `❯` is *ambiguous*: it is also the menu cursor in claude's modal
///     dialogs (`❯ 1. Yes, I trust this folder`), so a probe keyed on the
///     glyph alone can fire on a dialog instead of the input box.
///  2. On first entry to an untrusted directory tree claude shows a "trust
///     this folder" dialog and waits. The hub rarely sees it (its work_dir
///     tree is already trusted), but a fresh devbox does — and a fixed sleep
///     types the task body straight into that dialog, where the first Enter
///     just confirms trust and the prompt is lost.
///
/// So we (a) accept the trust dialog (shelbi owns these worktrees, so
/// trusting them is implied by the assignment) and (b) key readiness on
/// signals unique to the *input box*, never present in a modal menu.
///
/// Accepting is not a bare Enter: from Claude Code 2.1.286 the prompt's cursor
/// starts on "No, exit", so Enter quit Claude and the dispatch went `stuck`.
/// [`TrustAnswerer`] reads the cursor off the screen, moves it to "Yes" if it
/// has to, and sends Enter only once the screen shows it there.
///
/// ## The resume-from-summary dialog
///
/// On a `claude --continue` resume of an old/large session, Claude interposes a
/// third startup modal before the input box — a "resume from summary vs full
/// session" prompt (see [`is_resume_summary_dialog`]). Like the trust dialog it
/// draws neither an input-box footer nor a busy spinner, so a probe keyed on the
/// input box alone sits until [`READY_TIMEOUT`] and aborts the resume with the
/// prompt un-sent (the reported bug). We answer it with the recommended default
/// (resume from summary — the pre-highlighted option, selected by a bare Enter),
/// then grant [`RESUME_COMPACTION_GRACE`] for the compaction it starts so a slow
/// summarize doesn't itself read as a stall. This only fires on a resume; a cold
/// dispatch never shows the dialog, so keying it in unconditionally is safe.
///
/// ## Ready means *live* and at the input box
///
/// A ready-looking screen is trusted only once the session also probes
/// [`Alive`](crate::session_backend::Liveness::Alive). On a `quit`+reopen the
/// slot's previous session lies dead under the same name, and its last frame —
/// claude idle at its input box, footer and all — is exactly what
/// [`is_input_ready`] matches. A screen read that ever served that frame (a
/// pre-#1663 snapshot fell back to the dead session's `final.txt`) passed this
/// gate ~100ms into a `--continue` resume, before the new session had bound its
/// socket, so the prompt went to "no live session" and the worker came up idle
/// (`reopen-dev-resume-races-launch`). The probe runs only on a ready-looking
/// screen, so it costs nothing while the pane is still booting.
pub fn wait_for_claude_ready(
    host: &Host,
    addr: &SessionTarget,
    timeout: std::time::Duration,
) -> Result<bool> {
    wait_for_claude_ready_unless(host, addr, timeout, || false)
}

/// [`wait_for_claude_ready`], which stops with `false` as soon as `gone` says
/// that the input box isn't coming.
pub(crate) fn wait_for_claude_ready_unless(
    host: &Host,
    addr: &SessionTarget,
    timeout: std::time::Duration,
    gone: impl FnMut() -> bool,
) -> Result<bool> {
    let target = addr.clone();
    wait_for_ready_unless(
        timeout,
        READY_POLL_INTERVAL,
        // A capture failure here is transient (pane still spinning up); keep
        // polling rather than aborting the whole task start.
        || backend().snapshot(host, &target).unwrap_or_default(),
        || backend().probe(host, &target, None).is_alive(),
        |key| backend().send_key(host, &target, key),
        gone,
    )
}

/// [`wait_for_ready_unless`] on a session nothing says is gone.
#[cfg(test)]
pub(crate) fn wait_for_ready_with(
    timeout: std::time::Duration,
    poll: std::time::Duration,
    snapshot: impl FnMut() -> String,
    is_live: impl FnMut() -> bool,
    send_key: impl FnMut(Key) -> Result<()>,
) -> Result<bool> {
    wait_for_ready_unless(timeout, poll, snapshot, is_live, send_key, || false)
}

/// The polling core of [`wait_for_claude_ready_unless`], with the pane reads
/// and the keypresses injected so the readiness rules are unit-testable without
/// a live session.
pub(crate) fn wait_for_ready_unless(
    timeout: std::time::Duration,
    poll: std::time::Duration,
    mut snapshot: impl FnMut() -> String,
    mut is_live: impl FnMut() -> bool,
    mut send_key: impl FnMut(Key) -> Result<()>,
    mut gone: impl FnMut() -> bool,
) -> Result<bool> {
    let mut deadline = std::time::Instant::now() + timeout;
    let mut trust = TrustAnswerer::default();
    let mut resume_summary_answered = false;
    let mut setup_declined = false;
    while std::time::Instant::now() < deadline {
        let screen = snapshot();
        if is_input_ready(&screen) && is_live() {
            return Ok(true);
        }
        // Accept the folder-trust prompt by reading where its cursor is: Enter
        // only with the cursor on "Yes", one arrow key first when it starts on
        // "No, exit". An unreadable prompt is left alone; the poller reports it
        // as `dialog:trust` and this wait times out.
        if let Some(key) = trust.step(&screen) {
            send_key(key)?;
        }
        // Answer the resume-from-summary dialog once, then extend the deadline
        // to cover the compaction it kicks off. Latched so a capture taken
        // before Claude has consumed the Enter can't double-answer.
        if !resume_summary_answered && is_resume_summary_dialog(&screen) {
            send_key(Key::Enter)?;
            resume_summary_answered = true;
            deadline = std::time::Instant::now() + RESUME_COMPACTION_GRACE;
        }
        // Decline Claude's offer to set up auto mode. The caller holds the
        // workspace's lock, so the poller can't close it meanwhile.
        if !setup_declined && is_auto_mode_setup_prompt(&screen) {
            send_key(Key::Escape)?;
            setup_declined = true;
        }
        if gone() {
            return Ok(false);
        }
        std::thread::sleep(poll);
    }
    Ok(false)
}

/// True when the captured pane shows claude's input box ready for typing.
///
/// We match the footer/status line that claude renders *only* once the input
/// box is live — `shift+tab to cycle` is present in every permission mode,
/// and the others cover mode/version wording drift. None of these strings
/// appear in claude's modal dialogs, so this won't fire on the trust prompt.
pub fn is_input_ready(screen: &str) -> bool {
    const READY_MARKERS: &[&str] = &[
        "shift+tab to cycle", // permission-mode footer (all modes)
        "for shortcuts",      // "? for shortcuts" footer (plain mode)
        "auto mode on",
        "accept edits on",
        "plan mode on",
    ];
    READY_MARKERS.iter().any(|m| screen.contains(m))
}

/// True when Claude's current footer says a turn is actively running. This is
/// deliberately narrower than the dispatch verifier's scrollback heuristics:
/// old `tokens)` text can remain above a genuine limit modal, while these
/// interrupt/stop controls belong to the live busy footer the modal replaces.
pub fn is_claude_busy(screen: &str) -> bool {
    let lower = screen.to_ascii_lowercase();
    lower.contains("esc to interrupt") || lower.contains("ctrl+c to stop")
}

/// True when Claude is *actively processing a turn*, from either positive busy
/// signal: the interrupt footer ([`is_claude_busy`]) or the live spinner row
/// ([`has_live_spinner`]).
///
/// [`is_claude_busy`] alone matches only the `esc to interrupt` / `ctrl+c to
/// stop` footer, which current Claude Code builds omit from their compact
/// spinner line (`✻ Crunching… (1m 2s · ↓ 39.0k tokens)` — a glyph, a gerund,
/// an elapsed timer, and a streaming-token counter, no interrupt hint). A pane
/// mid-turn still draws its input box footer below that spinner, so the footer
/// alone read a hard-working pane as awaiting input — which latched the yellow
/// `?` badge on the workspace row and never cleared when the slot resumed work.
/// Adding the spinner row as a second positive signal closes that gap. Use this
/// (not the bare footer) wherever "is this pane running a turn" drives state.
pub fn is_claude_working(screen: &str) -> bool {
    is_claude_busy(screen) || has_live_spinner(screen)
}

/// True when Claude's live spinner row is on screen: its animated glyph + a
/// `Gerund…` + a parenthetical elapsed timer (`(45s`, `(1m 2s`, …), positioned
/// immediately above the live input box.
///
/// ## Why the match is on the structural shell, not the token suffix
///
/// An earlier version keyed on the streaming-token suffix — it hard-required
/// `· ↑/↓ N` and `ends_with("tokens)")`. That suffix is present only *while
/// tokens are streaming*. Between tool calls / during extended thinking Claude
/// draws a non-token spinner like `✻ Julienning… (45s · thought for 1s)`,
/// `✻ Working… (45s)`, or a tool-use-counter form — no `tokens)`, no interrupt
/// footer. Those read as idle, so a hard-working pane flapped
/// `working ↔ awaiting_input` every couple of poll ticks and flashed the yellow
/// `?` badge mid-turn. Matching the spinner by its invariant shell (glyph +
/// gerund + elapsed timer) classifies every live-spinner form as working, which
/// removes the flap edge entirely.
///
/// ## Why the scan skips `⎿` continuation rows
///
/// Claude Code interposes auxiliary rows between the spinner and the input box.
/// The one that broke this detector is the context-pressure tip a large-context
/// pane draws under the spinner:
///
/// ```text
/// · Metamorphosing… (45m 35s · ↓ 154.6k tokens · thinking with high effort)
///   ⎿  Tip: Use /clear to start fresh when switching topics and free up context
/// ────────────────────────────────────────────────────
/// ❯
/// ```
///
/// The old scan took the last non-empty line above the box — the `⎿  Tip: …`
/// row, not the spinner one line higher — so a hard-working pane read as idle
/// for its whole turn once the tip appeared. We now skip past any `⎿`-prefixed
/// continuation row to reach the spinner and test that. Skipping these rows is
/// safe for the completed-turn case: a finished `⏺ … (1m 4s · 12.0k tokens)`
/// row followed by a tip still fails the glyph test below (`⏺` is not a spinner
/// glyph), so it stays idle.
///
/// ## What still keeps a completed turn from reading as busy
///
/// The positional guard (immediately above the input box, tolerating `⎿` rows)
/// plus the grammar check: a finished `⏺ Done. (1m 4s · 12.0k tokens)` row
/// carries the `⏺` glyph (not a spinner glyph) and no gerund `…`, and a stale
/// `tokens)` lingering in the scrollback isn't the row directly above the box.
/// A bare `tokens)` substring was never enough and still isn't required.
pub fn has_live_spinner(screen: &str) -> bool {
    let Some(top) = input_box_top(screen) else {
        return false;
    };
    let lines: Vec<&str> = screen.lines().collect();
    // Scan upward from the input box to the first content line, skipping blank
    // lines and Claude Code's `⎿`-prefixed continuation rows (the context-tip
    // row and any other continuation). The spinner sits above those.
    let Some(line) = lines[..top]
        .iter()
        .map(|l| l.trim())
        .rev()
        .find(|l| !l.is_empty() && !is_continuation_row(l))
    else {
        return false;
    };
    let spinner_glyph = line.chars().next().is_some_and(is_spinner_glyph);
    spinner_glyph && line.contains('…') && has_elapsed_timer(line)
}

/// True when `line` is one of Claude Code's `⎿`-prefixed continuation rows —
/// the `⎿  Tip: …` context-pressure hint drawn under the spinner on a
/// large-context pane, or any other continuation line. The live-spinner scan
/// steps over these to reach the spinner row above them. `line` is expected
/// already trimmed of leading whitespace.
fn is_continuation_row(line: &str) -> bool {
    line.starts_with('⎿')
}

/// True when `glyph` can lead Claude Code's animated spinner row.
///
/// The animation cycles through the Dingbats asterisk/star run (U+2722–U+2748)
/// plus the low-activity middot `·` (U+00B7). We accept that whole block rather
/// than a hand-listed subset: enumerating one glyph at a time silently dropped
/// frames whose glyph happened to be missing (`✢` U+2722, `✴` U+2734, and `✼`
/// U+273C each sat outside the old list), and every dropped frame reclassified a
/// working pane as `AwaitingInput` for that tick — the exact flap this guards.
/// The finished-turn glyph `⏺` (U+23FA) and every letter/border char fall
/// outside the block, so a completed or idle row still fails the check.
fn is_spinner_glyph(glyph: char) -> bool {
    glyph == '·' || ('\u{2722}'..='\u{2748}').contains(&glyph)
}

/// True when `line` carries Claude's spinner elapsed-timer parenthetical: an
/// open paren immediately followed by a digit run and a unit (`(45s`, `(1m 2s`,
/// `(1h 5m`). This is the one part present in *every* live-spinner form — the
/// token counter, `thought for …`, and tool-use tails vary or vanish, but the
/// elapsed timer always leads the parenthetical. `(esc to interrupt)` and
/// `(shift+tab to cycle)` have no leading digit, so they don't match.
fn has_elapsed_timer(line: &str) -> bool {
    line.match_indices('(').any(|(open, _)| {
        let rest = &line[open + 1..];
        let digits = rest.chars().take_while(|c| c.is_ascii_digit()).count();
        digits > 0 && rest[digits..].starts_with(['s', 'm', 'h'])
    })
}

/// True when Claude shows background work it will resume on by itself: a
/// backgrounded shell, a monitor, a subagent, a workflow, ... still in flight.
///
/// A worker that backgrounds `cargo test --workspace` and ends its turn
/// "waiting on the run" draws the ready input box, so [`is_input_ready`] reads
/// it as awaiting input. It isn't: Claude Code resumes the agent when the job
/// exits. Claude draws the in-flight work in two places, both from the same
/// live task list (they drop the count the moment the work finishes):
///
/// ```text
/// ✻ Sautéed for 6m 20s · done 11:32 AM · 1 shell still running
///
/// ─────────────────────────────────────────────────────
/// ❯ Show me the test results when they finish
/// ─────────────────────────────────────────────────────
///   Model: Opus 5.5 | Ctx: 103.9k | ⎇ jlong/some-task
///   ⏵⏵ auto mode on · 1 shell
/// ```
///
/// - the footer pill under the input box (`· 1 shell`), and
/// - the turn summary row right above it (`· 1 shell still running`).
///
/// Either one counts. Both are positional (the footer below the live box, the
/// summary the row directly above it), so a `1 shell` the agent printed into
/// the scrollback never matches. The phrase must be one of Claude's counted
/// task kinds ([`is_background_tasks_phrase`]); Claude's own housekeeping
/// (`dreaming`, `saving memories`, `auto-mode scan`) and an Artifact comment
/// monitor (which waits on a person) never resume the agent's work, so they
/// don't count.
pub fn has_background_tasks(screen: &str) -> bool {
    let Some((top, bottom)) = input_box_bounds(screen) else {
        return false;
    };
    let lines: Vec<&str> = screen.lines().collect();
    let footer = lines[bottom + 1..]
        .iter()
        .flat_map(|line| line.split('·'))
        .any(is_background_tasks_phrase);
    if footer {
        return true;
    }
    lines[..top]
        .iter()
        .map(|l| l.trim())
        .rev()
        .find(|l| !l.is_empty() && !is_continuation_row(l))
        .and_then(|row| row.strip_suffix("still running"))
        .and_then(|row| row.rsplit('·').next())
        .is_some_and(is_background_tasks_phrase)
}

/// True when `segment` is Claude Code's count of in-flight background work that
/// resumes the agent: `1 shell`, `2 shells, 1 monitor`, `1 local agent`,
/// `3 background tasks`, `⧈ 1 cloud session`, ... Every comma-separated part
/// must be a positive count and one of [`RESUMING_TASK_KINDS`].
fn is_background_tasks_phrase(segment: &str) -> bool {
    // The cloud-session form leads with an icon glyph.
    let segment = segment
        .trim()
        .trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    !segment.is_empty()
        && segment.split(',').all(|part| {
            part.trim().split_once(' ').is_some_and(|(count, kind)| {
                count.parse::<u32>().is_ok_and(|n| n > 0)
                    && RESUMING_TASK_KINDS.contains(&kind.trim())
            })
        })
}

/// The task kinds Claude Code counts in its background-work pill whose
/// completion wakes the agent (both plural forms Claude renders).
const RESUMING_TASK_KINDS: &[&str] = &[
    "shell",
    "shells",
    "monitor",
    "monitors",
    "local agent",
    "local agents",
    "team",
    "teams",
    "MCP task",
    "MCP tasks",
    "background task",
    "background tasks",
    "background dynamic workflow",
    "background dynamic workflows",
    "remote dynamic workflow",
    "remote dynamic workflows",
    "cloud session",
    "cloud sessions",
];

/// Index of the top border of the last live input box in `screen`, or `None`
/// when no box is drawn (a modal, or a capture taken before Claude drew it).
fn input_box_top(screen: &str) -> Option<usize> {
    input_box_bounds(screen).map(|(top, _)| top)
}

/// Indexes of the top and bottom borders of the last live input box in
/// `screen`, or `None` when no box is drawn.
fn input_box_bounds(screen: &str) -> Option<(usize, usize)> {
    let rules: Vec<usize> = screen
        .lines()
        .enumerate()
        .filter_map(|(index, line)| is_input_box_rule(line).then_some(index))
        .collect();
    (rules.len() >= 2).then(|| (rules[rules.len() - 2], rules[rules.len() - 1]))
}

/// A plain horizontal border that can fence Claude's live input box.
/// `─── text ───` title rules contain letters and are deliberately excluded.
pub(crate) fn is_input_box_rule(line: &str) -> bool {
    const BORDER: &[char] = &['─', '╭', '╮', '╰', '╯'];
    let trimmed = line.trim();
    trimmed.chars().count() >= 3 && trimmed.chars().all(|c| BORDER.contains(&c))
}

/// True when the captured pane shows claude's "trust this folder" dialog.
pub fn is_trust_dialog(screen: &str) -> bool {
    let s = screen.to_ascii_lowercase();
    s.contains("trust this folder") || s.contains("do you trust")
}

/// Where the cursor of Claude's folder-trust menu sits, read off the screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustCursor {
    /// On the accept option ("Yes, I trust this folder" / "Yes, proceed"):
    /// Enter accepts.
    OnYes,
    /// On "No, exit". `yes_below` says which way the accept option lies.
    OnNo { yes_below: bool },
    /// The menu can't be read with certainty: no single accept option, no
    /// single decline option, no single `❯` cursor, or a cursor on anything
    /// else. Nothing may be sent.
    Unreadable,
}

/// Read the folder-trust menu's cursor off `screen`.
///
/// Claude Code has drawn the menu three ways, and the default has moved:
///
/// ```text
///  ❯ 1. Yes, proceed            ❯ 1. Yes, I trust this folder      Security guide
///    2. No, exit                  2. No, exit                      ❯ No, exit
///                                                                    Yes, I trust this folder
/// ```
///
/// From 2.1.286 the cursor starts on "No, exit" and the options carry no
/// numbers, so a bare Enter declines and Claude quits. The option rows are the
/// lines whose label (after the cursor and any `N.` number) starts with "Yes" or
/// "No"; the cursor row is the one line led by `❯`.
pub fn trust_dialog_cursor(screen: &str) -> TrustCursor {
    #[derive(PartialEq)]
    enum Choice {
        Yes,
        No,
    }
    let mut yes = Vec::new();
    let mut no = Vec::new();
    let mut cursor = Vec::new();
    for (row, line) in screen.lines().enumerate() {
        let trimmed = line.trim();
        let (selected, rest) = match trimmed.strip_prefix('❯') {
            Some(rest) => (true, rest.trim_start()),
            None => (false, trimmed),
        };
        let label = strip_option_number(rest).to_ascii_lowercase();
        let choice = if label.starts_with("yes,") || label.starts_with("yes ") || label == "yes" {
            Some(Choice::Yes)
        } else if label.starts_with("no,") || label.starts_with("no ") || label == "no" {
            Some(Choice::No)
        } else {
            None
        };
        match choice {
            Some(Choice::Yes) => yes.push(row),
            Some(Choice::No) => no.push(row),
            None => {}
        }
        if selected {
            cursor.push((row, choice));
        }
    }
    match (yes.as_slice(), no.as_slice(), cursor.as_slice()) {
        ([_], [_], [(_, Some(Choice::Yes))]) => TrustCursor::OnYes,
        ([yes], [no], [(_, Some(Choice::No))]) => TrustCursor::OnNo {
            yes_below: yes > no,
        },
        _ => TrustCursor::Unreadable,
    }
}

/// `label` without a leading menu number (`1. `, `2) `).
fn strip_option_number(label: &str) -> &str {
    let digits = label.chars().take_while(char::is_ascii_digit).count();
    if digits == 0 {
        return label;
    }
    match label[digits..].strip_prefix(['.', ')']) {
        Some(rest) => rest.trim_start(),
        None => label,
    }
}

/// Answers Claude's folder-trust prompt one screen at a time, choosing "Yes"
/// whichever option the cursor starts on (Shelbi owns its worktrees, so
/// trusting them is implied by the assignment).
///
/// Feed it every capture with [`TrustAnswerer::step`]; it returns the key to
/// send, if any. The rules that keep it from ever declining:
///
/// - Enter only while the screen shows the cursor on "Yes", and only once.
/// - At most one arrow key toward "Yes" per prompt. A second one could still be
///   in flight when a later capture shows the cursor on "Yes", and the Enter
///   sent then would land after it, on "No". If the one arrow doesn't move the
///   cursor, the prompt is left for the poller to report as blocking.
/// - An [`TrustCursor::Unreadable`] menu gets nothing, and neither does a
///   screen with Claude's live input box or busy footer on it: that is a
///   running session whose text merely mentions the prompt (a task body that
///   quotes it), not the modal.
#[derive(Debug, Default)]
pub(crate) struct TrustAnswerer {
    confirmed: bool,
    moved: bool,
}

impl TrustAnswerer {
    /// The key to send for this capture, if any.
    pub(crate) fn step(&mut self, screen: &str) -> Option<Key> {
        if self.confirmed
            || !is_trust_dialog(screen)
            || is_input_ready(screen)
            || is_claude_busy(screen)
        {
            return None;
        }
        match trust_dialog_cursor(screen) {
            TrustCursor::OnYes => {
                self.confirmed = true;
                Some(Key::Enter)
            }
            TrustCursor::OnNo { yes_below } if !self.moved => {
                self.moved = true;
                Some(if yes_below { Key::Down } else { Key::Up })
            }
            TrustCursor::OnNo { .. } | TrustCursor::Unreadable => None,
        }
    }
}

/// True when the captured pane shows claude's resume-from-summary dialog — the
/// modal a `--continue` resume of an old/large session interposes before its
/// input box:
///
/// ```text
///   This session is 2h 49m old and 239.8k tokens.
///   Resuming the full session will consume a substantial portion of your
///   usage limits. We recommend resuming from a summary.
///   ❯ 1. Resume from summary (recommended)
///     2. Resume full session as-is
///     3. Don't ask me again
/// ```
///
/// Anchored on two wordings unique to this modal — the recommended option
/// (`Resume from summary`) and the full-session warning banner (`Resuming the
/// full session`) — so a partially-rendered dialog missing one still matches.
/// Only consulted at spawn time on a freshly relaunched pane, before any prompt
/// is delivered, so unlike the poll-time [`detect_blocking_dialog`] scan there
/// is no live worker whose on-screen content could false-match.
pub fn is_resume_summary_dialog(screen: &str) -> bool {
    let s = screen.to_ascii_lowercase();
    s.contains("resume from summary") || s.contains("resuming the full session")
}

/// Scan a captured pane for the first matching blocking-dialog signature,
/// returning its `kind`. Case-insensitive plain-substring match.
///
/// This is the heartbeat's counterpart to [`is_input_ready`]/[`is_trust_dialog`]:
/// where those gate the *spawn* path, this runs on every hub poll to spot a
/// workspace frozen on an interactive dialog (usage-limit, trust,
/// permission-confirm, …) that no hook or pane-title marker will ever
/// surface — the pane stays alive and its title keeps reading
/// `shelbi:working` while all real progress is stuck behind the modal.
///
/// ## Why the substring match alone isn't enough
///
/// The signatures are plain substrings (`Do you trust the files`,
/// `Enter to confirm`, …), so a worker whose pane merely *shows* that text —
/// editing this detector's code, a runner adapter carrying trust-dialog
/// signature strings, a diff, docs, or chat about the feature — would match and
/// get flipped to `blocked reason=dialog:*`. That misfire was observed live: a
/// workspace actively editing runner-adapter code (containing the trust
/// signatures and `--dangerously-bypass-hook-trust`) with its spinner running
/// was flagged blocked. A false block is worse than a missed one: if the
/// orchestrator "clears" it with a stray Enter, that keystroke corrupts the
/// worker's live edit.
///
/// So, exactly as [`detect_usage_limit`] does, we first veto on the two signals
/// that prove the pane is *working, not stalled*: Claude's live ready input box
/// ([`is_input_ready`]) or its active-turn footer ([`is_claude_busy`], the
/// `esc to interrupt` spinner). A genuine blocking dialog replaces both, and
/// `capture` samples only the visible screen (no scrollback), so these are
/// reliable "this pane isn't behind a modal" evidence. This trades away
/// catching a hypothetical dialog that somehow coexists with a live footer (we
/// would rather miss that than block a healthy worker) for robustness against
/// the false positive.
///
/// Claude's auto-mode setup prompt ([`is_auto_mode_setup_prompt`]) is matched
/// first and by its own structure, whatever signatures the runner declares:
/// Shelbi acts on it, so it can't depend on a project's config.
pub fn detect_blocking_dialog(
    screen: &str,
    signatures: &[shelbi_core::DialogSignature],
) -> Option<String> {
    if is_auto_mode_setup_prompt(screen) {
        return Some(AUTO_MODE_SETUP_KIND.to_string());
    }
    // A live, ready input box or an active-turn footer means the pane is
    // working — any dialog wording present is mere on-screen content, not a
    // modal the pane is blocked behind.
    if is_input_ready(screen) || is_claude_busy(screen) {
        return None;
    }
    let lower = screen.to_ascii_lowercase();
    let mut hits = signatures
        .iter()
        .filter(|sig| lower.contains(&sig.pattern.to_ascii_lowercase()));
    let first = hits.next()?;
    if is_bare_select_footer(first, &lower) {
        // The footer only says "a menu". A later, more telling signature (the
        // question widget's) names it; with none, it's a notice.
        return Some(hits.next().map_or_else(|| NOTICE_KIND.to_string(), |sig| sig.kind.clone()));
    }
    Some(first.kind.clone())
}

/// The kind Claude Code's offer to set up auto mode is reported as
/// (`reason=dialog:auto-mode-setup`). Shelbi closes it itself
/// ([`crate::pane_dialog::close_auto_mode_setup`]).
pub const AUTO_MODE_SETUP_KIND: &str = "auto-mode-setup";

/// True when Claude Code's offer to set up auto mode is what the pane is
/// waiting on. Claude opens it by itself, over an idle session, after a turn
/// ends (observed 2026-12-22):
///
/// ```text
///   Teach auto mode about your environment?
///     How you use Claude here     Mixed
///   ❯ Also scan shell history     on
///     Also scan your other repos  off
///     Continue
///   ↑/↓ to navigate · space to toggle · esc to cancel
/// ```
///
/// Shelbi answers this one (with Escape, which declines it), and an Escape sent
/// to a session that merely *shows* these words would interrupt its turn. So
/// the match is on where the prompt is, not on the words: its title is a row of
/// its own, a `❯` cursor row follows, and its `esc to cancel` footer is the last
/// row on screen. A conversation, diff or task body quoting the prompt always
/// has Claude's input box and footer drawn below it. Text above the title is
/// ignored, so an old `auto mode on` in the conversation doesn't hide it.
///
/// A form without the footer isn't matched: nothing on it says Escape declines.
/// [`is_unknown_selection_dialog`] still reports that one.
pub fn is_auto_mode_setup_prompt(screen: &str) -> bool {
    const TITLE: &str = "teach auto mode about your environment?";
    // A boxed dialog puts its border on every row.
    let row = |line: &str| line.trim().trim_matches('│').trim().to_ascii_lowercase();
    let rows: Vec<String> = screen.lines().map(row).filter(|r| !r.is_empty()).collect();
    let Some(title) = rows.iter().rposition(|r| r == TITLE) else {
        return false;
    };
    // The bottom edge of a boxed dialog may follow the footer.
    let mut below = &rows[title + 1..];
    if let Some((last, rest)) = below.split_last() {
        if is_input_box_rule(last) {
            below = rest;
        }
    }
    let Some((footer, menu)) = below.split_last() else {
        return false;
    };
    let under_title = below.join("\n");
    footer.contains("esc to cancel")
        && menu.iter().any(|r| r.starts_with('❯'))
        && !menu.iter().any(|r| is_input_box_rule(r))
        && !is_input_ready(&under_title)
        && !is_claude_busy(&under_title)
}

/// The kind a Claude Code dialog that asks no permission question is reported
/// as (`reason=dialog:notice`): a one-time notice or settings choice (the
/// autocompact default, ...) that Esc closes without changing anything.
pub const NOTICE_KIND: &str = "notice";

/// The footer every Claude Code select dialog draws, tool-permission prompts
/// and one-time notices alike. The built-in `permission` signature matches on
/// it, so on its own it doesn't say which kind of dialog is up.
const SELECT_FOOTER: &str = "enter to confirm";

/// The question every Claude Code tool-permission prompt asks: `Do you want to
/// proceed?`, `Do you want to make this edit to …?`, `Would you like to
/// proceed?` (plan approval).
const PERMISSION_QUESTIONS: [&str; 2] = ["do you want to", "would you like to proceed"];

/// Whether `sig` matched only on the select footer of a dialog that asks no
/// permission question: the case where `permission` would name it wrongly
/// (observed 2026-12-15, Claude Code's autocompact choice reported as
/// `dialog:permission`).
fn is_bare_select_footer(sig: &shelbi_core::DialogSignature, lower: &str) -> bool {
    sig.kind == "permission"
        && sig.pattern.eq_ignore_ascii_case(SELECT_FOOTER)
        && !PERMISSION_QUESTIONS.iter().any(|q| lower.contains(q))
}

/// True when a captured pane shows Claude Code's *agent-exited* chrome: the
/// agent process inside the pane has ended, but the pane itself is still alive.
///
/// Shelbi's pane wrapper (`shelbi open --as-pane`) does NOT close the tmux
/// window when the agent subprocess exits interactively — it prints
/// `[agent exited — press enter to close]` and blocks on stdin, and above that
/// Claude Code leaves its resume block:
///
/// ```text
/// Resume this session with:
/// claude --resume 56d67514-c708-4810-b420-143a1b42d9d0
/// [agent exited — press enter to close]
/// ```
///
/// So `workspace_pane_alive` (a `tmux` window-existence probe) keeps returning
/// `true`, no hook fires, and the stale `shelbi:working` pane title keeps the
/// slot reading as a healthy working agent forever. The poller runs this on its
/// pane sample to surface that state distinctly (a SIGTERMed or crashed agent
/// inside a live pane), so the orchestrator can `shelbi issue resume` it without
/// reading panes.
///
/// ## Why this can't be a bare substring match
///
/// Exactly as [`detect_blocking_dialog`] and [`detect_usage_limit`], a pane
/// merely *showing* this wording — editing the wrapper's code (which prints the
/// line, `open/pane.rs`), a task description, an agent reasoning about this
/// feature — must not trip it. We first veto on the two signals that prove the
/// pane is *working, not exited*: Claude's live ready input box
/// ([`is_input_ready`]) or its active-turn footer/spinner ([`is_claude_working`]).
/// A genuinely exited agent draws neither, and `capture` samples only the
/// visible screen (no scrollback), so those live controls are reliable "this
/// agent is alive" evidence. The exit marker additionally requires the paired
/// `press enter to close` half so a lone `agent exited` phrase in prose or code
/// isn't enough; the resume block is matched on its own distinctive two-part
/// wording.
pub fn detect_agent_exited(screen: &str) -> bool {
    // A live, ready input box or an active turn means the agent is alive — any
    // exit/resume wording on screen is mere content, not the exit chrome.
    if is_input_ready(screen) || is_claude_working(screen) {
        return false;
    }
    let lower = screen.to_ascii_lowercase();
    // The wrapper's interactive close prompt (em-dash or hyphen drift tolerated
    // by matching the two invariant halves rather than the punctuation between).
    let exit_prompt = lower.contains("agent exited") && lower.contains("press enter to close");
    // Claude Code's post-exit resume block.
    let resume_block = lower.contains("resume this session with") && lower.contains("--resume");
    exit_prompt || resume_block
}

/// True when a captured pane is parked on an interactive selection menu that
/// Shelbi has *no named signature for* — a numbered option list with none of
/// the live-work signals — so the poller can report it as `dialog:unknown`
/// rather than letting it masquerade as an ordinary `awaiting_input` pause.
///
/// This is the generic counterpart to [`detect_blocking_dialog`]'s curated
/// substring allowlist: the allowlist catches the *known* modals (trust,
/// permission, the AskUserQuestion widget, …), while this catches the shape
/// they all share — Claude Code's onboarding prompts, a new product dialog, any
/// menu we haven't enumerated. The onboarding prompt that stranded a workspace
///
/// ```text
/// Teach auto mode about your environment?
/// ❯ 1. Yes
///   2. Not now
///   3. Don't show again
/// ```
///
/// carries none of the anchored footer substrings, so the allowlist misses it.
///
/// ## What anchors the match (and why it doesn't fire on an ordinary pause)
///
/// We require **at least two rendered menu-option lines** ([`is_menu_option_line`]
/// — leading `❯`/`N.` chrome), which is the shape a real selection prompt has and
/// which neither prose nor source carries. And, as with every other detector
/// here, we first veto on [`is_input_ready`] / [`is_claude_working`]: an ordinary
/// pause between tool batches draws the live input box or a spinner and never a
/// numbered menu, so it can't match. The caller additionally debounces this
/// across consecutive polls before emitting, so a menu that flashes for a single
/// sample (mid-repaint, an auto-answered resume dialog) is not surfaced.
///
/// Newer Claude Code dialogs draw their options without numbers, so a `❯`
/// cursor row above a dialog's key-hint footer ([`is_dialog_footer`]) counts
/// too.
pub fn is_unknown_selection_dialog(screen: &str) -> bool {
    if is_input_ready(screen) || is_claude_working(screen) {
        return false;
    }
    if screen.lines().filter(|l| is_menu_option_line(l)).count() >= 2 {
        return true;
    }
    let lines: Vec<&str> = screen.lines().collect();
    lines.iter().rposition(|l| is_dialog_footer(l)).is_some_and(|footer| {
        lines[..footer].iter().any(|l| l.trim_start().starts_with('❯'))
    })
}

/// True for the key-hint row under a Claude Code menu: `↑/↓ to navigate · space
/// to toggle · esc to cancel`. Both hints on one row, so a sentence that
/// mentions one of them isn't it.
fn is_dialog_footer(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("to navigate") && lower.contains("esc to cancel")
}

/// A detected usage-limit stall, with the reset-time hint scraped from the
/// pane when claude showed one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UsageLimitStall {
    /// The structurally paired current banner line. The poller uses this as a
    /// stable incident key so stale visible modal text cannot re-arm a resume
    /// after a confirmed submission or task lifecycle change.
    pub banner: String,
    /// The reset-time hint (e.g. `3pm (America/New_York)`), or `None` when the
    /// pane showed no parseable reset wording. Folded into the `paused` event
    /// as-is; the auto-resume scheduler additionally tries to turn it into a
    /// real instant via [`next_reset_instant`], degrading to a needs-human
    /// warning when it can't.
    pub reset: Option<String>,
    /// Which limit Claude named, lowercase (`weekly`, `session`, `usage`), from
    /// its `You've hit your <limit> limit` banner. `None` when the current
    /// stall can't be tied to a banner on screen. Display only.
    pub limit: Option<String>,
    /// Claude will continue by itself at the reset: its live footer reads
    /// `Continuing automatically at <time> · Esc to cancel`. Nothing should
    /// type into the pane; the pause ends on its own.
    pub continues_automatically: bool,
}

/// Maximum number of rendered lines that belong to one usage-limit modal,
/// starting at its `You've hit ... limit` banner. The observed variants use
/// four to six lines; the extra room tolerates wrapping without allowing an
/// unrelated reset mention elsewhere in the pane to supply the schedule.
const USAGE_LIMIT_MODAL_MAX_LINES: usize = 12;

/// Lines below the `Stop and wait for limit to reset` option that still belong
/// to its menu: the remaining options of the longest observed variant (four
/// options) plus room for wrapping.
const USAGE_LIMIT_MENU_TAIL_LINES: usize = 6;

/// Detect whether a captured pane shows claude *actually stalled on its
/// usage/session/weekly limit* — as opposed to merely containing the words
/// "usage limit" somewhere (source code, docs, this file, a task description,
/// an agent's own chat about the feature).
///
/// ## Why this can't be a substring match
///
/// The obvious approach — a `dialog_signatures` entry like `"usage limit
/// reached"` — false-positives on any worker whose pane happens to show the
/// phrase: someone editing usage-limit code/tests, a docs page describing the
/// message, or an agent reasoning aloud about the feature. That misfire was
/// observed in practice (a worker writing this very detector's tests got its
/// workspace flipped to `blocked reason=dialog:usage-limit`). A false pause is
/// worse than a missed one: it tells the orchestrator to stop dispatching to a
/// perfectly healthy slot.
///
/// ## What we anchor on instead
///
/// Claude Code shows a stall in one of two places, both chrome it draws itself
/// rather than conversation text:
///
/// 1. **An interactive modal** it blocks on, in place of the input box:
///
///    ```text
///    You've hit your usage limit.
///    ❯ 1. Stop and wait for limit to reset
///      2. Upgrade your plan
///    ```
///
///    or, in current builds, a `What do you want to do?` menu whose options
///    are `Stop and wait for limit to reset`, `Wait here, then continue
///    automatically at 11pm`, `Add funds to continue with usage credits` and
///    `Upgrade your plan`. We require the actionable option `Stop and wait for
///    limit to reset` **as a rendered menu option** (the `❯` cursor and/or an
///    `N.` number, not a bare occurrence), paired with either the limit banner
///    above it or a sibling limit option below it. Source, prose or chat that
///    mentions the phrase carries neither the menu chrome nor the pairing.
///    A modal replaces the live input box and busy footer, so a pane showing
///    either ([`is_input_ready`], [`is_claude_working`]) is not on one: that
///    rejects a worker editing a modal fixture and old modal pixels left above
///    a resumed turn.
///
/// 2. **The live footer under the input box** while Claude waits out the limit
///    at its prompt (observed 2026-12-07 on a weekly limit):
///
///    ```text
///    ───────────────
///    ❯
///    ───────────────
///      ⚠ Usage limit reached · limit resets 11pm
///        Continuing automatically at 11pm · Esc to cancel · /usage-credits to continue now
///    ```
///
///    Here the input box *is* drawn, so the input-box veto can't apply.
///    Instead only the rows below the last input box's bottom border count:
///    conversation, scrollback, a diff or a fixture being edited all sit
///    above the box, so the same words there never match. See
///    [`detect_limit_footer`].
///
/// `capture` samples the visible screen only (no scrollback). A pane running a
/// turn ([`is_claude_working`]) is never stalled, whatever else it shows.
pub fn detect_usage_limit(screen: &str) -> Option<UsageLimitStall> {
    if is_claude_working(screen) {
        return None;
    }
    if let Some(stall) = detect_limit_footer(screen) {
        return Some(stall);
    }
    // A live, ready input box means the pane is working, not stalled on a
    // modal — so any usage-limit wording present is mere content.
    if is_input_ready(screen) {
        return None;
    }
    detect_limit_modal(screen)
}

/// The modal form of [`detect_usage_limit`]: the bottom-most rendered `Stop and
/// wait for limit to reset` option, paired with its banner or a sibling limit
/// option.
fn detect_limit_modal(screen: &str) -> Option<UsageLimitStall> {
    let lines: Vec<&str> = screen.lines().collect();
    // Select the bottom-most *rendered* option, not independent occurrences of
    // limit wording and menu chrome anywhere on screen. A visible pane can
    // retain an earlier limit banner in conversation above the current one;
    // parsing the full capture would schedule against that stale reset time.
    let anchor = lines.iter().rposition(|line| {
        is_menu_option_line(line)
            && line
                .to_ascii_lowercase()
                .contains("stop and wait for limit to reset")
    })?;
    let menu_end = (anchor + 1 + USAGE_LIMIT_MENU_TAIL_LINES).min(lines.len());
    let siblings: Vec<&str> = lines[anchor + 1..menu_end]
        .iter()
        .copied()
        .filter(|line| is_menu_option_line(line))
        .collect();
    let continue_at = siblings.iter().find_map(|line| continue_automatically_time(line));

    // The banner paired with this modal sits at most a modal's height above
    // its option. Bounding the search prevents prose outside the rendered
    // modal from donating a reset clause to a banner that has none.
    let banner_at = (anchor.saturating_sub(USAGE_LIMIT_MODAL_MAX_LINES)..anchor)
        .rev()
        .find(|&i| limit_banner_kind(lines[i]).is_some());
    if let Some(start) = banner_at {
        let banner = lines[start];
        // The session/weekly variants carry `resets ...` inline on the banner.
        // The usage-limit variant puts it on a dedicated `Your limit will
        // reset ...` footer. Read only those structural locations (and the
        // menu's own `continue automatically at` option): an unrelated line
        // later in the bounded block must not donate a plausible-but-wrong
        // time.
        let modal = &lines[start..menu_end];
        let reset = parse_usage_limit_reset(banner)
            .or_else(|| {
                modal
                    .iter()
                    .find(|line| line.to_ascii_lowercase().contains("your limit will reset"))
                    .and_then(|line| parse_usage_limit_reset(line))
            })
            .or(continue_at);
        return Some(UsageLimitStall {
            banner: banner.trim().to_string(),
            reset,
            limit: limit_banner_kind(banner),
            continues_automatically: false,
        });
    }

    // Current builds open the menu without a banner of its own (`What do you
    // want to do?`). Its other options are just as specific to a limit, so a
    // second rendered limit option stands in for the banner.
    let paired = siblings.iter().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("continue automatically at")
            || lower.contains("usage credits")
            || lower.contains("upgrade your plan")
    });
    if !paired {
        return None;
    }
    let (reset, limit) = match continue_at {
        Some(time) => zoned_reset(&lines[..anchor], time),
        None => (None, None),
    };
    let key = siblings
        .iter()
        .find(|line| continue_automatically_time(line).is_some())
        .copied()
        .unwrap_or(lines[anchor]);
    Some(UsageLimitStall {
        banner: key.trim().to_string(),
        reset,
        limit,
        continues_automatically: false,
    })
}

/// The footer form of [`detect_usage_limit`]: Claude waiting out a limit at
/// its own prompt, read only from the rows under the last live input box.
///
/// Either row of the notice counts — the `⚠ Usage limit reached · limit
/// resets <time>` line or the `Continuing automatically at <time> · Esc to
/// cancel` line under it — each matched at the start of its row, so a custom
/// status line that merely contains the words doesn't. The second marks a
/// stall Claude ends by itself ([`UsageLimitStall::continues_automatically`]).
fn detect_limit_footer(screen: &str) -> Option<UsageLimitStall> {
    let (_, bottom) = input_box_bounds(screen)?;
    let lines: Vec<&str> = screen.lines().collect();
    let footer = &lines[bottom + 1..];
    let notice = footer.iter().find(|line| {
        let row = line.trim_start();
        let row = row.strip_prefix('⚠').map(str::trim_start).unwrap_or(row);
        row.to_ascii_lowercase().starts_with("usage limit reached")
    });
    let continuing = footer.iter().find(|line| {
        line.trim_start()
            .to_ascii_lowercase()
            .starts_with("continuing automatically at")
    });
    let banner = notice.or(continuing)?;
    let time = continuing
        .and_then(|line| continue_automatically_time(line))
        .or_else(|| notice.and_then(|line| parse_usage_limit_reset(line)));
    let (reset, limit) = match time {
        Some(time) => zoned_reset(&lines[..bottom], time),
        None => (None, None),
    };
    Some(UsageLimitStall {
        banner: banner.trim().to_string(),
        reset,
        limit,
        continues_automatically: continuing.is_some(),
    })
}

/// The time in a `... continue(s) automatically at <time>` phrase: `11pm` from
/// `Continuing automatically at 11pm · Esc to cancel` or from the menu option
/// `Wait here, then continue automatically at 11pm`.
fn continue_automatically_time(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let key = "automatically at ";
    let at = lower.find(key)? + key.len();
    // Same byte length lowered, so the index addresses the original too.
    let rest = &line[at..];
    let end = rest.find(['·', '\n']).unwrap_or(rest.len());
    let time = rest[..end].trim().trim_end_matches('.').trim();
    (!time.is_empty()).then(|| time.chars().take(60).collect())
}

/// Complete a bare reset `time` read from a live control (`11pm`) with what
/// the latest limit banner above it says about the same incident: the
/// limit's name and the reset's timezone (`11pm (America/New_York)`).
///
/// Claude prints `You've hit your weekly limit · resets 11pm
/// (America/New_York)` in the conversation when the limit hits, then keeps
/// only the bare time in its live footer and menu. The banner is borrowed
/// only when it is the bottom-most one in `above` *and* names the same reset
/// (wall time, and date when there is one), so an older incident's banner never lends its zone or name to a
/// different reset. Otherwise the bare time stands and the limit is unnamed.
fn zoned_reset(above: &[&str], time: String) -> (Option<String>, Option<String>) {
    let banner = above.iter().rev().find(|line| limit_banner_kind(line).is_some());
    let same_incident = banner.and_then(|line| {
        let banner_reset = parse_usage_limit_reset(line)?;
        let banner_time = parse_reset_time(&banner_reset);
        let same = banner_time.is_some() && banner_time == parse_reset_time(&time);
        same.then(|| (banner_reset, limit_banner_kind(line)))
    });
    match same_incident {
        Some((zoned, limit)) => (Some(zoned), limit),
        None => (Some(time), None),
    }
}

/// The limit a Claude limit banner names, lowercase: `weekly` from `You've hit
/// your weekly limit · resets 11pm`, `session` and `usage` from the older
/// banners. `None` for any other line. Requiring the complete `You've hit
/// your <name> limit` wording is what ties a reset to the rendered banner
/// instead of a loose `usage limit` mention in conversation; the near-limit
/// warning (`You've used 99% of your weekly limit`) doesn't match.
fn limit_banner_kind(line: &str) -> Option<String> {
    let lower = line.to_lowercase();
    let rest = ["you've hit your ", "you’ve hit your "]
        .iter()
        .find_map(|lead| lower.find(lead).map(|at| &lower[at + lead.len()..]))?;
    let name = rest.split_once(" limit")?.0.trim();
    let plausible = !name.is_empty()
        && name.len() <= 24
        && name.split_whitespace().count() <= 2
        && name.chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '-');
    plausible.then(|| name.to_string())
}

/// True when `line` is rendered as one of claude's interactive menu options —
/// its leading, non-whitespace chrome is the `❯` selection cursor and/or a
/// `N.` option number (`❯ 1. …`, `  2. …`). This is the discriminator between
/// claude *rendering* the option and a pane merely *containing* the option's
/// text (a string literal in source, a sentence in prose), neither of which
/// carries the menu framing.
pub fn is_menu_option_line(line: &str) -> bool {
    // Drop leading whitespace and an optional selection cursor.
    let rest = line.trim_start();
    let rest = rest.strip_prefix('❯').map(str::trim_start).unwrap_or(rest);
    // What remains must open with `<digit(s)>.` — the option number.
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    !digits.is_empty() && rest[digits.len()..].starts_with('.')
}

/// Best-effort extraction of the reset-time hint from a bounded usage-limit
/// modal, e.g. `Your limit will reset at 3pm (America/New_York)` →
/// `3pm (America/New_York)`, or `resets 10:30am` → `10:30am`. Returns `None`
/// when no reset wording is present (claude doesn't always show one).
///
/// [`detect_usage_limit`] is responsible for selecting the current structural
/// modal before calling this helper. Passing a whole pane capture directly is
/// intentionally unsupported: stale conversation may contain an older reset
/// clause. The captured value is folded into the `paused` event and parsed by
/// [`next_reset_instant`] for scheduling.
pub fn parse_usage_limit_reset(modal: &str) -> Option<String> {
    // `to_ascii_lowercase` preserves byte length, so an index found in the
    // lowered copy addresses the same byte in the original (case-preserved)
    // screen — we search lowered but slice the original.
    let lower = modal.to_ascii_lowercase();
    // Anchor on the reset-*time* wording. Deliberately NOT a bare "reset":
    // the modal's own option text ("Stop and wait for limit to reset") ends
    // in "reset", and anchoring there would capture the next menu option
    // instead of the time. The "reset(s) at" form consumes the " at "
    // connective; "resets" alone covers "resets 3pm". Earliest anchor wins.
    let (idx, klen) = ["resets at", "reset at", "resets"]
        .iter()
        .filter_map(|k| lower.find(k).map(|i| (i, k.len())))
        .min_by_key(|(i, _)| *i)?;
    let rest = modal[idx + klen..].trim_start();
    // The reset clause ends at the first sentence break or newline.
    // A `·` separates the clause from the next one on Claude's one-line
    // banners (`resets 11pm (America/New_York) · out of usage credits`).
    let end = rest.find(['\n', '.', '·']).unwrap_or(rest.len());
    let captured: String = rest[..end].trim().chars().take(60).collect();
    let captured = captured.trim();
    if captured.is_empty() {
        None
    } else {
        Some(captured.to_string())
    }
}

/// Turn a scraped reset hint (see [`parse_usage_limit_reset`]) into the
/// concrete UTC instant the limit window resets, e.g.
/// `7:20am (America/New_York)` first observed at 06:00 UTC → today 11:20
/// UTC. This is what the poller's auto-resume schedules against. The
/// reference instant must be when this stall was first observed (persisted
/// across poller restarts), not the time a restarted poller happened to
/// rebuild its in-memory schedule.
///
/// Deliberately conservative — `None` means "don't guess" and the caller
/// surfaces a needs-human warning instead of resuming at a wrong time:
///
/// - The time must parse as a wall-clock time (`7:20am`, `3pm`, `9:00`),
///   alone or after a date (`Dec 28 at 11pm`, the weekly limit's form). A bare
///   hour with no meridiem/colon (`resets 3`) is ambiguous → `None`. So is any
///   other date wording.
/// - A parenthesized zone must be a recognizable IANA name
///   (`(America/New_York)`); anything else (`(ET)`) → `None` rather than
///   silently reinterpreting the time in the hub's zone. No parens at all may
///   use the hub's local zone only when `allow_local_implied` is true. Callers
///   must pass false for remote panes, whose timezone may differ from the hub.
///
/// A bare time's reset is the *next* occurrence of that wall time: today if
/// still ahead of `reference`, else tomorrow. A dated one is on that date and
/// never rolls (see [`dated_occurrence`]). A reset reconstructed after a poller
/// restart may therefore be before the caller's current time, which correctly
/// makes the persisted schedule immediately due. Ambiguous fall-back times
/// choose the later occurrence (safe-late); nonexistent spring-forward times
/// return `None` rather than guessing.
pub fn next_reset_instant(
    hint: &str,
    reference: chrono::DateTime<chrono::Utc>,
    allow_local_implied: bool,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let reset = parse_reset_time(hint)?;
    match parse_hint_zone(hint) {
        HintZone::Named(zone) => reset.occurrence(&zone, reference),
        HintZone::LocalImplied if allow_local_implied => {
            reset.occurrence(&chrono::Local, reference)
        }
        HintZone::LocalImplied => None,
        HintZone::Unrecognized => None,
    }
}

/// The timezone a reset hint carries. Split three ways because the two
/// failure-ish shapes must behave differently: no parens at all means claude
/// printed a bare time (assume the hub's zone), while parens holding
/// something we can't map to an IANA zone means we *know* the time is in a
/// zone we can't resolve — guessing would risk a wrong-time resume. Named
/// zones come from the system's zone files ([`crate::zoneinfo`]), so a name
/// missing there is unrecognized too.
enum HintZone {
    Named(crate::zoneinfo::Zone),
    LocalImplied,
    Unrecognized,
}

fn parse_hint_zone(hint: &str) -> HintZone {
    let Some(start) = hint.find('(') else {
        return HintZone::LocalImplied;
    };
    let Some(len) = hint[start + 1..].find(')') else {
        return HintZone::Unrecognized;
    };
    let end = start + 1 + len;
    if !hint[end + 1..].trim().is_empty() {
        return HintZone::Unrecognized;
    }
    match crate::zoneinfo::Zone::load(hint[start + 1..start + 1 + len].trim()) {
        Some(zone) => HintZone::Named(zone),
        None => HintZone::Unrecognized,
    }
}

/// When a reset hint says the limit resets, before its zone is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ResetTime {
    /// Month and day (`Dec 28`), when the hint names a date. Never a year:
    /// Claude doesn't print one.
    date: Option<(u32, u32)>,
    time: chrono::NaiveTime,
}

impl ResetTime {
    /// The UTC instant this reset denotes in `tz`, for a stall first seen at
    /// `reference`.
    fn occurrence(
        self,
        tz: &impl ResetZone,
        reference: chrono::DateTime<chrono::Utc>,
    ) -> Option<chrono::DateTime<chrono::Utc>> {
        match self.date {
            Some((month, day)) => dated_occurrence(month, day, self.time, tz, reference),
            None => next_occurrence(self.time, tz, reference),
        }
    }
}

/// Parse a reset hint's time, with its date when it has one: `7:20am`,
/// `Dec 28 at 11pm (America/New_York)`. Anything that isn't exactly
/// `<Mon> <day> at ` before the time is left for [`parse_wall_time`] to refuse.
fn parse_reset_time(hint: &str) -> Option<ResetTime> {
    let (date, clock) = match split_reset_date(hint) {
        Some((date, clock)) => (Some(date), clock),
        None => (None, hint),
    };
    let time = parse_wall_time(clock)?;
    Some(ResetTime { date, time })
}

/// Split a leading `<Mon> <day> at ` off a reset hint, giving the month and
/// day and the rest (`11pm (America/New_York)`). The day isn't checked against
/// the month here: that needs the year.
fn split_reset_date(hint: &str) -> Option<((u32, u32), &str)> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let (month, rest) = hint.trim_start().split_once(char::is_whitespace)?;
    let (day, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    let (at, clock) = rest.trim_start().split_once(char::is_whitespace)?;
    let month = MONTHS.iter().position(|m| month.eq_ignore_ascii_case(m))? as u32 + 1;
    // `parse` alone would take a sign (`+28`).
    if !day.bytes().all(|b| b.is_ascii_digit()) || !at.eq_ignore_ascii_case("at") {
        return None;
    }
    Some(((month, day.parse().ok()?), clock))
}

/// Parse the complete pre-timezone phrase of a reset hint as a wall-clock
/// time: `7:20am`, `7:20 PM`, `3pm`, `9:00`. Returns `None` for anything
/// ambiguous, including a bare hour, an out-of-range value, or trailing date
/// wording (`7:20am tomorrow`). Consuming the complete phrase is deliberate:
/// silently ignoring a separated `PM` would schedule twelve hours early.
fn parse_wall_time(hint: &str) -> Option<chrono::NaiveTime> {
    let clock_phrase = match hint.find('(') {
        Some(start) => {
            let close = hint[start + 1..].find(')')? + start + 1;
            if !hint[close + 1..].trim().is_empty() {
                return None;
            }
            hint[..start].trim().trim_end_matches(',').trim()
        }
        None => hint.trim().trim_end_matches(',').trim(),
    };
    let mut parts = clock_phrase.split_whitespace();
    let clock = parts.next()?.trim_matches(',').to_ascii_lowercase();
    let separate_meridiem = parts.next().map(str::to_ascii_lowercase);
    if parts.next().is_some() {
        return None;
    }
    let (digits, attached_meridiem) = if let Some(d) = clock.strip_suffix("am") {
        (d, Some(false))
    } else if let Some(d) = clock.strip_suffix("pm") {
        (d, Some(true))
    } else {
        (clock.as_str(), None)
    };
    let meridiem = match (attached_meridiem, separate_meridiem.as_deref()) {
        (Some(value), None) => Some(value),
        (None, Some("am")) => Some(false),
        (None, Some("pm")) => Some(true),
        (None, None) => None,
        _ => return None,
    };
    let (h_str, m_str) = digits.split_once(':').unwrap_or((digits, "0"));
    let hour: u32 = h_str.parse().ok()?;
    let minute: u32 = m_str.parse().ok()?;
    let hour = match meridiem {
        // 12-hour clock: `12am` is midnight, `12pm` is noon.
        Some(_) if !(1..=12).contains(&hour) => return None,
        Some(false) => hour % 12,
        Some(true) => hour % 12 + 12,
        // A bare number with no colon (`resets 3`) is too ambiguous to
        // schedule on; a colon form (`9:00`) reads as 24-hour time.
        None if !digits.contains(':') => return None,
        None => hour,
    };
    chrono::NaiveTime::from_hms_opt(hour, minute, 0)
}

/// The two lookups [`next_occurrence`] needs from a zone: the hub's own
/// (`chrono::Local`) or a named one read from the system's zone files.
trait ResetZone {
    /// The local calendar date at UTC instant `at`.
    fn local_date(&self, at: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDate;
    /// The UTC instant(s) whose local reading is `local`.
    fn resolve(
        &self,
        local: chrono::NaiveDateTime,
    ) -> chrono::LocalResult<chrono::DateTime<chrono::Utc>>;
}

impl ResetZone for chrono::Local {
    fn local_date(&self, at: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDate {
        at.with_timezone(self).date_naive()
    }

    fn resolve(
        &self,
        local: chrono::NaiveDateTime,
    ) -> chrono::LocalResult<chrono::DateTime<chrono::Utc>> {
        chrono::TimeZone::from_local_datetime(self, &local).map(|dt| dt.to_utc())
    }
}

impl ResetZone for crate::zoneinfo::Zone {
    fn local_date(&self, at: chrono::DateTime<chrono::Utc>) -> chrono::NaiveDate {
        crate::zoneinfo::Zone::local_date(self, at)
    }

    fn resolve(
        &self,
        local: chrono::NaiveDateTime,
    ) -> chrono::LocalResult<chrono::DateTime<chrono::Utc>> {
        self.utc_from_local(local)
    }
}

/// The next occurrence of wall time `t` in zone `tz`, strictly after
/// `reference`, as a UTC instant.
fn next_occurrence(
    t: chrono::NaiveTime,
    tz: &impl ResetZone,
    reference: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let today = tz.local_date(reference);
    let mut candidate = resolve_local(tz, today, t)?;
    if candidate <= reference {
        candidate = resolve_local(tz, today.succ_opt()?, t)?;
    }
    Some(candidate)
}

/// How far ahead a dated reset can plausibly be: half a year. The longest limit
/// is a week or so, so a date further off than this is one that had already
/// passed when the stall was first seen, not next year's.
const MAX_DATED_RESET_DAYS: i64 = 183;

/// Wall time `t` on the first `month`/`day` in zone `tz` at or after
/// `reference`'s own date there, as a UTC instant.
///
/// The hint has no year, so a January date read in December is next year's.
/// Days are compared, not instants: a time already past on `reference`'s date
/// stays on that date, which makes the resume due at once. `None` when the date
/// doesn't exist (`Feb 30`), is over [`MAX_DATED_RESET_DAYS`] away, or doesn't
/// have that time.
fn dated_occurrence(
    month: u32,
    day: u32,
    t: chrono::NaiveTime,
    tz: &impl ResetZone,
    reference: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    let today = tz.local_date(reference);
    let year = chrono::Datelike::year(&today);
    let date = [year, year + 1]
        .into_iter()
        .filter_map(|y| chrono::NaiveDate::from_ymd_opt(y, month, day))
        .find(|date| *date >= today)?;
    if (date - today).num_days() > MAX_DATED_RESET_DAYS {
        return None;
    }
    resolve_local(tz, date, t)
}

/// Resolve a local date+time in `tz` to UTC conservatively across DST edges:
/// an ambiguous fall-back time takes the later reading so an auto-resume can
/// be late but never an hour early; a nonexistent spring-forward time is
/// rejected rather than shifted to a guessed instant.
fn resolve_local(
    tz: &impl ResetZone,
    date: chrono::NaiveDate,
    t: chrono::NaiveTime,
) -> Option<chrono::DateTime<chrono::Utc>> {
    match tz.resolve(date.and_time(t)) {
        chrono::LocalResult::Single(dt) => Some(dt),
        chrono::LocalResult::Ambiguous(_, later) => Some(later),
        chrono::LocalResult::None => None,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::Cell;

    const IDLE_FRAME: &str = "\
────────────────────────────────────────────────────
❯ 
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)";

    /// Captured 2026-11-03 from workspace alpha: the worker committed,
    /// backgrounded `cargo test --workspace`, and ended its turn waiting on it.
    /// Shelbi read this as awaiting input and posted a false "needs input"
    /// notification. The `❯` row is Claude's suggested-prompt ghost text.
    const BACKGROUND_SHELL_TURN_END: &str = "\
⏺ Committed. Waiting on the root cargo test --workspace run before rebasing and writing the marker.

✻ Sautéed for 6m 20s · done 11:32 AM · 1 shell still running

───────────────────────────────────────────────────────────────────────────
❯ Show me the test results when they finish
───────────────────────────────────────────────────────────────────────────
  Model: Opus 5.5 | Ctx: 103.9k | ⎇ jlong/panel-description-plain-text | (+0,-0)
  ⏵⏵ auto mode on · 1 shell";

    /// The same pane once the job exited and the agent finished: no pill, no
    /// `still running`.
    const PLAIN_TURN_END: &str = "\
⏺ Tests pass. Rebased and wrote the marker.

✻ Sautéed for 8m 2s · done 11:40 AM

───────────────────────────────────────────────────────────────────────────
❯
───────────────────────────────────────────────────────────────────────────
  Model: Opus 5.5 | Ctx: 110.2k | ⎇ jlong/panel-description-plain-text | (+0,-0)
  ⏵⏵ auto mode on (shift+tab to cycle)";

    #[test]
    fn background_shell_at_turn_end_is_background_work() {
        assert!(is_input_ready(BACKGROUND_SHELL_TURN_END));
        assert!(!is_claude_working(BACKGROUND_SHELL_TURN_END));
        assert!(has_background_tasks(BACKGROUND_SHELL_TURN_END));
    }

    #[test]
    fn plain_turn_end_has_no_background_work() {
        assert!(is_input_ready(PLAIN_TURN_END));
        assert!(!has_background_tasks(PLAIN_TURN_END));
        assert!(!has_background_tasks(IDLE_FRAME));
    }

    #[test]
    fn either_the_footer_pill_or_the_summary_row_is_enough() {
        // Footer pill alone (the summary row already scrolled or redrawn).
        let pill_only = "\
⏺ Started the dev server.
─────────────────────────────
❯
─────────────────────────────
  ? for shortcuts · 2 shells, 1 monitor";
        assert!(has_background_tasks(pill_only));
        // Summary row alone (a footer that doesn't draw the pill).
        let summary_only = "\
✻ Brewed for 1m 1s · 1 local agent still running
─────────────────────────────
❯
─────────────────────────────
  ? for shortcuts";
        assert!(has_background_tasks(summary_only));
    }

    #[test]
    fn every_resuming_task_kind_counts() {
        for phrase in [
            "1 shell",
            "3 shells",
            "1 monitor",
            "2 shells, 1 monitor",
            "1 local agent",
            "4 local agents",
            "1 team",
            "1 MCP task",
            "5 background tasks",
            "1 background dynamic workflow",
            "⧈ 1 cloud session",
            "⧈ 2 remote dynamic workflows",
        ] {
            let screen = format!(
                "─────────────────\n❯ \n─────────────────\n  ⏵⏵ auto mode on · {phrase}"
            );
            assert!(has_background_tasks(&screen), "{phrase:?} must count");
        }
    }

    #[test]
    fn housekeeping_and_human_waits_do_not_count() {
        for phrase in [
            "dreaming",
            "saving memories",
            "auto-mode scan",
            "memory import 1/3",
            "1 Artifact comment monitor",
            "⧈ ultraplan needs your input",
            "← for agents",
            "0 shells",
        ] {
            let screen = format!(
                "─────────────────\n❯ \n─────────────────\n  ⏵⏵ auto mode on · {phrase}"
            );
            assert!(!has_background_tasks(&screen), "{phrase:?} must not count");
        }
    }

    #[test]
    fn background_count_in_the_scrollback_does_not_count() {
        // An old summary row (or agent output) further up the scrollback is not
        // the row directly above the live box, and the box needs a footer pill
        // of its own.
        let screen = "\
✻ Sautéed for 6m 20s · 1 shell still running

⏺ Background job finished; all green.

✻ Worked for 12s
─────────────────────────────
❯
─────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle)";
        assert!(!has_background_tasks(screen));
        // No input box at all (a modal): never background work.
        assert!(!has_background_tasks("1 shell still running\n· 1 shell"));
    }

    #[test]
    fn a_ready_frame_from_a_session_that_is_not_live_is_not_ready() {
        // The reopen race: the previous (dead) session's last frame shows claude
        // idle at its input box. Until the new session is live that frame must
        // not pass the gate, or the prompt goes to "no live session".
        let enters = Cell::new(0u32);
        let ready = wait_for_ready_with(
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(1),
            || IDLE_FRAME.to_string(),
            || false,
            |_| {
                enters.set(enters.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert!(!ready, "a not-live session is never ready");
        assert_eq!(enters.get(), 0);
    }

    #[test]
    fn the_wait_ends_as_soon_as_the_session_is_known_to_be_gone() {
        let looks = Cell::new(0u32);
        let ready = wait_for_ready_unless(
            crate::TEST_WAIT,
            std::time::Duration::from_millis(1),
            String::new,
            || false,
            |_| Ok(()),
            || {
                looks.set(looks.get() + 1);
                looks.get() == 3
            },
        );
        assert!(!ready.unwrap());
        assert_eq!(looks.get(), 3);
    }

    #[test]
    fn a_ready_frame_passes_once_the_session_is_live() {
        let probes = Cell::new(0u32);
        let ready = wait_for_ready_with(
            crate::TEST_WAIT,
            std::time::Duration::from_millis(1),
            || IDLE_FRAME.to_string(),
            || {
                probes.set(probes.get() + 1);
                probes.get() >= 3
            },
            |_| Ok(()),
        )
        .unwrap();
        assert!(ready);
        assert_eq!(probes.get(), 3, "ready on the first live probe");
    }

    #[test]
    fn a_booting_screen_skips_the_liveness_probe() {
        let probes = Cell::new(0u32);
        let ready = wait_for_ready_with(
            std::time::Duration::from_millis(20),
            std::time::Duration::from_millis(1),
            String::new,
            || {
                probes.set(probes.get() + 1);
                true
            },
            |_| Ok(()),
        )
        .unwrap();
        assert!(!ready);
        assert_eq!(probes.get(), 0, "the probe runs only on a ready-looking screen");
    }

    // Real captures observed on a Linux (delta) workspace, used to pin the
    // readiness/trust detection against claude's actual rendered output.
    const TRUST_DIALOG_SCREEN: &str = "\
 Do you trust the files in this folder?

 /work/myapp/.shelbi/wt/bob

 Claude Code may read, edit, and execute files here.

 ❯ 1. Yes, I trust this folder
   2. No, exit

 Enter to confirm · Esc to cancel";

    const INPUT_BOX_SCREEN: &str = "\
╭─── Claude Code v2.1.183 ──────────────────────────╮
│            Welcome back John!                      │
╰───────────────────────────────────────────────────╯

────────────────────────────────────────────────────
❯ Try \"edit <filepath> to...\"
────────────────────────────────────────────────────
  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents";

    // The interactive question/selection widget claude renders for an
    // `AskUserQuestion`-style prompt. Like the trust dialog it draws a modal
    // box with a `❯` option cursor and its own footer — and crucially it draws
    // *neither* the idle input-box footer (`shift+tab to cycle` / `for
    // shortcuts`) nor a busy spinner row, so the pane-state heuristics read it
    // as neither working nor awaiting input and the poller latched it as
    // `working`. Observed live 2026-08-12 sitting ~42 minutes with 0 commits.
    const QUESTION_WIDGET_SCREEN: &str = "\
╭─── Question ──────────────────────────────────────╮
│ Which scope should this change target?            │
│                                                   │
│ ❯ 1. Just the poller                              │
│   2. Poller and orchestrator                      │
│   3. The whole workspace                          │
╰───────────────────────────────────────────────────╯
 Enter to select · ↑/↓ to navigate · n to add notes · Esc to cancel";

    #[test]
    fn input_ready_detects_live_input_box_not_trust_dialog() {
        assert!(is_input_ready(INPUT_BOX_SCREEN));
        // The trust dialog also contains `❯`, but must NOT read as ready.
        assert!(!is_input_ready(TRUST_DIALOG_SCREEN));
        // A bare shell prompt before claude has drawn anything.
        assert!(!is_input_ready("➜  bob git:(main) claude"));
        assert!(!is_input_ready(""));
    }

    #[test]
    fn input_ready_matches_each_permission_mode_footer() {
        assert!(is_input_ready("⏵⏵ auto mode on (shift+tab to cycle)"));
        assert!(is_input_ready("⏸ plan mode on (shift+tab to cycle)"));
        assert!(is_input_ready("? for shortcuts"));
    }

    // Captured live 2026-08-11 from a hard-working Claude Opus 4.8 pane. Note
    // what's NOT here: no `esc to interrupt` anywhere (the compact spinner drops
    // it), and the input-box footer (`auto mode on (shift+tab to cycle)`) is
    // drawn *even mid-turn*. So `is_claude_busy` reads false and `is_input_ready`
    // reads true — the exact combination that latched the AwaitingInput `?`.
    const BUSY_SPINNER_NO_INTERRUPT: &str = "\
✻ Crunching… (10m 20s · ↓ 39.0k tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

    #[test]
    fn claude_working_detects_compact_spinner_without_interrupt_footer() {
        // THE REGRESSION this task fixes: the bare `esc to interrupt` footer is
        // gone from current builds, so `is_claude_busy` alone can't see a busy
        // pane. The live spinner row must still prove the turn is running.
        assert!(!is_claude_busy(BUSY_SPINNER_NO_INTERRUPT));
        assert!(is_input_ready(BUSY_SPINNER_NO_INTERRUPT));
        assert!(has_live_spinner(BUSY_SPINNER_NO_INTERRUPT));
        assert!(is_claude_working(BUSY_SPINNER_NO_INTERRUPT));
    }

    // Captured mid-turn while Claude was thinking between tool calls: no
    // streaming-token counter, no `esc to interrupt` footer — just the elapsed
    // timer and a `thought for …` tail. This is the exact form that flapped
    // `working ↔ awaiting_input` because the old detector demanded `tokens)`.
    const THINKING_SPINNER_NO_TOKENS: &str = "\
✻ Julienning… (45s · thought for 1s)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

    // Elapsed-only spinner — the barest live form, no parenthetical tail at all.
    const ELAPSED_ONLY_SPINNER: &str = "\
✳ Working… (45s)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

    // Tool-use-counter spinner form: elapsed timer plus a running tool count.
    const TOOL_USE_SPINNER: &str = "\
✶ Herding… (1m 12s · 3 tool uses)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";

    #[test]
    fn claude_working_detects_non_token_spinner_forms() {
        // THE FLAP this task fixes: every one of these is a live spinner with no
        // streaming-token suffix and no interrupt footer. The old detector saw
        // only the input-box footer and read them as AwaitingInput.
        for (label, screen) in [
            ("thinking/thought-for", THINKING_SPINNER_NO_TOKENS),
            ("elapsed-only", ELAPSED_ONLY_SPINNER),
            ("tool-use counter", TOOL_USE_SPINNER),
        ] {
            assert!(!is_claude_busy(screen), "{label}: no interrupt footer");
            assert!(is_input_ready(screen), "{label}: footer drawn mid-turn");
            assert!(has_live_spinner(screen), "{label}: spinner must be seen");
            assert!(is_claude_working(screen), "{label}: pane is working");
        }
    }

    #[test]
    fn has_live_spinner_still_matches_the_token_streaming_form() {
        // The original streaming form must keep working after the broadening.
        assert!(has_live_spinner(BUSY_SPINNER_NO_INTERRUPT));
    }

    #[test]
    fn has_live_spinner_rejects_footer_parentheticals_as_timers() {
        // A spinner glyph + `…` but only a non-timer parenthetical
        // (`esc to interrupt`, no leading digit) must not read as an elapsed
        // timer — that path is `is_claude_busy`'s, not the spinner's.
        let no_timer = "\
· Working… (esc to interrupt)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";
        assert!(!has_live_spinner(no_timer));
        // But it IS still working via the interrupt footer.
        assert!(is_claude_working(no_timer));
    }

    /// Wrap a single spinner row in the live input-box chrome so the positional
    /// guard in [`has_live_spinner`] finds it directly above the box.
    fn spinner_screen(row: &str) -> String {
        format!(
            "\
{row}
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents"
        )
    }

    /// Every glyph in the accepted spinner set: the Dingbats asterisk/star block
    /// U+2722–U+2748 plus the middot `·`. Claude Code's spinner animation may
    /// land on any of them from frame to frame.
    fn accepted_spinner_glyphs() -> Vec<char> {
        let mut glyphs: Vec<char> = ('\u{2722}'..='\u{2748}').collect();
        glyphs.push('·');
        glyphs
    }

    #[test]
    fn claude_working_across_every_spinner_glyph() {
        // Drive the GLYPH axis the animation actually varies — the one axis the
        // old suite held constant while the flap ran live. The same spinner row
        // (same gerund, same elapsed timer, same input box) must read Working
        // whatever frame of the animation the capture lands on, so a future
        // Claude Code glyph outside the accepted block fails here loudly instead
        // of flapping `working ↔ awaiting_input` in production.
        for glyph in accepted_spinner_glyphs() {
            let screen = spinner_screen(&format!("{glyph} Musing… (4m 21s · ↓ 13.8k tokens)"));
            assert!(
                has_live_spinner(&screen),
                "glyph U+{:04X} must read as a live spinner",
                glyph as u32
            );
            assert!(
                is_claude_working(&screen),
                "glyph U+{:04X} must read Working",
                glyph as u32
            );
        }
        // The specific frame sampled flapping live from workspace `bravo`.
        let flapping =
            spinner_screen("✢ Musing… (4m 23s · ↓ 14.4k tokens · thinking with high effort)");
        assert!(
            is_claude_working(&flapping),
            "✢ U+2722 must read Working, not AwaitingInput"
        );
    }

    #[test]
    fn claude_working_stable_across_a_multi_tick_turn() {
        // Regression against the flap: within one turn Claude alternates spinner
        // tail forms (streaming tokens, thinking, elapsed-only, tool-use) AND
        // cycles the animated glyph. The old test varied only the tail and held
        // the glyph on an in-list value, so it stayed green while `✢` U+2722
        // flapped live. This varies BOTH axes together — every (glyph, tail)
        // frame must read Working, so the state never oscillates to
        // AwaitingInput and back.
        let tails = [
            "Crunching… (10m 20s · ↓ 39.0k tokens)", // streaming tokens
            "Julienning… (45s · thought for 1s)",    // thinking between tool calls
            "Working… (45s)",                        // bare elapsed-only step
            "Herding… (1m 12s · 3 tool uses)",       // running tools
        ];
        // Rotate through the glyph block so consecutive ticks land on different
        // frames, `✢` U+2722 among them, paired against every tail form.
        let glyphs = accepted_spinner_glyphs();
        for (i, tail) in tails.iter().cycle().take(glyphs.len() * 2).enumerate() {
            let glyph = glyphs[i % glyphs.len()];
            let screen = spinner_screen(&format!("{glyph} {tail}"));
            assert!(
                is_claude_working(&screen),
                "frame {i} (glyph U+{:04X}, {tail}) must stay Working, not flap",
                glyph as u32
            );
        }
    }

    #[test]
    fn claude_working_still_matches_the_interrupt_footer() {
        // Older / wider-terminal renderings keep the hint; both signals count.
        let esc = "· Working… (esc to interrupt)";
        assert!(is_claude_busy(esc));
        assert!(is_claude_working(esc));
    }

    #[test]
    fn claude_working_false_at_a_ready_prompt() {
        // A genuinely idle pane: input box, permission footer, no spinner row.
        assert!(!is_claude_working(INPUT_BOX_SCREEN));
        assert!(!has_live_spinner(INPUT_BOX_SCREEN));
    }

    #[test]
    fn has_live_spinner_rejects_a_completed_turn_row() {
        // A finished `⏺ Done. (… tokens)` line above the box is not a spinner:
        // wrong leading glyph, no gerund `…`, no `· ↑/↓ ` token-rate. Guards
        // against a stale completed-turn row reading as busy.
        let done = "\
⏺ Done. (1m 4s · 12.0k tokens)
────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────
  ⏵⏵ auto mode on (shift+tab to cycle) · ← for agents";
        assert!(!has_live_spinner(done));
        assert!(!is_claude_working(done));
    }

    // The exact capture observed 2026-09-08 on golf: a large-context pane
    // (338k) draws its context-pressure tip row (`⎿  Tip: …`) under the live
    // spinner. The old scan took that tip row as the line above the box and
    // read a hard-working pane as idle for its whole turn.
    const TIP_ROW_UNDER_SPINNER: &str = "\
· Metamorphosing… (45m 35s · ↓ 154.6k tokens · thinking with high effort)
  ⎿  Tip: Use /clear to start fresh when switching topics and free up context
────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────
  Model: Opus 4.8 | Ctx: 338.6k | ⎇ jlong/gh-cache-p0 | (+767,-93)";

    #[test]
    fn has_live_spinner_sees_spinner_above_the_context_tip_row() {
        // THE REGRESSION this task fixes: the `⎿  Tip: …` context row sits
        // between the spinner and the input box, so the last-non-empty scan
        // landed on the tip, not the spinner. Skip `⎿` rows and the spinner one
        // line up must still read as a live turn.
        assert!(has_live_spinner(TIP_ROW_UNDER_SPINNER));
        assert!(is_claude_working(TIP_ROW_UNDER_SPINNER));
    }

    #[test]
    fn has_live_spinner_rejects_a_completed_turn_above_the_tip_row() {
        // Skipping `⎿` rows must NOT turn a finished turn into a false positive:
        // a completed `⏺ … (1m 4s · 12.0k tokens)` row followed by a tip row
        // carries the `⏺` glyph (not a spinner glyph), so it still reads idle.
        let done_with_tip = "\
⏺ Done. (1m 4s · 12.0k tokens)
  ⎿  Tip: Use /clear to start fresh when switching topics and free up context
────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────
  ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents";
        assert!(!has_live_spinner(done_with_tip));
        assert!(!is_claude_working(done_with_tip));
    }

    #[test]
    fn trust_dialog_detected_case_insensitively() {
        assert!(is_trust_dialog(TRUST_DIALOG_SCREEN));
        assert!(is_trust_dialog("DO YOU TRUST the files in this folder?"));
        // The live input box is not a trust dialog.
        assert!(!is_trust_dialog(INPUT_BOX_SCREEN));
    }

    // The exact resume-from-summary modal observed 2026-09-07 on charlie/golf:
    // a `claude --continue` of an old, large session interposes this before the
    // input box, and the readiness probe (keyed on the input box + trust dialog)
    // sat until timeout because it recognized neither.
    const RESUME_SUMMARY_DIALOG_SCREEN: &str = "\
  This session is 2h 49m old and 239.8k tokens.
  Resuming the full session will consume a substantial portion of your usage limits. We recommend resuming from a summary.

  ❯ 1. Resume from summary (recommended)
    2. Resume full session as-is
    3. Don't ask me again";

    #[test]
    fn resume_summary_dialog_detected_but_not_confused_with_ready_or_trust() {
        assert!(is_resume_summary_dialog(RESUME_SUMMARY_DIALOG_SCREEN));
        // Either anchor alone is enough (a partial render missing the other).
        assert!(is_resume_summary_dialog("❯ 1. Resume from summary (recommended)"));
        assert!(is_resume_summary_dialog(
            "Resuming the full session will consume a substantial portion..."
        ));
        // Case-insensitive.
        assert!(is_resume_summary_dialog("RESUME FROM SUMMARY"));
        // The live input box, the trust dialog, and an empty capture are not it.
        assert!(!is_resume_summary_dialog(INPUT_BOX_SCREEN));
        assert!(!is_resume_summary_dialog(TRUST_DIALOG_SCREEN));
        assert!(!is_resume_summary_dialog(""));
        // And the resume modal is neither ready nor a trust dialog, so the
        // readiness loop reaches its dedicated branch rather than returning
        // ready early or mistaking it for the trust prompt.
        assert!(!is_input_ready(RESUME_SUMMARY_DIALOG_SCREEN));
        assert!(!is_trust_dialog(RESUME_SUMMARY_DIALOG_SCREEN));
    }

    // The real usage-limit modal claude renders and blocks on. Note the
    // menu-option chrome (`❯ 1.` / `  2.`) — the load-bearing detail that
    // tells a rendered modal apart from a mere mention of the phrase.
    const USAGE_LIMIT_MODAL_SCREEN: &str = "\
⏱ You've hit your usage limit.

 ❯ 1. Stop and wait for limit to reset
   2. Upgrade your plan

 Your limit will reset at 3pm (America/New_York).";

    #[test]
    fn detect_blocking_dialog_matches_first_signature_by_kind() {
        let sigs = shelbi_core::default_dialog_signatures("claude");

        // Trust prompt → trust kind (matched case-insensitively).
        assert_eq!(
            detect_blocking_dialog(TRUST_DIALOG_SCREEN, &sigs).as_deref(),
            Some("trust")
        );

        // The live, ready input box is not a blocking dialog.
        assert!(detect_blocking_dialog(INPUT_BOX_SCREEN, &sigs).is_none());

        // usage-limit is intentionally NOT a generic dialog signature — it's
        // handled structurally by `detect_usage_limit`, so the substring path
        // never matches it (that's what prevents the false-positive pause).
        assert!(detect_blocking_dialog(USAGE_LIMIT_MODAL_SCREEN, &sigs).is_none());

        // Empty signature list never matches, even on a real dialog.
        assert!(detect_blocking_dialog(TRUST_DIALOG_SCREEN, &[]).is_none());
    }

    // The "Allow reads outside the working directories?" modal a resumed
    // session raises on its first out-of-worktree tool call. Note the
    // `Enter to confirm` footer: without a dedicated, earlier-listed signature
    // this would resolve to the generic `permission` kind.
    const READS_OUTSIDE_DIALOG_SCREEN: &str = "\
 Allow reads outside the working directories?

 ❯ 1. Yes, keep allowing reads outside the working directories
   2. No, block reads outside the working directories from now on
   3. No, ask again next time

 Enter to confirm · Esc to cancel";

    #[test]
    fn detect_blocking_dialog_names_the_reads_outside_prompt() {
        // AC: a dialog the resume path can't answer is reported BY NAME in
        // events.log, not as a bare `dialog:permission`. The dedicated
        // `reads-outside` signature, listed before `permission`, wins the
        // first-match scan even though this modal also shows `Enter to confirm`.
        let sigs = shelbi_core::default_dialog_signatures("claude");
        assert_eq!(
            detect_blocking_dialog(READS_OUTSIDE_DIALOG_SCREEN, &sigs).as_deref(),
            Some("reads-outside")
        );
        // A live/ready pane merely showing the wording (editing this code) is
        // still vetoed, same as every other substring signature.
        let ready_editing = format!(
            "{READS_OUTSIDE_DIALOG_SCREEN}\n  ⏵⏵ accept edits on (shift+tab to cycle)"
        );
        assert!(is_input_ready(&ready_editing));
        assert!(detect_blocking_dialog(&ready_editing, &sigs).is_none());
    }

    #[test]
    fn detect_blocking_dialog_ignores_dialog_strings_while_working() {
        // THE REGRESSION (observed live 2026-07-15): a worker editing code that
        // carries the trust/permission signature strings must NOT be flagged
        // blocked while its pane shows it is actively working. The dialog
        // wording is on screen as source content, not as a modal.
        let sigs = shelbi_core::default_dialog_signatures("claude");

        // Active turn: the spinner footer (`esc to interrupt`) vetoes.
        let busy_editing = "\
    DialogSignature::new(\"trust\", \"Do you trust the files\"),
    DialogSignature::new(\"permission\", \"Enter to confirm\"),
    // flag: --dangerously-bypass-hook-trust

· Working… (esc to interrupt)";
        assert!(is_claude_busy(busy_editing));
        assert!(detect_blocking_dialog(busy_editing, &sigs).is_none());

        // Idle at the input box: the ready footer vetoes just the same.
        let ready_editing = format!(
            "{busy_editing}\n  ⏵⏵ accept edits on (shift+tab to cycle)",
        );
        assert!(is_input_ready(&ready_editing));
        assert!(detect_blocking_dialog(&ready_editing, &sigs).is_none());

        // Sanity: the genuine dialog (no live footer) is still detected.
        assert_eq!(
            detect_blocking_dialog(TRUST_DIALOG_SCREEN, &sigs).as_deref(),
            Some("trust")
        );
    }

    // The one-time choice that stopped echo on 2026-12-15, reported then as
    // `dialog:permission`.
    const AUTOCOMPACT_NOTICE_SCREEN: &str = "\
 Autocompact now defaults to 400k tokens

 ❯ 1. Apply to all models
   2. Apply to Opus only
   3. Keep 1M

 Enter to confirm · Esc to cancel";

    // A tool-permission prompt: the same footer, under a permission question.
    const PERMISSION_PROMPT_SCREEN: &str = "\
 Bash command

   cargo test --workspace

 Do you want to proceed?
 ❯ 1. Yes
   2. Yes, and don't ask again for cargo test commands in this project
   3. No, and tell Claude what to do differently (esc)

 Enter to confirm · Esc to cancel";

    #[test]
    fn detect_blocking_dialog_names_a_notice_for_what_it_is() {
        let sigs = shelbi_core::default_dialog_signatures("claude");
        assert_eq!(
            detect_blocking_dialog(AUTOCOMPACT_NOTICE_SCREEN, &sigs).as_deref(),
            Some(NOTICE_KIND)
        );
        // A notice Shelbi has no signature for: still not a permission prompt.
        let other = AUTOCOMPACT_NOTICE_SCREEN.replace("Autocompact now defaults to 400k tokens", "Try the new theme");
        assert_eq!(detect_blocking_dialog(&other, &sigs).as_deref(), Some(NOTICE_KIND));
        // A real permission prompt keeps its name.
        assert_eq!(
            detect_blocking_dialog(PERMISSION_PROMPT_SCREEN, &sigs).as_deref(),
            Some("permission")
        );
        let plan = PERMISSION_PROMPT_SCREEN.replace("Do you want to proceed?", "Would you like to proceed?");
        assert_eq!(detect_blocking_dialog(&plan, &sigs).as_deref(), Some("permission"));
        // A multi-select question widget showing the footer is a question.
        let multi = format!("{QUESTION_WIDGET_SCREEN}\n Enter to confirm");
        assert_eq!(detect_blocking_dialog(&multi, &sigs).as_deref(), Some("question"));
        // A project's own `permission` signature on other wording is untouched.
        let custom = [shelbi_core::DialogSignature::new("permission", "Allow command?")];
        assert_eq!(
            detect_blocking_dialog(" Allow command?\n  yes / no", &custom).as_deref(),
            Some("permission")
        );
    }

    #[test]
    fn detect_blocking_dialog_flags_the_question_widget() {
        // A worker parked on an interactive question/selection widget in a
        // headless workspace must surface as blocked (`dialog:question`) — it
        // draws no idle input box and no busy spinner, so nothing else moves it
        // off `working`. This is the fix for the 2026-08-12 silent-block.
        let sigs = shelbi_core::default_dialog_signatures("claude");
        assert_eq!(
            detect_blocking_dialog(QUESTION_WIDGET_SCREEN, &sigs).as_deref(),
            Some("question")
        );

        // The widget itself is neither working nor a ready input box, so the
        // veto in `detect_blocking_dialog` does not fire on it.
        assert!(!is_input_ready(QUESTION_WIDGET_SCREEN));
        assert!(!is_claude_busy(QUESTION_WIDGET_SCREEN));
        assert!(!is_claude_working(QUESTION_WIDGET_SCREEN));
    }

    #[test]
    fn detect_blocking_dialog_ignores_the_widget_footer_while_working() {
        // Robustness against the false positive: a worker whose pane merely
        // *shows* the widget's footer strings — editing this detector, a diff,
        // chat about the feature — must not be flagged while a live footer /
        // spinner proves the pane is working. Same veto that guards the trust /
        // permission signatures.
        let sigs = shelbi_core::default_dialog_signatures("claude");

        // Active turn: the compact spinner footer vetoes.
        let busy_editing = "\
    DialogSignature::new(\"question\", \"Enter to select\"),
    DialogSignature::new(\"question\", \"to add notes\"),

· Working… (esc to interrupt)";
        assert!(is_claude_busy(busy_editing));
        assert!(detect_blocking_dialog(busy_editing, &sigs).is_none());

        // Idle at the input box: the ready footer vetoes just the same.
        let ready_editing =
            format!("{busy_editing}\n  ⏵⏵ accept edits on (shift+tab to cycle)");
        assert!(is_input_ready(&ready_editing));
        assert!(detect_blocking_dialog(&ready_editing, &sigs).is_none());
    }

    /// The pane wrapper's interactive close prompt (`open/pane.rs`) after the
    /// agent subprocess exits inside a still-alive pane.
    const AGENT_EXITED_SCREEN: &str = "\
Resume this session with:
claude --resume 56d67514-c708-4810-b420-143a1b42d9d0
[agent exited — press enter to close]";

    #[test]
    fn detect_agent_exited_flags_the_wrapper_close_prompt() {
        assert!(detect_agent_exited(AGENT_EXITED_SCREEN));
        // Just the resume block (no close prompt) is also enough.
        assert!(detect_agent_exited(
            "Resume this session with:\nclaude --resume abc123"
        ));
        // Just the close prompt (no resume block) is also enough.
        assert!(detect_agent_exited("[agent exited — press enter to close]"));
        // Hyphen instead of em-dash drift is tolerated (matched by the two halves).
        assert!(detect_agent_exited("[agent exited - press enter to close]"));
    }

    #[test]
    fn detect_agent_exited_ignores_a_working_or_ready_pane() {
        // A live turn: the exit chrome is not present, and a spinner vetoes any
        // stray wording besides.
        assert!(!detect_agent_exited(
            "· Booping… (10s · ↑ 2k tokens)  esc to interrupt"
        ));
        // Editing the wrapper source that PRINTS the marker, with a ready footer
        // proving the pane is alive: the veto keeps it from tripping.
        let editing = "\
    let _ = writeln!(io::stdout(), \"[agent exited — press enter to close]\");
  ⏵⏵ accept edits on (shift+tab to cycle)";
        assert!(is_input_ready(editing));
        assert!(!detect_agent_exited(editing));
        // A bare mention of \"agent exited\" without the paired close half and
        // without the resume block is not enough.
        assert!(!detect_agent_exited("the agent exited cleanly last run"));
    }

    #[test]
    fn is_unknown_selection_dialog_flags_an_unrecognized_numbered_menu() {
        // The Claude Code onboarding prompt that stranded a workspace — none of
        // the curated dialog signatures match it, but its numbered-option shape
        // does. (Uses the `❯` selection cursor Claude Code actually renders.)
        let onboarding = "\
Teach auto mode about your environment?
Auto mode works better when it knows your environment. Takes about a minute.
❯ 1. Yes
  2. Not now
  3. Don't show again";
        assert!(is_unknown_selection_dialog(onboarding));
        // And the curated allowlist genuinely misses it (this is why the generic
        // detector exists).
        let sigs = shelbi_core::default_dialog_signatures("claude");
        assert!(detect_blocking_dialog(onboarding, &sigs).is_none());
    }

    /// The prompt as reported from a remote workspace on 2026-12-22.
    const AUTO_MODE_SETUP: &str = "\
  Teach auto mode about your environment?
    How you use Claude here     Mixed
  ❯ Also scan shell history     on
    Also scan your other repos  off
    Continue
  ↑/↓ to navigate · space to toggle · esc to cancel";

    #[test]
    fn the_auto_mode_setup_prompt_is_a_dialog_of_its_own_kind() {
        let sigs = shelbi_core::default_dialog_signatures("claude");
        let boxed = "╭──────────────╮\n│ Teach auto mode about your environment? │\n│ ❯ Continue │\n│ Esc to cancel │\n╰──────────────╯";
        for screen in [
            AUTO_MODE_SETUP.to_string(),
            // Old conversation above it doesn't hide it, whatever it says.
            format!("⏺ auto mode on, esc to interrupt\n{}\n❯ hi\n{}\n{AUTO_MODE_SETUP}\n\n", "─".repeat(40), "─".repeat(40)),
            boxed.to_string(),
        ] {
            assert!(is_auto_mode_setup_prompt(&screen), "{screen}");
            assert_eq!(detect_blocking_dialog(&screen, &sigs).as_deref(), Some(AUTO_MODE_SETUP_KIND), "{screen}");
            // Known whatever signatures the project declares.
            assert_eq!(detect_blocking_dialog(&screen, &[]).as_deref(), Some(AUTO_MODE_SETUP_KIND));
        }
    }

    /// Escape follows a match, and Escape interrupts a working session, so a
    /// session that only shows the prompt's words must never match.
    #[test]
    fn a_session_that_quotes_the_auto_mode_setup_prompt_is_not_on_it() {
        let rule = "─".repeat(60);
        for screen in [
            // Quoted in the conversation, idle and mid-turn.
            format!("⏺ It opened:\n{AUTO_MODE_SETUP}\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)"),
            format!("{AUTO_MODE_SETUP}\n✻ Crunching… (12s)\n{rule}\n❯ \n{rule}\n  Model: Opus · esc to interrupt"),
            // An input box whose footer nothing here recognizes.
            format!("{AUTO_MODE_SETUP}\n{rule}\n❯ \n{rule}\n  my own status line · esc to cancel"),
            // Pasted into the input box itself.
            format!("{rule}\n{AUTO_MODE_SETUP}\n{rule}\n  my own status line"),
            // In a transcript viewer, with its own footer under it.
            format!("{AUTO_MODE_SETUP}\n  Showing detailed transcript · ctrl+o to toggle"),
            // Mentioned in a sentence, above some other dialog.
            "Teach auto mode about your environment? is what it asked\n❯ 1. Yes\n  2. No\n Esc to cancel".into(),
            // Nothing says Escape declines this one.
            "Teach auto mode about your environment?\n❯ 1. Yes\n  2. Not now".into(),
        ] {
            assert!(!is_auto_mode_setup_prompt(&screen), "{screen}");
        }
    }

    #[test]
    fn a_menu_without_option_numbers_is_an_unknown_dialog() {
        let menu = "Pick a theme\n❯ Dark\n  Light\n  ↑/↓ to navigate · enter to select · esc to cancel";
        assert!(is_unknown_selection_dialog(menu));
        // The hints alone, or a cursor alone, are not a menu.
        assert!(!is_unknown_selection_dialog("press ↑/↓ to navigate · esc to cancel"));
        assert!(!is_unknown_selection_dialog("❯ ls\nesc to cancel the run"));
        // Nor is one quoted by a session at its prompt.
        assert!(!is_unknown_selection_dialog(&format!("{menu}\n  ? for shortcuts")));
    }

    #[test]
    fn a_launch_declines_the_auto_mode_setup_prompt_once() {
        let mut screens = [AUTO_MODE_SETUP, AUTO_MODE_SETUP, "❯\n  ? for shortcuts"].into_iter();
        let mut keys = Vec::new();
        let ready = wait_for_ready_with(
            crate::TEST_WAIT,
            std::time::Duration::ZERO,
            || screens.next().unwrap_or_default().to_string(),
            || true,
            |key| {
                keys.push(key);
                Ok(())
            },
        )
        .unwrap();
        assert!(ready);
        assert_eq!(keys, [Key::Escape]);
    }

    #[test]
    fn is_unknown_selection_dialog_ignores_ordinary_panes() {
        // An ordinary pause between tool batches draws the ready input box, never
        // a numbered menu — the veto (and the shape) keep it quiet.
        assert!(!is_unknown_selection_dialog(
            "⏺ Done.\n  ? for shortcuts"
        ));
        // A live turn is not a menu.
        assert!(!is_unknown_selection_dialog(
            "· Working… (45s · ↓ 39.0k tokens)  esc to interrupt"
        ));
        // A single option line is not enough to be a menu (avoids a lone
        // inline suggestion / one-item prompt).
        assert!(!is_unknown_selection_dialog("❯ 1. Only one option"));
        // Prose that mentions a numbered list but carries no rendered option
        // chrome does not match.
        assert!(!is_unknown_selection_dialog(
            "First do step one then step two of the plan."
        ));
    }

    #[test]
    fn detect_usage_limit_matches_the_rendered_modal() {
        let stall = detect_usage_limit(USAGE_LIMIT_MODAL_SCREEN).expect("modal must detect");
        assert_eq!(stall.reset.as_deref(), Some("3pm (America/New_York)"));
    }

    #[test]
    fn detect_usage_limit_ignores_mere_mentions_of_the_phrase() {
        // THE REGRESSION: a pane that merely CONTAINS the wording — because a
        // worker is editing usage-limit code, reading docs, or an agent is
        // reasoning about the feature — must NOT be read as a real stall.
        // Each of these carries the phrase but none carries the menu chrome.

        // Source code containing the exact option string as a literal.
        let code = "        DialogSignature::new(\"usage-limit\", \"Stop and wait for limit to reset\"),\n\
                    // matches the usage limit modal claude renders";
        assert!(
            detect_usage_limit(code).is_none(),
            "source literal must not detect"
        );

        // Prose / docs describing the behavior.
        let docs = "When Claude Code hits your usage limit, it prints \"usage limit reached\" and \
                    waits until the limit resets at the top of the hour.";
        assert!(
            detect_usage_limit(docs).is_none(),
            "docs prose must not detect"
        );

        // An agent's own chat mentioning it while working on this task.
        let chat = "I'll add detection for the usage limit stall — the 'Stop and wait for limit \
                    to reset' option — and show a pause badge.";
        assert!(
            detect_usage_limit(chat).is_none(),
            "agent chat must not detect"
        );

        // A live, ready input box (no limit at all).
        assert!(detect_usage_limit(INPUT_BOX_SCREEN).is_none());
    }

    #[test]
    fn detect_usage_limit_ignores_a_worker_editing_the_modal_fixture() {
        // The hardest case: a worker is *editing* usage-limit code whose source
        // embeds the fully-rendered modal — menu cursor glyphs and all — as a
        // string literal (exactly what this test file does). The chrome anchor
        // alone would match it, but a real stall replaces claude's input box,
        // whereas an editing session still shows the live footer. So a pane that
        // has BOTH the modal text and a ready input box is working, not stalled.
        let editing = format!(
            "{USAGE_LIMIT_MODAL_SCREEN}\n\
             ────────────────────────────────────────\n\
             ❯ edit ready.rs\n\
             ────────────────────────────────────────\n\
               ⏵⏵ accept edits on (shift+tab to cycle) · ← for agents"
        );
        // Sanity: the fixture really does carry the menu chrome that would
        // otherwise trip the detector.
        assert!(editing.contains("❯ 1. Stop and wait for limit to reset"));
        assert!(
            detect_usage_limit(&editing).is_none(),
            "a live input footer means the pane is editing, not stalled"
        );
    }

    #[test]
    fn detect_usage_limit_ignores_stale_modal_pixels_above_live_busy_footer() {
        let resumed = format!("{SESSION_LIMIT_MODAL_SCREEN}\n\n· Working…\n  esc to interrupt");
        assert!(is_claude_busy(&resumed));
        assert!(
            detect_usage_limit(&resumed).is_none(),
            "a current busy footer means the old modal is no longer blocking"
        );
    }

    #[test]
    fn is_menu_option_line_requires_menu_chrome() {
        assert!(is_menu_option_line(
            " ❯ 1. Stop and wait for limit to reset"
        ));
        assert!(is_menu_option_line("   2. Upgrade your plan"));
        assert!(is_menu_option_line("10. tenth option"));
        // A bare mention with no menu framing is not a menu option.
        assert!(!is_menu_option_line(
            "DialogSignature::new(\"usage-limit\", \"Stop and wait for limit to reset\"),"
        ));
        assert!(!is_menu_option_line(
            "the option: Stop and wait for limit to reset"
        ));
        assert!(!is_menu_option_line("❯ Try \"edit <filepath>\""));
    }

    #[test]
    fn parse_usage_limit_reset_extracts_time_hint() {
        assert_eq!(
            parse_usage_limit_reset(
                "Claude usage limit reached. Your limit will reset at 3pm (America/New_York)."
            )
            .as_deref(),
            Some("3pm (America/New_York)")
        );
        assert_eq!(
            parse_usage_limit_reset("You've hit your usage limit. resets 10:30am\nmore text")
                .as_deref(),
            Some("10:30am")
        );
        assert_eq!(
            parse_usage_limit_reset("limit resets at 9:00").as_deref(),
            Some("9:00")
        );
        // No reset wording → nothing to capture.
        assert!(parse_usage_limit_reset("Stop and wait for limit to reset").is_none());
        // The bare modal footer has "reset" with nothing usable after it.
        assert!(parse_usage_limit_reset("please reset.").is_none());
    }

    // The session-limit variant of the same modal — different limit wording,
    // same menu chrome. Observed 2026-07-11 (alpha): the pane stalled on
    // "session limit" with an inline `resets <time> (<tz>)` clause.
    const SESSION_LIMIT_MODAL_SCREEN: &str = "\
⏱ You've hit your session limit · resets 7:20am (America/New_York)

 ❯ 1. Stop and wait for limit to reset
   2. Upgrade your plan";

    #[test]
    fn detect_usage_limit_matches_the_session_limit_wording() {
        let stall = detect_usage_limit(SESSION_LIMIT_MODAL_SCREEN).expect("modal must detect");
        assert_eq!(stall.reset.as_deref(), Some("7:20am (America/New_York)"));
    }

    #[test]
    fn detect_usage_limit_parses_only_the_bottom_most_structural_modal() {
        // A pane can retain the previous limit incident above the current
        // modal. The old implementation searched the whole capture and took
        // the earliest `reset(s)` clause, scheduling this pane for 3pm even
        // though the live modal says 7:20am.
        let screen = format!(
            "{USAGE_LIMIT_MODAL_SCREEN}\n\nLimit reset; work continued.\n\n{SESSION_LIMIT_MODAL_SCREEN}"
        );
        let stall = detect_usage_limit(&screen).expect("current modal must detect");
        assert_eq!(stall.reset.as_deref(), Some("7:20am (America/New_York)"));
    }

    // Recorded 2026-12-07 (shelbi/ws/bravo's final screen, Claude Code
    // v2.1.337): a worker that hit its weekly limit and chose to wait in
    // place. The input box is drawn; the stall lives in the footer under it.
    const WEEKLY_LIMIT_FOOTER_SCREEN: &str = "\
  The hub watches for this file and moves your task to the review column on its next poll.
  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits

∷ Usage limit reached · set to continue automatically at 11pm

────────────────────────────────────────────────────────────────────────
❯
────────────────────────────────────────────────────────────────────────
  ⚠ Usage limit reached · limit resets 11pm
    Continuing automatically at 11pm · Esc to cancel · /usage-credits to continue now
  Model: Opus 5.5 | Ctx: 0 | ⎇ jlong/codex-quiet-event-delivery | (+0,-0)     ✘ Auto-update failed · Run claude doctor
  ⏵⏵ auto mode on (shift+tab to cycle)";

    // Recorded 2026-12-07 (shelbi/ws/alpha's final screen): the same weekly
    // limit as Claude's current menu, which has no banner of its own. The
    // conversation's banner sits further up than a modal's height.
    const WEEKLY_LIMIT_MENU_SCREEN: &str = "\
  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits

∷ Usage limit reached · set to continue automatically at 11pm

❯ /rate-limit-options

❯ You are the `developer` agent for this Shelbi workspace. The instructions in the AGENT INSTRUCTIONS block below are
  authoritative: they define your role, the work required of you, and what counts as completion. Where the task and
  workflow context that follows the block appears to ask for a different role, a different scope, or a different bar
  for completion, these instructions win.

  ===== BEGIN AGENT INSTRUCTIONS =====

  ## Hub safety (every agent)

  You are running inside a live Shelbi hub: the daemon that hosts your own
  session also hosts every other agent's session and the user's sidebar. A
  … +348 lines

────────────────────────────────────────────────────────────────────────
  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically at 11pm
    3. Add funds to continue with usage credits
    4. Upgrade your plan

  Enter to confirm · Esc to cancel";

    /// The weekly limit's persistent footer reads as a stall Claude ends by
    /// itself, named and zoned from the banner the same incident printed.
    #[test]
    fn detect_usage_limit_reads_the_weekly_limit_footer() {
        assert!(is_input_ready(WEEKLY_LIMIT_FOOTER_SCREEN), "the box is drawn");
        let stall = detect_usage_limit(WEEKLY_LIMIT_FOOTER_SCREEN).expect("footer must detect");
        assert_eq!(stall.limit.as_deref(), Some("weekly"));
        assert_eq!(stall.reset.as_deref(), Some("11pm (America/New_York)"));
        assert!(stall.continues_automatically);
        assert_eq!(stall.banner, "⚠ Usage limit reached · limit resets 11pm");
    }

    /// Either footer row alone is enough, and only the `Continuing
    /// automatically` row says Claude will end the stall by itself.
    #[test]
    fn detect_usage_limit_reads_either_footer_row() {
        let without = |needle: &str| {
            WEEKLY_LIMIT_FOOTER_SCREEN
                .lines()
                .filter(|l| !l.contains(needle))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let notice_only = detect_usage_limit(&without("Continuing automatically")).expect("notice");
        assert!(!notice_only.continues_automatically);
        assert_eq!(notice_only.reset.as_deref(), Some("11pm (America/New_York)"));
        let continuing_only = detect_usage_limit(&without("⚠ Usage limit")).expect("continuing");
        assert!(continuing_only.continues_automatically);
        assert_eq!(continuing_only.limit.as_deref(), Some("weekly"));
    }

    /// The footer's bare time borrows a zone and a name only from the latest
    /// banner naming the same time; otherwise the bare time stands.
    #[test]
    fn detect_usage_limit_footer_borrows_no_zone_from_another_incident() {
        let older = WEEKLY_LIMIT_FOOTER_SCREEN.replace(
            "resets 11pm (America/New_York)",
            "resets 7:20am (America/New_York)",
        );
        let stall = detect_usage_limit(&older).expect("footer must detect");
        assert_eq!(stall.reset.as_deref(), Some("11pm"));
        assert_eq!(stall.limit, None);
        // No banner on screen at all (scrolled away).
        let scrolled: String = WEEKLY_LIMIT_FOOTER_SCREEN
            .lines()
            .filter(|l| !l.contains("You've hit"))
            .collect::<Vec<_>>()
            .join("\n");
        let stall = detect_usage_limit(&scrolled).expect("footer must detect");
        assert_eq!(stall.reset.as_deref(), Some("11pm"));
        assert_eq!(stall.limit, None);
    }

    /// Current Claude's limit menu: no banner of its own, paired by its other
    /// limit options; the reset is the menu's `continue automatically at`
    /// time, zoned from the incident's banner.
    #[test]
    fn detect_usage_limit_reads_the_current_limit_menu() {
        assert!(!is_input_ready(WEEKLY_LIMIT_MENU_SCREEN));
        let stall = detect_usage_limit(WEEKLY_LIMIT_MENU_SCREEN).expect("menu must detect");
        assert_eq!(stall.limit.as_deref(), Some("weekly"));
        assert_eq!(stall.reset.as_deref(), Some("11pm (America/New_York)"));
        assert!(!stall.continues_automatically, "the menu waits for a choice");
        assert_eq!(stall.banner, "2. Wait here, then continue automatically at 11pm");
        // With the banner just above (bravo's screen, no long prompt between)
        // it pairs the way the older modals do, with the same result.
        let close = "  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits

∷ Usage limit reached · set to continue automatically at 11pm

❯ /rate-limit-options

────────────────────────────────────────────────────────────────────────
  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically at 11pm
    3. Add funds to continue with usage credits
    4. Upgrade your plan

  Enter to confirm · Esc to cancel";
        let paired = detect_usage_limit(close).expect("menu must detect");
        assert!(paired.banner.contains("weekly limit"), "{close}");
        assert_eq!(paired.reset.as_deref(), Some("11pm (America/New_York)"));
        assert_eq!(paired.limit.as_deref(), Some("weekly"));
    }

    /// Recorded 2026-12-27 (shelbi/ws/alpha): a reset more than a day away
    /// carries its date in the banner and in the menu.
    #[test]
    fn detect_usage_limit_pairs_a_dated_menu_with_its_banner() {
        // `gap` separates them, as a long prompt does, so the menu is read
        // without a banner of its own and borrows the zone from the one above.
        let screen = |banner_date: &str, gap: &str| {
            format!(
                "  ⎿  You've hit your weekly limit · resets {banner_date} at 11pm (America/New_York) · out of usage credits
{gap}
❯ /rate-limit-options

────────────────────────────────────────────────────────────────────────
  What do you want to do?

  ❯ 1. Stop and wait for limit to reset
    2. Wait here, then continue automatically at Dec 28 at 11pm
    3. Add funds to continue with usage credits
    4. Upgrade your plan

  enter to confirm · esc to cancel"
            )
        };
        let far = "  prompt text\n".repeat(USAGE_LIMIT_MODAL_MAX_LINES);
        for gap in ["", far.as_str()] {
            let stall = detect_usage_limit(&screen("Dec 28", gap)).expect("menu must detect");
            assert_eq!(stall.reset.as_deref(), Some("Dec 28 at 11pm (America/New_York)"));
            assert_eq!(stall.limit.as_deref(), Some("weekly"));
        }
        // The same time on another date is an older incident's banner.
        let stall = detect_usage_limit(&screen("Dec 21", &far)).expect("menu must detect");
        assert_eq!(stall.reset.as_deref(), Some("Dec 28 at 11pm"));
        assert_eq!(stall.limit, None);
    }

    /// The weekly banner's one-line form ends its reset clause at the `·`.
    #[test]
    fn parse_usage_limit_reset_stops_at_the_banner_separator() {
        assert_eq!(
            parse_usage_limit_reset(
                "You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits"
            )
            .as_deref(),
            Some("11pm (America/New_York)")
        );
        assert_eq!(limit_banner_kind("  ⎿  You've hit your weekly limit · resets 11pm").as_deref(), Some("weekly"));
        assert_eq!(limit_banner_kind("⏱ You’ve hit your session limit").as_deref(), Some("session"));
        assert_eq!(limit_banner_kind("You've hit your usage limit.").as_deref(), Some("usage"));
        assert_eq!(limit_banner_kind("You've used 99% of your weekly limit · resets 11pm"), None);
        assert_eq!(limit_banner_kind("you've hit your stride with this limit of patience"), None);
    }

    /// After Claude continues, the old limit lines stay in the conversation
    /// above the box. Neither a resumed turn nor the prompt it leaves behind
    /// reads as a stall: only the live footer under the box counts.
    #[test]
    fn detect_usage_limit_ignores_a_resumed_panes_scrollback() {
        let conversation = "  ⎿  You've hit your weekly limit · resets 11pm (America/New_York) · out of usage credits\n\n\
∷ Usage limit reached · set to continue automatically at 11pm\n\n\
⏺ Continuing the task.\n";
        let rule = "─".repeat(72);
        let working = format!(
            "{conversation}\n✻ Crunching… (12s · ↓ 1.2k tokens)\n\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt"
        );
        assert!(detect_usage_limit(&working).is_none(), "a running turn is not stalled");
        let idle = format!("{conversation}\n{rule}\n❯ \n{rule}\n  ⏵⏵ auto mode on (shift+tab to cycle)");
        assert!(detect_usage_limit(&idle).is_none(), "a finished turn is not stalled");
        // The footer text quoted in conversation (a worker editing this very
        // fixture) is above the box, so it doesn't count either.
        let editing = format!("{WEEKLY_LIMIT_FOOTER_SCREEN}\n⏺ Update(ready.rs)\n{rule}\n❯ \n{rule}\n  ? for shortcuts");
        assert!(detect_usage_limit(&editing).is_none(), "fixture text above the box");
    }

    /// The near-limit warning a status line shows while work goes on, and a
    /// status line that merely contains the words mid-row, are not stalls.
    #[test]
    fn detect_usage_limit_ignores_near_limit_warnings_and_status_lines() {
        let rule = "─".repeat(72);
        // Recorded 2026-12-07 (spritemachine/ws/review), working.
        let warned = format!(
            "✽ Deliberating… (10s · ↓ 437 tokens)\n\n{rule}\n❯\n{rule}\n  Model: Opus 5.5 | Ctx: 86.1k | ⎇ (f5f7d36) | (+0,-0)                     You've used 99% of your weekly limit · resets 11pm (America/New_York)\n  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt"
        );
        assert!(detect_usage_limit(&warned).is_none());
        let idle_warned = warned.replace("✽ Deliberating… (10s · ↓ 437 tokens)", "⏺ Done.").replace(" · esc to interrupt", "");
        assert!(detect_usage_limit(&idle_warned).is_none());
        let status_line = format!(
            "⏺ Done.\n{rule}\n❯\n{rule}\n  ⎇ fix/usage limit reached · continuing automatically at noon\n  ? for shortcuts"
        );
        assert!(detect_usage_limit(&status_line).is_none(), "words mid-row don't count");
    }

    /// A tool approval, a question and the plain idle prompt keep their own
    /// readings: none is a limit, and the limit screens aren't read as an
    /// approval dialog either.
    #[test]
    fn limit_detection_leaves_approvals_questions_and_idle_alone() {
        let sigs = shelbi_core::default_dialog_signatures("claude");
        assert!(detect_usage_limit(TRUST_DIALOG_SCREEN).is_none());
        assert!(detect_usage_limit(INPUT_BOX_SCREEN).is_none());
        let approval = "⏺ Bash(cargo test)\n\n Do you want to proceed?\n ❯ 1. Yes\n   2. Yes, and don't ask again\n   3. No, and tell Claude what to do differently (esc)";
        assert!(detect_usage_limit(approval).is_none());
        let question = " ☐ Scope\n\nWhich crate should own it?\n\n❯ 1. shelbi-app\n  2. shelbi-orchestrator\n\nEnter to select · ↑/↓ to navigate · Esc to cancel";
        assert!(detect_usage_limit(question).is_none());
        assert!(detect_blocking_dialog(WEEKLY_LIMIT_FOOTER_SCREEN, &sigs).is_none());
    }

    #[test]
    fn detect_usage_limit_does_not_borrow_reset_from_an_earlier_modal() {
        let current_without_reset = "\
⏱ You've hit your session limit

 ❯ 1. Stop and wait for limit to reset
   2. Upgrade your plan

 unrelated build cache resets 9:45am (America/New_York)";
        let screen = format!("{USAGE_LIMIT_MODAL_SCREEN}\n\n{current_without_reset}");
        let stall = detect_usage_limit(&screen).expect("current modal must detect");
        assert_eq!(stall.reset, None);
        assert!(stall.banner.contains("session limit"));
    }

    #[test]
    fn parse_wall_time_accepts_clock_forms_and_rejects_ambiguity() {
        let t = |h, m| chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap();
        assert_eq!(parse_wall_time("7:20am (America/New_York)"), Some(t(7, 20)));
        assert_eq!(parse_wall_time("10:30pm"), Some(t(22, 30)));
        assert_eq!(parse_wall_time("3pm (America/New_York)"), Some(t(15, 0)));
        assert_eq!(
            parse_wall_time("7:20 PM (America/New_York)"),
            Some(t(19, 20)),
            "a separated meridiem must not be discarded"
        );
        assert_eq!(parse_wall_time("9:00"), Some(t(9, 0)));
        assert_eq!(parse_wall_time("12am"), Some(t(0, 0)));
        assert_eq!(parse_wall_time("12pm"), Some(t(12, 0)));
        // Ambiguous / not-a-time forms must not guess.
        assert_eq!(parse_wall_time("3"), None, "bare hour is ambiguous");
        assert_eq!(parse_wall_time("Jul 15 at 3am"), None, "date-first wording");
        assert_eq!(
            parse_wall_time("7:20am tomorrow (America/New_York)"),
            None,
            "date qualifiers are ambiguous"
        );
        assert_eq!(
            parse_wall_time("7:20am (America/New_York) on Jul 15"),
            None,
            "trailing wording after the timezone must not be ignored"
        );
        assert_eq!(parse_wall_time("19pm"), None, "out-of-range 12h hour");
        assert_eq!(parse_wall_time(""), None);
    }

    #[test]
    fn parse_reset_time_reads_a_date_only_in_the_banner_form() {
        let at = |date, h, m| {
            let time = chrono::NaiveTime::from_hms_opt(h, m, 0).unwrap();
            Some(ResetTime { date, time })
        };
        assert_eq!(parse_reset_time("Dec 28 at 11pm (America/New_York)"), at(Some((12, 28)), 23, 0));
        assert_eq!(parse_reset_time("Jan 3 at 7:30am"), at(Some((1, 3)), 7, 30));
        assert_eq!(parse_reset_time("7:20am (America/New_York)"), at(None, 7, 20));
        for hint in [
            "Dec 28 (America/New_York)",
            "Dec 28 11pm (America/New_York)",
            "Dec 28 at 11 (America/New_York)",
            "Dec 28 at 11pm sharp (America/New_York)",
            "Dec 28 at 11pm (America/New_York) or so",
            "Dec 28, 2026 at 11pm (America/New_York)",
            "Dec +28 at 11pm (America/New_York)",
            "28 Dec at 11pm (America/New_York)",
            "Mon 28 at 11pm (America/New_York)",
            "on Dec 28 at 11pm (America/New_York)",
            "Dec 28 at",
        ] {
            assert_eq!(parse_reset_time(hint), None, "{hint}");
        }
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_schedules_a_dated_reset_on_its_date() {
        use chrono::{TimeZone, Utc};
        let at = |y, mo, d, h, mi| Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap();
        let reset = |hint, reference| next_reset_instant(hint, reference, false);
        // The observed incident.
        let stalled_at = at(2026, 12, 27, 19, 17);
        assert_eq!(
            reset("Dec 28 at 11pm (America/New_York)", stalled_at),
            Some(at(2026, 12, 29, 4, 0)),
        );
        // No year on the banner: January from December is the next one.
        assert_eq!(
            reset("Jan 2 at 7:30am (America/New_York)", at(2026, 12, 30, 12, 0)),
            Some(at(2027, 1, 2, 12, 30)),
        );
        // The date is the zone's: 03:00 UTC on Dec 29 is still Dec 28 there.
        assert_eq!(
            reset("Dec 28 at 11pm (America/New_York)", at(2026, 12, 29, 3, 0)),
            Some(at(2026, 12, 29, 4, 0)),
        );
        // Already past on its own date: it stays there, due at once.
        assert_eq!(
            reset("Dec 28 at 9am (America/New_York)", stalled_at + chrono::Duration::days(1)),
            Some(at(2026, 12, 28, 14, 0)),
        );
        // A leap day exists only when the year it falls in has one.
        assert_eq!(
            reset("Feb 29 at 9am (America/New_York)", at(2028, 2, 25, 12, 0)),
            Some(at(2028, 2, 29, 14, 0)),
        );
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_refuses_an_uncertain_dated_reset() {
        use chrono::{TimeZone, Utc};
        let reference = Utc.with_ymd_and_hms(2027, 2, 24, 12, 0, 0).unwrap();
        for hint in [
            "Feb 30 at 9am (America/New_York)",
            "Feb 29 at 9am (America/New_York)",
            "Mar 0 at 9am (America/New_York)",
            "Feb 26 at 9am (ET)",
            "Feb 26 at 9am (Mars/Olympus_Mons)",
            "Feb 26 at 9am tomorrow (America/New_York)",
            // The clocks skip 02:30 on 2027-03-14.
            "Mar 14 at 2:30am (America/New_York)",
            // Days before the stall was seen, so not a reset a year from now.
            "Feb 21 at 9am (America/New_York)",
        ] {
            assert_eq!(next_reset_instant(hint, reference, true), None, "{hint}");
        }
        // Without a zone, the same local and remote rules as a bare time.
        assert_eq!(next_reset_instant("Feb 26 at 9am", reference, false), None);
        assert!(next_reset_instant("Feb 26 at 9am", reference, true).is_some());
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_schedules_the_occurrence_after_the_stall_reference() {
        use chrono::{TimeZone, Utc};
        // 02:28 UTC on 2026-07-11 == 22:28 EDT on 2026-07-10. The observed
        // incident: reset "2:20am (America/New_York)" == 06:20 UTC, later
        // today — the very stall this feature exists for.
        let stalled_at = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        assert_eq!(
            next_reset_instant("2:20am (America/New_York)", stalled_at, false),
            Some(Utc.with_ymd_and_hms(2026, 7, 11, 6, 20, 0).unwrap()),
        );
        // 8pm EDT was before the first observation, so this banner denotes
        // the following day's occurrence.
        assert_eq!(
            next_reset_instant("8pm (America/New_York)", stalled_at, false),
            Some(Utc.with_ymd_and_hms(2026, 7, 12, 0, 0, 0).unwrap()),
        );
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_restart_recovery_uses_the_original_stall_reference() {
        use chrono::{TimeZone, Utc};
        let stalled_at = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        let restarted_at = Utc.with_ymd_and_hms(2026, 7, 11, 10, 30, 0).unwrap();

        // Rebuilding more than four hours after reset still reconstructs the
        // original 06:20 due time. The caller sees it is before `restarted_at`
        // and attempts immediately instead of deferring until tomorrow.
        let reset = next_reset_instant("2:20am (America/New_York)", stalled_at, false)
            .expect("explicit-zone reset must parse");
        assert_eq!(reset, Utc.with_ymd_and_hms(2026, 7, 11, 6, 20, 0).unwrap());
        assert!(reset < restarted_at);
    }

    #[test]
    fn next_reset_instant_applies_explicit_local_implied_policy() {
        use chrono::{TimeZone, Utc};
        let reference = Utc.with_ymd_and_hms(2026, 7, 11, 2, 28, 0).unwrap();
        // Parens naming a zone we can't resolve: reinterpreting the time in
        // the hub's zone could resume mid-window — refuse instead.
        assert_eq!(next_reset_instant("7:20am (ET)", reference, true), None);
        // Unparseable time with a good zone: same refusal.
        assert_eq!(
            next_reset_instant("soon (America/New_York)", reference, true),
            None
        );
        // A local pane may explicitly opt into the hub's local timezone.
        let local = next_reset_instant("7:20am", reference, true)
            .expect("local-implied time must parse when allowed");
        assert!(
            local > reference && local <= reference + chrono::Duration::hours(25),
            "local occurrence: {local}"
        );
        // A remote pane must refuse the same zone-less hint: the remote and
        // hub timezones are not assumed to match.
        assert_eq!(next_reset_instant("7:20am", reference, false), None);
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_reads_named_zones_from_the_system() {
        use chrono::{TimeZone, Utc};
        let at = |y, mo, d, h, mi| Utc.with_ymd_and_hms(y, mo, d, h, mi, 0).unwrap();
        // Los Angeles: PST in January, PDT in July.
        assert_eq!(
            next_reset_instant(
                "7:20am (America/Los_Angeles)",
                at(2026, 1, 10, 12, 0),
                false
            ),
            Some(at(2026, 1, 10, 15, 20)),
        );
        assert_eq!(
            next_reset_instant(
                "7:20am (America/Los_Angeles)",
                at(2026, 7, 10, 12, 0),
                false
            ),
            Some(at(2026, 7, 10, 14, 20)),
        );
        // London: GMT in January, BST in July.
        assert_eq!(
            next_reset_instant("9pm (Europe/London)", at(2026, 1, 10, 12, 0), false),
            Some(at(2026, 1, 10, 21, 0)),
        );
        assert_eq!(
            next_reset_instant("9pm (Europe/London)", at(2026, 7, 10, 12, 0), false),
            Some(at(2026, 7, 10, 20, 0)),
        );
        // Tokyo: the local date is already the next day at 20:00 UTC.
        assert_eq!(
            next_reset_instant("8am (Asia/Tokyo)", at(2026, 7, 10, 20, 0), false),
            Some(at(2026, 7, 10, 23, 0)),
        );
        // Unknown zones and path-shaped names are unrecognized, never guessed.
        for hint in [
            "7:20am (Mars/Olympus_Mons)",
            "7:20am (../../etc/passwd)",
            "7:20am (/usr/share/zoneinfo/UTC)",
            "7:20am (America)",
        ] {
            assert_eq!(next_reset_instant(hint, at(2026, 7, 10, 12, 0), true), None, "{hint}");
        }
    }

    // Reads the system tz database (/usr/share/zoneinfo), which Windows lacks.
    #[cfg(unix)]
    #[test]
    fn next_reset_instant_chooses_the_later_fall_back_occurrence() {
        use chrono::{TimeZone, Utc};
        // America/New_York repeats 01:30 on 2026-11-01: 05:30 UTC (EDT), then
        // 06:30 UTC (EST). Safe scheduling takes the later occurrence so it
        // can never resume an hour before the intended reset.
        let reference = Utc.with_ymd_and_hms(2026, 11, 1, 4, 0, 0).unwrap();
        assert_eq!(
            next_reset_instant("1:30am (America/New_York)", reference, false),
            Some(Utc.with_ymd_and_hms(2026, 11, 1, 6, 30, 0).unwrap()),
        );
    }

    #[test]
    fn next_reset_instant_rejects_a_nonexistent_spring_forward_time() {
        use chrono::{TimeZone, Utc};
        // 02:30 never occurs in America/New_York on 2026-03-08. Shifting it
        // to an invented 03:30 reset would be a wrong-time auto-resume.
        let reference = Utc.with_ymd_and_hms(2026, 3, 8, 5, 0, 0).unwrap();
        assert_eq!(
            next_reset_instant("2:30am (America/New_York)", reference, false),
            None,
        );
    }

    #[test]
    fn detect_blocking_dialog_honors_custom_signature() {
        // The "extensible via config" path: a project-defined signature is
        // matched just like the built-ins.
        let sigs = vec![shelbi_core::DialogSignature::new(
            "codex-approve",
            "Approve this edit?",
        )];
        assert_eq!(
            detect_blocking_dialog("codex › Approve this edit? (y/n)", &sigs).as_deref(),
            Some("codex-approve")
        );
        assert!(detect_blocking_dialog("nothing to see here", &sigs).is_none());
    }

    // ---- folder-trust prompt: cursor-aware accept --------------------------

    /// Claude Code 2.1.286's trust prompt, as captured on mac2 (2026-12-14):
    /// unnumbered options, cursor on "No, exit".
    const TRUST_DIALOG_SCREEN_NO_DEFAULT: &str = "\
 Accessing workspace:
 /Users/jlong/Workspaces/32pixels/CrownAndKeep/.shelbi/wt/herald
 Quick safety check: Is this a project you created or one you trust? (Like your own code, a well-known open source project, or work from your team). If not, take a moment to review what's in this folder first.
 Claude Code'll be able to read, edit, and execute files here.
 Security guide
 ❯ No, exit
   Yes, I trust this folder
 Enter to confirm · Esc to cancel";

    #[test]
    fn new_trust_prompt_is_detected() {
        assert!(is_trust_dialog(TRUST_DIALOG_SCREEN_NO_DEFAULT));
        assert!(!is_input_ready(TRUST_DIALOG_SCREEN_NO_DEFAULT));
    }

    #[test]
    fn trust_cursor_reads_every_layout() {
        assert_eq!(trust_dialog_cursor(TRUST_DIALOG_SCREEN), TrustCursor::OnYes);
        assert_eq!(
            trust_dialog_cursor(
                "Do you trust the files in this folder?\n❯ 1. Yes, proceed\n  2. No, exit"
            ),
            TrustCursor::OnYes
        );
        assert_eq!(
            trust_dialog_cursor(TRUST_DIALOG_SCREEN_NO_DEFAULT),
            TrustCursor::OnNo { yes_below: true }
        );
        assert_eq!(
            trust_dialog_cursor(" ❯ 1. No, exit\n   2. Yes, I trust this folder"),
            TrustCursor::OnNo { yes_below: true }
        );
        assert_eq!(
            trust_dialog_cursor("   Yes, I trust this folder\n ❯ No, exit"),
            TrustCursor::OnNo { yes_below: false }
        );
        assert_eq!(
            trust_dialog_cursor("   No, exit\n ❯ Yes, I trust this folder"),
            TrustCursor::OnYes
        );
    }

    #[test]
    fn trust_cursor_is_unreadable_unless_certain() {
        for screen in [
            // No cursor drawn (a capture mid-repaint).
            " Do you trust the files in this folder?\n   No, exit\n   Yes, I trust this folder",
            // The accept option missing.
            " trust this folder?\n ❯ No, exit",
            // The decline option missing.
            " ❯ Yes, I trust this folder",
            // Two cursors.
            " ❯ No, exit\n ❯ Yes, I trust this folder",
            // The cursor on a third option.
            " ❯ Review the folder first\n   No, exit\n   Yes, I trust this folder",
            // Two accept options.
            " ❯ Yes, I trust this folder\n   Yes, always\n   No, exit",
        ] {
            assert_eq!(
                trust_dialog_cursor(screen),
                TrustCursor::Unreadable,
                "{screen}"
            );
        }
    }

    /// A trust prompt in a fake pane: keys arrive after `lag` captures, the
    /// arrows move the cursor (clamped, or not at all when `arrows_work` is
    /// off), and Enter ends the prompt on whichever option the cursor is on.
    pub(crate) struct FakeTrustPane {
        /// `(label, is_yes)` per option, top to bottom.
        options: Vec<(&'static str, bool)>,
        cursor: Cell<usize>,
        lag: u32,
        arrows_work: bool,
        in_flight: std::cell::RefCell<Vec<(u32, Key)>>,
        pub(crate) keys: std::cell::RefCell<Vec<Key>>,
        /// `Some(true)` once trust was accepted, `Some(false)` once declined.
        pub(crate) answered: Cell<Option<bool>>,
        /// What the pane shows after trust is accepted.
        after_accept: &'static str,
    }

    impl FakeTrustPane {
        /// Claude Code 2.1.286: unnumbered, cursor on "No, exit".
        pub(crate) fn new_layout(after_accept: &'static str) -> Self {
            Self::with(
                vec![("No, exit", false), ("Yes, I trust this folder", true)],
                0,
                after_accept,
            )
        }

        /// The older numbered layout, cursor on "Yes".
        pub(crate) fn old_layout(after_accept: &'static str) -> Self {
            Self::with(
                vec![
                    ("1. Yes, I trust this folder", true),
                    ("2. No, exit", false),
                ],
                0,
                after_accept,
            )
        }

        fn with(
            options: Vec<(&'static str, bool)>,
            cursor: usize,
            after_accept: &'static str,
        ) -> Self {
            FakeTrustPane {
                options,
                cursor: Cell::new(cursor),
                lag: 0,
                arrows_work: true,
                in_flight: Default::default(),
                keys: Default::default(),
                answered: Cell::new(None),
                after_accept,
            }
        }

        pub(crate) fn lagging(mut self, captures: u32) -> Self {
            self.lag = captures;
            self
        }

        fn dead_arrows(mut self) -> Self {
            self.arrows_work = false;
            self
        }

        pub(crate) fn press(&self, key: Key) -> Result<()> {
            self.keys.borrow_mut().push(key);
            self.in_flight.borrow_mut().push((self.lag, key));
            Ok(())
        }

        /// One capture: deliver the keys that are due, in order, then draw.
        pub(crate) fn screen(&self) -> String {
            let due: Vec<Key> = {
                let mut in_flight = self.in_flight.borrow_mut();
                for (wait, _) in in_flight.iter_mut() {
                    *wait = wait.saturating_sub(1);
                }
                // Keys land in send order: stop at the first still in flight.
                let ready = in_flight.iter().take_while(|(wait, _)| *wait == 0).count();
                in_flight.drain(..ready).map(|(_, k)| k).collect()
            };
            for key in due {
                if self.answered.get().is_some() {
                    break;
                }
                let at = self.cursor.get();
                match key {
                    Key::Down if self.arrows_work => {
                        self.cursor.set((at + 1).min(self.options.len() - 1))
                    }
                    Key::Up if self.arrows_work => self.cursor.set(at.saturating_sub(1)),
                    Key::Up | Key::Down => {}
                    Key::Enter => self.answered.set(Some(self.options[at].1)),
                    // The answerer only moves and confirms.
                    _ => {}
                }
            }
            match self.answered.get() {
                Some(true) => self.after_accept.to_string(),
                Some(false) => "$ ".to_string(),
                None => {
                    let mut out = String::from(
                        " Accessing workspace:\n /work/app/.shelbi/wt/herald\n \
                         Quick safety check: Is this a project you created or one you trust?\n \
                         Security guide\n",
                    );
                    for (row, (label, _)) in self.options.iter().enumerate() {
                        let mark = if row == self.cursor.get() { "❯" } else { " " };
                        out.push_str(&format!(" {mark} {label}\n"));
                    }
                    out.push_str(" Enter to confirm · Esc to cancel");
                    out
                }
            }
        }
    }

    fn wait_on(pane: &FakeTrustPane, timeout: std::time::Duration) -> bool {
        wait_for_ready_with(
            timeout,
            std::time::Duration::from_millis(1),
            || pane.screen(),
            || true,
            |key| pane.press(key),
        )
        .unwrap()
    }

    #[test]
    fn wait_for_ready_moves_off_no_before_accepting_the_new_trust_prompt() {
        let pane = FakeTrustPane::new_layout(INPUT_BOX_SCREEN);
        assert!(wait_on(&pane, crate::TEST_WAIT));
        assert_eq!(pane.answered.get(), Some(true), "Claude never exits");
        assert_eq!(*pane.keys.borrow(), vec![Key::Down, Key::Enter]);
    }

    #[test]
    fn wait_for_ready_accepts_the_old_trust_prompt_with_one_enter() {
        let pane = FakeTrustPane::old_layout(INPUT_BOX_SCREEN);
        assert!(wait_on(&pane, crate::TEST_WAIT));
        assert_eq!(pane.answered.get(), Some(true));
        assert_eq!(*pane.keys.borrow(), vec![Key::Enter]);
    }

    #[test]
    fn wait_for_ready_moves_up_when_yes_is_above_the_cursor() {
        let pane = FakeTrustPane::with(
            vec![("Yes, I trust this folder", true), ("No, exit", false)],
            1,
            INPUT_BOX_SCREEN,
        );
        assert!(wait_on(&pane, crate::TEST_WAIT));
        assert_eq!(pane.answered.get(), Some(true));
        assert_eq!(*pane.keys.borrow(), vec![Key::Up, Key::Enter]);
    }

    #[test]
    fn a_slow_pane_gets_one_arrow_and_enter_only_after_the_cursor_shows_on_yes() {
        // Keys land five captures after they're sent: the screen keeps showing
        // the cursor on "No" meanwhile, which must not draw a second arrow (it
        // would land after the first and could carry the cursor back) nor an
        // Enter.
        let pane = FakeTrustPane::new_layout(INPUT_BOX_SCREEN).lagging(5);
        assert!(wait_on(&pane, crate::TEST_WAIT));
        assert_eq!(pane.answered.get(), Some(true));
        assert_eq!(*pane.keys.borrow(), vec![Key::Down, Key::Enter]);
    }

    #[test]
    fn an_arrow_that_does_not_move_the_cursor_leaves_the_prompt_blocking() {
        let pane = FakeTrustPane::new_layout(INPUT_BOX_SCREEN).dead_arrows();
        assert!(
            !wait_on(&pane, std::time::Duration::from_millis(50)),
            "times out; the poller reports dialog:trust"
        );
        assert_eq!(pane.answered.get(), None, "never Enter on No");
        assert_eq!(*pane.keys.borrow(), vec![Key::Down]);
    }

    #[test]
    fn an_unreadable_trust_prompt_gets_no_keys() {
        let screen = " Quick safety check: do you trust this folder?\n   No, exit\n   Yes, I trust this folder";
        let keys = std::cell::RefCell::new(Vec::new());
        let ready = wait_for_ready_with(
            std::time::Duration::from_millis(30),
            std::time::Duration::from_millis(1),
            || screen.to_string(),
            || true,
            |key| {
                keys.borrow_mut().push(key);
                Ok(())
            },
        )
        .unwrap();
        assert!(!ready);
        assert!(keys.borrow().is_empty());
    }

    #[test]
    fn trust_text_on_a_live_session_is_not_the_prompt() {
        // A worker whose task body quotes the prompt: the options are on screen
        // but so is the live input box, so nothing may be sent.
        let screen = format!("{TRUST_DIALOG_SCREEN_NO_DEFAULT}\n{INPUT_BOX_SCREEN}");
        let mut answerer = TrustAnswerer::default();
        assert_eq!(answerer.step(&screen), None);
        let busy = format!("{TRUST_DIALOG_SCREEN_NO_DEFAULT}\n  esc to interrupt");
        assert_eq!(answerer.step(&busy), None);
    }

    #[test]
    fn the_trust_answerer_enters_once() {
        let mut answerer = TrustAnswerer::default();
        assert_eq!(answerer.step(TRUST_DIALOG_SCREEN), Some(Key::Enter));
        assert_eq!(
            answerer.step(TRUST_DIALOG_SCREEN),
            None,
            "a lagging capture is not re-answered"
        );
    }
}
