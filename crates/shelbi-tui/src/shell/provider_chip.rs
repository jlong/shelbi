//! The provider chip at the top right of a session's main area
//! (`agent-provider-switcher`): what the shown session runs on
//! (`Claude Code · Opus ▾`), over the Orchestrator view, a working
//! workspace's agent and a review's Review agent. A click on it opens the
//! Switch provider dialog for that session
//! (`crate::overlay::orchestrator_switch`).
//!
//! One chip per shown session: it is rebuilt when the main area moves to
//! another project's or another workspace's session (never reused), and
//! follows the issue and agent its workspace's row names. What it names is
//! read off the input loop ([`ProviderChip::poll`]).

use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};

use ratatui::{buffer::Buffer, layout::Rect, style::Style};
use shelbi_app::orchestrator_switch::{SwitchState, Target};
use shelbi_state::agents_config::AgentsConfig;

use crate::overlay::orchestrator_switch::Worker;
use crate::theme::palette;

/// The chip's text after the label.
const CHEVRON: &str = " ▾";

/// The chip of the session the main area shows.
pub(crate) struct ProviderChip {
    state: SwitchState,
    worker: Box<dyn Worker>,
    tx: Sender<Result<AgentsConfig, String>>,
    rx: Receiver<Result<AgentsConfig, String>>,
    /// Where it was last painted, for clicks.
    pub(crate) rect: Option<Rect>,
}

impl ProviderChip {
    /// The chip for `target`'s session in `project`, read on `worker`.
    pub(crate) fn new(project: &str, target: Target, worker: Box<dyn Worker>) -> ProviderChip {
        let (tx, rx) = channel();
        let chip = ProviderChip { state: SwitchState::for_target(project, target), worker, tx, rx, rect: None };
        chip.reload();
        chip
    }

    pub(crate) fn project(&self) -> &str {
        self.state.project()
    }

    pub(crate) fn target(&self) -> &Target {
        self.state.target()
    }

    /// This chip is `target`'s session's in `project`: the same project and
    /// the same session (the orchestrator, or the same workspace).
    pub(crate) fn is_for(&self, project: &str, target: &Target) -> bool {
        self.project() == project && self.target().workspace() == target.workspace()
    }

    /// The workspace moved to another issue or agent: follow it.
    pub(crate) fn set_target(&mut self, target: Target) {
        if &target != self.state.target() {
            self.state.set_target(target);
            self.reload();
        }
    }

    /// Read what the session runs on again (after a switch, or a failed one).
    pub(crate) fn reload(&self) {
        let project = self.state.project().to_string();
        let tx = self.tx.clone();
        self.worker.run(Box::new(move || {
            let _ = tx.send(AgentsConfig::load(&project).map_err(|e| e.to_string()));
        }));
    }

    /// Fold in finished reads; whether the label changed.
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.rx.try_recv() {
                Ok(read) => {
                    let before = self.state.chip();
                    self.state.loaded(read);
                    changed |= self.state.chip() != before;
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return changed,
            }
        }
    }

    /// The chip's text, once read: `Claude Code · Opus ▾`.
    pub(crate) fn label(&self) -> Option<String> {
        self.state.chip().map(|chip| format!("{chip}{CHEVRON}"))
    }

    /// Paint it on `area`'s top row, flush right with one column of
    /// margin, and remember where for clicks. Nothing until it's read.
    pub(crate) fn render(&mut self, buf: &mut Buffer, area: Rect) {
        self.rect = None;
        let Some(label) = self.label() else {
            return;
        };
        let text = format!(" {label} ");
        let width = crate::panel::display_width(&text) as u16;
        if area.height == 0 || area.width < width + 2 {
            return;
        }
        let rect = Rect { x: area.right() - width - 1, y: area.y, width, height: 1 };
        let p = palette();
        let style = Style::default().fg(p.foreground).bg(p.dialog_control);
        buf.set_style(rect, style);
        buf.set_string(rect.x, rect.y, &text, style);
        self.rect = Some(rect);
    }

    /// A click at (`col`, `row`) lands on it.
    pub(crate) fn hit(&self, col: u16, row: u16) -> bool {
        self.rect.is_some_and(|r| crate::panel::in_rect(r, col, row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct InPlace;
    impl Worker for InPlace {
        fn run(&self, job: Box<dyn FnOnce() + Send>) {
            job();
        }
    }

    fn home(tag: &str) -> shelbi_app::settings::agents::fixture::Home {
        let lock = crate::test_support::ENV_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        shelbi_app::settings::agents::fixture::Home::new(&format!("tui-chip-{tag}"), "chip", lock)
    }

    fn alpha(task: &str) -> Target {
        Target::Workspace { workspace: "alpha".into(), agent: "developer".into(), task: task.into() }
    }

    #[test]
    fn the_chip_names_the_sessions_runner_and_takes_clicks_where_it_drew() {
        let _home = home("draw");
        let mut chip = ProviderChip::new("chip", alpha("t-1"), Box::new(InPlace));
        assert!(chip.poll());
        assert_eq!(chip.label().as_deref().map(|l| l.starts_with("Claude Code")), Some(true));
        let area = Rect::new(10, 2, 80, 20);
        let mut buf = Buffer::empty(Rect::new(0, 0, 100, 30));
        chip.render(&mut buf, area);
        let rect = chip.rect.expect("drawn");
        assert_eq!((rect.y, rect.right()), (2, 89), "top row, one column in from the right");
        assert!(chip.hit(rect.x, 2) && !chip.hit(rect.x, 3));
    }

    /// Over session text the chip owns every cell it covers: its own
    /// symbols on a solid fill, never a session glyph or an unset bg.
    #[test]
    fn the_chip_paints_a_solid_fill_over_session_text() {
        let _home = home("solid");
        let mut chip = ProviderChip::new("chip", alpha("t-1"), Box::new(InPlace));
        chip.poll();
        let area = Rect::new(0, 0, 60, 4);
        let mut buf = Buffer::empty(area);
        for y in 0..area.height {
            buf.set_string(0, y, "x".repeat(area.width as usize), Style::default());
        }
        chip.render(&mut buf, area);
        let rect = chip.rect.expect("drawn");
        let painted: String = (rect.x..rect.right()).map(|x| buf[(x, rect.y)].symbol().to_string()).collect();
        assert_eq!(painted, format!(" {} ", chip.label().unwrap()), "no session glyph left under it");
        let fill = palette().dialog_control;
        assert!(fill != ratatui::style::Color::Reset);
        assert!((rect.x..rect.right()).all(|x| buf[(x, rect.y)].bg == fill), "a solid fill on every cell");
    }

    #[test]
    fn the_chip_follows_its_workspace_and_its_override() {
        let _home = home("override");
        let over = shelbi_state::session_runner::WorkspaceSessionRunner {
            task: "t-1".into(),
            agent: "developer".into(),
            runner: shelbi_core::RunnerKind::Codex,
            model: None,
        };
        shelbi_state::session_runner::write_workspace_session_runner("chip", "alpha", &over).unwrap();
        let mut chip = ProviderChip::new("chip", alpha("t-1"), Box::new(InPlace));
        chip.poll();
        assert_eq!(chip.label().as_deref(), Some("Codex ▾"));
        assert!(chip.is_for("chip", &alpha("t-2")), "the same workspace");
        assert!(!chip.is_for("chip", &Target::Orchestrator) && !chip.is_for("other", &alpha("t-1")));
        // The next issue starts on the Developer default.
        chip.set_target(alpha("t-2"));
        chip.poll();
        assert_eq!(chip.label().as_deref().map(|l| l.starts_with("Claude Code")), Some(true));
    }
}
