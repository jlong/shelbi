//! The Default shell setting (`shell:` in `~/.shelbi/config.yaml`): which of
//! the shells installed on a Windows machine a new terminal Shelbi opens runs.
//!
//! Windows machines often carry several shells (PowerShell 7, Windows
//! PowerShell 5.1, Git Bash, Command Prompt, WSL), so Settings ▸ Tools lists
//! the ones found ([`installed_shells`]) and saves the pick by its id
//! ([`ShellKind::id`]: `shell: git-bash`). The terminals it governs are the
//! interactive ones: the desktop app's Open Shell tabs and shell panes, and the
//! shell opened in an idle workspace. Job and check commands, agent launch
//! lines and hooks are POSIX shell and keep running in Git's `sh.exe`
//! ([`shelbi_core::platform::posix_shell`]).
//!
//! Unset is the default this setting predates: `$SHELBI_SHELL`, else
//! PowerShell 7 on `PATH`, else Windows PowerShell ([`windows_default`]). A
//! saved shell that is no longer installed (or an id this build doesn't know)
//! falls back to that default and says so ([`TerminalShell::notice`]): the
//! terminal prints the notice first, and Settings shows it under the setting.
//!
//! Elsewhere there is no setting: macOS and Linux keep the user's `$SHELL`.
//! Detection only stats files, so it is cheap enough to run per terminal.

use std::path::{Path, PathBuf};

/// The setting's label on both clients' Settings.
pub const SETTING_LABEL: &str = "Default shell";
/// The setting's hint text.
pub const SETTING_HINT: &str = "Used for new terminals Shelbi opens.";

/// Whether this platform has the setting (Windows only).
pub const fn offers_setting() -> bool {
    cfg!(windows)
}

/// A shell the setting can pick, in the order Settings lists them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShellKind {
    /// PowerShell 7 (`pwsh.exe`).
    Pwsh,
    /// Windows PowerShell 5.1 (`powershell.exe`), part of Windows.
    WindowsPowerShell,
    /// Git Bash: Git for Windows' `bash.exe`, as a login shell.
    GitBash,
    /// Command Prompt (`cmd.exe`).
    Cmd,
    /// The Windows Subsystem for Linux's default distribution (`wsl.exe`).
    Wsl,
}

impl ShellKind {
    pub const ALL: [ShellKind; 5] = [
        ShellKind::Pwsh,
        ShellKind::WindowsPowerShell,
        ShellKind::GitBash,
        ShellKind::Cmd,
        ShellKind::Wsl,
    ];

    /// What `shell:` saves.
    pub fn id(self) -> &'static str {
        match self {
            ShellKind::Pwsh => "pwsh",
            ShellKind::WindowsPowerShell => "powershell",
            ShellKind::GitBash => "git-bash",
            ShellKind::Cmd => "cmd",
            ShellKind::Wsl => "wsl",
        }
    }

    /// The kind a saved `shell:` names, if any (case and spaces ignored).
    pub fn from_id(id: &str) -> Option<ShellKind> {
        let id = id.trim();
        ShellKind::ALL.into_iter().find(|k| k.id().eq_ignore_ascii_case(id))
    }

    /// Its name in Settings.
    pub fn label(self) -> &'static str {
        match self {
            ShellKind::Pwsh => "PowerShell 7 (pwsh)",
            ShellKind::WindowsPowerShell => "Windows PowerShell 5.1",
            ShellKind::GitBash => "Git Bash",
            ShellKind::Cmd => "Command Prompt (cmd)",
            ShellKind::Wsl => "WSL",
        }
    }

    /// What follows the program in its argv: Git Bash runs as an interactive
    /// login shell, as Git's own Git Bash shortcut does; the others need
    /// nothing.
    fn args(self) -> &'static [&'static str] {
        match self {
            ShellKind::GitBash => &["--login", "-i"],
            _ => &[],
        }
    }
}

/// An installed shell: its kind and the program that runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledShell {
    pub kind: ShellKind,
    pub path: PathBuf,
}

/// Where shells are looked for. [`ShellPlaces::from_env`] reads this
/// machine's; tests build their own.
#[derive(Debug, Clone, Default)]
pub struct ShellPlaces {
    /// `PATH`'s directories.
    pub path_dirs: Vec<PathBuf>,
    /// `%SystemRoot%` (`C:\Windows`).
    pub system_root: Option<PathBuf>,
    /// `%ProgramFiles%`, `%ProgramW6432%` and `%LOCALAPPDATA%\Programs`, where
    /// installers put PowerShell 7 and Git when they're not on `PATH`.
    pub program_dirs: Vec<PathBuf>,
    /// `%ComSpec%` (`C:\Windows\System32\cmd.exe`).
    pub comspec: Option<PathBuf>,
}

impl ShellPlaces {
    /// This process's: its `PATH` and the Windows folder variables.
    pub fn from_env() -> ShellPlaces {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let path_dirs = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).filter(|d| !d.as_os_str().is_empty()).collect())
            .unwrap_or_default();
        let mut program_dirs: Vec<PathBuf> = Vec::new();
        for dir in [var("ProgramFiles"), var("ProgramW6432"), var("LOCALAPPDATA").map(|d| d.join("Programs"))]
            .into_iter()
            .flatten()
        {
            if !program_dirs.contains(&dir) {
                program_dirs.push(dir);
            }
        }
        ShellPlaces {
            path_dirs,
            system_root: var("SystemRoot").or_else(|| var("windir")),
            program_dirs,
            comspec: var("ComSpec"),
        }
    }
}

/// Whether something runnable is at `path`. A Store app's execution alias
/// (`WindowsApps\pwsh.exe`) is a reparse point that won't open as a file, so
/// anything there that isn't a folder counts.
fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir())
}

fn on_path(program: &str, places: &ShellPlaces) -> Option<PathBuf> {
    places.path_dirs.iter().map(|d| d.join(program)).find(|p| present(p))
}

/// Git for Windows' `bash.exe`, from the `git.exe` on `PATH` (in `<root>\cmd`,
/// `<root>\bin` or `<root>\mingw64\bin`), else a standard install folder. Never
/// `System32\bash.exe`, which is WSL's.
fn git_bash(places: &ShellPlaces) -> Option<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in &places.path_dirs {
        if !present(&dir.join("git.exe")) {
            continue;
        }
        let named = |d: &Path, n: &str| d.file_name().and_then(|f| f.to_str()).is_some_and(|f| f.eq_ignore_ascii_case(n));
        let root = if named(dir, "cmd") || (named(dir, "bin") && !dir.parent().is_some_and(|p| named(p, "mingw64"))) {
            dir.parent()
        } else {
            dir.parent().and_then(Path::parent)
        };
        roots.extend(root.map(Path::to_path_buf));
    }
    roots.extend(places.program_dirs.iter().map(|d| d.join("Git")));
    roots
        .iter()
        .flat_map(|root| [root.join("bin").join("bash.exe"), root.join("usr").join("bin").join("bash.exe")])
        .find(|p| present(p))
}

fn system32(places: &ShellPlaces, rest: &[&str]) -> Option<PathBuf> {
    let mut path = places.system_root.as_ref()?.join("System32");
    for part in rest {
        path.push(part);
    }
    present(&path).then_some(path)
}

/// Where `kind` is installed, if it is.
pub fn find(kind: ShellKind, places: &ShellPlaces) -> Option<PathBuf> {
    match kind {
        ShellKind::Pwsh => on_path("pwsh.exe", places).or_else(|| {
            places
                .program_dirs
                .iter()
                .map(|d| d.join("PowerShell").join("7").join("pwsh.exe"))
                .find(|p| present(p))
        }),
        ShellKind::WindowsPowerShell => system32(places, &["WindowsPowerShell", "v1.0", "powershell.exe"]),
        ShellKind::GitBash => git_bash(places),
        ShellKind::Cmd => places
            .comspec
            .clone()
            .filter(|p| present(p))
            .or_else(|| system32(places, &["cmd.exe"])),
        ShellKind::Wsl => system32(places, &["wsl.exe"]),
    }
}

/// The shells installed under `places`, in [`ShellKind::ALL`]'s order.
pub fn detect_in(places: &ShellPlaces) -> Vec<InstalledShell> {
    ShellKind::ALL
        .into_iter()
        .filter_map(|kind| find(kind, places).map(|path| InstalledShell { kind, path }))
        .collect()
}

/// The shells installed on this machine: none off Windows, where there is no
/// setting.
pub fn installed_shells() -> Vec<InstalledShell> {
    if offers_setting() {
        detect_in(&ShellPlaces::from_env())
    } else {
        Vec::new()
    }
}

/// The Windows default, what an unset setting runs: `$SHELBI_SHELL` when set,
/// else PowerShell 7 on `PATH`, else `powershell.exe`.
pub fn windows_default(shelbi_shell: Option<PathBuf>, places: &ShellPlaces) -> PathBuf {
    shelbi_shell
        .filter(|s| !s.as_os_str().is_empty())
        .or_else(|| on_path("pwsh.exe", places))
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

/// A Windows program's file name (`pwsh.exe`), split on `\` and `/` on every
/// platform: off Windows, [`Path::file_name`] takes a whole `C:\…` path as one
/// name.
pub fn program_name(program: &Path) -> String {
    let path = program.to_string_lossy();
    path.rsplit(['\\', '/']).next().unwrap_or_default().to_string()
}

/// [`program_name`] in lower case, without its extension (`pwsh`).
fn program_stem(program: &Path) -> String {
    let name = program_name(program).to_lowercase();
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_string(),
        _ => name,
    }
}

/// The kind a default program is, by its name. Git Bash and WSL have none:
/// `bash.exe` alone could be either's.
pub fn kind_of_program(program: &Path) -> Option<ShellKind> {
    match program_stem(program).as_str() {
        "pwsh" => Some(ShellKind::Pwsh),
        "powershell" => Some(ShellKind::WindowsPowerShell),
        "cmd" => Some(ShellKind::Cmd),
        _ => None,
    }
}

/// The name a default program goes by in a notice: its kind's label when it
/// is one, else its file name.
fn program_label(program: &Path) -> String {
    kind_of_program(program).map_or_else(|| program_name(program), |kind| kind.label().to_string())
}

/// What the setting comes to, given what's installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// Unset: the default.
    Default,
    /// The saved shell, installed.
    Shell(InstalledShell),
    /// A saved shell that isn't installed (its label), or an id this build
    /// doesn't know (the id as written): the default runs instead.
    Missing(String),
}

/// What `shell:` (`setting`) comes to among `installed`.
pub fn chosen(setting: Option<&str>, installed: &[InstalledShell]) -> Chosen {
    let Some(id) = setting.map(str::trim).filter(|s| !s.is_empty()) else {
        return Chosen::Default;
    };
    match ShellKind::from_id(id) {
        Some(kind) => match installed.iter().find(|s| s.kind == kind) {
            Some(shell) => Chosen::Shell(shell.clone()),
            None => Chosen::Missing(kind.label().to_string()),
        },
        None => Chosen::Missing(id.to_string()),
    }
}

/// The notice for a saved shell that isn't installed (`missing`), with what
/// runs instead.
pub fn missing_notice(missing: &str, default: &Path) -> String {
    format!(
        "{missing} isn't installed, so Shelbi is using {} instead. Choose another in Shelbi's Tools settings.",
        program_label(default)
    )
}

/// What a new terminal runs on Windows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalShell {
    /// The program (`C:\Program Files\Git\bin\bash.exe`).
    pub program: PathBuf,
    /// What follows it (`--login -i`).
    pub args: Vec<String>,
    /// Why it isn't the saved shell, when the saved one is missing.
    pub notice: Option<String>,
}

impl TerminalShell {
    /// The terminal's whole command: the shell, printing [`Self::notice`]
    /// first when there is one. The fallback is PowerShell unless
    /// `$SHELBI_SHELL` says otherwise, so the notice is PowerShell's (or
    /// cmd's) to print; a shell Shelbi can't tell to print one starts
    /// without it, and Settings still shows it.
    pub fn argv(&self) -> Vec<String> {
        let mut argv = vec![self.program.to_string_lossy().into_owned()];
        match (&self.notice, kind_of_program(&self.program)) {
            (Some(notice), Some(ShellKind::Pwsh | ShellKind::WindowsPowerShell)) => {
                let quoted = notice.replace('\'', "''");
                argv.extend([
                    "-NoExit".to_string(),
                    "-Command".to_string(),
                    format!("Write-Host '{quoted}' -ForegroundColor Yellow"),
                ]);
            }
            (Some(notice), Some(ShellKind::Cmd)) => {
                // `echo` takes the rest of the line verbatim; the notice has no
                // characters cmd treats specially but these.
                let plain: String = notice.chars().filter(|c| !"&|<>^%\"".contains(*c)).collect();
                argv.extend(["/K".to_string(), format!("echo {plain}")]);
            }
            _ => argv.extend(self.args.iter().cloned()),
        }
        argv
    }
}

/// What a new terminal runs on Windows, from the setting, what's installed
/// and the default ([`windows_default`]).
pub fn terminal_shell_from(setting: Option<&str>, installed: &[InstalledShell], default: PathBuf) -> TerminalShell {
    match chosen(setting, installed) {
        Chosen::Shell(shell) => TerminalShell {
            args: shell.kind.args().iter().map(|a| a.to_string()).collect(),
            program: shell.path,
            notice: None,
        },
        Chosen::Default => TerminalShell { program: default, args: Vec::new(), notice: None },
        Chosen::Missing(missing) => TerminalShell {
            notice: Some(missing_notice(&missing, &default)),
            program: default,
            args: Vec::new(),
        },
    }
}

/// What a new terminal runs on this Windows machine: the `shell:` setting in
/// `~/.shelbi/config.yaml` (an unreadable file reads as unset), among the
/// shells installed. Blocking (one config read and a few file stats).
pub fn terminal_shell() -> TerminalShell {
    let places = ShellPlaces::from_env();
    let setting = crate::load_user_config().ok().and_then(|c| c.shell);
    let installed = match setting {
        Some(_) => detect_in(&places),
        None => Vec::new(),
    };
    let default = windows_default(std::env::var_os("SHELBI_SHELL").map(PathBuf::from), &places);
    terminal_shell_from(setting.as_deref(), &installed, default)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under the temp dir, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn tempdir() -> TempDir {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("shelbi-shells-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"").unwrap();
    }

    /// A machine with PowerShell 7 and Git installed, Windows' own shells,
    /// and no WSL.
    fn machine() -> (TempDir, ShellPlaces) {
        let root = tempdir();
        let r = root.path();
        let windows = r.join("Windows");
        touch(&windows.join("System32/WindowsPowerShell/v1.0/powershell.exe"));
        touch(&windows.join("System32/cmd.exe"));
        touch(&r.join("Program Files/PowerShell/7/pwsh.exe"));
        touch(&r.join("Program Files/Git/cmd/git.exe"));
        touch(&r.join("Program Files/Git/bin/bash.exe"));
        let places = ShellPlaces {
            path_dirs: vec![r.join("Program Files/PowerShell/7"), r.join("Program Files/Git/cmd"), windows.join("System32")],
            system_root: Some(windows),
            program_dirs: vec![],
            comspec: None,
        };
        (root, places)
    }

    #[test]
    fn only_installed_shells_are_listed() {
        let (root, places) = machine();
        let found = detect_in(&places);
        let kinds: Vec<ShellKind> = found.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [ShellKind::Pwsh, ShellKind::WindowsPowerShell, ShellKind::GitBash, ShellKind::Cmd]);
        assert_eq!(found[2].path, root.path().join("Program Files/Git/bin/bash.exe"));

        touch(&root.path().join("Windows/System32/wsl.exe"));
        assert_eq!(detect_in(&places).last().map(|s| s.kind), Some(ShellKind::Wsl));
    }

    #[test]
    fn shells_off_path_are_found_where_installers_put_them() {
        let (root, mut places) = machine();
        places.path_dirs.clear();
        places.program_dirs = vec![root.path().join("Program Files")];
        let kinds: Vec<ShellKind> = detect_in(&places).iter().map(|s| s.kind).collect();
        assert!(kinds.contains(&ShellKind::Pwsh) && kinds.contains(&ShellKind::GitBash), "{kinds:?}");
    }

    #[test]
    fn wsls_bash_in_system32_is_not_git_bash() {
        let root = tempdir();
        let windows = root.path().join("Windows");
        touch(&windows.join("System32/bash.exe"));
        let places = ShellPlaces { path_dirs: vec![windows.join("System32")], system_root: Some(windows), ..Default::default() };
        assert_eq!(find(ShellKind::GitBash, &places), None);
    }

    #[test]
    fn git_bash_is_found_from_a_mingw64_git() {
        let root = tempdir();
        let git = root.path().join("Git");
        touch(&git.join("mingw64/bin/git.exe"));
        touch(&git.join("usr/bin/bash.exe"));
        let places = ShellPlaces { path_dirs: vec![git.join("mingw64/bin")], ..Default::default() };
        assert_eq!(find(ShellKind::GitBash, &places), Some(git.join("usr/bin/bash.exe")));
    }

    #[test]
    fn ids_round_trip_and_unknown_ones_name_nothing() {
        for kind in ShellKind::ALL {
            assert_eq!(ShellKind::from_id(kind.id()), Some(kind));
        }
        assert_eq!(ShellKind::from_id(" Git-Bash "), Some(ShellKind::GitBash));
        assert_eq!(ShellKind::from_id("fish"), None);
    }

    #[test]
    fn the_chosen_shell_runs_and_git_bash_as_a_login_shell() {
        let (_root, places) = machine();
        let installed = detect_in(&places);
        let shell = terminal_shell_from(Some("git-bash"), &installed, PathBuf::from("pwsh.exe"));
        assert_eq!(shell.notice, None);
        assert!(shell.program.ends_with("bash.exe"));
        assert_eq!(&shell.argv()[1..], ["--login", "-i"]);
        let cmd = terminal_shell_from(Some("cmd"), &installed, PathBuf::from("pwsh.exe"));
        assert_eq!(cmd.argv().len(), 1);
    }

    #[test]
    fn a_windows_path_is_named_by_its_last_part_on_every_platform() {
        for (path, name) in [(r"C:\tools\nu.exe", "nu.exe"), ("C:/tools/nu.exe", "nu.exe"), ("nu.exe", "nu.exe")] {
            assert_eq!(program_name(Path::new(path)), name, "{path}");
        }
        assert_eq!(kind_of_program(Path::new(r"C:\Windows\System32\CMD.EXE")), Some(ShellKind::Cmd));
        assert_eq!(kind_of_program(Path::new(r"C:\pwsh\nu.exe")), None);
    }

    #[test]
    fn unset_runs_the_default() {
        let shell = terminal_shell_from(None, &[], PathBuf::from("pwsh.exe"));
        assert_eq!(shell, TerminalShell { program: "pwsh.exe".into(), args: vec![], notice: None });
        assert_eq!(chosen(Some("  "), &[]), Chosen::Default);
    }

    #[test]
    fn an_uninstalled_choice_falls_back_with_a_notice() {
        let (_root, places) = machine();
        let installed = detect_in(&places);
        let shell = terminal_shell_from(Some("wsl"), &installed, PathBuf::from(r"C:\pwsh\pwsh.exe"));
        assert_eq!(shell.program, PathBuf::from(r"C:\pwsh\pwsh.exe"));
        let notice = shell.notice.clone().unwrap();
        assert_eq!(
            notice,
            "WSL isn't installed, so Shelbi is using PowerShell 7 (pwsh) instead. Choose another in Shelbi's Tools settings."
        );
        // PowerShell prints it, then stays open.
        let argv = shell.argv();
        assert_eq!(argv[1..3], ["-NoExit", "-Command"]);
        assert!(argv[3].starts_with("Write-Host 'WSL isn''t installed"), "{}", argv[3]);

        let unknown = terminal_shell_from(Some("fish"), &installed, PathBuf::from("cmd.exe"));
        assert!(unknown.notice.as_deref().unwrap().starts_with("fish isn't installed"));
        assert_eq!(unknown.argv()[1], "/K");

        // A custom default it can't tell to print one just starts.
        let custom = terminal_shell_from(Some("wsl"), &installed, PathBuf::from("nu.exe"));
        assert_eq!(custom.argv(), ["nu.exe"]);
        assert!(custom.notice.unwrap().contains("using nu.exe instead"));
    }

    #[test]
    fn the_default_is_shelbi_shell_then_pwsh_then_windows_powershell() {
        let (_root, places) = machine();
        assert_eq!(windows_default(Some("nu.exe".into()), &places), PathBuf::from("nu.exe"));
        assert!(windows_default(None, &places).ends_with("pwsh.exe"));
        assert_eq!(windows_default(Some("".into()), &ShellPlaces::default()), PathBuf::from("powershell.exe"));
    }
}
