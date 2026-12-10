# Draw the interface by hand

balai draws the home screen and the plan view itself, with the crates it
already has: `console` reads keys and measures text width, `rustix` sets the
terminal mode and reads its size, `signal-hook` catches signals, and balai
writes the escape sequences for the alternate screen and cursor positioning.
The screens are the kind [Mole](https://github.com/tw93/Mole) draws by hand
in bash: a menu, one view whose body scrolls, and a question in a footer. One
rendering path then serves the plain-text output and the screens, and the pty
snapshot tests cover both. No terminal library restores the terminal on a
signal, so balai writes that code with any choice.

## Considered options

- **`crossterm` alone:** 13 more crates, including a second `signal-hook`, and
  no release since April 2025. It gives mouse and resize events, but balai
  still writes the layout and the scrolling.
- **`ratatui` with `crossterm`:** 56 more crates, with lists, scrollbars and a
  test backend. The plain-text output stays balai's own code, so balai would
  draw two ways and test its screens two ways.

## Consequences

- balai reads no mouse events: the left and right arrows and Page Up and Page
  Down scroll, as in Mole's pickers. On the alternate screen, Mac terminals
  are expected to send the mouse wheel as arrow keys (not verified).
- A resize repaints at once. balai waits in one `select()` on the terminal and
  on signal-hook's self-pipe, and reads a key through `console` only once a
  byte is ready: with a SIGWINCH handler installed, `console`'s key read
  returns Ctrl-C when a resize interrupts it.
