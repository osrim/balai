# balai

Picking up after agents since 2026.

balai cleans up what software development and AI coding agents leave on your
Mac.

> [!NOTE]
> balai is in early development and has no release yet. Today it cleans git
> worktrees, Worktrunk trash, git's temporary files, and old paths, such as Codex temporary checkouts
> and T3 Code logs. See [Planned](#planned) for the rest.

## Features

- Removes git worktrees whose work is merged into the default branch or
  through a pull request, along with a local branch that points at the merged
  commit.
- Asks about every other idle worktree, one at a time. You can keep it, keep
  it and the rest without more questions, open its pull request in your
  browser, its branch on GitHub, or its folder in Finder, or delete only the
  worktree after a second question.
- Prunes the records of worktrees whose folders are gone.
- Removes paths that match a pattern once nothing in them changed for a set
  age: Codex temporary checkouts and T3 Code logs older than 14 days, what
  agents and test runners leave in `/private/tmp` after 1 day, and the paths
  you add to the config.
- Removes the worktrees that [Worktrunk](https://github.com/max-sixty/worktrunk)
  staged in its trash more than 24 hours ago.
- Removes the temporary files that git leaves in a repository when a fetch
  stops halfway, once they are 14 days old.
- Shows the plan, with sizes, before it removes anything. It sorts the
  worktrees to review by what deleting them would lose, uncommitted changes
  first. A dry run stops there.

## Safety

balai removes a worktree automatically only when its work is merged, which
means one of these is true:

- The worktree's HEAD is in the default branch.
- The worktree's HEAD is the exact commit of a merged pull request.

Removing a merged worktree also removes its gitignored files, such as `.env`
and local config.

When balai can't be certain that the work is merged, it keeps the worktree, and
interactive mode asks you about it. Two common cases:

- The pull request was closed without merging. balai asks about each of these
  worktrees, and offers to open the repository before you decide.
- The remote branch was deleted. A deleted branch alone doesn't prove that the
  work is merged.

## Install

balai requires macOS. Linux support is planned. You need:

- git 2.39 or newer.
- Optional: the [GitHub CLI](https://cli.github.com) (`gh`) 2.57 or newer,
  logged in. Without it, balai can't see merged pull requests, and reports
  that check as skipped.
- Optional: [mise](https://mise.jdx.dev) 2025.1.5 or newer, for the
  `mise-prune` target. With an older mise, its dry run fails.

### Homebrew

Install balai from the Homebrew tap `osrim/tap`:

```sh
brew install osrim/tap/balai
```

The tap gets balai with the first stable release, `0.1.0`. Until then, build
it from source.

The formula installs the completions for zsh, bash, and fish. To load
Homebrew's completions in your shell, see
[Homebrew Shell Completion](https://docs.brew.sh/Shell-Completion).

### From source

You need Rust 1.89 or newer. Clone the repository and install the binary:

```sh
git clone https://github.com/osrim/balai
cd balai
cargo install --locked --path .
```

Cargo puts `balai` in `~/.cargo/bin`.

### Shell completions

Homebrew installs the completions for you. After a source install,
`balai completion <shell>` prints the completion script for zsh, bash, or
fish. To load it in each new shell, set it up for yours:

- zsh: save the script to a folder in `fpath`:

  ```sh
  mkdir -p ~/.zfunc
  balai completion zsh > ~/.zfunc/_balai
  ```

  Then add these lines to `~/.zshrc`. If it already runs `compinit`, add only
  the `fpath` line, before `compinit`:

  ```sh
  fpath=(~/.zfunc $fpath)
  autoload -Uz compinit
  compinit
  ```

- bash: add this line to `~/.bashrc`:

  ```sh
  eval "$(balai completion bash)"
  ```

  Terminal on macOS starts bash as a login shell, which reads only the first
  of `~/.bash_profile`, `~/.bash_login` and `~/.profile` that exists, and not
  `~/.bashrc`. If that file does not load `~/.bashrc` yet, add this line to
  it. Create `~/.bash_profile` only when none of the three exists, because it
  would hide the other two:

  ```sh
  [ -f ~/.bashrc ] && . ~/.bashrc
  ```

- fish: save the script to the completions folder:

  ```sh
  mkdir -p ~/.config/fish/completions
  balai completion fish > ~/.config/fish/completions/balai.fish
  ```

  If you set `XDG_CONFIG_HOME`, use `$XDG_CONFIG_HOME/fish/completions` in
  both commands.

After you update balai, save the zsh or fish script again.

## Usage

Before the first run, run `balai setup`. It suggests scan folders from the
folders where known developer tools keep repositories and worktrees, such as
Conductor's `~/conductor/workspaces`, and from the repositories under your home
folder. Where a tool's settings name its folder, such as T3 Code's worktrees
folder, setup suggests that one, and lists a settings file it can't read below
the suggestions. A suggestion starts unchecked, and a scan folder too shallow
for a tool's folder starts on the deeper depth. Then setup asks whether to turn on the
[schedule](#schedule). While the schedule is on, it also asks which targets
run unattended and whether automatic runs fetch. It writes the
[config](#config), and the LaunchAgent when the schedule is on.

`balai` with no command opens the home screen at the top of your terminal.
Under the name, a status line shows when the last clean ran and what it did,
and when the automatic run is due. It starts Clean (`balai clean`) or Setup
(`balai setup`): pick one with the arrow keys and Enter, or with its number.
`q`, Esc or Ctrl-C quits and leaves the screen above the prompt. A run started
there comes back to it: Clean waits on `Enter Home  |  V Details  |  Q Quit`
after its summary, `v` prints the full summary as `--verbose` shows it, and `q`
exits with the run's exit code. Quitting the plan view with
`q` and leaving or finishing Setup come back at once. Ctrl-C in a run exits
with 130. The home screen needs a terminal; `balai --help` lists
the commands.

After an automatic run, the home screen shows one notice line when there is
something to do: the schedule missed two runs, a setup error stopped the run,
a step failed, or worktrees and other items wait for you. Clean clears it.

1. See the plan. A dry run (`--dry-run`, or `-n`) removes nothing and asks
   nothing:

   ```sh
   balai clean --dry-run
   ```

   A dry run shows each target under its heading, with one row for what it
   would remove or run, and rows for what it would keep, leave alone or
   couldn't check, each with its count and size. To list every item, such as each worktree with its folder, each path and each
   command's output, add `--verbose` (or `-v`):

   ```sh
   balai clean --dry-run --verbose
   ```

2. Run the cleanup:

   ```sh
   balai clean
   ```

   balai shows the plan in a full-screen view and asks every question there
   before it removes anything: once for the merged worktrees, then about each
   remaining idle worktree, then once for the
   [Worktrunk](https://github.com/max-sixty/worktrunk) trash older than 24
   hours, and once for git's temporary files older than 14 days. Each answer
   folds its row of the plan to one line. Backspace goes back a question,
   and the left and right arrows scroll the plan. Cleanup starts after the
   last answer, so `q` or Ctrl-C leaves the view and removes nothing, even
   after an earlier yes or Delete. The removal lines and the summary stay in
   your scrollback.

   `balai clean` needs a terminal, because it asks before it removes. Without
   one, only the dry run works.

Once every 7 days, `balai clean` runs the weekly check before it plans. It
reads the known tools' settings and scans your home folder, as setup does,
then lists the folders balai misses and asks about each: `Add ~/wt?`, or
`Set depth 2 for ~/worktrees?` for a scan folder too shallow for a tool's
folder. The choices are Yes, No and Never ask again. No is highlighted, and
Esc answers No. Yes writes the scan folder to the config at once, keeping its
comments, and this run plans it. No asks again at the next weekly check. Never
ask again adds the folder to `never_suggest`, where you can remove it. After a
Yes, balai doesn't ask about a folder the new scan folder already covers. With
nothing to suggest, the run asks nothing. A tool config balai can't read shows
as a skipped check in the plan, with the default folder balai used instead,
and doesn't change the exit code. Ctrl-C at a question stops the run with exit
code 130 and keeps the answers already saved, and the next run checks again.
balai keeps the date of the last check in
`~/Library/Application Support/balai/weekly-check.toml`, and setup writes it
too when it saves. A dry run, a `--repo` run and an automatic run never check,
and the `[discovery]` table in the config turns off either source.

To look at some repositories only, name each one with `--repo`, by its folder
name or its path:

```sh
balai clean --repo webapp --repo ~/projects/infra
```

A folder name selects every repository with that name, under all your
scan folders. To select only one of them, give its path. `--repo` limits the
worktrees, the Worktrunk trash, and git's temporary files to the repositories
you name, and leaves out the path, command, and container targets.

For a scheduler, such as a LaunchAgent or cron, start an automatic run:

```sh
balai clean --unattended
```

An automatic run needs no terminal and asks nothing. It removes what meets
the rules and keeps every review. Unless you set `unattended_fetch = true`, it
doesn't fetch, so the merge check uses the default branch as last fetched,
and a worktree that was merged since then waits for a later run. It runs only
the targets whose table sets `unattended = true` (see [Config](#config)). When
another run holds the lock, it says so and exits with 0. Each automatic run
appends what it did to `~/Library/Logs/balai/balai.log`, which keeps the last
30 runs. To see what it would do, add `--dry-run`:

```sh
balai clean --unattended --dry-run
```

For the rules and the exit codes, run `balai clean --help`.

### Schedule

The schedule is off until you turn it on in `balai setup`. Setup suggests
weekdays at 12:00. You can change the time, and choose weekdays or every day.

Turning the schedule on writes and loads the LaunchAgent
`~/Library/LaunchAgents/io.github.osrim.balai.plist`, which runs
`balai clean --unattended` from the path you started setup with. The
LaunchAgent gets your current `PATH`, and `XDG_CONFIG_HOME` when you set it,
and sends its errors to `~/Library/Logs/balai/balai.log`. Run setup again
after you change your `PATH`, so the LaunchAgent gets the new one.

The LaunchAgent is the only record of the schedule: setup reads the days and
the time from it, and starts on them. Turning the schedule off unloads the
LaunchAgent and removes it.

launchd starts a run that the Mac slept through once it wakes. A run missed
while the Mac was shut down doesn't happen, and balai doesn't catch up.

## Config

balai reads `~/.config/balai/config.toml`, or
`$XDG_CONFIG_HOME/balai/config.toml` when you set `XDG_CONFIG_HOME`.
`balai setup` writes the file. Run it again to change your answers: it changes
only the keys it asks about, and keeps your comments. A minimal config:

```toml
scan_folders = ["~/projects"]
```

The full config, with the default values:

```toml
scan_folders = ["~/projects"]
never_suggest = []

[discovery]
tools = true
home = true

[targets.worktrees]
idle_days = 3
unattended = true
unattended_fetch = false

[targets.worktrunk-trash]
enabled = true
unattended = true

[targets.git-tmp]
enabled = true
unattended = true

[targets.containers]
enabled = true
unattended = false

[targets.codex-tmp]
paths = ["~/.codex/.tmp/git-*"]
older_than = "14d"
unattended = true

[targets.t3-logs]
paths = ["~/.t3/userdata/logs/*", "~/.t3/userdata/logs/*/*"]
older_than = "14d"
type = "file"
unattended = true

[targets.tmp]
paths = ["/private/tmp/*", "/private/tmp/claude-*/*/*"]
older_than = "1d"
unattended = false

[targets.brew-autoremove]
command = ["brew", "autoremove"]
requires = "brew"
dry_run = ["brew", "autoremove", "--dry-run"]
unattended = true

[targets.mise-prune]
command = ["mise", "prune", "--yes"]
requires = "mise"
dry_run = ["mise", "ls", "--prunable"]
unattended = true
```

- `scan_folders` (required): the folders that hold your projects. balai looks
  for git repositories one level below each scan folder. Each scan folder
  starts with `/` or `~/`. For a tool that nests its worktrees, give the scan
  folder a depth, such as `{ path = "~/worktrees", depth = 2 }` for
  `~/worktrees/<repo>/<name>`: balai then looks up to that many levels down,
  and never inside a repository it found. The depth is 1 or more, and plain
  paths and tables mix in one list.
- `never_suggest` (default `[]`): the folders `balai setup` and the weekly
  check never suggest, such as `never_suggest = ["~/Desktop", "~/scratch/*"]`.
  Each entry is a pattern with the rules of a path target's `paths`. As in a
  `.gitignore`, a folder is left out when it matches an entry or sits inside a folder that
  matches one: `~/scratch/*` leaves out every folder below `~/scratch`, but
  not `~/scratch` itself. balai resolves symlinks before it compares.
- `discovery.tools` and `discovery.home` (default `true`): the weekly check's
  sources. Set `tools = false` so it doesn't read the known tools' configs,
  and `home = false` so it doesn't scan your home folder. With both `false`,
  the weekly check never runs. Neither changes what `balai setup` suggests.
- `targets.worktrees.idle_days` (default `3`): balai looks only at worktrees whose
  files and git state haven't changed for this many days.
- `targets.worktrees.unattended_fetch` (default `false`): set it to `true` so
  an automatic run fetches the default branch before the merge check, as an
  interactive run does. The fetch can then ask for an SSH passphrase, or an SSH
  agent such as 1Password or Secretive can show an approval dialog, while
  nobody is at the Mac. A fetch that gets no answer in 30 seconds fails, and
  the run exits with 1. Without the fetch, a worktree that was merged since the
  last fetch waits for a later run, and after someone force-pushes a rewrite
  of the default branch, balai can remove a worktree whose commit the rewrite
  dropped. See
  [ADR 0003](docs/adr/0003-unattended-runs-do-not-fetch.md).
- `targets.worktrunk-trash.enabled` (default `true`): set it to `false` to
  leave the Worktrunk trash in place.
- `targets.git-tmp.enabled` (default `true`): set it to `false` to leave git's
  temporary files in place. They are `objects/tmp_*`, `objects/pack/tmp_*` and
  `objects/<xx>/tmp_obj_*` in each repository's git folder, the files
  `git prune` treats as temporary. balai removes them itself and runs no git
  command.
- `targets.containers.enabled` (default `true`): set it to `false` to leave
  container data in place.
- `targets.<name>`: a path target or a command target. Set `enabled = false`
  to turn a target off. To change a built-in target, set only the keys you
  change, such as `older_than = "30d"` in `[targets.codex-tmp]`.
- `targets.<name>.unattended`: whether an automatic run runs the target. Every
  table takes it. It defaults to `true` for the built-in targets except
  `containers` and `tmp`, and to `false` for those two and for every target
  you add.

A path target removes each path that matches one of its `paths` once nothing
in it changed for `older_than`:

- `paths`: patterns that start with `/` or `~/`. In each part of a pattern,
  `*` matches any part of a name and `?` matches one character. Neither
  matches the `.` that starts a hidden name, so write `.*` to match one.
- `older_than`: an age in days, such as `"14d"`.
- `type` (optional): set it to `"file"` to remove only regular files, so a
  folder or a symlink that matches stays. Without it, a match of any type
  goes, except a socket, which always stays.

To add a path target, give it a table of its own:

```toml
[targets.project-logs]
paths = ["~/projects/*/logs/*.log"]
older_than = "30d"
```

balai asks once for each path target that has paths to remove. It never
removes a path outside your home folder, after it resolves symlinks, and lists
such a match as skipped in the plan. One exception: a path target may remove
an entry inside `/private/tmp` that you own, but never `/private/tmp` itself.

The `tmp` target cleans `/private/tmp` and each Claude Code session folder in
it. It skips an entry that a running process of yours has as its working
folder, or that holds such a folder, from one `lsof` call. When `lsof` fails,
balai skips the target and shows it as a skipped check. It leaves
`$TMPDIR` to macOS. An automatic run reads the `$TMPDIR` launchd gives it,
not one that only your shell sets.

A command target runs a tool's own cleanup command when the tool is
installed:

- `command`: the program and its arguments. balai runs it without a shell,
  from your home folder.
- `requires`: the program that must be on `PATH`. Without it, balai skips the
  target and shows it as a skipped check.
- `dry_run` (optional): the program and its arguments that show what
  `command` would do. balai runs it the way it runs `command`. The plan shows
  their output, or `command` when the target has no `dry_run`. A dry run
  without output plans nothing.

To add a command target, give it a table of its own:

```toml
[targets.docker-builder]
command = ["docker", "builder", "prune", "--force"]
requires = "docker"
```

balai asks once for each command target in the plan, and shows the command's
output in the summary. A dry run has 30 seconds, and a command 5 minutes.

The container target prunes Docker, served by Docker Desktop, OrbStack, or
Colima, and Podman, when its daemon or machine is running. It removes stopped
containers, unused images, and unused networks created more than 7 days ago,
and never pods or volumes. The plan lists them for each runtime, and the
summary shows the space Docker reports as freed. After the prune, balai trims
the disk of a Colima or Podman VM, so macOS gets the space back. When no
runtime is running, the plan shows the target as a skipped check.

balai stops with an error when the config has a key it doesn't know, when a
`never_suggest` entry doesn't start with `/` or `~/`, when a path target lacks
`paths` or `older_than`, when a command target lacks
`command` or `requires`, or when a table mixes path keys with command keys.

## Planned

The [design](docs/design.md) describes the targets and commands that are
designed and not built yet.

## balai and Mole

[Mole](https://github.com/tw93/Mole) cleans up macOS in general, including
system and app caches and the leftovers of uninstalled apps. `mo clean` also
clears package manager caches, and `mo purge` removes rebuildable artifacts,
such as `node_modules`. balai covers what software development leaves behind
that Mole doesn't clean, with git-aware rules for worktrees.

## Development

balai is written in Rust. To learn what balai must and must not remove, read
the [design](docs/design.md). For cleanup behavior that already works in
practice, read the [reference script](docs/reference-script.md).

The project pins its tools in `mise.toml`, and CI runs `mise run ci` on macOS.

To try your changes, run `cargo dev` followed by balai's arguments, for example
`cargo dev clean --dry-run`. It builds and runs the code of the worktree you're
in, and leaves an installed `balai` untouched.

To cut a release, read [Releasing](docs/releasing.md).

## License

This project is licensed under the
[GNU Affero General Public License v3.0](LICENSE).
