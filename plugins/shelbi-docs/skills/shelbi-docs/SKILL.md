---
name: shelbi-docs
description: Read and write the project's docs with `shelbi docs`. Use it to find project context, plans, designs and decisions before starting work, and to write any plan, design doc, spec, research note or decision record (those go in the docs, never in a repo file).
---

# The project docs

Every Shelbi project can have docs: a folder of Markdown documents that the
people and agents on the project share. They hold the long-form writing that
doesn't belong in the code: plans, designs, specs, research, decisions, and
notes about how the project works. The `shelbi docs` command reads and writes
them from any agent session.

The hub keeps the docs. It commits a few seconds after each change, pulls and
pushes on its own, and tells the desktop app and the TUI, so a document you
write shows up for everyone right away. Usually the docs live on an orphan
branch of the project repo (`docs/planning` by default), checked out by the hub
outside every workspace. They may instead be a folder of the main repo (`docs/`
by default), in which case your edits ride a rolling pull request, or a plain
folder of Shelbi's own on the hub's machine (`source: state`), which has no
history and no sync: `log`, `diff` and `sync now` fail there, and there is
nothing to wait for after a write.

## When to read them

- **Before starting a task.** If the task names a plan (`Plans/<name>.md`, a
  `docs:Plans/<name>.md` link, "see the plan"), read it. Otherwise look for
  one: `shelbi docs search "<feature or keyword>"`.
- **When you need project context**: architecture, conventions, earlier
  decisions and why they were made. `shelbi docs tree --documents` shows what
  exists.
- **Before writing a new plan or design**, to extend an existing doc rather
  than start a second one on the same subject.

## When to write to them

- **A plan or design doc goes in the docs, never in a repo file.** Don't add
  `PLAN.md`, `docs/design-*.md`, `notes/` or similar to the code tree; run
  `shelbi docs new Plans/ --title "<title>"` instead. (A project whose docs are a repo folder
  is the one exception, and the docs command still does the writing.)
- **When a decision is made** (by you, or the user answering your question),
  record it in the doc it belongs to, with the reason.
- **When a plan changes as you build it**, update the plan so it stays true.
  Check off its tasks as they land.
- **Research or findings worth keeping** go in the docs too (`Research/`).

Don't write task status or progress logs there: the board and the task's
messages carry those.

## Rules

- **Only through `shelbi docs`.** Never edit, create or delete files in the
  docs' checkout directly, and never commit or push it yourself. The hub is
  the docs' single writer; it commits and syncs every change.
- **A command's paths are relative to the docs' root**: `Plans/auth.md`, not a
  file system path. A path ending in `.md` is a document; any other path is a
  folder. (Links inside a document are relative to that document: see "Links
  and images".)
- **The title names the file.** "API design" is saved as `api-design.md`, and
  changing a document's H1 renames its file. Commands print the path a document
  has: use that one, in links and in what you run next. Links to it from other
  docs are updated for you. A command given the old path fails and says where
  the document is now.
- **Edit sections, not whole documents**, when you change part of a doc:
  `--section "## Heading"` (the heading as written) keeps everyone else's
  edits to the rest of it.
- **Use `--agent`** when you parse the output: JSON, no color. Errors come back
  as `{"error": {"kind", "message"}}` on stderr (with `moved_to` when the
  document has another path now).
- **No docs yet?** If a command says the project has no docs, tell the user (or
  mention it in your handoff) rather than writing the doc into the repo.
  Setting docs up is the user's call.

## Links and images

People read the docs on other machines, so a link or an image has to work from
any copy of them. Write its path **relative to the document it is in**, not to
the docs' root. In `Plans/auth.md`:

```markdown
[Setup](../Guides/setup.md)      opens Guides/setup.md
![Board](images/board.jpg)       shows Plans/images/board.jpg
```

- **Never write a path to your own machine**: no absolute path (`/Users/...`,
  `/home/...`, `C:\...`), no `~/` path and no `file://` URL. It may look right to
  you, and it is broken for everyone else. Don't start a path with `/` at all: a
  link reads it from the docs' root, but an image reads it from the disk.
- **Stay inside the docs.** A path that leaves them (`../../src/main.rs` from
  `Plans/auth.md`) is refused as a link, and an image there shows on your machine
  at most. Name a file in the code in backticks, or link to its `https://` page.
- **`https://` links to outside pages are fine** as they are.
- **An image has to be where other readers can get it** before you embed it: in
  the docs' own folder, which is synced with the documents, or at a shared URL
  the user approved. Don't upload it to a service they didn't approve.
- **When an image is only on your machine** (a screenshot you took, a file in a
  workspace or a home folder), add it with `shelbi docs attach`, from any machine:

  ```sh
  shelbi docs attach Plans/auth.md board.jpg --alt "The board, dark"
  ```

  It copies the file to `images/` beside the document, puts the embed at the end
  of the document (or of a section, with `--section "## Design"`), and prints the
  image's path. It takes a PNG, JPEG, GIF, WebP or SVG of at most 10 MB. Say in
  `--alt` what the image shows. Don't write the embed yourself as well.
- **Look at an image before you attach it.** This project's docs, or another's,
  can be public, and an image stays in their history after it's removed. Attach
  nothing that shows a password, a token, private messages, or another person's
  details. If you aren't sure, ask the user.
- **Check that each one resolves.** Work out the path from the document's
  folder. For a document, `shelbi docs read Guides/setup.md --head 1` finds it.
  `shelbi docs ls` doesn't list images. One that `attach` added resolves; for
  another, look for the file on the hub's machine, under the `Root` that
  `shelbi docs sync` prints, or ask the user to check the document in the app.
- **After `shelbi docs mv` to another folder**, fix the relative links to other
  documents in the one you moved, and the links to it. Only a rename that follows
  a new title updates those for you. Images need nothing: `mv`, `cp` and `rm`
  keep every document's images right, and `rm` deletes a document's own images
  only when no other document shows them.

## Commands

The project comes from `--project <name>`, else `$SHELBI_PROJECT`, else the
current directory, so inside a workspace you rarely need the flag. Content
comes from `--content` or stdin. `shelbi docs --help` and `shelbi docs
<command> --help` have every flag.

### Find and read

```sh
shelbi docs tree --documents                  # every folder and document
shelbi docs tree Plans -L 1                   # one level under Plans
shelbi docs ls Plans --stats                  # one folder, with line/word counts
shelbi docs ls Plans/auth.md                  # a document's headings
shelbi docs read Plans/auth.md                # the whole document
shelbi docs read Plans/auth.md --section "## Decisions"
shelbi docs read Plans/auth.md --head 40      # the first 40 lines
shelbi docs cat Plans/ --headers              # every document in a folder
shelbi docs search "rate limit"               # case-insensitive substring
shelbi docs search "PIX-\d+" --regex --folder Plans
shelbi docs log Plans/auth.md -n 5            # who changed it, and when
```

### Write

```sh
# A new plan, named after its title: this prints "Created document: Plans/auth.md".
shelbi docs new Plans/ --title "Auth" --content "## Context

Why we're doing this.

## Design

## Tasks
- [ ] Token refresh
- [ ] Session expiry"

# Long content: pipe it in.
cat draft.md | shelbi docs new Plans/ --title "Auth"

# Replace one section's body (its heading stays).
shelbi docs write Plans/auth.md --section "## Design" --content "Use short-lived tokens."

# Add to the end of a section, or of the document.
shelbi docs append Plans/auth.md --section "## Decisions" \
  --content "- Tokens expire after 15 minutes (agreed with the user, 2026-11-27)."

# Add an image from this machine to the end of a section, or of the document.
shelbi docs attach Plans/auth.md flow.png --alt "The sign-in flow" --section "## Design"

# Replace the whole text (frontmatter and H1 kept unless the content has its own;
# a new H1 renames the file, and the command prints the new path).
cat auth.md | shelbi docs write Plans/auth.md

shelbi docs new Research                      # a folder
shelbi docs mv Plans/auth.md Archive/         # into a folder that exists
shelbi docs mv Plans/a.md Plans/b.md          # rename
shelbi docs rm Plans/old.md                   # stays in the history (gone for good with `source: state`)
```

`new` never writes over a document: a title whose name is taken gets a free one
(`auth-1.md`), so search first and extend the doc that is there. `write` needs a
document that exists.

### Task lists

```sh
shelbi docs tasks Plans/auth.md --pending     # open checkboxes
shelbi docs tasks Plans/                      # across a folder
shelbi docs check Plans/auth.md "Token refresh"
shelbi docs uncheck Plans/auth.md "Token refresh"
```

`check` and `uncheck` match the task's text (case-insensitive); a match on
more than one task fails, so pass enough of the text to be unique.

### Sync

```sh
shelbi docs sync                              # status: synced, pending, syncing, offline, conflict
shelbi docs sync now                          # commit, pull and push now, and wait
shelbi docs diff                              # the change not yet committed
shelbi docs resolve Plans/auth.md             # a held document's hunks (ours vs theirs)
shelbi docs resolve Plans/auth.md --theirs    # settle it: --ours keeps this machine's
```

You don't need to sync after writing; the hub does it within seconds. Run
`sync now` only when someone else must see the change before you go on (on
another machine, say). On `conflict`, `sync` lists the held documents. Don't
pick a side yourself unless the user asked you to: tell them, and they
resolve it in the app (side by side, hunk by hunk) or with `shelbi docs
resolve`.

## Exit codes

0 ok, 1 error (including a project with no docs), 2 not found, 3 invalid (bad
arguments, a path that already exists, a `check` that matched more than one
task), 4 conflict (the document is held by a sync conflict, or changed while
you edited it: read it again, or tell the user).
