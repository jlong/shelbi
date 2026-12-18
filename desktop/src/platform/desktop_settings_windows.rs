//! The desktop's interface settings on Windows, the same [`Values`] the
//! Linux module reads from the settings portal:
//!
//! - animations: Settings ▸ Accessibility ▸ Visual effects ▸ Animation
//!   effects (`SPI_GETCLIENTAREAANIMATION`); off is Reduce Motion
//!   ([`super::motion`]);
//! - high contrast: a contrast theme is on (`SPI_GETHIGHCONTRAST`), which
//!   the app takes as Reduce Transparency ([`super::blur`]);
//! - overlay scroll bars: off. Windows 11's "Always show scrollbars" isn't
//!   a documented system parameter, so the terminals keep a classic bar
//!   ([`super::scrollers`]).
//!
//! Each read asks the system (a cheap call), so a change shows the next time
//! a view asks; nothing is watched.

use futures::channel::mpsc::UnboundedSender;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SPI_GETHIGHCONTRAST,
};

/// The values the app follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Values {
    pub animations: bool,
    pub overlay_scrolling: bool,
    /// The desktop asks for high contrast.
    pub high_contrast: bool,
}

/// The current values.
pub fn values() -> Values {
    Values {
        animations: client_area_animation().unwrap_or(true),
        overlay_scrolling: false,
        high_contrast: high_contrast().unwrap_or(false),
    }
}

/// The overlay-scrolling value never changes on Windows (see the module
/// doc), so there is nothing to send.
pub fn observe_overlay(_changed: UnboundedSender<()>) {}

fn client_area_animation() -> Option<bool> {
    let mut on: i32 = 0;
    // SAFETY: SPI_GETCLIENTAREAANIMATION writes one BOOL to the pointer.
    let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&mut on as *mut i32).cast(), 0) };
    (ok != 0).then_some(on != 0)
}

fn high_contrast() -> Option<bool> {
    let mut hc = HIGHCONTRASTW {
        cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32,
        dwFlags: 0,
        lpszDefaultScheme: std::ptr::null_mut(),
    };
    // SAFETY: SPI_GETHIGHCONTRAST fills the HIGHCONTRASTW whose size it is
    // given.
    let ok = unsafe { SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, (&mut hc as *mut HIGHCONTRASTW).cast(), 0) };
    (ok != 0).then_some(hc.dwFlags & HCF_HIGHCONTRASTON != 0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_system_answers_without_blocking() {
        let values = super::values();
        assert!(!values.overlay_scrolling);
        assert!(super::client_area_animation().is_some());
        assert!(super::high_contrast().is_some());
    }
}
