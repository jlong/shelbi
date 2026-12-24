//! Whether the system is set to a dark appearance, for a process with no
//! window to ask: a session launched before any client shows it, and the TUI
//! noticing that the desktop around its terminal switched.
//!
//! The desktop app doesn't use this. Its window knows.

/// Whether the system appearance is dark, `None` where there isn't one to
/// read (a server, a Linux desktop that doesn't say).
///
/// Cheap on macOS and Windows (a preference read); on Linux it runs
/// `gsettings`, bounded to half a second.
pub fn is_dark() -> Option<bool> {
    imp::is_dark()
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::{c_char, c_void, CStr};

    type Ref = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFPreferencesAnyApplication: Ref;
        static kCFPreferencesCurrentUser: Ref;
        static kCFPreferencesAnyHost: Ref;
        fn CFStringCreateWithCString(alloc: Ref, text: *const c_char, encoding: u32) -> Ref;
        fn CFPreferencesSynchronize(app: Ref, user: Ref, host: Ref) -> u8;
        fn CFPreferencesCopyValue(key: Ref, app: Ref, user: Ref, host: Ref) -> Ref;
        fn CFRelease(object: Ref);
    }

    const UTF8: u32 = 0x0800_0100;

    /// `AppleInterfaceStyle` in the global domain: `Dark`, or not there in
    /// light. In Auto, macOS sets and removes it as it switches.
    pub fn is_dark() -> Option<bool> {
        // SAFETY: the domain names are constants Core Foundation defines; the
        // key is ours to release, as is the copied value.
        unsafe { Some(is_set(c"AppleInterfaceStyle", kCFPreferencesAnyApplication)) }
    }

    /// Whether `key` is set for this user in the domain `app`, as of now.
    ///
    /// # Safety
    /// `app` is a valid `CFStringRef`.
    unsafe fn is_set(key: &CStr, app: Ref) -> bool {
        let key = CFStringCreateWithCString(std::ptr::null(), key.as_ptr(), UTF8);
        if key.is_null() {
            return false;
        }
        // A process caches what it read; this drops that, so a switch shows.
        CFPreferencesSynchronize(app, kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
        let value = CFPreferencesCopyValue(key, app, kCFPreferencesCurrentUser, kCFPreferencesAnyHost);
        CFRelease(key);
        if value.is_null() {
            return false;
        }
        CFRelease(value);
        true
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The read sees another process set and remove a key while this one
        /// runs. In a domain of its own: the real one is the user's.
        #[test]
        fn a_running_process_sees_the_key_change() {
            let name = format!("com.shelbi.test.appearance-{}", std::process::id());
            let domain = std::ffi::CString::new(name.clone()).unwrap();
            let defaults = |args: &[&str]| {
                let out = std::process::Command::new("defaults").args(args).output().unwrap();
                assert!(out.status.success(), "defaults {args:?}: {out:?}");
            };
            // SAFETY: a CFString made here and released at the end.
            unsafe {
                let app = CFStringCreateWithCString(std::ptr::null(), domain.as_ptr(), UTF8);
                assert!(!is_set(c"Style", app));
                defaults(&["write", &name, "Style", "Dark"]);
                assert!(is_set(c"Style", app));
                defaults(&["delete", &name, "Style"]);
                assert!(!is_set(c"Style", app));
                CFRelease(app);
            }
            let _ = std::process::Command::new("defaults").args(["delete", &name]).output();
        }

        #[test]
        fn it_agrees_with_defaults() {
            let out = std::process::Command::new("defaults").args(["read", "-g", "AppleInterfaceStyle"]).output().unwrap();
            assert_eq!(is_dark(), Some(out.stdout.starts_with(b"Dark")));
        }
    }
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};

    /// Settings ▸ Personalization ▸ Colors' app mode.
    pub fn is_dark() -> Option<bool> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let key = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let value = wide("AppsUseLightTheme");
        let (mut light, mut len) = (0u32, std::mem::size_of::<u32>() as u32);
        // SAFETY: both names are NUL-terminated, and `light` is `len` bytes.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                std::ptr::from_mut(&mut light).cast(),
                &mut len,
            )
        };
        (status == 0).then_some(light == 0)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod imp {
    use std::time::Duration;

    /// The freedesktop `color-scheme` setting, as GNOME and the desktops that
    /// share its settings store keep it. `default` is no preference, and also
    /// what a process that can't reach the store is told, so it isn't read as
    /// light.
    pub fn is_dark() -> Option<bool> {
        let mut cmd = crate::platform::command("gsettings");
        cmd.args(["get", "org.gnome.desktop.interface", "color-scheme"]);
        let out = crate::login_env::bounded_capture_stdout(cmd, Duration::from_millis(500))?;
        match out.trim().trim_matches('\'') {
            "prefer-dark" => Some(true),
            "prefer-light" => Some(false),
            _ => None,
        }
    }
}
