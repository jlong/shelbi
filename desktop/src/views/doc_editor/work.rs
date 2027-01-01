//! What the editor did, counted for the tests and `--bench-docs`: a long
//! document has to cost what its visible part does (`long-docs-slow`), and
//! counts say so whatever else the machine is doing.

/// What was done on this thread since the last [`take`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Work {
    /// Texts shaped: a row's, a table cell's, a piece of an image row's.
    pub shaped: usize,
    /// Rows painted.
    pub painted: usize,
    /// Checkboxes given a hitbox.
    pub checks: usize,
    /// Documents laid out.
    pub laid_out: usize,
}

#[cfg(any(test, feature = "visual-check"))]
thread_local! {
    static WORK: std::cell::Cell<Work> = const { std::cell::Cell::new(Work { shaped: 0, painted: 0, checks: 0, laid_out: 0 }) };
}

/// Count what `f` adds.
#[cfg(any(test, feature = "visual-check"))]
pub fn count(f: impl FnOnce(&mut Work)) {
    WORK.with(|w| {
        let mut now = w.get();
        f(&mut now);
        w.set(now);
    });
}

#[cfg(not(any(test, feature = "visual-check")))]
pub fn count(_: impl FnOnce(&mut Work)) {}

/// What was done since this was last asked.
#[cfg(any(test, feature = "visual-check"))]
pub fn take() -> Work {
    WORK.with(std::cell::Cell::take)
}

/// A part of the editor's frame, timed for `--bench-docs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// Laying the document out.
    Layout,
    /// Hitboxes and what follows the layout.
    Prepaint,
    Paint,
}

#[cfg(feature = "visual-check")]
thread_local! {
    static SPENT: std::cell::Cell<[std::time::Duration; 3]> = const { std::cell::Cell::new([std::time::Duration::ZERO; 3]) };
}

/// Times a part of the frame for as long as it lives.
#[cfg(feature = "visual-check")]
pub struct Timer(Part, std::time::Instant);

#[cfg(feature = "visual-check")]
impl Drop for Timer {
    fn drop(&mut self) {
        SPENT.with(|s| {
            let mut now = s.get();
            now[self.0 as usize] += self.1.elapsed();
            s.set(now);
        });
    }
}

#[cfg(feature = "visual-check")]
pub fn timer(part: Part) -> Timer {
    Timer(part, std::time::Instant::now())
}

/// Times nothing without the bench.
#[cfg(not(feature = "visual-check"))]
pub struct Timer;

#[cfg(not(feature = "visual-check"))]
pub fn timer(_: Part) -> Timer {
    Timer
}

/// The time each [`Part`] took since this was last asked, in its order.
#[cfg(all(feature = "visual-check", target_os = "macos"))]
pub fn take_spent() -> [std::time::Duration; 3] {
    SPENT.with(std::cell::Cell::take)
}
