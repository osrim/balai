# How Mole builds its full-screen menu and in-place scrolling

Research for OSR-696. Facts only, read from source. Nothing was run.

## Sources

- Mole, tag `V1.76.0`, commit `bea2c13846adee95017f175df1fe44d04ee9a80f`
  (<https://github.com/tw93/Mole>). Paths below are relative to that
  repository, in the form `path:line`.
- The Homebrew copy of Mole 1.76.0 on this Mac
  (`/opt/homebrew/Cellar/mole/1.76.0/libexec`). Its `mole` script, its `lib/`
  tree and its `bin/*.sh` scripts are byte-identical to the tag (`diff`). Its `analyze-go` and
  `status-go` are compiled binaries, so the Go facts come from the tag.
- Bubble Tea, tag `v1.3.10`, commit `9edf69c677c7353eca5fae6d3ea3986af39717b7`
  (<https://github.com/charmbracelet/bubbletea>), the version in Mole's
  `go.mod:9`. Cited as `bubbletea/path:line`.

## Summary

- Mole has two separate interface techniques. The home menu and every list
  picker are bash that prints escape codes by hand. Analyze and Status are Go
  programs built on the Bubble Tea library.
- The home menu does not use the alternate screen. It draws from the top-left
  corner of the normal screen and stays there after exit.
- The bash list pickers and the two Go programs do use the alternate screen.
- Bash lists scroll by keeping a `top_index` and a `cursor_pos`, and by
  repainting rows at absolute positions. Go lists keep an `offset` and render
  a slice of the entries on each frame.
- No bash code handles the resize signal. Bash screens pick up a new size on
  the next redraw after a key. The Go programs get a resize message from
  Bubble Tea and redraw at once.

## Which parts are bash and which use a library

| Part | Technique | Evidence |
| --- | --- | --- |
| Home menu (`mo`) | Bash, `printf` escape codes | `mole:163-209`, `mole:211-328` |
| Key reading | Bash `read -n 1`, decoded by hand | `lib/core/ui.sh:379-488` |
| App picker (Uninstall), Slim picker, personal data review | Bash, `lib/ui/menu_paginated.sh` | `lib/ui/app_selector.sh:213`, `bin/slim.sh:736`, `lib/uninstall/review.sh:269` |
| Whitelist picker | Bash, `lib/ui/menu_simple.sh` | `lib/manage/whitelist.sh:17`, `lib/manage/whitelist.sh:504` |
| Installer picker | Bash, its own menu | `bin/installer.sh:420-575` |
| Purge picker | Bash, its own menu | `lib/clean/project.sh:2568-2802` |
| Analyze | Go, Bubble Tea, plus `charmbracelet/x/ansi` for widths | `cmd/analyze/main.go:120`, `cmd/analyze/format.go:173` |
| Status | Go, Bubble Tea and Lip Gloss | `cmd/status/main.go:14-15`, `cmd/status/main.go:308` |

The Go dependencies are `github.com/charmbracelet/bubbletea v1.3.10`,
`github.com/charmbracelet/lipgloss v1.1.0` and
`github.com/charmbracelet/x/ansi v0.12.0` (`go.mod:9-11`). Lip Gloss is
imported only by Status. Analyze colours its text with its own escape code
constants (`cmd/analyze/constants.go:303-310`).

The bash scripts `bin/analyze.sh` and `bin/status.sh` only `exec` the Go
binary (`bin/analyze.sh:9-12`, `bin/status.sh:9-12`).

The only use of terminfo in the bash parts is `tput smcup` and `tput rmcup`
for the alternate screen, and `tput cols`, `tput lines` and `tput colors` for
sizes and colour support (`lib/ui/menu_paginated.sh:7-16`,
`lib/ui/menu_paginated.sh:28-35`, `lib/core/base.sh:2044-2046`). Everything
else is literal escape codes.

## The home menu

### Entering

- `mo` with no arguments runs `check_for_updates`, then
  `interactive_main_menu` (`mole:434-437`).
- The menu saves the terminal settings with `stty -g` when stdin is a
  terminal (`mole:212-215`).
- It hides the cursor with `\033[?25l`, only when stdout is a terminal
  (`mole:246`, `lib/core/ui.sh:28`).
- It reports an "idle" program status with an OSC 7501 sequence
  (`mole:249`, `lib/core/ui.sh:33-37`).
- It does not enter the alternate screen and does not clear the screen. No
  `smcup` or `\033[?1049h` appears in `mole`.
- It does not change the terminal mode with `stty`. Each key read uses
  `read -r -s -n 1`, which reads one key without echo
  (`lib/core/ui.sh:385`).

### What it draws

`show_main_menu` draws one frame (`mole:163-209`):

1. `\033[H` moves the cursor to the top-left corner (`mole:174`).
2. Every line is printed as `\r\033[2K<text>\n`, so each line is erased
   before it is written (`mole:177-205`).
3. A blank line, then the banner: a five-line ASCII "Mole" logo in green with
   the URL and the tagline beside it (`mole:179-181`,
   `lib/manage/update.sh:1127-1136`).
4. The cached update notice, when there is one (`mole:183-188`).
5. Five numbered entries: Clean, Uninstall, Optimize, Analyze, Status, each
   with a short description (`mole:192-196`). The selected entry is cyan with
   an arrow, the others are indented by two spaces
   (`lib/core/ui.sh:537-547`).
6. A grey hint line, only when stdin is a terminal:
   `↑↓  |  Enter  |  M More  |  V Version  |  T TouchID  |  U Update  |  Q Quit`.
   The TouchID hint is left out when Touch ID is already configured, and the
   Update hint when there is no update (`mole:137-149`, `mole:198-206`).
7. `\033[J` erases everything below the frame (`mole:208`).

Inference: because the frame starts at the top-left corner of the normal
screen, it overwrites whatever was visible in the window, and earlier output
that had already scrolled off stays in the scrollback.

### Keys

The loop reads a key with a one-second timeout. On a timeout it loops again
without redrawing, after checking the update notice cache (`mole:251-266`).
After any key it redraws the whole frame (`mole:267`) and discards pending
input (`mole:326`).

| Key | Action | Source |
| --- | --- | --- |
| Up, `k`, `K` | Move up, stops at entry 1 | `mole:270`, `lib/core/ui.sh:406`, `lib/core/ui.sh:467` |
| Down, `j`, `J` | Move down, stops at entry 5 | `mole:271`, `lib/core/ui.sh:407`, `lib/core/ui.sh:466` |
| Enter | Launch the selected entry | `mole:272-280` |
| `1` to `5` | Launch that entry directly | `mole:281-295` |
| `m`, `M` | Clear the screen, print help, exit | `mole:296-302` |
| `v`, `V` | Clear the screen, print version, exit | `mole:303-309` |
| `t`, `T` | `exec` the Touch ID script | `mole:310-314` |
| `u`, `U` | Clear the screen and update, only when an update is known | `mole:315-322` |
| `q`, `Q`, Ctrl-C byte, Esc alone, end of input | Quit | `mole:323`, `lib/core/ui.sh:390-393`, `lib/core/ui.sh:399-400`, `lib/core/ui.sh:460`, `lib/core/ui.sh:482` |

Esc is told apart from an arrow key by waiting up to one second for the next
byte (`lib/core/ui.sh:397-400`). The selection does not wrap around. There is
no mouse support: no mouse reporting sequence is sent anywhere in the bash
parts (the only `\033[?` sequences are the cursor ones,
`lib/core/ui.sh:28-29`).

### Leaving

- Quit and the `INT` trap both run `cleanup_and_exit`: restore the saved
  `stty` settings, show the cursor, clear the program status, `exit 0`
  (`mole:229-237`, `mole:245`).
- The frame is not erased on quit. Inference: the logo, the entries and the
  hint line stay on the normal screen, and the shell prompt appears below
  them.
- Launching an entry shows the cursor, discards pending input for 0.1
  seconds, and calls `run_mole_command` (`mole:239-243`). That function ends
  with `exec` or `exit`, so the menu process never returns to the menu after
  a command (`lib/manage/update.sh:1032-1034`,
  `lib/manage/update.sh:1123`).

## Lists longer than the screen, in bash

### The paginated menu (`lib/ui/menu_paginated.sh`)

Used by the Uninstall app picker, Slim and the personal data review.

Setup and teardown:

- Saves the terminal settings with `stty -g`
  (`lib/ui/menu_paginated.sh:235-238`).
- Saves the caller's `EXIT`, `INT` and `TERM` traps and installs its own
  (`lib/ui/menu_paginated.sh:256-259`, `lib/ui/menu_paginated.sh:287-288`).
- Sets `stty -echo -icanon intr ^C` (`lib/ui/menu_paginated.sh:291`).
- Enters the alternate screen with `tput smcup`, clears it with
  `\033[2J\033[H`, and hides the cursor
  (`lib/ui/menu_paginated.sh:292-299`). `tput smcup` runs only when stdout is
  a terminal (`lib/ui/menu_paginated.sh:7-11`).
- A caller can own the alternate screen by setting
  `MOLE_MANAGED_ALT_SCREEN=1`. The menu then neither enters nor leaves it
  (`lib/ui/menu_paginated.sh:79-82`, `lib/ui/menu_paginated.sh:247-249`).
  Uninstall does this to keep its scan and its picker on one alternate
  screen (`bin/uninstall.sh:1738-1745`).
- On exit it shows the cursor, restores `stty` (falling back to
  `stty sane`), leaves the alternate screen with `tput rmcup`, and restores
  the caller's traps (`lib/ui/menu_paginated.sh:240-250`,
  `lib/ui/menu_paginated.sh:265-278`). Ctrl-C does the same, then exits with
  130 (`lib/ui/menu_paginated.sh:282-285`).

Layout and page size:

- Row 1 is the header (title and "n/total selected"), row 2 is blank, items
  start at row 3, then a blank row and the key hints
  (`lib/ui/menu_paginated.sh:506-531`, `lib/ui/menu_paginated.sh:895`).
- Items per page is the terminal height minus 4 fixed rows and the measured
  number of hint rows, clamped to between 1 and 50
  (`lib/ui/menu_paginated.sh:41-55`, `lib/ui/menu_paginated.sh:630-635`).
- The height comes from `stty size < /dev/tty`, then `tput lines`, then 24
  (`lib/ui/menu_paginated.sh:19-38`).
- The hint line drops optional hints in a fixed order until it fits the
  width, then wraps at separators. The keys stay active when their hint is
  dropped (`lib/ui/menu_paginated.sh:610-625`,
  `lib/ui/menu_paginated.sh:314-337`).

Scrolling:

- State is `top_index` (first visible item) and `cursor_pos` (row of the
  cursor inside the window) (`lib/ui/menu_paginated.sh:92-93`).
- A full redraw moves the cursor home, prints the header, the visible slice,
  blank lines for unused slots, the hints, and `\033[J`
  (`lib/ui/menu_paginated.sh:629-681`). It never clears the whole screen.
- Up and Down inside the window repaint only two rows. The code moves to
  each row with `\033[<row>;1H` and rewrites it
  (`lib/ui/menu_paginated.sh:724-743`, `lib/ui/menu_paginated.sh:779-798`).
- Up at the first row or Down at the last row moves `top_index` by one and
  repaints all visible rows in place, so the list scrolls one line at a time
  (`lib/ui/menu_paginated.sh:744-766`, `lib/ui/menu_paginated.sh:799-826`).
- Left and Right (also `h` and `l`) move `top_index` by a whole page. The
  last page is aligned so it is full (`lib/ui/menu_paginated.sh:851-875`).
- Home or `gg` goes to the top, End or `G` to the bottom
  (`lib/ui/menu_paginated.sh:831-850`, `lib/core/ui.sh:410-411`,
  `lib/core/ui.sh:470-474`).
- Space toggles the item and repaints the header and that one row
  (`lib/ui/menu_paginated.sh:876-904`).
- There is no scrollbar and no position indicator in this menu. The header
  shows only the selected count (`lib/ui/menu_paginated.sh:530`).

Other keys: `/` opens a search field that filters the list, Esc or `q`
clears an applied search before it cancels, `s` cycles the sort, `o`
reverses it, `a` selects all where the caller allows it, Enter confirms
(`lib/ui/menu_paginated.sh:706-720`, `lib/ui/menu_paginated.sh:906-997`,
`lib/ui/menu_paginated.sh:1024-1095`).

The loop reads with a one-second timeout so that signals are handled while
idle (`lib/ui/menu_paginated.sh:693-697`). After most keys it discards
pending input. The source comment names mouse wheel events as the reason
(`lib/ui/menu_paginated.sh:1099-1112`). Inference: the wheel reaches the menu
as arrow keys sent by the terminal in the alternate screen, since Mole
enables no mouse reporting.

### The simple menu (`lib/ui/menu_simple.sh`)

Used by the whitelist picker. Same setup and teardown as the paginated menu
(`lib/ui/menu_simple.sh:88-150`), except that its `tput smcup` has no
terminal check (`lib/ui/menu_simple.sh:7-8`).

- Items per page is the terminal height minus 6, clamped to between 1 and 50
  (`lib/ui/menu_simple.sh:33-47`).
- It redraws the whole frame after every key, from the home position, line
  by line (`lib/ui/menu_simple.sh:166-236`, `lib/ui/menu_simple.sh:239-241`).
- Up and Down scroll one line at the window edges
  (`lib/ui/menu_simple.sh:248-278`). Left and Right do nothing
  (`lib/ui/menu_simple.sh:299-305`).

### Installer and Purge pickers

- Installer enters the alternate screen for the scan and the picker, and
  leaves it before the deletion "so confirmation and results are on main
  screen" (`bin/installer.sh:878-884`, `bin/installer.sh:940-944`). Its page
  size is the height minus 6, between 3 and 50 (`bin/installer.sh:428-449`).
- Purge draws its picker on the normal screen: it clears the screen and
  draws from the home position, with no `smcup`
  (`lib/clean/project.sh:2795-2800`, `lib/clean/project.sh:2600`). It shows a
  position indicator `[n/total]` when the list is longer than a page
  (`lib/clean/project.sh:2606-2611`).

## Lists longer than the screen, in Go

### Analyze

- The program starts with `tea.NewProgram(m, tea.WithAltScreen())`
  (`cmd/analyze/main.go:120`). No other program option is set, so there is
  no mouse support.
- Bubble Tea calls `View()` and paints the returned string. `View()` builds
  the whole frame as one string on every update (`cmd/analyze/view.go:15-17`,
  `cmd/analyze/view.go:429`).
- The visible row count is the terminal height minus 6 (minus 5 for the
  large files view), clamped to between 1 and 30. It is 12 while the height
  is unknown (`cmd/analyze/view.go:737-757`, `cmd/analyze/constants.go:17`).
- The model keeps `selected` and `offset`. The view renders
  `entries[offset : offset+viewport]` (`cmd/analyze/view.go:324-329`). The
  large files view does the same with `largeOffset`
  (`cmd/analyze/view.go:186-188`).
- After each move, `adjustScrollOffset` keeps the selection inside the
  window with a margin of a quarter of the window, at most 4 rows, so the
  list starts to scroll before the cursor reaches the edge
  (`cmd/analyze/model.go:371-389`, `cmd/analyze/model.go:407`).
- Up, `k`, Down and `j` move one row. Page Up and Page Down move half a
  window (`cmd/analyze/update.go:786-817`).
- The overview screen never scrolls: its offset is always 0
  (`cmd/analyze/model.go:436-439`).
- Other keys: Enter, Right or `l` opens a directory, `b`, Left, `h` or Esc
  goes back, `r` refreshes, `t` toggles large files, `/` filters, `o` opens,
  `f` reveals in Finder, `q`, `Q` or Ctrl-C quits
  (`cmd/analyze/update.go:755-785`, `cmd/analyze/update.go:818-830`,
  `cmd/analyze/update.go:895-926`, `cmd/analyze/update.go:935`,
  `cmd/analyze/update.go:981`).
- The footer drops hints by priority until the line fits the width
  (`cmd/analyze/view.go:592-620`).

### Status

- The program starts with `tea.NewProgram(newModel(), tea.WithAltScreen())`
  (`cmd/status/main.go:308`).
- Status has no scrolling list. It renders one dashboard frame, refreshed
  every second (`cmd/status/main.go:19`, `cmd/status/main.go:163-237`).
- The frame is padded with blank lines up to the terminal height, so each
  frame overwrites the whole screen (`cmd/status/main.go:68-81`,
  `cmd/status/main.go:236`).
- Keys: `q`, Esc or Ctrl-C quits, `k` toggles the mascot, `c` cycles the
  number of CPU cores shown (`cmd/status/main.go:115-129`).

### What Bubble Tea does for both

- On start it puts the terminal in raw mode, hides the cursor, switches to
  the alternate screen, erases it, and moves the cursor home
  (`bubbletea/tty_unix.go:15-23`, `bubbletea/tty.go:35`,
  `bubbletea/tea.go:658-659`, `bubbletea/standard_renderer.go:341-359`).
- On exit it shows the cursor, leaves the alternate screen, and restores the
  terminal state (`bubbletea/tea.go:835`, `bubbletea/tty.go:41-60`).
- In the alternate screen each frame is painted from the home position
  (`bubbletea/standard_renderer.go:173-175`).

## What stays in the scrollback

Statements about what a terminal keeps are inferences from the escape codes
sent. They were not observed in a terminal.

| Screen | What the source does | Inference |
| --- | --- | --- |
| Home menu, quit | Draws on the normal screen, never erases (`mole:174-208`, `mole:229-237`) | The menu stays visible above the prompt |
| Home menu, launch Clean | Clean sends `\033[2J\033[H` when stdout is a terminal, then prints plain lines (`bin/clean.sh:1718-1721`) | The menu is erased, Clean's output stays in the scrollback |
| Home menu, launch Optimize | Optimize sends `\033[2J\033[H` when stdout is a terminal (`bin/optimize.sh:242-244`, `lib/core/ui.sh:27`) | Same as Clean |
| Uninstall | Scan and picker in the alternate screen, then `rmcup`, then two clears of the normal screen, then plain output (`bin/uninstall.sh:1738-1755`, `bin/uninstall.sh:2357-2360`) | The picker leaves nothing, the removal report stays |
| Installer | Picker in the alternate screen, `rmcup` before deletion (`bin/installer.sh:940-944`) | The picker leaves nothing, the results stay |
| Purge | Picker on the normal screen after a clear (`lib/clean/project.sh:2795-2797`) | The last picker frame can stay visible |
| Analyze, Status | Alternate screen for the whole run (`cmd/analyze/main.go:120`, `cmd/status/main.go:308`) | Nothing stays |

After an interactive command ends without a signal, the launcher prints the
update notice, if any, on stderr on the normal screen
(`lib/manage/update.sh:1118-1122`).

## Resize

Bash:

- No bash file traps `WINCH` (a search of the repository outside `tests/`
  finds no match).
- The home menu never reads the terminal size. It redraws only after a key
  or when the update notice changes (`mole:251-267`).
- The paginated menu recomputes the page size at each full redraw
  (`lib/ui/menu_paginated.sh:635`). A full redraw happens only after a key
  that asks for one. The idle tick does not redraw
  (`lib/ui/menu_paginated.sh:687-697`). The two-row repaint for Up and Down
  uses the page size from the last full redraw
  (`lib/ui/menu_paginated.sh:733-741`).
- The simple menu recomputes the page size on every redraw, which is after
  every key (`lib/ui/menu_simple.sh:167-168`).
- The Purge picker recomputes height and width on every redraw, keeps the
  same item focused, and checks the size again before it accepts Enter
  (`lib/clean/project.sh:2568-2596`, `lib/clean/project.sh:2860-2867`).

Go:

- Bubble Tea listens for `SIGWINCH`, reads the new size, and sends a
  `WindowSizeMsg`. It also sends one at start
  (`bubbletea/signals_unix.go:15-32`, `bubbletea/tty.go:121-140`,
  `bubbletea/tea.go:318-323`). Its renderer repaints on that message
  (`bubbletea/standard_renderer.go:630-635`).
- Analyze and Status store the width and height from the message
  (`cmd/analyze/update.go:386-389`, `cmd/status/main.go:130-133`). The next
  `View()` call lays out for the new size.

## Too-small terminal

- Home menu: no size check. The frame is printed as is.
- Paginated and simple menus: no message. The page shrinks to a minimum of
  one item (`lib/ui/menu_paginated.sh:48-49`, `lib/ui/menu_simple.sh:40-41`).
- Installer picker: minimum of three items per page
  (`bin/installer.sh:442-443`).
- Purge picker: below 30 columns or 13 rows it replaces the menu with
  "Resize to 30 columns, 13 rows" and "Q Quit", and ignores every key except
  quit (`lib/clean/project.sh:2440-2443`, `lib/clean/project.sh:2574-2577`,
  `lib/clean/project.sh:2803-2804`).
- Analyze: no message. The list shrinks to a minimum of one row
  (`cmd/analyze/view.go:749-751`). When a frame has more lines than the
  terminal, Bubble Tea drops lines from the top of the frame
  (`bubbletea/standard_renderer.go:182-188`).
- Status: it first lists fewer CPU cores until the frame fits. When it still
  does not fit it shows "Terminal too small. Enlarge the window to view
  status." (`cmd/status/main.go:216-227`, `cmd/status/view.go:17-23`). The
  key hints appear only when spare rows remain
  (`cmd/status/main.go:228-235`). At 80 columns or fewer the cards stack in
  one column, otherwise they use two (`cmd/status/main.go:183-202`).

## Without a terminal

- Colours are empty strings when `NO_COLOR` is set, when `TERM` is `dumb`,
  or when stdout is not a terminal (`lib/core/base.sh:33-40`).
- Launcher: when stdin, stdout or stderr is not a terminal,
  `run_mole_command` does a plain `exec` of the command with no status
  report and no update notice (`lib/manage/update.sh:1032-1034`).
- Home menu: there is no terminal check before it starts (`mole:434-437`).
  The hint line is left out when stdin is not a terminal (`mole:198`). The
  cursor and line escape codes are still printed (`mole:174-208`). When stdin
  is at end of input, the first read returns Quit and the menu exits with 0
  (`lib/core/ui.sh:385-393`, `mole:323`).
- Clean: clears the screen only when stdout is a terminal
  (`bin/clean.sh:1718-1720`). When stdin is not a terminal it prints
  "Running in non-interactive mode" and proceeds without prompts
  (`bin/clean.sh:1767-1787`).
- Installer: without a terminal on stdin or stdout it lists the files and
  prints "Run mo installer in a terminal to choose files."
  (`bin/installer.sh:914-929`).
- Status: when stdout is not a character device it prints one JSON snapshot
  instead of the dashboard (`cmd/status/main.go:36-48`,
  `cmd/status/main.go:399-403`).
- Analyze: only the `--json` flag selects the plain output
  (`cmd/analyze/main.go:78-82`). Otherwise it starts the Bubble Tea program.
  When stdin is not a terminal, Bubble Tea opens `/dev/tty` for input, and
  returns an error when that fails (`bubbletea/tea.go:594-613`,
  `bubbletea/tty_unix.go:32-37`). Analyze then prints "analyzer error" and
  exits with 1 (`cmd/analyze/main.go:126-129`).

## Not verified

- Nothing was run. Every statement about what the terminal shows or keeps in
  its scrollback is an inference from the escape codes in the source. The
  result of `\033[2J` and of `rmcup` on the scrollback differs between
  terminal emulators.
- How the mouse wheel reaches the bash menus. The source only says pending
  wheel events are discarded.
- That the Homebrew `analyze-go` and `status-go` binaries were built from
  tag `V1.76.0` with Bubble Tea v1.3.10. Only the bash files were compared
  with the tag.
- The Installer and Purge pickers were read only for their screen handling,
  page size and size checks, not for their full key lists.
- Whether Analyze has number-key shortcuts. A narrow search found none, and
  the key handler was not read end to end.
