//! A split tab's main area (`Plans/split-panes.md` 5, 6 and 9.1): the
//! panes of the layout tree and the dividers between them.
//!
//! The split area is measured each frame (a canvas reports its bounds to the
//! window) and the shared solver places every pane and divider in it, in
//! points: each pane is drawn at its rect, the gap between two of them all
//! the divider's grab area, with a line in it only while it is dragged.
//! Solving the tree with the same solver the split and resize checks use
//! keeps what is drawn and what is allowed in step, and
//! a window too small for the layout shows the focused pane alone with a
//! band saying so (the squeeze) instead of slivers.
//!
//! - The focused pane is the window's card ([`crate::theme::card`], unless
//!   the nav has the focus); every other sits flat on the window's
//!   background, as the gaps do. Each reads its colors from the surface it
//!   is on ([`crate::theme::surface`]). No scrim, no ring. The focused pane's cursor is
//!   solid while the others' are hollow.
//! - A press on an unfocused session pane focuses it without reaching its
//!   program (iTerm's rule); the wheel still scrolls it.
//! - Every pane has a header ([`super::header`]), whatever it shows: the main
//!   pane's page draws its own at its top, and a session pane's names what it
//!   runs, also while it is choosing, reattaching or ended. A zoomed pane's
//!   has a "Zoomed · 3 panes" chip; a click on it un-zooms.
//! - An unfocused pane whose program rang the bell flashes its edge in
//!   `pane_bell`.
//! - A pane dragged by its header is dimmed where it is ([`super::drag`]).
//! - A tab of one pane is its main view, untouched. A shell tab's lone
//!   pane is drawn as a pane, at the main area's insets.
//! - A restored pane says "Reattaching…" while its session is looked for;
//!   one whose session is gone shows its ended card, and one it couldn't
//!   attach to says so, with Try Again (`sp-desktop-restore`). When a quit
//!   ended several, a band over the split area offers Relaunch All.

use std::time::Instant;

use gpui::{
    canvas, div, prelude::*, px, AnyElement, Context, CursorStyle, Div, FontWeight, MouseButton, MouseDownEvent,
    Role, SharedString,
};
use shelbi_app::orchestrator_switch::agent_title;
use shelbi_app::panes::launch::{describe, program_label, spoken, SpokenState};
use shelbi_app::panes::program::Program;
use shelbi_app::panes::{Axis, LaunchKind, PaneContent, PaneId, PaneModel, Rect};
use shelbi_app::view::SidebarModel;

use super::drag::DIMMED;
use super::header::{MenuEntry, PaneFrame, PaneHeader, PaneMenu, PaneSpot};
use crate::views::sim_view::SimView;
use super::set::PaneSet;
use super::{PaneHome, CANT_ATTACH_TEXT, CHOOSING_TEXT, NEW_PANE, REATTACHING_TEXT};
use crate::app::{job_pills, ShelbiWindow};
use crate::assets::icons;
use crate::elements::pane_icon::PaneIcon;
use crate::elements::terminal::metrics::PRIMARY_FAMILY;
use crate::theme::card::{self, Rounded};
use crate::theme::motion::{self, SharedTrack};
use crate::theme::style::{self, ButtonKind, ButtonSize};
use crate::theme::surface::{self, Surfaces};
use crate::theme::{Hue, Theme};

/// `main` and the tab's other panes, laid out, each on its own of
/// `surfaces` and telling `track` where it is, the one being dragged
/// (`lifted`) dimmed. `model` is the project's sidebar, for the jobs running in
/// each, and `job_panel` the panel of the one open over a pane. `main` is the main pane's view
/// (the body the main area always drew); a tab of one pane returns it as it
/// is.
#[allow(clippy::too_many_arguments)]
pub fn render(
    set: &PaneSet,
    at: &PaneHome,
    main: AnyElement,
    model: &SidebarModel,
    surfaces: &Surfaces,
    menu: &PaneMenu,
    job_panel: &dyn Fn(&PaneId) -> Option<AnyElement>,
    track: &SharedTrack,
    lifted: Option<&PaneId>,
    now: Instant,
    cx: &mut Context<ShelbiWindow>,
) -> AnyElement {
    if !set.measures() {
        return main;
    }
    let band = set.wants_relaunch_all().then(|| relaunch_all_band(set, at, surfaces.app(), cx));
    let panes = render_panes(set, at, main, model, surfaces, menu, job_panel, track, lifted, now, cx);
    match band {
        // The band sits over the split area, which is measured under it.
        Some(band) => div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .gap(px(card::GAP))
            .child(band)
            .child(div().flex().flex_col().flex_1().min_h_0().min_w_0().child(panes))
            .into_any_element(),
        None => panes,
    }
}

/// The Relaunch All band (plan 9.1): how many panes a quit ended, and the
/// button that relaunches them all, each under its own name.
fn relaunch_all_band(set: &PaneSet, at: &PaneHome, theme: &Theme, cx: &mut Context<ShelbiWindow>) -> AnyElement {
    let n = set.quit_ended().len();
    let text = if set.is_shell_tab() {
        format!("{n} panes ended when Shelbi quit.")
    } else {
        format!("{n} panes ended when the project was quit.")
    };
    let at = at.clone();
    let button = style::button("pane-relaunch-all", "Relaunch All", ButtonKind::Primary, ButtonSize::Small, false, theme)
        .on_click(cx.listener(move |w, _, window, cx| w.pane_relaunch_all(&at, window, cx)));
    lone_band(theme)
        .debug_selector(|| "pane-relaunch-all-band".into())
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap_2()
        .child(div().min_w_0().child(text))
        .child(button)
        .into_any_element()
}

/// A band over or under the panes: on the window's background, not in a
/// region, so it is a rounded bar of its own.
fn lone_band(theme: &Theme) -> Div {
    style::notice_band(theme.opaque().hue(Hue::Yellow).1, theme).lone()
}

/// The split area: each pane at its solved rect, and the dividers.
#[allow(clippy::too_many_arguments)]
fn render_panes(
    set: &PaneSet,
    at: &PaneHome,
    main: AnyElement,
    model: &SidebarModel,
    surfaces: &Surfaces,
    menu: &PaneMenu,
    job_panel: &dyn Fn(&PaneId) -> Option<AnyElement>,
    track: &SharedTrack,
    lifted: Option<&PaneId>,
    now: Instant,
    cx: &mut Context<ShelbiWindow>,
) -> AnyElement {
    let at = at.clone();
    let measure = {
        let at = at.clone();
        let this = cx.entity().downgrade();
        canvas(
            move |bounds, window, cx| {
                let _ = this.update(cx, |w, cx| w.pane_area_laid_out(&at, bounds, window, cx));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full()
    };
    let container = div()
        .id("panes")
        .debug_selector(|| "panes".into())
        .relative()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .min_w_0()
        .overflow_hidden();
    let area = set.area_rect().filter(|_| set.is_split() || set.is_shell_tab());
    let Some(area) = area else {
        // A split on its way: the area is measured now, the panes laid out
        // in it once the split is made.
        return container.child(div().flex().flex_1().min_h_0().min_w_0().child(main)).child(measure).into_any_element();
    };
    let solved = set.layout.solve(area, &set.metrics);
    let mut main = Some(main);
    let count = set.layout.len();

    if solved.squeezed {
        // Too small for the layout: the focused pane alone, and the band.
        let focused = set.layout.focused().clone();
        let pane = pane_element(set, &at, &focused, &mut main, true, model, surfaces, menu, job_panel, track, lifted, now, cx);
        let theme = surfaces.app();
        let band = lone_band(theme)
            .debug_selector(|| "pane-squeezed".into())
            .child(div().min_w_0().child(format!("Window too small for {count} panes")));
        return container
            .gap(px(card::GAP))
            .child(div().relative().flex().flex_1().min_h_0().min_w_0().child(pane))
            .child(band)
            .child(measure)
            .into_any_element();
    }

    let focused = set.layout.focused().clone();
    let mut children: Vec<AnyElement> = Vec::new();
    for (id, rect) in &solved.panes {
        let pane = pane_element(set, &at, id, &mut main, *id == focused, model, surfaces, menu, job_panel, track, lifted, now, cx);
        children.push(place(*rect).child(pane).into_any_element());
    }
    let dragging = set.drag.as_ref().map(|d| d.path.clone());
    let theme = surfaces.between_panes();
    for (i, d) in solved.dividers.iter().enumerate() {
        // Nothing is drawn between two panes at rest: the window's
        // background shows, and a drag lights a line in the middle of it.
        let line = (dragging.as_ref() == Some(&d.path)).then(|| {
            match d.axis {
                // A row's dividers stand between side-by-side panes.
                Axis::Row => div().w(px(card::DRAG_LINE)).h_full(),
                Axis::Column => div().h(px(card::DRAG_LINE)).w_full(),
            }
            .debug_selector(move || format!("pane-divider-lit-{i}"))
            .rounded_full()
            .bg(theme.icon)
        });
        children.push(
            place(d.rect)
                .debug_selector(move || format!("pane-divider-{i}"))
                .flex()
                .items_center()
                .justify_center()
                .children(line)
                .into_any_element(),
        );
        let path = d.path.clone();
        let axis = d.axis;
        let at = at.clone();
        children.push(
            place(d.grab)
                .id(SharedString::from(format!("pane-grab-{i}")))
                .debug_selector(move || format!("pane-grab-{i}"))
                .cursor(match d.axis {
                    Axis::Row => CursorStyle::ResizeLeftRight,
                    Axis::Column => CursorStyle::ResizeUpDown,
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |w, ev: &MouseDownEvent, _, cx| {
                        w.pane_divider_pressed(&at, path.clone(), axis, ev.position, ev.click_count, cx);
                        cx.stop_propagation();
                    }),
                )
                .into_any_element(),
        );
    }
    container
        .children(children)
        .child(measure)
        .into_any_element()
}

/// A div placed at `r` in the split area.
fn place(r: Rect<f32>) -> Div {
    div().absolute().left(px(r.x)).top(px(r.y)).w(px(r.w)).h(px(r.h))
}

/// Pane `id`: the main pane's view (taken from `main`, drawn once), a
/// choosing pane's placeholder, or a session pane's terminal or ended card,
/// on its surface.
#[allow(clippy::too_many_arguments)]
fn pane_element(
    set: &PaneSet,
    at: &PaneHome,
    id: &PaneId,
    main: &mut Option<AnyElement>,
    focused: bool,
    sidebar: &SidebarModel,
    surfaces: &Surfaces,
    menu: &PaneMenu,
    job_panel: &dyn Fn(&PaneId) -> Option<AnyElement>,
    track: &SharedTrack,
    lifted: Option<&PaneId>,
    now: Instant,
    cx: &mut Context<ShelbiWindow>,
) -> AnyElement {
    let key = set.region(id);
    let content = set.layout.pane(id);
    let spot = PaneSpot { at: at.clone(), id: (!content.is_some_and(PaneContent::is_main)).then(|| id.clone()) };
    let model = PaneModel { focused_is_session: content.is_some_and(PaneContent::is_session), ..set.layout.pane_model() };
    let frame = PaneFrame::new(spot, surfaces.header_line(&key, focused), Some(model), menu, cx.entity().downgrade());
    let content = surface::on_pane(&surfaces.pane(&key, focused), frame, cx, |theme, cx| {
        pane_content(set, at, id, main, focused, sidebar, job_panel, theme, now, cx)
    });
    div()
        .relative()
        .flex()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(motion::probe(track, key))
        .when(surfaces.pane_is_card(focused), |d| d.child(card::here()))
        .child(div().flex().size_full().min_w_0().min_h_0().when(lifted == Some(id), |d| d.opacity(DIMMED)).child(content))
        .into_any_element()
}

#[allow(clippy::too_many_arguments)]
fn pane_content(
    set: &PaneSet,
    at: &PaneHome,
    id: &PaneId,
    main: &mut Option<AnyElement>,
    focused: bool,
    sidebar: &SidebarModel,
    job_panel: &dyn Fn(&PaneId) -> Option<AnyElement>,
    theme: &Theme,
    now: Instant,
    cx: &mut Context<ShelbiWindow>,
) -> AnyElement {
    let key = id.to_string();
    // What VoiceOver says on reaching the pane: "Shell, ~/src/api, focused".
    let home = set.facts.as_ref().map(|f| f.home.clone()).unwrap_or_default();
    let state = SpokenState {
        focused,
        zoomed: set.layout.zoomed() == Some(id),
        ended: set.sessions.get(id).is_some_and(|s| s.ended.is_some()),
    };
    let program = set.program(id, cx);
    let running = program.as_ref().map(|p| p.name.as_str());
    let label = SharedString::from(set.layout.pane(id).map(|c| spoken(c, running, &home, state)).unwrap_or_default());
    let frame = |name: &str| {
        let selector = format!("{name}-{key}");
        div()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector)
            .role(Role::Group)
            .aria_label(label.clone())
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .bg(theme.nested(theme.canvas))
    };
    // Under the header: what the pane shows.
    let body = || div().relative().flex().flex_1().min_w_0().min_h_0().overflow_hidden();
    match set.layout.pane(id) {
        Some(PaneContent::Main) => {
            // A press anywhere in the main pane focuses it, and reaches the
            // view as it always did.
            let at = at.clone();
            div()
                .id("pane-main")
                .debug_selector(|| "pane-main".into())
                .role(Role::Group)
                .aria_label(label.clone())
                .relative()
                .flex()
                .size_full()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .bg(theme.nested(theme.canvas))
                .capture_any_mouse_down(cx.listener(move |w, _: &MouseDownEvent, _, cx| w.pane_main_pressed(&at, cx)))
                .children(main.take())
                .into_any_element()
        }
        Some(PaneContent::Choosing { .. }) => {
            let handle = set.choosing.get(id).cloned();
            let (click, enter) = (id.clone(), id.clone());
            let (click_at, enter_at) = (at.clone(), at.clone());
            let header = PaneHeader::new(icons::PLUS, NEW_PANE).render(theme, cx);
            let choose = body()
                .id("pane-choose")
                .items_center()
                .justify_center()
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(move |w, _, window, cx| w.pane_open_menu(&click_at, &click, window, cx)))
                .child(
                    div()
                        .text_color(theme.muted)
                        .child(format!("{CHOOSING_TEXT}  ·  ↵")),
                );
            frame("pane-choosing")
                .when_some(handle, |d, h| d.track_focus(&h))
                .on_key_down(cx.listener(move |w, ev: &gpui::KeyDownEvent, window, cx| {
                    if ev.keystroke.key == "enter" && !ev.keystroke.modifiers.modified() {
                        w.pane_open_menu(&enter_at, &enter, window, cx);
                        cx.stop_propagation();
                    }
                }))
                .child(header)
                .child(choose)
                .into_any_element()
        }
        Some(PaneContent::Simulator(sim)) => {
            let Some(view) = set.sims.get(id).map(|s| s.view.clone()) else {
                return frame("pane-sim").into_any_element();
            };
            let header = sim_header(&key, sim, &view, theme, cx).render(theme, cx);
            frame("pane-sim").child(header).child(body().child(view)).into_any_element()
        }
        Some(PaneContent::Session(launch)) => {
            let header = session_header(&launch.kind, program).render(theme, cx);
            let Some(session) = set.sessions.get(id) else {
                // A restored pane whose session is being looked for.
                let looking = set.restoring.contains(id);
                return frame("pane")
                    .child(header)
                    .child(
                        body()
                            .items_center()
                            .justify_center()
                            .when(looking, |d| d.child(div().text_color(theme.muted).child(REATTACHING_TEXT))),
                    )
                    .into_any_element();
            };
            let shows = match &session.ended {
                Some(ended) => {
                    let card = ended_card(at, id, &describe(launch, &home), ended, theme, cx);
                    // Return on the focused card relaunches.
                    let (at, id) = (at.clone(), id.clone());
                    div()
                        .track_focus(&session.card_focus)
                        .size_full()
                        .on_key_down(cx.listener(move |w, ev: &gpui::KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "enter" && !ev.keystroke.modifiers.modified() {
                                w.pane_relaunch(&at, &id, window, cx);
                                cx.stop_propagation();
                            }
                        }))
                        .child(card)
                        .into_any_element()
                }
                None => session.view.clone().into_any_element(),
            };
            let bell = session.bell_until.is_some_and(|until| until > now) && !focused;
            // An ended card has no program to keep a click from: its buttons
            // take the click (a press on it focuses the pane too, below).
            let card = session.ended.is_some();
            let card_focus = (card && !focused).then(|| {
                let (at, id) = (at.clone(), id.clone());
                move |w: &mut ShelbiWindow, _: &MouseDownEvent, window: &mut gpui::Window, cx: &mut Context<ShelbiWindow>| {
                    w.pane_clicked(&at, &id, window, cx)
                }
            });
            // Over an unfocused terminal, and clear: the surface it sits on
            // says it isn't focused, this keeps the first click from its
            // program.
            let cover = (!focused && !card && set.layout.len() > 1).then(|| {
                let (at, id) = (at.clone(), id.clone());
                let selector = format!("pane-cover-{key}");
                div()
                    .id(SharedString::from(selector.clone()))
                    .debug_selector(move || selector)
                    .absolute()
                    .inset_0()
                    // A press focuses the pane and stops here, so a click
                    // to focus doesn't move vim's cursor; the wheel still
                    // scrolls it.
                    .block_mouse_except_scroll()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |w, _, window, cx| {
                            w.pane_clicked(&at, &id, window, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
            });
            let edge = bell.then(|| {
                div()
                    .debug_selector(|| "pane-bell".into())
                    .absolute()
                    .inset_0()
                    // The shape its card has, or will.
                    .rounded(px(card::RADIUS))
                    .border_1()
                    .border_color(theme.pane_bell)
            });
            let mut under = body();
            if let Some(focus) = card_focus {
                under = under.on_mouse_down(MouseButton::Left, cx.listener(focus));
            }
            // The jobs and simulators started in it, under its program and
            // clear of the cover: a first click on one opens it. A press on
            // their row focuses the pane as well. A shell tab's pane has no
            // project's.
            let jobs = at.page.as_ref().and_then(|_| job_pills::split_pane_row(sidebar, id, theme, cx)).map(|row| {
                let (at, id) = (at.clone(), id.clone());
                row.when(!focused, |d| {
                    d.on_mouse_down(MouseButton::Left, cx.listener(move |w, _, window, cx| w.pane_clicked(&at, &id, window, cx)))
                })
            });
            // A job's panel is over the header too, as it is over a page's,
            // and clear of the pills.
            let over_pills = div()
                .relative()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(header)
                .child(under.child(shows).children(cover))
                .children(job_panel(id));
            frame("pane")
                .child(over_pills)
                .children(jobs)
                .children(edge)
                .into_any_element()
        }
        None => div().into_any_element(),
    }
}

/// What a simulator pane's header buttons and menu rows run on its view.
type SimRun = fn(&mut SimView, &mut Context<SimView>);

/// A simulator pane's header: the device, then Home (Back, Home and Recents on
/// Android), Rotate, Take Screenshot and Stop; Light and Dark Appearance, Text
/// Size…, Rotate Right and, on iOS, Open in Simulator in its ⋮ menu. What the
/// device can't do now is grayed out.
fn sim_header(
    key: &str,
    sim: &shelbi_app::panes::SimPane,
    view: &gpui::Entity<SimView>,
    theme: &Theme,
    cx: &mut Context<ShelbiWindow>,
) -> PaneHeader {
    use crate::theme::style::IconButtonSize;
    use shelbi_app::sim_pane as model;
    use shelbi_proto::sim::SimButton;
    use shelbi_state::simulators::SimPlatform;
    let (input, screen) = {
        let v = view.read(cx);
        (v.takes_input(), v.has_screen())
    };
    let button = |name: &str, icon, label: &'static str, enabled: bool, run: SimRun| {
        let view = view.clone();
        style::icon_button(format!("sim-{name}-{key}"), icon, IconButtonSize::Small, false, theme)
            .tooltip(style::tooltip(label))
            .when(!enabled, |d| d.opacity(0.4))
            .on_click(move |_, _, cx| {
                if enabled {
                    view.update(cx, run);
                }
            })
    };
    let refused = |ok: bool| (!ok).then_some("The device isn't taking input now.");
    let entry = |name: &str, label: &'static str, ok: bool, run: SimRun| {
        let view = view.clone();
        MenuEntry::new(format!("sim-menu-{name}"), label, move |_, cx| {
            view.update(cx, run);
        })
        .refused(refused(ok))
    };
    let (this, shown) = (cx.weak_entity(), sim.clone());
    let text_size = MenuEntry::new("sim-menu-text-size", format!("{}…", model::TEXT_SIZE), move |window, cx| {
        let _ = this.update(cx, |w, cx| w.open_sim_text_size(&shown, window, cx));
    })
    .refused(refused(screen));
    let header = PaneHeader::new(icons::DEVICE_PHONE_MOBILE, sim.device.clone());
    let home: SimRun = |v, cx| v.press_button(SimButton::Home, cx);
    let (header, simulator, stop) = match sim.platform() {
        SimPlatform::Ios => {
            let open = entry("open-in-simulator", model::OPEN_IN_SIMULATOR, true, |v, cx| v.open_in_simulator(cx));
            (header.right(button("home", icons::HOME, model::HOME, input, home)), Some(open.ruled()), icons::STOP)
        }
        // As Android draws its own. There is no window to open: it runs with none.
        SimPlatform::Android => {
            let back: SimRun = |v, cx| v.press_button(SimButton::Back, cx);
            let recents: SimRun = |v, cx| v.press_button(SimButton::Recents, cx);
            let header = header
                .right(button("back", icons::ANDROID_BACK, model::BACK, input, back))
                .right(button("home", icons::ANDROID_HOME, model::HOME, input, home))
                .right(button("recents", icons::ANDROID_RECENTS, model::RECENTS, input, recents));
            (header, None, icons::STOP_CIRCLE)
        }
    };
    header
        .right(button("rotate", icons::ARROW_PATH, model::ROTATE, input, |v, cx| v.rotate(false, cx)))
        .right(button("screenshot", icons::CAMERA, model::SCREENSHOT, screen, |v, cx| v.screenshot(cx)))
        .right(button("stop", stop, model::STOP, true, |v, cx| v.stop(cx)))
        .items([
            entry("light", model::LIGHT, screen, |v, cx| v.appearance(false, cx)),
            entry("dark", model::DARK, screen, |v, cx| v.appearance(true, cx)),
            text_size,
            entry("rotate-right", model::ROTATE_RIGHT, input, |v, cx| v.rotate(true, cx)),
        ])
        .items(simulator)
}

/// A session pane's header: a shell's icon and name, or those of the `program`
/// in front of it; an editor's icon and name; an agent, whose provider nothing
/// here switches, as a plain heading.
pub(super) fn session_header(kind: &LaunchKind, program: Option<Program>) -> PaneHeader {
    match (kind, program) {
        (LaunchKind::Shell | LaunchKind::WorkspaceShell(_), Some(program)) => {
            PaneHeader::new(PaneIcon::of(program.glyph, icons::COMMAND_LINE), program.name)
        }
        (LaunchKind::Shell | LaunchKind::WorkspaceShell(_), None) => PaneHeader::new(icons::COMMAND_LINE, session_name(kind)),
        (LaunchKind::Editor, _) => PaneHeader::new(icons::PENCIL_SQUARE, session_name(kind)),
        (LaunchKind::Runner(_) | LaunchKind::Agent(_), _) => PaneHeader::plain(session_name(kind)),
    }
}

/// What the header of a session pane running `kind` calls it, with no program
/// in front of a shell.
pub fn session_name(kind: &LaunchKind) -> String {
    match kind {
        LaunchKind::Agent(agent) => agent_title(agent).to_string(),
        _ => program_label(kind),
    }
}

/// A session pane whose program ended and kept its pane (plan 2.5, 9.1):
/// what it was, how it ended, its last lines, and Relaunch and Close Pane.
/// One whose session couldn't be attached to says so, with Try Again first.
fn ended_card(
    at: &PaneHome,
    id: &PaneId,
    what: &str,
    ended: &Ended,
    theme: &Theme,
    cx: &mut Context<ShelbiWindow>,
) -> AnyElement {
    let key = id.to_string();
    let (relaunch_at, relaunch_id) = (at.clone(), id.clone());
    let (close_at, close_id) = (at.clone(), id.clone());
    let (again_at, again_id) = (at.clone(), id.clone());
    let primary = |first: bool| if first { ButtonKind::Primary } else { ButtonKind::Secondary };
    let try_again = ended.cant_attach.then(|| {
        style::button(format!("pane-try-again-{key}"), "Try Again", ButtonKind::Primary, ButtonSize::Small, false, theme)
            .on_click(cx.listener(move |w, _, window, cx| w.pane_try_again(&again_at, &again_id, window, cx)))
    });
    let relaunch = style::button(
        format!("pane-relaunch-{key}"),
        "Relaunch",
        primary(!ended.cant_attach),
        ButtonSize::Small,
        false,
        theme,
    )
    .on_click(cx.listener(move |w, _, window, cx| w.pane_relaunch(&relaunch_at, &relaunch_id, window, cx)));
    let close = style::button(format!("pane-close-{key}"), "Close Pane", ButtonKind::Secondary, ButtonSize::Small, false, theme)
        .on_click(cx.listener(move |w, _, window, cx| w.pane_close(&close_at, &close_id, window, cx)));
    // A card it couldn't attach to leads with that, then what it was and
    // why; an ended one with what it was, then how it ended.
    let (title, detail) = if ended.cant_attach {
        (CANT_ATTACH_TEXT.to_string(), format!("{what}: {}", ended.how))
    } else {
        (what.to_string(), ended.how.clone())
    };
    let selector = if ended.cant_attach {
        format!("pane-cant-attach-{key}")
    } else {
        format!("pane-ended-{key}")
    };
    div()
        .debug_selector(move || selector)
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap_2()
        .p_4()
        .child(div().text_color(theme.text_loud).font_weight(FontWeight::SEMIBOLD).child(title))
        .child(div().text_color(theme.muted).child(detail))
        .when(!ended.lines.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .max_w_full()
                    .overflow_hidden()
                    .font_family(PRIMARY_FAMILY)
                    .text_xs()
                    .text_color(theme.gray)
                    .children(ended.lines.iter().map(|l| div().whitespace_nowrap().child(l.clone()))),
            )
        })
        .child(div().flex().flex_row().gap_2().pt_2().children(try_again).child(relaunch).child(close))
        .into_any_element()
}

use super::set::Ended;
