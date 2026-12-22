//! Offer to serve a web project's site on its review workspaces.
//!
//! A review workspace serves a branch only when the workflow that routes an
//! issue to it declares a `review:` recipe ([`ReviewServe`]). Writing that
//! recipe by hand is the step most projects skip, so when the orchestrator
//! sets up a review workspace it asks this module two things and offers the
//! answer to the user:
//!
//! - [`detect_website`]: how does the project serve its website? It reads the
//!   project's own run scripts and config (a `package.json` dev script, a
//!   `Procfile` `web:` line, a Rails, Django, Jekyll, Hugo or MkDocs layout)
//!   and turns each site it finds into a proposed recipe bound to the review
//!   slot's port (`$SLOT`). A proposal it can't complete lists what's
//!   [`missing`](ServeProposal::missing), so the orchestrator asks the user
//!   for that detail instead of guessing. No proposals means the project isn't
//!   a web project, and its review setup stays as it is.
//! - [`review_routes`]: which workflows route issues to a review workspace,
//!   and the recipe each already has. A recipe already there is the user's to
//!   keep.
//!
//! [`save_review_serve`] writes the confirmed recipe into those workflows
//! through [`WorkflowConfig`] (the Settings ▸ Workflows "Run the branch"
//! model, so comments and formatting survive), and leaves a workflow that
//! already declares a different recipe alone unless the caller says to
//! replace it. The recipe then runs through the normal review flow: the
//! Review agent is handed it with the slot's port substituted, and the
//! poller's `ready:` probe confirms the branch is serving.
//!
//! Detection is a proposal, never a decision: nothing here writes config
//! without the caller asking, and the orchestrator asks the user first.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;
use shelbi_core::pool::REVIEW_TAG;
use shelbi_core::ReviewServe;

use crate::workflow_config::{ConfigError, WorkflowConfig};

/// The readiness probe a proposal uses: any HTTP answer on the slot's port
/// (curl exits 0 on a 404 or a redirect too, so a site whose root isn't a
/// page still reads as up), and a refused connection keeps it waiting.
pub const READY_PROBE: &str = "curl -s -o /dev/null http://localhost:$SLOT";

/// The reviewable URL a proposal hands the human.
pub const REVIEW_URL: &str = "http://localhost:$SLOT";

/// Folders, relative to the repo root, that commonly hold a project's site,
/// checked after the root in this order. Every direct child of `apps/` is
/// checked after them.
const SITE_DIRS: &[&str] = &[
    "site",
    "web",
    "website",
    "www",
    "frontend",
    "client",
    "app",
    "docs",
    "apps/web",
    "apps/site",
    "apps/www",
    "apps/frontend",
    "apps/docs",
    "packages/web",
    "packages/site",
];

/// One way the project could serve its website on a review slot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ServeProposal {
    /// What serves it, for the user: `Next.js`, `Vite`, `Rails`, `Procfile`.
    pub kind: String,
    /// Where the proposal came from, so the user can check it:
    /// `site/package.json "dev": "next dev"`.
    pub source: String,
    /// The proposed recipe, its port written as `$SLOT`. `serve` is empty
    /// when no command could be found (then `missing` says so).
    pub recipe: ReviewServe,
    /// Details detection couldn't settle, in words the user can answer. Empty
    /// when the proposal is complete and only needs the user's confirmation.
    pub missing: Vec<String>,
}

impl ServeProposal {
    /// Whether the proposal is complete: nothing [`missing`](Self::missing).
    pub fn is_complete(&self) -> bool {
        self.missing.is_empty()
    }
}

/// A workflow that routes issues to a review workspace: one of its statuses
/// requires the `review` tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReviewRoute {
    pub workflow: String,
    /// The status that requires the `review` tag.
    pub status: String,
    /// The `review:` recipe the workflow already declares, if any.
    pub review: Option<ReviewServe>,
}

/// What [`save_review_serve`] did to one workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveOutcome {
    /// The recipe was written.
    Saved,
    /// The recipe replaced a different one the workflow had.
    Replaced,
    /// The workflow already declared exactly this recipe.
    Unchanged,
    /// The workflow declares a different recipe, kept because replacing
    /// wasn't asked for.
    Kept,
}

/// Errors from [`save_review_serve`].
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("the serve command is empty")]
    EmptyServe,
    #[error(
        "no workflow routes issues to a review workspace (no status requires the `review` tag); \
         name one with --workflow"
    )]
    NoReviewWorkflow,
    #[error(transparent)]
    Config(#[from] ConfigError),
}

/// Every site [`detect_website`] can find under `root`, the repo root, best
/// first: the root, then [`SITE_DIRS`], then each folder in `apps/`. One
/// proposal per folder. Empty when nothing there serves a website.
pub fn detect_website(root: &Path) -> Vec<ServeProposal> {
    let mut dirs: Vec<String> = vec![String::new()];
    dirs.extend(SITE_DIRS.iter().map(|d| d.to_string()));
    if let Ok(entries) = std::fs::read_dir(root.join("apps")) {
        let mut apps: Vec<String> = entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(|n| format!("apps/{n}")))
            .collect();
        apps.sort();
        dirs.extend(apps);
    }
    let mut seen = BTreeSet::new();
    dirs.into_iter()
        .filter(|d| seen.insert(d.clone()))
        .filter(|d| d.is_empty() || root.join(d).is_dir())
        .filter_map(|d| detect_in(root, &d))
        .collect()
}

/// The workflows in `config` that route issues to a review workspace, with
/// the recipe each declares.
pub fn review_routes(config: &WorkflowConfig) -> Vec<ReviewRoute> {
    config
        .workflows()
        .filter_map(|w| {
            let status = w
                .statuses
                .iter()
                .find(|s| s.tags.iter().any(|t| t == REVIEW_TAG))?;
            Some(ReviewRoute {
                workflow: w.name.clone(),
                status: status.id.clone(),
                review: w.review.clone(),
            })
        })
        .collect()
}

/// Write `recipe` as the `review:` block of `workflows` (or, when that's
/// empty, of every workflow that routes to a review workspace) in `project`.
/// A workflow that already declares a different recipe keeps it
/// ([`SaveOutcome::Kept`]) unless `replace` is set. Writes nothing when no
/// workflow changes. Returns each workflow's outcome, in the order given (or
/// the config's order).
pub fn save_review_serve(
    project: &str,
    recipe: &ReviewServe,
    workflows: &[String],
    replace: bool,
) -> Result<Vec<(String, SaveOutcome)>, SaveError> {
    let config = WorkflowConfig::load(project)?;
    let plan = plan_review_serve(&config, recipe, workflows, replace)?;
    if let Some(edited) = plan.edited {
        edited.save()?;
    }
    Ok(plan.outcomes)
}

/// [`save_review_serve`]'s decision, before anything is written.
#[derive(Debug, Clone)]
pub struct ServePlan {
    /// Each workflow's outcome.
    pub outcomes: Vec<(String, SaveOutcome)>,
    /// The edited config to save, or `None` when no workflow changes.
    pub edited: Option<WorkflowConfig>,
}

/// [`save_review_serve`]'s decision, without the write.
pub fn plan_review_serve(
    config: &WorkflowConfig,
    recipe: &ReviewServe,
    workflows: &[String],
    replace: bool,
) -> Result<ServePlan, SaveError> {
    if recipe.serve.trim().is_empty() {
        return Err(SaveError::EmptyServe);
    }
    let recipe = tidy(recipe);
    let targets: Vec<String> = if workflows.is_empty() {
        let routed: Vec<String> = review_routes(config).into_iter().map(|r| r.workflow).collect();
        if routed.is_empty() {
            return Err(SaveError::NoReviewWorkflow);
        }
        routed
    } else {
        for name in workflows {
            if config.workflow(name).is_none() {
                return Err(ConfigError::UnknownWorkflow(name.clone()).into());
            }
        }
        workflows.to_vec()
    };

    let mut edited: Option<WorkflowConfig> = None;
    let mut outcomes = Vec::new();
    for name in targets {
        let current = config.workflow(&name).and_then(|w| w.review.clone());
        let outcome = match current {
            Some(ref c) if *c == recipe => SaveOutcome::Unchanged,
            Some(_) if !replace => SaveOutcome::Kept,
            Some(_) => SaveOutcome::Replaced,
            None => SaveOutcome::Saved,
        };
        if matches!(outcome, SaveOutcome::Saved | SaveOutcome::Replaced) {
            let base = edited.as_ref().unwrap_or(config);
            edited = Some(base.set_review(&name, Some(recipe.clone()))?);
        }
        outcomes.push((name, outcome));
    }
    Ok(ServePlan { outcomes, edited })
}

/// `recipe` with blank optional fields dropped and every field trimmed, so a
/// `--setup ""` reads as no setup and a saved recipe compares equal to the
/// one read back.
fn tidy(recipe: &ReviewServe) -> ReviewServe {
    let opt = |s: &Option<String>| {
        s.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    ReviewServe {
        workdir: opt(&recipe.workdir)
            .map(|w| w.trim_matches('/').to_string())
            .filter(|w| !w.is_empty() && w != "."),
        setup: opt(&recipe.setup),
        serve: recipe.serve.trim().to_string(),
        ready: opt(&recipe.ready),
        url: opt(&recipe.url),
    }
}

// ---------------------------------------------------------------------------
// Detection

/// The first thing in `rel` (relative to `root`, `""` for the root) that
/// serves a website, as a proposal.
fn detect_in(root: &Path, rel: &str) -> Option<ServeProposal> {
    let dir = root.join(rel);
    detect_node(root, rel)
        .or_else(|| detect_procfile(&dir, rel))
        .or_else(|| detect_rails(&dir, rel))
        .or_else(|| detect_django(&dir, rel))
        .or_else(|| detect_jekyll(&dir, rel))
        .or_else(|| detect_hugo(&dir, rel))
        .or_else(|| detect_mkdocs(&dir, rel))
        .or_else(|| detect_static(&dir, rel))
}

fn workdir(rel: &str) -> Option<String> {
    (!rel.is_empty()).then(|| rel.to_string())
}

/// `file` shown relative to the repo root.
fn shown(rel: &str, file: &str) -> String {
    if rel.is_empty() {
        file.to_string()
    } else {
        format!("{rel}/{file}")
    }
}

fn proposal(kind: &str, source: String, rel: &str, setup: Option<String>, serve: String) -> ServeProposal {
    ServeProposal {
        kind: kind.to_string(),
        source,
        recipe: ReviewServe {
            workdir: workdir(rel),
            setup,
            serve,
            ready: Some(READY_PROBE.to_string()),
            url: Some(REVIEW_URL.to_string()),
        },
        missing: Vec::new(),
    }
}

/// How a dev server is told which port to listen on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PortStyle {
    /// A flag followed by the port: `-p $SLOT`, `--port $SLOT`.
    Flag(&'static str),
    /// A flag joined to the port: `--port=$SLOT`.
    FlagEq(&'static str),
    /// The `PORT` environment variable (plus `BROWSER=none`, so a Create
    /// React App server doesn't open a browser on the review machine).
    Env,
    /// Not known: proposed as `PORT`, with the question left to the user.
    Unknown,
}

#[derive(Debug, Clone, Copy)]
struct Framework {
    name: &'static str,
    port: PortStyle,
}

const NEXT: Framework = Framework { name: "Next.js", port: PortStyle::Flag("-p") };
const NUXT: Framework = Framework { name: "Nuxt", port: PortStyle::Flag("--port") };
const ASTRO: Framework = Framework { name: "Astro", port: PortStyle::Flag("--port") };
const SVELTEKIT: Framework = Framework { name: "SvelteKit", port: PortStyle::Flag("--port") };
const REMIX: Framework = Framework { name: "Remix", port: PortStyle::Flag("--port") };
const VITE: Framework = Framework { name: "Vite", port: PortStyle::Flag("--port") };
const GATSBY: Framework = Framework { name: "Gatsby", port: PortStyle::Flag("-p") };
const CRA: Framework = Framework { name: "Create React App", port: PortStyle::Env };
const ANGULAR: Framework = Framework { name: "Angular", port: PortStyle::Flag("--port") };
const DOCUSAURUS: Framework = Framework { name: "Docusaurus", port: PortStyle::Flag("--port") };
const VITEPRESS: Framework = Framework { name: "VitePress", port: PortStyle::Flag("--port") };
const ELEVENTY: Framework = Framework { name: "Eleventy", port: PortStyle::FlagEq("--port=") };
const PARCEL: Framework = Framework { name: "Parcel", port: PortStyle::Flag("--port") };
const WEBPACK: Framework = Framework { name: "webpack dev server", port: PortStyle::Flag("--port") };
const NODE_SERVER: Framework = Framework { name: "Node server", port: PortStyle::Unknown };

/// The framework a script's command runs, from its words. `vite dev` with
/// SvelteKit installed reads as SvelteKit by the caller.
fn framework_of_command(cmd: &str) -> Option<Framework> {
    let words: Vec<&str> = cmd
        .split(|c: char| c.is_whitespace() || "&;|\"'".contains(c))
        .filter(|w| !w.is_empty())
        .map(|w| w.rsplit('/').next().unwrap_or(w))
        .collect();
    let has = |w: &str| words.contains(&w);
    if has("next") {
        Some(NEXT)
    } else if has("nuxt") || has("nuxi") {
        Some(NUXT)
    } else if has("astro") {
        Some(ASTRO)
    } else if has("svelte-kit") {
        Some(SVELTEKIT)
    } else if has("remix") {
        Some(REMIX)
    } else if has("gatsby") {
        Some(GATSBY)
    } else if has("react-scripts") {
        Some(CRA)
    } else if has("ng") {
        Some(ANGULAR)
    } else if has("docusaurus") {
        Some(DOCUSAURUS)
    } else if has("vitepress") {
        Some(VITEPRESS)
    } else if has("eleventy") || has("@11ty/eleventy") {
        Some(ELEVENTY)
    } else if has("parcel") {
        Some(PARCEL)
    } else if has("webpack-dev-server") || (has("webpack") && (has("serve") || has("server"))) {
        Some(WEBPACK)
    } else if has("vite") {
        Some(VITE)
    } else {
        None
    }
}

/// The framework a package depends on, when its scripts don't say.
fn framework_of_deps(deps: &BTreeSet<String>) -> Option<Framework> {
    let has = |d: &str| deps.contains(d);
    [
        ("next", NEXT),
        ("nuxt", NUXT),
        ("astro", ASTRO),
        ("@sveltejs/kit", SVELTEKIT),
        ("@remix-run/dev", REMIX),
        ("gatsby", GATSBY),
        ("react-scripts", CRA),
        ("@angular/cli", ANGULAR),
        ("@docusaurus/core", DOCUSAURUS),
        ("vitepress", VITEPRESS),
        ("@11ty/eleventy", ELEVENTY),
        ("parcel", PARCEL),
        ("webpack-dev-server", WEBPACK),
        ("vite", VITE),
    ]
    .into_iter()
    .find(|(d, _)| has(d))
    .map(|(_, f)| f)
}

/// Packages that make a `package.json` an HTTP server even without a known
/// front-end framework.
const NODE_SERVER_DEPS: &[&str] =
    &["express", "fastify", "koa", "hono", "@hono/node-server", "@hapi/hapi", "@nestjs/core"];

/// The scripts that start a dev server, in the order one is picked.
const DEV_SCRIPTS: &[&str] = &["dev", "develop", "start", "serve"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PackageManager {
    Npm,
    Pnpm,
    Yarn,
    Bun,
}

impl PackageManager {
    fn name(self) -> &'static str {
        match self {
            PackageManager::Npm => "npm",
            PackageManager::Pnpm => "pnpm",
            PackageManager::Yarn => "yarn",
            PackageManager::Bun => "bun",
        }
    }

    fn install(self) -> &'static str {
        match self {
            PackageManager::Npm => "npm install --no-audit --no-fund",
            PackageManager::Pnpm => "pnpm install",
            PackageManager::Yarn => "yarn install",
            PackageManager::Bun => "bun install",
        }
    }

    /// `run <script>` with `args` passed through to the script.
    fn run(self, script: &str, args: &str) -> String {
        let pm = self.name();
        match (self, args.is_empty()) {
            (_, true) => format!("{pm} run {script}"),
            (PackageManager::Npm, false) => format!("npm run {script} -- {args}"),
            (_, false) => format!("{pm} run {script} {args}"),
        }
    }
}

/// The package manager for the package in `rel`: its `packageManager` field,
/// else the lockfile in its folder or the nearest one above it (a workspace
/// root's), else npm.
fn package_manager(root: &Path, rel: &str, pkg: &serde_json::Value) -> PackageManager {
    if let Some(field) = pkg.get("packageManager").and_then(|v| v.as_str()) {
        for pm in [PackageManager::Pnpm, PackageManager::Yarn, PackageManager::Bun, PackageManager::Npm] {
            if field.starts_with(&format!("{}@", pm.name())) {
                return pm;
            }
        }
    }
    let mut dir = root.join(rel);
    loop {
        let found = [
            ("pnpm-lock.yaml", PackageManager::Pnpm),
            ("yarn.lock", PackageManager::Yarn),
            ("bun.lockb", PackageManager::Bun),
            ("bun.lock", PackageManager::Bun),
            ("package-lock.json", PackageManager::Npm),
        ]
        .into_iter()
        .find(|(f, _)| dir.join(f).is_file());
        if let Some((_, pm)) = found {
            return pm;
        }
        if dir == root || !dir.pop() || !dir.starts_with(root) {
            return PackageManager::Npm;
        }
    }
}

/// Whether a script's command already chooses its port.
fn pins_port(cmd: &str) -> bool {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    words.iter().any(|w| {
        *w == "-p" || *w == "--port" || w.starts_with("--port=") || w.starts_with("PORT=")
    })
}

fn detect_node(root: &Path, rel: &str) -> Option<ServeProposal> {
    let file = shown(rel, "package.json");
    let text = std::fs::read_to_string(root.join(rel).join("package.json")).ok()?;
    let pkg: serde_json::Value = serde_json::from_str(&text).ok()?;
    let scripts = pkg.get("scripts").and_then(|s| s.as_object());
    let script_cmd = |name: &str| scripts.and_then(|s| s.get(name)).and_then(|v| v.as_str());
    let mut deps = BTreeSet::new();
    for key in ["dependencies", "devDependencies"] {
        if let Some(obj) = pkg.get(key).and_then(|d| d.as_object()) {
            deps.extend(obj.keys().cloned());
        }
    }

    let script = DEV_SCRIPTS.iter().copied().find(|s| script_cmd(s).is_some());
    let cmd = script.and_then(script_cmd).unwrap_or("");
    let framework = framework_of_command(cmd)
        .map(|f| {
            // `vite dev` is how SvelteKit runs; say so when it's installed.
            if f.name == VITE.name && deps.contains("@sveltejs/kit") {
                SVELTEKIT
            } else {
                f
            }
        })
        .or_else(|| framework_of_deps(&deps))
        .or_else(|| {
            (script.is_some() && NODE_SERVER_DEPS.iter().any(|d| deps.contains(*d))).then_some(NODE_SERVER)
        })?;

    let pm = package_manager(root, rel, &pkg);
    let setup = Some(pm.install().to_string());
    let Some(script) = script else {
        let mut p = proposal(framework.name, format!("{file} (depends on {})", framework.name), rel, setup, String::new());
        p.missing.push(format!(
            "the command that starts the {} dev server: {file} has no `dev` or `start` script",
            framework.name
        ));
        return Some(p);
    };

    let serve = match framework.port {
        PortStyle::Flag(flag) => pm.run(script, &format!("{flag} $SLOT")),
        PortStyle::FlagEq(flag) => pm.run(script, &format!("{flag}$SLOT")),
        PortStyle::Env => format!("env PORT=$SLOT BROWSER=none {}", pm.run(script, "")),
        PortStyle::Unknown => format!("env PORT=$SLOT {}", pm.run(script, "")),
    };
    let mut p = proposal(framework.name, format!("{file} \"{script}\": \"{cmd}\""), rel, setup, serve);
    if pins_port(cmd) {
        p.missing.push(format!(
            "how to run it on the review slot's port: the `{script}` script sets its own port \
             (`{cmd}`)"
        ));
    } else if framework.port == PortStyle::Unknown {
        p.missing.push(format!(
            "whether the server listens on the `PORT` environment variable (the `{script}` script \
             is `{cmd}`); if not, how to give it the review slot's port"
        ));
    }
    Some(p)
}

/// Quote `s` for a POSIX shell. `$` is always quoted, so a `$SLOT` in a
/// printed command reaches Shelbi as written rather than expanding.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c))
    {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn detect_procfile(dir: &Path, rel: &str) -> Option<ServeProposal> {
    let text = std::fs::read_to_string(dir.join("Procfile")).ok()?;
    let cmd = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("web:"))
        .map(str::trim)
        .filter(|c| !c.is_empty())?;
    // `sh -c` keeps the line's own shell syntax intact behind Shelbi's
    // `shelbi __review-serve --` wrapper; a Procfile web process reads `PORT`.
    let serve = format!("env PORT=$SLOT sh -c {}", shell_quote(cmd));
    Some(proposal("Procfile", format!("{} web: {cmd}", shown(rel, "Procfile")), rel, None, serve))
}

fn gemfile_has(dir: &Path, gem: &str) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join("Gemfile")) else {
        return false;
    };
    text.lines().any(|l| {
        let l = l.trim();
        l.starts_with(&format!("gem \"{gem}\"")) || l.starts_with(&format!("gem '{gem}'"))
    })
}

fn detect_rails(dir: &Path, rel: &str) -> Option<ServeProposal> {
    if !(gemfile_has(dir, "rails") && dir.join("bin/rails").is_file()) {
        return None;
    }
    Some(proposal(
        "Rails",
        format!("{} and bin/rails", shown(rel, "Gemfile")),
        rel,
        Some("bundle install".into()),
        "bin/rails server -p $SLOT".into(),
    ))
}

/// The Python install command and run prefix for the project in `dir`.
fn python_env(dir: &Path) -> (Option<String>, &'static str) {
    if dir.join("uv.lock").is_file() {
        (Some("uv sync".into()), "uv run ")
    } else if dir.join("poetry.lock").is_file() {
        (Some("poetry install".into()), "poetry run ")
    } else if dir.join("requirements.txt").is_file() {
        (Some("pip install -r requirements.txt".into()), "")
    } else {
        (None, "")
    }
}

fn detect_django(dir: &Path, rel: &str) -> Option<ServeProposal> {
    let text = std::fs::read_to_string(dir.join("manage.py")).ok()?;
    if !text.contains("django") {
        return None;
    }
    let (setup, run) = python_env(dir);
    Some(proposal(
        "Django",
        shown(rel, "manage.py"),
        rel,
        setup,
        format!("{run}python3 manage.py runserver $SLOT"),
    ))
}

fn detect_jekyll(dir: &Path, rel: &str) -> Option<ServeProposal> {
    if !(dir.join("_config.yml").is_file() && gemfile_has(dir, "jekyll")) {
        return None;
    }
    Some(proposal(
        "Jekyll",
        format!("{} and Gemfile", shown(rel, "_config.yml")),
        rel,
        Some("bundle install".into()),
        "bundle exec jekyll serve --port $SLOT".into(),
    ))
}

fn detect_hugo(dir: &Path, rel: &str) -> Option<ServeProposal> {
    let config = ["hugo.toml", "hugo.yaml", "hugo.json"]
        .into_iter()
        .find(|f| dir.join(f).is_file())
        .or_else(|| {
            (dir.join("config.toml").is_file()
                && dir.join("content").is_dir()
                && (dir.join("layouts").is_dir() || dir.join("themes").is_dir()))
            .then_some("config.toml")
        })?;
    Some(proposal("Hugo", shown(rel, config), rel, None, "hugo server --port $SLOT".into()))
}

fn detect_mkdocs(dir: &Path, rel: &str) -> Option<ServeProposal> {
    if !dir.join("mkdocs.yml").is_file() {
        return None;
    }
    let (setup, run) = python_env(dir);
    Some(proposal(
        "MkDocs",
        shown(rel, "mkdocs.yml"),
        rel,
        setup,
        format!("{run}mkdocs serve -a localhost:$SLOT"),
    ))
}

fn detect_static(dir: &Path, rel: &str) -> Option<ServeProposal> {
    if !dir.join("index.html").is_file() {
        return None;
    }
    Some(proposal(
        "Static site",
        shown(rel, "index.html"),
        rel,
        None,
        "python3 -m http.server $SLOT".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(root: &Path, path: &str, text: &str) {
        let p = root.join(path);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }

    /// A fresh folder for one fixture, removed when dropped.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new() -> Scratch {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let n = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("shelbi-serve-detect-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn detect(files: &[(&str, &str)]) -> Vec<ServeProposal> {
        let dir = Scratch::new();
        for (path, text) in files {
            write(&dir.0, path, text);
        }
        detect_website(&dir.0)
    }

    fn only(files: &[(&str, &str)]) -> ServeProposal {
        let mut found = detect(files);
        assert_eq!(found.len(), 1, "{found:#?}");
        found.remove(0)
    }

    #[test]
    fn next_site_in_a_subfolder_proposes_a_complete_recipe() {
        // Shelbi's own layout: a Rust workspace with its site under `site/`.
        let p = only(&[
            ("Cargo.toml", "[workspace]\n"),
            ("site/package.json", r#"{"scripts":{"dev":"next dev","build":"next build"},"dependencies":{"next":"15"}}"#),
            ("site/package-lock.json", "{}"),
        ]);
        assert_eq!(p.kind, "Next.js");
        assert!(p.is_complete(), "{:?}", p.missing);
        assert_eq!(p.source, r#"site/package.json "dev": "next dev""#);
        assert_eq!(
            p.recipe,
            ReviewServe {
                workdir: Some("site".into()),
                setup: Some("npm install --no-audit --no-fund".into()),
                serve: "npm run dev -- -p $SLOT".into(),
                ready: Some(READY_PROBE.into()),
                url: Some(REVIEW_URL.into()),
            }
        );
    }

    #[test]
    fn the_package_manager_follows_the_lockfile_or_the_package_manager_field() {
        let p = only(&[
            ("package.json", r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"5"}}"#),
            ("pnpm-lock.yaml", ""),
        ]);
        assert_eq!(p.kind, "Vite");
        assert_eq!(p.recipe.workdir, None);
        assert_eq!(p.recipe.setup.as_deref(), Some("pnpm install"));
        assert_eq!(p.recipe.serve, "pnpm run dev --port $SLOT");

        // A workspace package uses the root's lockfile.
        let p = only(&[
            ("package.json", r#"{"private":true,"workspaces":["apps/*"]}"#),
            ("yarn.lock", ""),
            ("apps/shop/package.json", r#"{"scripts":{"dev":"astro dev"}}"#),
        ]);
        assert_eq!((p.kind.as_str(), p.recipe.workdir.as_deref()), ("Astro", Some("apps/shop")));
        assert_eq!(p.recipe.serve, "yarn run dev --port $SLOT");

        let p = only(&[(
            "package.json",
            r#"{"packageManager":"bun@1.1.0","scripts":{"dev":"next dev"}}"#,
        )]);
        assert_eq!(p.recipe.setup.as_deref(), Some("bun install"));
        assert_eq!(p.recipe.serve, "bun run dev -p $SLOT");
    }

    #[test]
    fn frameworks_get_their_own_port_flag() {
        let serve = |scripts: &str, deps: &str| {
            let json = format!(r#"{{"scripts":{{{scripts}}},"dependencies":{{{deps}}}}}"#);
            only(&[("package.json", &json)]).recipe.serve
        };
        assert_eq!(serve(r#""start":"react-scripts start""#, ""), "env PORT=$SLOT BROWSER=none npm run start");
        assert_eq!(serve(r#""develop":"gatsby develop""#, ""), "npm run develop -- -p $SLOT");
        assert_eq!(serve(r#""dev":"vite dev""#, r#""@sveltejs/kit":"2""#), "npm run dev -- --port $SLOT");
        assert_eq!(serve(r#""start":"eleventy --serve""#, ""), "npm run start -- --port=$SLOT");
        assert_eq!(serve(r#""start":"ng serve""#, ""), "npm run start -- --port $SLOT");
        // A command quoted inside a runner (Shelbi's own site) is still read.
        assert_eq!(
            serve(r#""dev":"concurrently \"contentlayer2 dev\" \"next dev {@}\" --""#, ""),
            "npm run dev -- -p $SLOT"
        );
        // A script the words don't place falls back to the dependencies.
        assert_eq!(serve(r#""dev":"run-p dev:*""#, r#""nuxt":"3""#), "npm run dev -- --port $SLOT");
    }

    #[test]
    fn an_unclear_command_says_what_is_missing() {
        // A plain Node server: is the port read from PORT?
        let p = only(&[(
            "package.json",
            r#"{"scripts":{"dev":"node server.js"},"dependencies":{"express":"4"}}"#,
        )]);
        assert_eq!(p.kind, "Node server");
        assert_eq!(p.recipe.serve, "env PORT=$SLOT npm run dev");
        assert!(p.missing[0].contains("PORT"), "{:?}", p.missing);

        // A script that pins its own port.
        let p = only(&[("package.json", r#"{"scripts":{"dev":"next dev -p 4000"}}"#)]);
        assert!(!p.is_complete());
        assert!(p.missing[0].contains("sets its own port"), "{:?}", p.missing);

        // A framework but no script to run it.
        let p = only(&[("package.json", r#"{"dependencies":{"next":"15"}}"#)]);
        assert_eq!(p.recipe.serve, "");
        assert!(p.missing[0].contains("no `dev` or `start` script"), "{:?}", p.missing);
    }

    #[test]
    fn a_project_without_a_website_proposes_nothing() {
        assert!(detect(&[]).is_empty());
        assert!(detect(&[("Cargo.toml", "[package]\nname = \"cli\"\n"), ("src/main.rs", "")]).is_empty());
        // A Node library: a dev script, but nothing that serves.
        assert!(detect(&[(
            "package.json",
            r#"{"scripts":{"dev":"tsc --watch","test":"vitest"},"devDependencies":{"typescript":"5"}}"#,
        )])
        .is_empty());
        // Markdown docs are not a site.
        assert!(detect(&[("docs/release.md", "# Release\n")]).is_empty());
        // Broken JSON is skipped, not an error.
        assert!(detect(&[("package.json", "{")]).is_empty());
    }

    #[test]
    fn other_stacks_are_detected_from_their_own_files() {
        let p = only(&[("Procfile", "release: rake db:migrate\nweb: bundle exec puma -p $PORT\n")]);
        assert_eq!(p.kind, "Procfile");
        assert_eq!(p.recipe.serve, "env PORT=$SLOT sh -c 'bundle exec puma -p $PORT'");

        let p = only(&[("Gemfile", "source 'x'\ngem \"rails\", \"~> 7.1\"\n"), ("bin/rails", "")]);
        assert_eq!((p.kind.as_str(), p.recipe.serve.as_str()), ("Rails", "bin/rails server -p $SLOT"));
        assert_eq!(p.recipe.setup.as_deref(), Some("bundle install"));

        let p = only(&[("manage.py", "import django\n"), ("uv.lock", "")]);
        assert_eq!(p.recipe.serve, "uv run python3 manage.py runserver $SLOT");
        assert_eq!(p.recipe.setup.as_deref(), Some("uv sync"));

        let p = only(&[("_config.yml", "title: x\n"), ("Gemfile", "gem 'jekyll'\n")]);
        assert_eq!(p.recipe.serve, "bundle exec jekyll serve --port $SLOT");

        let p = only(&[("docs/hugo.toml", "")]);
        assert_eq!((p.kind.as_str(), p.recipe.workdir.as_deref()), ("Hugo", Some("docs")));

        let p = only(&[("mkdocs.yml", "site_name: x\n")]);
        assert_eq!(p.recipe.serve, "mkdocs serve -a localhost:$SLOT");

        let p = only(&[("index.html", "<!doctype html>")]);
        assert_eq!(p.recipe.serve, "python3 -m http.server $SLOT");
    }

    #[test]
    fn several_sites_are_listed_root_first() {
        let found = detect(&[
            ("package.json", r#"{"scripts":{"dev":"next dev"}}"#),
            ("docs/package.json", r#"{"scripts":{"start":"docusaurus start"}}"#),
            ("apps/admin/package.json", r#"{"scripts":{"dev":"vite"}}"#),
        ]);
        let got: Vec<_> = found.iter().map(|p| (p.kind.as_str(), p.recipe.workdir.as_deref())).collect();
        assert_eq!(
            got,
            [("Next.js", None), ("Docusaurus", Some("docs")), ("Vite", Some("apps/admin"))]
        );
    }

    #[test]
    fn shell_quote_leaves_plain_words_alone() {
        assert_eq!(shell_quote("npm"), "npm");
        assert_eq!(shell_quote("site"), "site");
        assert_eq!(shell_quote("$SLOT"), "'$SLOT'");
        assert_eq!(shell_quote("npm run dev"), "'npm run dev'");
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
