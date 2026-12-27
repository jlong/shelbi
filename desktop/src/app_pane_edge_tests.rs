//! The edges the mouse drags (`pane-edge-drag`): the dividers between panes
//! and the sidebar's edge stay under the pointer wherever it goes, and the
//! panes' text stays put meanwhile.

use gpui::CursorStyle;
use shelbi_app::panes::Axis;

use super::*;
use crate::elements::edge_drag::ShownCursor;

type At = gpui::Point<Pixels>;

fn press(cx: &mut TestAppContext, h: Win, at: At) {
    vcx(cx, h).simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn to(cx: &mut TestAppContext, h: Win, at: At) {
    vcx(cx, h).simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
}

fn focus(cx: &mut TestAppContext, h: Win, id: &PaneId) {
    update(cx, h, |w, _, cx| {
        w.shown_panes_mut().unwrap().layout.focus_pane(id);
        cx.notify();
    });
    draw(cx, h);
}

fn along(axis: Axis, at: At) -> f32 {
    if axis == Axis::Row { at.x } else { at.y }.as_f32()
}

/// Pane `id`'s size along `axis`.
fn extent(cx: &mut TestAppContext, h: Win, id: &PaneId, axis: Axis) -> f32 {
    let name = if layout(cx, h).main_pane() == Some(id) { "pane-main".into() } else { format!("pane-{id}") };
    let size = bounds_in(cx, h, leak(name)).expect("a pane").size;
    if axis == Axis::Row { size.width } else { size.height }.as_f32()
}

/// Where gap `i` starts along `axis`.
fn gap(cx: &mut TestAppContext, h: Win, i: usize, axis: Axis) -> f32 {
    along(axis, bounds_in(cx, h, leak(format!("pane-grab-{i}"))).expect("a gap").origin)
}

/// One press on gap `i` takes it to the smallest `before`, back, to the
/// smallest `after`, and back again, the gap under the pointer all along.
fn drags_both_ways(cx: &mut TestAppContext, h: Win, i: usize, axis: Axis, before: &PaneId, after: &PaneId, what: &str) {
    let bar = bounds_in(cx, h, leak(format!("pane-grab-{i}"))).expect("a gap");
    // Off its middle, and where every pane beside it can be crossed.
    let into = 2.0;
    let from = match axis {
        Axis::Row => point(bar.left() + px(into), bar.top() + bar.size.height * 0.7),
        Axis::Column => point(bar.left() + bar.size.width * 0.7, bar.top() + px(into)),
    };
    let start = gap(cx, h, i, axis);
    let by = |d: f32| from + if axis == Axis::Row { point(px(d), px(0.0)) } else { point(px(0.0), px(d)) };
    let least = |cx: &mut TestAppContext, id: &PaneId| {
        read(cx, h, |w, _| {
            let set = w.shown_panes().unwrap();
            let m = &set.metrics;
            let min = if set.layout.main_pane() == Some(id) { m.min_main } else { m.min_session };
            if axis == Axis::Row { min.w } else { min.h }
        })
    };
    press(cx, h, from);
    assert_eq!(gap(cx, h, i, axis), start, "{what}: it stays put when pressed");
    for sign in [-1.0, 1.0] {
        let small = if sign < 0.0 { before } else { after };
        for d in [3.0, 25.0, 60.0] {
            to(cx, h, by(sign * d));
            assert!((gap(cx, h, i, axis) - start - sign * d).abs() < 0.6, "{what}: {} off", sign * d);
        }
        // Far past what it can do, out of the window.
        to(cx, h, by(sign * 3000.0));
        let min = least(cx, small);
        assert!((extent(cx, h, small, axis) - min).abs() < 0.6, "{what}: down to its minimum, {min}");
        for d in [50.0, 0.0] {
            to(cx, h, by(sign * d));
            assert!((gap(cx, h, i, axis) - start - sign * d).abs() < 0.6, "{what}: picked up again at {}", sign * d);
        }
    }
    release_at(cx, h, from);
    assert!(!read(cx, h, |w, _| w.panes_dragging()), "{what}");
}

fn drags_with_any_focus(cx: &mut TestAppContext, h: Win, gaps: &[(usize, Axis, &PaneId, &PaneId)], panes: &[&PaneId]) {
    // Room to go either way.
    chord(cx, h, PaneCommand::Equalize);
    draw(cx, h);
    for (n, id) in panes.iter().enumerate() {
        focus(cx, h, id);
        for (i, axis, before, after) in gaps {
            drags_both_ways(cx, h, *i, *axis, before, after, &format!("gap {i}, pane {n} focused"));
        }
    }
}

#[gpui::test]
fn side_by_side_any_divider_goes_either_way(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    let b = shell_pane(cx, h);
    let main = main_id(cx, h);
    drags_with_any_focus(cx, h, &[(0, Axis::Row, &main, &a), (1, Axis::Row, &a, &b)], &[&main, &a, &b]);
}

#[gpui::test]
fn stacked_any_divider_goes_either_way(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = steady(cx);
    let a = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let b = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let main = main_id(cx, h);
    drags_with_any_focus(cx, h, &[(0, Axis::Column, &main, &a), (1, Axis::Column, &a, &b)], &[&main, &a, &b]);
}

/// `main | [a / b]`, whose inner divider crosses only panes, and whose outer
/// one takes both along.
#[gpui::test]
fn in_nested_splits_any_divider_goes_either_way(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    let b = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let main = main_id(cx, h);
    let dividers = read(cx, h, |w, _| {
        let set = w.shown_panes().unwrap();
        set.layout.solve(set.area_rect().unwrap(), &set.metrics).dividers.iter().map(|d| d.axis).collect::<Vec<_>>()
    });
    let at = |axis| dividers.iter().position(|a| *a == axis).unwrap();
    let gaps = [(at(Axis::Row), Axis::Row, &main, &a), (at(Axis::Column), Axis::Column, &a, &b)];
    drags_with_any_focus(cx, h, &gaps, &[&main, &a, &b]);
}

/// The cursor over the whole window, as the last frame left it.
fn cursor(cx: &mut TestAppContext, h: Win) -> Option<CursorStyle> {
    cx.update(|cx| cx.set_global(ShownCursor(None)));
    draw(cx, h);
    cx.update(|cx| cx.global::<ShownCursor>().0)
}

/// Wherever the button comes up, and when nobody hears it come up, the edge
/// is let go of; until then the cursor says it is held.
#[gpui::test]
fn an_edge_is_held_until_it_is_let_go_of_anywhere(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    let b = shell_pane(cx, h);
    focus(cx, h, &a);
    let far = bounds_in(cx, h, leak(format!("pane-{b}"))).unwrap().center();
    for edge in ["pane-grab-0", "sidebar-resize"] {
        let held = |cx: &mut TestAppContext| read(cx, h, |w, _| w.panes_dragging() || w.sidebar_drag.is_some());
        for ending in ["release", "release outside", "missed release", "another window"] {
            let what = format!("{edge}, {ending}");
            update(cx, h, |_, window, _| window.activate_window());
            cx.run_until_parked();
            assert_eq!(cursor(cx, h), None, "{what}");
            let from = bounds_in(cx, h, edge).unwrap().center();
            press(cx, h, from);
            let outside = point(px(-200.0), px(2000.0));
            for at in [from, far, point(px(300.0), px(10.0)), point(px(40.0), px(400.0)), outside] {
                to(cx, h, at);
                assert!(held(cx), "{what}");
                assert_eq!(cursor(cx, h), Some(CursorStyle::ResizeLeftRight), "{what} at {at:?}");
            }
            to(cx, h, far);
            match ending {
                "release" => release_at(cx, h, far),
                "release outside" => release_at(cx, h, outside),
                "missed release" => {
                    vcx(cx, h).simulate_mouse_move(far, None, Modifiers::none());
                    cx.run_until_parked();
                }
                _ => {
                    vcx(cx, h).deactivate_window();
                    cx.run_until_parked();
                }
            }
            assert!(!held(cx), "{what}");
            assert_eq!(cursor(cx, h), None, "{what}");
            let rest = bounds_in(cx, h, edge).unwrap();
            vcx(cx, h).simulate_mouse_move(from, None, Modifiers::none());
            assert_eq!(bounds_in(cx, h, edge).unwrap(), rest, "{what}: it follows no more");
        }
    }
}

/// The sidebar goes by whole columns of 10 points.
#[gpui::test]
fn the_sidebars_edge_follows_over_unfocused_panes(cx: &mut TestAppContext) {
    let (_f, h, _state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    // The shell beside the sidebar, the main pane with the focus.
    chord(cx, h, PaneCommand::Swap(shelbi_app::panes::Direction::Left));
    let main = main_id(cx, h);
    focus(cx, h, &main);
    let bar = bounds_in(cx, h, "sidebar-resize").unwrap();
    assert!(bounds_in(cx, h, leak(format!("pane-{a}"))).unwrap().left() < bar.right() + px(1.0));
    let from = point(bar.left() + px(1.0), px(600.0));
    press(cx, h, from);
    assert_eq!(bounds_in(cx, h, "sidebar-resize").unwrap().left(), bar.left(), "it stays put when pressed");
    for d in [4.0, 40.0, 150.0, 300.0, 2000.0, 90.0, 0.0, -2000.0, 20.0] {
        let at = from + point(px(d), px(0.0));
        to(cx, h, at);
        let gone = (bounds_in(cx, h, "sidebar-resize").unwrap().left() - bar.left()).as_f32();
        if d.abs() < 1000.0 {
            assert!((gone - d).abs() <= 5.0, "{d}: went {gone}");
        }
    }
    release_at(cx, h, from + point(px(20.0), px(0.0)));
    assert_eq!(read(cx, h, |w, _| w.window_state.sidebar_width), read(cx, h, |w, _| w.client.sidebar_width()), "saved");
}

/// A pane that closes under a drag leaves another divider at the place of
/// the held one: that isn't dragged in its stead.
#[gpui::test]
fn a_divider_is_let_go_of_when_the_panes_change(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    let _b = shell_pane(cx, h);
    age(cx, h, &a);
    let from = bounds_in(cx, h, "pane-grab-0").unwrap().center();
    press(cx, h, from);
    to(cx, h, from + point(px(30.0), px(0.0)));
    state.exit(&a, Some(0), None);
    cx.run_until_parked();
    let left = layout(cx, h);
    assert_eq!(left.len(), 2);
    to(cx, h, from + point(px(60.0), px(0.0)));
    assert_eq!(layout(cx, h).save(), left.save());
    assert!(!read(cx, h, |w, _| w.panes_dragging()));
}

/// The session of pane `id` takes the size it was last told, as a real one
/// does.
fn answer(cx: &mut TestAppContext, h: Win, state: &State, id: &PaneId) {
    let sent = state.resizes.lock().unwrap().iter().rev().find(|(p, _)| p == id).map(|(_, s)| *s).unwrap();
    state.stream(id).unbounded_send(SessionEvent::Resized { seq: 0, cols: sent.cols, rows: sent.rows }).unwrap();
    cx.run_until_parked();
    draw(cx, h);
}

/// What an unhurried minute settles, so that later resizes are the drag's.
fn settle(cx: &mut TestAppContext, h: Win) {
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx, h);
}

/// The cell of pane `id` that shows its session's cell `(col, row)`, from
/// the pane's top left.
fn cell(cx: &mut TestAppContext, h: Win, id: &PaneId, col: u16, row: u16) -> Option<(u16, u16)> {
    draw(cx, h);
    let pane = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[id].view.read(cx).pane().unwrap().clone());
    pane.read_with(cx, |p, _| p.last_frame()).expect("drawn").3.session_to_viewer(col, row)
}

/// The prompt keeps its place in a pane that grows, through the release and
/// the session's answer to it; one resize tells the program.
#[gpui::test]
fn the_text_stays_put_while_its_pane_grows(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let a = shell_pane(cx, h);
    let b = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    settle(cx, h);
    for id in [&a, &b] {
        state.output(id, "one\r\ntwo\r\n$ ");
        answer(cx, h, &state, id);
    }
    for (gap, by) in [(0, point(px(-150.0), px(0.0))), (1, point(px(0.0), px(120.0)))] {
        let from = bounds_in(cx, h, leak(format!("pane-grab-{gap}"))).unwrap().center();
        let sent = state.resizes();
        press(cx, h, from);
        for step in 1..=10 {
            to(cx, h, from + point(by.x * (step as f32 / 10.0), by.y * (step as f32 / 10.0)));
            assert_eq!(cell(cx, h, &a, 2, 2), Some((2, 2)), "gap {gap}, step {step}");
            settle(cx, h);
        }
        assert_eq!(state.resizes(), sent, "none while it is held");
        release_at(cx, h, from + by);
        settle(cx, h);
        assert_eq!(cell(cx, h, &a, 2, 2), Some((2, 2)), "gap {gap}, let go");
        let told = state.resizes.lock().unwrap()[sent..].to_vec();
        assert_eq!(told.iter().filter(|(id, _)| *id == a).count(), 1, "gap {gap}: once: {told:?}");
        answer(cx, h, &state, &a);
        answer(cx, h, &state, &b);
        assert_eq!(cell(cx, h, &a, 2, 2), Some((2, 2)), "gap {gap}, answered");
    }

    // Sized by another client, it is centered, as it always was.
    let (cols, rows) = (20, 5);
    state.stream(&a).unbounded_send(SessionEvent::Resized { seq: 0, cols, rows }).unwrap();
    cx.run_until_parked();
    let (x, y) = cell(cx, h, &a, 0, 0).unwrap();
    assert!(x > 0 && y > 0, "{x}, {y}");
}

/// A shell with scrollback gets lines of it back above its prompt as it
/// grows taller. The prompt is where that leaves it from the start: at the
/// foot of the pane, which stays where it is when the top edge is dragged.
#[gpui::test]
fn a_prompt_over_scrollback_stays_at_the_foot(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let a = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    settle(cx, h);
    answer(cx, h, &state, &a);
    let rows = state.resizes.lock().unwrap().iter().rev().find(|(p, _)| *p == a).unwrap().1.rows;
    state.output(&a, &("line\r\n".repeat(usize::from(rows) + 80) + "$ "));
    cx.run_until_parked();
    // The prompt's row in the pane, and where that is in the window.
    let prompt = |cx: &mut TestAppContext| {
        draw(cx, h);
        let pane = read(cx, h, |w, cx| w.shown_panes().unwrap().sessions[&a].view.read(cx).pane().unwrap().clone());
        pane.read_with(cx, |p, _| {
            let (bounds, _, line, placement) = p.last_frame().expect("drawn");
            let row = p.view().emulator().cursor_screen_row().unwrap();
            let row = placement.session_to_viewer(2, row).expect("in view").1;
            (row, (bounds.top() + line * f32::from(row)).as_f32(), line.as_f32())
        })
    };
    let (_, start, line) = prompt(cx);
    let from = bounds_in(cx, h, "pane-grab-0").unwrap().center();
    press(cx, h, from);
    for d in [-20.0, -70.0, -130.0] {
        to(cx, h, from + point(px(0.0), px(d)));
        let now = prompt(cx).1;
        assert!((now - start).abs() <= line, "{d}: {start} to {now}");
    }
    let held = prompt(cx);
    release_at(cx, h, from + point(px(0.0), px(-130.0)));
    settle(cx, h);
    assert_eq!(prompt(cx), held, "let go");
    answer(cx, h, &state, &a);
    assert_eq!(prompt(cx), held, "answered");
}

/// A pane made too short for its text keeps the prompt's row.
#[gpui::test]
fn a_shrinking_pane_keeps_the_prompt_in_view(cx: &mut TestAppContext) {
    let (_f, h, state, _s) = steady(cx);
    let a = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    settle(cx, h);
    answer(cx, h, &state, &a);
    let rows = state.resizes.lock().unwrap().iter().rev().find(|(p, _)| *p == a).unwrap().1.rows;
    state.output(&a, &("line\r\n".repeat(usize::from(rows) + 20) + "$ "));
    cx.run_until_parked();
    assert_eq!(cell(cx, h, &a, 2, rows - 1), Some((2, rows - 1)));
    let from = bounds_in(cx, h, "pane-grab-0").unwrap().center();
    press(cx, h, from);
    for d in [40.0, 90.0, 150.0] {
        to(cx, h, from + point(px(0.0), px(d)));
        let (col, row) = cell(cx, h, &a, 2, rows - 1).expect("in view");
        assert!(col == 2 && row < rows - 1, "{d}: {row}");
    }
    release_at(cx, h, from + point(px(0.0), px(150.0)));
}
