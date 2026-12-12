//! Waking from sleep, for the machine registry (`ms-registry`): a laptop that
//! slept with a remote connected probes every held link at once on wake,
//! instead of waiting out the relay's 30s silence.
//!
//! The registry's watch notices a wall-clock jump on every platform
//! (`shelbi_app::launch::machines::WakeWatch`); on macOS, AppKit's
//! `NSWorkspaceDidWakeNotification` says so sooner. Linux relies on the
//! clock jump alone.

use gpui::App;

/// Call `woke` on the UI thread each time the machine wakes from sleep, for
/// the app's life. Nothing on platforms without a wake notice.
#[cfg(target_os = "macos")]
pub fn on_wake(cx: &mut App, woke: impl Fn(&mut App) + 'static) {
    use std::ptr::NonNull;

    use block2::RcBlock;
    use futures::StreamExt;
    use objc2_app_kit::{NSWorkspace, NSWorkspaceDidWakeNotification};
    use objc2_foundation::{NSNotification, NSOperationQueue};

    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        let _ = tx.unbounded_send(());
    });
    let center = NSWorkspace::sharedWorkspace().notificationCenter();
    // SAFETY: the name is AppKit's own constant; no object filter; the main
    // queue runs the block on the main thread, and the block only sends on a
    // channel (Send). The observer lives as long as the app.
    let observer = unsafe {
        center.addObserverForName_object_queue_usingBlock(
            Some(NSWorkspaceDidWakeNotification),
            None,
            Some(&NSOperationQueue::mainQueue()),
            &block,
        )
    };
    std::mem::forget(observer);
    cx.spawn(async move |cx| {
        while rx.next().await.is_some() {
            tracing::info!("the machine woke from sleep");
            cx.update(|cx| woke(cx));
        }
    })
    .detach();
}

/// Call `woke` each time the machine wakes from sleep: Linux has no notice
/// the app reads, so the registry's clock-jump check is the whole of it.
#[cfg(not(target_os = "macos"))]
pub fn on_wake(_cx: &mut App, _woke: impl Fn(&mut App) + 'static) {}
