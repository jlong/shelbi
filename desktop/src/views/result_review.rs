//! A result issue's review in the desktop app: the result card, in the main
//! area where the diff would be (`Plans/standalone-project-workflows.md` §3).
//!
//! A workflow that says `produces: result` hands off a written result instead
//! of commits. Its review opens straight from its sidebar row, with no review
//! workspace and no Review agent, so the sidebar stays: the card shows the
//! outcome, who handed it off and when, the round, the result's Markdown and
//! its links, with Accept, Send Back… and Open Workspace. There is no diff,
//! branch or pull request row.
//!
//! The model is the shared [`ResultReview`] (its controls, keys, rounds and
//! the failed-accept confirm); this view draws it and reports what the user
//! asked for as a [`ResultEvent`] the window carries out.

use gpui::{div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Window};
use gpui_kit::base::text::TextViewState;
use shelbi_app::command::CommandKind;
use shelbi_app::review::result::{
    LinkTarget, OutcomeTone, ResultControl, ResultEffect, ResultInfo, ResultReview, ACCEPT_FAILED_QUESTION,
};

use crate::keys::chord_from_keystroke;
use crate::theme::style::{self, ButtonKind, ButtonSize, Type, Typography};
use crate::theme::Theme;

/// The card's widest: a reading measure, centered in a wider main area.
const MAX_WIDTH: f32 = 760.0;

/// What the card asks the window to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultEvent {
    /// Leave the review, back to the view it was opened over.
    Back,
    /// Accept, or Send Back (an empty reason: the window asks for one).
    Command(CommandKind),
    /// Show this workspace.
    OpenWorkspace(String),
    OpenUrl(String),
    /// The project's doc at this path.
    OpenDoc(String),
    /// A link that is neither: copy it.
    Copy(String),
    /// The issue's description: its pane over the screen.
    OpenTask(String),
}

pub struct ResultReviewView {
    review: ResultReview,
    focus: FocusHandle,
    /// The round on show's Markdown, and the text it was parsed from.
    body: Option<(String, Entity<TextViewState>)>,
    scroll: gpui::ScrollHandle,
}

impl EventEmitter<ResultEvent> for ResultReviewView {}

impl Focusable for ResultReviewView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ResultReviewView {
    pub fn new(info: ResultInfo, cx: &mut Context<Self>) -> Self {
        ResultReviewView {
            review: ResultReview::new(info),
            focus: cx.focus_handle(),
            body: None,
            scroll: gpui::ScrollHandle::new(),
        }
    }

    pub fn task_id(&self) -> &str {
        self.review.task_id()
    }

    /// The model the card draws (the window's tests read it).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn review(&self) -> &ResultReview {
        &self.review
    }

    /// Show `info`: a fresh read of the same issue keeps the round on show
    /// (the latest when it was), another issue starts over.
    pub fn show(&mut self, info: ResultInfo, cx: &mut Context<Self>) {
        if info.task_id == self.review.task_id() {
            self.review.refresh(info);
        } else {
            self.review = ResultReview::new(info);
            self.scroll = gpui::ScrollHandle::new();
        }
        cx.notify();
    }

    /// A decision is running on the issue (its buttons hold), or one was
    /// refused (`failure` says why).
    pub fn set_decision(&mut self, running: bool, failure: Option<String>, cx: &mut Context<Self>) {
        self.review.set_deciding(running);
        if failure.is_some() {
            self.review.set_status(failure);
        }
        cx.notify();
    }

    fn apply(&mut self, effect: ResultEffect, cx: &mut Context<Self>) {
        let task = self.review.task_id().to_string();
        let event = match effect {
            ResultEffect::None => None,
            ResultEffect::Back => Some(ResultEvent::Back),
            ResultEffect::Accept => Some(ResultEvent::Command(CommandKind::ApproveReview { id: task })),
            ResultEffect::SendBack => Some(ResultEvent::Command(CommandKind::RejectReview {
                id: task,
                reason: String::new(),
            })),
            ResultEffect::OpenWorkspace(name) => Some(ResultEvent::OpenWorkspace(name)),
            ResultEffect::OpenLink(LinkTarget::Url(url)) => Some(ResultEvent::OpenUrl(url)),
            ResultEffect::OpenLink(LinkTarget::Doc(path)) => Some(ResultEvent::OpenDoc(path)),
            ResultEffect::OpenLink(LinkTarget::Text(text)) => Some(ResultEvent::Copy(text)),
            ResultEffect::ShowDescription => Some(ResultEvent::OpenTask(task)),
        };
        if let Some(event) = event {
            cx.emit(event);
        }
        cx.notify();
    }

    /// A click on `control`.
    pub fn click(&mut self, control: ResultControl, cx: &mut Context<Self>) {
        let effect = self.review.click(control);
        self.apply(effect, cx);
    }

    fn key_down(&mut self, event: &gpui::KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(chord) = chord_from_keystroke(&event.keystroke) else {
            return;
        };
        let before = (self.review.focus(), self.review.round_label(), self.review.is_confirming());
        let effect = self.review.handle_key(chord);
        let after = (self.review.focus(), self.review.round_label(), self.review.is_confirming());
        if effect == ResultEffect::None && before == after {
            // Not the card's key: let the window have it.
            return;
        }
        cx.stop_propagation();
        self.apply(effect, cx);
    }

    /// The round on show's Markdown as a text view, parsed again only when
    /// the text changes.
    fn body_state(&mut self, cx: &mut Context<Self>) -> Entity<TextViewState> {
        let text = self.review.text().to_string();
        if let Some((parsed, state)) = &self.body {
            if *parsed == text {
                return state.clone();
            }
        }
        let state = cx.new(|cx| TextViewState::markdown(&text, cx));
        self.body = Some((text, state.clone()));
        state
    }
}

/// The color an outcome's heading takes.
pub fn tone_color(tone: OutcomeTone, theme: &Theme) -> gpui::Hsla {
    match tone {
        OutcomeTone::Success => theme.green,
        OutcomeTone::Warning => theme.warning,
        OutcomeTone::Error => theme.error,
        OutcomeTone::Muted => theme.muted,
    }
}

/// A control's id and debug selector.
fn control_id(control: ResultControl) -> SharedString {
    match control {
        ResultControl::More => "result-more".into(),
        ResultControl::Link(n) => format!("result-link-{n}").into(),
        ResultControl::Accept => "result-accept".into(),
        ResultControl::SendBack => "result-send-back".into(),
        ResultControl::OpenWorkspace => "result-open-workspace".into(),
        ResultControl::AcceptAnyway => "result-accept-anyway".into(),
        ResultControl::Cancel => "result-cancel".into(),
    }
}

/// A button's style: Accept is the Success style, Accept Anyway the Danger
/// one, the rest Secondary.
fn button_kind(control: ResultControl) -> ButtonKind {
    match control {
        ResultControl::Accept => ButtonKind::Success,
        ResultControl::AcceptAnyway => ButtonKind::Danger,
        _ => ButtonKind::Secondary,
    }
}

impl Render for ResultReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(cx);
        let focused = self.focus.is_focused(window);
        let focus = self.review.focus();
        let now = chrono::Utc::now();
        let tone = tone_color(self.review.tone(), &theme);
        let body = self.body_state(cx);

        // The header: outcome, who and when; the round, with its steppers.
        let byline = self.review.byline(now);
        let round = self.review.round_label();
        let (earlier, later) = (self.review.has_earlier(), self.review.has_later());
        let stepper = |id: &'static str, label: &'static str, on: bool, delta: i32, cx: &mut Context<Self>| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .px_1()
                .text_color(if on { theme.foreground } else { theme.muted.opacity(0.4) })
                .when(on, |d| {
                    d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        this.review.step_round(delta);
                        cx.notify();
                    }))
                })
                .child(label)
        };
        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .child(
                div()
                    .debug_selector(|| "result-heading".into())
                    .type_style(Type::BaseSemibold)
                    .text_color(tone)
                    .child(self.review.heading()),
            )
            .when(!byline.is_empty(), |d| {
                d.child(div().text_color(theme.muted).child(format!("· {byline}")))
            })
            .child(div().flex_1())
            .when(!round.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .text_color(theme.muted)
                        .when(earlier || later, |d| d.child(stepper("result-round-earlier", "‹", earlier, -1, cx)))
                        .child(div().debug_selector(|| "result-round".into()).child(round.clone()))
                        .when(earlier || later, |d| d.child(stepper("result-round-later", "›", later, 1, cx))),
                )
            });

        // The issue's description, clamped, with More.
        let description = self.review.has_body().then(|| {
            let more = ResultControl::More;
            div()
                .flex()
                .flex_row()
                .gap_2()
                .items_baseline()
                .child(div().flex_1().min_w_0().truncate().text_color(theme.muted).child(self.review.description()))
                .child(
                    div()
                        .id(control_id(more))
                        .debug_selector(|| "result-more".into())
                        .cursor_pointer()
                        .text_color(theme.link)
                        .when(focused && focus == more, |d| d.underline())
                        .on_click(cx.listener(move |this, _, _, cx| this.click(more, cx)))
                        .child("More"),
                )
        });

        // The links, under their label.
        let links = self.review.links();
        let link_rows = (!links.is_empty()).then(|| {
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().type_style(Type::SmallMedium).text_color(theme.text_loud).child("Links"))
                .children(links.into_iter().enumerate().map(|(n, link)| {
                    let control = ResultControl::Link(n);
                    div()
                        .id(control_id(control))
                        .debug_selector(move || format!("result-link-{n}"))
                        .cursor_pointer()
                        .text_color(theme.link)
                        .hover(|s| s.underline())
                        .when(focused && focus == control, |d| d.underline())
                        .on_click(cx.listener(move |this, _, _, cx| this.click(control, cx)))
                        .child(link.label)
                }))
        });

        // The confirm's question or the status line, then the buttons.
        let note = if self.review.is_confirming() {
            Some(ACCEPT_FAILED_QUESTION.to_string())
        } else {
            self.review.status_line().map(str::to_string)
        };
        let held = self.review.is_deciding();
        let buttons = self.review.buttons().into_iter().map(|control| {
            let id = control_id(control);
            let inert = held && control != ResultControl::OpenWorkspace;
            if inert {
                style::disabled_button(id, control.label(), button_kind(control), ButtonSize::Base, &theme)
                    .debug_selector(move || format!("{}", control_id(control)))
            } else {
                style::button(id, control.label(), button_kind(control), ButtonSize::Base, focused && focus == control, &theme)
                    .debug_selector(move || format!("{}", control_id(control)))
                    .on_click(cx.listener(move |this, _, _, cx| this.click(control, cx)))
            }
        });

        let card = div()
            .flex()
            .flex_col()
            .gap_4()
            .w_full()
            .max_w(px(MAX_WIDTH))
            .child(
                div()
                    .debug_selector(|| "result-title".into())
                    .type_style(Type::Heading)
                    .text_color(theme.text_loud)
                    .child(self.review.title().to_string()),
            )
            .child(header)
            .children(description)
            .child(
                div()
                    .debug_selector(|| "result-body".into())
                    .text_color(theme.foreground)
                    .child(crate::views::markdown::body_with_state(&body, &theme, None, None)),
            )
            .children(link_rows)
            .children(note.map(|line| {
                div()
                    .debug_selector(|| "result-note".into())
                    .text_color(theme.error)
                    .child(line)
            }))
            .child(div().flex().flex_row().flex_wrap().gap_2().children(buttons));

        div()
            .id("result-review")
            .debug_selector(|| "result-review".into())
            .key_context("ResultReview")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.canvas)
            .font_family("Geist")
            .type_style(Type::Base)
            .child(
                div()
                    .id("result-review-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .flex()
                    .flex_col()
                    .items_center()
                    .px_8()
                    .py_6()
                    .child(card),
            )
    }
}
