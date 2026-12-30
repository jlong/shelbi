//! An app's id, out of its APK.
//!
//! `adb install` doesn't say what it installed. The id is in the APK's
//! `AndroidManifest.xml`, as an attribute of its first element. That file isn't
//! text but Android's packed form of XML: chunks, each with its kind and size,
//! starting with one that has all the strings.

use std::path::Path;

use anyhow::{bail, Context, Result};

const STRINGS: u16 = 0x0001;
const ELEMENT: u16 = 0x0102;
const UTF8: u32 = 1 << 8;

/// The id of the app in the APK at `app`: `com.example.app`.
pub async fn id(app: &Path) -> Result<String> {
    let mut unzip = tokio::process::Command::new("unzip");
    let out = unzip.arg("-p").arg(app).arg("AndroidManifest.xml").stdin(std::process::Stdio::null()).output().await?;
    if out.stdout.is_empty() {
        bail!("it has no manifest: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    package(&out.stdout).context("its manifest can't be read")
}

fn package(xml: &[u8]) -> Option<String> {
    let mut at = usize::from(u16_at(xml, 2)?);
    let mut strings = None;
    while let (Some(kind), Some(header), Some(size)) = (u16_at(xml, at), u16_at(xml, at + 2), u32_at(xml, at + 4)) {
        let chunk = xml.get(at..at.checked_add(size as usize)?)?;
        match kind {
            STRINGS => strings = Some(chunk),
            ELEMENT => return attribute(chunk.get(usize::from(header)..)?, strings?, "package"),
            _ => {}
        }
        at += (size as usize).max(8);
    }
    None
}

/// The text of `element`'s attribute `name`.
fn attribute(element: &[u8], strings: &[u8], name: &str) -> Option<String> {
    let (first, size, count) = (u16_at(element, 8)?, u16_at(element, 10)?, u16_at(element, 12)?);
    (0..usize::from(count)).find_map(|n| {
        // Its namespace, its name, its value as written, and as a type and a number.
        let at = usize::from(first) + n * usize::from(size);
        let named = string(strings, u32_at(element, at + 4)?)? == name;
        named.then(|| string(strings, u32_at(element, at + 8)?)).flatten()
    })
}

/// The string number `n`.
fn string(strings: &[u8], n: u32) -> Option<String> {
    let (count, flags, start) = (u32_at(strings, 8)?, u32_at(strings, 16)?, u32_at(strings, 20)?);
    if n >= count {
        return None;
    }
    let header = usize::from(u16_at(strings, 2)?);
    let mut at = start as usize + u32_at(strings, header + n as usize * 4)? as usize;
    if flags & UTF8 != 0 {
        // Its length in characters, then in bytes, each in one byte or two.
        let mut length = || {
            let first = usize::from(*strings.get(at)?);
            at += 1;
            if first & 0x80 == 0 {
                return Some(first);
            }
            let second = usize::from(*strings.get(at)?);
            at += 1;
            Some((first & 0x7f) << 8 | second)
        };
        length()?;
        let bytes = length()?;
        return String::from_utf8(strings.get(at..at + bytes)?.to_vec()).ok();
    }
    // Longer than an id can be when it takes two.
    let length = usize::from(u16_at(strings, at)?);
    let units: Option<Vec<u16>> = (0..length).map(|i| u16_at(strings, at + 2 + i * 2)).collect();
    String::from_utf16(&units?).ok()
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: u16, header: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = kind.to_le_bytes().to_vec();
        out.extend((8 + header.len() as u16).to_le_bytes());
        out.extend((8 + header.len() as u32 + body.len() as u32).to_le_bytes());
        out.extend(header);
        out.extend(body);
        out
    }

    fn words(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    /// A manifest with `package="<id>"` after another attribute, its strings
    /// packed either way.
    fn manifest(id: &str, utf8: bool) -> Vec<u8> {
        let strings = ["versionName", "package", "1.2", id];
        let (mut offsets, mut data) = (Vec::new(), Vec::new());
        for s in strings {
            offsets.push(data.len() as u32);
            if utf8 {
                data.extend([s.len() as u8, s.len() as u8]);
                data.extend(s.as_bytes());
                data.push(0);
            } else {
                data.extend((s.len() as u16).to_le_bytes());
                data.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
                data.extend([0, 0]);
            }
        }
        let start = 28 + 4 * strings.len() as u32;
        let header = words(&[strings.len() as u32, 0, if utf8 { UTF8 } else { 0 }, start, 0]);
        let mut chunks = chunk(STRINGS, &header, &[words(&offsets), data].concat());
        chunks.extend(chunk(0x0180, &[], &words(&[1, 2])));
        let mut element = words(&[u32::MAX, 9]);
        element.extend([20u16, 20, 2, 0, 0, 0].iter().flat_map(|w| w.to_le_bytes()));
        for (name, value) in [(0, 2), (1, 3)] {
            element.extend(words(&[u32::MAX, name, value, 0x0300_0008, value]));
        }
        chunks.extend(chunk(ELEMENT, &words(&[1, u32::MAX]), &element));
        chunk(0x0003, &[], &chunks)
    }

    #[test]
    fn an_apps_id_is_read_from_its_packed_manifest() {
        for utf8 in [true, false] {
            assert_eq!(package(&manifest("com.example.pad", utf8)).as_deref(), Some("com.example.pad"));
        }
        let whole = manifest("com.example.pad", true);
        for cut in 0..whole.len() {
            assert_eq!(package(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(package(b"<?xml version=\"1.0\"?><manifest package=\"x\"/>"), None);
    }
}
