//! The General page's Tailscale group (`Plans/tailnet-machines.md`, sections
//! 5 and 6): "Use Tailscale for machine status" and the Shelbi tag, both in
//! `~/.shelbi/config.yaml`, and whether Tailscale is here at all.
//!
//! ```text
//!  Tailscale
//!  Use Tailscale for machine status                              [ on ]
//!  Shows when a machine is offline and offers your tailnet's machines.
//!  Connect with Tailscale SSH                                    [ off ]
//!  Signs in with your tailnet identity instead of SSH keys, …
//!  Shelbi tag                                     [ tag:shelbi        ]
//!  Machines with this tag are listed first when you add one.
//!  Machine     Offers it                          Use it
//!  devbox      Yes                                [ Automatic ▾ ]
//!  These settings apply to every project on this Mac.
//! ```
//!
//! The Tailscale SSH switch's words and the table are [`super::tailscale_ssh`]'s.
//!
//! The settings are this computer's, whichever project (or none) the window
//! shows, so they go through the General page's own form and saves
//! ([`GeneralForm`](super::general::GeneralForm)). This module is the rest of
//! it: looking for Tailscale ([`read`]), how the group shows ([`Group`]), and
//! its words.
//!
//! **Without Tailscale the group is one quiet line** with its switch dimmed.
//! With the setting off, looking runs nothing: it only checks whether there's
//! a `tailscale` file to run.

use std::time::{Duration, Instant};

use shelbi_state::tailnet::{self, Backend, Refresh, TailnetFile};

use super::tailscale_ssh::{read_machines, Machine};

/// The group's title.
pub const TITLE: &str = "Tailscale";
/// The switch, and what it does.
pub const STATUS_LABEL: &str = "Use Tailscale for machine status";
pub const STATUS_HELP: &str = "Shows when a machine is offline and offers your tailnet's machines.";
/// The tag, and what it does.
pub const TAG_LABEL: &str = "Shelbi tag";
pub const TAG_HELP: &str = "Machines with this tag are listed first when you add one.";
/// Whose settings these are.
pub const SCOPE_NOTE: &str = if cfg!(target_os = "macos") {
    "These settings apply to every project on this Mac."
} else {
    "These settings apply to every project on this computer."
};
/// The whole group, without a `tailscale` to run.
pub const NOT_FOUND: &str = "Tailscale not found · machine status uses SSH";
/// The whole group, while Tailscale is stopped, logged out or not answering.
pub const NOT_RUNNING: &str = "Tailscale isn't running · machine status uses SSH";
/// The line under Settings ▸ Workspaces' machines, which opens General.
pub const POINTER: &str = "Tailscale settings are in General ›";

/// What a look for Tailscale found on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tailscale {
    /// There's no `tailscale` to run.
    NotFound,
    /// It's here, and nothing more was asked because the setting is off.
    Installed,
    /// It's here, but stopped, logged out or not answering.
    NotRunning,
    Running,
}

impl From<&TailnetFile> for Tailscale {
    fn from(file: &TailnetFile) -> Self {
        match file.backend {
            Backend::Running => Tailscale::Running,
            Backend::Stopped | Backend::NeedsLogin | Backend::Failing | Backend::Other => Tailscale::NotRunning,
        }
    }
}

/// A look for Tailscale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub found: Tailscale,
    /// The machines Shelbi connects to that are on the tailnet, while it runs.
    pub machines: Vec<Machine>,
    /// How long to wait before looking again, while Settings stays open.
    pub again: Duration,
}

/// How often to look while a row is about to change by itself: a worker ends,
/// or someone approves a sign-in.
pub const SOON: Duration = Duration::from_secs(5);

/// Look for Tailscale, and ask it for its status when the setting is on and
/// the shared file isn't recent. Blocks for as long as `tailscale` runs, so
/// never call it from a UI thread. `None` when it couldn't look. `busy` says
/// what runs at a host ([`super::tailscale_ssh::SshActions::busy`]).
pub fn read(busy: &dyn Fn(&str, &str) -> Option<String>) -> Option<Reading> {
    let refresh = tailnet::refresh_if_older_than(tailnet::POLL)
        .map_err(|e| tracing::debug!("couldn't look for Tailscale: {e}"))
        .ok()?;
    let found = match &refresh {
        Refresh::NotFound => Tailscale::NotFound,
        Refresh::Off if tailnet::find_cli().is_none() => Tailscale::NotFound,
        Refresh::Off => Tailscale::Installed,
        Refresh::Recent(file) | Refresh::Ran(file) => Tailscale::from(file),
    };
    let machines = match &refresh {
        Refresh::Recent(file) | Refresh::Ran(file) if found == Tailscale::Running => read_machines(file, busy),
        _ => Vec::new(),
    };
    let is_moving = |m: &Machine| m.busy.is_some() || m.is_pending || m.approval.is_some();
    let again = match found {
        // Nothing changes by itself but an install.
        Tailscale::NotFound | Tailscale::Installed => tailnet::FIND_AGAIN,
        // The user may be starting it right now, to see this change.
        Tailscale::NotRunning => tailnet::POLL,
        Tailscale::Running if machines.iter().any(is_moving) => SOON,
        Tailscale::Running => refresh.wait(),
    };
    Some(Reading { found, machines, again })
}

/// When to look, while Settings shows something that depends on it: when it
/// opens, when the setting was just changed, and then as each [`Reading`]
/// says. One look at a time.
#[derive(Debug, Clone, Default)]
pub struct Watch {
    /// When the next look is due (`None`: now).
    due: Option<Instant>,
    looking: bool,
    /// The look in flight started before something changed: look again.
    stale: bool,
}

impl Watch {
    /// Look as soon as the one in flight, if any, is done.
    pub fn ask(&mut self) {
        self.due = None;
        self.stale = self.looking;
    }

    /// Whether to start a look now; the caller runs [`read`] off its UI
    /// thread and hands the result to [`Self::landed`].
    pub fn begin(&mut self, now: Instant) -> bool {
        if self.looking || self.due.is_some_and(|due| now < due) {
            return false;
        }
        self.looking = true;
        true
    }

    /// Whether a look is in flight.
    pub fn is_looking(&self) -> bool {
        self.looking
    }

    /// The look ended.
    pub fn landed(&mut self, now: Instant, reading: Option<&Reading>) {
        self.looking = false;
        let wait = reading.map_or(tailnet::POLL, |r| r.again);
        self.due = (!std::mem::take(&mut self.stale)).then(|| now + wait);
    }
}

/// How the group shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Group {
    /// One line ([`NOT_FOUND`]), its switch off and dimmed.
    NotFound,
    /// One line ([`NOT_RUNNING`]), its switch on and usable, so it can still
    /// be turned off.
    NotRunning,
    /// The switch alone: it's off, or was just turned on and Tailscale hasn't
    /// answered yet.
    Off,
    /// Everything.
    On,
}

impl Group {
    pub fn of(enabled: bool, found: Tailscale) -> Group {
        match found {
            Tailscale::NotFound => Group::NotFound,
            _ if !enabled => Group::Off,
            Tailscale::Installed => Group::Off,
            Tailscale::NotRunning => Group::NotRunning,
            Tailscale::Running => Group::On,
        }
    }

    /// The one line that stands for the group, when it's one.
    pub fn line(self) -> Option<&'static str> {
        match self {
            Group::NotFound => Some(NOT_FOUND),
            Group::NotRunning => Some(NOT_RUNNING),
            Group::Off | Group::On => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::general::{Change, GeneralForm, Preferences, SaveStatus, Typing};
    use shelbi_state::{TailscaleConfig, UserConfig};

    fn form(tailscale: TailscaleConfig, found: Tailscale) -> GeneralForm {
        let mut f = GeneralForm::default();
        f.load(Ok(Preferences { tailscale, ..Preferences::default() }), None);
        f.set_found(found);
        f
    }

    fn off() -> TailscaleConfig {
        TailscaleConfig { enabled: Some(false), ..Default::default() }
    }

    /// `change`, as the file holds it after.
    fn written(change: &Change) -> UserConfig {
        let mut cfg = UserConfig::default();
        change.apply(&mut cfg);
        cfg
    }

    #[test]
    fn the_group_shows_by_what_was_found_and_the_setting() {
        use Tailscale::*;
        for (enabled, found, group) in [
            (true, NotFound, Group::NotFound),
            (false, NotFound, Group::NotFound),
            (true, NotRunning, Group::NotRunning),
            (false, NotRunning, Group::Off),
            (true, Running, Group::On),
            (false, Running, Group::Off),
            (false, Installed, Group::Off),
            (true, Installed, Group::Off),
        ] {
            assert_eq!(Group::of(enabled, found), group, "{enabled} {found:?}");
        }
    }

    #[test]
    fn one_look_at_a_time_and_a_change_asks_again() {
        let mut w = Watch::default();
        let t = Instant::now();
        let reading = Reading { found: Tailscale::Running, machines: Vec::new(), again: Duration::from_secs(20) };
        assert!(w.begin(t));
        assert!(!w.begin(t), "one at a time");
        w.landed(t, Some(&reading));
        assert!(!w.begin(t + Duration::from_secs(19)));
        assert!(w.begin(t + Duration::from_secs(20)));
        // The setting changed while it looked: what it found is old.
        w.ask();
        assert!(!w.begin(t), "still looking");
        w.landed(t, Some(&reading));
        assert!(w.begin(t));
        w.landed(t, None);
        assert!(!w.begin(t), "a look that couldn't waits too");
        assert!(w.begin(t + tailnet::POLL));
    }

    #[test]
    fn in_use_means_on_and_running() {
        let mut f = GeneralForm::default();
        assert!(!f.tailscale_in_use());
        f.set_found(Tailscale::Running);
        assert!(f.tailscale_in_use(), "a look finds it running only with the setting on");
        f.set_found(Tailscale::Installed);
        assert!(!f.tailscale_in_use(), "turned off elsewhere");
        assert!(!form(TailscaleConfig::default(), Tailscale::NotRunning).tailscale_in_use());
        assert!(!form(off(), Tailscale::Running).tailscale_in_use());
        assert!(form(TailscaleConfig::default(), Tailscale::Running).tailscale_in_use());
    }

    #[test]
    fn nothing_shows_until_both_reads_are_in() {
        let mut f = GeneralForm::default();
        f.set_found(Tailscale::Running);
        assert_eq!(f.tailscale_group(), None, "no config yet");
        assert_eq!(f.toggle_tailscale(), None);
        let mut f = GeneralForm::default();
        f.load(Ok(Preferences::default()), None);
        assert_eq!(f.tailscale_group(), None, "hasn't looked yet");
        assert_eq!(f.toggle_tailscale(), None);
        f.load(Err("bad".into()), None);
        f.set_found(Tailscale::Running);
        assert_eq!(f.tailscale_group(), None, "a config that doesn't read");
    }

    #[test]
    fn the_switch_shows_at_once_and_a_failed_write_puts_it_back() {
        let mut f = form(TailscaleConfig::default(), Tailscale::Running);
        assert_eq!(f.toggle_tailscale(), Some(Change::TailscaleEnabled(false)));
        assert_eq!((f.tailscale_group(), f.status()), (Some(Group::Off), &SaveStatus::Saving));
        assert_eq!(f.toggle_tailscale(), None, "one save at a time");
        f.saved_result(Err("Couldn't save config.yaml: read-only".into()));
        assert!(f.tailscale().enabled() && f.tailscale_group() == Some(Group::On));
        assert!(matches!(f.status(), SaveStatus::Failed(e) if e.contains("read-only")));

        let change = f.toggle_tailscale().unwrap();
        f.saved_result(Ok(written(&change)));
        assert_eq!((f.tailscale_group(), f.status()), (Some(Group::Off), &SaveStatus::Saved));
        // Off: the next look asked nothing, so what was known stands.
        f.set_found(Tailscale::Installed);
        assert_eq!(f.toggle_tailscale(), Some(Change::TailscaleEnabled(true)));
        assert_eq!(f.tailscale_group(), Some(Group::On));
    }

    #[test]
    fn the_ssh_switch_is_there_only_while_tailscale_runs() {
        let mut f = form(TailscaleConfig::default(), Tailscale::Running);
        assert!(!f.tailscale().ssh(), "off by default");
        let change = f.toggle_tailscale_ssh().unwrap();
        assert_eq!(change, Change::TailscaleSsh(true));
        assert!(f.tailscale().ssh(), "shown while it saves");
        f.saved_result(Ok(written(&change)));
        assert_eq!(written(&change).tailscale, TailscaleConfig { ssh: Some(true), ..Default::default() });
        assert_eq!(f.set_tailscale_ssh(true), None, "already on");
        let change = f.toggle_tailscale_ssh().unwrap();
        assert_eq!(written(&change).tailscale, TailscaleConfig::default(), "off writes no key");

        for found in [Tailscale::NotFound, Tailscale::NotRunning, Tailscale::Installed] {
            assert_eq!(form(TailscaleConfig::default(), found).toggle_tailscale_ssh(), None, "{found:?}");
        }
    }

    #[test]
    fn without_a_cli_the_switch_does_nothing_and_a_stopped_one_can_be_turned_off() {
        let mut f = form(TailscaleConfig::default(), Tailscale::NotFound);
        assert_eq!(f.toggle_tailscale(), None);
        assert!(!f.begin_edit_tag());
        let mut f = form(TailscaleConfig::default(), Tailscale::NotRunning);
        assert!(!f.begin_edit_tag(), "the tag isn't shown");
        assert_eq!(f.toggle_tailscale(), Some(Change::TailscaleEnabled(false)));
    }

    #[test]
    fn turned_on_the_switch_stands_alone_until_tailscale_answers() {
        let mut f = form(off(), Tailscale::Installed);
        let change = f.toggle_tailscale().unwrap();
        f.saved_result(Ok(written(&change)));
        assert!(f.tailscale().enabled());
        assert_eq!(f.tailscale_group(), Some(Group::Off));
        f.set_found(Tailscale::NotRunning);
        assert_eq!(f.tailscale_group(), Some(Group::NotRunning));
        // And installing it is noticed while the setting is off.
        let mut f = form(off(), Tailscale::NotFound);
        f.set_found(Tailscale::Installed);
        assert_eq!(f.tailscale_group(), Some(Group::Off));
    }

    #[test]
    fn a_typed_tag_saves_when_it_changed_and_could_be_one() {
        let mut f = form(TailscaleConfig::default(), Tailscale::Running);
        let typed = |f: &mut GeneralForm, text: &str| {
            assert!(f.begin_edit_tag());
            assert_eq!(f.typing(), Some(Typing::TailscaleTag));
            assert_eq!(f.draft_setting(), None, "not a tool's command");
            let draft = f.draft_mut().unwrap();
            draft.clear();
            draft.paste(text);
        };
        typed(&mut f, "tag:shelbi");
        assert!(!f.dirty());
        assert_eq!(f.commit_edit(), None, "already the tag");
        assert_eq!(f.typing(), None);

        typed(&mut f, "my devices");
        assert!(f.dirty());
        assert_eq!(f.commit_edit(), None);
        assert!(f.draft_error().unwrap().contains("letters, numbers and dashes"));
        assert_eq!(f.typing(), Some(Typing::TailscaleTag), "it stays to be fixed");
        f.cancel_edit();
        assert!(f.draft_error().is_none() && !f.dirty());

        typed(&mut f, "my-devices");
        let change = f.commit_edit().unwrap();
        assert_eq!(change, Change::TailscaleTag("tag:my-devices".into()));
        assert_eq!(f.tailscale().tag(), "tag:my-devices", "shown while it saves");
        f.saved_result(Ok(written(&change)));
        assert_eq!(f.tailscale().tag(), "tag:my-devices");
        // Blank goes back to the default, and writes no key.
        typed(&mut f, " ");
        let change = f.commit_edit().unwrap();
        assert_eq!(written(&change).tailscale, TailscaleConfig::default());
    }
}
