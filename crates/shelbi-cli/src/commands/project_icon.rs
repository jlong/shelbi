//! `shelbi project icon`: the image the project's tab shows in the desktop
//! app. What may be one is [`shelbi_app::project_icon`]'s.
//!
//! - A path is taken from the project's folder first, then from the current
//!   directory, and saved relative to the project's folder.
//! - `set` says all there is about the icon: without `--dark` the one icon
//!   serves both modes, whatever was set before.
//! - `clear` saves `icon: none` rather than dropping the key, so the
//!   orchestrator doesn't look for an icon again.
//! - A save goes the way Settings' do: through the hub's daemon when it's
//!   running, and an open desktop window follows it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Result};
use clap::Subcommand;

use shelbi_app::project_icon::{self, IconProblem};
use shelbi_app::settings::store;
use shelbi_core::{IconSetting, ProjectIcon};
use shelbi_state::project_properties::Properties;
use shelbi_state::workflow_config::WorkflowConfig;

#[derive(Debug, Subcommand)]
pub enum IconCmd {
    /// Set the icon to an image in the project's folder.
    ///
    /// The file is checked first: it must be a PNG, SVG, JPEG or ICO of at
    /// most 5 MB and 4096 pixels a side, inside the project's folder. An
    /// image that isn't square is cropped to its center.
    Set {
        /// The image, from the project's folder or the current directory.
        path: PathBuf,
        /// A second image for dark mode. Without it, the one icon is used in
        /// both modes.
        #[arg(long, value_name = "PATH")]
        dark: Option<PathBuf>,
    },
    /// Remove the icon. The orchestrator won't look for another one.
    Clear,
}

pub fn run(project: &str, cmd: Option<IconCmd>) -> Result<()> {
    let said = match cmd {
        None => show(project)?,
        Some(IconCmd::Set { path, dark }) => set(project, &path, dark.as_deref(), &std::env::current_dir()?)?,
        Some(IconCmd::Clear) => clear(project)?,
    };
    print!("{said}");
    Ok(())
}

fn folder(project: &str) -> Result<PathBuf> {
    let project = shelbi_state::load_project(project)?;
    project_icon::folder(&project).map_err(|why| anyhow!("{why}"))
}

/// What the icon is, and what's wrong with it if something is.
fn show(project: &str) -> Result<String> {
    let loaded = shelbi_state::load_project(project)?;
    let icon = match &loaded.icon {
        None => {
            return Ok(format!(
                "`{project}` has no icon. Set one with `shelbi project icon set <path>`.\n"
            ))
        }
        Some(IconSetting::Removed) => {
            return Ok(format!(
                "`{project}` has no icon: it was removed, so don\u{2019}t look for another. Set one with \
                 `shelbi project icon set <path>`.\n"
            ))
        }
        Some(IconSetting::Icon(icon)) => icon,
    };
    let folder = project_icon::folder(&loaded);
    let line = |path: &str| match folder.clone().and_then(|folder| project_icon::check(&folder, path)) {
        Ok(format) => format!("{path} ({})", format.label()),
        Err(why) => format!("{path}: {why}"),
    };
    let mut out = String::new();
    writeln!(out, "Icon:       {}", line(&icon.light))?;
    match &icon.dark {
        Some(dark) => writeln!(out, "Dark icon:  {}", line(dark))?,
        None => writeln!(out, "Dark icon:  same as the icon")?,
    }
    Ok(out)
}

fn set(project: &str, light: &Path, dark: Option<&Path>, cwd: &Path) -> Result<String> {
    let folder = folder(project)?;
    let choose = |path: &Path| -> Result<String> {
        let chosen = match project_icon::choose(&folder, path) {
            Err(IconProblem::Missing | IconProblem::Outside) if path.is_relative() && cwd.join(path).exists() => {
                project_icon::choose(&folder, &cwd.join(path))
            }
            chosen => chosen,
        };
        chosen.map_err(|why| anyhow!("Can\u{2019}t use `{}` as the icon. {why}", path.display()))
    };
    let icon = ProjectIcon { light: choose(light)?, dark: dark.map(choose).transpose()? };
    save(project, IconSetting::Icon(icon))?;
    show(project)
}

fn clear(project: &str) -> Result<String> {
    save(project, IconSetting::Removed)?;
    Ok(format!("Removed the icon of `{project}`.\n"))
}

fn save(project: &str, icon: IconSetting) -> Result<()> {
    let store = store::Local::store(project);
    let config = WorkflowConfig::load(project)?;
    let properties = Properties { icon: Some(icon), ..config.properties().clone() };
    if properties == *config.properties() {
        return Ok(());
    }
    store::save_workflows(&*store, &config.set_properties(properties)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::test_support::ENV_LOCK;
    use shelbi_app::settings::agents::fixture::Home;

    const SVG: &str = "<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1 1'/>";

    /// Project `p` with its folder at `checkout`, holding `site/a.svg` and
    /// `site/b.svg`, beside `out.svg`.
    fn project(tag: &str) -> (Home, PathBuf) {
        let home = Home::new(tag, "p", ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner()));
        let folder = home.root.join("checkout");
        std::fs::create_dir_all(folder.join("site")).unwrap();
        for file in ["checkout/site/a.svg", "checkout/site/b.svg", "out.svg"] {
            std::fs::write(home.root.join(file), SVG).unwrap();
        }
        let text = std::fs::read_to_string(yaml()).unwrap();
        let text = text.replace("work_dir: /tmp\n", &format!("work_dir: '{}' # mine\n", folder.display()));
        std::fs::write(yaml(), text).unwrap();
        (home, folder)
    }

    fn yaml() -> PathBuf {
        shelbi_state::projects_dir().unwrap().join("p.yaml")
    }

    fn setting() -> Option<IconSetting> {
        shelbi_state::load_project("p").unwrap().icon
    }

    #[test]
    fn an_icon_is_set_shown_and_removed() {
        let (home, folder) = project("icon-set");
        assert!(show("p").unwrap().starts_with("`p` has no icon. Set one"));

        let elsewhere = home.root.clone();
        let said = set("p", Path::new("site/a.svg"), None, &elsewhere).unwrap();
        assert_eq!(said, "Icon:       site/a.svg (SVG)\nDark icon:  same as the icon\n");
        assert_eq!(setting(), Some(IconSetting::Icon(ProjectIcon::new("site/a.svg"))));
        let text = std::fs::read_to_string(yaml()).unwrap();
        assert!(text.contains("icon: site/a.svg\n") && text.contains("# mine"), "{text}");

        // From the current directory, where the project's folder has none.
        let site = folder.join("site");
        let said = set("p", Path::new("b.svg"), Some(Path::new("a.svg")), &site).unwrap();
        assert_eq!(said, "Icon:       site/b.svg (SVG)\nDark icon:  site/a.svg (SVG)\n");

        std::fs::remove_file(site.join("a.svg")).unwrap();
        assert!(show("p").unwrap().ends_with("site/a.svg: The file is missing.\n"));

        clear("p").unwrap();
        assert_eq!(setting(), Some(IconSetting::Removed));
        assert!(std::fs::read_to_string(yaml()).unwrap().contains("icon: none\n"));
        assert!(show("p").unwrap().contains("don\u{2019}t look for another"));
    }

    #[test]
    fn a_file_that_cant_be_one_is_refused_and_nothing_is_saved() {
        let (home, folder) = project("icon-refused");
        std::fs::write(folder.join("notes.png"), "hello").unwrap();
        for (path, why) in [
            ("../out.svg", "outside the project"),
            ("gone.svg", "missing"),
            ("notes.png", "isn\u{2019}t a PNG, SVG, JPEG or ICO image"),
        ] {
            let refused = set("p", Path::new(path), None, &folder).unwrap_err().to_string();
            assert!(refused.contains(why), "{path}: {refused}");
        }
        // Outside it from here too, and a bad dark one saves neither.
        assert!(set("p", Path::new("out.svg"), None, &home.root).is_err());
        assert!(set("p", Path::new("site/a.svg"), Some(Path::new("gone.svg")), &folder).is_err());
        assert_eq!(setting(), None);
    }
}
