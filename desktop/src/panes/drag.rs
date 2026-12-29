//! A pane dragged by its header to another place in its page.
//!
//! ```text
//! ┌──────────────┬──────────────┐
//! │ Chat         │▒Issues▒▒▒▒▒▒▒│  The dragged pane dims where it is, a
//! │              │▒▒▒▒▒▒▒▒▒▒▒▒▒▒│  chip with its icon and name follows the
//! ├──────────────┤▒▒▒▒[>_ Shell]│  pointer, and what it would take of the
//! │ Shell (dim)  │              │  pane under the pointer is lit.
//! └──────────────┴──────────────┘
//! ```
//!
//! - A press on a header holds its pane ([`super::header`] says where on
//!   it); [`THRESHOLD`] of travel lifts it. Until then nothing shows, and
//!   letting go is a click. gpui's own drags start after 2pt, which a click
//!   easily strays, so this is no gpui drag.
//! - The layout stays as it is until the drop: only the light says where the
//!   pane would go ([`shelbi_app::panes::landing`]). It is worked out again
//!   every frame, so a layout that changes under the drag is dragged over as
//!   it is by then.
//! - The light goes from one place to the next on the app's slide.
//!
//! The window's half is `app_pane_drag.rs`: the mouse, the drop, and what
//! ends a drag.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;

use gpui::{anchored, div, point, prelude::*, px, size, AnyElement, Bounds, CursorStyle, Pixels, Point, SharedString};
use shelbi_app::panes::{Landing, PaneId};

use super::header::PaneSpot;
use super::set::PaneSet;
use crate::assets::ICON_SIZE;
use crate::elements::pane_icon::PaneIcon;
use crate::theme::motion::SlideTrack;
use crate::theme::style::{self, Type, Typography};
use crate::theme::{card, Theme};

/// How far the pointer goes from its press before the pane comes along.
const THRESHOLD: f32 = 5.0;
/// Where the chip is from the pointer, clear of it.
const CHIP_OFFSET: f32 = 12.0;
const CHIP_H: f32 = 32.0;
/// A document's name can be long.
const CHIP_MAX_W: f32 = 240.0;
/// How strongly the light shows over the pane it is on, which stays legible.
const LIGHT: f32 = 0.2;
/// How much of the dragged pane shows where it was.
pub const DIMMED: f32 = 0.4;

/// What a header says its pane is: the chip's icon and name.
#[derive(Debug, Clone)]
pub struct Grip {
    pub icon: Option<PaneIcon>,
    pub name: SharedString,
}

#[cfg(test)]
impl Grip {
    /// Its icon and name.
    pub fn says(&self) -> (Option<String>, String) {
        (self.icon.map(PaneIcon::says), self.name.to_string())
    }
}

/// A pane held by its header.
pub struct PaneDrag {
    pub spot: PaneSpot,
    pub id: PaneId,
    grip: Grip,
    /// The split area it was pressed in: another ends the drag.
    area: Bounds<Pixels>,
    /// Its program had ended already.
    ended: bool,
    from: Point<Pixels>,
    at: Point<Pixels>,
    lifted: bool,
    light: SlideTrack,
}

/// The pane a window's mouse holds, shared with its mouse and key listeners.
pub type HeldPane = Rc<RefCell<Option<PaneDrag>>>;

impl PaneDrag {
    /// Hold the pane at `spot` of `set`, pressed at `at`. `None` when there is
    /// nowhere to take it: one pane shows.
    pub fn hold(set: &PaneSet, spot: &PaneSpot, grip: &Grip, at: Point<Pixels>) -> Option<Self> {
        let id = spot.id.clone().or_else(|| set.layout.main_pane().cloned())?;
        let drag = PaneDrag {
            spot: spot.clone(),
            ended: has_ended(set, &id),
            id,
            grip: grip.clone(),
            area: set.area?,
            from: at,
            at,
            lifted: false,
            light: SlideTrack::default(),
        };
        drag.stands(set).then_some(drag)
    }

    /// Whether `set`, the panes it is of, still lets it go on.
    pub fn stands(&self, set: &PaneSet) -> bool {
        set.layout.pane(&self.id).is_some()
            && set.area == Some(self.area)
            && set.area_rect().is_some_and(|area| set.layout.solve(area, &set.metrics).panes.len() > 1)
            && (self.ended || !has_ended(set, &self.id))
    }

    /// The pointer is at `to`.
    pub fn moved(&mut self, to: Point<Pixels>) {
        self.at = to;
        let gone = to - self.from;
        self.lifted |= gone.x.as_f32().hypot(gone.y.as_f32()) > THRESHOLD;
    }

    /// Whether it went far enough to be a drag, not a click.
    pub fn lifted(&self) -> bool {
        self.lifted
    }

    /// The chip's icon and name.
    #[cfg(test)]
    pub fn says(&self) -> (Option<String>, String) {
        self.grip.says()
    }

    /// Where it would go now.
    pub fn landing(&self, set: &PaneSet) -> Option<Landing<f32>> {
        let at = self.at - self.area.origin;
        set.layout.landing(&self.id, at.x.as_f32(), at.y.as_f32(), set.area_rect()?, &set.metrics)
    }

    /// What a drag draws over the window: the light, and the chip at the
    /// pointer. It keeps the mouse from everything under it. And whether the
    /// light is on its way somewhere.
    pub fn render(&mut self, set: &PaneSet, now: Instant, reduce_motion: bool, theme: &Theme) -> (AnyElement, bool) {
        let landing = self.landing(set).map(|to| {
            let place = Bounds::new(
                self.area.origin + point(px(to.rect.x), px(to.rect.y)),
                size(px(to.rect.w), px(to.rect.h)),
            );
            (SharedString::from(format!("{}-{:?}", to.onto, to.place)), place)
        });
        if let Some((key, place)) = &landing {
            self.light.put(key, *place);
        }
        self.light.pace(now);
        self.light.select(landing.as_ref().map(|(key, _)| key.clone()), now, || reduce_motion);
        let sliding = self.light.frame(now);
        let light = landing.map(|(_, place)| {
            let b = sliding.unwrap_or(place);
            div()
                .debug_selector(|| "pane-drop".into())
                .absolute()
                .left(b.left())
                .top(b.top())
                .w(b.size.width)
                .h(b.size.height)
                .rounded(px(card::RADIUS))
                .bg(theme.accent.opacity(LIGHT))
        });
        let offset = px(CHIP_OFFSET);
        let layer = div()
            .debug_selector(|| "pane-drag".into())
            .absolute()
            .inset_0()
            .occlude()
            .cursor(CursorStyle::ClosedHand)
            .children(light)
            .child(anchored().position(self.at + point(offset, offset)).snap_to_window().child(chip(&self.grip, theme)));
        (layer.into_any_element(), sliding.is_some())
    }
}

fn has_ended(set: &PaneSet, id: &PaneId) -> bool {
    set.sessions.get(id).is_some_and(|s| s.ended.is_some())
}

/// The header in small: its icon and its name.
fn chip(grip: &Grip, theme: &Theme) -> AnyElement {
    let theme = theme.opaque();
    style::popover(div(), &theme)
        .debug_selector(|| "pane-drag-chip".into())
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .h(px(CHIP_H))
        .max_w(px(CHIP_MAX_W))
        .px(px(10.0))
        .type_style(Type::Base)
        .children(grip.icon.map(|icon| icon.draw(ICON_SIZE, theme.icon)))
        .child(div().min_w_0().truncate().child(grip.name.clone()))
        .into_any_element()
}
