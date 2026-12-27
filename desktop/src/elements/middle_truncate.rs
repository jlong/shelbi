//! A path on one line, cut in the middle to fit (`/Users/jlong/…/wt/charlie`).
//!
//! The end of a path is the part that tells paths apart, and its first
//! segment says where it lives, so a path that doesn't fit drops whole
//! segments from its middle, the ones nearest the end going first, and
//! keeps at least its first segment and its last two
//! (`Plans/desktop-settings-redesign.md`, the path field and the table's
//! `Path` cell). Only when even that doesn't fit is the line cut at its end.
//! A file's path ([`MiddleTruncate::keep_file_name`]) goes on to drop all but
//! the file's name first. The caller shows the whole path in a tooltip.
//!
//! [`candidates`] lists the cuts, longest first; [`fit`] picks the longest
//! one a measure fits in a width. [`middle_truncate`] is the element: it
//! takes its parent's width and draws the longest cut that fits, shaped in
//! the inherited text style.
// Built ahead of the Settings pages that use it; until then the visual
// frames and tests draw it.
#![cfg_attr(not(feature = "visual-check"), allow(dead_code))]

use std::panic::Location;

use gpui::{
    relative, App, Bounds, ContentMask, Element, ElementId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, Pixels, ShapedLine, SharedString, Style, TextAlign, Window,
};

/// What stands in for the segments a cut drops.
pub const ELLIPSIS: &str = "…";

/// How many of a path's last segments every cut keeps.
const TAIL: usize = 2;

/// Every way to show `path`, longest first: the path itself, then with one
/// more segment of its middle swapped for [`ELLIPSIS`] each time, the
/// segment nearest the kept end going first. The shortest keeps the first
/// segment and the last two. A path too short to cut is its only candidate.
pub fn candidates(path: &str) -> Vec<String> {
    let parts: Vec<&str> = path.split('/').collect();
    // An absolute path's first part is the empty one before its `/`: the
    // first segment is the one after it.
    let head_min = if parts.first().is_some_and(|p| p.is_empty()) { 2 } else { 1 };
    let mut out = vec![path.to_string()];
    if parts.len() <= head_min + TAIL {
        return out;
    }
    let tail = parts[parts.len() - TAIL..].join("/");
    let middle = parts.len() - TAIL - head_min;
    for hidden in 1..=middle {
        let head = parts[..parts.len() - TAIL - hidden].join("/");
        out.push(format!("{head}/{ELLIPSIS}/{tail}"));
    }
    out
}

/// [`candidates`] of a file's path: past them, its folder goes, then all but
/// its name.
pub fn file_candidates(path: &str) -> Vec<String> {
    let mut out = candidates(path);
    let parts: Vec<&str> = path.split('/').collect();
    for kept in (1..=TAIL).rev().filter(|kept| *kept < parts.len()) {
        out.push(format!("{ELLIPSIS}/{}", parts[parts.len() - kept..].join("/")));
    }
    out
}

/// The longest of `path`'s [`candidates`] that `measure` says fits in
/// `width`, or the shortest when none does.
pub fn fit(path: &str, width: f32, measure: impl FnMut(&str) -> f32) -> String {
    longest(candidates(path), width, measure)
}

fn longest(all: Vec<String>, width: f32, mut measure: impl FnMut(&str) -> f32) -> String {
    let last = all.len() - 1;
    all.into_iter()
        .enumerate()
        .find(|(ix, c)| *ix == last || measure(c) <= width)
        .map(|(_, c)| c)
        .unwrap_or_default()
}

/// `path` on one line in the inherited text style, as wide as its parent
/// lets it be, cut in the middle to fit.
pub fn middle_truncate(path: impl Into<SharedString>) -> MiddleTruncate {
    MiddleTruncate { path: path.into(), file: false }
}

pub struct MiddleTruncate {
    path: SharedString,
    file: bool,
}

impl MiddleTruncate {
    /// Keep the file's name whole for as long as it fits alone.
    pub fn keep_file_name(mut self) -> Self {
        self.file = true;
        self
    }
}

impl IntoElement for MiddleTruncate {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for MiddleTruncate {
    type RequestLayoutState = ();
    /// The line that fits, and the line height it paints in.
    type PrepaintState = Option<(ShapedLine, Pixels)>;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let line_height = window.text_style().line_height_in_pixels(window.rem_size());
        let mut style = Style {
            flex_grow: 1.0,
            flex_shrink: 1.0,
            ..Style::default()
        };
        style.size.width = relative(1.0).into();
        style.size.height = line_height.into();
        style.min_size.width = Pixels::ZERO.into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let text_style = window.text_style();
        let rem = window.rem_size();
        let font_size = text_style.font_size.to_pixels(rem);
        let line_height = text_style.line_height_in_pixels(rem);
        let shape = |text: &str, window: &mut Window| {
            let run = text_style.to_run(text.len());
            window
                .text_system()
                .shape_line(SharedString::from(text.to_string()), font_size, &[run], None)
        };
        // Half a point of slack: a shaped width a hair over a whole point
        // still fits the box laid out for it.
        let width = bounds.size.width.as_f32() + 0.5;
        let all = if self.file { file_candidates(&self.path) } else { candidates(&self.path) };
        let text = longest(all, width, |c| shape(c, window).width.as_f32());
        Some((shape(&text, window), line_height))
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _state: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some((line, line_height)) = prepaint else {
            return;
        };
        // Even the shortest cut can be too wide: it is clipped at the end.
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let _ = line.paint(bounds.origin, *line_height, TextAlign::Left, None, window, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_drops_middle_segments_nearest_its_end_first() {
        assert_eq!(
            candidates("/Users/jlong/Workspaces/shelbi/.shelbi/wt/charlie"),
            [
                "/Users/jlong/Workspaces/shelbi/.shelbi/wt/charlie",
                "/Users/jlong/Workspaces/shelbi/…/wt/charlie",
                "/Users/jlong/Workspaces/…/wt/charlie",
                "/Users/jlong/…/wt/charlie",
                "/Users/…/wt/charlie",
            ]
        );
    }

    #[test]
    fn the_first_segment_and_the_last_two_always_stay() {
        assert_eq!(candidates("~/code/shelbi/wt/alpha").last().unwrap(), "~/…/wt/alpha");
        assert_eq!(candidates("relative/a/b/c").last().unwrap(), "relative/…/b/c");
        // Too short to cut: the path is its only candidate.
        assert_eq!(candidates("/opt/homebrew/bin"), ["/opt/homebrew/bin"]);
        assert_eq!(candidates("shelbi"), ["shelbi"]);
        assert_eq!(candidates(""), [""]);
    }

    #[test]
    fn a_files_path_goes_down_to_its_name() {
        assert_eq!(
            file_candidates("site/public/images/icon.svg"),
            ["site/public/images/icon.svg", "site/…/images/icon.svg", "…/images/icon.svg", "…/icon.svg"]
        );
        assert_eq!(file_candidates("public/icon.svg"), ["public/icon.svg", "…/icon.svg"]);
        assert_eq!(file_candidates("icon.svg"), ["icon.svg"]);
    }

    #[test]
    fn fit_takes_the_longest_cut_that_fits_and_the_shortest_when_none_does() {
        let path = "/Users/jlong/Workspaces/shelbi/.shelbi/wt/charlie";
        let chars = |s: &str| s.chars().count() as f32;
        assert_eq!(fit(path, 100.0, chars), path);
        assert_eq!(fit(path, 26.0, chars), "/Users/jlong/…/wt/charlie");
        assert_eq!(fit(path, 5.0, chars), "/Users/…/wt/charlie");
    }
}
