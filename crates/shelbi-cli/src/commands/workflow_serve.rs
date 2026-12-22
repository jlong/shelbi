//! `shelbi workflow serve` — set up a web project's review workspaces to
//! serve the site.
//!
//! - `detect` reports how the project serves its website (proposed `review:`
//!   recipes, each with what's still missing) next to the workflows that route
//!   to a review workspace and the recipe each already has. It writes nothing.
//! - `set` saves a recipe the user confirmed into those workflows, keeping a
//!   different recipe a workflow already declares unless `--replace` is given.
//!
//! The orchestrator runs both while it sets up a review workspace, asking the
//! user to confirm in between (see `## Serving the website on review
//! workspaces` in the shipped orchestrator instructions). The detection and
//! the save live in [`shelbi_state::review_serve_setup`].

use std::path::PathBuf;

use anyhow::{anyhow, bail, Result};
use clap::Subcommand;
use serde::Serialize;
use shelbi_core::ReviewServe;
use shelbi_state::review_serve_setup::{
    detect_website, review_routes, save_review_serve, shell_quote, ReviewRoute, SaveOutcome,
    ServeProposal,
};
use shelbi_state::workflow_config::WorkflowConfig;

#[derive(Debug, Subcommand)]
pub enum ServeCmd {
    /// Propose how review workspaces could serve the project's website,
    /// from its own run scripts and config, beside the review server each
    /// workflow already declares. Writes nothing.
    Detect {
        /// The folder to look in. Defaults to the project's hub checkout.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Print JSON instead of text.
        #[arg(long)]
        json: bool,
    },
    /// Save a review server recipe (the workflow's `review:` block) so a
    /// loaded review serves the branch. Writes every workflow that routes to
    /// a review workspace unless `--workflow` names some. A workflow that
    /// already declares a different recipe keeps it unless `--replace`.
    Set {
        /// The command that starts the server, its port written as `$SLOT`
        /// (single-quote it so your shell leaves `$SLOT` alone).
        #[arg(long)]
        serve: String,
        /// A one-shot install or build that must succeed before serving.
        #[arg(long)]
        setup: Option<String>,
        /// A command polled until it exits 0 once the server is up.
        #[arg(long)]
        ready: Option<String>,
        /// The address the reviewer opens.
        #[arg(long)]
        url: Option<String>,
        /// The folder to run in, relative to the repo root.
        #[arg(long)]
        workdir: Option<String>,
        /// A workflow to write (repeatable). Defaults to every workflow that
        /// routes to a review workspace.
        #[arg(long = "workflow")]
        workflows: Vec<String>,
        /// Replace a different recipe a workflow already declares.
        #[arg(long)]
        replace: bool,
    },
}

pub fn run(project: &str, cmd: ServeCmd) -> Result<()> {
    match cmd {
        ServeCmd::Detect { dir, json } => detect(project, dir, json),
        ServeCmd::Set { serve, setup, ready, url, workdir, workflows, replace } => {
            let recipe = ReviewServe { workdir, setup, serve, ready, url };
            set(project, &recipe, &workflows, replace)
        }
    }
}

/// A review workspace and the port it serves on.
#[derive(Debug, Serialize)]
struct ReviewSlot {
    name: String,
    slot: Option<u32>,
}

#[derive(Debug, Serialize)]
struct Detection {
    dir: PathBuf,
    review_workspaces: Vec<ReviewSlot>,
    workflows: Vec<ReviewRoute>,
    proposals: Vec<ServeProposal>,
}

fn detect(project: &str, dir: Option<PathBuf>, json: bool) -> Result<()> {
    let loaded = shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
    let dir = match dir {
        Some(d) => d,
        None => shelbi_state::git_host::hub_checkout(&loaded).ok_or_else(|| {
            anyhow!("project `{project}` has no local machine to read; pass --dir <repo>")
        })?,
    };
    if !dir.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    let review_workspaces = loaded
        .workspaces
        .iter()
        .filter(|w| loaded.effective_tags(w).contains(shelbi_core::pool::REVIEW_TAG))
        .map(|w| ReviewSlot { name: w.name.clone(), slot: w.slot })
        .collect();
    let config = WorkflowConfig::load(project).map_err(|e| anyhow!(e))?;
    let detection = Detection {
        proposals: detect_website(&dir),
        workflows: review_routes(&config),
        review_workspaces,
        dir,
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&detection)?);
    } else {
        print!("{}", render_detection(&detection));
    }
    Ok(())
}

/// `detect`'s text report.
fn render_detection(d: &Detection) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();

    if d.review_workspaces.is_empty() {
        s.push_str("Review workspaces: none yet (add one with `shelbi workspace add <name> --tag review`)\n");
    } else {
        let slots: Vec<String> = d
            .review_workspaces
            .iter()
            .map(|w| match w.slot {
                Some(port) => format!("{} (port {port})", w.name),
                None => format!("{} (no port: give it a `slot:`)", w.name),
            })
            .collect();
        let _ = writeln!(s, "Review workspaces: {}", slots.join(", "));
    }

    if d.workflows.is_empty() {
        s.push_str("Workflows routed to a review workspace: none (no status requires the `review` tag)\n");
    } else {
        s.push_str("Workflows routed to a review workspace:\n");
        for r in &d.workflows {
            let now = match &r.review {
                None => "no review server yet".to_string(),
                Some(rv) if d.proposals.iter().any(|p| p.recipe == *rv) => {
                    format!("already serves `{}`{}", rv.serve, in_dir(rv))
                }
                Some(rv) => format!(
                    "has its own review server: `{}`{} (keep it unless the user agrees to replace it)",
                    rv.serve,
                    in_dir(rv)
                ),
            };
            let _ = writeln!(s, "  {} (status `{}`): {now}", r.workflow, r.status);
        }
    }
    s.push('\n');

    if d.proposals.is_empty() {
        let _ = writeln!(
            s,
            "No website found in {}: keep the normal review setup (the review shows the diff, \
             nothing is served).",
            d.dir.display()
        );
        return s;
    }
    let many = d.proposals.len() > 1;
    for (i, p) in d.proposals.iter().enumerate() {
        let n = if many { format!("{}. ", i + 1) } else { String::new() };
        let _ = writeln!(s, "{n}Website: {}, from {}", p.kind, p.source);
        let r = &p.recipe;
        let field = |s: &mut String, name: &str, v: Option<&str>| {
            if let Some(v) = v {
                let _ = writeln!(s, "   {name:<8} {v}");
            }
        };
        field(&mut s, "workdir", r.workdir.as_deref());
        field(&mut s, "setup", r.setup.as_deref());
        field(&mut s, "serve", Some(if r.serve.is_empty() { "(unknown)" } else { &r.serve }));
        field(&mut s, "ready", r.ready.as_deref());
        field(&mut s, "url", r.url.as_deref());
        for m in &p.missing {
            field(&mut s, "missing", Some(m));
        }
        if p.is_complete() {
            field(&mut s, "save", Some(&set_command(r)));
        } else {
            field(&mut s, "save", Some("ask the user for what's missing first, then run `shelbi workflow serve set`"));
        }
    }
    s
}

fn in_dir(r: &ReviewServe) -> String {
    r.workdir.as_deref().map(|w| format!(" in {w}/")).unwrap_or_default()
}

/// The `shelbi workflow serve set` command line that saves `r`.
fn set_command(r: &ReviewServe) -> String {
    let mut cmd = String::from("shelbi workflow serve set");
    let mut arg = |flag: &str, v: Option<&str>| {
        if let Some(v) = v {
            cmd.push_str(&format!(" --{flag} {}", shell_quote(v)));
        }
    };
    arg("workdir", r.workdir.as_deref());
    arg("setup", r.setup.as_deref());
    arg("serve", Some(&r.serve));
    arg("ready", r.ready.as_deref());
    arg("url", r.url.as_deref());
    cmd
}

fn set(project: &str, recipe: &ReviewServe, workflows: &[String], replace: bool) -> Result<()> {
    shelbi_state::load_project(project).map_err(|e| anyhow!(e))?;
    if !mentions_port(&recipe.serve) {
        eprintln!(
            "warning: the serve command doesn't mention $SLOT or $PORT, so it may not listen on \
             the review workspace's port"
        );
    }
    let outcomes = save_review_serve(project, recipe, workflows, replace).map_err(|e| anyhow!(e))?;
    for (workflow, outcome) in &outcomes {
        println!("{}", outcome_line(workflow, *outcome));
    }
    if outcomes.iter().any(|(_, o)| matches!(o, SaveOutcome::Saved | SaveOutcome::Replaced)) {
        println!("A review loaded from now on serves the task's branch.");
    }
    Ok(())
}

fn mentions_port(serve: &str) -> bool {
    ["$SLOT", "${SLOT}", "$PORT", "${PORT}"].iter().any(|p| serve.contains(p))
}

fn outcome_line(workflow: &str, outcome: SaveOutcome) -> String {
    match outcome {
        SaveOutcome::Saved => format!("{workflow}: saved"),
        SaveOutcome::Replaced => format!("{workflow}: replaced its review server"),
        SaveOutcome::Unchanged => format!("{workflow}: already serves this"),
        SaveOutcome::Kept => format!(
            "{workflow}: kept its own review server (pass --replace to overwrite it)"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn next_site() -> ServeProposal {
        ServeProposal {
            kind: "Next.js".into(),
            source: r#"site/package.json "dev": "next dev""#.into(),
            recipe: ReviewServe {
                workdir: Some("site".into()),
                setup: Some("npm install --no-audit --no-fund".into()),
                serve: "npm run dev -- -p $SLOT".into(),
                ready: Some("curl -s -o /dev/null http://localhost:$SLOT".into()),
                url: Some("http://localhost:$SLOT".into()),
            },
            missing: vec![],
        }
    }

    fn detection(workflows: Vec<ReviewRoute>, proposals: Vec<ServeProposal>) -> Detection {
        Detection {
            dir: PathBuf::from("/repo"),
            review_workspaces: vec![ReviewSlot { name: "review".into(), slot: Some(4310) }],
            workflows,
            proposals,
        }
    }

    fn route(review: Option<ReviewServe>) -> ReviewRoute {
        ReviewRoute { workflow: "task".into(), status: "review".into(), review }
    }

    #[test]
    fn a_complete_proposal_prints_the_command_that_saves_it() {
        let out = render_detection(&detection(vec![route(None)], vec![next_site()]));
        assert_eq!(
            out,
            "Review workspaces: review (port 4310)\n\
             Workflows routed to a review workspace:\n  \
             task (status `review`): no review server yet\n\
             \n\
             Website: Next.js, from site/package.json \"dev\": \"next dev\"\n   \
             workdir  site\n   \
             setup    npm install --no-audit --no-fund\n   \
             serve    npm run dev -- -p $SLOT\n   \
             ready    curl -s -o /dev/null http://localhost:$SLOT\n   \
             url      http://localhost:$SLOT\n   \
             save     shelbi workflow serve set --workdir site --setup 'npm install --no-audit --no-fund' \
             --serve 'npm run dev -- -p $SLOT' --ready 'curl -s -o /dev/null http://localhost:$SLOT' \
             --url 'http://localhost:$SLOT'\n"
        );
    }

    #[test]
    fn an_existing_recipe_and_a_gap_are_called_out() {
        let custom = ReviewServe { serve: "make serve".into(), ..next_site().recipe };
        let mut unclear = next_site();
        unclear.missing.push("how to run it on the review slot's port".into());
        let out = render_detection(&detection(vec![route(Some(custom))], vec![unclear]));
        assert!(out.contains("has its own review server: `make serve` in site/ (keep it"), "{out}");
        assert!(out.contains("missing  how to run it on the review slot's port"), "{out}");
        assert!(out.contains("save     ask the user"), "{out}");

        let out = render_detection(&detection(vec![route(Some(next_site().recipe))], vec![next_site()]));
        assert!(out.contains("already serves `npm run dev -- -p $SLOT` in site/"), "{out}");
    }

    #[test]
    fn a_project_with_no_website_keeps_its_review_setup() {
        let out = render_detection(&detection(vec![route(None)], vec![]));
        assert!(out.ends_with("No website found in /repo: keep the normal review setup (the review shows the diff, nothing is served).\n"), "{out}");
    }

    #[cfg(unix)]
    #[test]
    fn the_printed_command_round_trips_through_a_shell() {
        // `$SLOT` stays literal and quotes survive, as `sh` would parse it.
        let r = ReviewServe {
            serve: "env PORT=$SLOT sh -c 'bundle exec puma -p $PORT'".into(),
            workdir: None,
            setup: None,
            ready: None,
            url: None,
        };
        let cmd = set_command(&r);
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("printf '%s\\n' {}", cmd.trim_start_matches("shelbi workflow serve set ")))
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            "--serve\nenv PORT=$SLOT sh -c 'bundle exec puma -p $PORT'\n"
        );
    }

    #[test]
    fn outcomes_read_plainly() {
        assert_eq!(outcome_line("task", SaveOutcome::Saved), "task: saved");
        assert_eq!(
            outcome_line("task", SaveOutcome::Kept),
            "task: kept its own review server (pass --replace to overwrite it)"
        );
        assert!(mentions_port("npm run dev -- -p ${SLOT}"));
        assert!(!mentions_port("npm run dev"));
    }
}
