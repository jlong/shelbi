//! The pairing code as a QR code: its modules, and the same drawn with
//! half-block characters for a terminal (`shelbi remote pair`, the TUI).

use qrcode::{EcLevel, QrCode};

/// The light border a scanner needs around the code, in modules.
pub const QUIET: usize = 2;

/// A QR code's modules: `true` is dark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qr {
    /// Modules per side, the border not included.
    pub width: usize,
    modules: Vec<bool>,
}

impl Qr {
    /// Encode `text` at low error correction (a screen is a clean picture,
    /// and the smaller code fits a terminal), in the smallest version that
    /// fits.
    pub fn new(text: &str) -> Result<Qr, String> {
        let code = QrCode::with_error_correction_level(text.as_bytes(), EcLevel::L)
            .map_err(|e| format!("the pairing code doesn't fit in a QR code: {e}"))?;
        let width = code.width();
        let modules = code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect();
        Ok(Qr { width, modules })
    }

    /// Whether the module at (`x`, `y`) is dark. Outside the code (the
    /// border) is light.
    pub fn dark(&self, x: usize, y: usize) -> bool {
        x < self.width && y < self.width && self.modules[y * self.width + x]
    }

    /// The code drawn in text, two modules to a character cell (`▀`, `▄`,
    /// `█`, space), dark modules as ink, with the border. Each line is
    /// `width + 2 * QUIET` characters; there are half as many lines. Draw it
    /// dark on light (a terminal's own colors may be the other way round).
    pub fn lines(&self) -> Vec<String> {
        self.draw(false)
    }

    fn draw(&self, invert: bool) -> Vec<String> {
        let side = self.width + 2 * QUIET;
        let at = |x: usize, y: usize| {
            let dark = x >= QUIET && y >= QUIET && self.dark(x - QUIET, y - QUIET);
            dark != invert
        };
        (0..side.div_ceil(2))
            .map(|row| {
                (0..side)
                    .map(|x| match (at(x, row * 2), row * 2 + 1 < side && at(x, row * 2 + 1)) {
                        (true, true) => '█',
                        (true, false) => '▀',
                        (false, true) => '▄',
                        (false, false) => ' ',
                    })
                    .collect()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pairing_sized_code_fits_a_terminal() {
        let url = format!("shelbi-remote://pair?v=1&machine=devbox&user=jlong&port=22{}", "&addr=x".repeat(30));
        let qr = Qr::new(&url).unwrap();
        let lines = qr.lines();
        assert_eq!(lines.len(), (qr.width + 2 * QUIET).div_ceil(2));
        assert!(lines.iter().all(|l| l.chars().count() == qr.width + 2 * QUIET));
        // The border is blank, and the finder pattern's corner is ink.
        assert!(lines[0].chars().all(|c| c == ' '));
        assert!(qr.dark(0, 0));
        assert!(qr.draw(true)[0].chars().all(|c| c == '█'));
    }
}
