//! The Tailnet button in an SSH host field and its menu
//! (`tn-picker-desktop`, `Plans/tailnet-machines.md` sections 5 and 7): the
//! machines on the user's tailnet, for Add machine and the Connect dialog.
//!
//! The view that has the field owns a [`TailnetMenu`], puts its
//! [`button`](TailnetMenu::button) inside the field and its
//! [`menu`](TailnetMenu::menu) beside it, hands it the keys first
//! ([`TailnetMenu::key`]), and fills its own field when a machine is picked.
//! What's listed and what a key does is `shelbi_app::launch::tailnet_picker`'s.
//!
//! The machines are read when the form opens and again while it stays open,
//! off the UI thread ([`watch_peers`]). Until there are some, and for everyone
//! without Tailscale, there's no button.

use std::sync::Arc;

use chrono::Utc;
use gpui::{
    deferred, div, prelude::*, px, relative, AnyElement, ClickEvent, Context, Div, EventEmitter, MouseDownEvent, MouseMoveEvent, Role,
    SharedString, Stateful, Task,
};
use shelbi_app::launch::tailnet_peers::{others_start, OTHER_MACHINES_HEADING};
use shelbi_app::launch::tailnet_picker::{look_again, PickerKey, TailnetPicker, TAILNET_LABEL};
use shelbi_app::launch::{Dot, TailnetPeer};
use shelbi_state::keymap::KeyChord;
use shelbi_state::tailnet::PeerState;

use super::launch::machine_dot;
use crate::elements::controls;
use crate::elements::placed::{placed, MenuScroll};
use crate::platform::launch::PeersFn;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The button's room inside the field's right edge.
pub const BUTTON_W: f32 = 92.0;
/// The menu's, then a row's: the Select's.
const MENU_MAX_H: f32 = 320.0;
const MENU_RADIUS: f32 = 8.0;
const ROW_RADIUS: f32 = 6.0;
/// The OS and the mark, each in a column.
const OS_W: f32 = 48.0;
const MARK_W: f32 = 44.0;

/// Read the machines with `peers` now, then again for as long as the task is
/// kept, and hand each reading to `heard`.
pub fn watch_peers<V: 'static>(
    peers: Arc<PeersFn>,
    heard: fn(&mut V, Vec<TailnetPeer>, &mut Context<V>),
    cx: &mut Context<V>,
) -> Task<()> {
    cx.spawn(async move |this, cx| loop {
        let peers = peers.clone();
        let read = cx.background_executor().spawn(async move { peers() }).await;
        let wait = look_again(&read);
        if this.update(cx, |this, cx| heard(this, read, cx)).is_err() {
            return;
        }
        cx.background_executor().timer(wait).await;
    })
}

/// What the pointer did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TailnetEvent {
    /// The button was clicked: the keyboard belongs in the field.
    Clicked,
    Picked(TailnetPeer),
}

pub struct TailnetMenu {
    picker: TailnetPicker,
    /// The field, which the menu hangs from.
    anchor: style::Anchor,
    scroll: MenuScroll,
    _reading: Task<()>,
}

impl EventEmitter<TailnetEvent> for TailnetMenu {}

impl TailnetMenu {
    pub fn new(peers: Arc<PeersFn>, cx: &mut Context<Self>) -> Self {
        TailnetMenu {
            picker: TailnetPicker::default(),
            anchor: style::Anchor::default(),
            scroll: MenuScroll::default(),
            _reading: watch_peers(peers, Self::set_peers, cx),
        }
    }

    fn set_peers(&mut self, peers: Vec<TailnetPeer>, cx: &mut Context<Self>) {
        self.picker.set_peers(peers);
        cx.notify();
    }

    pub fn picker(&self) -> &TailnetPicker {
        &self.picker
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.picker.toggle();
        cx.notify();
    }

    /// A key, before the form has it ([`TailnetPicker::key`]).
    pub fn key(&mut self, chord: KeyChord, cx: &mut Context<Self>) -> Option<PickerKey> {
        let was_open = self.picker.is_open();
        let taken = self.picker.key(chord);
        if was_open {
            cx.notify();
        }
        taken
    }

    /// The button, for the field's right edge.
    pub fn button(&self, ring: bool, theme: &Theme, cx: &mut Context<Self>) -> Stateful<Div> {
        let content = ButtonContent::label(TAILNET_LABEL).dropdown();
        style::content_button("tailnet-button", content, ButtonKind::Secondary, ButtonSize::Small, ring, theme)
            .role(Role::Button)
            .aria_label("Choose a machine on your tailnet")
            .aria_expanded(self.picker.is_open())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.toggle(cx);
                cx.emit(TailnetEvent::Clicked);
            }))
    }

    /// `field` with the menu hanging from it.
    pub fn under(&self, field: impl IntoElement, theme: &Theme, cx: &mut Context<Self>) -> Div {
        div()
            .relative()
            .w_full()
            .child(field)
            .child(style::anchor_probe(&self.anchor))
            .children(self.menu(theme, cx))
    }

    fn menu(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let others = others_start(self.picker.peers());
        let highlighted = self.picker.highlighted();
        // The heading is one of the list's children.
        self.scroll.follow(highlighted.map(|row| row + usize::from(others.is_some_and(|at| row >= at))));
        if !self.picker.is_open() {
            return None;
        }
        let now = Utc::now();
        let mut rows: Vec<AnyElement> = Vec::new();
        for (row, peer) in self.picker.peers().iter().enumerate() {
            if others == Some(row) {
                rows.push(
                    div()
                        .debug_selector(|| "tailnet-others".into())
                        .flex_none()
                        .px(px(8.0))
                        .pt(px(8.0))
                        .pb(px(4.0))
                        .type_style(Type::XSmall)
                        .text_color(theme.muted)
                        .child(OTHER_MACHINES_HEADING)
                        .into_any_element(),
                );
            }
            rows.push(self.row(row, peer, highlighted == Some(row), now, theme, cx).into_any_element());
        }
        let list = div()
            .id("tailnet-menu")
            .debug_selector(|| "tailnet-menu".into())
            .role(Role::ListBox)
            .aria_label("Machines on your tailnet")
            .flex()
            .flex_col()
            .p(px(4.0))
            .max_h(px(MENU_MAX_H))
            .bg(theme.raised)
            .rounded(px(MENU_RADIUS))
            .shadow(style::select_shadow(theme))
            .type_style(Type::Small)
            .text_color(theme.foreground)
            .overflow_y_scroll()
            .track_scroll(self.scroll.handle())
            .occlude()
            .children(rows);
        let list = placed(&self.anchor, list).match_width().on_dismiss(cx.listener(|this, _: &MouseDownEvent, _, cx| {
            this.picker.close();
            cx.notify();
        }));
        Some(deferred(list).with_priority(2).into_any_element())
    }

    /// A machine: its dot, name, OS, the host a pick types, and its mark, with
    /// when it was last seen on a line of its own while it's offline.
    fn row(
        &self,
        row: usize,
        peer: &TailnetPeer,
        highlighted: bool,
        now: chrono::DateTime<Utc>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dot = match peer.state {
            PeerState::Online => Dot::Green,
            PeerState::Offline | PeerState::Unknown => Dot::Hollow,
        };
        let id: SharedString = format!("tailnet-peer-{row}").into();
        let base = match peer.added {
            true => {
                let selector = id.clone();
                div().id(id.clone()).debug_selector(move || selector.to_string()).px(px(8.0)).rounded(px(ROW_RADIUS)).opacity(0.4)
            }
            false => style::select_row(id.clone(), highlighted, theme)
                // A move, so rows scrolled under a still pointer don't take the
                // keyboard's place.
                .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                    if this.picker.highlighted() != Some(row) {
                        this.picker.point_at(row);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    if let Some(peer) = this.picker.pick(row) {
                        cx.emit(TailnetEvent::Picked(peer));
                    }
                    cx.notify();
                })),
        };
        let line = div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .w_full()
            .child(div().flex_1().min_w_0().truncate().child(peer.name.clone()))
            .child(div().flex_none().w(px(OS_W)).text_color(theme.muted).child(peer.os_label().to_string()))
            .child(controls::mono(div().flex_none().w(relative(0.44)).truncate()).text_color(theme.muted).child(peer.host.clone()))
            .child(
                div()
                    .debug_selector(move || format!("tailnet-mark-{row}"))
                    .flex_none()
                    .w(px(MARK_W))
                    .text_right()
                    .text_color(theme.muted)
                    .children(peer.mark()),
            );
        let offline = peer.offline().map(|offline| {
            div()
                .debug_selector(move || format!("tailnet-offline-{row}"))
                .text_color(theme.muted)
                .child(offline.short(now))
        });
        base.role(Role::ListBoxOption)
            .aria_label(peer.spoken(now))
            .aria_selected(highlighted)
            .flex()
            .flex_none()
            .items_start()
            .gap(px(8.0))
            .h_auto()
            .py(px(5.0))
            .child(machine_dot(format!("{id}-dot"), dot, theme).size(px(18.0)))
            .child(div().flex().flex_col().flex_1().min_w_0().child(line).children(offline))
    }
}
