//! A shell tab (`desktop-open-shell`): the New tab's Open Shell turns the tab
//! into a plain login shell (the user's `$SHELL`, in their home folder).
//! The command palette's Open shell commands (`desktop-palette-open-shell`)
//! open one in a new tab beside the others: in the home folder, the current
//! project's root or the selected workspace's worktree ([`ShellPlace`],
//! found off the UI thread by [`spec_at`]). One opened somewhere says where
//! on its tab (`zsh · alpha`).
//!
//! It is no project and needs no daemon. Since `sp-desktop-restore` it is a
//! tab of split panes with no main pane (`Plans/split-panes.md` 2.4): its
//! first pane is a Shell pane in the shell's folder, and it splits like a
//! project tab. Each pane is a Shelbi session on the tab's machine named `/pane/<id>`, kept
//! by the window's [`crate::panes::PaneSet`] for the tab, attached the whole
//! time the tab is open, shown or not, so a shell's exit is seen wherever
//! the window is: a pane closes on its clean exit, and the tab with its last
//! pane. Closing the tab (its `×`, ⌘W on its last pane) ends its panes'
//! sessions. Quitting the app (⌘Q) doesn't: the window saves the tab's
//! layout (`WindowState::shell_tabs`), and the next launch brings the tab
//! back with its panes reattached.
//!
//! The tab bar draws a shell's tab with the terminal mark where a project's
//! has its dot, labelled with the shell's name (`zsh`) until the user renames
//! it (`crate::app`'s `rename_host`). The label is saved with the layout, and
//! whether the user gave it. While a program is in front of the focused
//! pane's shell, the tab has its mark, and its name unless the user named the
//! tab (`shell-app-titles`, the window's `shell_face`).
//!
//! In a window on another machine the shell opens on that machine
//! (`remote-shells`, `crate::app`'s `far_shells`): the tab is the same, and
//! until its machine is up it has no panes yet ([`Waiting`]).
//!
//! Tests set where a shell opens ([`TestShellPlaces`]) and the panes' fakes
//! (`crate::panes::TestPanes`); with none set a test window runs no shell at
//! all.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui::App;
use shelbi_app::launch::machines::MachineId;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};
use shelbi_app::panes::{LaunchKind, PaneId, PaneLaunch};

use crate::project_tabs::shell_tab_id;
use crate::window_state::SavedShellTab;

/// What a new shell's tab says until its machine names the shell.
pub const UNKNOWN_SHELL: &str = "Shell";

/// Where a test's shells open: what [`spec_at`] answers in place of the
/// project's config.
#[cfg(test)]
pub struct TestShellPlaces(pub SpecAt);

#[cfg(test)]
impl gpui::Global for TestShellPlaces {}

/// Finds a shell's [`ShellSpec`] at a place in a project: blocking (a config
/// read), so it runs off the UI thread.
pub type SpecAt = Arc<dyn Fn(Option<&str>, &ShellPlace) -> Result<ShellSpec, String> + Send + Sync>;

/// How to find the shell for a place in a project: a test's, else from the
/// project's config ([`ShellSpec::at`]).
pub fn spec_at(cx: &App) -> SpecAt {
    #[cfg(test)]
    if let Some(t) = cx.try_global::<TestShellPlaces>() {
        return t.0.clone();
    }
    let _ = cx;
    Arc::new(ShellSpec::at)
}

/// A fresh shell tab's id, unique across the app's windows.
pub fn next_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    shell_tab_id(NEXT.fetch_add(1, Ordering::Relaxed))
}

/// What a shell tab on another machine waits for that machine to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Waiting {
    /// Open a new login shell at `place` in `project` there (empty for the
    /// home folder).
    Open {
        project: String,
        place: ShellPlace,
        /// It took the New tab's place: it gives it back if no shell opens.
        from_new_tab: bool,
        /// The machine is being asked where that is.
        asking: bool,
    },
    /// Bring the tab's panes back as they were saved.
    Restore(Box<SavedShellTab>),
}

/// One open shell tab: its machine, and what its tab says. Its panes are the
/// window's `PaneSet` for the tab, once its machine is up.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellTab {
    label: String,
    /// The user gave it its label.
    named: bool,
    /// Where its shells run: the machine whose tab set it is in.
    machine: MachineId,
    /// It has no panes yet, and this is why (never on this Mac).
    waiting: Option<Waiting>,
    /// The panes that are its machine's own, open in the app there.
    there: BTreeSet<PaneId>,
}

impl ShellTab {
    /// A tab on this Mac for `spec`'s shell.
    pub fn for_spec(spec: &ShellSpec) -> ShellTab {
        // A test's names the same shell on every machine.
        #[cfg(test)]
        let spec = &ShellSpec {
            shell: "/bin/zsh".into(),
            ..spec.clone()
        };
        ShellTab::labelled(spec.label())
    }

    /// A restored tab on this Mac, saying `label`.
    pub fn labelled(label: impl Into<String>) -> ShellTab {
        ShellTab {
            label: label.into(),
            named: false,
            machine: MachineId::Local,
            waiting: None,
            there: BTreeSet::new(),
        }
    }

    /// `saved`, back on this Mac.
    pub fn restored(saved: &SavedShellTab) -> ShellTab {
        ShellTab { named: saved.is_named(), ..ShellTab::labelled(&saved.label) }
    }

    /// A tab on `machine`, another one, that waits for it. Until a new
    /// shell's machine says which shell it is, the tab says Shell.
    pub fn waiting(machine: MachineId, waiting: Waiting) -> ShellTab {
        let (label, named, there) = match &waiting {
            Waiting::Open { .. } => (UNKNOWN_SHELL.to_string(), false, BTreeSet::new()),
            Waiting::Restore(saved) => (saved.label.clone(), saved.is_named(), saved.there.clone()),
        };
        ShellTab {
            label,
            named,
            machine,
            waiting: Some(waiting),
            there,
        }
    }

    /// The panes that are its machine's own: open in the Shelbi app there,
    /// where they stay when this window closes or the app quits. None in a
    /// tab opened from here.
    pub fn there(&self) -> &BTreeSet<PaneId> {
        &self.there
    }

    /// It is `saved`, as its machine has it now. A name the user gave it here
    /// stands unless they gave it another one there.
    pub fn is_theirs(&mut self, saved: &SavedShellTab) {
        self.there = saved.there.clone();
        if saved.is_named() || !self.named {
            self.label = saved.label.clone();
            self.named = saved.is_named();
        }
    }

    pub fn machine(&self) -> &MachineId {
        &self.machine
    }

    /// What it waits for its machine to do, while it has no panes.
    pub fn waits_for(&self) -> Option<&Waiting> {
        self.waiting.as_ref()
    }

    /// It waits, and its machine isn't being asked already.
    pub fn is_ready_to_ask(&self) -> bool {
        match &self.waiting {
            Some(Waiting::Open { asking, .. }) => !asking,
            Some(Waiting::Restore(_)) => true,
            None => false,
        }
    }

    /// Its machine is up: what to ask it, once.
    pub fn ask(&mut self) -> Option<Waiting> {
        if let Some(Waiting::Open { asking, .. }) = &mut self.waiting {
            *asking = true;
        }
        self.waiting.clone()
    }

    /// Its machine went away before it answered: it can be asked again.
    pub fn asked(&mut self) {
        if let Some(Waiting::Open { asking, .. }) = &mut self.waiting {
            *asking = false;
        }
    }

    /// It has its panes, and says `label` unless the user named it.
    pub fn opened(&mut self, label: String) {
        self.waiting = None;
        if !self.named {
            self.label = label;
        }
    }

    /// Its machine was let go: it waits for `waiting`.
    pub fn wait_for(&mut self, waiting: Waiting) {
        self.waiting = Some(waiting);
    }

    /// What its tab says with no program in front: the shell's name, or the
    /// one the user gave it.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The user gave it its name: nothing else changes it.
    pub fn is_named(&self) -> bool {
        self.named
    }

    /// The user renamed it. The name is theirs from then on: nothing the
    /// shell or a program in it does (a terminal title) changes it.
    pub fn rename(&mut self, name: String) {
        self.label = name;
        self.named = true;
    }

    /// Its first pane: a Shell in `spec`'s folder.
    pub fn first_pane(spec: &ShellSpec) -> PaneLaunch {
        PaneLaunch {
            kind: LaunchKind::Shell,
            dir: spec.cwd.clone(),
        }
    }
}
