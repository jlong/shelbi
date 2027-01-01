//! Settings ▸ Phones: the phones paired with this computer for Shelbi
//! Remote, Add Phone's code and Remove, over the shared
//! [`PhonesPage`](shelbi_app::settings::phones::PhonesPage) the TUI's page
//! draws too, on the Settings scaffold (`settings_ui`).
//!
//! ```text
//!  Global
//!  Phones                                                      [ Add Phone ]
//!  Phones paired with this Mac, for Shelbi Remote. …
//!  ┌──────────────────────────────────────────────────────────────────────┐
//!  │ John's iPhone                                              [ Remove ] │
//!  │ last used 5m ago · SHA256:aVMc…                                       │
//!  └──────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! Add Phone opens a dialog over the page with the code (drawn dark on
//! light in both themes, so any camera reads it), the machine and user it
//! reaches, and the line the code's one-time key put in `authorized_keys`.
//! While it is up the page asks about the code once a second; when a phone
//! uses it the dialog says who paired and shows the phone's line. Cancel
//! closes the code and takes its key out again. Remove asks first.
//!
//! The work blocks (it runs `tailscale`, `ssh-keyscan`, `ssh-keygen` and
//! edits `authorized_keys`), so it runs on the background executor. A
//! phone's line runs the CLI the app found, never the app. A test's page
//! touches no `authorized_keys`: its work is refused.

use std::time::{Duration, Instant};

use gpui::{
    canvas, div, fill, point, prelude::*, px, size, Bounds, ClickEvent, Context, Entity, FocusHandle, KeyDownEvent,
    ScrollHandle, Window,
};
use shelbi_app::phones::qr::{Qr, QUIET};
use shelbi_app::phones::reach::ReachError;
use shelbi_app::settings::phones::{
    self as ph, Dialog, List, PhonesDone, PhonesEnv, PhonesPage, PhonesWork,
};
use shelbi_app::theme::{Rgba, QR_INK, QR_PAPER};

use super::settings_nav::SettingsPage;
use super::settings_ui::{self as ui, CalloutTone, DialogFocus, Skeleton};
use crate::assets::icons;
use crate::elements::terminal::metrics::PRIMARY_FAMILY as MONO_FAMILY;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// One module of the code, in points.
const MODULE: f32 = 4.0;

/// The Phones page.
pub struct PhonesSettings {
    scroll: ScrollHandle,
    page: PhonesPage,
    /// The dialogs' keys (Esc, Return, Tab).
    focus: FocusHandle,
    /// The Remove dialog's button the keyboard is on.
    confirm_button: DialogFocus,
    /// A clock asks about a shown code.
    polling: bool,
    /// Read the list again on the next draw (the page was shown again).
    reload: bool,
    /// The list's skeleton while it's read (it shows after a delay).
    skeleton: Option<Entity<Skeleton>>,
}

impl PhonesSettings {
    pub fn new(cx: &mut Context<Self>) -> Self {
        PhonesSettings {
            scroll: ScrollHandle::new(),
            page: PhonesPage::default(),
            focus: cx.focus_handle(),
            confirm_button: DialogFocus::Confirm,
            polling: false,
            reload: true,
            skeleton: None,
        }
    }

    /// The page's scroll, which the window's scrolling keys move.
    pub fn scroll(&self) -> &ScrollHandle {
        &self.scroll
    }

    /// Read the list again when next drawn (the page was shown again).
    pub fn reload_when_drawn(&mut self) {
        self.reload = true;
    }

    #[cfg(test)]
    pub fn model(&mut self) -> &mut PhonesPage {
        &mut self.page
    }

    /// Where the work runs: this computer's phones, with the CLI the app
    /// found. Tests never touch the user's `~/.ssh`.
    fn env(cx: &Context<Self>) -> Result<PhonesEnv, String> {
        if cfg!(test) {
            return Err("tests touch no authorized_keys".into());
        }
        let cli = crate::app::running_cli(cx).map(|(path, _)| path).ok_or("Shelbi's CLI wasn't found")?;
        PhonesEnv::live(cli)
    }

    /// Run the page's waiting work on the background executor, handing each
    /// result back.
    fn run_work(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let work = self.page.take_work();
        if work.is_empty() {
            return;
        }
        let env = Self::env(cx);
        let done = cx.background_executor().spawn(async move {
            work.into_iter().map(|item| run_one(item, &env)).collect::<Vec<_>>()
        });
        cx.spawn_in(window, async move |this, cx| {
            let done = done.await;
            this.update_in(cx, |this, window, cx| {
                for d in done {
                    this.page.done(d);
                }
                this.after_change(window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// After the model changed: run what it asked for, keep the clock going
    /// while a code waits, and redraw.
    fn after_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_work(window, cx);
        if self.page.dialog().is_some() || self.page.confirming().is_some() {
            window.focus(&self.focus, cx);
        }
        if self.page.waiting() && !self.polling {
            self.polling = true;
            cx.spawn_in(window, async move |this, cx| loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let going = this
                    .update_in(cx, |this, window, cx| {
                        if !this.page.waiting() {
                            this.polling = false;
                            return false;
                        }
                        if this.page.tick(Instant::now()) {
                            this.run_work(window, cx);
                            cx.notify();
                        }
                        true
                    })
                    .unwrap_or(false);
                if !going {
                    break;
                }
            })
            .detach();
        }
        cx.notify();
    }

    fn add_phone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.add_phone();
        self.after_change(window, cx);
    }

    fn close_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.close_dialog();
        self.after_change(window, cx);
    }

    fn new_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.close_dialog();
        self.page.add_phone();
        self.after_change(window, cx);
    }

    fn ask_remove(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.page.ask_remove(id);
        self.confirm_button = DialogFocus::Confirm;
        self.after_change(window, cx);
    }

    fn confirm_remove(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.confirm_remove();
        self.after_change(window, cx);
    }

    fn keep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.page.keep();
        self.after_change(window, cx);
    }

    /// The dialogs' keys: Esc closes, Return presses, Tab (and the arrows)
    /// move between Remove's two buttons.
    fn dialog_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let confirming = self.page.confirming().is_some();
        match event.keystroke.key.as_str() {
            "escape" => {
                self.page.back();
                self.after_change(window, cx);
            }
            "enter" if confirming => match self.confirm_button {
                DialogFocus::Confirm => self.confirm_remove(window, cx),
                DialogFocus::Cancel => self.keep(window, cx),
            },
            "enter" => match self.page.dialog() {
                Some(Dialog::Expired) => self.new_code(window, cx),
                Some(_) => self.close_dialog(window, cx),
                None => return,
            },
            "tab" | "left" | "right" if confirming => {
                self.confirm_button = match self.confirm_button {
                    DialogFocus::Confirm => DialogFocus::Cancel,
                    DialogFocus::Cancel => DialogFocus::Confirm,
                };
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    /// The paired phones' card.
    fn render_list(&mut self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        if !matches!(self.page.list(), List::Loading) {
            self.skeleton = None;
        } else if self.skeleton.is_none() {
            self.skeleton = Some(cx.new(Skeleton::new));
        }
        let mut section = ui::section("phones-list", theme).description(ph::INTRO);
        match self.page.list() {
            List::Loading => section = section.children(self.skeleton.clone()),
            List::Failed(e) => {
                section = section.child(ui::callout("phones-list-error", CalloutTone::Error, e.clone(), theme))
            }
            List::Shown(phones) if phones.is_empty() => {
                let add = style::button("phones-empty-add", ph::ADD, ButtonKind::Secondary, ButtonSize::Small, false, theme)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_phone(window, cx)));
                section = section.child(ui::empty_state(
                    "phones-empty",
                    icons::DEVICE_PHONE_MOBILE,
                    ph::NONE,
                    "Show a code here and scan it with Shelbi Remote, or run shelbi remote pair.",
                    Some(add.into_any_element()),
                    theme,
                ));
            }
            List::Shown(phones) => {
                let now = chrono::Utc::now();
                let mut card = ui::card("phones-card", theme);
                for phone in phones {
                    let id = phone.id.clone();
                    let remove = style::button(
                        format!("phones-remove-{}", phone.id),
                        ph::REMOVE,
                        ButtonKind::Secondary,
                        ButtonSize::Small,
                        false,
                        theme,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.ask_remove(&id, window, cx)));
                    card = card.child(
                        ui::row_inline(format!("phones-row-{}", phone.id), phone.name.clone(), theme)
                            .description(format!("{} · {}", ph::last_used(phone, now), phone.fingerprint))
                            .control(remove),
                    );
                }
                section = section.child(card);
            }
        }
        section
    }

    /// The Add Phone dialog over the page.
    fn render_dialog(&self, dialog: &Dialog, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let opaque = theme.opaque();
        let muted = |text: String| div().type_style(Type::Base).text_color(opaque.muted).child(text);
        let mono = |text: String| {
            div()
                .type_style(Type::XSmall)
                .font_family(MONO_FAMILY)
                .text_color(opaque.muted)
                .whitespace_normal()
                .child(text)
        };
        let mut body = div().flex().flex_col().gap(px(12.0));
        let (close, primary) = match dialog {
            Dialog::Starting => {
                body = body.child(muted(ph::STARTING.to_string()));
                (ph::CANCEL, false)
            }
            Dialog::Showing(code) => {
                let remaining = code.remaining(chrono::Utc::now()).unwrap_or_default();
                body = body.child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(20.0))
                        .items_start()
                        .child(qr_code(&code.qr))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(4.0))
                                .child(div().type_style(Type::BaseMedium).text_color(opaque.text_loud).child(ph::SCAN))
                                .child(muted(remaining)),
                        ),
                );
                body = body.child(div().type_style(Type::BaseSemibold).text_color(opaque.text_loud).child(code.summary.clone()));
                body = body.child(muted(if code.tailscale_ssh { ph::TAILSCALE_SSH } else { ph::POWER }.to_string()));
                if let (Some(note), Some(line)) = (code.line_note(), &code.line) {
                    body = body.child(div().type_style(Type::Small).text_color(opaque.muted).child(note)).child(mono(line.clone()));
                }
                (ph::CANCEL, false)
            }
            Dialog::Paired { name, line, authorized_keys } => {
                body = body
                    .child(div().type_style(Type::BaseSemibold).text_color(opaque.text_loud).child(format!("Paired {name}.")))
                    .child(muted(format!(
                        "Its line in {}, which can run only shelbi relay:",
                        ph::tilde(authorized_keys)
                    )))
                    .child(mono(line.clone()));
                (ph::DONE, true)
            }
            Dialog::Failed { message, link } => {
                body = body.child(ui::callout("phones-dialog-error", CalloutTone::Error, message.clone(), &opaque));
                if let Some(link) = link.clone() {
                    let open = style::button("phones-open-setting", "Open System Settings", ButtonKind::Secondary, ButtonSize::Base, false, &opaque)
                        .on_click(move |_, _, cx| cx.open_url(&link));
                    body = body.child(div().child(open));
                }
                ("Close", false)
            }
            Dialog::Expired => {
                body = body.child(muted("The code expired, and its key is out of authorized_keys again.".into()));
                ("Close", false)
            }
        };
        let mut footer = div().flex().flex_row().justify_end().gap(px(8.0));
        let close_kind = if primary { ButtonKind::Primary } else { ButtonKind::Ghost };
        footer = footer.child(
            style::button("phones-dialog-close", close, close_kind, ButtonSize::Base, false, &opaque)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_dialog(window, cx))),
        );
        if matches!(dialog, Dialog::Expired) {
            footer = footer.child(
                style::button("phones-dialog-new", "New Code", ButtonKind::Primary, ButtonSize::Base, false, &opaque)
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.new_code(window, cx))),
            );
        }
        let dialog = ui::form_dialog("phones-add", ph::DIALOG_TITLE, close, theme).footer(footer).child(body);
        ui::region_scrim("phones-add-scrim", theme)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.dialog_key(event, window, cx)))
            .child(dialog)
    }

    /// Remove's confirm over the page.
    fn render_confirm(&self, id: &str, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let name = self.page.phones().iter().find(|p| p.id == id).map_or(id.to_string(), |p| p.name.clone());
        let dialog = ui::confirm_dialog(
            "phones-remove",
            format!("Remove {name}?"),
            "Its key comes out of authorized_keys and its open connections end now. It can pair again with a new code.",
            ph::CONFIRM_REMOVE,
            theme,
        )
        .focus(Some(self.confirm_button))
        .on_cancel(cx.listener(|this, _: &ClickEvent, window, cx| this.keep(window, cx)))
        .on_confirm(cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_remove(window, cx)));
        ui::region_scrim("phones-remove-scrim", theme)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.dialog_key(event, window, cx)))
            .child(dialog)
    }
}

/// Run one piece of work, or refuse it with why there's nowhere to run it.
fn run_one(item: PhonesWork, env: &Result<PhonesEnv, String>) -> PhonesDone {
    match env {
        Ok(env) => item.run(env),
        Err(e) => match item {
            PhonesWork::List => PhonesDone::Listed(Err(e.clone())),
            PhonesWork::Start => PhonesDone::Started(Err(ReachError { message: e.clone(), link: None })),
            PhonesWork::Poll(id) => PhonesDone::Polled(id, None),
            PhonesWork::Cancel(_) => PhonesDone::Cancelled(Err(e.clone())),
            PhonesWork::Remove(_) => PhonesDone::Removed(Err(e.clone())),
        },
    }
}

/// The code, [`QR_INK`] modules on [`QR_PAPER`] with its border, [`MODULE`]
/// points a module, whatever the theme.
fn qr_code(qr: &Qr) -> impl IntoElement {
    let qr = qr.clone();
    let side = (qr.width + 2 * QUIET) as f32 * MODULE;
    div().flex_none().size(px(side)).debug_selector(|| "phones-qr".into()).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let ink = crate::theme::hsla(Rgba::opaque(QR_INK));
                window.paint_quad(fill(bounds, crate::theme::hsla(Rgba::opaque(QR_PAPER))));
                let cell = px(MODULE);
                for y in 0..qr.width {
                    for x in 0..qr.width {
                        if qr.dark(x, y) {
                            let at = point(
                                bounds.origin.x + cell * (x + QUIET) as f32,
                                bounds.origin.y + cell * (y + QUIET) as f32,
                            );
                            window.paint_quad(fill(Bounds::new(at, size(cell, cell)), ink));
                        }
                    }
                }
            },
        )
        .size_full(),
    )
}

impl Render for PhonesSettings {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        if std::mem::take(&mut self.reload) {
            self.page.visit();
            self.run_work(window, cx);
        }
        let add = style::button("phones-add-button", ph::ADD, ButtonKind::Primary, ButtonSize::Small, false, &theme)
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_phone(window, cx)));
        let mut page = ui::page("settings-phones", "Global", SettingsPage::Phones.label(), &theme)
            .track_scroll(&self.scroll)
            .action(add);
        if let Some(notice) = self.page.notice() {
            let tone = if notice.starts_with("Removed ") { CalloutTone::Success } else { CalloutTone::Error };
            page = page.callout(ui::callout("phones-notice", tone, notice.to_string(), &theme));
        }
        let page = page.child(self.render_list(&theme, cx));
        let dialog = self.page.dialog().cloned().map(|d| self.render_dialog(&d, &theme, cx).into_any_element());
        let confirm =
            self.page.confirming().map(str::to_string).map(|id| self.render_confirm(&id, &theme, cx).into_any_element());
        div().relative().size_full().child(page).children(dialog).children(confirm)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_is_drawn_four_points_a_module_with_its_border() {
        let qr = Qr::new("shelbi-remote://pair?v=1").unwrap();
        assert_eq!((qr.width + 2 * QUIET) as f32 * MODULE, (qr.width as f32 + 4.0) * 4.0);
    }

    #[test]
    fn work_with_nowhere_to_run_says_why() {
        let refused = Err("no".to_string());
        assert!(matches!(run_one(PhonesWork::List, &refused), PhonesDone::Listed(Err(e)) if e == "no"));
        assert!(matches!(run_one(PhonesWork::Poll("p".into()), &refused), PhonesDone::Polled(id, None) if id == "p"));
    }
}
