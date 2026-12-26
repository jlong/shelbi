//! The dialog that turns Tailscale SSH on or off at a machine (`tn-ssh-ui`),
//! opened from Settings ▸ General ▸ Tailscale. It asks first, naming the
//! command, then runs the change and shows how far it is, the link to approve
//! or, when it can't be done from here, the steps and the policy's rule with
//! Copy on each.
//!
//! What it says and does is the shared model's
//! ([`shelbi_app::settings::tailscale_ssh::SshDialog`]); this paints it. The
//! change runs on a thread of its own: it can wait ten minutes for an
//! approval. **Dropping this view cancels it**, and the machine then changes
//! back, so closing the settings, the window or the app never leaves it half
//! done.
//!
//! Keys: Tab and the arrows move, Return and Space press, Esc does what Cancel
//! or Close does. They start on Cancel when it asks.

use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, ClipboardItem, Context, Div, Entity, EventEmitter, FocusHandle,
    Focusable, Pixels, Role, ScrollHandle, Subscription, Window,
};
use shelbi_app::launch::setup::{HostInstaller, SetupPress};
use shelbi_app::settings::tailscale_ssh::{
    self as ssh, rules, Machine, Phase, Place, Press, Pressed, SshActions, SshDialog, Turn, View,
};
use shelbi_state::keymap::{Key as Code, KeyChord, Mods};

use super::host_setup;
use super::settings_ui as ui;
use crate::assets::{heroicon, icons};
use crate::elements::{controls, spinner};
use crate::keys::chord_from_keystroke;
use crate::theme::style::{self, ButtonContent, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The dialog's id, and the prefix of its parts' selectors.
const ID: &str = "ssh-dialog";
/// Between the paragraphs of one part.
const GAP: f32 = 8.0;
/// A bullet's or a step number's least width.
const MARK_W: f32 = 14.0;

/// The dialog is done with: take it away (which drops it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SshDialogClosed;

pub struct SshDialogView {
    ssh: SshDialog,
    /// Its revision when the keys' place was chosen.
    revision: u64,
    at: Place,
    focus: FocusHandle,
    scroll: ScrollHandle,
    /// Scroll to the keys' place when it's next drawn.
    reveal: bool,
    copied: Option<usize>,
    _keys: Subscription,
}

impl SshDialogView {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        machine: &Machine,
        turn: Turn,
        shells: usize,
        actions: Arc<dyn SshActions>,
        installer: Arc<dyn HostInstaller>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // One waiting wake says everything: the dialog is read whole.
        let (tx, rx) = async_channel::bounded(1);
        let changed = Arc::new(move || {
            let _ = tx.try_send(());
        });
        // A test's executor has to know of everything that runs.
        let executor = cx.background_executor().clone();
        let spawn: shelbi_app::launch::setup::Spawn = match cfg!(any(test, feature = "visual-check")) {
            true => Arc::new(move |job| executor.spawn(async move { job() }).detach()),
            false => shelbi_app::launch::setup::spawn_thread(),
        };
        let ssh = SshDialog::ask(machine, turn, shells, actions, installer, spawn, changed);
        cx.spawn(async move |this, cx| loop {
            let executor = cx.background_executor().clone();
            host_setup::turn(&rx, &executor).await;
            if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                return;
            }
        })
        .detach();

        let this_window = window.window_handle();
        let me = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != this_window {
                return;
            }
            let Some(chord) = chord_from_keystroke(&event.keystroke) else { return };
            if me.update(cx, |this, cx| this.key(chord, window, cx)).unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let at = ssh.view().first_place();
        SshDialogView {
            revision: ssh.revision(),
            ssh,
            at,
            focus,
            scroll: ScrollHandle::new(),
            reveal: false,
            copied: None,
            _keys: keys,
        }
    }

    #[cfg(test)]
    pub fn view(&self) -> View {
        self.ssh.view()
    }

    /// Show `phase`.
    #[cfg(any(test, feature = "visual-check"))]
    pub fn stage(&mut self, phase: Phase, cx: &mut Context<Self>) {
        self.ssh.stage(phase);
        self.poll(cx);
    }

    /// What the dialog runs may have moved on.
    fn poll(&mut self, cx: &mut Context<Self>) {
        self.ssh.tick();
        let revision = self.ssh.revision();
        if revision == self.revision {
            return;
        }
        self.revision = revision;
        self.at = self.ssh.view().place_after(self.at);
        self.copied = None;
        self.scroll.set_offset(Default::default());
        cx.notify();
    }

    /// A key while the dialog has them (a palette opened over it keeps its
    /// own). `false` lets it through.
    fn key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.focus.is_focused(window) {
            return false;
        }
        let is_bare = chord.mods == Mods::NONE;
        match chord.code {
            Code::Esc if is_bare => {
                let pressed = self.ssh.escape();
                self.pressed(pressed, cx);
            }
            Code::Enter | Code::Char(' ') if is_bare => self.press(self.at, cx),
            Code::Tab | Code::Right | Code::Down if is_bare => self.step(true),
            Code::Left | Code::Up if is_bare => self.step(false),
            Code::Tab | Code::BackTab if chord.mods == Mods::SHIFT || chord.code == Code::BackTab => self.step(false),
            _ => return false,
        }
        cx.notify();
        true
    }

    fn step(&mut self, forward: bool) {
        let places = self.ssh.view().places();
        if places.is_empty() {
            return;
        }
        let by = if forward { 1 } else { places.len() - 1 };
        let at = places.iter().position(|p| *p == self.at);
        self.at = at.map_or(places[0], |at| places[(at + by) % places.len()]);
        self.reveal = true;
    }

    /// `place` was clicked, or has the keys and Return was pressed.
    fn press(&mut self, place: Place, cx: &mut Context<Self>) {
        self.at = place;
        match place {
            Place::Press(press) => {
                let pressed = self.ssh.press(press);
                self.pressed(pressed, cx);
            }
            Place::Copy(ix) => {
                if let Some(text) = self.ssh.view().copies().into_iter().nth(ix) {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    self.copied = Some(ix);
                }
            }
            Place::Policy => cx.open_url(ssh::ACCESS_CONTROLS),
        }
        cx.notify();
    }

    fn pressed(&mut self, pressed: Pressed, cx: &mut Context<Self>) {
        match pressed {
            Pressed::Stay => self.poll(cx),
            Pressed::Close => cx.emit(SshDialogClosed),
            Pressed::Open(link) => cx.open_url(&link),
            Pressed::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
        }
    }
}

impl EventEmitter<SshDialogClosed> for SshDialogView {}

impl Focusable for SshDialogView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The scrim over the whole window with the dialog centered over the main
/// area, `main_left` from the window's left edge. A press on the scrim does
/// nothing, and none reaches the window under it.
pub fn render_layer(dialog: Entity<SshDialogView>, main_left: Pixels, theme: &Theme) -> AnyElement {
    ui::scrim("ssh-dialog-layer", theme)
        .pl(main_left + px(ui::SCRIM_PAD))
        .font_family("Geist")
        .type_style(Type::Base)
        .child(dialog)
        .into_any_element()
}

/// A button's id.
fn press_id(press: Press) -> &'static str {
    match press {
        Press::Cancel => "ssh-dialog-cancel",
        Press::Confirm => "ssh-dialog-confirm",
        Press::OpenLink => "ssh-dialog-open-link",
        Press::TryAgain => "ssh-dialog-try-again",
        Press::CheckAgain => "ssh-dialog-check-again",
        Press::SetUp => "ssh-dialog-set-up",
        Press::Setup(SetupPress::Cancel) => "ssh-dialog-setup-cancel",
        Press::Setup(SetupPress::CopyDetails) => "ssh-dialog-setup-copy",
        Press::Setup(SetupPress::TryAgain) => "ssh-dialog-setup-retry",
        Press::Setup(SetupPress::Restart) => "ssh-dialog-setup-restart",
        Press::Close => "ssh-dialog-close",
    }
}

/// A paragraph per part of the dialog, and where the keys' places are among
/// them.
#[derive(Default)]
struct Parts {
    drawn: Vec<AnyElement>,
    places: Vec<(Place, usize)>,
}

impl Parts {
    fn push(&mut self, part: impl IntoElement) {
        self.drawn.push(part.into_any_element());
    }

    /// `place` is in the part pushed next.
    fn place(&mut self, place: Place) {
        self.places.push((place, self.drawn.len()));
    }
}

/// Lines in the code face, on the well's fill.
fn well(id: impl Into<gpui::SharedString>, text: &str, theme: &Theme) -> Div {
    let id: gpui::SharedString = id.into();
    controls::mono(div())
        .debug_selector(move || id.to_string())
        .flex()
        .flex_col()
        .w_full()
        .px(px(12.0))
        .py(px(8.0))
        .rounded_lg()
        .bg(theme.well)
        .border_1()
        .border_color(theme.divider)
        .text_color(theme.text_loud)
        .children(text.lines().map(|line| div().child(line.to_string())))
}

fn part() -> Div {
    div().flex().flex_col().gap(px(GAP)).w_full()
}

/// `text` after a mark, its further lines under the text.
/// The marks are one width, so the steps' texts line up.
fn item(mark: impl Into<gpui::SharedString>, text: &str, theme: &Theme) -> Div {
    let mark: gpui::SharedString = mark.into();
    div()
        .flex()
        .gap(px(GAP))
        .w_full()
        .child(div().flex_none().min_w(px(MARK_W)).text_color(theme.muted).child(mark))
        .child(div().flex_1().min_w_0().child(text.to_string()))
}

impl SshDialogView {
    /// Copy `ix` of the dialog's.
    fn copy_button(&self, ix: usize, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let label = if self.copied == Some(ix) { "Copied" } else { ssh::COPY_LABEL };
        let place = Place::Copy(ix);
        let id = format!("{ID}-copy-{ix}");
        style::button(id, label, ButtonKind::Secondary, ButtonSize::Small, self.at == place, theme)
            .role(Role::Button)
            .aria_label(label)
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.press(place, cx)))
    }

    fn parts(&self, view: &View, theme: &Theme, cx: &mut Context<Self>) -> Parts {
        let mut parts = Parts::default();
        match &view.phase {
            Phase::Ask => {
                parts.push(
                    part().child(view.will_run()).child(well(format!("{ID}-command"), view.command(), theme)),
                );
                parts.push(part().children(view.means().iter().map(|means| item("•", means, theme))));
            }
            Phase::SettingUp(flow) => parts.push(host_setup::checklist(flow, theme)),
            Phase::Running { .. } => {
                let mark = spinner::spinner_sized("ssh-dialog-spinner", theme.muted, 16.0);
                parts.push(self.message(view, mark, theme));
                if let Some(link) = view.link() {
                    parts.push(well(format!("{ID}-link"), link.as_str(), theme));
                }
            }
            Phase::Failed(_) => {
                let mark = heroicon(icons::EXCLAMATION_TRIANGLE).size(px(16.0)).text_color(theme.error);
                parts.push(self.message(view, mark, theme));
                self.by_hand(&mut parts, view, theme, cx);
            }
            Phase::Done => {
                let mark = heroicon(icons::CHECK).size(px(16.0)).text_color(theme.success);
                parts.push(self.message(view, mark, theme));
            }
        }
        parts
    }

    /// What goes on or how it ended, after its mark.
    fn message(&self, view: &View, mark: impl IntoElement, theme: &Theme) -> Div {
        div()
            .debug_selector(|| "ssh-dialog-message".into())
            .flex()
            .gap(px(GAP))
            .w_full()
            .text_color(theme.text_loud)
            // The icon on the first line.
            .child(div().flex().flex_none().items_center().h(px(20.0)).child(mark))
            .child(div().flex_1().min_w_0().child(view.message().unwrap_or_default()))
    }

    /// The steps, then the rules, each with its Copy.
    fn by_hand(&self, parts: &mut Parts, view: &View, theme: &Theme, cx: &mut Context<Self>) {
        let mut copy = 0;
        for (n, step) in view.steps().iter().enumerate() {
            let text = item(format!("{}.", n + 1), &step.text, theme);
            let Some(command) = step.copy else {
                parts.push(text);
                continue;
            };
            parts.place(Place::Copy(copy));
            parts.push(
                part().child(text).child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(GAP))
                        .w_full()
                        .child(well(format!("{ID}-step-{n}"), command, theme).flex_1().min_w_0())
                        .child(self.copy_button(copy, theme, cx)),
                ),
            );
            copy += 1;
        }
        let rules = match view.policy().map(rules) {
            None => return,
            Some(Err(why)) => return parts.push(div().child(why.to_string())),
            Some(Ok(rules)) => rules,
        };
        for (n, (title, rule)) in rules.into_iter().enumerate() {
            parts.place(Place::Copy(copy));
            parts.push(
                part()
                    .debug_selector(move || format!("{ID}-rule-{n}"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap(px(GAP))
                            .child(div().type_style(Type::BaseMedium).text_color(theme.text_loud).child(title))
                            .child(self.copy_button(copy, theme, cx)),
                    )
                    .children(rule.steps.iter().map(|step| item("•", step, theme)))
                    .child(well(format!("{ID}-rule-{n}-text"), &rule.text, theme))
                    // Who it lets in, next to it.
                    .child(
                        div()
                            .debug_selector(move || format!("{ID}-rule-{n}-allows"))
                            .type_style(Type::Small)
                            .child(rule.allows.clone()),
                    ),
            );
            copy += 1;
        }
        let open = style::content_button(
            "ssh-dialog-policy",
            ButtonContent::label(ssh::OPEN_POLICY_LABEL).left(icons::ARROW_TOP_RIGHT_ON_SQUARE),
            ButtonKind::Secondary,
            ButtonSize::Small,
            self.at == Place::Policy,
            theme,
        )
        .role(Role::Link)
        .aria_label(ssh::OPEN_POLICY_LABEL)
        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.press(Place::Policy, cx)));
        parts.place(Place::Policy);
        parts.push(
            part()
                .type_style(Type::Small)
                .text_color(theme.muted)
                .child(format!("{} {}", ssh::POLICY_NOTE, ssh::ACCEPT_NOTE))
                .child(div().flex().child(open)),
        );
    }

    /// The buttons, the main one last.
    fn footer(&self, view: &View, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let buttons = view.buttons();
        let last = buttons.len().saturating_sub(1);
        div().flex().items_center().justify_end().gap(px(GAP)).children(buttons.into_iter().enumerate().map(|(n, b)| {
            let place = Place::Press(b.press);
            let kind = match b.press {
                Press::Cancel | Press::Close | Press::Setup(SetupPress::Cancel) => ButtonKind::Ghost,
                _ if n == last => ButtonKind::Primary,
                _ => ButtonKind::Secondary,
            };
            let id = press_id(b.press);
            let button = match b.enabled {
                true => style::button(id, b.label.clone(), kind, ButtonSize::Base, self.at == place, theme)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.press(place, cx))),
                false => style::disabled_button(id, b.label.clone(), kind, ButtonSize::Base, theme),
            };
            button.role(Role::Button).aria_label(b.label)
        }))
    }
}

impl Render for SshDialogView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx).opaque();
        let view = self.ssh.view();
        let parts = self.parts(&view, &theme, cx);
        if std::mem::take(&mut self.reveal) {
            match parts.places.iter().find(|(place, _)| *place == self.at) {
                Some((_, ix)) => self.scroll.scroll_to_item(*ix),
                None => self.scroll.scroll_to_bottom(),
            }
        }
        let footer = self.footer(&view, &theme, cx);
        div().track_focus(&self.focus).max_h_full().flex().flex_col().min_h_0().child(
            ui::form_dialog(ID, view.title(), "", &theme)
                .scroll(&self.scroll)
                .footer(footer)
                .children(parts.drawn),
        )
    }
}
