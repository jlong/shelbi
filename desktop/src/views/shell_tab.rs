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
//! project tab. Each pane is a local Shelbi session named `/pane/<id>`, kept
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
//! it (`crate::app`'s `rename_host`). The label is saved with the layout.
//!
//! Tests set where a shell opens ([`TestShellPlaces`]) and the panes' fakes
//! (`crate::panes::TestPanes`); with none set a test window runs no shell at
//! all.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gpui::App;
use shelbi_app::launch::shell::{ShellPlace, ShellSpec};
use shelbi_app::panes::{LaunchKind, PaneLaunch};

use crate::project_tabs::shell_tab_id;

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

/// One open shell tab: what its tab says. Its panes are the window's
/// `PaneSet` for the tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellTab {
    label: String,
}

impl ShellTab {
    /// A tab for `spec`'s shell.
    pub fn for_spec(spec: &ShellSpec) -> ShellTab {
        // A test's names the same shell on every machine.
        #[cfg(test)]
        let spec = &ShellSpec {
            shell: "/bin/zsh".into(),
            ..spec.clone()
        };
        ShellTab { label: spec.label() }
    }

    /// A restored tab, saying `label`.
    pub fn labelled(label: impl Into<String>) -> ShellTab {
        ShellTab { label: label.into() }
    }

    /// What its tab says: the shell's name, or the one the user gave it.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// The user renamed it. The name is theirs from then on: nothing the
    /// shell or a program in it does (a terminal title) changes it.
    pub fn rename(&mut self, name: String) {
        self.label = name;
    }

    /// Its first pane: a Shell in `spec`'s folder.
    pub fn first_pane(spec: &ShellSpec) -> PaneLaunch {
        PaneLaunch {
            kind: LaunchKind::Shell,
            dir: spec.cwd.clone(),
        }
    }
}
