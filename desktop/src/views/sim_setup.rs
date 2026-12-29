//! Set Up Simulators (`sim-setup`): the dialog the window shows the first time
//! someone opens or starts a simulator, and Settings ▸ General ▸ Simulators'
//! Set Up Simulators… shows again.
//!
//! ```text
//!  Set Up Simulators
//!
//!   ✓ Xcode 27.2
//!   ✓ iOS 27.2, iOS 26.3
//!   – Android tools not found      How to install
//!   ! idb_companion is needed for iOS   [ Install ]
//!
//!   How many may run at once on this Mac?
//!   [ 1 ] [ 2 ] [ 3 ] [ 4 ]
//!   Each one uses 3 to 5 GB of memory, and this Mac has 16 GB.
//!
//!                          [ Cancel ]  [ Continue ]
//! ```
//!
//! What it says and does is the shared model's ([`shelbi_app::sim_setup`]);
//! this paints it and runs its effects off the UI thread through [`SimTools`]:
//! the look for what is installed when it opens, an install of `idb_companion`
//! only once Install is clicked, and the save of the number on Continue.
//! Continue is what finishes setup; Cancel and Esc leave it as it was.
//!
//! Keys, ahead of everything else in the window: Tab / ⇧Tab move, ← / → and
//! 1 to 4 pick the number, Return and Space press, Esc cancels.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, App, ClickEvent, Context, Div, EventEmitter, FocusHandle, Focusable, Role, Stateful,
    Subscription, Toggled, Window,
};
use shelbi_app::sim_setup::{self as model, Effect, Focus, Install, Key, Line, LineAction, Mark, Press, SimSetup};
use shelbi_state::keymap::{Key as Code, KeyChord, Mods};
use shelbi_state::simulators::{SimSetupFacts, LIMITS};

use crate::elements::{controls, spinner};
use crate::keys::chord_from_keystroke;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The panel's width.
pub const DIALOG_W: f32 = 480.0;
const PADDING: f32 = 32.0;
const RADIUS: f32 = 12.0;
const TITLE_SIZE: f32 = 18.0;
/// The marks' column.
const MARK_W: f32 = 16.0;

/// Install `idb_companion`, saying each step as it comes.
pub type InstallFn = dyn Fn(&dyn Fn(Install)) -> Result<PathBuf, String> + Send + Sync;

/// What setting simulators up runs, all of it blocking. Unset, it is the real
/// thing ([`shelbi_orchestrator::sim_setup`]), and nothing at all under test or
/// in a visual check: no test looks at this machine or downloads anything.
#[derive(Clone)]
pub struct SimTools {
    pub gather: Arc<dyn Fn() -> SimSetupFacts + Send + Sync>,
    pub install: Arc<InstallFn>,
    pub remove: Arc<dyn Fn() -> Result<(), String> + Send + Sync>,
    pub save_limit: Arc<dyn Fn(u32) -> Result<(), String> + Send + Sync>,
}

impl gpui::Global for SimTools {}

impl SimTools {
    pub fn get(cx: &App) -> Option<SimTools> {
        if let Some(tools) = cx.try_global::<SimTools>() {
            return Some(tools.clone());
        }
        if cfg!(any(test, feature = "visual-check")) {
            return None;
        }
        Some(SimTools::real())
    }

    fn real() -> SimTools {
        use shelbi_orchestrator::sim_setup::{self as setup, InstallStep};
        SimTools {
            gather: Arc::new(setup::gather),
            install: Arc::new(|say| {
                setup::install_companion(&setup::COMPANION, &mut |step| {
                    say(match step {
                        InstallStep::Downloading => Install::Downloading,
                        InstallStep::Checking => Install::Checking,
                        InstallStep::Unpacking => Install::Unpacking,
                    })
                })
            }),
            remove: Arc::new(setup::remove_companion),
            save_limit: Arc::new(|n| setup::save_limit(n).map_err(|e| e.to_string())),
        }
    }
}

/// Run `tools`' install off the UI thread, sending each step to `steps`.
/// Returns how it ended.
pub fn run_install(
    tools: &SimTools,
    steps: async_channel::Sender<Install>,
    cx: &App,
) -> gpui::Task<Result<PathBuf, String>> {
    let install = tools.install.clone();
    cx.background_executor().spawn(async move {
        install(&|step| {
            let _ = steps.try_send(step);
        })
    })
}

/// What the dialog tells the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimSetupEvent {
    /// It closed: `Some(n)` once the number was saved (setup is done), `None`
    /// when cancelled.
    Closed(Option<u32>),
}

pub struct SimSetupDialog {
    setup: SimSetup,
    tools: Option<SimTools>,
    home: Option<PathBuf>,
    focus: FocusHandle,
    /// The keyboard has moved focus: rings show from then on.
    keyboard: bool,
    /// The save of the number failed, and why.
    error: Option<String>,
    saving: bool,
    _keys: Subscription,
}

impl SimSetupDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let this_window = window.window_handle();
        let me = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != this_window {
                return;
            }
            let Some(chord) = chord_from_keystroke(&event.keystroke) else {
                return;
            };
            if me.update(cx, |this, cx| this.key(chord, window, cx)).unwrap_or(false) {
                cx.stop_propagation();
            }
        });
        let mut dialog = SimSetupDialog {
            setup: SimSetup::new(),
            tools: SimTools::get(cx),
            home: std::env::var_os("HOME").map(PathBuf::from),
            focus: cx.focus_handle(),
            keyboard: false,
            error: None,
            saving: false,
            _keys: keys,
        };
        window.focus(&dialog.focus, cx);
        dialog.look(cx);
        dialog
    }

    /// The shared model (tests).
    #[cfg(test)]
    pub fn setup(&self) -> &SimSetup {
        &self.setup
    }

    /// Look at this machine again, off the UI thread.
    fn look(&mut self, cx: &mut Context<Self>) {
        let Some(tools) = self.tools.clone() else {
            return;
        };
        let gather = tools.gather.clone();
        let look = cx.background_executor().spawn(async move { gather() });
        cx.spawn(async move |this, cx| {
            let facts = look.await;
            this.update(cx, |this, cx| {
                this.setup.load(facts);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Cancel (the window's ⌘W), unless the number is being saved.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if !self.saving {
            cx.emit(SimSetupEvent::Closed(None));
        }
    }

    pub(crate) fn key(&mut self, chord: KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let bare = chord.mods == Mods::NONE;
        let key = match chord.code {
            Code::Tab if bare => Key::Tab,
            Code::Tab | Code::BackTab if chord.mods == Mods::SHIFT || chord.code == Code::BackTab => Key::BackTab,
            Code::Left if bare => Key::Left,
            Code::Right if bare => Key::Right,
            Code::Enter | Code::Char(' ') if bare => Key::Press,
            Code::Esc if bare => Key::Esc,
            Code::Char(c) if bare && c.is_ascii_digit() => Key::Digit(c.to_digit(10).unwrap_or(0)),
            _ => return false,
        };
        if matches!(key, Key::Tab | Key::BackTab | Key::Left | Key::Right) {
            self.keyboard = true;
        }
        let effect = self.setup.key(key, self.home.as_deref());
        self.act(effect, window, cx);
        true
    }

    /// A click, without a pointer (tests).
    pub fn press(&mut self, press: Press, window: &mut Window, cx: &mut Context<Self>) {
        let effect = self.setup.press(press, self.home.as_deref());
        self.act(effect, window, cx);
    }

    fn act(&mut self, effect: Effect, _window: &mut Window, cx: &mut Context<Self>) {
        if self.saving {
            return;
        }
        match effect {
            Effect::None | Effect::Remove => {}
            Effect::Open(url) => cx.open_url(url),
            Effect::Close => {
                cx.emit(SimSetupEvent::Closed(None));
                return;
            }
            Effect::Install => self.install(cx),
            Effect::Save(n) => self.save(n, cx),
        }
        cx.notify();
    }

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(tools) = self.tools.clone() else {
            self.setup.installed(Err("Shelbi can't install it from here".into()));
            return;
        };
        let (tx, rx) = async_channel::unbounded();
        let done = run_install(&tools, tx, cx);
        cx.spawn(async move |this, cx| {
            while let Ok(step) = rx.recv().await {
                if this.update(cx, |this, cx| {
                    this.setup.install_step(step);
                    cx.notify();
                })
                .is_err()
                {
                    return;
                }
            }
            let result = done.await;
            this.update(cx, |this, cx| {
                let worked = result.is_ok();
                this.setup.installed(result);
                if worked {
                    this.look(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn save(&mut self, n: u32, cx: &mut Context<Self>) {
        let Some(tools) = self.tools.clone() else {
            self.error = Some("Couldn't save: Shelbi can't change this setting from here.".into());
            return;
        };
        self.saving = true;
        self.error = None;
        let save = tools.save_limit.clone();
        let write = cx.background_executor().spawn(async move { save(n) });
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| {
                this.saving = false;
                match result {
                    Ok(()) => cx.emit(SimSetupEvent::Closed(Some(n))),
                    Err(e) => this.error = Some(format!("Couldn't save: {e}")),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn ring(&self, focus: &Focus, window: &Window) -> bool {
        self.keyboard && self.focus.is_focused(window) && self.setup.focus() == focus
    }
}

impl EventEmitter<SimSetupEvent> for SimSetupDialog {}

impl Focusable for SimSetupDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// A line's mark: ✓ in green, – quiet, ! in the warning color, a spinner.
pub fn mark(id: &str, mark: Mark, theme: &Theme) -> gpui::AnyElement {
    let glyph = |text: &'static str, color| {
        div().w(px(MARK_W)).flex_none().text_color(color).child(text).into_any_element()
    };
    match mark {
        Mark::Found => glyph("✓", theme.green),
        Mark::Missing => glyph("–", theme.form_hint),
        Mark::Needed => glyph("!", theme.warning),
        Mark::Busy => div()
            .w(px(MARK_W))
            .flex_none()
            .child(spinner::spinner_sized(format!("{id}-spinner"), theme.form_hint, 12.0))
            .into_any_element(),
    }
}

/// One line of what was found: its mark, words and quieter detail, and its
/// button on the right. `prefix` keys its selectors (`sim-setup-line-xcode`).
pub fn line_row(prefix: &str, line: &Line, ring: bool, theme: &Theme) -> (Div, Option<Stateful<Div>>) {
    let id = format!("{prefix}-line-{}", line.id);
    let text = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .gap(px(2.0))
        .child(div().text_color(theme.form_text).child(line.text.clone()))
        .children(line.detail.clone().map(|detail| {
            div().type_style(Type::Small).text_color(theme.form_hint).child(detail)
        }));
    let action = line.action.as_ref().map(|action| {
        let button_id = format!("{prefix}-{}-{}", line.id, action_id(action));
        let kind = match action {
            LineAction::Link { .. } => ButtonKind::Ghost,
            LineAction::Install => ButtonKind::Primary,
            LineAction::Remove => ButtonKind::Secondary,
        };
        style::button(button_id, action.label(), kind, ButtonSize::Small, ring, theme)
            .flex_none()
            .role(Role::Button)
            .aria_label(action.label())
    });
    let row = div()
        .debug_selector(move || id.clone())
        .flex()
        .flex_row()
        .items_start()
        .gap(px(8.0))
        .w_full()
        .child(mark(&format!("{prefix}-{}", line.id), line.mark, theme))
        .child(text);
    (row, action)
}

fn action_id(action: &LineAction) -> &'static str {
    match action {
        LineAction::Link { .. } => "link",
        LineAction::Install => "install",
        LineAction::Remove => "remove",
    }
}

/// The 1 to 4 choices: a segmented control, `selected` chosen (none when
/// `None`). Each segment's click goes to `pick`.
pub fn limit_choices(
    id: &'static str,
    selected: Option<u32>,
    ring: bool,
    enabled: bool,
    theme: &Theme,
    pick: impl Fn(u32, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let items = LIMITS.map(|n| {
        let on = selected == Some(n);
        let pick = pick.clone();
        controls::segment(format!("{id}-{n}"), n.to_string(), on, true, theme)
            .w(px(48.0))
            .justify_center()
            .role(Role::RadioButton)
            .aria_label(n.to_string())
            .aria_selected(on)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .when(enabled, |d| d.on_click(move |_: &ClickEvent, window, cx| pick(n, window, cx)))
    });
    let track = controls::segmented_track(theme)
        .children(items)
        .when(ring, |d| d.children(style::focus_bands(10.0, theme)))
        .when(!enabled, |d| d.opacity(0.5));
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::RadioGroup)
        .aria_label(model::question())
        .child(track)
}

impl SimSetupDialog {
    fn render_lines(&self, theme: &Theme, window: &Window, cx: &mut Context<Self>) -> Div {
        if self.setup.looking() {
            return div()
                .debug_selector(|| "sim-setup-looking".into())
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .text_color(theme.form_hint)
                .child(spinner::spinner_sized("sim-setup-looking-spinner", theme.form_hint, 12.0))
                .child(model::LOOKING);
        }
        let rows = self.setup.lines(self.home.as_deref()).into_iter().map(|line| {
            let ring = self.ring(&Focus::Line(line.id), window);
            let (row, action) = line_row("sim-setup", &line, ring, theme);
            let id = line.id;
            let action = action.map(|b| {
                b.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.press(Press::Line(id), window, cx)))
            });
            row.children(action)
        });
        div().flex().flex_col().gap(px(10.0)).children(rows)
    }
}

impl Render for SimSetupDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A dialog: opaque over a translucent window.
        let theme = Theme::of(cx).opaque();
        let lines = self.render_lines(&theme, window, cx);
        let weak = cx.weak_entity();
        let choices = limit_choices(
            "sim-setup-limit",
            Some(self.setup.limit()),
            self.ring(&Focus::Limit, window),
            !self.saving,
            &theme,
            move |n, window, cx| {
                let _ = weak.update(cx, |this, cx| this.press(Press::Limit(n), window, cx));
            },
        );
        let question = div()
            .flex()
            .flex_col()
            .gap(px(10.0))
            .child(div().text_color(theme.form_text).font_weight(gpui::FontWeight::MEDIUM).child(model::question()))
            .child(choices)
            .child(
                div()
                    .debug_selector(|| "sim-setup-note".into())
                    .type_style(Type::Small)
                    .text_color(theme.form_hint)
                    .child(self.setup.memory_note()),
            );
        let error = self.error.clone().map(|e| {
            div().debug_selector(|| "sim-setup-error".into()).type_style(Type::Small).text_color(theme.error).child(e)
        });
        let can_continue = self.setup.can_continue() && !self.saving;
        let cancel = style::button(
            "sim-setup-cancel",
            model::CANCEL,
            ButtonKind::Secondary,
            ButtonSize::Base,
            self.ring(&Focus::Cancel, window),
            &theme,
        )
        .role(Role::Button)
        .aria_label(model::CANCEL)
        .aria_keyshortcuts("Escape")
        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.press(Press::Cancel, window, cx)));
        let go = if can_continue {
            style::button(
                "sim-setup-continue",
                model::CONTINUE,
                ButtonKind::Primary,
                ButtonSize::Base,
                self.ring(&Focus::Continue, window),
                &theme,
            )
            .aria_keyshortcuts("Return")
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.press(Press::Continue, window, cx)))
        } else {
            style::disabled_button("sim-setup-continue", model::CONTINUE, ButtonKind::Primary, ButtonSize::Base, &theme)
        }
        .role(Role::Button)
        .aria_label(model::CONTINUE);
        let panel = div()
            .id("sim-setup-dialog")
            .debug_selector(|| "sim-setup-dialog".into())
            .role(Role::Dialog)
            .aria_label(model::TITLE)
            .flex()
            .flex_col()
            .gap(px(24.0))
            .w(px(DIALOG_W))
            .p(px(PADDING))
            .rounded(px(RADIUS))
            .border_1()
            .border_color(theme.divider)
            .bg(theme.opaque().canvas)
            .text_color(theme.form_text)
            .occlude()
            .child(
                div()
                    .debug_selector(|| "sim-setup-title".into())
                    .text_size(px(TITLE_SIZE))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme.form_text)
                    .child(model::TITLE),
            )
            .child(lines)
            .child(question)
            .children(error)
            .child(div().flex().flex_row().justify_end().gap(px(12.0)).child(cancel).child(go));
        div()
            .id("sim-setup-layer")
            .track_focus(&self.focus)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .font_family("Geist")
            .type_style(Type::Base)
            .child(
                div()
                    .id("sim-setup-scrim")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme.scrim)
                    .occlude()
                    .child(panel),
            )
    }
}
