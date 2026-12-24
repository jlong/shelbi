//! Reading a harness's session files, on this machine or over SSH, without
//! writing to them and without reading more than is asked for.
//!
//! Another machine isn't assumed to have `shelbi`, so everything there goes
//! through `sh`, `find`, `stat`, `head` and `tail`, and the bytes are parsed
//! here.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use chrono::{DateTime, Utc};
use shelbi_core::{Error, Host, Result};

use super::{Entry, Line};

/// Upper bound on one call to another machine.
const REMOTE_DEADLINE: Duration = Duration::from_secs(60);
/// The first piece read from the end of a file; each further one doubles, up
/// to [`LAST_CHUNK`].
const FIRST_CHUNK: u64 = 256 * 1024;
const LAST_CHUNK: u64 = 4 * 1024 * 1024;

/// One session file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct FileInfo {
    pub path: String,
    pub size: u64,
    pub modified: Option<DateTime<Utc>>,
}

impl FileInfo {
    pub fn name(&self) -> &str {
        self.path.rsplit(['/', '\\']).next().unwrap_or(&self.path)
    }

    pub fn compressed(&self) -> bool {
        self.path.ends_with(".zst")
    }
}

/// The machine whose files are read.
pub(super) trait Files {
    /// The files directly in `dir` (and below it when `deep`) whose names end
    /// in one of `suffixes`. A folder that isn't there holds none.
    fn list(&self, dir: &str, deep: bool, suffixes: &[&str]) -> Result<Vec<FileInfo>>;
    /// The names of the folders directly in `dir`.
    fn folders(&self, dir: &str) -> Result<Vec<String>>;
    /// The first `len` bytes of each file, in order. A file that can't be read
    /// gives none.
    fn heads(&self, files: &[&FileInfo], len: u64) -> Result<Vec<Vec<u8>>>;
    /// `len` bytes of `path` from `offset`.
    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>>;
}

pub(super) struct LocalFiles;

impl Files for LocalFiles {
    fn list(&self, dir: &str, deep: bool, suffixes: &[&str]) -> Result<Vec<FileInfo>> {
        let mut out = Vec::new();
        let mut dirs = vec![Path::new(dir).to_path_buf()];
        while let Some(dir) = dirs.pop() {
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => entries,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(Error::Other(format!("Couldn't read {}: {e}", dir.display()))),
            };
            for entry in entries.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    if deep {
                        dirs.push(entry.path());
                    }
                } else if meta.is_file() && suffixes.iter().any(|s| entry.file_name().to_string_lossy().ends_with(s)) {
                    out.push(FileInfo {
                        path: entry.path().to_string_lossy().into_owned(),
                        size: meta.len(),
                        modified: meta.modified().ok().map(DateTime::from),
                    });
                }
            }
        }
        Ok(out)
    }

    fn folders(&self, dir: &str) -> Result<Vec<String>> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Ok(Vec::new()) };
        Ok(entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect())
    }

    fn heads(&self, files: &[&FileInfo], len: u64) -> Result<Vec<Vec<u8>>> {
        Ok(files.iter().map(|f| self.read(&f.path, 0, len).unwrap_or_default()).collect())
    }

    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        let read = || -> std::io::Result<Vec<u8>> {
            let mut file = std::fs::File::open(path)?;
            file.seek(SeekFrom::Start(offset))?;
            let mut out = Vec::new();
            file.take(len).read_to_end(&mut out)?;
            Ok(out)
        };
        read().map_err(|e| Error::Other(format!("Couldn't read {path}: {e}")))
    }
}

pub(super) struct RemoteFiles {
    pub host: Host,
}

/// `<size> <mtime> <path>` for each match. GNU and BSD `stat` differ. A file
/// that goes while they are listed (Codex swaps an old one for a compressed
/// one) isn't a failure.
const LIST: &str = r#"d=$1; depth=$2; shift 2
[ -d "$d" ] || exit 0
[ -r "$d" ] || { echo "$d can't be read" >&2; exit 1; }
if stat -c %s / >/dev/null 2>&1; then set -- -c '%s %Y %n' "$@"; else set -- -f '%z %m %N' "$@"; fi
if [ "$depth" = 1 ]; then find "$d" -mindepth 1 -maxdepth 1 -type f -exec stat "$1" "$2" {} +
else find "$d" -type f -exec stat "$1" "$2" {} +; fi 2>/dev/null
exit 0"#;

const FOLDERS: &str = r#"[ -d "$1" ] || exit 0
cd "$1" && find . -mindepth 1 -maxdepth 1 -type d"#;

/// Each file's length on a line, then that many bytes. The length is taken
/// first: these files only grow, so the bytes are there.
const HEADS: &str = r#"n=$1; shift
for f in "$@"; do
s=$(wc -c < "$f" 2>/dev/null) || s=0
s=$((s + 0)); [ "$s" -gt "$n" ] && s=$n
echo "$s"; [ "$s" -gt 0 ] && head -c "$s" "$f"
done; exit 0"#;

const READ: &str = r#"tail -c "+$2" "$1" | head -c "$3""#;

impl RemoteFiles {
    fn sh(&self, script: &str, args: &[&str]) -> Result<Vec<u8>> {
        let mut argv = vec!["sh", "-c", script, "sh"];
        argv.extend(args);
        let out = shelbi_ssh::run_with_deadline(&self.host, argv, REMOTE_DEADLINE).map_err(Error::Io)?;
        if !out.status.success() {
            return Err(Error::Other(format!(
                "Couldn't read the session files on the other machine: {}",
                shelbi_ssh::describe_failure(&self.host, &out)
            )));
        }
        Ok(out.stdout)
    }
}

impl Files for RemoteFiles {
    fn list(&self, dir: &str, deep: bool, suffixes: &[&str]) -> Result<Vec<FileInfo>> {
        let out = self.sh(LIST, &[dir, if deep { "0" } else { "1" }])?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .filter_map(|line| {
                let (size, rest) = line.split_once(' ')?;
                let (modified, path) = rest.split_once(' ')?;
                suffixes.iter().any(|s| path.ends_with(s)).then(|| {
                    Some(FileInfo {
                        path: path.to_string(),
                        size: size.parse().ok()?,
                        modified: modified.parse().ok().and_then(|s| DateTime::from_timestamp(s, 0)),
                    })
                })?
            })
            .collect())
    }

    fn folders(&self, dir: &str) -> Result<Vec<String>> {
        let out = self.sh(FOLDERS, &[dir])?;
        Ok(String::from_utf8_lossy(&out)
            .lines()
            .map(|l| l.trim_start_matches("./").to_string())
            .collect())
    }

    fn heads(&self, files: &[&FileInfo], len: u64) -> Result<Vec<Vec<u8>>> {
        if files.is_empty() {
            return Ok(Vec::new());
        }
        let len = len.to_string();
        let mut args = vec![len.as_str()];
        args.extend(files.iter().map(|f| f.path.as_str()));
        let out = self.sh(HEADS, &args)?;
        let mut rest = out.as_slice();
        let mut heads = Vec::with_capacity(files.len());
        for _ in files {
            let cut = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
            let size: usize = std::str::from_utf8(&rest[..cut])
                .ok()
                .and_then(|s| s.trim().parse().ok())
                .ok_or_else(|| Error::Other("The other machine sent something other than the session files.".into()))?;
            rest = &rest[(cut + 1).min(rest.len())..];
            let (head, after) = rest.split_at(size.min(rest.len()));
            heads.push(head.to_vec());
            rest = after;
        }
        Ok(heads)
    }

    fn read(&self, path: &str, offset: u64, len: u64) -> Result<Vec<u8>> {
        // `tail -c +N` counts from 1.
        self.sh(READ, &[path, &(offset + 1).to_string(), &len.to_string()])
    }
}

/// The first `len` bytes of each file, and for a compressed one what they
/// decompress to. The last line may be cut.
pub(super) fn heads(files: &dyn Files, infos: &[&FileInfo], len: u64) -> Result<Vec<Vec<u8>>> {
    let heads = files.heads(infos, len)?;
    Ok(infos
        .iter()
        .zip(heads)
        .map(|(info, head)| if info.compressed() { decompress_start(&head) } else { head })
        .collect())
}

/// What the start of a zstd file holds. `head` is usually cut mid-frame, so the
/// error at its end is expected. Whole blocks are decompressed (128 KB each),
/// so a `head` that ends inside the first gives nothing.
fn decompress_start(head: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut piece = [0u8; 16 * 1024];
    let Ok(mut decoder) = ruzstd::decoding::StreamingDecoder::new(head) else { return out };
    // Session files compress four or five times; this is only a stop.
    while out.len() < head.len().saturating_mul(32) {
        match decoder.read(&mut piece) {
            Ok(0) | Err(_) => break,
            Ok(n) => out.extend_from_slice(&piece[..n]),
        }
    }
    out
}

/// What [`last_entries`] found.
#[derive(Debug, Default)]
pub(super) struct Tail {
    /// Oldest first.
    pub entries: Vec<Entry>,
    /// Lines that weren't understood.
    pub skipped: usize,
    /// The last line was still being written, or was cut off.
    pub cut_short: bool,
}

/// The newest entries of a JSONL file, going back until `want` of them are
/// messages. Reads backwards from the end, so a big file costs only what is
/// returned; a compressed one has to be decompressed from the start, but only
/// the end of it is kept.
pub(super) fn last_entries(
    files: &dyn Files,
    info: &FileInfo,
    want: usize,
    parse: fn(&[u8]) -> Option<Line>,
) -> Result<Tail> {
    if info.compressed() {
        return last_entries_compressed(files, info, want, parse);
    }
    let mut tail = Tail::default();
    let mut found = 0;
    let mut end = info.size;
    let mut chunk = FIRST_CHUNK;
    // The start of the line the last piece cut into.
    let mut carry: Vec<u8> = Vec::new();
    let mut at_end = true;
    'file: while end > 0 && found < want {
        let start = end.saturating_sub(chunk);
        let mut buf = files.read(&info.path, start, end - start)?;
        if buf.len() as u64 != end - start {
            return Err(Error::Other(format!("{} changed while it was being read. Try again.", info.path)));
        }
        buf.append(&mut carry);
        end = start;
        chunk = (chunk * 2).min(LAST_CHUNK);
        let whole = if start == 0 {
            0
        } else {
            match buf.iter().position(|b| *b == b'\n') {
                Some(i) => i + 1,
                None => {
                    carry = buf;
                    continue;
                }
            }
        };
        for line in buf[whole..].split(|b| *b == b'\n').rev() {
            let unfinished = std::mem::take(&mut at_end);
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            match parse(line) {
                None if unfinished => tail.cut_short = true,
                None => tail.skipped += 1,
                Some(line) => {
                    tail.skipped += usize::from(line.unknown);
                    found += line.entries.iter().filter(|e| e.is_message()).count();
                    tail.entries.extend(line.entries.into_iter().rev());
                    if found >= want {
                        break 'file;
                    }
                }
            }
        }
        buf.truncate(whole);
        carry = buf;
    }
    tail.entries.reverse();
    Ok(tail)
}

fn last_entries_compressed(
    files: &dyn Files,
    info: &FileInfo,
    want: usize,
    parse: fn(&[u8]) -> Option<Line>,
) -> Result<Tail> {
    let bytes = files.read(&info.path, 0, info.size)?;
    let bad = |e: &dyn std::fmt::Display| Error::Other(format!("Couldn't decompress {}: {e}", info.path));
    let decoder = ruzstd::decoding::StreamingDecoder::new(bytes.as_slice()).map_err(|e| bad(&e))?;
    let mut reader = BufReader::new(decoder);
    let mut tail = Tail::default();
    let mut kept: VecDeque<Entry> = VecDeque::new();
    let mut found = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        // A file cut off mid-write still gives everything before the cut.
        let read = reader.read_until(b'\n', &mut line);
        if line.iter().all(u8::is_ascii_whitespace) {
            match read {
                Ok(0) => break,
                Err(_) => {
                    tail.cut_short = true;
                    break;
                }
                Ok(_) => continue,
            }
        }
        match parse(&line) {
            None if line.last() != Some(&b'\n') => tail.cut_short = true,
            None => tail.skipped += 1,
            Some(parsed) => {
                tail.skipped += usize::from(parsed.unknown);
                found += parsed.entries.iter().filter(|e| e.is_message()).count();
                kept.extend(parsed.entries);
                while found > want {
                    found -= usize::from(kept.pop_front().is_some_and(|e| e.is_message()));
                }
            }
        }
        if read.is_err() {
            tail.cut_short = true;
            break;
        }
    }
    tail.entries = kept.into();
    Ok(tail)
}
