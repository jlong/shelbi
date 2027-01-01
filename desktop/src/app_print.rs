//! Print in the window (`print-documents`): what the focused part of the
//! window can print, kept for the menus and the palette, and the print
//! itself.
//!
//! - **What prints** is [`ShelbiWindow::print_shown_now`], read off the route,
//!   the panes and the views every frame ([`ShelbiWindow::sync_print`]) and
//!   turned into a [`PrintTarget`] by [`shelbi_app::print::target`]. The
//!   command model carries it, so File ▸ Print…, the palette's Print
//!   Document… and ⌘P are live exactly while something printable has the
//!   focus: the Documentation's open document, the task pane's issue, a
//!   result's card, the Changelog's entry at the top. A pane beside the
//!   page's own view (a terminal, a simulator), the board, a diff, Settings
//!   and the launch screen print nothing. An overlay (the palette) takes the
//!   keys, so while one is up what prints is what showed when it opened,
//!   and that is what a Print picked there (the palette's, the menu's)
//!   prints once it has closed.
//! - **A print** ([`ShelbiWindow::print`]) gathers the page's content on the
//!   UI thread (a document's text as its editor holds it, unsaved edits too),
//!   then reads it through (an HTML file, its image links), fetches its
//!   pictures and builds the page off it, then hands the page to
//!   [`crate::print::send`], the system's print dialog. Focus goes back where
//!   it was when the dialog closes, and a failure is the window's toast.
//! - The documents' and issues' own menus print through the same path
//!   ([`PrintFrom::Docs`], [`PrintFrom::Issue`]), as does a Changelog HTML
//!   attachment's Print… ([`PrintFrom::File`]), read as the file it is, with
//!   only the pictures beside it (never a web one).

use gpui::{App, Context, Window};
use shelbi_app::changelog::ImageSource;
use shelbi_app::print::{PrintDoc, PrintTarget, Shown as PrintShown};
use shelbi_state::keymap::{GlobalAction, KeyChord};

use super::*;
use crate::print::PrintJob;

/// What a print prints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrintFrom {
    /// What the focused part shows (File ▸ Print…, ⌘P, the palette).
    Focused,
    /// The Documentation's open document (its ⋮ menu).
    Docs,
    /// Issue `id` (the task pane's More menu, a card's context menu).
    Issue(String),
    /// An HTML file, rendered (a Changelog attachment's Print…).
    File { name: String, source: ImageSource },
}

/// Where a page's picture is read from, by its link.
type Resolve = Box<dyn Fn(&str) -> ImageSource + Send>;

/// A page gathered on the UI thread, ready to finish off it.
enum Gathered {
    /// Its content and where its pictures come from.
    Page { doc: PrintDoc, resolve: Resolve },
    /// An HTML file still to read (and, from another machine, to copy).
    File { name: String, source: ImageSource },
}

impl ShelbiWindow {
    /// What Print acts on now: what the focused part of the window shows,
    /// or, under an overlay and for a Print picked with one up, what it
    /// showed when the overlay opened.
    pub(crate) fn print_shown_now(&self, window: &Window, cx: &App) -> PrintShown {
        if self.overlay.is_some() || self.ran_from_overlay {
            return self.print_under.clone();
        }
        self.print_shown_focused(window, cx)
    }

    /// What the focused part of the window shows, as Print reads it.
    fn print_shown_focused(&self, window: &Window, cx: &App) -> PrintShown {
        if self.settings_alone() || matches!(self.route, Route::Settings(_)) {
            return PrintShown::Nothing;
        }
        if self.chooser {
            return if self.on_shell_tab() { PrintShown::Pane } else { PrintShown::Nothing };
        }
        // With split panes, the focused one: only the page's own view prints.
        if self.shown_panes().is_some_and(|set| !set.main_focused()) {
            return PrintShown::Pane;
        }
        // The task pane over another screen (a workspace, a review), while
        // it has the keys: with the terminal under it focused, what prints
        // is what the terminal's screen prints (nothing).
        if self.detail_over.is_some() {
            let issues = self.issues.as_ref().map(|v| v.read(cx)).filter(|v| v.is_floating());
            if let Some(issues) = issues {
                if issues.has_focus(window, cx) {
                    if let Some((id, title)) = issues.shown_issue() {
                        return PrintShown::Issue { id, title };
                    }
                }
            }
        }
        match &self.route {
            Route::Result => match &self.result_review {
                Some(view) => {
                    let info = view.read(cx).review().info();
                    PrintShown::Result { id: info.task_id.clone(), title: info.title.clone() }
                }
                None => PrintShown::Other,
            },
            Route::View => match self.client.view() {
                View::Issues => match self.issues.as_ref().and_then(|v| v.read(cx).shown_issue()) {
                    Some((id, title)) => PrintShown::Issue { id, title },
                    None => PrintShown::Other,
                },
                View::Docs => PrintShown::Docs(self.docs.as_ref().and_then(|v| v.read(cx).print_name(cx))),
                View::Changelog => PrintShown::Changelog(self.changelog.as_ref().and_then(|v| v.read(cx).current_title())),
                _ => PrintShown::Other,
            },
            Route::Review | Route::Settings(_) => PrintShown::Other,
        }
    }

    /// Keep [`Self::print_target`] in step with what shows; the menus are
    /// built again when it changes (File ▸ Print… greys out or comes back).
    /// What shows is kept for an overlay that opens before the next frame.
    pub(crate) fn sync_print(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.print_shown_now(window, cx);
        let target = shelbi_app::print::target(&shown);
        self.print_under = shown;
        if target != self.print_target {
            self.print_target = target;
            cx.defer_in(window, |this, _, cx| this.sync_menus(cx));
        }
    }

    /// What Print would print now, as the command model lists it.
    pub(crate) fn print_target(&self) -> Option<PrintTarget> {
        self.print_target.clone()
    }

    /// The menus' and palette's label for the print key (⌘P).
    pub(crate) fn print_shortcut(&self) -> Option<String> {
        self.keymaps
            .global
            .first_chord_for(GlobalAction::Print)
            .map(|c| crate::keys::chord_text(c, crate::keys::display_style()))
    }

    /// `keys.yaml`'s print key (⌘P, Ctrl+Shift+P elsewhere): Print, while
    /// something printable has the focus. Otherwise the key goes on, as any
    /// other. Whether it printed.
    pub(crate) fn print_key(&mut self, chord: &KeyChord, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !crate::keys::is_print(&self.keymaps, chord) {
            return false;
        }
        // What shows may have changed since the last frame.
        self.print_target = shelbi_app::print::target(&self.print_shown_now(window, cx));
        if self.print_target.is_none() {
            return false;
        }
        self.run(CommandKind::Print, window, cx);
        true
    }

    /// Print `from`: its page in the system's print dialog. One at a time;
    /// nothing printable says so.
    pub(crate) fn print(&mut self, from: PrintFrom, window: &mut Window, cx: &mut Context<Self>) {
        if self.printing {
            self.flash("The print dialog is already open", cx);
            return;
        }
        // Read before an open overlay closes: closing it moves the keys.
        let gathered = self.gather_print(from, window, cx);
        if self.overlay.is_some() {
            self.close_overlay(window, cx);
        }
        let gathered = match gathered {
            Ok(g) => g,
            Err(why) => {
                self.show_toast(Some(shelbi_app::toast::Toast::error(why)), cx);
                return;
            }
        };
        self.printing = true;
        let focus = window.focused(cx);
        let http = cx.http_client();
        let view = cx.entity_id();
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let page = match gathered {
                Gathered::Page { doc, resolve } => Ok((doc, resolve)),
                Gathered::File { name, source } => match read_file(source, view, this.clone(), cx).await {
                    Ok((text, folder)) => {
                        // Off the UI thread: a file of several MB takes a
                        // moment to read through.
                        let doc = executor.spawn(async move { PrintDoc::html(name, text) }).await;
                        // Only pictures beside it, and never a web one
                        // (`file_image`); a copy from another machine has
                        // none beside it.
                        let resolve: Resolve = Box::new(move |link| match &folder {
                            Some(folder) => shelbi_app::print::file_image(folder, link),
                            None => ImageSource::Unavailable,
                        });
                        Ok((doc, resolve))
                    }
                    Err(why) => Err(why),
                },
            };
            let ended = match page {
                Ok((doc, resolve)) => {
                    let (doc, sources) = executor
                        .spawn(async move {
                            let sources: Vec<(String, ImageSource)> = shelbi_app::print::image_links(&doc)
                                .into_iter()
                                .map(|link| {
                                    let source = resolve(&link);
                                    (link, source)
                                })
                                .collect();
                            (doc, sources)
                        })
                        .await;
                    let pending = this.update(cx, |_, cx| crate::print::images::start(sources, view, cx)).unwrap_or_default();
                    let images = crate::print::images::gather(pending, http, executor.clone()).await;
                    let title = doc.title.clone();
                    let mode = crate::print::mode();
                    let html = executor.spawn(async move { shelbi_app::print::build(&doc, &images, &mode) }).await;
                    match this.update_in(cx, |_, window, cx| crate::print::send(PrintJob { title, html }, window, cx)) {
                        Ok(Ok(outcome)) => outcome.await.unwrap_or_else(|_| Err("the print dialog went away".into())),
                        Ok(Err(why)) => Err(why),
                        Err(_) => return,
                    }
                }
                Err(why) => Err(why),
            };
            this.update_in(cx, |this, window, cx| this.print_ended(ended, focus, window, cx)).ok();
        })
        .detach();
    }

    /// The print dialog closed (or the print never got that far): focus back
    /// where it was, and a failure said in a toast.
    fn print_ended(
        &mut self,
        ended: crate::print::Ended,
        focus: Option<gpui::FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.printing = false;
        if let Some(focus) = focus {
            window.focus(&focus, cx);
        }
        if let Err(why) = ended {
            tracing::warn!(error = %why, "print failed");
            self.show_toast(Some(shelbi_app::toast::Toast::error(format!("Couldn\u{2019}t print: {why}"))), cx);
        }
        cx.notify();
    }

    /// `from`'s content, read on the UI thread, with where its pictures
    /// come from; or why there's nothing to print.
    fn gather_print(&mut self, from: PrintFrom, window: &Window, cx: &mut Context<Self>) -> Result<Gathered, String> {
        let from = match from {
            PrintFrom::Focused => match self.print_shown_now(window, cx) {
                PrintShown::Docs(Some(_)) => PrintFrom::Docs,
                PrintShown::Issue { id, .. } => PrintFrom::Issue(id),
                PrintShown::Result { .. } => return self.gather_result(cx),
                PrintShown::Changelog(Some(_)) => return self.gather_entry(cx),
                _ => return Err("Nothing here prints: open a document or an issue".into()),
            },
            other => other,
        };
        match from {
            PrintFrom::Focused => unreachable!("read above"),
            PrintFrom::Docs => {
                let (doc, base) = self
                    .docs
                    .as_ref()
                    .and_then(|v| v.read(cx).print_doc(cx))
                    .ok_or("No document is open to print")?;
                Ok(Gathered::Page { doc, resolve: Box::new(move |link| base.source(link)) })
            }
            PrintFrom::Issue(id) => {
                let doc = self
                    .issues
                    .as_ref()
                    .and_then(|v| v.read(cx).print_doc(&id, cx))
                    .ok_or_else(|| format!("{id} isn\u{2019}t on the board any more"))?;
                Ok(Gathered::Page { doc, resolve: web_only() })
            }
            PrintFrom::File { name, source } => Ok(Gathered::File { name, source }),
        }
    }

    fn gather_result(&self, cx: &App) -> Result<Gathered, String> {
        let view = self.result_review.as_ref().ok_or("No result shows")?;
        let doc = shelbi_app::print::result_doc(view.read(cx).review().info());
        Ok(Gathered::Page { doc, resolve: web_only() })
    }

    fn gather_entry(&self, cx: &App) -> Result<Gathered, String> {
        let entry = self
            .changelog
            .as_ref()
            .and_then(|v| v.read(cx).current_entry())
            .ok_or("No Changelog entry shows")?;
        let images = entry.images(self.project_handle.key());
        let doc = shelbi_app::print::entry_doc(&entry);
        Ok(Gathered::Page { doc, resolve: Box::new(move |link| images.source(link)) })
    }
}

/// Pictures where only web ones can be read (an issue's, a result's: their
/// text has no folder of its own).
fn web_only() -> Resolve {
    Box::new(|link| shelbi_app::changelog::resolve_image(None, link))
}

/// The most an HTML file to print may weigh.
const MAX_HTML: u64 = 16 * 1024 * 1024;

/// An HTML file's text, and the folder its pictures may come from (`None`
/// for a copy from another machine, whose folder wasn't copied).
async fn read_file(
    source: ImageSource,
    view: gpui::EntityId,
    this: gpui::WeakEntity<ShelbiWindow>,
    cx: &mut gpui::AsyncWindowContext,
) -> Result<(String, Option<std::path::PathBuf>), String> {
    let (path, local) = match source {
        ImageSource::File(path) => (path, true),
        ImageSource::Far(file) => {
            let (tx, rx) = futures::channel::oneshot::channel();
            this.update(cx, |_, cx| {
                crate::far_files::open(
                    &file,
                    view,
                    move |path, _| {
                        let _ = tx.send(path);
                    },
                    cx,
                )
            })
            .map_err(|_| "the window closed".to_string())?;
            let path = rx.await.map_err(|_| "the file couldn\u{2019}t be copied from its machine".to_string())?;
            (path, false)
        }
        ImageSource::Outside => return Err("the file is outside the changelog\u{2019}s folder".into()),
        ImageSource::Missing(_) => return Err("the file isn\u{2019}t there any more".into()),
        ImageSource::Web(_) | ImageSource::Unavailable => return Err("the file can\u{2019}t be read from here".into()),
    };
    let folder = local.then(|| path.parent().map(std::path::Path::to_path_buf)).flatten();
    let text = cx
        .background_executor()
        .spawn(async move {
            let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
            if size > MAX_HTML {
                return Err("the file is too large to print".to_string());
            }
            let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        })
        .await?;
    Ok((text, folder))
}
