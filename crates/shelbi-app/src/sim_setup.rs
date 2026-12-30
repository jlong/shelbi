//! Setting simulators up (`sim-setup`): the setup the desktop app shows the
//! first time someone opens or starts a simulator, the Simulators group of
//! Settings ▸ General, and `shelbi sim setup` in a terminal. All three show what
//! is here in the same lines and ask the same question.
//!
//! ```text
//!  Set Up Simulators
//!
//!   ✓ Xcode 27.2
//!   ✓ iOS 27.2, iOS 26.3
//!   ! idb_companion is needed for iOS   [ Install ]
//!   – Android tools not found           [ How to install ]
//!
//!   How many may run at once on this Mac?
//!   [ 1 ] [ 2 ] [ 3 ] [ 4 ]
//!   Each one uses 3 to 5 GB of memory, and this Mac has 16 GB.
//!
//!                          [ Cancel ]  [ Continue ]
//! ```
//!
//! [`SimSetup`] is the state: what was found ([`SimSetupFacts`], looked for off
//! the UI thread by `shelbi_orchestrator::sim_setup::gather`), the number
//! chosen, and an install of `idb_companion` under way. A client draws its
//! [`lines`](SimSetup::lines) and buttons and does what a press returns
//! ([`Effect`]). The number starts at the one already set, or else at
//! [`suggested_limit`]: 1 on a machine with 16 GB or less, 2 above.
//!
//! Setup is done once a number is chosen: `simulators: limit:` is set. Until
//! then a client shows the setup before a simulator starts, and never after,
//! unless someone opens it from Settings.

use std::path::{Path, PathBuf};

use shelbi_state::simulators::{
    gigabytes, suggested_limit, SimSetupFacts, SupportLevel, COMPANION_DOWNLOAD_MB, COMPANION_VERSION, LIMITS,
};

/// The setup's title, and the button that opens it again from Settings.
pub const TITLE: &str = "Set Up Simulators";
pub const OPEN_AGAIN: &str = "Set Up Simulators…";
pub const CANCEL: &str = "Cancel";
pub const CONTINUE: &str = "Continue";
/// While the tools are asked, which can take seconds.
pub const LOOKING: &str = "Looking for Xcode and Android tools…";
pub const INSTALL: &str = "Install";
pub const TRY_AGAIN: &str = "Try Again";
pub const REMOVE: &str = "Remove";
pub const HOW_TO_INSTALL: &str = "How to install";

/// Settings ▸ General's group.
pub const GROUP_TITLE: &str = "Simulators";
pub const LIMIT_LABEL: &str = "How many may run at once";
pub const NOT_SET_UP: &str = "Not set up yet. Choose a number, or set them up to see what was found.";
pub const SET_UP_LABEL: &str = "Setup";
pub const SET_UP_HELP: &str = "Shows what is installed and asks how many may run at once.";
pub const APPLIES: &str = "A change applies to the next simulator that starts.";
pub const SCOPE_NOTE: &str = if cfg!(target_os = "macos") {
    "These settings apply to every project on this Mac."
} else {
    "These settings apply to every project on this computer."
};

const XCODE_URL: &str = "https://apps.apple.com/app/xcode/id497799835";
/// Android Studio installs all of them, and asks about their licenses itself.
const ANDROID_URL: &str = "https://developer.android.com/studio";
const IOS_URL: &str =
    "https://developer.apple.com/documentation/xcode/downloading-and-installing-additional-xcode-components";

/// The question.
pub fn question() -> &'static str {
    if cfg!(target_os = "macos") {
        "How many may run at once on this Mac?"
    } else {
        "How many may run at once on this computer?"
    }
}

/// The line under the choices: what each costs, and what this machine has.
pub fn memory_note(memory: Option<u64>) -> String {
    let machine = if cfg!(target_os = "macos") { "this Mac" } else { "this computer" };
    match memory {
        Some(bytes) => format!("Each one uses 3 to 5 GB of memory, and {machine} has {}.", gigabytes(bytes)),
        None => "Each one uses 3 to 5 GB of memory.".into(),
    }
}

/// How a line is marked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// ✓ It is here.
    Found,
    /// – It isn't, and nothing needs it yet.
    Missing,
    /// ! Something needs doing.
    Needed,
    /// It is under way (a spinner).
    Busy,
}

impl Mark {
    /// The mark in a terminal.
    pub fn glyph(self) -> &'static str {
        match self {
            Mark::Found => "✓",
            Mark::Missing => "–",
            Mark::Needed => "!",
            Mark::Busy => "…",
        }
    }
}

/// What a line's button does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineAction {
    /// Open a page that says how to install something.
    Link { label: &'static str, url: &'static str },
    /// Download and install `idb_companion`, after a click.
    Install,
    /// Remove the `idb_companion` Shelbi installed (Settings only).
    Remove,
}

impl LineAction {
    pub fn label(&self) -> &'static str {
        match self {
            LineAction::Link { label, .. } => label,
            LineAction::Install => INSTALL,
            LineAction::Remove => REMOVE,
        }
    }
}

/// One line of what was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    /// Stable for a test or a selector: `xcode`, `ios`, `companion`,
    /// `android`, `tools`.
    pub id: &'static str,
    pub mark: Mark,
    pub text: String,
    /// A quieter line under it.
    pub detail: Option<String>,
    pub action: Option<LineAction>,
}

impl Line {
    fn new(id: &'static str, mark: Mark, text: impl Into<String>) -> Line {
        Line { id, mark, text: text.into(), detail: None, action: None }
    }

    fn detail(mut self, detail: impl Into<String>) -> Line {
        self.detail = Some(detail.into());
        self
    }

    fn action(mut self, action: LineAction) -> Line {
        self.action = Some(action);
        self
    }
}

/// How far an install of `idb_companion` is.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Install {
    #[default]
    Idle,
    Downloading,
    Checking,
    Unpacking,
    /// Why it didn't install.
    Failed(String),
}

impl Install {
    pub fn running(&self) -> bool {
        matches!(self, Install::Downloading | Install::Checking | Install::Unpacking)
    }
}

/// What a client does after a press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Nothing more than drawing it again.
    None,
    /// Start installing `idb_companion` off the UI thread, then report each
    /// step and the end ([`SimSetup::install_step`], [`SimSetup::installed`]).
    Install,
    /// Remove it, then look again.
    Remove,
    Open(&'static str),
    /// Save this limit, then close: setup is done.
    Save(u32),
    /// Close without saving anything.
    Close,
}

/// What can be pressed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Press {
    /// A line's button, by its id.
    Line(&'static str),
    Limit(u32),
    Cancel,
    Continue,
}

/// Where the keys are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Focus {
    Line(&'static str),
    Limit,
    Cancel,
    Continue,
}

/// A key the setup takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Tab,
    BackTab,
    Left,
    Right,
    /// Return, or Space on a button.
    Press,
    Esc,
    /// A digit: that number.
    Digit(u32),
}

/// The setup's state.
#[derive(Debug, Clone)]
pub struct SimSetup {
    facts: Option<SimSetupFacts>,
    limit: u32,
    /// The user picked a number, which a late look doesn't change.
    picked: bool,
    install: Install,
    focus: Focus,
}

impl Default for SimSetup {
    fn default() -> Self {
        SimSetup::new()
    }
}

impl SimSetup {
    /// A setup still looking.
    pub fn new() -> SimSetup {
        SimSetup { facts: None, limit: suggested_limit(None), picked: false, install: Install::Idle, focus: Focus::Continue }
    }

    /// What a look found. The number becomes the one set, or the suggestion,
    /// unless the user has already picked one.
    pub fn load(&mut self, facts: SimSetupFacts) {
        if !self.picked {
            self.limit = facts.limit.unwrap_or_else(|| suggested_limit(facts.memory));
        }
        self.facts = Some(facts);
    }

    pub fn facts(&self) -> Option<&SimSetupFacts> {
        self.facts.as_ref()
    }

    pub fn looking(&self) -> bool {
        self.facts.is_none()
    }

    /// The number chosen.
    pub fn limit(&self) -> u32 {
        self.limit
    }

    pub fn install(&self) -> &Install {
        &self.install
    }

    pub fn focus(&self) -> &Focus {
        &self.focus
    }

    /// Whether Continue can be pressed: everything is looked at, and no
    /// install is under way.
    pub fn can_continue(&self) -> bool {
        self.facts.is_some() && !self.install.running()
    }

    /// The line under the choices.
    pub fn memory_note(&self) -> String {
        memory_note(self.facts.as_ref().and_then(|f| f.memory))
    }

    /// What was found, one line each.
    pub fn lines(&self, home: Option<&Path>) -> Vec<Line> {
        match &self.facts {
            Some(facts) => lines(facts, &self.install, home, false),
            None => Vec::new(),
        }
    }

    /// An install has started, or reached `step`.
    pub fn install_step(&mut self, step: Install) {
        self.install = step;
    }

    /// The install ended. On success the client looks again ([`Self::load`]).
    pub fn installed(&mut self, result: Result<PathBuf, String>) {
        self.install = match result {
            Ok(_) => Install::Idle,
            Err(e) => Install::Failed(e),
        };
    }

    pub fn press(&mut self, press: Press, home: Option<&Path>) -> Effect {
        match press {
            Press::Limit(n) if LIMITS.contains(&n) => {
                self.limit = n;
                self.picked = true;
                self.focus = Focus::Limit;
                Effect::None
            }
            Press::Limit(_) => Effect::None,
            Press::Cancel => Effect::Close,
            Press::Continue if self.can_continue() => Effect::Save(self.limit),
            Press::Continue => Effect::None,
            Press::Line(id) => {
                let action = self.lines(home).into_iter().find(|l| l.id == id).and_then(|l| l.action);
                match action {
                    Some(LineAction::Link { url, .. }) => Effect::Open(url),
                    Some(LineAction::Install) if !self.install.running() => {
                        self.install = Install::Downloading;
                        Effect::Install
                    }
                    Some(LineAction::Remove) => Effect::Remove,
                    _ => Effect::None,
                }
            }
        }
    }

    /// The places the keys move through, in order.
    fn stops(&self, home: Option<&Path>) -> Vec<Focus> {
        let mut stops: Vec<Focus> =
            self.lines(home).into_iter().filter(|l| l.action.is_some()).map(|l| Focus::Line(l.id)).collect();
        stops.extend([Focus::Limit, Focus::Cancel]);
        if self.can_continue() {
            stops.push(Focus::Continue);
        }
        stops
    }

    pub fn key(&mut self, key: Key, home: Option<&Path>) -> Effect {
        match key {
            Key::Esc => Effect::Close,
            Key::Digit(n) => self.press(Press::Limit(n), home),
            Key::Tab | Key::BackTab => {
                let stops = self.stops(home);
                let at = stops.iter().position(|s| *s == self.focus).unwrap_or(stops.len() - 1);
                let next = if key == Key::Tab { (at + 1) % stops.len() } else { (at + stops.len() - 1) % stops.len() };
                self.focus = stops[next].clone();
                Effect::None
            }
            Key::Left | Key::Right if self.focus == Focus::Limit => {
                let at = LIMITS.iter().position(|n| *n == self.limit).unwrap_or(0);
                let next = if key == Key::Right { (at + 1).min(LIMITS.len() - 1) } else { at.saturating_sub(1) };
                self.press(Press::Limit(LIMITS[next]), home)
            }
            Key::Left | Key::Right => Effect::None,
            Key::Press => match self.focus.clone() {
                Focus::Line(id) => self.press(Press::Line(id), home),
                Focus::Cancel => self.press(Press::Cancel, home),
                Focus::Limit | Focus::Continue => self.press(Press::Continue, home),
            },
        }
    }
}

/// The lines for `facts`. `settings` adds Remove to a companion Shelbi
/// installed, and leaves out what only the setup says.
pub fn lines(facts: &SimSetupFacts, install: &Install, home: Option<&Path>, settings: bool) -> Vec<Line> {
    let mut lines = Vec::new();
    if let Some(problem) = &facts.problem {
        lines.push(Line::new("tools", Mark::Missing, "Simulators can't be listed here").detail(sentence(problem)));
    }
    let ios = facts.ios.as_ref();
    match ios {
        Some(ios) if ios.level == SupportLevel::None => {
            let line = if cfg!(target_os = "macos") {
                Line::new("xcode", Mark::Missing, "Xcode not found")
                    .action(LineAction::Link { label: HOW_TO_INSTALL, url: XCODE_URL })
            } else {
                Line::new("xcode", Mark::Missing, "iOS simulators run only on a Mac")
            };
            lines.push(line);
        }
        Some(ios) if !settings => {
            lines.push(Line::new("xcode", Mark::Found, ios.tools.clone().unwrap_or_else(|| "Xcode".into())));
            lines.push(if facts.ios_systems.is_empty() {
                Line::new("ios", Mark::Missing, "No iOS simulators installed")
                    .action(LineAction::Link { label: HOW_TO_INSTALL, url: IOS_URL })
            } else {
                Line::new("ios", Mark::Found, facts.ios_systems.join(", "))
            });
        }
        _ => {}
    }
    if let Some(line) = ios.and_then(|ios| companion_line(facts, ios, install, home, settings)) {
        lines.push(line);
    }
    // Not in Settings, where someone who builds only for iOS would see it
    // missing for good.
    if let Some(android) = facts.android.as_ref().filter(|_| !settings) {
        lines.push(android_line(android, &facts.android_systems));
    }
    lines
}

/// The line of Android's tools: all of them, since one installer has them all.
fn android_line(android: &shelbi_state::simulators::SimSupport, systems: &[String]) -> Line {
    let why = android.why.as_deref().unwrap_or_default();
    if android.level != SupportLevel::None {
        let found = android.tools.as_deref().unwrap_or("Android emulator");
        return Line::new("android", Mark::Found, found).detail(systems.join(", "));
    }
    // A machine that can't run them has nothing to install.
    let link = LineAction::Link { label: HOW_TO_INSTALL, url: ANDROID_URL };
    match (android.wants_tools, android.tools.is_some()) {
        (false, _) => Line::new("android", Mark::Missing, "Android emulators can't run here").detail(sentence(why)),
        (true, false) => Line::new("android", Mark::Missing, "Android tools not found").detail(sentence(why)).action(link),
        (true, true) => {
            Line::new("android", Mark::Missing, "Android tools aren't complete").detail(sentence(why)).action(link)
        }
    }
}

/// The `idb_companion` line, where iOS simulators run.
fn companion_line(
    facts: &SimSetupFacts,
    ios: &shelbi_state::simulators::SimSupport,
    install: &Install,
    home: Option<&Path>,
    settings: bool,
) -> Option<Line> {
    if ios.level == SupportLevel::None {
        return None;
    }
    let busy = |text: &str| Some(Line::new("companion", Mark::Busy, text));
    match install {
        Install::Downloading => return busy("Downloading idb_companion…"),
        Install::Checking => return busy("Checking the download…"),
        Install::Unpacking => return busy("Unpacking idb_companion…"),
        Install::Failed(why) => {
            let line = Line::new("companion", Mark::Needed, "Couldn't install idb_companion")
                .detail(sentence(why))
                .action(LineAction::Install);
            return Some(line);
        }
        Install::Idle => {}
    }
    if ios.level == SupportLevel::Live {
        let (text, detail) = match &facts.companion {
            Some(path) if facts.companion_is_shelbis => {
                (format!("idb_companion {COMPANION_VERSION}"), tilde(path.parent().unwrap_or(path), home))
            }
            Some(path) => ("idb_companion".to_string(), tilde(path, home)),
            None => ("idb_companion".to_string(), "Live video and touch for iOS".to_string()),
        };
        let line = Line::new("companion", Mark::Found, text).detail(detail);
        return Some(if settings && facts.companion_is_shelbis { line.action(LineAction::Remove) } else { line });
    }
    if ios.wants_companion {
        let to = facts.companion_install_dir.as_deref().map(|d| tilde(d, home)).unwrap_or_else(|| "Shelbi's folder".into());
        let detail = format!(
            "For live video and touch. Downloads version {} ({} MB) from GitHub into {to}. You can remove it in Settings.",
            COMPANION_VERSION, COMPANION_DOWNLOAD_MB
        );
        let line = Line::new("companion", Mark::Needed, "idb_companion is needed for iOS").detail(detail);
        return Some(line.action(LineAction::Install));
    }
    // This Mac or its Xcode can't run it: say so, and what still works.
    let why = ios.why.clone().unwrap_or_default();
    let detail = if why.contains("screenshot") { why } else { format!("{why} Screenshots still work.").trim().to_string() };
    Some(Line::new("companion", Mark::Missing, "Live video and touch aren't supported here").detail(detail))
}

/// `path` with the home folder as `~`.
pub fn tilde(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

/// `text` starting with a capital and ending with a stop.
fn sentence(text: &str) -> String {
    let text = text.trim();
    let mut chars = text.chars();
    let mut out: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return String::new(),
    };
    if !out.ends_with(['.', '!', '?']) {
        out.push('.');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use shelbi_state::simulators::{SimPlatform, SimSupport};

    const GB: u64 = 1024 * 1024 * 1024;

    fn ios(level: SupportLevel, wants_companion: bool, why: Option<&str>) -> SimSupport {
        SimSupport {
            platform: SimPlatform::Ios,
            level,
            why: why.map(Into::into),
            tools: Some("Xcode 27.2".into()),
            wants_companion,
            wants_tools: false,
        }
    }

    fn needs_companion() -> SimSetupFacts {
        SimSetupFacts {
            ios: Some(ios(SupportLevel::Screenshots, true, Some("Live video needs `idb_companion`."))),
            ios_systems: vec!["iOS 27.2".into(), "iOS 26.3".into()],
            memory: Some(16 * GB),
            companion_install_dir: Some("/Users/me/.shelbi/tools/idb_companion-1.8.0".into()),
            ..Default::default()
        }
    }

    fn said(lines: &[Line]) -> Vec<String> {
        lines
            .iter()
            .map(|l| {
                let action = l.action.as_ref().map(|a| format!("  [{}]", a.label())).unwrap_or_default();
                format!("{} {}{action}", l.mark.glyph(), l.text)
            })
            .collect()
    }

    #[test]
    fn the_setup_says_what_it_found_as_the_wireframe_does() {
        let mut setup = SimSetup::new();
        assert!(setup.looking() && !setup.can_continue());
        setup.load(needs_companion());
        let home = Path::new("/Users/me");
        let lines = setup.lines(Some(home));
        assert_eq!(
            said(&lines),
            [
                "✓ Xcode 27.2",
                "✓ iOS 27.2, iOS 26.3",
                "! idb_companion is needed for iOS  [Install]",
            ]
        );
        let detail = lines[2].detail.as_deref().unwrap();
        assert!(detail.contains("1.8.0 (32 MB)") && detail.contains("~/.shelbi/tools/idb_companion-1.8.0"), "{detail}");
        assert!(detail.contains("remove it in Settings"), "{detail}");
        assert!(setup.memory_note().contains("3 to 5 GB"));
    }

    #[test]
    fn the_number_starts_at_the_suggestion_for_this_machines_memory() {
        let mut setup = SimSetup::new();
        setup.load(needs_companion());
        assert_eq!(setup.limit(), 1, "16 GB gets 1");
        let mut big = SimSetup::new();
        big.load(SimSetupFacts { memory: Some(32 * GB), ..needs_companion() });
        assert_eq!(big.limit(), 2);
        let mut set = SimSetup::new();
        set.load(SimSetupFacts { limit: Some(4), ..needs_companion() });
        assert_eq!(set.limit(), 4, "opened again from Settings, it shows the one set");
        // A pick made while looking stays.
        let mut early = SimSetup::new();
        early.press(Press::Limit(3), None);
        early.load(needs_companion());
        assert_eq!(early.limit(), 3);
    }

    #[test]
    fn nothing_is_downloaded_without_a_press_and_continue_waits_for_it() {
        let mut setup = SimSetup::new();
        setup.load(needs_companion());
        assert_eq!(setup.install(), &Install::Idle);
        assert_eq!(setup.press(Press::Line("xcode"), None), Effect::None);
        assert_eq!(setup.press(Press::Line("companion"), None), Effect::Install);
        assert!(setup.install().running() && !setup.can_continue());
        assert_eq!(setup.press(Press::Continue, None), Effect::None, "not while it installs");
        assert_eq!(setup.press(Press::Line("companion"), None), Effect::None, "one at a time");
        setup.install_step(Install::Unpacking);
        assert_eq!(said(&setup.lines(None))[2], "… Unpacking idb_companion…");
        setup.installed(Err("can't download it: timed out".into()));
        let lines = setup.lines(None);
        assert_eq!(said(&lines)[2], "! Couldn't install idb_companion  [Install]");
        assert_eq!(lines[2].detail.as_deref(), Some("Can't download it: timed out."));
        assert_eq!(setup.press(Press::Continue, None), Effect::Save(1), "setup can finish without it");
        assert_eq!(setup.press(Press::Cancel, None), Effect::Close);
    }

    #[test]
    fn an_unsupported_mac_is_told_plainly_that_screenshots_still_work() {
        let why = "Live video needs a Mac with Apple Silicon. Only screenshots are shown, with no touch.";
        let facts = SimSetupFacts { ios: Some(ios(SupportLevel::Screenshots, false, Some(why))), ..needs_companion() };
        let lines = lines(&facts, &Install::Idle, None, false);
        let companion = lines.iter().find(|l| l.id == "companion").unwrap();
        assert_eq!(companion.text, "Live video and touch aren't supported here");
        assert_eq!(companion.detail.as_deref(), Some(why));
        assert!(companion.action.is_none(), "nothing to install");
    }

    #[test]
    fn settings_offers_remove_only_for_shelbis_own_companion() {
        let path = PathBuf::from("/Users/me/.shelbi/tools/idb_companion-1.8.0/idb_companion");
        let live = SimSetupFacts {
            ios: Some(ios(SupportLevel::Live, false, None)),
            companion: Some(path.clone()),
            companion_is_shelbis: true,
            ..needs_companion()
        };
        let home = Some(Path::new("/Users/me"));
        let lines_in_settings = lines(&live, &Install::Idle, home, true);
        assert_eq!(said(&lines_in_settings), ["✓ idb_companion 1.8.0  [Remove]"]);
        assert_eq!(lines_in_settings[0].detail.as_deref(), Some("~/.shelbi/tools/idb_companion-1.8.0"));
        let own = SimSetupFacts { companion_is_shelbis: false, ..live.clone() };
        assert_eq!(said(&lines(&own, &Install::Idle, home, true)), ["✓ idb_companion"]);
        assert_eq!(said(&lines(&live, &Install::Idle, home, false))[2], "✓ idb_companion 1.8.0", "the setup has no Remove");
    }

    #[test]
    fn no_xcode_and_no_tools_are_said_with_where_to_get_them() {
        let none = SimSetupFacts {
            ios: Some(SimSupport { tools: None, ..ios(SupportLevel::None, false, Some("Xcode isn't installed.")) }),
            ..Default::default()
        };
        let said_lines = said(&lines(&none, &Install::Idle, None, false));
        if cfg!(target_os = "macos") {
            assert_eq!(said_lines, ["– Xcode not found  [How to install]"]);
        }
        let broken = SimSetupFacts {
            problem: Some("simulators can't run on this machine: this Shelbi was installed without `shelbi-sim`".into()),
            ..Default::default()
        };
        let lines = lines(&broken, &Install::Idle, None, false);
        assert_eq!(lines[0].text, "Simulators can't be listed here");
        assert!(lines[0].detail.as_deref().unwrap().starts_with("Simulators can't run"));
    }

    #[test]
    fn androids_tools_are_listed_with_how_to_install_what_is_missing() {
        let android = |level, tools: Option<&str>, why: Option<&str>, wants_tools| SimSetupFacts {
            android: Some(SimSupport {
                platform: SimPlatform::Android,
                level,
                why: why.map(Into::into),
                tools: tools.map(Into::into),
                wants_companion: false,
                wants_tools,
            }),
            android_systems: vec!["Android 17".into(), "Android 16".into()],
            ..needs_companion()
        };
        let line = |facts: &SimSetupFacts| {
            assert!(lines(facts, &Install::Idle, None, true).iter().all(|l| l.id != "android"), "not in Settings");
            lines(facts, &Install::Idle, None, false).pop().unwrap()
        };
        let live = line(&android(SupportLevel::Live, Some("Android emulator 37.3.10"), None, false));
        assert_eq!(said(std::slice::from_ref(&live)), ["✓ Android emulator 37.3.10"]);
        assert_eq!(live.detail.as_deref(), Some("Android 17, Android 16"));

        let none = android(SupportLevel::None, None, Some("The Android tools aren't installed."), true);
        assert_eq!(said(&[line(&none)]), ["– Android tools not found  [How to install]"]);
        let mut setup = SimSetup::new();
        setup.load(none);
        assert_eq!(setup.press(Press::Line("android"), None), Effect::Open(ANDROID_URL));
        assert!(setup.can_continue(), "setup can finish without them");

        let old = line(&android(SupportLevel::None, Some("Android emulator 36.1.9"), Some("it is too old"), true));
        assert_eq!(said(std::slice::from_ref(&old)), ["– Android tools aren't complete  [How to install]"]);
        assert_eq!(old.detail.as_deref(), Some("It is too old."));
        let linux = line(&android(SupportLevel::None, None, Some("Not supported on this system yet."), false));
        assert_eq!(said(&[linux]), ["– Android emulators can't run here"], "nothing to install");
    }

    #[test]
    fn the_keys_move_pick_and_press() {
        let mut setup = SimSetup::new();
        setup.load(needs_companion());
        assert_eq!(setup.focus(), &Focus::Continue);
        setup.key(Key::Tab, None);
        assert_eq!(setup.focus(), &Focus::Line("companion"), "round to the first button");
        setup.key(Key::BackTab, None);
        setup.key(Key::BackTab, None);
        assert_eq!(setup.focus(), &Focus::Cancel);
        setup.key(Key::BackTab, None);
        assert_eq!(setup.focus(), &Focus::Limit);
        setup.key(Key::Right, None);
        setup.key(Key::Right, None);
        assert_eq!(setup.limit(), 3);
        setup.key(Key::Digit(2), None);
        assert_eq!(setup.key(Key::Press, None), Effect::Save(2), "Return on the choices continues");
        assert_eq!(setup.key(Key::Esc, None), Effect::Close);
    }
}
