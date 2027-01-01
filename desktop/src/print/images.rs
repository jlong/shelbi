//! A printed page's pictures, read the way the view that shows them reads
//! them, then embedded in the page ([`shelbi_app::print::Images`]): the page
//! itself loads nothing.
//!
//! Each picture's [`ImageSource`] is what the view resolves it to (the Docs
//! view's [`ImageBase::source`](shelbi_app::docs_document::ImageBase::source),
//! the Changelog's folder rule). A file here is read; a web picture is
//! fetched through the app's HTTP client; a file on the project's own
//! machine is copied here first ([`crate::far_files`]). Anything that can't
//! be read, in time or at all, or isn't a picture, is left out, and the page
//! prints its alt text.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures::channel::oneshot;
use futures::future::{self, Either};
use futures::{AsyncReadExt, FutureExt};
use gpui::http_client::HttpClient;
use gpui::{App, BackgroundExecutor, EntityId};
use shelbi_app::changelog::ImageSource;
use shelbi_app::print::Images;

/// The most one picture may weigh.
const MAX_BYTES: u64 = 32 * 1024 * 1024;
/// How long one picture may take to arrive.
const WAIT: Duration = Duration::from_secs(15);

/// Where one picture comes from, once it's known.
enum Pending {
    Here(PathBuf),
    Web(String),
    Copying(oneshot::Receiver<PathBuf>),
}

/// Start reading every picture in `sources` (by its link in the page):
/// far files start copying now. `view` draws again as copies start and end.
pub fn start(sources: Vec<(String, ImageSource)>, view: EntityId, cx: &mut App) -> Vec<(String, PendingImage)> {
    let mut out = Vec::new();
    for (link, source) in sources {
        let pending = match crate::far_files::as_copied(source, cx) {
            ImageSource::File(path) => Pending::Here(path),
            ImageSource::Web(url) => Pending::Web(url),
            ImageSource::Far(file) => {
                let (tx, rx) = oneshot::channel();
                crate::far_files::open(
                    &file,
                    view,
                    move |path, _| {
                        let _ = tx.send(path);
                    },
                    cx,
                );
                Pending::Copying(rx)
            }
            ImageSource::Missing(_) | ImageSource::Outside | ImageSource::Unavailable => continue,
        };
        out.push((link, PendingImage(pending)));
    }
    out
}

/// A picture on its way ([`start`]).
pub struct PendingImage(Pending);

/// Every picture of `pending` that arrived, embedded; off the UI thread.
pub async fn gather(pending: Vec<(String, PendingImage)>, http: Arc<dyn HttpClient>, executor: BackgroundExecutor) -> Images {
    let reads = pending.into_iter().map(|(link, PendingImage(p))| {
        let http = http.clone();
        let executor = executor.clone();
        async move {
            let read = async {
                match p {
                    Pending::Here(path) => executor.spawn(async move { read_file(&path) }).await,
                    Pending::Copying(rx) => {
                        let path = rx.await.ok()?;
                        executor.spawn(async move { read_file(&path) }).await
                    }
                    Pending::Web(url) => fetch(&url, http).await,
                }
            };
            let timer = executor.timer(WAIT);
            let bytes = match future::select(read.boxed_local(), timer.boxed_local()).await {
                Either::Left((bytes, _)) => bytes,
                Either::Right(_) => {
                    tracing::warn!(%link, "print: a picture took too long; its alt text prints");
                    None
                }
            };
            let embedded = bytes.and_then(shelbi_app::print::embedded);
            embedded.map(|e| (link, e))
        }
    });
    future::join_all(reads).await.into_iter().flatten().collect()
}

fn read_file(path: &std::path::Path) -> Option<Vec<u8>> {
    let size = std::fs::metadata(path).ok()?.len();
    if size > MAX_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

async fn fetch(url: &str, http: Arc<dyn HttpClient>) -> Option<Vec<u8>> {
    let mut response = http.get(url, gpui::http_client::AsyncBody::default(), true).await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let mut body = Vec::new();
    response.body_mut().take(MAX_BYTES + 1).read_to_end(&mut body).await.ok()?;
    (body.len() as u64 <= MAX_BYTES).then_some(body)
}
