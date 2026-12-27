//! A native open panel that starts in a given folder, for Settings' Browse…
//! in the Editor and Diff tool pickers: gpui's `prompt_for_paths` can't name
//! the folder it opens in, and these start in `/Applications` on macOS
//! (`NSOpenPanel`), `/usr/bin` on Linux (the XDG Desktop Portal's file
//! chooser) and `C:\Program Files` on Windows (the common Open dialog;
//! `platform::os::BROWSE_START`).
//!
//! Settings ▸ Project chooses a project's icon with it too, starting in the
//! project's folder and taking only images ([`Kind::Icon`]).
//!
//! It chooses files only. An `.app` is a package, which the panel treats as
//! a file, so apps and executables are both choosable; what a pick becomes
//! is the shared model's call (`shelbi_state::tools::choice_from_path`).

use std::path::{Path, PathBuf};

use futures::channel::oneshot;
use shelbi_app::project_icon::EXTENSIONS;

/// What a panel lets the user choose.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    /// An app or a program: any file.
    Program,
    /// A project's icon: the image formats one can be in.
    Icon,
}

/// Show the panel in `start`, titled with `message`; the receiver gets the
/// chosen file, or `None` when the user cancels. Call on the main thread.
#[cfg(target_os = "macos")]
pub fn choose_file(start: &Path, message: &str, kind: Kind) -> oneshot::Receiver<Option<PathBuf>> {
    use std::cell::Cell;

    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
    use objc2_foundation::{NSArray, NSString, NSURL};

    let (tx, rx) = oneshot::channel();
    let Some(mtm) = MainThreadMarker::new() else {
        tracing::warn!("the open panel can only be shown on the main thread");
        let _ = tx.send(None);
        return rx;
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseFiles(true);
    panel.setCanChooseDirectories(false);
    panel.setAllowsMultipleSelection(false);
    panel.setResolvesAliases(true);
    panel.setDirectoryURL(NSURL::from_directory_path(start).as_deref());
    panel.setMessage(Some(&NSString::from_str(message)));
    if let Kind::Icon = kind {
        let types: Vec<_> = EXTENSIONS.iter().map(|ext| NSString::from_str(ext)).collect();
        // Its replacement takes types from a framework of its own.
        #[allow(deprecated)]
        panel.setAllowedFileTypes(Some(&NSArray::from_retained_slice(&types)));
    }
    panel.setPrompt(Some(&NSString::from_str("Choose")));
    let tx = Cell::new(Some(tx));
    let handler = RcBlock::new({
        let panel = panel.clone();
        move |response: NSModalResponse| {
            let Some(tx) = tx.take() else {
                return;
            };
            let picked = (response == NSModalResponseOK)
                .then(|| panel.URLs().iter().filter(|u| u.isFileURL()).find_map(|u| u.to_file_path()))
                .flatten();
            let _ = tx.send(picked);
        }
    });
    panel.beginWithCompletionHandler(&handler);
    rx
}

/// Show the portal's file chooser in `start`, titled with `message`; the
/// receiver gets the chosen file, or `None` when the user cancels or there
/// is no portal (which is logged). The request runs on a thread of its own:
/// the portal answers when the user does.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn choose_file(start: &Path, message: &str, kind: Kind) -> oneshot::Receiver<Option<PathBuf>> {
    let (tx, rx) = oneshot::channel();
    let (start, message) = (start.to_path_buf(), message.to_string());
    let spawned = std::thread::Builder::new()
        .name("shelbi-desktop-file-chooser".into())
        .spawn(move || {
            let picked = futures::executor::block_on(portal_choose_file(&start, &message, kind));
            let _ = tx.send(picked.unwrap_or_else(|e| {
                tracing::warn!(%e, "the file chooser portal didn't answer");
                None
            }));
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "couldn't start the file chooser");
    }
    rx
}

#[cfg(all(unix, not(target_os = "macos")))]
async fn portal_choose_file(start: &Path, message: &str, kind: Kind) -> Result<Option<PathBuf>, ashpd::Error> {
    use ashpd::desktop::file_chooser::{FileFilter, OpenFileRequest};
    let icons = EXTENSIONS.iter().fold(FileFilter::new("Images"), |filter, ext| {
        filter.glob(&format!("*.{ext}")).glob(&format!("*.{}", ext.to_uppercase()))
    });
    let request = OpenFileRequest::default()
        .title(message)
        .accept_label("Choose")
        .modal(true)
        .multiple(false)
        .directory(false)
        .filters(matches!(kind, Kind::Icon).then_some(icons))
        .current_folder(start)?
        .send()
        .await?;
    match request.response() {
        Ok(files) => Ok(files.uris().iter().find_map(|uri| file_uri_path(uri.as_str()))),
        // The user cancelled.
        Err(ashpd::Error::Response(_)) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Show the common Open dialog (`GetOpenFileNameW`) in `start`, titled with
/// `message` and listing what `kind` names first; the receiver gets the chosen file,
/// or `None` when the user cancels. The dialog is modal to nothing and runs
/// on a thread of its own, so the app keeps drawing while it is up.
#[cfg(windows)]
pub fn choose_file(start: &Path, message: &str, kind: Kind) -> oneshot::Receiver<Option<PathBuf>> {
    let (tx, rx) = oneshot::channel();
    let (start, message) = (start.to_path_buf(), message.to_string());
    let spawned = std::thread::Builder::new()
        .name("shelbi-desktop-file-chooser".into())
        .spawn(move || {
            let _ = tx.send(open_file_dialog(&start, &message, kind));
        });
    if let Err(e) = spawned {
        tracing::warn!(%e, "couldn't start the file chooser");
    }
    rx
}

#[cfg(windows)]
fn open_file_dialog(start: &Path, message: &str, kind: Kind) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };

    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let start = wide(start.as_os_str());
    let title = wide(std::ffi::OsStr::new(message));
    // Pairs of label and pattern, each NUL-ended, the list ended by a second
    // NUL.
    let filter = match kind {
        Kind::Program => "Programs (*.exe)\0*.exe\0All files (*.*)\0*.*\0\0".to_string(),
        Kind::Icon => format!("Images\0*.{}\0\0", EXTENSIONS.join(";*.")),
    };
    let filter: Vec<u16> = filter.encode_utf16().collect();
    let mut file = vec![0u16; 32 * 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file.as_mut_ptr();
    ofn.nMaxFile = file.len() as u32;
    ofn.lpstrInitialDir = start.as_ptr();
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    // SAFETY: every pointer in `ofn` is to a buffer that outlives the call,
    // and `nMaxFile` is `file`'s length.
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return None;
    }
    let len = file.iter().position(|&c| c == 0).unwrap_or(file.len());
    Some(PathBuf::from(std::ffi::OsString::from_wide(&file[..len])))
}

/// The local path a `file://` URI names (percent-decoded); `None` for any
/// other URI.
#[cfg_attr(not(all(unix, not(target_os = "macos"))), allow(dead_code))]
pub fn file_uri_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // `file:///x` has an empty host; `file://localhost/x` names this one.
    let path = rest.strip_prefix("localhost").unwrap_or(rest);
    path.starts_with('/')
        .then(|| PathBuf::from(shelbi_app::changelog::percent_decode(path)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_decode_to_local_paths() {
        assert_eq!(file_uri_path("file:///usr/bin/nvim"), Some(PathBuf::from("/usr/bin/nvim")));
        assert_eq!(file_uri_path("file:///home/me/My%20Apps/zed"), Some(PathBuf::from("/home/me/My Apps/zed")));
        assert_eq!(file_uri_path("file://localhost/opt/x"), Some(PathBuf::from("/opt/x")));
        assert_eq!(file_uri_path("https://example.com/x"), None);
    }
}
