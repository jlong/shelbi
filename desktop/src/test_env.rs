//! Tests that set process-wide env vars (`SHELBI_HOME`) hold this lock, so
//! they run one at a time.

use std::sync::{Mutex, MutexGuard};

static ENV_LOCK: Mutex<()> = Mutex::new(());

/// Hold the env until the guard drops (a panicked holder doesn't wedge it).
pub fn lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner())
}

/// Every thread in this binary falls back to one throwaway home, mounted before
/// main because a resolve runs from the first test on. A window's fixtures start
/// the same background jobs a real window does, and those outlive the test that
/// started them. A test about specific state still mounts its own under [`lock`].
/// The constructor section is the object format's: Mach-O's `__mod_init_func`
/// on macOS, ELF's `.init_array` on Linux (where the Mach-O name is just an
/// unread section, and the home would never mount), and on Windows the C
/// runtime's initializer table, `.CRT$XCU`.
#[used]
#[cfg_attr(target_os = "macos", link_section = "__DATA,__mod_init_func")]
#[cfg_attr(windows, link_section = ".CRT$XCU")]
#[cfg_attr(not(any(target_os = "macos", windows)), link_section = ".init_array")]
static MOUNT_SHARED_HOME: extern "C" fn() = {
    extern "C" fn mount() {
        shelbi_state::mount_shared_test_home();
    }
    mount
};
