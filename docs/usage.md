# Usage

This page covers each way to run balai. For the config file and its targets,
see [Configuration](configuration.md). For the rules and the exit codes, run
`balai clean --help`.

## Settings

Before the first run, run `balai settings`. It suggests scan folders from the
folders where known developer tools keep repositories and worktrees, such as
Conductor's `~/conductor/workspaces`, and from the repositories under your
home folder. Where a tool's settings name its folder, such as T3 Code's
worktrees folder, Settings suggests that one, and lists a settings file it can't
read below the suggestions. A suggestion starts unchecked, and a scan folder
too shallow for a tool's folder starts on the deeper depth.

Then Settings asks how long to leave a worktree alone after its last change,
and whether to turn on the [schedule](#schedule). While the
schedule is on, it also asks which targets run unattended and whether
automatic runs fetch. It writes the [config](configuration.md), and the
LaunchAgent when the schedule is on.

Run Settings again to change your answers. It changes only the keys it asks
about, and keeps your comments.

## Home screen

`balai` with no command opens the home screen at the top of your terminal.
Under the name, a status line shows when the last clean ran and what it did,
and when the automatic run is due. It starts Clean (`balai clean`) or Settings
(`balai settings`): pick one with the arrow keys and Enter, or with its number.
`q`, Esc or Ctrl-C quits and leaves the screen above the prompt.

A run started there comes back to it. Clean waits on
`Enter Home  |  V Details  |  Q Quit` after its summary: `v` prints the full
summary as `--verbose` shows it, and `q` exits with the run's exit code.
Quitting the plan view with `q` and leaving or finishing Settings come back at
once. Ctrl-C in a run exits with 130. The home screen needs a terminal;
`balai --help` lists the commands.

After an automatic run, the home screen shows one notice line when there is
something to do: the schedule missed two runs, a setup error stopped the run,
a step failed, or worktrees and other items wait for you. Clean clears it.

## Clean

1. See the plan. A dry run (`--dry-run`, or `-n`) removes nothing and asks
   nothing:

   ```sh
   balai clean --dry-run
   ```

   A dry run shows each target under its heading, with one row for what it
   would remove or run, and rows for what it would keep, leave alone or
   couldn't check, each with its count and size. To list every item, such as
   each worktree with its folder, each path and each command's output, add
   `--verbose` (or `-v`):

   ```sh
   balai clean --dry-run --verbose
   ```

2. Run the cleanup:

   ```sh
   balai clean
   ```

   balai shows the plan in a full-screen view and asks every question there
   before it removes anything: once for the merged worktrees, then about each
   remaining idle worktree, then once for each other target with something
   to remove or run, such as the Worktrunk trash older than 24 hours, and
   once for each running container runtime.

   Each answer folds its row of the plan to one line. Backspace goes back a
   question, and the left and right arrows scroll the plan. Cleanup starts
   after the last answer, so `q` or Ctrl-C leaves the view and removes
   nothing, even after an earlier yes or Delete. The removal lines and the
   summary stay in your scrollback.

`balai clean` needs a terminal, because it asks before it removes. Without
one, only the dry run works.

### Worktrees to review

balai sorts the idle worktrees that aren't merged by what deleting them would
lose, uncommitted changes first, and asks about each one. You can:

- Keep it.
- Keep it and the rest, without more questions.
- Open its pull request in your browser, its branch on GitHub, or its folder
  in Finder.
- Delete only the worktree, after a second question. With
  [`confirm_delete = false`](configuration.md#worktrees), balai asks it only
  when deleting would lose something the review didn't show.
- Delete it and every later worktree of the same repository still to review,
  after one question that lists each one and what it loses. balai asks this
  question whatever `confirm_delete` says.

### Selected repositories

To look at some repositories only, name each one with `--repo`, by its
folder name or its path:

```sh
balai clean --repo webapp --repo ~/projects/infra
```

A folder name selects every repository with that name, under all your scan
folders. To select only one of them, give its path. `--repo` limits the
worktrees, the Worktrunk trash, and git's temporary files to the repositories
you name, and leaves out the path, command, and container targets.

## Weekly check

Once every 7 days, `balai clean` runs the weekly check before it plans. It
reads the known tools' settings and scans your home folder, as Settings does,
then lists the folders balai misses and asks about each: `Add ~/wt?`, or
`Set depth 2 for ~/worktrees?` for a scan folder too shallow for a tool's
folder.

The choices are Yes, No and Never ask again. No is highlighted, and Esc
answers No.

- Yes writes the scan folder to the config at once, keeping its comments, and
  this run plans it. balai then doesn't ask about a folder the new scan folder
  already covers.
- No asks again at the next weekly check.
- Never ask again adds the folder to `never_suggest`, where you can remove
  it.

With nothing to suggest, the run asks nothing. A tool config balai can't read
shows as a skipped check in the plan, with the default folder balai used
instead, and doesn't change the exit code. Ctrl-C at a question stops the run
with exit code 130 and keeps the answers already saved, and the next run
checks again.

balai keeps the date of the last check in
`~/Library/Application Support/balai/weekly-check.toml`, and Settings writes it
too when it saves. A dry run, a `--repo` run and an automatic run never check,
and the [`[discovery]` table](configuration.md#general-keys) turns off either
source.

## Automatic runs

For a scheduler, such as a LaunchAgent or cron, start an automatic run:

```sh
balai clean --unattended
```

An automatic run needs no terminal and asks nothing. It removes what meets the
rules and keeps every review. It runs only the targets whose table sets
`unattended = true`.

Unless you set
[`unattended_fetch = true`](configuration.md#worktrees), it doesn't fetch, so
the merge check uses the default branch as last fetched, and a worktree that
was merged since then waits for a later run. When another run holds the lock,
it says so and exits with 0.

Each automatic run appends what it did to `~/Library/Logs/balai/balai.log`,
which keeps the last 30 runs. To see what it would do, add `--dry-run`:

```sh
balai clean --unattended --dry-run
```

## Schedule

The schedule is off until you turn it on in `balai settings`. Settings suggests
weekdays at 12:00. You can change the time, and choose weekdays or every day.

Turning the schedule on writes and loads the LaunchAgent
`~/Library/LaunchAgents/io.github.osrim.balai.plist`, which runs
`balai clean --unattended` from the path you started Settings with. The
LaunchAgent gets your current `PATH`, and `XDG_CONFIG_HOME` when you set it,
and sends its errors to `~/Library/Logs/balai/balai.log`. Run Settings again
after you change your `PATH`, so the LaunchAgent gets the new one.

The LaunchAgent is the only record of the schedule: Settings reads the days and
the time from it, and starts on them. Turning the schedule off unloads the
LaunchAgent and removes it.

launchd starts a run that the Mac slept through once it wakes. A run missed
while the Mac was shut down doesn't happen, and balai doesn't catch up.
