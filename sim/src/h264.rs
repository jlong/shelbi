//! The little that is read out of an H.264 frame in Annex B form.

const IDR: u8 = 5;
const SEQUENCE: u8 = 7;

/// Whether the frame can be decoded with no earlier one.
pub fn is_keyframe(frame: &[u8]) -> bool {
    units(frame).any(|unit| kind(unit) == IDR)
}

/// The frame's sequence parameters, which say how big the picture is: when they
/// change, so has the screen.
pub fn sequence(frame: &[u8]) -> Option<&[u8]> {
    units(frame).find(|unit| kind(unit) == SEQUENCE)
}

fn kind(unit: &[u8]) -> u8 {
    unit.first().map_or(0, |b| b & 0x1f)
}

/// The units between the start codes (`00 00 01`, or with one more zero).
fn units(frame: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = after_start(frame);
    std::iter::from_fn(move || {
        let unit = rest?;
        let end = unit.windows(3).position(|w| w == [0, 0, 1]);
        rest = end.and_then(|end| unit.get(end + 3..));
        let unit = &unit[..end.unwrap_or(unit.len())];
        // A four-byte start code leaves its first zero on the unit before it.
        Some(unit.strip_suffix(&[0]).unwrap_or(unit))
    })
}

fn after_start(frame: &[u8]) -> Option<&[u8]> {
    let at = frame.windows(3).position(|w| w == [0, 0, 1])?;
    frame.get(at + 3..)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_keyframe_is_told_from_the_rest_and_its_sequence_read() {
        let key = [0, 0, 0, 1, 0x67, 9, 9, 0, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65, 7, 7];
        assert!(is_keyframe(&key));
        assert_eq!(sequence(&key), Some(&[0x67, 9, 9][..]));
        let delta = [0, 0, 0, 1, 0x41, 7, 0x65, 0, 0, 1];
        assert!(!is_keyframe(&delta));
        assert_eq!(sequence(&delta), None);
        assert!(!is_keyframe(&[]) && !is_keyframe(&[0, 0, 1]));
    }
}
