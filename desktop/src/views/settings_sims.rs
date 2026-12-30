//! Settings ▸ General ▸ Simulators (`sim-setup`): the same choices as the
//! setup, afterward.
//!
//! ```text
//!  Simulators
//!  How many may run at once                         [ 1 ][ 2 ][ 3 ][ 4 ]
//!  Each one uses 3 to 5 GB of memory, and this Mac has 16 GB. A change
//!  applies to the next simulator that starts.
//!  ✓ idb_companion 1.8.0                                       [ Remove ]
//!    ~/.shelbi/tools/idb_companion-1.8.0
//!  Setup                                        [ Set Up Simulators… ]
//!  These settings apply to every project on this Mac.
//! ```
//!
//! A choice saves at once. What was found is looked at when General opens and
//! after each change, off the UI thread, through [`SimTools`]. Install
//! downloads only on a click, Remove takes away only the copy Shelbi
//! installed, and Set Up Simulators… opens the setup over the window.

use std::path::PathBuf;

use gpui::{div, prelude::*, px, ClickEvent, Context, SharedString};
use shelbi_app::sim_setup::{self as model, Install, LineAction};
use shelbi_state::simulators::SimSetupFacts;

use super::{SettingsEvent, SettingsView};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;
use crate::views::settings_ui as ui;
use crate::views::sim_setup::{limit_choices, line_row, run_install, SimTools};

/// The group's state.
#[derive(Debug, Default)]
pub struct SimsPart {
    /// What the last look found (`None` until one lands).
    pub(super) facts: Option<SimSetupFacts>,
    looking: bool,
    install: Install,
    /// A choice being saved, shown chosen until it lands.
    saving: Option<u32>,
    /// Why the last change failed.
    error: Option<String>,
}

impl SettingsView {
    /// Look at this computer's simulator tools again, off the UI thread.
    pub(crate) fn look_for_sims(&mut self, cx: &mut Context<Self>) {
        let Some(tools) = SimTools::get(cx) else {
            return;
        };
        if self.sims.looking {
            return;
        }
        self.sims.looking = true;
        let gather = tools.gather.clone();
        let look = cx.background_executor().spawn(async move { gather() });
        cx.spawn(async move |this, cx| {
            let facts = look.await;
            this.update(cx, |this, cx| this.sims_found(facts, cx)).ok();
        })
        .detach();
    }

    /// A look landed (a test sets one this way).
    pub(crate) fn sims_found(&mut self, facts: SimSetupFacts, cx: &mut Context<Self>) {
        self.sims.looking = false;
        self.sims.facts = Some(facts);
        cx.notify();
    }

    fn choose_sim_limit(&mut self, n: u32, cx: &mut Context<Self>) {
        let Some(tools) = SimTools::get(cx) else {
            return;
        };
        if self.sims.saving.is_some() {
            return;
        }
        self.sims.saving = Some(n);
        self.sims.error = None;
        let save = tools.save_limit.clone();
        let write = cx.background_executor().spawn(async move { save(n) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                this.sims.saving = None;
                match result {
                    Ok(()) => {
                        if let Some(facts) = &mut this.sims.facts {
                            facts.limit = Some(n);
                        }
                        cx.emit(SettingsEvent::Saved);
                    }
                    Err(e) => this.sims.error = Some(format!("Couldn't save: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn sims_action(&mut self, action: LineAction, cx: &mut Context<Self>) {
        let Some(tools) = SimTools::get(cx) else {
            return;
        };
        match action {
            LineAction::Link { url, .. } => cx.open_url(url),
            LineAction::Install if !self.sims.install.running() => {
                self.sims.install = Install::Downloading;
                self.sims.error = None;
                let (tx, rx) = async_channel::unbounded();
                let done = run_install(&tools, tx, cx);
                cx.spawn(async move |this, cx| {
                    while let Ok(step) = rx.recv().await {
                        if this.update(cx, |this, cx| {
                            this.sims.install = step;
                            cx.notify();
                        })
                        .is_err()
                        {
                            return;
                        }
                    }
                    let result = done.await;
                    this.update(cx, |this, cx| {
                        this.sims.install = match result {
                            Ok(_) => Install::Idle,
                            Err(e) => Install::Failed(e),
                        };
                        this.look_for_sims(cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
            LineAction::Install => {}
            LineAction::Remove => {
                let remove = tools.remove.clone();
                let work = cx.background_executor().spawn(async move { remove() });
                cx.spawn(async move |this, cx| {
                    let result = work.await;
                    this.update(cx, |this, cx| {
                        if let Err(e) = result {
                            this.sims.error = Some(format!("Couldn't remove it: {e}"));
                        }
                        this.look_for_sims(cx);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// The Simulators group.
    pub(super) fn render_sims(&self, unread: bool, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let facts = self.sims.facts.as_ref();
        let chosen = self.sims.saving.or_else(|| facts.and_then(|f| f.limit));
        let weak = cx.entity().downgrade();
        let choices = limit_choices("settings-sims-limit", chosen, false, !unread && self.sims.saving.is_none(), theme, move |n, _, cx| {
            let _ = weak.update(cx, |this, cx| this.choose_sim_limit(n, cx));
        });
        let help = match chosen {
            Some(_) => format!("{} {}", model::memory_note(facts.and_then(|f| f.memory)), model::APPLIES),
            None => model::NOT_SET_UP.to_string(),
        };
        let limit = ui::row_inline("settings-sims-limit-row", model::LIMIT_LABEL, theme)
            .disabled(unread)
            .description(SharedString::from(help))
            .control(choices);
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let companion = facts
            .map(|f| model::lines(f, &self.sims.install, home.as_deref(), true))
            .unwrap_or_default()
            .into_iter()
            .map(|line| {
                let (row, action) = line_row("settings-sims", &line, false, theme);
                let action = action.zip(line.action.clone()).map(|(button, what)| {
                    button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.sims_action(what.clone(), cx)))
                });
                div().px(px(16.0)).py(px(12.0)).child(row.children(action))
            });
        let open = style::button("settings-sims-set-up", model::OPEN_AGAIN, ButtonKind::Secondary, ButtonSize::Small, false, theme)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(SettingsEvent::OpenSimSetup)));
        let set_up = ui::row_inline("settings-sims-set-up-row", model::SET_UP_LABEL, theme)
            .disabled(unread)
            .description(model::SET_UP_HELP)
            .control(open);
        let error = self.sims.error.clone().map(|e| {
            div().debug_selector(|| "settings-sims-error".into()).type_style(Type::Small).text_color(theme.error).child(e)
        });
        ui::section("settings-general-sims", theme)
            .title(model::GROUP_TITLE)
            .child(ui::card("settings-general-sims-card", theme).child(limit).children(companion).child(set_up))
            .children(error)
            .footnote(model::SCOPE_NOTE)
    }
}
