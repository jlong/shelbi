//! Terminal capability detection for the single-process shell (plan, "Running
//! inside tmux or Screen").
//!
//! The shell runs as an ordinary full-screen program, so nesting inside tmux or
//! Screen works by construction — there is no `$TMUX` branching. What needs
//! care is detecting which capabilities the outer multiplexer passes through:
//!
//! - The **kitty keyboard protocol** is not forwarded by Screen, or by tmux
//!   without `extended-keys`. Without it Claude Code's Shift+Enter (and other
//!   disambiguated keys) cannot reach the agent. We detect the missing
//!   round-trip and say so once, with the one-line tmux mitigation (the Phase 0
//!   nesting spike confirmed `extended-keys` is the right thing to recommend).
//! - **Truecolor** falls back to 256 colors; the renderer quantizes RGB cells
//!   when this is false.
//! - **Emoji** need a UTF-8 locale and a terminal with a pictograph font. The
//!   Linux virtual console (`TERM=linux`) and a non-UTF-8 locale can't draw
//!   them, so the sidebar footer's buttons fall back to plain words there.
//! - **Kitty graphics** (kitty, Ghostty, WezTerm) draw the Changelog's and the
//!   Documentation's images inline ([`crate::kitty`]). Probed with a graphics
//!   query in the same round-trip as the keyboard one; no `OK` reply means
//!   placeholders. Not probed inside tmux or Screen at all: an image placed
//!   through tmux passthrough lands at the outer terminal's cursor, not the
//!   pane's, and tmux repaints over it, so nested shells keep placeholders.
//!
//! Detection must never block the first frame (`rt-tui-headless-startup-block`).
//! crossterm's own `supports_keyboard_enhancement` waits up to **2 s** for the
//! terminal to answer the `CSI ? u` query, which a headless PTY (CI smoke jobs,
//! `tmux`/`screen` capture harnesses) never does — so the shell drew nothing for
//! seconds. We instead split detection: the env-derived signals (truecolor,
//! nesting) are read instantly at construction ([`Caps::detect_fast`]), and the
//! kitty round-trips (keyboard and graphics) are probed *after* the first
//! frame with a short timeout ([`probe_terminal`]), falling back to the safe
//! `false` defaults when no reply arrives.

use shelbi_proto::{ClientColors, Rgb};

/// An outer multiplexer the shell is running inside, detected from the
/// environment. We don't branch behavior on it (the shell is just a full-screen
/// program either way), but it tailors the keyboard-protocol notice to the
/// mitigation that actually applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nesting {
    /// Inside tmux (`$TMUX` set).
    Tmux,
    /// Inside GNU Screen (`$STY` set).
    Screen,
}

/// What the terminal (through any outer multiplexer) supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// The kitty keyboard protocol round-trips, so modified keys such as
    /// Shift+Enter reach the agent.
    pub kitty: bool,
    /// The terminal advertises 24-bit truecolor.
    pub truecolor: bool,
    /// The outer multiplexer we are nested in, if any.
    pub nested: Option<Nesting>,
    /// Emoji (and the pictographs beside them, like `⚙`) draw: a UTF-8
    /// locale on a terminal that isn't the Linux console.
    pub emoji: bool,
}

/// Inside tmux without `extended-keys`: name the exact one-line fix.
pub const KEYBOARD_NOTICE_TMUX: &str = "⚠ Modified keys like Shift+Enter may not reach the agent \
    here (the kitty keyboard protocol isn't passed through). Inside tmux: set -s extended-keys on";
/// Inside GNU Screen, which cannot forward the protocol at all.
pub const KEYBOARD_NOTICE_SCREEN: &str = "⚠ Modified keys like Shift+Enter may not reach the agent \
    here (GNU Screen doesn't pass the kitty keyboard protocol through). Run shelbi outside Screen, \
    or attach from a terminal that speaks it";
/// Not nested, but the terminal itself does not speak the protocol.
pub const KEYBOARD_NOTICE_GENERIC: &str = "⚠ Modified keys like Shift+Enter may not reach the \
    agent here (this terminal doesn't support the kitty keyboard protocol)";

/// How long [`probe_terminal`] waits for the terminal to answer the
/// `CSI ? u` query before falling back to `kitty: false`. Short enough that a
/// non-answering (headless) terminal never visibly stalls the shell, generous
/// enough that a real terminal's near-instant reply always lands first.
pub const KITTY_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

impl Caps {
    /// The instant, non-blocking signals, read from the environment: truecolor
    /// from `COLORTERM`, nesting from `$TMUX` / `$STY`. The kitty round-trip is
    /// *not* probed here (it can block up to 2 s on a terminal that never
    /// answers — see the module docs); it defaults to the safe `false` and is
    /// filled in later by [`probe_terminal`] after the first frame.
    ///
    /// Truecolor over-reporting inside a multiplexer is harmless: the renderer
    /// still quantizes correctly because the outer terminal does, so the worst
    /// case is a true-color escape the multiplexer itself downsamples.
    pub fn detect_fast() -> Self {
        let modern = modern_windows_terminal();
        Caps {
            kitty: false,
            truecolor: truecolor_from_env(std::env::var("COLORTERM").ok().as_deref())
                || modern == Some(true),
            nested: detect_nesting(
                std::env::var("TMUX").ok().as_deref(),
                std::env::var("STY").ok().as_deref(),
            ),
            emoji: emoji_from_env(
                std::env::var("TERM").ok().as_deref(),
                locale_from_env().as_deref(),
            ) && modern != Some(false),
        }
    }

    /// The notice to show once at startup, or `None` when the kitty protocol is
    /// available (everything the shell needs). Tailored to how we are nested so
    /// the suggested fix matches the actual outer multiplexer.
    pub fn keyboard_notice(&self) -> Option<&'static str> {
        if self.kitty {
            return None;
        }
        Some(match self.nested {
            Some(Nesting::Tmux) => KEYBOARD_NOTICE_TMUX,
            Some(Nesting::Screen) => KEYBOARD_NOTICE_SCREEN,
            None => KEYBOARD_NOTICE_GENERIC,
        })
    }
}

/// On Windows, whether the shell runs in a terminal that draws truecolor and
/// emoji: Windows Terminal (`WT_SESSION`, which sets no `COLORTERM`) or one
/// that names itself in `TERM_PROGRAM` (VS Code's). The legacy console host
/// sets neither and is assumed to manage neither. `None` off Windows.
fn modern_windows_terminal() -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let set = |k: &str| std::env::var_os(k).is_some_and(|v| !v.is_empty());
    Some(set("WT_SESSION") || set("TERM_PROGRAM"))
}

/// The locale that governs character handling, POSIX order: `LC_ALL`, then
/// `LC_CTYPE`, then `LANG` (the first one set and non-empty).
fn locale_from_env() -> Option<String> {
    ["LC_ALL", "LC_CTYPE", "LANG"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.is_empty())
}

/// Pure `TERM` + locale → emoji decision, split out for testing. Safe unless
/// something says otherwise: the Linux console (and other bare VT terminals)
/// has no pictograph font, and a locale that names a charset other than UTF-8
/// can't encode one. No locale at all (common for a GUI-launched terminal on
/// macOS) is taken as UTF-8.
pub(crate) fn emoji_from_env(term: Option<&str>, locale: Option<&str>) -> bool {
    let bare_terminal = term.is_some_and(|t| t == "linux" || t == "dumb" || t.starts_with("vt"));
    let non_utf8 = locale.is_some_and(|l| {
        let l = l.to_ascii_lowercase();
        // `C` / `POSIX` are ASCII-only; a named charset must be UTF-8.
        l == "c" || l == "posix" || (l.contains('.') && !(l.contains("utf-8") || l.contains("utf8")))
    });
    !bare_terminal && !non_utf8
}

/// Pure `COLORTERM` → truecolor decision, split out for testing.
pub(crate) fn truecolor_from_env(colorterm: Option<&str>) -> bool {
    matches!(colorterm, Some("truecolor") | Some("24bit"))
}

/// What the post-first-frame probe found the terminal answers.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Probe {
    /// The kitty keyboard protocol (a `CSI ? … u` flags reply).
    pub keyboard: bool,
    /// The kitty graphics protocol (an `OK` to the graphics query).
    pub graphics: bool,
    /// The terminal answered at all (its device attributes, which end the
    /// reply), so it can be asked for more.
    pub answered: bool,
}

/// The id the graphics query asks about (any id: the query stores nothing).
#[cfg_attr(not(unix), allow(dead_code))]
const GRAPHICS_QUERY_ID: u32 = 31;

/// Whether to ask the terminal about kitty graphics at all: not inside tmux or
/// Screen (see the module docs), not in Apple's Terminal (it doesn't speak
/// the protocol), and not on a bare console.
pub(crate) fn graphics_wanted(nested: Option<Nesting>, term_program: Option<&str>, term: Option<&str>) -> bool {
    let bare = term.is_some_and(|t| t == "linux" || t == "dumb" || t.starts_with("vt"));
    nested.is_none() && term_program != Some("Apple_Terminal") && !bare
}

/// The probe's query: the kitty graphics query (a 1×1 RGB pixel, `a=q`, so
/// nothing is stored) when `graphics`, then the progressive-flags query
/// `CSI ? u`, then primary device attributes `CSI c`, which every terminal
/// answers and so ends the reply.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn probe_query(graphics: bool) -> Vec<u8> {
    let mut q = Vec::new();
    if graphics {
        q.extend_from_slice(format!("\x1b_Gi={GRAPHICS_QUERY_ID},s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\").as_bytes());
    }
    q.extend_from_slice(b"\x1b[?u\x1b[c");
    q
}

/// Probe what the terminal speaks, waiting at most `timeout` for a reply:
/// the kitty keyboard protocol, and (when `graphics`, see [`graphics_wanted`])
/// kitty graphics. Writes [`probe_query`] to the controlling terminal and reads
/// the reply from stdin ([`parse_probe_reply`]). A terminal that answers
/// nothing within `timeout` (a headless PTY, or an outer tmux/Screen that
/// swallows the query) yields the safe defaults.
///
/// **Precondition:** the terminal is already in raw mode and nothing else is
/// draining stdin — the shell calls this once, after the first frame and before
/// the event loop begins reading input, so the reply isn't line-buffered and
/// isn't stolen by a concurrent reader.
#[cfg(unix)]
pub(crate) fn probe_terminal(timeout: std::time::Duration, graphics: bool) -> Probe {
    ask(&probe_query(graphics), timeout, parse_probe_reply).0
}

/// Send `query` to the terminal and read its reply with `parse`, for at most
/// `timeout`: what `parse` made of it, and whether the reply was complete.
#[cfg(unix)]
fn ask<T: Default>(query: &[u8], timeout: std::time::Duration, parse: fn(&[u8]) -> (T, bool)) -> (T, bool) {
    use std::io::Write;

    // Write the query to the controlling terminal; fall back to stdout if
    // `/dev/tty` can't be opened (e.g. no controlling terminal).
    let wrote_tty = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/tty")
        .ok()
        .and_then(|mut f| f.write_all(query).and_then(|()| f.flush()).ok())
        .is_some();
    if !wrote_tty {
        let mut out = std::io::stdout();
        if out.write_all(query).and_then(|()| out.flush()).is_err() {
            return (T::default(), false);
        }
    }

    read_reply(libc::STDIN_FILENO, timeout, parse)
}

/// How long to wait for the terminal's colors. Only a terminal that just
/// answered is asked, so this is for a slow link, not a silent one: it's long
/// because a reply that comes after it is read as typing.
#[cfg(unix)]
const COLORS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);

/// The terminal's own default foreground and background (OSC 10 and 11).
/// `None` when it doesn't say.
///
/// The precondition is [`probe_terminal`]'s, and the terminal must have
/// answered that (or this) before: the reply to an OSC query that nobody is
/// left waiting for reaches the event loop as typed characters.
#[cfg(unix)]
pub(crate) fn probe_colors() -> Option<ClientColors> {
    match ask(b"\x1b]10;?\x1b\\\x1b]11;?\x1b\\\x1b[c", COLORS_TIMEOUT, parse_colors_reply) {
        (reply, true) => reply.colors(),
        (_, false) => None,
    }
}

/// Windows: no round-trip ([`probe_terminal`]).
#[cfg(not(unix))]
pub(crate) fn probe_colors() -> Option<ClientColors> {
    None
}

/// Windows: no round-trip. crossterm reads the console's input records there,
/// so a reply to the query would arrive as typed keys rather than bytes to
/// parse. Those records carry every key with its modifiers (Shift+Enter,
/// Ctrl+Space, Ctrl+H apart from Backspace), which is what `keyboard` stands
/// for, so it's reported as supported. Graphics stay off: Windows Terminal
/// doesn't speak the kitty graphics protocol, so images are placeholders.
#[cfg(not(unix))]
pub(crate) fn probe_terminal(_timeout: std::time::Duration, _graphics: bool) -> Probe {
    Probe { keyboard: true, graphics: false, answered: false }
}

/// Read bytes from `fd` until the terminal's reply ends (its device
/// attributes, as `parse` finds them) or `timeout` elapses. Returns what the
/// reply showed by then, and whether it had ended: on a timeout or a read error, whatever had
/// arrived (nothing, usually).
#[cfg(unix)]
fn read_reply<T>(
    fd: std::os::unix::io::RawFd,
    timeout: std::time::Duration,
    parse: fn(&[u8]) -> (T, bool),
) -> (T, bool) {
    use std::time::Instant;

    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::with_capacity(128);
    let mut chunk = [0u8; 128];
    loop {
        let (probe, done) = parse(&buf);
        if done {
            return (probe, true);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return (probe, false);
        }
        let ms = i32::try_from(remaining.as_millis()).unwrap_or(i32::MAX);
        let mut pfd = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: `pfd` is a valid single-entry poll set; `ms` is non-negative.
        let r = unsafe { libc::poll(&mut pfd, 1, ms) };
        if r < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return (probe, false);
        }
        if r == 0 || pfd.revents & libc::POLLIN == 0 {
            // Timed out, or POLLERR / POLLHUP / POLLNVAL: no more reply coming.
            return (probe, false);
        }
        // SAFETY: `fd` is readable (POLLIN); `chunk` is a valid writable buffer.
        let n = unsafe { libc::read(fd, chunk.as_mut_ptr().cast::<libc::c_void>(), chunk.len()) };
        if n < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return (probe, false);
        }
        if n == 0 {
            return (probe, false); // EOF
        }
        buf.extend_from_slice(&chunk[..n as usize]);
    }
}

/// Read the terminal's reply to [`probe_query`] so far: what it showed, and
/// whether it's complete.
///
/// The replies come in the order asked: a kitty-graphics terminal answers the
/// graphics query with an APC string, `ESC _ G i=31;OK ESC \` (an error text
/// in place of `OK` when it can't); a kitty-keyboard terminal answers the
/// flags query with `CSI ? <flags> u`; every terminal answers the device
/// attributes with `CSI ? … c`, which ends the reply. Sequences are read
/// whole, so a `u` or `c` inside the graphics reply's text decides nothing.
/// Anything else (a key typed meanwhile, another reply) is skipped.
// Only the Unix probe asks; the parser and query are tested everywhere.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parse_probe_reply(buf: &[u8]) -> (Probe, bool) {
    let mut probe = Probe::default();
    let mut i = 0;
    while i < buf.len() {
        if buf[i] != 0x1b {
            i += 1;
            continue;
        }
        match buf.get(i + 1) {
            None => break,
            // APC: up to the string terminator `ESC \`.
            Some(b'_') => {
                let body = &buf[i + 2..];
                let Some(end) = body.windows(2).position(|w| w == b"\x1b\\") else {
                    break; // not all here yet
                };
                let apc = &body[..end];
                if let Some(rest) = apc.strip_prefix(b"G") {
                    if let Some(semi) = rest.iter().position(|&b| b == b';') {
                        probe.graphics |= rest[semi + 1..].starts_with(b"OK");
                    }
                }
                i += 2 + end + 2;
            }
            // CSI: parameter and intermediate bytes, then a final byte.
            Some(b'[') => {
                let body = &buf[i + 2..];
                let Some(fin) = body.iter().position(|&b| (0x40..=0x7e).contains(&b)) else {
                    break; // not all here yet
                };
                let private = body.first() == Some(&b'?');
                match body[fin] {
                    b'u' if private => probe.keyboard = true,
                    b'c' if private => {
                        probe.answered = true;
                        return (probe, true);
                    }
                    _ => {}
                }
                i += 2 + fin + 1;
            }
            Some(_) => i += 2,
        }
    }
    (probe, false)
}

/// The colors in a reply to [`probe_colors`]' queries, so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct ColorsReply {
    foreground: Option<Rgb>,
    background: Option<Rgb>,
}

#[cfg_attr(not(unix), allow(dead_code))]
impl ColorsReply {
    fn colors(self) -> Option<ClientColors> {
        Some(ClientColors { foreground: self.foreground?, background: self.background? })
    }
}

/// Read the terminal's reply to the color queries so far, and whether it's
/// complete: `OSC 10 ; rgb:RRRR/GGGG/BBBB` and `OSC 11 ; …`, each ended by BEL
/// or `ESC \`, then the device attributes. Anything else is skipped.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) fn parse_colors_reply(buf: &[u8]) -> (ColorsReply, bool) {
    let mut reply = ColorsReply::default();
    let mut rest = buf;
    while let Some(at) = rest.iter().position(|&b| b == 0x1b) {
        rest = &rest[at + 1..];
        match rest.first() {
            Some(b']') => {
                let Some(end) = rest.iter().position(|&b| b == 0x07 || b == 0x1b) else { break };
                let (body, after) = (&rest[1..end], &rest[end..]);
                if let Some(spec) = body.strip_prefix(b"10;") {
                    reply.foreground = parse_rgb(spec);
                } else if let Some(spec) = body.strip_prefix(b"11;") {
                    reply.background = parse_rgb(spec);
                }
                // An ESC here is the terminator's, whose `\` means nothing
                // to the next pass.
                rest = after;
            }
            Some(b'[') => {
                let body = &rest[1..];
                let Some(fin) = body.iter().position(|b| (0x40..=0x7e).contains(b)) else { break };
                if body[fin] == b'c' && body[0] == b'?' {
                    return (reply, true);
                }
                rest = &body[fin + 1..];
            }
            _ => {}
        }
    }
    (reply, false)
}

/// An X11 color spec as terminals reply with it: `rgb:` and three channels of
/// one to four hex digits, or `rgba:` with an alpha, which is dropped.
#[cfg_attr(not(unix), allow(dead_code))]
fn parse_rgb(spec: &[u8]) -> Option<Rgb> {
    let spec = std::str::from_utf8(spec).ok()?;
    let mut channels = spec.strip_prefix("rgba:").or_else(|| spec.strip_prefix("rgb:"))?.split('/').map(|hex| {
        if hex.is_empty() || hex.len() > 4 {
            return None;
        }
        let max = (1u32 << (4 * hex.len())) - 1;
        let value = u32::from_str_radix(hex, 16).ok()?;
        u8::try_from((value * 255 + max / 2) / max).ok()
    });
    Some(Rgb { r: channels.next()??, g: channels.next()??, b: channels.next()?? })
}

/// Pure `$TMUX` / `$STY` → nesting decision, split out for testing. tmux wins
/// if both are set (a Screen inside tmux still reaches a tmux that can be fixed
/// with `extended-keys`). An empty value counts as unset.
pub(crate) fn detect_nesting(tmux: Option<&str>, sty: Option<&str>) -> Option<Nesting> {
    if tmux.is_some_and(|v| !v.is_empty()) {
        Some(Nesting::Tmux)
    } else if sty.is_some_and(|v| !v.is_empty()) {
        Some(Nesting::Screen)
    } else {
        None
    }
}

// ----- the user's tmux and the pane keys (`Plans/split-panes.md` 3.4) -------

/// How long the tmux root-table read may take before it's given up.
pub(crate) const TMUX_KEYS_DEADLINE: std::time::Duration = std::time::Duration::from_secs(1);

/// The keys in tmux's root table, from `tmux list-keys -T root`'s output,
/// as Shelbi chords. tmux takes these before the TUI sees them, prefix or
/// no prefix. Keys Shelbi has no chord for (the mouse, `C-` chords on
/// punctuation tmux spells its own way) are left out.
pub(crate) fn tmux_root_keys(output: &str) -> Vec<shelbi_state::keymap::KeyChord> {
    output.lines().filter_map(root_key_of_line).collect()
}

/// One `list-keys` line's key, when the line binds one in the root table:
/// `bind-key [-r] [-N note] -T root <key> <command…>` (`-n` is `-T root`).
fn root_key_of_line(line: &str) -> Option<shelbi_state::keymap::KeyChord> {
    let mut words = line.split_whitespace();
    if !matches!(words.next()?, "bind-key" | "bind") {
        return None;
    }
    let mut table = None;
    let key = loop {
        match words.next()? {
            "-n" => table = Some("root".to_string()),
            "-T" => table = Some(words.next()?.to_string()),
            "-N" => {
                words.next()?;
            }
            flag if flag.starts_with('-') && flag.len() > 1 => {}
            key => break key,
        }
    };
    if table.as_deref().is_some_and(|t| t != "root") {
        return None;
    }
    tmux_key(key)
}

/// A tmux key name (`M-h`, `M-S-Left`, `M-\\`, `C-M-l`, `M-H`) as a chord.
pub(crate) fn tmux_key(name: &str) -> Option<shelbi_state::keymap::KeyChord> {
    use shelbi_state::keymap::{Key, KeyChord, Mods};
    // A quoted name (`"M-\""`, `'M-#'`) loses its quotes.
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .or_else(|| name.strip_prefix('\'').and_then(|n| n.strip_suffix('\'')))
        .unwrap_or(name);
    let mut mods = Mods::NONE;
    let mut rest = name;
    loop {
        // A bare `-` (`M--`) is the key, not a modifier.
        let (m, after) = match rest.get(..2) {
            Some("C-") if rest.len() > 2 => (Mods::CONTROL, &rest[2..]),
            Some("M-") if rest.len() > 2 => (Mods::ALT, &rest[2..]),
            Some("S-") if rest.len() > 2 => (Mods::SHIFT, &rest[2..]),
            _ => break,
        };
        mods |= m;
        rest = after;
    }
    // `list-keys` escapes some characters with a backslash (`\\`, `\;`).
    let rest = match rest.strip_prefix('\\') {
        Some(escaped) if escaped.chars().count() == 1 => escaped,
        _ => rest,
    };
    let mut chars = rest.chars();
    let code = match (chars.next()?, chars.next()) {
        (c, None) if c.is_ascii_uppercase() => {
            mods |= Mods::SHIFT;
            Key::Char(c.to_ascii_lowercase())
        }
        (c, None) => Key::Char(c),
        _ => match rest {
            "Left" => Key::Left,
            "Right" => Key::Right,
            "Up" => Key::Up,
            "Down" => Key::Down,
            "Enter" => Key::Enter,
            "Escape" => Key::Esc,
            "Tab" => Key::Tab,
            "BTab" => Key::BackTab,
            "Space" => Key::Char(' '),
            "BSpace" => Key::Backspace,
            "Home" => Key::Home,
            "End" => Key::End,
            "IC" => Key::Insert,
            "DC" => Key::Delete,
            "PageUp" | "PgUp" | "PPage" => Key::PageUp,
            "PageDown" | "PgDn" | "NPage" => Key::PageDown,
            f if f.starts_with('F') => Key::F(f[1..].parse().ok().filter(|n| (1..=12).contains(n))?),
            _ => return None,
        },
    };
    Some(KeyChord::new(code, mods))
}

/// The pane chords in effect that tmux's root table takes, in the keymap's
/// action order.
pub(crate) fn hidden_pane_chords(
    root: &[shelbi_state::keymap::KeyChord],
    pane: &shelbi_state::keymap::ModeKeymap<shelbi_state::keymap::PaneAction>,
) -> Vec<shelbi_state::keymap::KeyChord> {
    use shelbi_state::keymap::Action;
    let mut hidden = Vec::new();
    for action in Action::all() {
        let Action::Pane(action) = action else { continue };
        for chord in pane.chords_for(action) {
            if root.contains(chord) && !hidden.contains(chord) {
                hidden.push(*chord);
            }
        }
    }
    hidden
}

/// The one-time notice for pane chords tmux takes, or `None` when it takes
/// none: "Your tmux takes Alt+h and Alt+l. Rebind Shelbi's pane keys in
/// Settings ▸ Keybindings, or use the palette."
pub(crate) fn pane_keys_notice(
    hidden: &[shelbi_state::keymap::KeyChord],
    style: shelbi_state::keymap::DisplayStyle,
) -> Option<String> {
    const NAMED: usize = 4;
    let names: Vec<String> = hidden
        .iter()
        .take(NAMED)
        .map(|c| shelbi_state::keymap::format_chord(c, style))
        .collect();
    let more = hidden.len().saturating_sub(NAMED);
    let list = match (names.as_slice(), more) {
        ([], _) => return None,
        ([one], 0) => one.clone(),
        (names, 0) => format!("{} and {}", names[..names.len() - 1].join(", "), names[names.len() - 1]),
        (names, more) => format!("{} and {more} more", names.join(", ")),
    };
    Some(format!(
        "⚠ Your tmux takes {list}. Rebind Shelbi's pane keys in Settings ▸ Keybindings, or use the palette"
    ))
}

/// Run `tmux list-keys -T root` (the tmux in `$TMUX`), giving up after
/// `deadline`. `None` when tmux isn't there, fails, or is too slow.
/// Blocking: call it off the UI thread.
pub(crate) fn read_tmux_root_table(deadline: std::time::Duration) -> Option<String> {
    use shelbi_core::child_output::{Drain, GRACE};
    use std::process::{Command, Stdio};
    use std::time::Instant;
    let mut child = Command::new("tmux")
        .args(["list-keys", "-T", "root"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let stdout = Drain::spawn(child.stdout.take()?);
    let until = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < until => std::thread::sleep(std::time::Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = stdout.finish(Instant::now() + GRACE);
    status.filter(|s| s.success()).map(|_| String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truecolor_reads_colorterm() {
        assert!(truecolor_from_env(Some("truecolor")));
        assert!(truecolor_from_env(Some("24bit")));
        assert!(!truecolor_from_env(Some("256")));
        assert!(!truecolor_from_env(None));
    }

    #[test]
    fn keyboard_notice_shows_only_without_kitty() {
        let with = Caps { kitty: true, truecolor: true, nested: Some(Nesting::Tmux), emoji: true };
        assert!(with.keyboard_notice().is_none(), "kitty present → no notice even inside tmux");
        let without = Caps { kitty: false, truecolor: true, nested: None, emoji: true };
        assert_eq!(without.keyboard_notice(), Some(KEYBOARD_NOTICE_GENERIC));
    }

    #[test]
    fn emoji_need_a_utf8_locale_off_the_linux_console() {
        assert!(emoji_from_env(Some("xterm-256color"), Some("en_US.UTF-8")));
        assert!(emoji_from_env(Some("xterm-ghostty"), Some("en_US.utf8")));
        assert!(emoji_from_env(Some("tmux-256color"), None), "no locale reads as UTF-8");
        assert!(emoji_from_env(None, Some("en_US")), "no charset named");
        assert!(!emoji_from_env(Some("linux"), Some("en_US.UTF-8")), "the Linux console");
        assert!(!emoji_from_env(Some("vt100"), None));
        assert!(!emoji_from_env(Some("dumb"), None));
        assert!(!emoji_from_env(Some("xterm"), Some("C")));
        assert!(!emoji_from_env(Some("xterm"), Some("POSIX")));
        assert!(!emoji_from_env(Some("xterm"), Some("en_US.ISO8859-1")));
    }

    #[test]
    fn nesting_reads_tmux_and_sty() {
        assert_eq!(detect_nesting(Some("/tmp/tmux-501/default,1,0"), None), Some(Nesting::Tmux));
        assert_eq!(detect_nesting(None, Some("12345.pts-0.host")), Some(Nesting::Screen));
        // tmux wins when both are present.
        assert_eq!(detect_nesting(Some("x"), Some("y")), Some(Nesting::Tmux));
        // Empty values count as unset.
        assert_eq!(detect_nesting(Some(""), Some("")), None);
        assert_eq!(detect_nesting(None, None), None);
    }

    #[test]
    fn probe_reply_reads_each_answer_until_the_device_attributes() {
        let both = Probe { keyboard: true, graphics: true, answered: true };
        let answered = Probe { answered: true, ..Probe::default() };
        // Ghostty / kitty: graphics OK, keyboard flags, device attributes.
        assert_eq!(parse_probe_reply(b"\x1b_Gi=31;OK\x1b\\\x1b[?1u\x1b[?62;c"), (both, true));
        // Keyboard only (the graphics query ignored): the flags, then the end.
        let keyboard = Probe { keyboard: true, graphics: false, answered: true };
        assert_eq!(parse_probe_reply(b"\x1b[?1u\x1b[?62;c"), (keyboard, true));
        // Device attributes only (Terminal.app): neither.
        assert_eq!(parse_probe_reply(b"\x1b[?62;1;6c"), (answered, true));
        // A graphics error isn't support, and its text (`c`, `u`) decides nothing.
        let err = b"\x1b_Gi=31;ENOTSUPPORTED:cannot use u\x1b\\\x1b[?62;c";
        assert_eq!(parse_probe_reply(err), (answered, true));
        // Not all here yet: what's arrived, not done.
        assert_eq!(parse_probe_reply(b"\x1b_Gi=31;OK\x1b\\\x1b[?62;1"), (Probe { graphics: true, ..Probe::default() }, false));
        assert_eq!(parse_probe_reply(b"\x1b_Gi=31;O"), (Probe::default(), false));
        assert_eq!(parse_probe_reply(b""), (Probe::default(), false));
        // A key typed meanwhile, or a non-private CSI, is skipped.
        assert_eq!(parse_probe_reply(b"j\x1b[2c\x1b[?0u"), (Probe { answered: false, ..keyboard }, false));
    }

    #[test]
    fn graphics_are_asked_about_outside_multiplexers_and_apple_terminal() {
        assert!(graphics_wanted(None, Some("ghostty"), Some("xterm-ghostty")));
        assert!(graphics_wanted(None, None, Some("xterm-kitty")));
        assert!(!graphics_wanted(Some(Nesting::Tmux), Some("tmux"), Some("tmux-256color")));
        assert!(!graphics_wanted(Some(Nesting::Screen), None, Some("screen")));
        assert!(!graphics_wanted(None, Some("Apple_Terminal"), Some("xterm-256color")));
        assert!(!graphics_wanted(None, None, Some("linux")));
        // The query carries the graphics command only when asked.
        assert!(probe_query(true).starts_with(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\"));
        assert_eq!(probe_query(false), b"\x1b[?u\x1b[c".to_vec());
    }

    #[cfg(unix)]
    #[test]
    fn kitty_probe_times_out_fast_when_the_terminal_never_answers() {
        use std::os::unix::io::AsRawFd;
        use std::time::{Duration, Instant};

        // A pipe whose write end is held open but never written: the read end is
        // a valid fd that stays readable-never, standing in for a headless PTY
        // that swallows the query. The probe must give up at the timeout, not
        // hang (the bug was crossterm's hard-coded 2 s wait).
        let (reader, _writer) = std::io::pipe().expect("pipe");
        let timeout = Duration::from_millis(80);
        let start = Instant::now();
        let (probe, done) = super::read_reply(reader.as_raw_fd(), timeout, parse_probe_reply);
        let elapsed = start.elapsed();
        assert_eq!(probe, Probe::default(), "a terminal that never answers is treated as no-kitty");
        assert!(!done);
        assert!(
            elapsed < timeout + Duration::from_millis(400),
            "the probe must return near its {timeout:?} budget, not block (took {elapsed:?})"
        );
    }

    #[cfg(unix)]
    #[test]
    fn kitty_probe_reads_a_pending_flags_reply() {
        use std::io::Write;
        use std::os::unix::io::AsRawFd;

        // A kitty flags reply already waiting on the read end: the probe reads it
        // and reports support without waiting out the timeout.
        let (reader, mut writer) = std::io::pipe().expect("pipe");
        writer.write_all(b"\x1b_Gi=31;OK\x1b\\\x1b[?1u\x1b[?62;c").expect("seed reply");
        drop(writer); // EOF after the reply so a mis-parse can't block
        let (probe, done) = super::read_reply(reader.as_raw_fd(), crate::TEST_WAIT, parse_probe_reply);
        assert_eq!(probe, Probe { keyboard: true, graphics: true, answered: true });
        assert!(done);
    }

    #[test]
    fn the_terminals_colors_read_from_its_reply() {
        let light = Some(ClientColors {
            foreground: Rgb { r: 0x4c, g: 0x4f, b: 0x69 },
            background: Rgb { r: 0xff, g: 0xff, b: 0xff },
        });
        let read = |bytes: &[u8]| {
            let (reply, done) = parse_colors_reply(bytes);
            (reply.colors(), done)
        };
        // Ghostty and iTerm end with what was asked with; tmux and others BEL.
        assert_eq!(
            read(b"\x1b]10;rgb:4c4c/4f4f/6969\x1b\\\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b[?62;c"),
            (light, true)
        );
        assert_eq!(read(b"\x1b]10;rgb:4c/4f/69\x07\x1b]11;rgba:f/f/f/8\x07\x1b[?1;2c"), (light, true));
        // Not all here yet, at every cut.
        let whole = b"\x1b]10;rgb:4c4c/4f4f/6969\x1b\\\x1b]11;rgb:ffff/ffff/ffff\x1b\\\x1b[?62;c";
        for cut in 0..whole.len() {
            assert!(!read(&whole[..cut]).1, "cut at {cut}");
        }
        // A terminal that answers neither, or one; a spec that isn't a color.
        assert_eq!(read(b"\x1b[?62;c"), (None, true));
        assert_eq!(read(b"\x1b]11;rgb:0/0/0\x07\x1b[?62;c"), (None, true));
        assert_eq!(read(b"\x1b]10;black\x07\x1b]11;rgb:00000/0/0\x07\x1b[?62;c"), (None, true));
        // Keys typed meanwhile decide nothing.
        assert_eq!(read(b"c\x1b[A\x1b]10;rgb:4c/4f/69\x07c\x1b]11;rgb:f/f/f\x07\x1b[c\x1b[?1c"), (light, true));
    }

    #[test]
    fn notice_is_tailored_to_the_outer_multiplexer() {
        // Inside tmux without kitty: the notice names the `extended-keys` fix.
        let tmux = Caps { kitty: false, truecolor: true, nested: Some(Nesting::Tmux), emoji: true };
        let msg = tmux.keyboard_notice().expect("notice warranted without kitty");
        assert!(msg.contains("extended-keys"), "tmux notice names the fix: {msg}");
        // Inside Screen: a Screen-specific message, with no tmux-only command.
        let screen = Caps { kitty: false, truecolor: true, nested: Some(Nesting::Screen), emoji: true };
        let msg = screen.keyboard_notice().expect("notice warranted without kitty");
        assert!(msg.contains("Screen"), "screen notice mentions Screen: {msg}");
        assert!(!msg.contains("extended-keys"), "screen notice omits the tmux-only fix: {msg}");
    }

    /// The key names `tmux list-keys` prints, as Shelbi chords.
    #[test]
    fn tmux_key_names_read_as_chords() {
        use shelbi_state::keymap::KeyChord;
        let chord = |s: &str| KeyChord::parse(s).unwrap();
        let cases = [
            ("M-h", Some(chord("alt-h"))),
            ("M-H", Some(chord("alt-shift-h"))),
            ("M-S-Left", Some(chord("alt-shift-left"))),
            ("M-\\\\", Some(chord("alt-\\"))),
            ("M--", Some(chord("alt--"))),
            ("M-=", Some(chord("alt-="))),
            ("C-M-l", Some(chord("ctrl-alt-l"))),
            ("\"M-\\\"\"", Some(chord("alt-\""))),
            ("M-Enter", Some(chord("alt-enter"))),
            ("F5", Some(chord("f5"))),
            ("MouseDown1Pane", None),
            ("WheelUpStatus", None),
        ];
        for (name, want) in cases {
            assert_eq!(super::tmux_key(name), want, "{name}");
        }
    }

    /// Catalog row 29: a tmux root table that takes pane chords is read from
    /// `list-keys` output, and the notice names what it takes. The prefix
    /// table and keys Shelbi doesn't bind don't count.
    #[test]
    fn tmux_root_bindings_that_hide_pane_keys_are_reported() {
        use shelbi_state::keymap::{DisplayStyle, KeyChord};
        let output = "\
bind-key    -T root   MouseDown1Pane       select-pane -t = \\; send-keys -M
bind-key    -T root   M-h                  select-pane -L
bind-key    -T root   M-l                  select-pane -R
bind-key -r -T root   M-Left               select-pane -L
bind-key    -T root   M-\\\\                 split-window -h
bind-key    -T root   M-H                  resize-pane -L 5
bind-key    -T root   C-l                  send-keys C-l
bind-key    -T prefix M-o                  rotate-window -D
bind-key -n M-m resize-pane -Z
bind-key    -T root   M--                  split-window -v
";
        let root = super::tmux_root_keys(output);
        assert!(!root.contains(&KeyChord::parse("alt-o").unwrap()), "the prefix table isn't the root");
        assert!(root.contains(&KeyChord::parse("alt-m").unwrap()), "-n is the root table");
        let (keymaps, _) = shelbi_state::keymap::load_keymaps(None);
        let hidden = super::hidden_pane_chords(&root, &keymaps.pane);
        let names: Vec<String> = hidden.iter().map(|c| c.canonical()).collect();
        assert_eq!(names, ["alt-\\", "alt--", "alt-h", "alt-l", "alt-shift-h", "alt-m"]);
        let notice = super::pane_keys_notice(&hidden, DisplayStyle::Linux).expect("a notice");
        assert!(notice.starts_with("⚠ Your tmux takes Alt+\\, Alt+-, Alt+H, Alt+L and 2 more."), "{notice}");
        assert!(notice.contains("Settings ▸ Keybindings, or use the palette"), "{notice}");
        // Two read as a pair; none says nothing.
        let two = super::pane_keys_notice(&hidden[2..4], DisplayStyle::Linux).unwrap();
        assert!(two.starts_with("⚠ Your tmux takes Alt+H and Alt+L."), "{two}");
        assert_eq!(super::pane_keys_notice(&[], DisplayStyle::Linux), None);
        // A rebinding moves the check with it: a pane key tmux doesn't take
        // isn't reported.
        assert!(super::hidden_pane_chords(&super::tmux_root_keys("bind-key -T root C-q kill-server"), &keymaps.pane).is_empty());
    }
}
