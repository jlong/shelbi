# Runner marks

The coding agents' own marks, drawn in the header of a pane that runs one
(`RunnerMark` in `src/assets.rs`). They identify the product in that pane and
nothing else. Each belongs to its maker; none is covered by Shelbi's license,
and none implies that its maker endorses Shelbi.

Every file is the maker's, byte for byte. Don't redraw, recolor, crop or
stretch one: to change how it sits in a header, change the size it is drawn at.
Where a maker supplies one drawing in a light and a dark version that differ
only in color, one file is here and `RunnerMark::ink` has both colors.

| File | Mark | Source (fetched 2026-12-29) |
| --- | --- | --- |
| `claude.svg` | Claude Spark, Clay `#D97757` | <https://www.anthropic.com/press-kit>, `Claude logos/3 Claude Spark` |
| `openai-blossom.svg` | OpenAI Blossom, black or white, for Codex | <https://openai.com/brand/>, "OpenAI logos" |
| `opencode-light.svg`, `opencode-dark.svg` | OpenCode mark | <https://opencode.ai/brand> |
| `antigravity.svg` | Antigravity symbol, one color, `#121317` or white | <https://antigravity.google/press> |
| `pi.svg` | Pi symbol, monochrome, `#111111` or `#F6F6F6` | <https://pi.dev>, press kit |

Notes on the rules they come with:

- **Codex.** OpenAI's Codex logo is the Blossom followed by the word "Codex".
  Its guidelines let the Blossom stand alone where a standalone symbol is
  called for. They ask for the clear space built into the file to be kept, so
  the file is drawn whole, larger than the 20pt slot it is centered in.
- **OpenCode** asks for at least 16 by 20 pixels, which is the size used.
- **Grok** has no file here: xAI's brand page couldn't be read, so a Grok pane
  shows the generic agent icon, as a custom runner's does.

To add one, put the maker's file here, add it to `runner_mark_files!` and
`runner_marks!`, and name its runner in `RunnerMark::of`.
