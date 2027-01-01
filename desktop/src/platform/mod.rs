//! Platform integration: everything the app needs from the machine before it
//! can talk to Shelbi.
//!
//! The app is a client of the `shelbi` CLI package: it embeds neither the
//! daemon nor the session process. Launched from Finder (or Walker, on
//! Linux) it may have no shell `PATH`, so [`Bootstrap`] resolves the
//! login-shell environment ([`env`]), finds `shelbi` ([`discovery`]) or,
//! when there is none on macOS, installs the release matching the app
//! ([`install`]; on Linux the package provides it), has it start the daemon
//! ([`daemon`]), connects to the control socket and checks the versions
//! match exactly ([`control`], [`version`]), and fails at the step that
//! broke with what its screen needs to name the fix. `views::bootstrap`
//! renders each state.
//!
//! What differs between macOS, Linux and Windows (install locations, the
//! package manager's commands, opening files and URLs, relaunching, the
//! panels' start folders) sits behind [`os`], one sibling file per OS.
//!
//! `--print-version` ([`print_version`]) is bootstrap's headless check, and
//! [`update`] the once-a-day new-release check. [`font_smoothing`] turns
//! macOS stem thickening off for the app at launch, so text draws at the
//! frames' weight, and [`metal_blend`] corrects gpui's Metal alpha blending
//! so a translucent window's fills tint the glass. [`video`] reads and plays
//! the Changelog's videos with macOS's AVFoundation. Native menus and system
//! notifications (`dt-menus-notifications`) are platform concerns too, but
//! live where that subtask puts them; the app bundle is `scripts/bundle.sh`.

pub mod app_icons;
pub mod app_image;
pub mod blur;
pub mod bootstrap;
pub mod breath_layer;
pub mod control;
pub mod daemon;
#[cfg(not(target_os = "macos"))]
#[cfg_attr(windows, path = "desktop_settings_windows.rs")]
pub mod desktop_settings;
pub mod discovery;
pub mod dock_icon;
pub mod env;
pub mod feedback;
pub mod font_smoothing;
pub mod full_screen;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod hyprland;
#[cfg(all(unix, not(target_os = "macos")))]
pub mod icon_theme;
pub mod install;
pub mod launch;
pub mod metal_blend;
pub mod motion;
pub mod open_panel;
pub mod os;
pub mod print_version;
pub mod relaunch;
pub mod screen;
pub mod scrollers;
pub mod sim_video;
pub mod update;
pub mod version;
pub mod video;
pub mod wake;

// A `#!/bin/sh` fake CLI and the macOS installer's release fixture: Unix only
// (Windows runs no `#!` script by path, and `shelbi.exe` can't be a script).
#[cfg(all(test, unix))]
mod integration_tests;

pub use bootstrap::{Bootstrap, BootstrapEvent, BootstrapState, Failure, Ready, SystemPlatform};
pub use control::RelaunchNotice;
