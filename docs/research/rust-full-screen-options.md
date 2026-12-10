# Rust options for a full-screen terminal interface

Research for OSR-697, under the map OSR-692 (Full-screen interface). This page
lists the options balai has to draw a full-screen interface in Rust and what
each one costs. It states facts and recommends nothing: the choice belongs to
the ticket "Which library draws the full screen".

All versions, dates, and measurements are as of December 10, 2026.

## How to read the sources

Each fact names its source. The sources are of four kinds:

- **Crate source:** a path such as `crossterm-0.29.0/src/event.rs:550` is a file
  and line inside the published crate. You can browse it at
  `https://docs.rs/crate/<name>/<version>/source/`, or in
  `~/.cargo/registry/src/` after a build.
- **crates.io:** versions, release dates, declared minimum Rust version, and
  licence come from `https://crates.io/api/v1/crates/<name>`.
- **balai:** a path such as `src/main.rs:351` is a file and line in this
  repository at commit `035c283`.
- **Measured:** a number or behavior measured for this page. The method is in
  [How the measurements were made](#how-the-measurements-were-made).

A sentence marked **Inference** is a conclusion drawn from the facts around it,
not something a source states.

## What balai has today

- balai depends on `anstyle`, `anyhow`, `clap`, `console`, `rustix`, `serde`,
  `signal-hook`, and `toml`. It declares Rust 1.89 and edition 2024
  (`Cargo.toml:4-19`). `console` is pinned to `=0.16.6`. `mise.toml:5` pins the
  toolchain to Rust 1.100.1.
- The normal dependency tree on macOS arm64 holds 34 third-party crates
  (measured with `cargo tree -e normal`).
- `Screen` owns stdout and stderr, each with a colour and glyph `Decision`, and
  one optional live line (`src/screen.rs:55-59`). Everything balai prints goes
  through the `Render` trait, which writes styles only when the decision turns
  colour on (`src/screen.rs:10-12`).
- `term::decide` turns colour and Unicode glyphs on or off from `NO_COLOR`,
  `CLICOLOR_FORCE`, `CLICOLOR`, `TERM`, the locale, and whether the stream is a
  terminal (`src/term.rs:102-118`).
- Questions are drawn on stderr. `Terminal::ask` saves the cursor, redraws the
  question after each key with `ESC 8` and `ESC [J`, and leaves the answered
  line in the scrollback (`src/main.rs:305-348`, `src/main.rs:359-361`).
- Keys come from `console::Term::stderr().read_key_raw()`
  (`src/main.rs:351-357`). `console` enters raw mode for one key and restores
  the terminal modes after it (`console-0.16.6/src/unix_term.rs:343-354`). It
  reads stdin when stdin is a terminal, and `/dev/tty` otherwise
  (`console-0.16.6/src/unix_term.rs:87-99`).
- The question logic is separate from the drawing: a `Field` takes a
  `console::Key` and returns lines of text (`src/question.rs:21-26`).
- The live line is one line on stderr, redrawn with `\r` and `ESC [K` by a
  ticker thread (`src/progress.rs:17-21`, `src/screen.rs:71-84`).
- `balai clean --dry-run` prints the plan with `screen.print` and needs no
  terminal (`src/main.rs:103-121`). An interactive run requires stdin and
  stderr to be terminals and a `TERM` that can move the cursor
  (`src/main.rs:122`, `src/main.rs:151-170`).
- Signals: `detached::end_calls_on_interrupt` registers SIGINT, SIGTERM, and
  SIGHUP with `signal-hook`. On a signal, a thread kills the running `git` and
  `gh` calls and then ends balai with
  `signal_hook::low_level::emulate_default_handler` (`src/detached.rs:23`,
  `src/detached.rs:67-82`, `src/detached.rs:110-113`). Nothing in that path
  writes to the terminal.
- Ctrl-C at a question arrives as `Key::CtrlC`, because the terminal is in raw
  mode for that key. The field returns `Pressed::Stopped`, the run ends with
  `Interrupted`, and balai exits with status 130 (`src/question.rs:44`,
  `src/main.rs:59`, `src/main.rs:132-143`).
- Tests: `assert_snapshot` compares a string with a file in `tests/snapshots/`
  and rewrites it when `UPDATE_SNAPSHOTS=1` (`src/test_support.rs:594-616`).
  The pty harness opens a pseudo-terminal with `rustix`
  (`tests/pty/mod.rs:44-62`) and replays the output through its own small
  terminal emulator. That emulator knows `ESC 7`, `ESC 8`, and the CSI
  sequences `m`, `A`, `B`, `C`, `D`, `K`, `J`, `?25h`, and `?25l`, and panics
  on any other sequence (`tests/pty/screen.rs:3`, `tests/pty/screen.rs:68-102`).

## The options

The options fall into three groups:

- **A widget library on a terminal library:** `ratatui` with `crossterm`,
  `termion`, `termina`, or `termwiz`; `cursive`; `iocraft`.
- **A terminal library alone,** with balai drawing every cell: `crossterm`,
  `termion`, `termina`.
- **By hand** on the crates balai already has.

`ratatui` does not read input. Its own documentation reads events through the
backend crate (`ratatui-0.30.2/src/init.rs:67-78`). Every `ratatui` row below
gets its raw mode, keys, mouse, and resize events from the backend.

### What each option gives

| Option | Alternate screen | Raw mode | Keys | Mouse | Resize event | Scrolling list | Wide and combining characters |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `ratatui` + `crossterm` | Yes, `ratatui::init` | Yes, `ratatui::init` | Yes | Yes, opt in | Yes, `Event::Resize` | `List` + `ListState`, `Table`, `Scrollbar` | Per grapheme, width from `unicode-width` 0.2 |
| `ratatui` + `termion` | Yes, RAII guard | Yes, RAII guard | Yes | Yes, opt in | No | Same widgets | Same as above |
| `ratatui` + `termina` | Yes, the app writes mode 1049 | Yes | Yes | Yes, the app writes the mode | Yes, `Event::WindowResized` | Same widgets | Same as above |
| `ratatui` + `termwiz` | Yes, `TermwizBackend::new` | Yes, `TermwizBackend::new` | Yes | Yes | Yes, `InputEvent::Resized` | Same widgets | Same as above |
| `cursive` | Yes | Yes | Yes | Yes, on by default | Yes, `Event::WindowResize` | `SelectView`, `ScrollView` | Uses `unicode-width` 0.1 and `unicode-segmentation`; not read further |
| `iocraft` | Yes, `.fullscreen()` | Yes | Yes | Yes, on by default in full screen | Yes, `TerminalEvent::Resize` | `ScrollView` | Uses `unicode-width` 0.1 and `unicode-segmentation`; not read further |
| `crossterm` alone | Yes, a command | Yes | Yes | Yes, opt in | Yes | None, balai writes it | None, balai measures with `console` |
| `termion` alone | Yes, RAII guard | Yes, RAII guard | Yes | Yes, opt in | No | None | None |
| `termina` alone | Yes, the app writes mode 1049 | Yes | Yes | Yes, the app writes the mode | Yes | None | None |
| By hand (`console`, `rustix`, `anstyle`) | No API, balai writes `ESC [?1049h` | Per key in `console`, or `rustix::termios` | Yes, `console::Key` | No | No, needs SIGWINCH through `signal-hook` | None | `console::measure_text_width` and `truncate_str` |

Sources for this table are in the section of each option.

### What each option adds

"New crates" counts the crates added to balai's normal dependency tree on
macOS arm64, on top of balai's own `Cargo.lock`. The number in parentheses
includes build dependencies. "Sample binary" is a release build of a small
program that shows a scrolling list of 200 items, before and after `strip`.

| Option | Version | New crates | Sample binary, bytes (stripped) | Declared minimum Rust | Builds on 1.89.0 | Licence | Latest release |
| --- | --- | --- | --- | --- | --- | --- | --- |
| By hand | none new | 0 | 498,144 (394,744) | n/a | Yes | n/a | n/a |
| `termion` alone | 4.0.6 | 2 | 487,184 (377,888) | none | Yes | MIT | 2025-11-21 |
| `termina` alone | 0.4.0 | 8 | not built | 1.71 | not built | MIT OR MPL-2.0 | 2026-08-31 |
| `crossterm` alone, `events` feature only | 0.29.0 | 13 | 600,416 (468,608) | 1.63.0 | Yes | MIT | 2025-04-05 |
| `crossterm` alone, default features | 0.29.0 | 18 (20) | not built | 1.63.0 | not built | MIT | 2025-04-05 |
| `ratatui` + `termion` | 0.30.2 | 35 | 773,248 (603,312) | 1.88.0 | Yes | MIT | 2026-06-19 |
| `ratatui-core` + `ratatui-widgets`, own backend | 0.1.2, 0.3.2 | 36 | not built | 1.88.0 | not built | MIT | 2026-06-19 |
| `ratatui` + `termina` | 0.30.2, `ratatui-termina` 0.1.0 | 40 | 753,936 (603,632) | 1.88.0 | Yes | MIT | 2026-06-19 |
| `ratatui` + `crossterm`, no default features | 0.30.2 | 48 (50) | 788,128 (622,936) | 1.88.0 | Yes | MIT | 2026-06-19 |
| `ratatui` + `crossterm`, default features | 0.30.2 | 56 (58) | 787,952 (622,928) | 1.88.0 | Yes | MIT | 2026-06-19 |
| `iocraft` | 0.9.7 | 47 (51) | 2,973,632 (2,292,032) | none | Yes | MIT OR Apache-2.0 | 2026-12-08 |
| `cursive` | 0.21.1 | 52 (54) | 1,032,000 (792,672) | none (`cursive_core`: 1.70) | Yes | MIT | 2024-08-03 |
| `ratatui` + `termwiz` | 0.30.2, `termwiz` 0.23.3 | 103 (112) | 1,853,856 (1,430,336) | 1.88.0 | Yes | MIT | 2026-06-19 |

For scale, a `println!("hello")` program built the same way is 435,808 bytes
(342,920 stripped). The licence column is the licence of the named crate only.

Versions, dates, minimum Rust versions, and licences: crates.io. Crate counts,
binary sizes, and the 1.89.0 builds: measured.

## `ratatui` with `crossterm`

`ratatui` 0.30.2 is split into `ratatui-core`, `ratatui-widgets`, and one crate
per backend. Its default features turn on the `crossterm` backend
(`ratatui-0.30.2/Cargo.toml:74-80`).

### What it gives

- **Alternate screen and raw mode:** `ratatui::init` enables raw mode, enters
  the alternate screen, and returns a `Terminal` that draws on stdout
  (`ratatui-0.30.2/src/init.rs:397-403`). `ratatui::restore` disables raw mode
  and leaves the alternate screen (`ratatui-0.30.2/src/init.rs:554-560`).
  `ratatui::run` wraps a closure between the two
  (`ratatui-0.30.2/src/init.rs:318-326`).
- **Another stream:** `CrosstermBackend<W: Write>` takes any writer
  (`ratatui-crossterm-0.1.2/src/lib.rs:160`, `:185`), so a `Terminal` can draw
  on stderr. The `init` helpers always use stdout.
- **Keys, mouse, and resize:** `crossterm::event::read` returns an `Event` with
  `Key`, `Mouse`, `Paste`, `Resize`, and focus variants
  (`crossterm-0.29.0/src/event.rs:249`, `:550-565`). Mouse reports need the
  `EnableMouseCapture` command (`crossterm-0.29.0/src/event.rs:318`).
- **Where input comes from:** `crossterm` reads stdin when stdin is a terminal,
  and opens `/dev/tty` otherwise
  (`crossterm-0.29.0/src/terminal/sys/file_descriptor.rs:141-154`). This is the
  same rule `console` uses.
- **Resizing:** `crossterm` registers SIGWINCH through `signal-hook-mio`
  (`crossterm-0.29.0/src/event/source/unix/mio.rs:48`). `Terminal::draw` calls
  `autoresize`, which asks the backend for its size and clears and resizes the
  buffers when it changed
  (`ratatui-core-0.1.2/src/terminal/resize.rs:57-73`). Measured: after a resize
  the sample redrew without any code for it beyond the event loop.
- **Scrolling lists:** `List` with `ListState` keeps a selection and an offset,
  with `select_next`, `select_previous`, `scroll_down_by`, and `scroll_up_by`
  (`ratatui-widgets-0.3.2/src/list.rs:109`,
  `ratatui-widgets-0.3.2/src/list/state.rs:45`, `:177`, `:195`, `:248`, `:267`).
  `Table` has the same state functions
  (`ratatui-widgets-0.3.2/src/table/state.rs:336-494`). `Scrollbar` draws a
  scroll bar (`ratatui-widgets-0.3.2/src/scrollbar.rs:83`).
- **Wide and combining characters:** `Buffer::set_stringn` splits text into
  grapheme clusters, drops control characters and zero-width graphemes, and
  blanks the cells a wide grapheme covers
  (`ratatui-core-0.1.2/src/buffer/buffer.rs:332-370`). Widths come from
  `unicode-width` 0.2.3, the same version `console` uses in balai's tree
  (measured from the resolved tree).

### What it adds

- 56 new crates with default features, 48 with only the `crossterm` feature.
  The largest groups are `ratatui`'s own five crates, `crossterm` with `mio`,
  `parking_lot`, and `signal-hook-mio`, and proc-macro crates (`darling`,
  `strum_macros`, `derive_more`, `thiserror-impl`, `syn` 2). Measured.
- A second `signal-hook`: `crossterm` 0.29.0 requires `signal-hook` 0.3
  (`crossterm-0.29.0/Cargo.toml:221-222`), and balai uses 0.4.6. Both versions
  resolve to one `signal-hook-registry` 1.4.8 (measured from the resolved
  tree). A second `syn` (2.0 next to balai's 3.0) also appears.
- `crossterm` uses `rustix` 1 by default, the version balai already has. Its
  `libc` code path is behind a feature that is off by default
  (`crossterm-0.29.0/Cargo.toml:48-55`, `:212-219`).
- Minimum Rust 1.88.0 for `ratatui` 0.30.1 and later, and 1.63.0 for
  `crossterm` (crates.io). Edition 2024.
- Release cadence: `ratatui` 0.30.0 on 2025-12-26, 0.30.1 on 2026-06-05, 0.30.2
  on 2026-06-19; the repository's last commit is from 2026-12-08. `crossterm`
  0.28.1 on 2024-08-01 and 0.29.0 on 2025-04-05, with no release since; the
  repository's last commit is from 2026-12-10 (crates.io, GitHub API).

### How it is tested

- `TestBackend` renders into a memory buffer
  (`ratatui-core-0.1.2/src/backend/test.rs:13-37`). `assert_buffer_lines`
  compares it with expected lines (`:199`), and its `Display` implementation
  prints the buffer as text (`:239`). The printed view holds the symbols of the
  cells, not their styles (`:45-67`).
- The ratatui site has a recipe,
  [Testing with insta snapshots](https://ratatui.rs/recipes/testing/snapshots/),
  that snapshots the `TestBackend` with the `insta` crate. `insta` would be a
  new dev-dependency.
- **Inference:** the `Display` output of `TestBackend` is a string, so balai's
  own `assert_snapshot` (`src/test_support.rs:595`) can compare it with a file
  in `tests/snapshots/` without `insta`. Styles need a separate assertion on
  the `Buffer`.
- **Inference:** the pty harness needs a larger emulator. `ratatui` draws with
  absolute cursor positions and writes mode 1049, and
  `tests/pty/screen.rs:84-101` knows neither.

### How it fits balai's code

- `ratatui` draws a full frame into a `Buffer` on each `draw` call and writes
  only the changed cells. balai's `Render` trait writes a stream of text with
  `fmt::Formatter` (`src/screen.rs:10-12`). **Inference:** the two models do
  not share code directly. A full-screen view either re-implements each
  `Render` as a widget, or renders the existing text into a string and places
  it in a `Paragraph`, in which case the `anstyle` escape codes must be
  converted or left out, because `set_stringn` drops control characters.
- `Field::press` takes a `console::Key` (`src/question.rs:23`). `crossterm`
  delivers `KeyEvent`. **Inference:** either the fields move to the `crossterm`
  type, or a small mapping converts between the two.
- The plain-text path (`--dry-run`, `--unattended`, piped output) does not
  pass through `ratatui`. Nothing in `ratatui` runs unless a `Terminal` is
  created.

### Restoring the terminal

- **Panic:** every `init` function installs a panic hook that calls `restore`
  and then the previous hook (`ratatui-0.30.2/src/init.rs:566-571`). This was
  read from source, not run.
- **Drop:** `Terminal` shows the cursor again on drop and does nothing else
  (`ratatui-core-0.1.2/src/terminal.rs:473-487`). Leaving raw mode and the
  alternate screen is the job of `restore`.
- **Ctrl-C:** raw mode turns signal generation off, so Ctrl-C arrives as a key
  event. Measured: the sample, which does not handle that key, kept running.
- **SIGINT, SIGTERM, SIGHUP from outside:** neither crate handles them.
  Measured: the sample died by the signal with the terminal still in raw mode
  and on the alternate screen. `crossterm` registers only SIGWINCH.
- **Inference:** next to balai's handler, `detached::end_by`
  (`src/detached.rs:110-113`) is where a `ratatui::restore()` call would have
  to go, before `emulate_default_handler`. `disable_raw_mode` takes a
  `parking_lot` mutex (`crossterm-0.29.0/src/terminal/sys/unix.rs:160-169`);
  `end_by` runs on a normal thread, not inside the signal handler, so taking a
  lock there is allowed.

## `ratatui` with another backend

The widgets, the buffer, `TestBackend`, and the Unicode handling are the same
as in the previous section. Only the terminal layer changes. `ratatui::init`,
`restore`, `run`, and the panic hook exist only with the `crossterm` feature
(`ratatui-0.30.2/src/lib.rs:496-521`), so with the other backends the
application writes its own setup, cleanup, and panic hook.

### `termion`

- `termion` 4.0.6 depends on `libc` and `numtoa` only
  (`termion-4.0.6/Cargo.toml:110-114`). It is Unix only.
- Raw mode and the alternate screen are guards that restore on drop
  (`termion-4.0.6/src/raw.rs:39-48`, `termion-4.0.6/src/screen.rs:49-67`).
  Mouse reports come through `MouseTerminal`
  (`termion-4.0.6/src/input.rs:197`).
- Its `Event` has `Key`, `Mouse`, and `Unsupported`, and no resize variant
  (`termion-4.0.6/src/event.rs:12-19`). Measured: after a resize the sample did
  not redraw until the next key. A resize event needs SIGWINCH registered
  separately, for example with `signal-hook`.
- Keys are read with a blocking iterator over stdin
  (`termion-4.0.6/src/input.rs:111`). `async_stdin` reads on a second thread
  (`termion-4.0.6/src/async.rs:45`).
- Declares no minimum Rust version. Releases: 4.0.5 on 2025-03-31 and 4.0.6 on
  2025-11-21, which is also the last commit in its GitLab repository
  (crates.io, GitLab API).
- Measured: the guards did not run on SIGINT, SIGTERM, or SIGHUP, so the
  terminal stayed in raw mode on the alternate screen.

### `termina`

- `termina` is the terminal library of the Helix editor. Version 0.4.0 depends
  on `bitflags`, `parking_lot`, `rustix` 1, and `signal-hook` 0.3
  (`termina-0.4.0/Cargo.toml:63-89`).
- `ratatui-termina` has one release, 0.1.0 from 2026-06-19, and requires
  `termina` 0.3, which resolves to 0.3.3 and not to 0.4.0
  (`ratatui-termina-0.1.0/Cargo.toml:86-87`, measured).
- The backend does not enter raw mode or the alternate screen; the application
  does both with `termina` (`ratatui-termina-0.1.0/src/lib.rs:19-22`).
- Reading events needs the wrapped terminal, and `TerminaBackend::terminal` is
  behind the `unstable-backend-writer` feature
  (`ratatui-termina-0.1.0/src/lib.rs:98-105`). Measured: the sample did not
  compile without that feature.
- `termina` has `Event::WindowResized` (`termina-0.4.0/src/event.rs:69`), a
  panic hook helper (`termina-0.4.0/src/terminal.rs:130-139`), and a `Drop`
  that returns to cooked mode (`termina-0.4.0/src/terminal/unix.rs:236-243`).
- Releases of `termina`: six in 2026, the latest 0.4.0 on 2026-08-31, which is
  also the repository's last commit (crates.io, GitHub API).

### `termwiz`

- `termwiz` 0.23.3 is the terminal library of WezTerm. It adds 73 crates alone
  and 103 with `ratatui`, among them second versions of `bitflags`, `nix`,
  `thiserror`, and `getrandom`, and a third `syn` (measured).
- `TermwizBackend::new` sets raw mode and enters the alternate screen
  (`ratatui-termwiz-0.1.2/src/lib.rs:119-123`).
- Input comes from `poll_input`, with `InputEvent::Resized`
  (`termwiz-0.23.3/src/terminal/mod.rs:99`,
  `termwiz-0.23.3/src/input.rs:65-79`).
- The backend reports the size of its `BufferedTerminal`
  (`ratatui-termwiz-0.1.2/src/lib.rs:263-266`). Measured: after a resize the
  sample received an event but wrote only 6 bytes, so it did not redraw at the
  new size. **Inference:** the application must resize the `BufferedTerminal`
  itself on `Resized`.
- It cannot clear part of a line or screen through the `Backend` trait
  (`ratatui-termwiz-0.1.2/src/lib.rs:255-259`).
- Declares no minimum Rust version; edition 2018. Latest release 0.23.3 on
  2025-03-20 (crates.io).

### `ratatui-core` with a backend written for balai

- The `Backend` trait has about a dozen required functions: `draw`,
  `hide_cursor`, `show_cursor`, `get_cursor_position`, `set_cursor_position`,
  `clear`, `clear_region`, `size`, `window_size`, and `flush`
  (`ratatui-core-0.1.2/src/backend.rs:160-331`).
- `ratatui-core` and `ratatui-widgets` add 36 crates without any backend
  (measured, default features).
- **Inference:** a backend on `rustix` and `anstyle` gives the widgets and
  `TestBackend` without `crossterm`, `mio`, or a second `signal-hook`. Input,
  raw mode, and resize handling are then written by hand, as in
  [By hand](#by-hand-on-console-rustix-and-anstyle).

## Other maintained libraries

### `cursive`

- `cursive` 0.21.1 is a retained-mode library: the application builds a tree of
  views and `cursive` runs the event loop. Its default backend is `crossterm`
  (`cursive-0.21.1/Cargo.toml:127-128`).
- It has `SelectView` and `ScrollView`
  (`cursive_core-0.4.7/src/views/select_view.rs:47`,
  `cursive_core-0.4.7/src/views/scroll_view.rs:14`), and `Event::WindowResize`
  and `Event::Mouse` (`cursive_core-0.4.7/src/event.rs:538`, `:570`).
- It adds 52 crates. It resolves `crossterm` 0.28.1, not 0.29.0, and brings a
  second `rustix` (0.38.44), a second `unicode-width` (0.1.14), and a second
  `signal-hook` (0.3.18) (measured).
- Declares no minimum Rust version; `cursive_core` 0.4.7 declares 1.70. The
  last `cursive` release is 0.21.1 from 2024-08-03. `cursive_core` 0.4.7 is
  from 2026-06-12, and the repository's last commit is from 2026-12-09
  (crates.io, GitHub API).
- Ctrl-C quits by default (`cursive_core-0.4.7/src/cursive_root.rs:752`).
  Measured: the sample left the alternate screen and exited with status 0. The
  backend restores the terminal on drop
  (`cursive-0.21.1/src/backends/crossterm.rs:308-325`). Measured: on SIGINT,
  SIGTERM, or SIGHUP from outside it did not restore the terminal.
- Mouse capture is on by default (measured: the sample wrote `ESC [?1000h`).
- Testing: a `puppet` backend records what a view tree draws
  (`cursive-0.21.1/src/backends/puppet/`).
- **Inference:** `cursive` owns the event loop, so balai's run, which today
  calls `Prompt::confirm` and `Prompt::choose` and blocks on the answer
  (`src/prompt.rs:24-25`), has to be driven from callbacks or from a second
  thread.

### `iocraft`

- `iocraft` 0.9.7 is a declarative library in the style of React and Ink:
  components, hooks, and flexbox layout through `taffy`. It draws through
  `crossterm` 0.29.0 (`iocraft-0.9.7/Cargo.toml:27-29`, `:59-96`).
- Its render loop is a future, so the application needs an executor
  (`iocraft-0.9.7/src/element.rs:265`, `:315`). The sample used
  `futures::executor::block_on`.
- `.fullscreen()` enters the alternate screen and raw mode
  (`iocraft-0.9.7/src/element.rs:383`). It has a `ScrollView`
  (`iocraft-0.9.7/src/components/scroll_view.rs`), `use_terminal_events`, and
  `TerminalEvent::Resize` (`iocraft-0.9.7/src/terminal.rs:85`).
- Ctrl-C ends the render loop unless the application calls `ignore_ctrl_c`
  (`iocraft-0.9.7/src/terminal.rs:362-372`, `iocraft-0.9.7/src/element.rs:469`).
  Measured: the sample restored the terminal and exited with status 0 on
  Ctrl-C, and did not restore it on SIGINT, SIGTERM, or SIGHUP from outside.
- Testing: `mock_terminal_render_loop` runs a component against a scripted
  stream of events, and `to_string` renders an element to a string
  (`iocraft-0.9.7/src/element.rs:217`, `:301`).
- It adds 47 crates, among them `futures`, `regex`, `taffy`, and a second
  `unicode-width` (0.1.14). The sample binary is the largest measured, at
  2,973,632 bytes.
- Declares no minimum Rust version. Eight releases between 2026-09-04 and
  2026-12-08 (crates.io).

### A terminal library alone

`crossterm`, `termion`, and `termina` can each be used without a widget
library. They give the alternate screen, raw mode, and events described above,
and balai writes the layout, the list, the scrolling, and the redraw itself.

- `crossterm` with only the `events` feature adds 13 crates. The sample is
  600,416 bytes, against 498,144 by hand.
- `termion` adds 2 crates and has no resize event.
- `termina` 0.4.0 adds 8 crates and has a resize event.
- **Inference:** text measuring stays with `console::measure_text_width`, as in
  the by-hand option, because none of the three lays out text.

### Looked at and set aside

- `tuirealm` 4.1.0 (MIT, minimum Rust 1.88, released 2026-05-02) is a
  component framework on top of `ratatui` and adds 60 crates. It carries all
  the costs of `ratatui` with `crossterm` plus its own.
- `r3bl_tui` 0.7.8 (Apache-2.0, released 2026-01-23) adds 235 crates.
- `tui` 0.19.0 is the predecessor of `ratatui`; its last release is from
  2022-08-14.
- `notcurses` 3.6.0 binds a C library; its last release is from 2024-10-03.

Versions, dates, and licences: crates.io. Crate counts: measured.

## By hand on `console`, `rustix`, and `anstyle`

### What the crates give

- `console::Term` has `read_key_raw`, `size`, `move_cursor_to`, `clear_screen`,
  `clear_to_end_of_screen`, `hide_cursor`, and `show_cursor`
  (`console-0.16.6/src/term.rs:299`, `:416-528`).
- `console` has no alternate screen, no mouse input, and no resize event on
  Unix: its source holds no mode 1049, mouse mode, or SIGWINCH (searched
  `console-0.16.6/src/`).
- `console::Key` has the arrow keys, Enter, Escape, Backspace, Home, End, Tab,
  Delete, Insert, PageUp, PageDown, characters, and Ctrl-C
  (`console-0.16.6/src/kb.rs:9-32`). It has no modifier information and no
  function keys.
- `read_key_raw` changes the terminal modes before every key and restores them
  after it (`console-0.16.6/src/unix_term.rs:343-354`). Between keys the
  terminal is in its normal mode, where typed characters echo. **Inference:** a
  full screen that must not echo keys between reads needs raw mode held for the
  whole session, which `rustix::termios` can do; balai already enables the
  `termios` feature (`Cargo.toml:16`).
- `console::measure_text_width` and `truncate_str` measure and cut text by
  display width, with `unicode-width` 0.2.3
  (`console-0.16.6/src/utils.rs:115`, `:916`).
- `rustix::termios::tcgetwinsize` reads the terminal size; balai calls it today
  (`src/screen.rs:76`).
- `signal-hook` can register SIGWINCH; balai already uses its `Signals`
  iterator (`src/detached.rs:71`).

### What balai would write

The sample for this option is 45 lines and does this much: enter and leave the
alternate screen with `ESC [?1049h` and `ESC [?1049l`, hide the cursor, redraw
a window of the list on every key, and keep the selection in view. It reads the
size on every redraw and has no resize handling. Measured: after a resize it
did not redraw until the next key.

Not in the sample, and needed for the behavior in the map (OSR-692):

- A redraw on SIGWINCH.
- Raw mode for the whole session.
- Mouse wheel input: enabling a mouse mode and parsing its reports, which
  `console::Key` cannot represent.
- Layout: regions, borders, and a status line.
- Restoring the terminal on every exit path.

### What it adds

No crate. The sample is 498,144 bytes (394,744 stripped), 62,336 bytes more
than the `println!` program.

### How it is tested

- balai's existing approach applies unchanged: each view renders to a string,
  and `assert_snapshot` compares it with a file (`src/test_support.rs:595`).
- The pty emulator in `tests/pty/screen.rs` needs the sequences the full
  screen adds: at least mode 1049 and absolute cursor positioning. balai
  chooses those sequences, so the set stays small.

### How it fits balai's code

- `Field::press` and `Field::lines` already separate keys from drawing and
  return plain lines (`src/question.rs:21-26`). **Inference:** they can be
  drawn in a full-screen frame without a change of type.
- `Terminal::draw` redraws with save cursor, restore cursor, and erase below
  (`src/main.rs:343-348`), which assumes the question sits at the end of the
  scrollback. A full-screen frame positions absolutely instead.
- `frame_rows` counts `chars`, not display width (`src/main.rs:363-373`).

### Restoring the terminal

- Nothing restores the terminal unless balai writes it: a guard with `Drop`
  for normal returns and unwinding panics, and a call in `detached::end_by`
  for signals.
- Measured: the sample handles Ctrl-C as a key and restored the terminal. On
  SIGINT, SIGTERM, or SIGHUP from outside it died by the signal with the
  alternate screen still active. Because `console` restores the modes after
  each key, the terminal was in raw mode at that moment only because the sample
  was waiting inside `read_key_raw`.

## Signals and restoration, side by side

All rows are measured with the samples, on macOS arm64, in a pty.

| Sample | Ctrl-C key | SIGINT, SIGTERM, SIGHUP from outside | Redraw after a resize |
| --- | --- | --- | --- |
| By hand | Handled by the sample, terminal restored | Dies by the signal, terminal not restored | No |
| `crossterm` alone | A key event, sample kept running | Dies by the signal, terminal not restored | Yes |
| `termion` alone | A key event, sample kept running | Dies by the signal, terminal not restored | No |
| `ratatui` + `crossterm` | A key event, sample kept running | Dies by the signal, terminal not restored | Yes |
| `ratatui` + `termion` | A key event, sample kept running | Dies by the signal, terminal not restored | No |
| `ratatui` + `termina` | A key event, sample kept running | Dies by the signal, terminal not restored | Yes |
| `ratatui` + `termwiz` | A key event, sample kept running | Dies by the signal, terminal not restored | No, 6 bytes written |
| `cursive` | Quits, terminal restored, status 0 | Dies by the signal, terminal not restored | Yes |
| `iocraft` | Quits, terminal restored, status 0 | Dies by the signal, terminal not restored | Yes |

Facts that hold for every option:

- No library in this comparison restores the terminal on SIGINT, SIGTERM, or
  SIGHUP. In each case the process has no handler for the signal and the
  default action ends it.
- balai installs its own handlers for those three signals and ends itself with
  `emulate_default_handler` (`src/detached.rs:110-113`). **Inference:** with
  any option, leaving the alternate screen and raw mode on a signal is code
  balai adds to that path.
- In raw mode Ctrl-C is a key, not a signal. balai's questions already treat
  it that way and exit with status 130 (`src/question.rs:44`,
  `src/main.rs:141-143`). `cursive` and `iocraft` take that key themselves by
  default and exit with status 0 unless told otherwise.
- The libraries that deliver resize events register their own SIGWINCH handler
  (`crossterm-0.29.0/src/event/source/unix/mio.rs:48`,
  `termina-0.4.0/src/event/source/unix.rs:53-54`,
  `termwiz-0.23.3/src/terminal/unix.rs:237`,
  `cursive-0.21.1/src/backends/resize.rs:11`). balai registers SIGINT,
  SIGTERM, and SIGHUP only, so the two sets do not overlap.

## How the measurements were made

Everything ran on macOS (Darwin 27.2.0, arm64) in a temporary directory outside
this repository. This repository's `Cargo.toml` was not changed.

- **Crate counts:** a copy of balai's `Cargo.toml` and `Cargo.lock` with an
  empty `main`, then `cargo +1.100.1 add <crate>`, then
  `cargo tree -e normal --prefix none`, de-duplicated and compared with the
  same listing for the unchanged copy. The count in parentheses used
  `-e normal,build`. The resolver honours balai's `rust-version = "1.89"`.
- **Sample programs:** one small program per option that shows 200 items in a
  full-screen list, moves a selection with the arrow keys, and quits on `q`.
  Each is a separate package with edition 2024 and `rust-version = "1.89"`.
- **Binary size:** `cargo +1.100.1 build --release` with the default release
  profile, file size before and after `strip`. The samples are stand-alone, so
  the numbers do not show the size added to balai itself, which already links
  some of the same crates.
- **Rust 1.89.0:** `cargo +1.89.0 check --locked` on the same workspace and
  lockfile, with a 1.89.0 toolchain installed in a temporary `RUSTUP_HOME`.
- **Behavior:** a Python script started each release binary in a pty of 80 by
  24, waited for the first frame, then did one of: press Down and `q`, send the
  byte `0x03`, send SIGINT, SIGTERM, or SIGHUP with `kill`, or resize the pty
  to 40 by 10 and send SIGWINCH. It recorded whether the output held
  `ESC [?1049h` and `ESC [?1049l`, whether the pty was in canonical mode
  afterwards, how the process ended, and how many bytes followed the resize.

## Not verified

- The licences of the transitive dependencies. Only the licence of each named
  crate was read.
- Restoration on a panic. The panic hooks of `ratatui` and `termina` were read
  in source and not run.
- How wide and combining characters look in a real terminal with any option.
  The handling was read in source for `ratatui` and `console` only. For
  `cursive`, `iocraft`, and `termwiz` only the Unicode crates they depend on
  were noted.
- Whether `unicode-width` 0.1.14 (`cursive`, `iocraft`) and 0.2.3 (`console`,
  `ratatui`) measure the same text differently.
- The binary size each option adds to balai itself.
- `termina` alone and `ratatui-core` with an own backend were not built as
  samples. `termina` 0.4.0 with `ratatui` was not possible, because
  `ratatui-termina` 0.1.0 requires 0.3.
- Behavior on Linux, in tmux, and in terminals other than a bare pty.
- The body of the ratatui snapshot recipe. The page exists and its title was
  read.
- The widgets module of `termwiz`.
- The technique of Mole, the reference named in OSR-692.
