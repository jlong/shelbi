//! "Connect with Tailscale SSH" in Settings ▸ General ▸ Tailscale
//! (`tn-ssh-ui`): the switch, the machines' table, and the dialog a change at
//! a machine opens ([`crate::views::ssh_dialog`]). What each row says and can
//! do is the shared model's (`shelbi_app::settings::tailscale_ssh`).
//!
//! ```text
//!  Machine   Offers it                                  Use it
//!  devbox    Yes                                        [ Automatic ⌄ ]
//!  mac2      No                                         [ Turn On… ]
//! ```
//!
//! A pick in the menu saves at once. Turn On… and Turn Off on devbox… only
//! open the dialog: nothing is run at a machine before its own button there.

use std::collections::HashMap;

use gpui::{
    div, prelude::*, px, AnyElement, Context, Entity, FocusHandle, KeyDownEvent, Role, SharedString,
    Subscription, Window,
};
use shelbi_app::settings::tailscale_ssh::{self as ssh, Control, Machine, Pick, SshTable, Turn};

use super::{SettingsEvent, SettingsView};
use crate::elements::controls;
use crate::elements::select::{Select, SelectEvent, SelectGroup, SelectOption, SelectWidth};
use crate::platform::launch::{host_installer, ssh_actions};
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;
use crate::views::settings_ui::table::{Cell, Column, Name, Row, Table, TableState};
use crate::views::settings_ui::{self as ui, CalloutTone};
use crate::views::ssh_dialog::{SshDialogClosed, SshDialogView};

/// The switch's row: its id and selector, and the switch's hover.
const SWITCH: &str = "settings-tailscale-ssh-switch";
/// The table's id, and the prefix of its parts' selectors. A row's control is
/// `settings-tailscale-ssh-<machine id>`.
const TABLE: &str = "settings-tailscale-ssh";
const USE_W: f32 = 150.0;
const OFFERS_W: f32 = 340.0;

/// The part of the settings view that is about Tailscale SSH.
pub(super) struct SshPart {
    pub(super) table: SshTable,
    switch: FocusHandle,
    rows: HashMap<String, RowControl>,
    state: Entity<TableState>,
    dialog: Option<OpenDialog>,
}

/// A row's control.
struct RowControl {
    select: Entity<Select>,
    /// Turn On…'s.
    button: FocusHandle,
    /// What the Select was last given.
    shows: Option<(Machine, bool)>,
    _picked: Subscription,
}

/// The dialog while it's open. Dropping it cancels what it runs, however it
/// closes (a project switch dropping the settings included).
struct OpenDialog {
    view: Entity<SshDialogView>,
    /// What had the keyboard when it opened.
    restore: Option<FocusHandle>,
    _closed: Subscription,
}

impl SshPart {
    pub(super) fn new(cx: &mut Context<SettingsView>) -> SshPart {
        SshPart {
            table: SshTable::default(),
            switch: cx.focus_handle().tab_stop(true),
            rows: HashMap::new(),
            state: cx.new(|cx| TableState::new(TABLE, cx)),
            dialog: None,
        }
    }
}

impl SettingsView {
    /// The dialog, while it's open: the window draws it over everything.
    pub fn ssh_dialog(&self) -> Option<Entity<SshDialogView>> {
        self.ssh.dialog.as_ref().map(|d| d.view.clone())
    }

    /// Flip "Connect with Tailscale SSH" and save it.
    pub(crate) fn toggle_tailscale_ssh(&mut self, cx: &mut Context<Self>) {
        if let Some(change) = self.tools.toggle_tailscale_ssh() {
            self.write_tool(change, cx);
        }
    }

    /// Have what is connected follow a switch that was just saved, off the UI
    /// thread: it runs `ssh`.
    pub(super) fn settle_tailscale(&self, cx: &mut Context<Self>) {
        let actions = ssh_actions(cx);
        cx.background_executor().spawn(async move { actions.settle() }).detach();
    }

    /// Entry `ix` of `id`'s menu was picked.
    fn picked_ssh(&mut self, id: &str, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(machine) = self.ssh.table.machine(id) else { return };
        match machine.picks().get(ix) {
            Some(Pick::Use(choice)) => self.choose_ssh(id, *choice, cx),
            Some(Pick::TurnOff) => self.ask_ssh(id, Turn::Off, window, cx),
            None => {}
        }
        cx.notify();
    }

    fn choose_ssh(&mut self, id: &str, choice: Option<shelbi_state::tailnet::ssh::Use>, cx: &mut Context<Self>) {
        let Some(choice) = self.ssh.table.choose(id, choice) else { return };
        let actions = ssh_actions(cx);
        let write = cx.background_executor().spawn(async move { actions.choose(&choice) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                this.ssh.table.chosen(result);
                this.look_again(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Open the dialog that asks before a change at machine `id`.
    pub(crate) fn ask_ssh(&mut self, id: &str, turn: Turn, window: &mut Window, cx: &mut Context<Self>) {
        let Some(machine) = self.ssh.table.machine(id).filter(|m| m.dimmed().is_none()) else { return };
        // The windows say which shells they have there, this one too, and it
        // can't be asked while it's being updated.
        let (window, this) = (window.window_handle(), cx.weak_entity());
        cx.defer(move |cx| {
            let shells = crate::app::shells_on(&machine.host, cx);
            let _ = window.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| this.open_ssh_dialog(&machine, turn, shells, window, cx));
            });
        });
    }

    fn open_ssh_dialog(
        &mut self,
        machine: &Machine,
        turn: Turn,
        shells: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.ssh.dialog.is_some() || self.machine_form.is_some() {
            return;
        }
        let restore = window.focused(cx);
        let (actions, installer) = (ssh_actions(cx), host_installer(cx));
        let view = cx.new(|cx| SshDialogView::new(machine, turn, shells, actions, installer, window, cx));
        let closed = cx.subscribe_in(&view, window, |this, _, _: &SshDialogClosed, window, cx| {
            this.close_ssh_dialog(window, cx);
        });
        self.ssh.dialog = Some(OpenDialog { view, restore, _closed: closed });
        cx.notify();
    }

    /// The dialog closed: the keyboard goes back where it was, and the table
    /// looks again, since the machine may be another way now.
    fn close_ssh_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dialog) = self.ssh.dialog.take() else { return };
        match dialog.restore {
            Some(handle) => window.focus(&handle, cx),
            None => cx.emit(SettingsEvent::Leave),
        }
        self.look_again(cx);
        cx.notify();
    }

    /// The switch's row.
    pub(super) fn render_ssh_switch(
        &self,
        unread: bool,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let row = ui::row_inline("settings-tailscale-ssh-row", ssh::SSH_LABEL, theme)
            .description(ssh::SSH_HELP)
            .disabled(unread)
            .control(controls::settings_switch(
                SWITCH,
                self.tools.tailscale().ssh(),
                self.ssh.switch.is_focused(window),
                Some(SWITCH.into()),
                theme,
            ));
        let weak = cx.entity().downgrade();
        controls::toggle_row(SWITCH, &self.ssh.switch, unread, row, move |_, cx| {
            let _ = weak.update(cx, |this, cx| this.toggle_tailscale_ssh(cx));
        })
    }

    /// The machines' table and what's said about them under it, while there
    /// are any.
    pub(super) fn render_ssh_table(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let machines = self.ssh.table.machines();
        self.ssh.rows.retain(|id, _| machines.iter().any(|m| &m.id == id));
        if machines.is_empty() {
            return Vec::new();
        }
        let rows = machines
            .iter()
            .map(|m| {
                let cells = vec![
                    Cell::Name(Name::new(m.name.clone())),
                    offers_cell(m.says(), theme),
                    self.ssh_control(m, theme, window, cx),
                ];
                Row::new(m.id.clone(), cells).inert()
            })
            .collect();
        let [machine, offers, use_it] = ssh::COLUMNS;
        let columns = vec![
            Column::name("machine", machine),
            Column::fixed("offers", offers, OFFERS_W),
            Column::fixed("use", use_it, USE_W).wraps_as_control(),
        ];
        let mut out = vec![Table::new(&self.ssh.state, columns).rows(rows).two_line().into_any_element()];
        for m in &machines {
            if let Some(why) = self.ssh.table.refused(&m.id) {
                let id = format!("{TABLE}-refused-{}", m.id);
                out.push(ui::callout(id, CalloutTone::Error, why.to_string(), theme).into_any_element());
            }
            if let Some(link) = m.approval.clone() {
                let open = style::button(
                    format!("{TABLE}-open-{}", m.id),
                    ssh::OPEN_LINK_LABEL,
                    ButtonKind::Secondary,
                    ButtonSize::Small,
                    false,
                    theme,
                )
                .role(Role::Button)
                .aria_label(ssh::OPEN_LINK_LABEL)
                .on_click(move |_, _, cx| crate::links::open_approval(&link, cx));
                let says = shelbi_state::tailnet::ssh::needs_approval(&m.name) + ".";
                let id = format!("{TABLE}-approve-{}", m.id);
                out.push(ui::callout(id, CalloutTone::Warning, says, theme).action(open).into_any_element());
            }
        }
        out.push(
            ui::footnote(ssh::OFF_NOTE, theme)
                .debug_selector(|| "settings-tailscale-ssh-note".into())
                .into_any_element(),
        );
        out
    }

    /// A row's "Use it": the menu, or Turn On….
    fn ssh_control(&mut self, m: &Machine, theme: &Theme, window: &mut Window, cx: &mut Context<Self>) -> Cell {
        let id: SharedString = format!("{TABLE}-{}", m.id).into();
        let control = m.control();
        if control == Control::None {
            return Cell::text("");
        }
        let is_saving = self.ssh.table.is_saving();
        let row = self.ssh.rows.entry(m.id.clone()).or_insert_with(|| {
            let select = cx.new(|cx| {
                let mut select = Select::new(id.clone(), cx);
                select.set_width(SelectWidth::Fixed(USE_W), cx);
                select.set_menu_width(280.0, cx);
                select
            });
            let machine = m.id.clone();
            let picked = cx.subscribe_in(&select, window, move |this, _, event: &SelectEvent, window, cx| {
                if let SelectEvent::Picked(ix) = event {
                    this.picked_ssh(&machine, *ix, window, cx);
                }
            });
            RowControl { select, button: cx.focus_handle().tab_stop(true), shows: None, _picked: picked }
        });
        let why = m.dimmed();
        if control == Control::TurnOn {
            let label = ssh::TURN_ON_LABEL;
            let button = match why {
                Some(why) => {
                    style::disabled_button(id, label, ButtonKind::Secondary, ButtonSize::Small, theme)
                        .tooltip(style::tooltip(why))
                }
                None => {
                    let (by_key, by_click) = (m.id.clone(), m.id.clone());
                    style::button(id, label, ButtonKind::Secondary, ButtonSize::Small, row.button.is_focused(window), theme)
                        .track_focus(&row.button)
                        .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                            let k = &e.keystroke;
                            if !k.modifiers.modified() && matches!(k.key.as_str(), "enter" | "space") {
                                cx.stop_propagation();
                                this.ask_ssh(&by_key, Turn::On, window, cx);
                            }
                        }))
                        .on_click(cx.listener(move |this, _, window, cx| this.ask_ssh(&by_click, Turn::On, window, cx)))
                }
            };
            let button = button.role(Role::Button).aria_label(format!("Turn on Tailscale SSH on {}", m.name));
            return Cell::Element { element: button.into_any_element(), text: label.into() };
        }
        let shows = (m.clone(), is_saving);
        if row.shows.as_ref() != Some(&shows) {
            row.shows = Some(shows);
            let picks = m.picks();
            let option = |pick: &Pick| {
                let option = SelectOption::new(pick.label(&m.name));
                match pick.detail() {
                    Some(detail) => option.detail(detail),
                    None => option,
                }
            };
            let (turn_off, uses): (Vec<&Pick>, Vec<&Pick>) = picks.iter().partition(|p| **p == Pick::TurnOff);
            let mut groups = vec![SelectGroup::new(uses.into_iter().map(option).collect())];
            if !turn_off.is_empty() {
                groups.push(SelectGroup::new(turn_off.into_iter().map(option).collect()).rule_before());
            }
            let selected = picks.iter().position(|p| *p == Pick::Use(m.choice));
            row.select.update(cx, |s, cx| {
                s.set_groups(groups, cx);
                s.set_selected(selected, cx);
                // The trigger is too narrow for what Automatic follows.
                s.set_value(Some(SelectOption::new(ssh::choice_label(m.choice))), cx);
                s.set_enabled(why.is_none(), cx);
                s.set_pending(is_saving, cx);
                s.set_tooltip(why.map(Into::into), cx);
            });
        }
        let element = div().w(px(USE_W)).child(row.select.clone()).into_any_element();
        Cell::Element { element, text: ssh::choice_label(m.choice).into() }
    }
}

/// The answer, and under it what's behind it. A narrow table has it all on one
/// line, as the TUI does.
fn offers_cell(says: String, theme: &Theme) -> Cell {
    let (offers, why) = match says.split_once(" · ") {
        Some((offers, why)) => (offers.to_string(), Some(why.to_string())),
        None => (says.clone(), None),
    };
    let element = div()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .child(div().truncate().type_style(Type::Base).text_color(theme.foreground).child(offers))
        .children(why.map(|why| div().truncate().type_style(Type::Small).text_color(theme.muted).child(why)));
    Cell::Element { element: element.into_any_element(), text: says.into() }
}

#[cfg(any(test, feature = "visual-check"))]
impl SettingsView {
    /// Machine `id`'s menu.
    pub(crate) fn ssh_select(&self, id: &str) -> Option<Entity<Select>> {
        self.ssh.rows.get(id).map(|row| row.select.clone())
    }

    #[cfg(test)]
    pub(crate) fn ssh_table(&self) -> &SshTable {
        &self.ssh.table
    }
}
