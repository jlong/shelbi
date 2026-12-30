//! Turning a touch back.
//!
//! Where the tools send the picture upright however the device is held (Xcode
//! 26), a client turns it by [`SimScreen::turn`] to show it, and touches it as
//! shown. The device wants the touch on its upright screen, so it is turned back
//! here, once, for every client.

use shelbi_proto::sim::{SimOrientation, SimScreen};

use crate::backend::Event;

/// How far to turn an upright picture of a device held `held`, in degrees
/// clockwise. Measured on Xcode 26.2, with idb's names for the two landscapes.
pub fn of(held: SimOrientation) -> u16 {
    match held {
        SimOrientation::Portrait => 0,
        SimOrientation::LandscapeLeft => 90,
        SimOrientation::PortraitUpsideDown => 180,
        SimOrientation::LandscapeRight => 270,
    }
}

/// An upright screen of `width` by `height` points, as shown turned by `turn`.
pub fn shown(width: f64, height: f64, scale: f64, turn: u16) -> SimScreen {
    let (width, height) = if turn % 180 == 90 { (height, width) } else { (width, height) };
    SimScreen { width, height, scale, turn }
}

/// The point (`x`, `y`) of `screen` as shown, on the upright screen.
pub fn back(screen: &SimScreen, (x, y): (f64, f64)) -> (f64, f64) {
    match screen.turn {
        90 => (y, screen.width - x),
        180 => (screen.width - x, screen.height - y),
        270 => (screen.height - y, x),
        _ => (x, y),
    }
}

/// `event` with its positions turned back.
pub fn event_back(screen: &SimScreen, event: Event) -> Event {
    let at = |x, y| back(screen, (x, y));
    match event {
        Event::Touch { phase, x, y } => {
            let (x, y) = at(x, y);
            Event::Touch { phase, x, y }
        }
        Event::TwoTouch { phase, at } => Event::TwoTouch { phase, at: at.map(|at| back(screen, at)) },
        Event::Swipe { from, to, millis } => Event::Swipe { from: back(screen, from), to: back(screen, to), millis },
        Event::Pinch { x, y, scale, millis } => {
            let (x, y) = at(x, y);
            Event::Pinch { x, y, scale, millis }
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The two the spike measured, on a 402 by 874 device: held one way a
    /// sideways (x, y) is (402 - y, x), the other way (y, 874 - x).
    #[test]
    fn a_sideways_touch_lands_where_it_was_measured_to() {
        let held = |o| shown(402.0, 874.0, 3.0, of(o));
        let right = held(SimOrientation::LandscapeRight);
        assert_eq!((right.width, right.height), (874.0, 402.0));
        assert_eq!(back(&right, (100.0, 30.0)), (372.0, 100.0));
        let left = held(SimOrientation::LandscapeLeft);
        assert_eq!(back(&left, (100.0, 30.0)), (30.0, 774.0));
        assert_eq!(back(&held(SimOrientation::PortraitUpsideDown), (100.0, 30.0)), (302.0, 844.0));
        assert_eq!(back(&held(SimOrientation::Portrait), (100.0, 30.0)), (100.0, 30.0));
    }

    #[test]
    fn both_ends_of_a_swipe_turn_and_typing_doesnt() {
        let screen = shown(402.0, 874.0, 3.0, 90);
        let swipe = Event::Swipe { from: (0.0, 0.0), to: (874.0, 402.0), millis: 9 };
        assert_eq!(event_back(&screen, swipe), Event::Swipe { from: (0.0, 874.0), to: (402.0, 0.0), millis: 9 });
        assert_eq!(event_back(&screen, Event::Text("a".into())), Event::Text("a".into()));
    }
}
