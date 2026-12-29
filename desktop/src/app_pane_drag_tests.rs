//! A pane dragged by its header (`pane-header-drag`): each place it can be
//! dropped, what shows on the way, what ends a drag with the panes as they
//! were, and what the programs notice of it.

use shelbi_app::panes::{Layout, Node};

use super::*;
use crate::theme::motion::arrival;

type At = gpui::Point<Pixels>;

/// The pane at `region`, header and all.
fn whole(cx: &mut TestAppContext, h: Win, region: &str) -> Bounds<Pixels> {
    bounds_in(cx, h, if region == "main" { "pane-main" } else { leak(region.to_string()) }).expect("a pane")
}

/// `across` and `down` it, as shares of its size.
fn spot_in(b: Bounds<Pixels>, across: f32, down: f32) -> At {
    point(b.left() + b.size.width * across, b.top() + b.size.height * down)
}

/// Clear of the name and of what stands at the right.
fn grip(cx: &mut TestAppContext, h: Win, region: &str) -> At {
    let bar = header(cx, h, region);
    point(bar.left() + bar.size.width * 0.5, bar.bottom() - px(4.0))
}

fn press(cx: &mut TestAppContext, h: Win, at: At) {
    draw(cx, h);
    vcx(cx, h).simulate_mouse_down(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

fn to(cx: &mut TestAppContext, h: Win, at: At) {
    vcx(cx, h).simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    draw(cx, h);
}

fn drop_at(cx: &mut TestAppContext, h: Win, at: At) {
    release_at(cx, h, at);
    draw(cx, h);
    draw(cx, h);
}

/// Take the pane at `region` by its header to `at`, and hold it there.
fn carry(cx: &mut TestAppContext, h: Win, region: &str, at: At) {
    let from = grip(cx, h, region);
    press(cx, h, from);
    to(cx, h, from + point(px(3.0), px(3.0)));
    assert!(!dragging(cx, h), "still a click");
    to(cx, h, from + point(px(4.0), px(4.0)));
    assert!(dragging(cx, h), "past 5 points");
    to(cx, h, at);
}

fn dragging(cx: &mut TestAppContext, h: Win) -> bool {
    let shows = bounds_in(cx, h, "pane-drag-chip").is_some();
    assert_eq!(read(cx, h, |w, _| w.lifted_pane().is_some()), shows);
    shows
}

/// What is lit.
fn light(cx: &mut TestAppContext, h: Win) -> Option<Bounds<Pixels>> {
    bounds_in(cx, h, "pane-drop")
}

/// The tree in short: `[main a] / b`, rows by spaces and columns by slashes.
fn tree(layout: &Layout, names: &[(&PaneId, &str)]) -> String {
    fn walk(node: &Node, names: &[(&PaneId, &str)], top: bool) -> String {
        match node {
            Node::Leaf(id) => names.iter().find(|(p, _)| *p == id).expect("a named pane").1.into(),
            Node::Split { axis, children } => {
                let sep = if *axis == shelbi_app::panes::Axis::Row { " " } else { " / " };
                let all = children.iter().map(|c| walk(&c.node, names, false)).collect::<Vec<_>>().join(sep);
                if top { all } else { format!("[{all}]") }
            }
        }
    }
    walk(layout.root(), names, true)
}

/// The Changelog with two shells down its right: `main [a / b]`.
fn three(cx: &mut TestAppContext) -> (Fixture, Win, Arc<State>, Scratch, [PaneId; 3]) {
    let (f, h, state, scratch) = steady(cx);
    go(cx, h, &Page::Changelog);
    let a = shell_pane(cx, h);
    let b = split_with(cx, h, PaneCommand::SplitDown, LaunchKind::Shell);
    let main = main_id(cx, h);
    (f, h, state, scratch, [main, a, b])
}

/// Each edge of another pane puts the dragged one on that side, its middle
/// trades places, and the half it takes is lit before it is let go of.
#[gpui::test]
fn a_pane_goes_where_it_is_dropped(cx: &mut TestAppContext) {
    let (_f, h, state, _s, [main, a, b]) = three(cx);
    let names = [(&main, "main"), (&a, "a"), (&b, "b")];
    let start = layout(cx, h);
    assert_eq!(tree(&start, &names), "main [a / b]");
    let region = |id: &PaneId| if *id == main { "main".to_string() } else { format!("pane-{id}") };
    for (id, onto, (across, down), after) in [
        (&b, &main, (0.1, 0.5), "b main a"),
        (&b, &main, (0.9, 0.5), "main b a"),
        (&b, &main, (0.5, 0.1), "[b / main] a"),
        (&b, &main, (0.5, 0.9), "[main / b] a"),
        (&b, &main, (0.5, 0.5), "b [a / main]"),
        (&b, &a, (0.9, 0.5), "main a b"),
        (&b, &a, (0.5, 0.1), "main [b / a]"),
        (&a, &b, (0.5, 0.5), "main [b / a]"),
        (&main, &b, (0.1, 0.5), "a / [main b]"),
        (&main, &a, (0.5, 0.5), "a [main / b]"),
        (&main, &b, (0.5, 0.9), "a / b / main"),
    ] {
        update(cx, h, |w, _, cx| {
            w.shown_panes_mut().unwrap().layout = start.clone();
            cx.notify();
        });
        draw(cx, h);
        draw(cx, h);
        let target = whole(cx, h, &region(onto));
        carry(cx, h, &region(id), spot_in(target, across, down));
        let lit = light(cx, h).unwrap_or_else(|| panic!("{after}: it says where"));
        assert_eq!(layout(cx, h).root(), start.root(), "{after}: nothing moves until the drop");
        let half = |len: Pixels| len * 0.5;
        let want = match (across, down) {
            (0.1, _) => Bounds::new(target.origin, size(half(target.size.width), target.size.height)),
            (0.9, _) => Bounds::new(spot_in(target, 0.5, 0.0), size(half(target.size.width), target.size.height)),
            (_, 0.1) => Bounds::new(target.origin, size(target.size.width, half(target.size.height))),
            (_, 0.9) => Bounds::new(spot_in(target, 0.0, 0.5), size(target.size.width, half(target.size.height))),
            _ => target,
        };
        for (got, want) in [(lit.origin, want.origin), (lit.bottom_right(), want.bottom_right())] {
            assert!((got.x - want.x).abs() < px(1.0) && (got.y - want.y).abs() < px(1.0), "{after}: {lit:?}");
        }
        drop_at(cx, h, spot_in(target, across, down));
        assert!(!dragging(cx, h) && light(cx, h).is_none(), "{after}");
        let now = layout(cx, h);
        assert_eq!(tree(&now, &names), after);
        assert_eq!(now.focused(), id, "{after}: it has the focus");
        assert_eq!(pane_has_keys(cx, h, id), *id != main, "{after}: and the keyboard");
        assert_eq!(lined(cx, h, &[region(&main), region(&a), region(&b)]), [region(id)], "{after}");
        assert_eq!(card_of(cx, h), whole(cx, h, &region(id)), "{after}: the highlight is on it");
    }
    assert_eq!((state.connects(&a), state.connects(&b)), (1, 1), "never attached again");
    assert!(state.ended().is_empty());
}

/// Its own place, the side it is on already, and past the panes: nothing is
/// lit, and dropping there changes nothing.
#[gpui::test]
fn a_drop_that_moves_nothing_changes_nothing(cx: &mut TestAppContext) {
    let (_f, h, state, _s, [_, a, b]) = three(cx);
    let (a, b) = (format!("pane-{a}"), format!("pane-{b}"));
    chord(cx, h, PaneCommand::Resize(Direction::Up));
    let start = layout(cx, h);
    let sent = state.resizes();
    let [own, above, main] = [&b, &a, &"main".to_string()].map(|r| whole(cx, h, r));
    for (name, at) in [
        ("its middle", own.center()),
        ("its edge", spot_in(own, 0.02, 0.5)),
        ("under the one above", spot_in(above, 0.5, 0.95)),
        ("the sidebar", point(px(20.0), main.center().y)),
        ("the title bar", point(main.center().x, px(4.0))),
        ("outside the window", point(px(-50.0), px(-50.0))),
    ] {
        carry(cx, h, &b, at);
        assert_eq!(light(cx, h), None, "{name}");
        drop_at(cx, h, at);
        assert!(!dragging(cx, h));
        assert_eq!(layout(cx, h), start, "{name}");
    }
    assert_eq!(state.resizes(), sent);
}

/// A side with no room for both isn't lit, and dropping there does nothing.
#[gpui::test]
fn a_side_without_room_is_not_offered(cx: &mut TestAppContext) {
    let (_f, h, _, _s, [_, _, b]) = three(cx);
    let start = layout(cx, h);
    let b = format!("pane-{b}");
    let (metrics, around) = read(cx, h, |w, _| {
        let set = w.shown_panes().unwrap();
        let area = set.area.unwrap().size;
        (set.metrics, size(px(1600.0) - area.width, px(1000.0) - area.height))
    });
    let (main, shell, gap) = (metrics.min_main, metrics.min_session, metrics.divider);
    // 10 short of a shell on either side of main, and of one over it.
    let narrow = size(px(shell.w + gap + main.w + gap + shell.w - 10.0), px(900.0));
    let low = size(px(1200.0), px(main.h + gap + shell.h - 10.0));
    let (left, top) = ((0.05, 0.5), (0.5, 0.05));
    for (area, full, free) in [(narrow, left, top), (low, top, left)] {
        vcx(cx, h).simulate_resize(area + around);
        draw(cx, h);
        draw(cx, h);
        assert!(bounds_in(cx, h, "pane-squeezed").is_none(), "{area:?} has room as it is");
        let over = whole(cx, h, "main");
        carry(cx, h, &b, spot_in(over, free.0, free.1));
        assert!(light(cx, h).is_some(), "{free:?} has room");
        to(cx, h, spot_in(over, full.0, full.1));
        assert_eq!(light(cx, h), None, "{full:?} has none");
        drop_at(cx, h, spot_in(over, full.0, full.1));
        assert_eq!(layout(cx, h).root(), start.root());
    }
}

/// Every way a drag ends without a drop leaves the layout as it was, and the
/// mouse, still down or let go of later, moves nothing.
#[gpui::test]
fn what_cancels_a_drag_leaves_the_panes_as_they_were(cx: &mut TestAppContext) {
    let (_f, h, state, _s, [main, a, b]) = three(cx);
    type Cancel<'a> = (&'a str, &'a dyn Fn(&mut TestAppContext));
    let cancels: [Cancel; 7] = [
        ("Esc", &|cx| keys(cx, h, "escape")),
        ("the window is left", &|cx| {
            vcx(cx, h).deactivate_window();
            cx.run_until_parked();
        }),
        ("a dialog opens", &|cx| {
            update(cx, h, |w, window, cx| w.open_palette(window, cx));
        }),
        ("another page shows", &|cx| {
            go(cx, h, &Page::Issues);
        }),
        ("the window changes size", &|cx| {
            vcx(cx, h).simulate_resize(size(px(1500.0), px(1000.0)));
            draw(cx, h);
        }),
        ("the pane is zoomed", &|cx| update(cx, h, |w, _, cx| {
            w.shown_panes_mut().unwrap().layout.zoom();
            cx.notify();
        })),
        ("the button came up unheard", &|cx| {
            vcx(cx, h).simulate_mouse_move(point(px(500.0), px(500.0)), None, Modifiers::none());
            cx.run_until_parked();
        }),
    ];
    for (name, cancel) in cancels {
        update(cx, h, |_, window, _| window.activate_window());
        cx.run_until_parked();
        draw(cx, h);
        let start = layout(cx, h);
        let over = spot_in(whole(cx, h, "main"), 0.1, 0.5);
        carry(cx, h, &format!("pane-{b}"), over);
        assert!(light(cx, h).is_some(), "{name}");
        state.take_typed();
        cancel(cx);
        draw(cx, h);
        assert!(!dragging(cx, h) && light(cx, h).is_none(), "{name}");
        to(cx, h, over);
        assert!(!dragging(cx, h), "{name}: it doesn't start again");
        drop_at(cx, h, over);
        if name == "Esc" {
            assert!(state.take_typed().is_empty(), "the shell never saw the key");
        }
        update(cx, h, |w, window, cx| {
            if w.overlay.is_some() {
                w.close_overlay(window, cx);
            }
        });
        go(cx, h, &Page::Changelog);
        if layout(cx, h).zoomed().is_some() {
            chord(cx, h, PaneCommand::Zoom);
        }
        assert_eq!(layout(cx, h).root(), start.root(), "{name}");
    }

    // Its program ends, which closes the pane, or leaves it a card.
    let over = spot_in(whole(cx, h, "main"), 0.1, 0.5);
    carry(cx, h, &format!("pane-{b}"), over);
    state.exit(&b, Some(3), None);
    cx.run_until_parked();
    draw(cx, h);
    assert!(card(cx, h, &b).is_some() && !dragging(cx, h), "it ended");
    drop_at(cx, h, over);
    assert_eq!(layout(cx, h).leaves(), [main.clone(), a.clone(), b.clone()]);
    // An ended pane can be taken elsewhere too, and stays ended.
    carry(cx, h, &format!("pane-{b}"), over);
    drop_at(cx, h, over);
    assert_eq!(layout(cx, h).leaves(), [b.clone(), main.clone(), a.clone()]);
    assert!(card(cx, h, &b).is_some());
    age(cx, h, &a);
    let over = spot_in(whole(cx, h, "main"), 0.1, 0.5);
    carry(cx, h, &format!("pane-{a}"), over);
    state.exit(&a, Some(0), None);
    cx.run_until_parked();
    draw(cx, h);
    assert!(!dragging(cx, h));
    assert_eq!(layout(cx, h).leaves(), [b, main], "it closed");
}

/// One pane showing, alone, zoomed or for want of room: a press on its
/// header is only that.
#[gpui::test]
fn one_pane_showing_is_not_dragged(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Changelog);
    let stays = |cx: &mut TestAppContext, region: &str, why: &str| {
        let before = layout(cx, h);
        let from = grip(cx, h, region);
        press(cx, h, from);
        to(cx, h, from + point(px(-200.0), px(300.0)));
        assert!(!dragging(cx, h), "{why}");
        drop_at(cx, h, from + point(px(-200.0), px(300.0)));
        let after = layout(cx, h);
        // A page never split has no layout of its own to compare.
        assert!(after.len() == 1 && before.len() == 1 || after == before, "{why}");
    };
    stays(cx, "main", "never split");
    let shell = shell_pane(cx, h);
    chord(cx, h, PaneCommand::Zoom);
    stays(cx, &format!("pane-{shell}"), "zoomed");
    chord(cx, h, PaneCommand::Zoom);
    vcx(cx, h).simulate_resize(size(px(700.0), px(600.0)));
    draw(cx, h);
    draw(cx, h);
    assert!(bounds_in(cx, h, "pane-squeezed").is_some());
    stays(cx, &format!("pane-{shell}"), "squeezed");
}

/// The icon and the name take the pane along; a control in the header, the ⋮
/// among them, never does, and still does what it did.
#[gpui::test]
fn a_headers_controls_are_no_handle(cx: &mut TestAppContext) {
    let (_f, h, _, _s) = steady(cx);
    go(cx, h, &Page::Issues);
    let shell = shell_pane(cx, h);
    let side = format!("pane-{shell}");
    let away = point(px(-90.0), px(200.0));
    let name = part(cx, h, "name", "main").unwrap();
    for (what, from) in [
        ("the icon", point(name.left() - px(18.0), name.center().y)),
        ("the name", point(name.left() + px(4.0), name.center().y)),
        ("the shell's name", part(cx, h, "name", &side).unwrap().center()),
    ] {
        press(cx, h, from);
        to(cx, h, from + away);
        assert!(dragging(cx, h), "{what}");
        keys(cx, h, "escape");
        drop_at(cx, h, from + away);
    }
    let more = part(cx, h, "more", "main").unwrap().center();
    let more_side = part(cx, h, "more", &side).unwrap().center();
    let mut on = vec![("⋮", more), ("the shell's ⋮", more_side)];
    for control in ["workflow-chip", "workspace-chip", "board-search", "new-issue"] {
        on.push((control, bounds_in(cx, h, control).unwrap_or_else(|| panic!("{control}")).center()));
    }
    let before = layout(cx, h);
    for (what, from) in on {
        press(cx, h, from);
        to(cx, h, from + away);
        assert!(!dragging(cx, h), "{what}");
        drop_at(cx, h, from + away);
        keys(cx, h, "escape");
    }
    assert_eq!(layout(cx, h).root(), before.root());
    open_menu(cx, h, &side);
    assert_eq!(menu(cx, h).expect("the ⋮ still opens").0.id, Some(shell));
}

/// Programs that ask for every move of the mouse get none of a drag, over
/// them or not; each is told its new size once, after the drop.
#[gpui::test]
fn programs_see_nothing_of_a_drag_but_their_new_size(cx: &mut TestAppContext) {
    let (_f, h, state, _s, [_, a, b]) = three(cx);
    for id in [&a, &b] {
        state.output(id, "scrollback\r\n\x1b[?1003h\x1b[?1006h");
    }
    cx.run_until_parked();
    draw(cx, h);
    let (over_a, over_b) = (whole(cx, h, &format!("pane-{a}")), whole(cx, h, &format!("pane-{b}")));
    // They do ask: a bare move over the focused one is told.
    state.take_typed();
    vcx(cx, h).simulate_mouse_move(over_b.center(), None, Modifiers::none());
    vcx(cx, h).simulate_mouse_move(over_b.center() + point(px(40.0), px(0.0)), None, Modifiers::none());
    cx.run_until_parked();
    assert!(!state.take_typed().is_empty(), "the mouse is reported");

    let view = |cx: &mut TestAppContext, id: &PaneId| read(cx, h, |w, _| w.shown_panes().unwrap().sessions[id].view.entity_id());
    let views = (view(cx, &a), view(cx, &b));
    // What the splits themselves changed is told by now.
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx, h);
    let sent = state.resizes();
    let at = spot_in(over_a, 0.9, 0.5);
    carry(cx, h, &format!("pane-{b}"), over_b.center());
    for step in 0..12 {
        to(cx, h, spot_in(over_a, 0.05 + 0.07 * step as f32, 0.5));
        vcx(cx, h).simulate_event(gpui::ScrollWheelEvent {
            position: over_a.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(30.0))),
            ..Default::default()
        });
        assert!(update(cx, h, |_, window, cx| ResizeHold::holds(window, cx)), "sizes are held");
    }
    to(cx, h, at);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert_eq!(state.resizes(), sent, "none before the drop");
    drop_at(cx, h, at);
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    draw(cx, h);
    assert!(!update(cx, h, |_, window, cx| ResizeHold::holds(window, cx)));
    assert_eq!(state.take_typed(), [], "no program heard of it");
    let told: Vec<PaneId> = state.resizes.lock().unwrap()[sent..].iter().map(|(id, _)| id.clone()).collect();
    let once = |id: &PaneId| told.iter().filter(|t| *t == id).count();
    assert_eq!((once(&a), once(&b)), (1, 1), "each its new size, once");
    assert_eq!((view(cx, &a), view(cx, &b)), views, "the same views");
    for id in [&a, &b] {
        let rows = read(cx, h, |w, cx| {
            let view = w.shown_panes().unwrap().sessions[id].view.read(cx);
            view.pane().unwrap().read(cx).terminal_text()
        });
        assert!(rows.contains("scrollback"), "{rows}");
        assert_eq!(state.connects(id), 1);
    }
}

/// The light goes from one place to the next as a slide does, and at once
/// under Reduce Motion.
#[gpui::test]
fn the_light_slides_between_places(cx: &mut TestAppContext) {
    let (_f, h, _, _s, [_, _, b]) = three(cx);
    let now = Rc::new(std::cell::Cell::new(std::time::Instant::now()));
    let clock = now.clone();
    update(cx, h, move |w, _, _| {
        w.clock = Rc::new(move || clock.get());
        w.reduce_motion = Rc::new(|| false);
    });
    let main = whole(cx, h, "main");
    let region = format!("pane-{b}");
    carry(cx, h, &region, spot_in(main, 0.1, 0.5));
    let from = light(cx, h).expect("at its first place at once");
    assert_eq!(from.origin, main.origin);
    to(cx, h, spot_in(main, 0.9, 0.5));
    let left = |cx: &mut TestAppContext| light(cx, h).unwrap().left();
    assert_eq!(left(cx), from.left(), "it starts from there");
    let end = Bounds::new(spot_in(main, 0.5, 0.0), from.size);
    let (mut last, mut between) = (from.left(), 0);
    for _ in 0..40 {
        now.set(now.get() + Duration::from_millis(16));
        let x = left(cx);
        between += usize::from(x > from.left() + px(1.0) && x < end.left() - px(1.0));
        last = x;
    }
    assert!(between >= 3, "{between} frames on the way");
    assert!(arrival(from, end) < Duration::from_millis(16 * 40));
    assert!((last - end.left()).abs() < px(1.0), "and arrives");

    update(cx, h, |w, _, _| w.reduce_motion = Rc::new(|| true));
    to(cx, h, spot_in(main, 0.1, 0.5));
    assert_eq!(left(cx), from.left(), "at once");
    keys(cx, h, "escape");
}

/// The chip says which pane it is, beside the pointer and inside the window.
#[gpui::test]
fn the_chip_follows_the_pointer_inside_the_window(cx: &mut TestAppContext) {
    let (_f, h, _, _s, [_, a, _]) = three(cx);
    let main = whole(cx, h, "main");
    carry(cx, h, &format!("pane-{a}"), main.center());
    let chip = bounds_in(cx, h, "pane-drag-chip").unwrap();
    assert_eq!(chip.origin, main.center() + point(px(12.0), px(12.0)));
    assert_eq!(chip.size.height, px(32.0));
    let grip = read(cx, h, |w, _| w.pane_drag.borrow().as_ref().unwrap().says());
    assert_eq!(grip, (Some("command-line".to_string()), "Shell".to_string()));
    to(cx, h, point(px(1595.0), px(995.0)));
    let chip = bounds_in(cx, h, "pane-drag-chip").unwrap();
    assert!(chip.right() <= px(1600.0) && chip.bottom() <= px(1000.0), "{chip:?}");
    keys(cx, h, "escape");
}

/// What a drag left is what is there after the next launch, and the main
/// pane, wherever it went, still isn't closed.
#[gpui::test]
fn a_dragged_layout_comes_back_after_a_restart(cx: &mut TestAppContext) {
    let (f, h, state, _s, [main, a, b]) = three(cx);
    let at = spot_in(whole(cx, h, &format!("pane-{b}")), 0.5, 0.95);
    carry(cx, h, "main", at);
    drop_at(cx, h, at);
    let moved = layout(cx, h);
    assert_eq!(moved.leaves(), [a.clone(), b.clone(), main.clone()]);
    update(cx, h, |w, window, cx| w.run_pane_command(PaneCommand::Close, window, cx));
    draw(cx, h);
    assert_eq!(layout(cx, h), moved, "it can't be closed there either");
    let h = relaunch(cx, &f, h);
    runs(cx, h);
    go(cx, h, &Page::Changelog);
    assert_eq!(layout(cx, h).save(), moved.save());
    for id in [&a, &b] {
        assert_eq!(state.spawned(id), [true, false], "attached, never started again");
    }
}
