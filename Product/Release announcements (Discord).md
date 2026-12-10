# Release announcements (Discord)

**Keep it punchy.** How we write the Discord post that announces a Shelbi release. Use it every time a release ships, so the announcements read the same way. The 0.17.0 post at the end is the reference example: it went through the user's own edits and reflects what they want.

## When to write it

- Write it after the release is tagged. Hand it over (usually with `pbcopy`) as soon as it's asked for.
- **Don't let it be posted before every upgrade command in it works.** The Homebrew tap PR (`jlong/homebrew-shelbi`, title `shelbi X.Y.Z`) has to be merged and APT has to serve the new version. If the tap PR is still open when you hand it over, say so and hold the post.
- It's the user who posts it. Never post to Discord yourself.

## Sources

- The release's entry in `site/content/docs/changelog.mdx` (the version-bump PR writes it). It's the curated, user-facing list. Work from it, not from the raw commit log.
- Pick the 5–8 changes a user would notice or care about. Leave out internal work (CI, tests, refactors, visual-check fixes).

## Shape

```
**Shelbi X.Y.Z is out** :tada:

Highlights:

- :emoji: **Short bold lead.** One short sentence.
- … (5–8 bullets, the most visible feature first, each about 15 words)

:arrow_up: **Upgrade:**

Mac:
- CLI: `brew upgrade shelbi`
- Desktop app: `brew upgrade shelbi-desktop`

Ubuntu:
`sudo apt update && sudo apt upgrade shelbi`

:rocket: **<optional site callout>:** <url>. <one sentence>.

:scroll: Full changelog: https://shelbi.dev/docs/changelog
```

## Style rules

- **Keep it punchy.** This is the rule that matters most. One short bold lead plus at most one short sentence, about 15 words per bullet. Name the payoff, not the mechanism. If a word can go, cut it. Draft, then cut again before handing it over: the user's verdict on a long first draft was "keep it punchy".
- **Discord shortcodes for emoji** (`:tada:`, `:art:`, `:zap:`), not Unicode characters. The user switched 🎉 to `:tada:`.
- **One emoji per highlight**, at the start of the bullet, chosen to fit it. Previous picks: :art: themes, :repeat: switching, :robot: new agents/harnesses, :compass: navigation, :zap: speed or events, :pencil: editor, :sparkles: polish, :lock: security, :bug: fixes, :desktop: desktop app, :computer: TUI.
- Cut qualifiers, internal names, counts of things nobody cares about, and how it works. Say what the user gets.
- **Lead with the most visible, most exciting change.** Something brand new gets the top slot, and its bullet says it's new. Don't undersell it: in 0.17.0, themes were new, so the bullet became "**Themes!** 23 themes to choose from…" rather than "A theme per mode".
- A **:sparkles: Polish** bullet at the end gathers the small wins.
- **Upgrade commands split by platform**: Mac with separate CLI and desktop-app lines as a list, then Ubuntu. Add Arch (`yay -S shelbi-bin`) only once the AUR packages really publish.
- Mention a new or notable site page (install page, docs section) as a :rocket: callout when there is one. Skip it otherwise.
- End with the changelog link.
- House style: "Shelbi" capitalized in prose, no em dashes, and every command and claim checked against the release.

## Reference: 0.17.0

```
**Shelbi 0.17.0 is out** :tada:

Highlights:

- :art: **Themes!** 23 of them, in the TUI and the desktop app. Pick one for light, one for dark.
- :repeat: **Switch models on the fly.** Change any agent's provider and model right from the app.
- :robot: **Grok, Antigravity and Pi.** Three new agent harnesses.
- :compass: **Your sidebar, your way.** Show, hide and drag to reorder.
- :zap: **Awareness by default.** Orchestrators hear about board changes instantly.
- :pencil: **Better docs editor.** Inline images, more heading levels, Markdown shortcuts.
- :sparkles: **Polish.** Animated switches, a desktop install script, weekly-limit alerts.

:arrow_up: **Upgrade:**

Mac:
- CLI: `brew upgrade shelbi`
- Desktop app: `brew upgrade shelbi-desktop`

Ubuntu:
`sudo apt update && sudo apt upgrade shelbi`

:rocket: **New install page:** https://shelbi.dev/install. Pick your OS, get your commands.

:scroll: Full changelog: https://shelbi.dev/docs/changelog
```
