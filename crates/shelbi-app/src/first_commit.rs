//! The first commit "Initialize Git here" makes: what it would
//! hold ([`FirstCommit`], which `shelbi_orchestrator::project_create`
//! reads from the folder), what to ask about before making it, and the Folder
//! step's state while it asks ([`CommitGate`]).
//!
//! A repository with no commits has nothing for a workspace to check out, so
//! initializing one always commits the files already in the folder. They may
//! never have been under version control, so the Folder step first shows the
//! ones worth a look (files that look like secrets, very large files, and
//! everything at the top of the folder when no `.gitignore` says what to
//! leave out) and goes on only once the user agrees. Every front end shows
//! the same [`Note`]s, and the engine looks again before it commits: a file
//! flagged since, or never agreed to, stops the creation with nothing
//! written.

use std::path::{Path, PathBuf};

/// The checkbox under the notes (off until the user agrees).
pub const COMMIT_ANYWAY_LABEL: &str = "Commit these files anyway";
/// How to leave a listed file out instead.
pub const LEAVE_OUT_HELP: &str = "To leave something out, add it to a .gitignore, then press Continue.";
/// The primary button while the folder's files are being read.
pub const CHECKING: &str = "Checking files…";
/// A file over this many bytes is asked about.
pub const LARGE_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// A file over [`LARGE_FILE_BYTES`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LargeFile {
    /// Its path in the folder, with `/` separators.
    pub path: String,
    pub bytes: u64,
}

/// Something at the top of the folder: a file, or a folder and how many files
/// of it would be committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopEntry {
    pub name: String,
    /// `None` for a file.
    pub files: Option<usize>,
}

/// What Git knows to sign a commit with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Identity {
    pub name_missing: bool,
    pub email_missing: bool,
}

impl Identity {
    /// Why Git can't commit, and the commands that fix it; `None` when it can.
    pub fn problem(self) -> Option<String> {
        let what = match (self.name_missing, self.email_missing) {
            (false, false) => return None,
            (true, true) => "name or email",
            (true, false) => "name",
            (false, true) => "email",
        };
        let mut lines = vec![format!("Git has no {what} set, so it can't commit your files. In a terminal, run:")];
        if self.name_missing {
            lines.push("git config --global user.name \"Your Name\"".into());
        }
        if self.email_missing {
            lines.push("git config --global user.email \"you@example.com\"".into());
        }
        lines.push("Then try again.".into());
        Some(lines.join("\n"))
    }
}

/// What initializing Git in a folder would commit. Paths are relative to the
/// folder, with `/` separators.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FirstCommit {
    /// How many files it holds.
    pub files: usize,
    /// The folder has a `.gitignore` of its own.
    pub gitignore: bool,
    /// The top of the folder, folders with the most files first.
    pub top: Vec<TopEntry>,
    /// Files that look like secrets, by name.
    pub secrets: Vec<String>,
    pub large: Vec<LargeFile>,
    /// Folders that are Git repositories of their own, which a commit can't
    /// hold: they're left out.
    pub nested: Vec<String>,
    pub identity: Identity,
}

/// One thing to look at before committing: a line, and what it's about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub heading: &'static str,
    pub items: Vec<String>,
}

impl Note {
    /// The first `max` items, the rest as "and N more".
    pub fn shown(&self, max: usize) -> Vec<String> {
        let mut out: Vec<String> = self.items.iter().take(max).cloned().collect();
        let more = self.items.len().saturating_sub(max);
        if more > 0 {
            out.push(format!("and {more} more"));
        }
        out
    }
}

impl FirstCommit {
    /// The files only the user can say are fine to commit: the ones that look
    /// like secrets and the very large ones.
    pub fn flagged(&self) -> Vec<String> {
        let mut out = self.secrets.clone();
        out.extend(self.large.iter().map(|l| l.path.clone()).filter(|p| !self.secrets.contains(p)));
        out
    }

    /// The user has to agree first.
    pub fn asks(&self) -> bool {
        !self.notes().is_empty()
    }

    /// What to look at, the most serious first.
    pub fn notes(&self) -> Vec<Note> {
        let mut out = Vec::new();
        if !self.secrets.is_empty() {
            out.push(Note { heading: "These look like secrets:", items: self.secrets.clone() });
        }
        if !self.large.is_empty() {
            let items = self.large.iter().map(|l| format!("{} ({})", l.path, size(l.bytes))).collect();
            out.push(Note { heading: "These are over 50 MB:", items });
        }
        if !self.nested.is_empty() {
            out.push(Note {
                heading: "These are Git repositories of their own, so they'll be left out:",
                items: self.nested.iter().map(|p| format!("{p}/")).collect(),
            });
        }
        if !self.gitignore && self.files > 0 {
            let items = self
                .top
                .iter()
                .map(|e| match e.files {
                    Some(n) => format!("{}/ ({})", e.name, count(n)),
                    None => e.name.clone(),
                })
                .collect();
            out.push(Note { heading: "There's no .gitignore, so everything here will be committed:", items });
        }
        out
    }

    /// The line over the notes.
    pub fn summary(&self) -> String {
        format!("Initializing Git commits the {} already here. Look these over first.", count(self.files))
    }
}

/// `1 file`, `12,431 files`.
pub fn count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    format!("{out} {}", if n == 1 { "file" } else { "files" })
}

/// `72 MB`, `1.4 GB`.
fn size(bytes: u64) -> String {
    let mb = bytes as f64 / (1024.0 * 1024.0);
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else {
        format!("{mb:.0} MB")
    }
}

/// Whether a file at `path` is, by its name, one that usually holds a secret:
/// an environment file, a private key, a credentials file. A template of one
/// (`.env.example`) isn't.
pub fn looks_secret(path: &str) -> bool {
    let path = path.to_ascii_lowercase();
    let (dir, name) = path.rsplit_once('/').unwrap_or(("", &path));
    let env_file = name == ".env" || name.starts_with(".env.") || (name.ends_with(".env") && name != ".env");
    if env_file {
        const TEMPLATES: [&str; 6] = ["example", "sample", "template", "dist", "defaults", "schema"];
        return !name.split('.').any(|part| TEMPLATES.contains(&part));
    }
    const NAMES: [&str; 19] = [
        "id_rsa", "id_dsa", "id_ecdsa", "id_ed25519", ".netrc", "_netrc", ".pgpass", ".pypirc", ".htpasswd",
        ".git-credentials", "credentials.json", "client_secret.json", "secrets.json", "secrets.yml", "secrets.yaml",
        "secrets.toml", "service-account.json", "serviceaccountkey.json", "terraform.tfstate",
    ];
    const EXTENSIONS: [&str; 9] =
        [".pem", ".key", ".p12", ".pfx", ".ppk", ".jks", ".keystore", ".kdbx", ".tfvars"];
    let in_aws = dir == ".aws" || dir.ends_with("/.aws");
    NAMES.contains(&name) || EXTENSIONS.iter().any(|e| name.ends_with(e)) || (in_aws && name == "credentials")
}

/// How many files initializing Git would commit, for the choice's line
/// ([`crate::new_project::GitSetup::lines`]). Counting takes disk and git, so
/// this only says when a count is due; the host runs it
/// (`shelbi_orchestrator::project_create::count_files`) and hands it back.
#[derive(Debug, Clone, Default)]
pub struct FileCount {
    /// The folder last asked for.
    folder: Option<PathBuf>,
    files: Option<usize>,
}

impl FileCount {
    /// `folder` shows the choice: the folder to count now, once for each.
    pub fn due(&mut self, folder: &Path) -> Option<PathBuf> {
        if self.folder.as_deref() == Some(folder) {
            return None;
        }
        *self = FileCount { folder: Some(folder.to_path_buf()), files: None };
        self.folder.clone()
    }

    /// The host counted `folder` (`None`: it couldn't). An answer for a
    /// folder no longer shown is dropped.
    pub fn answer(&mut self, folder: &Path, files: Option<usize>) {
        if self.folder.as_deref() == Some(folder) {
            self.files = files;
        }
    }

    /// The host dropped `folder`'s count before running it (the user was
    /// still typing its path): count it if it shows again.
    pub fn forget(&mut self, folder: &Path) {
        if self.folder.as_deref() == Some(folder) {
            *self = FileCount::default();
        }
    }

    pub fn files(&self) -> Option<usize> {
        self.files
    }
}

/// The Folder step's hold on Continue while Git is to be initialized. Reading
/// the folder's files takes disk and git, so pressing Continue only makes a
/// read due ([`Self::due`]); the host runs it and hands it back
/// ([`Self::answer`]), which says whether the step can move on. Every press
/// reads again, so a `.gitignore` written meanwhile counts.
#[derive(Debug, Clone, Default)]
pub struct CommitGate {
    /// The folder a read is due for.
    due: Option<PathBuf>,
    /// The folder a read is running for.
    running: Option<PathBuf>,
    /// What the last read found to ask about.
    shown: Option<FirstCommit>,
    /// The user agreed to commit what's shown.
    anyway: bool,
    /// Why the step can't move on.
    error: Option<String>,
}

impl CommitGate {
    /// Continue was pressed for `folder`.
    pub fn press(&mut self, folder: &Path) {
        if self.running.is_none() {
            self.due = Some(folder.to_path_buf());
            self.error = None;
        }
    }

    /// The folder to read now, marked running.
    pub fn due(&mut self) -> Option<PathBuf> {
        self.running = Some(self.due.take()?);
        self.running.clone()
    }

    /// A read is due or running, so Continue waits.
    pub fn busy(&self) -> bool {
        self.due.is_some() || self.running.is_some()
    }

    /// The host read `folder`. `true` moves on: nothing to ask, or the user
    /// agreed to exactly this. An answer nobody waits for any more is dropped.
    pub fn answer(&mut self, folder: &Path, read: Result<FirstCommit, String>) -> bool {
        if self.running.as_deref() != Some(folder) {
            return false;
        }
        self.running = None;
        let found = match read {
            Ok(found) => found,
            Err(why) => {
                self.error = Some(why);
                return false;
            }
        };
        self.error = found.identity.problem();
        if !found.asks() {
            self.shown = None;
            self.anyway = false;
            return self.error.is_none();
        }
        let agreed = self.anyway && self.shown.as_ref().is_some_and(|s| s.notes() == found.notes());
        self.anyway = agreed;
        self.shown = Some(found);
        agreed && self.error.is_none()
    }

    /// What to show under the offer, once a read found something to ask about.
    pub fn shown(&self) -> Option<&FirstCommit> {
        self.shown.as_ref()
    }

    /// The checkbox under it.
    pub fn anyway(&self) -> bool {
        self.anyway
    }

    pub fn toggle_anyway(&mut self) {
        if self.shown.is_some() {
            self.anyway = !self.anyway;
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The flagged files the user agreed to commit
    /// ([`crate::new_project::NewProject::commit_anyway`]).
    pub fn agreed(&self) -> Vec<String> {
        self.shown.as_ref().filter(|_| self.anyway).map(FirstCommit::flagged).unwrap_or_default()
    }

    /// Another folder, or Git isn't to be initialized after all.
    pub fn reset(&mut self) {
        *self = CommitGate::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean() -> FirstCommit {
        FirstCommit { files: 3, gitignore: true, ..FirstCommit::default() }
    }

    fn with_env() -> FirstCommit {
        FirstCommit { secrets: vec![".env".into()], ..clean() }
    }

    fn read(gate: &mut CommitGate, found: FirstCommit) -> bool {
        let folder = Path::new("/code/app");
        gate.press(folder);
        assert!(gate.busy());
        assert_eq!(gate.due().as_deref(), Some(folder));
        assert_eq!(gate.due(), None, "one read at a time");
        gate.answer(folder, Ok(found))
    }

    #[test]
    fn a_folder_is_counted_once_and_a_late_count_is_dropped() {
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        let mut count = FileCount::default();
        assert_eq!(count.due(a).as_deref(), Some(a));
        assert_eq!(count.due(a), None, "it's being counted");
        assert_eq!(count.due(b).as_deref(), Some(b));
        count.answer(a, Some(9));
        assert_eq!(count.files(), None);
        count.answer(b, Some(42));
        assert_eq!((count.files(), count.due(b)), (Some(42), None));
        count.forget(a);
        assert_eq!(count.files(), Some(42));
        count.forget(b);
        assert_eq!(count.due(b).as_deref(), Some(b), "a dropped count is due again");
    }

    #[test]
    fn names_that_look_like_secrets() {
        for path in [
            ".env", "api/.env.local", "prod.env", "certs/server.KEY", "id_rsa", ".aws/credentials", "a/.aws/credentials",
            "config/credentials.json", "infra/prod.tfvars",
        ] {
            assert!(looks_secret(path), "{path}");
        }
        for path in [
            ".env.example", "api/.env.sample", "example.env", "id_rsa.pub", "docs/credentials", "keyboard.md",
            "src/environment.rs", "monkey",
        ] {
            assert!(!looks_secret(path), "{path}");
        }
    }

    #[test]
    fn a_folder_with_a_gitignore_and_nothing_flagged_moves_on() {
        let mut gate = CommitGate::default();
        assert!(read(&mut gate, clean()));
        assert_eq!(gate.shown(), None);
        // An empty folder has nothing to ask about, .gitignore or not.
        assert!(read(&mut gate, FirstCommit::default()));
    }

    #[test]
    fn a_secret_is_shown_and_waits_for_the_user_to_agree() {
        let mut gate = CommitGate::default();
        assert!(!read(&mut gate, with_env()));
        assert_eq!(gate.shown().unwrap().notes()[0].items, [".env"]);
        assert!(!read(&mut gate, with_env()), "Continue again isn't agreeing");
        assert!(gate.agreed().is_empty());
        gate.toggle_anyway();
        assert!(read(&mut gate, with_env()));
        assert_eq!(gate.agreed(), [".env"]);

        // Something new since: ask again.
        let more = FirstCommit { secrets: vec![".env".into(), "key.pem".into()], ..clean() };
        assert!(!read(&mut gate, more));
        assert!(!gate.anyway() && gate.agreed().is_empty());

        // Left out by a .gitignore: nothing left to ask.
        assert!(read(&mut gate, clean()));
        assert!(gate.agreed().is_empty());
    }

    #[test]
    fn a_missing_identity_holds_even_a_clean_folder_and_says_the_commands() {
        let mut gate = CommitGate::default();
        let identity = Identity { name_missing: true, email_missing: true };
        assert!(!read(&mut gate, FirstCommit { identity, ..clean() }));
        let why = gate.error().unwrap();
        assert!(why.contains("user.name") && why.contains("user.email"), "{why}");
        let email = Identity { email_missing: true, ..Identity::default() }.problem().unwrap();
        assert!(email.contains("no email set") && !email.contains("user.name"), "{email}");
        assert!(read(&mut gate, clean()));
        assert_eq!(gate.error(), None);
    }

    #[test]
    fn a_failed_or_stale_read_never_moves_on() {
        let mut gate = CommitGate::default();
        gate.press(Path::new("/a"));
        let a = gate.due().unwrap();
        gate.reset();
        assert!(!gate.answer(&a, Ok(clean())), "the folder changed meanwhile");
        gate.press(&a);
        gate.due();
        assert!(!gate.answer(&a, Err("too many files".into())));
        assert_eq!(gate.error(), Some("too many files"));
        assert!(!gate.busy());
    }

    #[test]
    fn notes_say_what_and_how_much() {
        let found = FirstCommit {
            files: 12_474,
            gitignore: false,
            top: vec![
                TopEntry { name: "node_modules".into(), files: Some(12_431) },
                TopEntry { name: "one".into(), files: Some(1) },
                TopEntry { name: "README.md".into(), files: None },
            ],
            secrets: vec!["clip.key".into()],
            large: vec![
                LargeFile { path: "clip.key".into(), bytes: 60 * 1024 * 1024 },
                LargeFile { path: "video.mov".into(), bytes: 1536 * 1024 * 1024 },
            ],
            nested: vec!["vendor/lib".into()],
            identity: Identity::default(),
        };
        let items: Vec<_> = found.notes().into_iter().map(|n| n.items).collect();
        assert_eq!(items[1], ["clip.key (60 MB)", "video.mov (1.5 GB)"]);
        assert_eq!(items[2], ["vendor/lib/"]);
        assert_eq!(items[3], ["node_modules/ (12,431 files)", "one/ (1 file)", "README.md"]);
        assert_eq!(found.notes()[3].shown(1), ["node_modules/ (12,431 files)", "and 2 more"]);
        assert_eq!(found.flagged(), ["clip.key", "video.mov"], "each once");
        assert!(found.summary().contains("the 12,474 files already here"));
    }
}
