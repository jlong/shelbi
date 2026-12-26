use super::*;
use crate::test_lock::LOCK as TEST_LOCK;

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "shelbi-changelog-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&p).unwrap();
    p
}

fn at(s: &str) -> DateTime<FixedOffset> {
    DateTime::parse_from_rfc3339(s).unwrap()
}

fn new_entry(title: &str, date: &str) -> NewEntry {
    NewEntry {
        title: title.into(),
        date: at(date),
        author: "orchestrator".into(),
        issues: vec![],
        prs: vec![],
        urls: vec![],
        description: String::new(),
    }
}

const REPO: Option<&str> = Some("jlong/shelbi");

// ---- links ----------------------------------------------------------------

#[test]
fn body_links_parse_issues_prs_and_urls_in_order() {
    let body = "Lands issue:tui-about with #1942.\n\
                See https://shelbi.dev/docs/cli/changelog, and \
                [the PR](https://github.com/other/repo/pull/7).";
    assert_eq!(
        parse_body_links(body, REPO),
        vec![
            Link::Issue {
                id: "tui-about".into()
            },
            Link::Pr {
                number: Some(1942),
                url: Some("https://github.com/jlong/shelbi/pull/1942".into()),
            },
            Link::Url {
                url: "https://shelbi.dev/docs/cli/changelog".into()
            },
            Link::Pr {
                number: Some(7),
                url: Some("https://github.com/other/repo/pull/7".into()),
            },
        ]
    );
}

#[test]
fn body_links_skip_code_mid_word_and_headings() {
    let body = "# Heading\n\
                `issue:not-me` and `#12` stay code; foo#13 and path/issue:x are words.\n\
                ```\n#14 issue:fenced https://fenced.dev\n```\n\
                ## 2026 notes\n\
                (#15) works";
    assert_eq!(
        parse_body_links(body, None),
        vec![Link::Pr {
            number: Some(15),
            url: None
        }]
    );
}

#[test]
fn body_links_dedupe_and_trim_trailing_punctuation() {
    let body = "issue:a, issue:a. #3 #3 (https://x.dev/a_(b)). https://x.dev/a_(b)";
    assert_eq!(
        parse_body_links(body, None),
        vec![
            Link::Issue { id: "a".into() },
            Link::Pr {
                number: Some(3),
                url: None
            },
            Link::Url {
                url: "https://x.dev/a_(b)".into()
            },
        ]
    );
}

#[test]
fn pr_refs_parse_numbers_hashes_and_urls() {
    assert_eq!(PrRef::parse("1942"), Some(PrRef::Number(1942)));
    assert_eq!(PrRef::parse("#1942"), Some(PrRef::Number(1942)));
    assert_eq!(
        PrRef::parse("https://github.com/a/b/pull/9"),
        Some(PrRef::Url("https://github.com/a/b/pull/9".into()))
    );
    assert_eq!(PrRef::parse("pull nine"), None);
}

#[test]
fn entry_links_merge_frontmatter_and_body() {
    let entry = ChangelogEntry {
        id: "x".into(),
        title: "T".into(),
        date: at("2026-10-28T10:00:00Z"),
        author: "user".into(),
        issues: vec!["changelog".into()],
        prs: vec![PrRef::Number(12), PrRef::Url("#13".into())],
        urls: vec!["https://example.com".into()],
        body: "Also issue:changelog and #12 and #99.".into(),
        attachments: vec![],
        path: PathBuf::new(),
    };
    let labels: Vec<String> = entry.links(REPO).iter().map(Link::label).collect();
    assert_eq!(
        labels,
        [
            "issue:changelog",
            "#12",
            "#13",
            "https://example.com",
            "#99"
        ]
    );
    // Only the frontmatter links the body doesn't already show.
    let extra: Vec<String> = entry.extra_links(REPO).iter().map(Link::label).collect();
    assert_eq!(extra, ["#13", "https://example.com"]);
}

#[test]
fn links_serialize_with_a_kind_tag() {
    let json = serde_json::to_value(vec![
        Link::Issue { id: "a".into() },
        Link::Pr {
            number: Some(1),
            url: None,
        },
        Link::Url {
            url: "https://x.dev".into(),
        },
    ])
    .unwrap();
    assert_eq!(
        json,
        serde_json::json!([
            {"kind": "issue", "id": "a"},
            {"kind": "pr", "number": 1, "url": null},
            {"kind": "url", "url": "https://x.dev"},
        ])
    );
}

// ---- template ---------------------------------------------------------------

#[test]
fn the_default_template_names_every_placeholder() {
    for p in ["{{title}}", "{{date}}", "{{description}}", "{{links}}"] {
        assert!(
            DEFAULT_CHANGELOG_TEMPLATE.contains(p),
            "default template lacks {p}"
        );
    }
}

#[test]
fn the_default_template_ends_with_the_description_alone() {
    // `{{links}}` is documented in the comment but not used: the Changelog
    // page draws every frontmatter link as a chip, so a list would repeat them.
    let body = strip_leading_comment(DEFAULT_CHANGELOG_TEMPLATE);
    assert_eq!(body.trim(), "{{description}}");
    let links = [Link::Issue { id: "x".into() }];
    let filled = fill_template(
        DEFAULT_CHANGELOG_TEMPLATE,
        &TemplateValues {
            title: "T",
            date: at("2026-10-28T14:30:00-07:00"),
            author: "user",
            description: "Did the thing.\n",
            links: &links,
        },
    );
    assert_eq!(filled, "Did the thing.");
}

#[test]
fn the_prior_default_is_recognized_byte_for_byte() {
    let prior = PRIOR_CHANGELOG_TEMPLATES[0];
    assert!(prior.trim_end().ends_with("{{description}}\n\n{{links}}"));
    assert!(is_prior_default_changelog_template(prior));
    assert!(!is_prior_default_changelog_template(DEFAULT_CHANGELOG_TEMPLATE));
    let edited = prior.replace("{{links}}", "Thanks for reading.\n\n{{links}}");
    assert!(!is_prior_default_changelog_template(&edited));
    assert!(!is_prior_default_changelog_template(prior.trim_end()));
}

#[test]
fn filling_drops_the_comment_and_lays_out_links() {
    let links = [
        Link::Issue {
            id: "changelog".into(),
        },
        Link::Pr {
            number: Some(5),
            url: Some("https://github.com/jlong/shelbi/pull/5".into()),
        },
        Link::Pr {
            number: Some(6),
            url: None,
        },
        Link::Url {
            url: "https://x.dev".into(),
        },
    ];
    // A template that keeps `{{links}}` (the prior default) still gets the
    // list.
    let body = fill_template(
        PRIOR_CHANGELOG_TEMPLATES[0],
        &TemplateValues {
            title: "T",
            date: at("2026-10-28T14:30:00-07:00"),
            author: "user",
            description: "  Did the thing.\n",
            links: &links,
        },
    );
    assert_eq!(
        body,
        "Did the thing.\n\n- issue:changelog\n- https://github.com/jlong/shelbi/pull/5\n- #6\n- https://x.dev"
    );
    // The rendered list parses back to the same links.
    assert_eq!(parse_body_links(&body, REPO).len(), 4);
}

#[test]
fn filling_a_custom_template_and_empty_values() {
    let template = "## {{title}}\n_{{date}} {{time}} by {{author}}_\n\n{{description}}\n\n\n{{links}}\n\n{{unknown}}\n";
    let body = fill_template(
        template,
        &TemplateValues {
            title: "Ship",
            date: at("2026-10-28T09:05:00+02:00"),
            author: "developer",
            description: "",
            links: &[],
        },
    );
    assert_eq!(
        body,
        "## Ship\n_2026-10-28 09:05 by developer_\n\n{{unknown}}"
    );
}

// ---- dates ----------------------------------------------------------------

#[test]
fn dates_parse_every_accepted_form() {
    assert_eq!(
        parse_date("2026-10-28T14:30:00-07:00", BareDate::StartOfDay),
        Some(at("2026-10-28T14:30:00-07:00"))
    );
    assert_eq!(
        parse_date("2026-10-28T21:30:00Z", BareDate::StartOfDay),
        Some(at("2026-10-28T21:30:00Z"))
    );
    let local = parse_date("2026-10-28 14:30", BareDate::StartOfDay).unwrap();
    assert_eq!(
        local.format("%Y-%m-%d %H:%M:%S").to_string(),
        "2026-10-28 14:30:00"
    );
    let midnight = parse_date("2026-10-28", BareDate::StartOfDay).unwrap();
    assert_eq!(midnight.format("%H:%M:%S").to_string(), "00:00:00");
    let today = parse_date("2026-10-28", BareDate::NowTimeOfDay).unwrap();
    assert_eq!(today.format("%Y-%m-%d").to_string(), "2026-10-28");
    assert_eq!(parse_date("yesterday", BareDate::StartOfDay), None);
}

// ---- storage ----------------------------------------------------------------

#[test]
fn add_writes_a_dated_markdown_file_that_reads_back() {
    let dir = scratch("add");
    let mut new = new_entry("Changelog lands: the sidebar!", "2026-10-28T14:30:05-07:00");
    new.issues = vec!["changelog".into()];
    new.prs = vec![PrRef::Number(1953)];
    new.urls = vec!["https://shelbi.dev".into()];
    new.description = "The sidebar's Activity row becomes Changelog.".into();
    let entry = add_entry_in(&dir, DEFAULT_CHANGELOG_TEMPLATE, REPO, new).unwrap();

    assert_eq!(entry.id, "2026-10-28-213005-changelog-lands-the-sidebar");
    assert_eq!(entry.path, dir.join(format!("{}.md", entry.id)));
    let text = fs::read_to_string(&entry.path).unwrap();
    assert!(
        text.starts_with("---\ntitle: 'Changelog lands: the sidebar!'\n"),
        "{text}"
    );
    assert!(text.contains("date: 2026-10-28T14:30:05-07:00\n"), "{text}");
    assert!(text.contains("author: orchestrator\n"), "{text}");
    assert!(text.contains("prs:\n- 1953\n"), "{text}");
    assert!(
        !text.contains("<!--"),
        "the template comment stays out: {text}"
    );

    let read = read_entries_in(&dir).unwrap();
    assert!(read.skipped.is_empty());
    assert_eq!(read.entries, vec![entry.clone()]);
    assert_eq!(entry.date, at("2026-10-28T14:30:05-07:00"));
    // The body is the description alone; the links live in the frontmatter.
    assert_eq!(entry.body, "The sidebar's Activity row becomes Changelog.");
    assert_eq!(entry.links(REPO).len(), 3);
}

#[test]
fn add_keeps_the_list_for_a_template_that_asks_for_it() {
    let dir = scratch("add-links");
    let mut new = new_entry("Links kept", "2026-10-28T14:30:05-07:00");
    new.issues = vec!["changelog".into()];
    new.prs = vec![PrRef::Number(1953)];
    new.description = "Sidebar row.".into();
    let entry = add_entry_in(&dir, "{{description}}\n\n{{links}}\n", REPO, new).unwrap();
    assert_eq!(
        entry.body,
        "Sidebar row.\n\n- issue:changelog\n- https://github.com/jlong/shelbi/pull/1953"
    );
}

#[test]
fn add_stores_a_pr_once_when_link_repeats_its_url() {
    let dir = scratch("add-dedupe");
    let mut new = new_entry("Once", "2026-10-28T14:30:05-07:00");
    new.issues = vec!["a".into(), "a".into()];
    new.prs = vec![PrRef::Number(2099)];
    new.urls = vec![
        "https://github.com/jlong/shelbi/pull/2099".into(),
        "https://shelbi.dev".into(),
        "https://shelbi.dev".into(),
    ];
    let entry = add_entry_in(&dir, "{{description}}\n\n{{links}}\n", REPO, new).unwrap();
    assert_eq!(entry.issues, vec!["a".to_string()]);
    assert_eq!(entry.prs, vec![PrRef::Number(2099)]);
    assert_eq!(entry.urls, vec!["https://shelbi.dev".to_string()]);
    assert_eq!(entry.links(REPO).len(), 3);
    assert_eq!(
        entry.body,
        "- issue:a\n- https://github.com/jlong/shelbi/pull/2099\n- https://shelbi.dev"
    );
    let text = fs::read_to_string(&entry.path).unwrap();
    assert!(!text.contains("links:\n- https://github.com"), "{text}");
}

// ---- redundant link lists -------------------------------------------------

fn front(issues: &[&str], prs: &[u64], urls: &[&str]) -> Vec<Link> {
    let entry = ChangelogEntry {
        id: "e".into(),
        title: "t".into(),
        date: at("2026-10-28T14:30:00-07:00"),
        author: "user".into(),
        issues: issues.iter().map(|s| s.to_string()).collect(),
        prs: prs.iter().map(|n| PrRef::Number(*n)).collect(),
        urls: urls.iter().map(|s| s.to_string()).collect(),
        body: String::new(),
        attachments: vec![],
        path: PathBuf::new(),
    };
    entry.front_links(REPO)
}

#[test]
fn a_trailing_list_that_only_repeats_the_frontmatter_is_cut() {
    let f = front(&["orch-onboarding"], &[2099], &["https://shelbi.dev"]);
    let body = "Onboarding.\n\n- issue:orch-onboarding\n- https://github.com/jlong/shelbi/pull/2099\n- #2099\n- https://shelbi.dev\n";
    assert_eq!(
        body_without_link_list(body, &f, REPO).as_deref(),
        Some("Onboarding.")
    );
    // A body that is nothing but the list empties.
    assert_eq!(
        body_without_link_list("- issue:orch-onboarding", &f, REPO).as_deref(),
        Some("")
    );
}

#[test]
fn a_list_with_anything_else_in_it_stays() {
    let f = front(&["a"], &[5], &[]);
    for body in [
        // A link the frontmatter doesn't have.
        "Done.\n\n- issue:a\n- issue:b",
        // An item that is more than a link.
        "Done.\n\n- issue:a\n- faster boards #5",
        "Done.\n\n- issue:a,",
        // Right under a line of prose: the prose's own list.
        "Changes:\n- issue:a\n- #5",
        // No list at all.
        "Done.",
        "",
    ] {
        assert_eq!(body_without_link_list(body, &f, REPO), None, "{body:?}");
    }
}

#[test]
fn strip_link_list_rewrites_only_the_body() {
    let dir = scratch("strip");
    let mut new = new_entry("Strip me", "2026-10-28T14:30:05-07:00");
    new.issues = vec!["changelog".into()];
    new.prs = vec![PrRef::Number(1953)];
    new.description = "Sidebar row.".into();
    let entry = add_entry_in(&dir, PRIOR_CHANGELOG_TEMPLATES[0], REPO, new).unwrap();
    let before = fs::read_to_string(&entry.path).unwrap();
    assert!(before.ends_with("- https://github.com/jlong/shelbi/pull/1953\n"), "{before}");

    // A dry run reports without writing.
    assert!(strip_link_list(&entry, REPO, true).unwrap());
    assert_eq!(fs::read_to_string(&entry.path).unwrap(), before);

    assert!(strip_link_list(&entry, REPO, false).unwrap());
    let after = fs::read_to_string(&entry.path).unwrap();
    let front_end = before.find("---\nSidebar row.").unwrap() + 4;
    assert_eq!(&after[..front_end], &before[..front_end], "frontmatter kept");
    assert!(after.ends_with("---\nSidebar row.\n"), "{after}");

    // Idempotent.
    let reread = read_entries_in(&dir).unwrap().entries.remove(0);
    assert_eq!(reread.body, "Sidebar row.");
    assert_eq!(reread.links(REPO).len(), 2);
    assert!(!strip_link_list(&reread, REPO, false).unwrap());
}

#[test]
fn add_rejects_a_blank_or_multiline_title() {
    let dir = scratch("title");
    for title in ["", "   ", "two\nlines"] {
        assert!(add_entry_in(
            &dir,
            "{{description}}",
            None,
            new_entry(title, "2026-10-28T00:00:00Z")
        )
        .is_err());
    }
}

#[test]
fn entries_list_newest_first_and_skip_broken_files() {
    let dir = scratch("order");
    for (title, date) in [
        ("middle", "2026-10-02T12:00:00Z"),
        ("oldest", "2026-10-01T12:00:00Z"),
        ("newest", "2026-10-03T12:00:00-07:00"),
    ] {
        add_entry_in(&dir, "{{description}}", None, new_entry(title, date)).unwrap();
    }
    fs::write(dir.join("broken.md"), "no frontmatter").unwrap();
    fs::write(dir.join("notes.txt"), "ignored").unwrap();
    let read = read_entries_in(&dir).unwrap();
    let titles: Vec<&str> = read.entries.iter().map(|e| e.title.as_str()).collect();
    assert_eq!(titles, ["newest", "middle", "oldest"]);
    assert_eq!(read.skipped.len(), 1);
    assert_eq!(read.skipped[0].0, dir.join("broken.md"));
}

#[test]
fn a_missing_directory_is_an_empty_changelog() {
    let dir = scratch("missing").join("changelog");
    assert!(read_entries_in(&dir).unwrap().entries.is_empty());
    assert_eq!(changelog_stamp_in(&dir), ChangelogStamp::default());
}

#[test]
fn hand_edited_entries_load_leniently() {
    let dir = scratch("hand");
    fs::write(
        dir.join("2026-10-01-000000-by-hand.md"),
        "---\ntitle: By hand\ndate: 2026-10-01\nprs: ['#4']\n---\nBody #5\n",
    )
    .unwrap();
    let read = read_entries_in(&dir).unwrap();
    let entry = &read.entries[0];
    assert_eq!(entry.author, DEFAULT_AUTHOR);
    assert_eq!(entry.date.format("%Y-%m-%d").to_string(), "2026-10-01");
    let labels: Vec<String> = entry.links(None).iter().map(Link::label).collect();
    assert_eq!(labels, ["#4", "#5"]);
}

#[test]
fn concurrent_adds_with_the_same_name_all_land() {
    let dir = scratch("race");
    let threads: Vec<_> = (0..8)
        .map(|n| {
            let dir = dir.clone();
            std::thread::spawn(move || {
                let mut new = new_entry("Same", "2026-10-28T10:00:00Z");
                new.description = format!("writer {n}");
                let entry = add_entry_in(&dir, "{{description}}", None, new).unwrap();
                // Each file holds its own writer's words, never another's.
                assert_eq!(entry.body, format!("writer {n}"));
                entry.id
            })
        })
        .collect();
    let mut ids: Vec<String> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 8, "every writer got its own file: {ids:?}");
    assert_eq!(read_entries_in(&dir).unwrap().entries.len(), 8);
    // No temp files are left behind.
    let leftovers = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with('.'))
        .count();
    assert_eq!(leftovers, 0);
}

#[test]
fn find_takes_an_exact_id_or_a_unique_prefix() {
    let dir = scratch("find");
    let a = add_entry_in(&dir, "", None, new_entry("Alpha", "2026-10-01T00:00:00Z")).unwrap();
    let b = add_entry_in(&dir, "", None, new_entry("Beta", "2026-10-02T00:00:00Z")).unwrap();
    let entries = || read_entries_in(&dir).unwrap().entries;
    assert_eq!(find_in(entries(), &a.id).unwrap().title, "Alpha");
    assert_eq!(
        find_in(entries(), &format!("{}.md", b.id)).unwrap().title,
        "Beta"
    );
    assert_eq!(find_in(entries(), "2026-10-02").unwrap().title, "Beta");
    let ambiguous = find_in(entries(), "2026-10").unwrap_err().to_string();
    assert!(ambiguous.contains("matches 2"), "{ambiguous}");
    assert!(find_in(entries(), "2025").is_err());
}

#[test]
fn search_matches_title_body_and_link_targets_case_insensitively() {
    let dir = scratch("search");
    let mut a = new_entry("Faster Board", "2026-10-01T00:00:00Z");
    a.description = "Columns are a gpui list now.".into();
    a.issues = vec!["dt-board-perf".into()];
    add_entry_in(&dir, "{{description}}", REPO, a).unwrap();
    let mut b = new_entry("Changelog", "2026-10-02T00:00:00Z");
    b.prs = vec![PrRef::Number(1953)];
    add_entry_in(&dir, "{{description}}", REPO, b).unwrap();

    let read = read_entries_in(&dir).unwrap();
    let hits = |q: &str| -> Vec<String> {
        read.entries
            .iter()
            .filter(|e| e.matches(q, REPO))
            .map(|e| e.title.clone())
            .collect()
    };
    assert_eq!(hits("faster"), ["Faster Board"]);
    assert_eq!(hits("GPUI LIST"), ["Faster Board"]);
    assert_eq!(hits("board-perf"), ["Faster Board"]);
    assert_eq!(hits("#1953"), ["Changelog"]);
    assert_eq!(hits("pull/1953"), ["Changelog"]);
    assert_eq!(hits("board changelog"), Vec::<String>::new());
    assert_eq!(hits("").len(), 2);
}

#[test]
fn the_stamp_changes_when_an_entry_is_added() {
    let dir = scratch("stamp");
    let before = changelog_stamp_in(&dir);
    add_entry_in(&dir, "", None, new_entry("One", "2026-10-01T00:00:00Z")).unwrap();
    let after = changelog_stamp_in(&dir);
    assert_ne!(before, after);
    assert_eq!(after.entries, 1);
}

#[test]
fn origin_urls_come_from_the_git_config() {
    let config = "[core]\n\tbare = false\n[remote \"upstream\"]\n\turl = git@github.com:a/b.git\n\
                  [remote \"origin\"]\n\turl = https://github.com/jlong/shelbi.git\n\tfetch = +refs/heads/*\n";
    assert_eq!(
        origin_from_config(config).as_deref(),
        Some("https://github.com/jlong/shelbi.git")
    );
    assert_eq!(origin_from_config("[core]\n"), None);

    // A worktree's `.git` file is followed to the common dir's config.
    let root = scratch("git");
    let main_git = root.join("main/.git");
    fs::create_dir_all(main_git.join("worktrees/wt")).unwrap();
    fs::write(main_git.join("config"), config).unwrap();
    fs::write(main_git.join("worktrees/wt/commondir"), "../..\n").unwrap();
    let wt = root.join("wt");
    fs::create_dir_all(&wt).unwrap();
    fs::write(
        wt.join(".git"),
        format!("gitdir: {}\n", main_git.join("worktrees/wt").display()),
    )
    .unwrap();
    assert_eq!(
        origin_url(&wt).as_deref(),
        Some("https://github.com/jlong/shelbi.git")
    );
}

// ---- project paths (temp SHELBI_HOME) -----------------------------------------

#[test]
fn project_paths_scaffold_and_add_under_shelbi_home() {
    let _g = TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = scratch("home");
    std::env::set_var("SHELBI_HOME", &home);

    assert_eq!(
        changelog_dir("p").unwrap(),
        home.join("projects/p/changelog")
    );
    assert_eq!(
        changelog_template_path("p").unwrap(),
        home.join("projects/p/changelog-template.md")
    );

    // Missing → the default template is used, then seeded.
    assert_eq!(read_changelog_template("p"), DEFAULT_CHANGELOG_TEMPLATE);
    assert_eq!(
        scaffold_changelog_template("p").unwrap(),
        ChangelogTemplateOutcome::Created
    );
    let path = changelog_template_path("p").unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        DEFAULT_CHANGELOG_TEMPLATE
    );

    // A customized template survives a re-seed and shapes new entries.
    fs::write(&path, "**{{title}}**\n\n{{description}}\n").unwrap();
    assert_eq!(
        scaffold_changelog_template("p").unwrap(),
        ChangelogTemplateOutcome::Unchanged
    );
    let mut new = new_entry("Custom", "2026-10-28T00:00:00Z");
    new.description = "Body.".into();
    let entry = add_entry("p", new).unwrap();
    assert_eq!(entry.body, "**Custom**\n\nBody.");
    assert!(entry.path.starts_with(home.join("projects/p/changelog")));

    let read = read_entries("p").unwrap();
    assert_eq!(read.entries.len(), 1);
    assert_eq!(find_entry("p", &entry.id).unwrap(), entry);
    assert_eq!(changelog_stamp("p").entries, 1);

    std::env::remove_var("SHELBI_HOME");
}

// ---- attachments ----------------------------------------------------------

/// A one-pixel PNG.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";

fn image(source: &Path, alt: Option<&str>) -> NewAttachment {
    NewAttachment {
        source: source.to_path_buf(),
        attach_as: AttachAs::Image,
        alt: alt.map(str::to_string),
    }
}

fn file(source: &Path) -> NewAttachment {
    NewAttachment {
        source: source.to_path_buf(),
        attach_as: AttachAs::File,
        alt: None,
    }
}

#[test]
fn attaching_copies_files_records_them_and_references_images() {
    let dir = scratch("attach");
    let src = scratch("attach-src");
    fs::write(src.join("Jobs sheet.png"), PNG).unwrap();
    fs::write(src.join("bench.csv"), "a,b\n1,2\n").unwrap();
    let mut new = new_entry("Board scrolls", "2026-11-16T17:00:00Z");
    new.description = "Smooth now.".into();
    let entry = add_entry_in(&dir, "{{description}}", REPO, new).unwrap();
    assert!(entry.attachments.is_empty());
    let stale = entry.clone();

    let prepared = prepare_attachments(&[
        image(&src.join("Jobs sheet.png"), Some("Jobs [sheet]  after")),
        file(&src.join("bench.csv")),
    ])
    .unwrap();
    let (entry, stored) = attach_files(&entry, &prepared).unwrap();

    let assets = format!("assets/{}", entry.id);
    let paths: Vec<&str> = stored.iter().map(|s| s.attachment.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            format!("{assets}/Jobs-sheet.png"),
            format!("{assets}/bench.csv")
        ]
    );
    for s in &stored {
        assert_eq!(s.absolute, dir.join(&s.attachment.path));
        assert!(s.absolute.is_file(), "{}", s.absolute.display());
    }
    // The source is copied, not moved.
    assert!(src.join("Jobs sheet.png").is_file());
    assert_eq!(fs::read(&stored[0].absolute).unwrap(), PNG);
    assert_eq!(stored[1].attachment.size, 8);
    assert_eq!(stored[0].attachment.kind, AttachmentKind::Image);
    assert_eq!(stored[1].attachment.kind, AttachmentKind::File);

    // The image is referenced at the end of the description, alt escaped.
    assert_eq!(
        entry.body,
        format!("Smooth now.\n\n![Jobs \\[sheet\\] after]({assets}/Jobs-sheet.png)")
    );
    // Only the file is listed: the image shows inline.
    let listed: Vec<&str> = entry.listed_attachments().iter().map(|a| a.name.as_str()).collect();
    assert_eq!(listed, ["bench.csv"]);

    // The file stays readable Markdown and round-trips through a read.
    let text = fs::read_to_string(&entry.path).unwrap();
    assert!(text.contains("attachments:\n- path: assets/"), "{text}");
    assert!(text.contains("  kind: image\n"), "{text}");
    let read = read_entries_in(&dir).unwrap();
    assert_eq!(read.entries, std::slice::from_ref(&entry));

    // A caller holding the entry from before keeps what was attached since.
    let more = prepare_attachments(&[file(&src.join("bench.csv"))]).unwrap();
    let (entry, stored) = attach_files(&stale, &more).unwrap();
    assert_eq!(stored[0].attachment.name, "bench-2.csv");
    assert_eq!(entry.attachments.len(), 3);
    assert!(entry.body.contains("Jobs-sheet.png"), "{}", entry.body);
}

#[test]
fn a_video_is_shown_inline_and_recorded_as_a_file() {
    let dir = scratch("attach-video");
    let src = scratch("attach-video-src");
    for name in ["demo.mp4", "Second.MOV", "listed.m4v", "clip.webm"] {
        fs::write(src.join(name), b"video").unwrap();
    }
    let video = |name: &str, alt: Option<&str>| NewAttachment { attach_as: AttachAs::Video, ..image(&src.join(name), alt) };
    let mut new = new_entry("Panels slide", "2026-12-25T17:00:00Z");
    new.description = "They slide.".into();
    let entry = add_entry_in(&dir, "{{description}}", REPO, new).unwrap();

    // Not a video it shows: refused, naming the ones it does.
    let refused = prepare_attachments(&[video("demo.mp4", None), video("clip.webm", None)]).unwrap_err().to_string();
    assert!(refused.contains("clip.webm") && refused.contains("mp4, m4v, mov"), "{refused}");

    let files = [video("demo.mp4", Some("The highlight sliding")), video("Second.MOV", None), file(&src.join("listed.m4v"))];
    let (entry, stored) = attach_files(&entry, &prepare_attachments(&files).unwrap()).unwrap();
    let assets = format!("assets/{}", entry.id);
    assert_eq!(
        entry.body,
        format!("They slide.\n\n![The highlight sliding]({assets}/demo.mp4)\n\n![Second]({assets}/Second.MOV)")
    );
    // A kind every version reads, so an older one still lists them all.
    assert!(stored.iter().all(|s| s.attachment.kind == AttachmentKind::File));
    assert!(fs::read_to_string(&entry.path).unwrap().contains("  kind: file\n"));
    // Here the ones it shows aren't listed; the one given with --attach is.
    let listed = |body: &str| -> Vec<String> {
        attachments::listed_attachments(&entry.attachments, body).iter().map(|a| a.name.clone()).collect()
    };
    assert_eq!(listed(&entry.body), ["listed.m4v"]);
    // Only an image reference shows a video: a link to it doesn't.
    let linked = |mark: &str| listed(&format!("{mark}({assets}/demo.mp4)")).contains(&"demo.mp4".to_string());
    assert!(linked("[the video]") && linked("[![a](b.png) more]") && linked("\\![x]") && linked("![x] "));
    assert!(!linked("![a [nested] \\[ one]") && !linked("Text ![x]") && !linked("![]"));
    assert!(!listed(&format!("![x](<{assets}/demo.mp4>)")).contains(&"demo.mp4".to_string()));
}

#[test]
fn a_taken_name_gets_the_next_number() {
    let dir = scratch("attach-dup");
    let src = scratch("attach-dup-src");
    fs::write(src.join("image.png"), PNG).unwrap();
    let other = scratch("attach-dup-other");
    fs::write(other.join("image.png"), PNG).unwrap();
    let entry = add_entry_in(&dir, "{{description}}", REPO, new_entry("Dup", "2026-11-16T17:00:00Z")).unwrap();

    let (entry, first) = attach_files(&entry, &prepare_attachments(&[image(&src.join("image.png"), None)]).unwrap()).unwrap();
    let (entry, more) = attach_files(
        &entry,
        &prepare_attachments(&[image(&src.join("image.png"), None), image(&other.join("image.png"), None)]).unwrap(),
    )
    .unwrap();
    let names: Vec<&str> = first
        .iter()
        .chain(&more)
        .map(|s| s.attachment.name.as_str())
        .collect();
    assert_eq!(names, ["image.png", "image-2.png", "image-3.png"]);
    assert_eq!(entry.attachments.len(), 3);
    // Each image referenced once, in order, its alt the file's stem.
    let refs: Vec<&str> = entry.body.lines().filter(|l| l.starts_with("![")).collect();
    assert_eq!(
        refs,
        [
            format!("![image](assets/{}/image.png)", entry.id),
            format!("![image](assets/{}/image-2.png)", entry.id),
            format!("![image](assets/{}/image-3.png)", entry.id),
        ]
    );

    // A name the frontmatter holds counts as taken even with its file gone.
    fs::remove_file(dir.join(&entry.attachments[0].path)).unwrap();
    let (_, again) = attach_files(&entry, &prepare_attachments(&[image(&src.join("image.png"), None)]).unwrap()).unwrap();
    assert_eq!(again[0].attachment.name, "image-4.png");
}

#[test]
fn attaching_keeps_unknown_frontmatter_and_old_entries_load() {
    let dir = scratch("attach-keep");
    let path = dir.join("2026-10-28-213005-old.md");
    fs::write(
        &path,
        "---\ntitle: Old entry\ndate: 2026-10-28T14:30:05-07:00\nauthor: user\nmood: sunny\n---\nNo files here.\n",
    )
    .unwrap();
    let read = read_entries_in(&dir).unwrap();
    let entry = &read.entries[0];
    assert!(entry.attachments.is_empty(), "an entry without the field loads");

    let src = scratch("attach-keep-src");
    fs::write(src.join("log.txt"), "ok").unwrap();
    let (entry, stored) =
        attachments::attach_to_entry_in(&dir, "2026-10-28", &prepare_attachments(&[file(&src.join("log.txt"))]).unwrap())
            .unwrap();
    assert_eq!(stored[0].attachment.path, "assets/2026-10-28-213005-old/log.txt");
    // A file attachment leaves the description alone.
    assert_eq!(entry.body, "No files here.");
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("mood: sunny"), "{text}");
    assert!(text.starts_with("---\ntitle: Old entry\n"), "{text}");
    // The asset directory isn't read as an entry.
    assert_eq!(read_entries_in(&dir).unwrap().entries.len(), 1);
}

#[test]
fn bad_files_are_refused_before_anything_is_copied() {
    let src = scratch("attach-bad");
    fs::write(src.join("notes.txt"), "plain").unwrap();
    fs::write(src.join("shot"), PNG).unwrap();
    let missing = prepare_attachments(&[file(&src.join("nope.bin"))]).unwrap_err();
    assert!(missing.to_string().contains("nope.bin"), "{missing}");
    let dir = prepare_attachments(&[file(&src)]).unwrap_err();
    assert!(dir.to_string().contains("not a file"), "{dir}");
    let not_image = prepare_attachments(&[image(&src.join("notes.txt"), None)]).unwrap_err();
    assert!(not_image.to_string().contains("isn't an image"), "{not_image}");
    // An image without an extension is recognized by its bytes.
    assert!(prepare_attachments(&[image(&src.join("shot"), None)]).is_ok());

    let big = src.join("big.bin");
    let f = fs::File::create(&big).unwrap();
    f.set_len(attachments::MAX_ATTACHMENT_BYTES + 1).unwrap();
    let too_big = prepare_attachments(&[file(&big)]).unwrap_err();
    assert!(too_big.to_string().contains("at most 50.0 MB"), "{too_big}");
}

#[test]
fn stored_names_are_safe_in_a_path_and_a_link() {
    use attachments::safe_name;
    assert_eq!(safe_name("Jobs sheet (after).png"), "Jobs-sheet-after.png");
    assert_eq!(safe_name("ci-build.log"), "ci-build.log");
    assert_eq!(safe_name(".env"), "env");
    assert_eq!(safe_name("éé.png"), "file.png");
    assert_eq!(safe_name("..."), "file");
    assert_eq!(safe_name("???"), "file");
    assert_eq!(format_size(512), "512 B");
    assert_eq!(format_size(12 * 1024), "12 KB");
    assert_eq!(format_size(4_300_000), "4.1 MB");
}
