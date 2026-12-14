# Configuration

balai reads `~/.config/balai/config.toml`, or
`$XDG_CONFIG_HOME/balai/config.toml` when you set `XDG_CONFIG_HOME`.
`balai settings` writes the file. Run it again to change your answers: it
changes only the keys it asks about, and keeps your comments. A minimal
config:

```toml
scan_folders = ["~/projects"]
```

## Default values

The full config, with the default values:

```toml
scan_folders = ["~/projects"]
never_suggest = []

[discovery]
tools = true
home = true

[targets.worktrees]
idle_days = 3
confirm_delete = true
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

## General keys

- `scan_folders` (required): the folders that hold your projects. balai looks
  for git repositories one level below each scan folder. Each scan folder
  starts with `/` or `~/`. For a tool that nests its worktrees, give the scan
  folder a depth, such as `{ path = "~/worktrees", depth = 2 }` for
  `~/worktrees/<repo>/<name>`: balai then looks up to that many levels down,
  and never inside a repository it found. The depth is 1 or more, and plain
  paths and tables mix in one list.
- `never_suggest` (default `[]`): the folders `balai settings` and the weekly
  check never suggest, such as `never_suggest = ["~/Desktop", "~/scratch/*"]`.
  Each entry is a pattern with the rules of a path target's `paths`. As in a
  `.gitignore`, a folder is left out when it matches an entry or sits inside a
  folder that matches one: `~/scratch/*` leaves out every folder below
  `~/scratch`, but not `~/scratch` itself. balai resolves symlinks before it
  compares.
- `discovery.tools` and `discovery.home` (default `true`): the
  [weekly check](usage.md#weekly-check)'s sources. Set `tools = false` so it
  doesn't read the known tools' configs, and `home = false` so it doesn't scan
  your home folder. With both `false`, the weekly check never runs. Neither
  changes what `balai settings` suggests.

## Targets

Each `[targets.<name>]` table configures one target:

- `enabled`: set it to `false` to turn the target off. Every table except
  `[targets.worktrees]` takes it.
- `unattended`: whether an [automatic run](usage.md#automatic-runs) runs the
  target. Every table takes it. It defaults to `true` for the built-in
  targets except `containers` and `tmp`, and to `false` for those two and for
  every target you add.

To change a built-in target, set only the keys you change, such as
`older_than = "30d"` in `[targets.codex-tmp]`.

### Worktrees

- `targets.worktrees.idle_days` (default `3`): balai looks only at worktrees
  whose files and git state haven't changed for this many days. Settings asks
  for it.
- `targets.worktrees.confirm_delete` (default `true`): set it to `false` so
  Delete on a review deletes the worktree without asking "Delete this
  worktree?" again. balai still asks when deleting would lose something the
  review didn't show: an uncommitted file the review doesn't list, submodules,
  or anything that changed since the review read the worktree. Settings asks
  for it. An automatic run keeps every review either way.
- `targets.worktrees.unattended_fetch` (default `false`): set it to `true` so
  an automatic run fetches the default branch before the merge check, as an
  interactive run does. The fetch can then ask for an SSH passphrase, or an
  SSH agent such as 1Password or Secretive can show an approval dialog, while
  nobody is at the Mac. A fetch that gets no answer in 30 seconds fails, and
  the run exits with 1. Without the fetch, a worktree that was merged since
  the last fetch waits for a later run, and after someone force-pushes a
  rewrite of the default branch, balai can remove a worktree whose commit the
  rewrite dropped. See
  [ADR 0003](adr/0003-unattended-runs-do-not-fetch.md).

### Worktrunk trash and git's temporary files

- `worktrunk-trash` removes the worktrees that
  [Worktrunk](https://github.com/max-sixty/worktrunk) staged in its trash more
  than 24 hours ago.
- `git-tmp` removes the temporary files that git leaves in a repository when a
  fetch stops halfway, once they are 14 days old. They are `objects/tmp_*`,
  `objects/pack/tmp_*` and `objects/<xx>/tmp_obj_*` in each repository's git
  folder, the files `git prune` treats as temporary. balai removes them itself
  and runs no git command.

### Path targets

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
balai skips the target and shows it as a skipped check. It leaves `$TMPDIR` to
macOS. An automatic run reads the `$TMPDIR` launchd gives it, not one that
only your shell sets.

### Command targets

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

### Containers

The `containers` target prunes Docker, served by Docker Desktop, OrbStack, or
Colima, and Podman, when its daemon or machine is running. It removes stopped
containers, unused images, and unused networks created more than 7 days ago,
and never pods or volumes. The plan lists them for each runtime, and the
summary shows the space Docker reports as freed. After the prune, balai trims
the disk of a Colima or Podman VM, so macOS gets the space back. When no
runtime is running, the plan shows the target as a skipped check.

## Config errors

balai stops with an error when:

- The config has a key it doesn't know.
- A `never_suggest` entry doesn't start with `/` or `~/`.
- A path target lacks `paths` or `older_than`.
- A command target lacks `command` or `requires`.
- A table mixes path keys with command keys.
