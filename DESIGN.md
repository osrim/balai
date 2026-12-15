---
name: balai
description: Picking up after agents since 2026
colors:
  question: "ansi:cyan bold"
  selected: "ansi:cyan"
  repository: "ansi:cyan"
  command: "ansi:cyan bold"
  done: "ansi:green"
  warning: "ansi:yellow"
  failure: "ansi:red"
  failure-heading: "ansi:red bold"
  open: "ansi:blue"
  closed: "ansi:magenta"
  title: "ansi:magenta bold"
  hint: "ansi:bright-black"
typography:
  strong: "bold"
  muted: "dim"
---

# balai design system

This file sets the look of everything balai draws in a terminal: which colours
exist, what each one means, how text is emphasised, the glyphs, the layout
grid, and the shared parts every screen is built from. How each screen behaves
lives in [`docs/design.md`](docs/design.md#screens). The roles below are the
constants in [`src/style.rs`](src/style.rs); a new role starts there and here
together.

## Overview

balai follows [Mole](https://github.com/tw93/Mole)'s clean screen: calm,
mostly plain text, with steps you can follow and details only on demand.
Colour carries meaning, never decoration. A reader who sees green knows
something finished, and yellow means something needs a look.

Every screen works in three modes, and none may depend on colour or Unicode
to be understood:

- **Colour:** off with `NO_COLOR`, on with `CLICOLOR_FORCE` (not `0`), off
  with `CLICOLOR=0`, an unset `TERM` or `TERM=dumb`, and otherwise on only for
  a terminal. The first rule that applies wins.
- **Unicode:** on only for a terminal that can move the cursor and has a UTF-8
  locale. Otherwise every glyph uses its ASCII form (see [Shapes](#shapes)).
- **Plain:** with both off, a glyph or a word alone carries the meaning.

balai uses the 16 ANSI colours only, so the terminal's theme decides the
exact shade. It never sets a background colour.

## Colors

Each role has one meaning. Pick the role by what the text tells the reader,
not by how it looks.

| Role | ANSI | Means | Used for |
| --- | --- | --- | --- |
| `question` | cyan, bold | balai is asking | The `?` before every question |
| `selected` | cyan | Where the keys act | The row or choice in focus, with `➤`; an answer on an answered question |
| `repository` | cyan | A name to find | Repository names in the plan and dry run |
| `command` | cyan, bold | Something to type | A command the reader can run, such as `balai clean --dry-run` |
| `done` | green | It worked, or it will happen | `✓` rows, answered plan sections, `[x]`, `Saved to` |
| `warning` | yellow | Look before going on | Worktrees that need a decision, uncommitted changes, `[~]`, warnings, input balai refused |
| `failure` | red | It went wrong | `✗` rows, failed fetches, error messages |
| `failure-heading` | red, bold | A run ended badly | `Cleanup incomplete` |
| `open` | blue | Still open elsewhere | An open pull request (`↗`) |
| `closed` | magenta | Closed without merging | A closed pull request (`✕`) |
| `title` | magenta, bold | The run's name | `Clean` at the top of the plan |
| `hint` | bright black (grey) | Keys you can press | The hint line, rules (`─`), the version |

The home masthead is the one exception: `balai` is bold blue and the tagline
green, as a mark of the product rather than a status.

## Typography

A terminal has one typeface, so emphasis comes from weight and brightness.

- **Bold (`strong`):** the words of a question, a target's heading, a
  summary heading, and the name in a header such as `Clean`. Bold marks what to read first, so
  keep it to one phrase per line.
- **Dim (`muted`):** anything the reader may skip: explanations, context under
  a question, counts beside a name, sections that won't run, notes, `[ ]`, and
  the last row of a checklist until it has focus.
- **Plain:** everything else, including the text of a row that isn't in focus.

balai doesn't use italics, underline, blink, reverse video or background
colours: many terminals draw them badly or not at all.

## Layout

- **Width:** screens lay out between 40 and 80 columns. A wider terminal gets
  the 80-column layout. Below 80, text wraps, and below 40 or the rows a
  screen needs, the screen shows one line asking for a bigger window.
- **Hierarchy:** every screen that reports work has the same three levels: the
  screen's heading, one bold heading per target, and the target's rows two
  columns in, each with its glyph. Items sit two columns under their row.
  Skipped checks and failures are rows of their target, not sections of their
  own.
- **Indent:** two spaces. Rows under a heading, choices that aren't in focus,
  and the second line of a wrapped question all start two columns in, so the
  `➤` or a sigil can take the first two.
- **Gaps:** two spaces between columns, and between a heading and its details,
  such as `Remove 105 old temporary files  237.6 kB`. Columns align by the
  widest cell, measured without colour codes.
- **Wrapping:** wrap at spaces with a hanging indent of two. A word wider than
  the line breaks only where it must. A progress row is cut to the width, not
  wrapped.
- **Rules:** a full-width `─` line separates a header from a body, and a body
  from a footer.
- **Order:** a screen reads top to bottom as header, body, then a footer of
  question, choices, one line about the row in focus, and the hint line last.
- **Normal and alternate screen:** the plan view and Settings use the alternate
  screen; progress rows, the dry run and summaries go to the normal screen so
  they stay in the scrollback.

## Shapes

In a terminal, glyphs are the shapes. Each has one meaning and an ASCII form.
A colour always comes with a glyph or a word, so the meaning survives without
colour.

| Glyph | ASCII | Colour | Means |
| --- | --- | --- | --- |
| `➤` | `>` | `selected` | In focus, or the section being asked about |
| `?` | `?` | `question` or `warning` | A question; in the plan, a worktree that needs a decision |
| `✓` | `+` | `done` | Finished, or will happen |
| `·` | `-` | `muted` | Kept, or won't run |
| `◎` | `-` | none | A check that was skipped |
| `✗` | `x` | `failure`, or `warning` in a progress row | Failed |
| `–` | `-` | `muted` | Left alone |
| `✎` | `*` | `warning` | Has uncommitted changes |
| `↗` | `>` | `open` | Pull request still open |
| `✕` | `x` | `closed` | Pull request closed |
| `○` | `o` | `muted` | Empty: no commits, outside the scan folders, or no repositories found |
| `→` | `->` | none | Changes to, as in `1 → 2 levels deep` |
| `↑` `↓` | `^` `v` | `hint` | More rows above or below |
| `─` | `-` | `hint` | A rule |
| `[x]` `[~]` `[ ]` | same | `done`, `warning`, `muted` | Checked, kept as it is, unchecked |

## Components

Every screen is built from these parts. Reuse them; don't draw a new kind of
question or row.

- **Question:** `?` in `question`, then the words in bold, wrapped with a
  hanging indent. Once answered, it stays as one line: the `?` in `question`,
  the words plain, and the answer in `selected`.
- **Choice list:** one row per choice, `<letter>  <label>`. The choice in focus
  reads `➤ ` and is all `selected`; the others are indented two spaces and
  plain. A context line under the question is dim.
- **Checklist:** like a choice list, with a box after the marker. The box takes
  its state's colour; the row's text is plain, or `selected` in focus.
- **Hint line:** the last line of a screen, in `hint`, listing keys as
  `Key Action` separated by `  |  `, such as `↑↓  |  Enter  |  Q Quit`.
- **Progress row:** a spinner while the work runs, then one glyph and a short
  result: `✓` in `done`, `◎` plain, `✗` in `warning`. Seconds follow as `· 12s`
  when the step took 2 seconds or more.
- **Target group:** a blank line, the target's name in bold, and its context
  dim after two spaces, such as `Worktrees  194 in 40 repositories`. Context
  too wide for the line wraps under the name. A target with no rows prints
  nothing.
- **Row:** two columns into its group, a glyph, the text, two spaces and dim
  details such as a size. Details too wide for the line go under the text. The
  plan words a row as what will happen (`Remove 4 merged`, `Would remove 4
  merged` in a dry run), and the summary as what happened (`Removed 4 merged`,
  `Kept 161 used in the last 3 days`). A muted glyph makes the text muted. In
  the plan view, an answered row is `done` for yes and dim for no, and the row
  asked about has `➤`.
- **Total:** after the groups, a bold `Total` in the plan or `Freed` in the
  summary, then the size dim after two spaces.
- **Header:** in the plan view and Settings, the screen's name in bold, its
  state after two spaces, and a count on the right, then a rule.
- **Message:** an explanation is dim, a warning yellow, an error red, and a
  confirmation such as `Saved to <path>` green.

## Do's and Don'ts

- Do pick a colour for its meaning in [Colors](#colors). If no role fits, add
  one to `src/style.rs` and to this file, rather than reuse a colour for a new
  meaning.
- Do pair every colour with a glyph or a word, and check the screen with
  `NO_COLOR=1` and with `LANG=C`.
- Do style through `Decision::style` and `Decision::glyph`, so the colour and
  Unicode rules apply everywhere.
- Do style each word or line separately when text will wrap or be measured,
  and measure width without colour codes.
- Don't colour whole paragraphs or plain rows: colour marks what changed state
  or needs the reader.
- Don't use red for anything but a failure, or green for anything that hasn't
  worked or won't happen.
- Don't set background colours, italics or underline.
- Don't bold more than one phrase on a line.
