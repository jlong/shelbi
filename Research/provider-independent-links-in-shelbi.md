# Provider-independent links in Shelbi

## Findings

Claude Code and Codex CLI can both emit standard Markdown links. The CLI and its terminal determine what the user can click. Neither supplies a Shelbi-specific link API.

| Runner | Evidence | Implication for Shelbi |
| --- | --- | --- |
| Claude Code | A [Claude Code issue](https://github.com/anthropics/claude-code/issues/37808) records Markdown links rendered with OSC 8 outside tables and different handling inside tables. [The upstream changelog](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md) tracks changes to terminal links. | Support a plain URL and the OSC 8 destination. Include a narrow-pane check. |
| Codex CLI | [The Codex release introducing terminal Markdown hyperlinks](https://github.com/openai/codex/releases/tag/rust-v0.136.0) and [the compatibility report](https://github.com/openai/codex/issues/25934) show variation by version and terminal, with arbitrary app schemes reported to fail. [A later report](https://github.com/openai/codex/issues/70296) describes visible URL fallback on unrecognized terminals. | Prefer HTTPS as the agent-facing format. Preserve the underlying destination on structured messages. |
| OpenCode | [An OpenCode maintainer reports](https://github.com/anomalyco/opencode/issues/1168) that v2 renders transcript URLs as hyperlinks and supports wrapped links from v2.0.26. [Separate reports](https://github.com/anomalyco/opencode/issues/45001) describe older rendering differences. | Verify the installed build and retain the plain URL fallback. |
| Pi | [Pi's terminal documentation](https://docs.earendil.com/pi/latest/terminal-setup#override-detected-capabilities) documents OSC 8 detection and overrides. | Exercise both capability modes. A model change within Pi should use the same link format. |
| Gemini CLI | [A Gemini CLI report](https://github.com/google-gemini/gemini-cli/issues/21655) documents click problems in an alternate-screen/multiplexer setup. | Verify with real clicks and a plain-text fallback. The report does not establish current behavior in Shelbi. |
| Grok, Antigravity and custom runners | Their renderer behavior was not verified. | A plain URL is the minimum contract. Include Shelbi's supported runners and a shell emitting only text in the compatibility check. |

These are upstream and source findings. No end-to-end compatibility claims are made for the installed CLIs.

## What Shelbi has today

- Desktop task and docs Markdown has an internal docs route for links like `docs:Plans/foo.md` (desktop/src/links.rs). Changelog issue links have their own internal routing.
- Desktop terminal link detection scans visible cell text for URLs and paths, including URLs wrapped across terminal rows (crates/shelbi-term/src/links.rs). The desktop terminal sends detected URLs to the system opener (desktop/src/elements/terminal/open.rs). Its link lookup does not read OSC 8 destinations from the cells, so a label-only link may lose its target there.
- Desktop Jobs already has an entry point for a selected job (desktop/src/views/jobs.rs). ProjectKey already distinguishes local and remote projects with the same name (crates/shelbi-app/src/source.rs).

## Recommended approach

1. Define one Shelbi-owned, project-scoped link format for issues, jobs, and docs. Use a short HTTPS URL as the portable representation for agents. A candidate is `https://shelbi.dev/open#…`, with a versioned, encoded fragment that identifies the target and can be resolved locally. Pick the final encoding after deciding how to represent remote project identity and durable docs IDs. A job ID alone is insufficient, and a doc path can change.
2. Route the owned URL shape to the existing views in Shelbi before calling the system opener. Use the same resolver for Markdown in issues, docs, results, and changelog and for structured agent messages whenever Shelbi has them. Keep legacy docs and issue references working. Include copy-link actions and expose canonical URLs in normal CLI output and structured data.
3. Use standard Markdown on structured surfaces. In interactive agent panes, support both a full visible URL and the OSC 8 target behind a label. Have the shared agent instructions prefer a visible URL when only terminal output is available, so an unrecognized runner still produces a usable link. Keep one link contract regardless of which model is running.
4. Start with local resolution inside Shelbi. Separately evaluate browser-to-app handoff for links clicked outside Shelbi. Keep target identifiers out of server requests and avoid telemetry that collects them. Use a generic browser landing page if needed, without exposing private project data. Links should open a destination in the active user session.
5. Test real output from Claude Code, Codex CLI, OpenCode, Pi, Grok, Antigravity, Gemini CLI where available, and a generic shell. Cover visible, label-only and wrapped URLs, local and remote projects with the same name, reconnects, and missing targets. Test inside Shelbi Desktop and the TUI and through an external terminal or multiplexer separately.
