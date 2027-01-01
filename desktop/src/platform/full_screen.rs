//! macOS full screen starting and ending, for the title bars, which keep no
//! room for the traffic lights there (`views::sidebar::full_screen`).
//!
//! AppKit turns a window's full screen bit on (or off) as its animation
//! starts, and resizes the window right after. gpui redraws on the resize, so
//! a title bar moves once, before the animation shows it. A window that is
//! already as large as the screen (zoomed, with the menu bar and the Dock
//! hidden) isn't resized, and gpui says nothing of full screen itself, so
//! AppKit's own notices redraw the windows too.

use gpui::App;

/// Redraw the app's windows whenever one of them enters or leaves full
/// screen, for the app's life.
#[cfg(target_os = "macos")]
pub fn follow(cx: &mut App) {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use futures::StreamExt;
    use objc2_app_kit::{
        NSWindowDidEnterFullScreenNotification, NSWindowDidExitFullScreenNotification,
        NSWindowWillEnterFullScreenNotification, NSWindowWillExitFullScreenNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter, NSOperationQueue};

    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        let _ = tx.unbounded_send(());
    });
    // The Will notices come just before the bit changes, and are read after
    // it has: the redraw runs on a later turn of the main thread. The Did
    // ones catch a change that was called off.
    // SAFETY: the names are AppKit's own constants.
    let names = unsafe {
        [
            NSWindowWillEnterFullScreenNotification,
            NSWindowDidEnterFullScreenNotification,
            NSWindowWillExitFullScreenNotification,
            NSWindowDidExitFullScreenNotification,
        ]
    };
    for name in names {
        // SAFETY: no object filter; the main queue runs the block on the main
        // thread, and the block only sends on a channel (`Send`).
        let observer = unsafe {
            NSNotificationCenter::defaultCenter().addObserverForName_object_queue_usingBlock(
                Some(name),
                None,
                Some(&NSOperationQueue::mainQueue()),
                &block,
            )
        };
        // Observed for the app's life.
        std::mem::forget(observer);
    }
    cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            cx.update(|cx| cx.refresh_windows());
        }
    })
    .detach();
}

/// The title bars are the same in full screen everywhere else.
#[cfg(not(target_os = "macos"))]
pub fn follow(_cx: &mut App) {}

/// Put a test's window in full screen, or take it out, as AppKit does: the
/// window says so, then it is resized, to `size`.
#[cfg(test)]
pub fn toggle(cx: &mut gpui::VisualTestContext, size: gpui::Size<gpui::Pixels>) {
    cx.update(|window, _| window.toggle_fullscreen());
    cx.simulate_resize(size);
    cx.run_until_parked();
}
