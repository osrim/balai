# Design

balai cleans up what software development leaves on a developer's Mac. This
page lists the decisions that shape balai, the rules for removing worktrees,
and the decisions that are still open. [`GLOSSARY.md`](../GLOSSARY.md) defines
the terms, and [`docs/adr/`](adr/) records why the harder choices went the way
they did.

## Scope

balai cleans these targets:

- Finished git worktrees.
- Stale container data.
- AI agent leftovers, such as temporary directories and logs.

balai leaves these out:

- General macOS cleanup. [Mole](https://github.com/tw93/Mole) handles it, and
  the README points to Mole. Before you add a target, check that Mole doesn't
  already clean it.
- Package manager caches and rebuildable artifacts, such as `node_modules`.
  `mo clean` clears the caches, and `mo purge` removes the artifacts.
- Hugging Face caches.
- Claude Code's sessions, including those of deleted folders. Claude Code
  deletes them after `cleanupPeriodDays`, 30 days by default, and
  `claude --resume` still opens a session whose folder is gone.
- Codex's sessions. Codex keeps them until `codex delete` removes one, and
  deleting a session's file directly leaves its rows in Codex's databases.
  Codex tracks a retention setting in
  [openai/codex#6015](https://github.com/openai/codex/issues/6015).
- Editors' storage of deleted folders, such as VS Code's `workspaceStorage`.
  It holds each folder's chat history, and telling a gone folder from one on
  an unmounted disk needs a rule balai has nowhere else. VS Code tracks its
  own cleanup in
  [microsoft/vscode#32461](https://github.com/microsoft/vscode/issues/32461).
- Toolchain versions of version managers other than mise, such as rustup or
  uv. The `mise-prune` target removes mise's. When such a tool ships its own
  prune command, add it as a command target.

## Product decisions

Built so far: the worktree, Worktrunk trash, git temporary files, path,
command, and container targets, `balai clean`, with `--dry-run` (or `-n`), `--verbose` (or `-v`),
`--repo` and `--unattended`, `unattended_fetch`, the automatic run's log,
`balai settings` with the scan folders, the schedule, the unattended targets and
the fetch, asked at the prompt, scan folder depths, and the Homebrew tap. The
other decisions on this page are settled and come later: the reviews of
worktrees outside every scan folder, the weekly check for suggested scan
folders, the known tools, the log, the home screen, the plan view, the Settings
screen, the run record, and every other target.

- **Language:** Rust, shipped as a single CLI binary.
- **Platform:** macOS. Linux support comes later.
- **Distribution:** Homebrew, through the tap `osrim/tap`. See
  [Releasing](releasing.md).
- **Portability:** balai works on any developer's setup. It hardcodes no
  paths and no tools to one machine, and skips a tool that isn't installed.
- **SwiftBar:** a SwiftBar plugin comes later, on top of the CLI. It isn't
  part of the first version.

### Commands

- `balai` with no command opens the home screen, which starts Clean or Settings
  (see [Screens](#screens)), or Settings on a first run (see below).
  Top-level help adds "Run balai with no command to open the menu."
  `--help` and `--version` print plain text and need no terminal. A flag with
  no command, such as `balai --dry-run`, is a usage error.
- `balai clean` starts an interactive run.
- `balai clean --dry-run` (or `-n`) prints the plan and removes nothing. It
  shows its progress as rows (see [Progress](#progress)), then each target
  under its heading, with one row for what balai would do, one for what it
  would keep, and one for what it would leave alone:

  ```
  Clean  dry run, nothing will be removed

  Worktrees  194 in 40 repositories
    ✓ Would remove 7 merged  1.2 GB · and their 7 branches
    ? 25 need your decision  4.2 GB
    · Would keep 161 used in the last 3 days

  T3 Code logs
    ✓ Would remove 9  48.2 MB

  Total  at least 1.2 GB
  Add --verbose to see every item.
  ```

  It lists no paths and no command output, and ends with
  `Add --verbose to see every item.` when it plans something, or
  `Nothing to clean.` when it plans nothing.
- `balai clean --verbose` (or `-v`) lists every item of every target: each
  worktree with its folder, each path, what the plan leaves alone, and each
  command's output.
- An automatic run and its log keep their full output: each merged worktree,
  path and command output, and no progress rows.
- `balai clean --repo <REPO>` limits a run to the repositories it names, by
  the folder name of a main checkout or a path to it, among those found under
  the scan folders. Repeat it to name more. balai still finds every
  repository, but lists, fetches, reviews and prunes only the named ones.
  `--repo` limits the run to the repository targets: worktrees, Worktrunk
  trash and git temporary files. The targets that belong to no repository,
  such as path, command and container targets, sit out, and the plan names
  them.
- `balai clean --unattended` starts an automatic run. The schedule uses it.
- `balai settings` configures the schedule, the targets, and other settings. It
  writes the config and the LaunchAgent only after its last question. When
  you leave it earlier, it writes nothing and prints `Nothing saved.`: Ctrl-C
  exits with 130, and `q` or Esc with 0.
- On a first run, when balai has no config, `balai` with no command opens
  Settings in place of the home screen, and exits when Settings ends. A config that
  balai can't read or parse, or that has no `scan_folders`, an invalid scan
  folder or an invalid `never_suggest` entry, isn't a first run: balai stops with the setup error. `balai clean`
  never opens Settings. The home screen's Settings entry, `balai settings` and a first
  run open the same Settings screen.
- Settings asks for the scan folders, the idle period, whether to ask again
  before deleting a worktree (`confirm_delete`), then whether to turn the
  schedule on. Only
  while the schedule is on does it ask whether each target runs unattended and
  offer `unattended_fetch`. With the schedule off, it leaves those keys as
  they are. Settings doesn't ask about `enabled`: you turn a target off in the
  config.
- Settings ends with `Saved to <path>`, then
  `See what the automatic run would remove: balai clean --unattended --dry-run`
  when the schedule is on, or `See what Clean would remove: balai clean
  --dry-run` when it's off. It never starts a run.
- When balai has no config, Settings starts with these lines, whichever way you
  opened it, with the config's own path:

  ```
  Welcome to balai
  A few questions, then you're set. Nothing is removed here.
  Answers are saved to ~/.config/balai/config.toml
  ```

  It then writes a new config with `scan_folders`, which may be empty, and
  only the `idle_days`, `confirm_delete`, `unattended` and `unattended_fetch`
  answers that differ from the defaults.
- `balai completion <shell>` prints the completion script for `zsh`, `bash`
  or `fish`, and needs no terminal. The Homebrew formula installs the scripts
  from it. Any other shell is a usage error.

A flag that removes more or skips a question never gets a short form, so a
mistyped letter can't widen a run. Examples, hints and docs spell flags in full.

The command and its flags set the mode: `balai` opens the home screen, or
Settings on a first run, `balai clean` starts an interactive run, and `--dry-run` and `--unattended`
change it. balai never picks a mode from whether a terminal is attached. A
command that needs a terminal and has none stops with an error, so an
automatic run never waits for input. Bare `balai` needs what `balai clean`
needs: stdin and stderr are terminals, and `TERM` is set and isn't `dumb`.
Without a terminal it stops with `balai shows a menu, so run it in a
terminal` and the hint `run balai --help to see the commands`. With
`TERM=dumb` or no `TERM`, it uses the wording of `balai clean`. No flag turns
the plan view off: `--dry-run` and `--unattended` are the plain-text modes.

### Config

- balai reads TOML from `$XDG_CONFIG_HOME/balai/config.toml`, which defaults
  to `~/.config/balai/config.toml`. See
  [ADR 0002](adr/0002-config-in-xdg-config-home.md).
- The config lists the scan folders, the folders balai looks in for
  repositories and worktrees, such as a projects folder or a tool's worktrees
  folder. balai looks for git repositories up to each scan folder's depth
  below it. Settings suggests scan folders by reading the configs of the
  developer tools it knows and by finding repositories under your home folder. A run reads only
  `config.toml`, apart from the weekly check (see [Runs](#runs)).
- The `[discovery]` table controls the weekly check. `tools = false` stops it
  from reading the tools' configs, and `home = false` stops it from scanning
  the home folder. Both default to `true`, and neither changes what Settings
  suggests.
- `never_suggest` lists the folders that Settings and the weekly check never
  suggest, such as `never_suggest = ["~/Desktop", "~/scratch/*"]`. Each entry
  is a pattern with the rules of a path target's `paths` (see
  [Targets](#targets)), and balai resolves symlinks before it compares. As in
  a `.gitignore`, a folder is left out when it matches an entry or sits inside
  a folder that matches one: `~/scratch/*` leaves out every folder below
  `~/scratch`, but not `~/scratch` itself. "Never ask again" adds the exact
  folder.
- A scan folder can set a depth for a tool that nests its worktrees, such as
  `{ path = "~/worktrees", depth = 2 }` for `<folder>/<repo>/<name>`. balai
  then looks up to that many levels below the scan folder, and never inside a
  repository or worktree it found, or inside a `.git` folder. The depth is a
  whole number of 1 or more and defaults to 1. `scan_folders` can mix plain
  paths and tables. A depth of 0 or one that isn't a whole number, a table
  with no `path`, or a table with any other key stops balai with an error
  that names the scan folder and the config file, such as
  `scan folder ~/worktrees in ~/.config/balai/config.toml has depth 0`, and
  exits with code 1. A repository found from two scan folders, or at two
  depths, counts once.
- balai runs the git calls that act on a whole repository, such as the fetch,
  `git worktree list`, `git worktree prune`, and `git worktree remove`, from
  its main checkout, which it resolves through git's common directory.
- balai resolves symlinks before comparing paths to the configured scan
  folders. A main checkout or bare repository under a scan folder brings all
  its linked worktrees into scope. A linked worktree under a scan folder
  brings in its repository even when the main checkout is outside every scan
  folder. balai then checks the repository's linked worktrees outside every
  scan folder by the usual rules, and makes each one it would remove a review
  with the tag `outside your folders`. For such a repository, balai lists
  unresolvable paths and stale records inside a scan folder under `Leave ...
  alone`, with `not cleaned up: main checkout outside your folders`, and
  skips pruning.
- Each target has its own table, `[targets.<name>]`. `enabled = false` turns
  the target off. A built-in target's table uses the target's name, such as
  `[targets.worktrunk-trash]`. Every table takes `unattended`, which defaults
  to `true` for the built-in targets except `containers` and `tmp`, and to
  `false` for `containers`, `tmp` and every target a user adds. An unattended
  run runs only the targets where it is `true`. The worktrees table also takes `idle_days`,
  `confirm_delete`, which defaults to `true`, and `unattended_fetch`, which
  defaults to `false`, and the Worktrunk trash,
  git temporary files and container tables also take `enabled`. A user's table for a built-in target overrides
  only the keys it sets. Path targets add `paths`, `older_than` and `type`, and
  command targets add `command`, `requires` and `dry_run`. A table with any
  other name adds a target. balai stops with a config error that names the
  target and the key when a table has an unknown key, lacks `paths` or
  `older_than`, has an invalid one, or mixes path keys with command keys.
- Each scan folder starts with `/` or `~/`, or is `~` alone. When a scan
  folder has any other form, such as `projects` or `~other/projects`, balai
  stops with an error that names the scan folder and the config file, and
  exits with code 1. It doesn't resolve such a scan folder against the current
  folder.

### Known tools

- Settings and the weekly check suggest the folders of the known tools as scan
  folders. The list of known tools is part of balai's code: each tool names
  its repositories folder, its worktrees folder, or both, each with a default
  and a depth. When you use a tool balai doesn't know, add its folder as a
  scan folder.
- A tool qualifies when it names one folder that can be a scan folder. Tools
  that place worktrees relative to each repository, such as Worktrunk, Claude
  Code, Zed, and VS Code's worktrees, don't qualify: a repository under a scan
  folder already brings in its linked worktrees.
- balai doesn't read the lists of folders a tool has opened, such as Claude
  Code's `projects` in `~/.claude.json` or Codex's `[projects]` tables. The
  scan of the home folder finds those repositories, and you add any other
  folder as a scan folder.
- balai counts a known tool when its config or one of its folders exists, and
  never checks that the app is installed. It honors the tools' environment
  variables, such as `T3CODE_HOME`, `CODEX_HOME`, and `GHQ_ROOT`.
- To find a folder, balai asks the tool's own CLI when it prints the folder,
  such as `ghq root --all`. Otherwise, or when the CLI exits with an error or
  doesn't answer within 2 seconds, it reads the tool's config with programs
  macOS ships: `plutil -extract` for JSON, with or without comments, `sqlite3`
  with `immutable=1` for SQLite, and `git config` for git config. It waits up
  to 10 seconds for `sqlite3` or `git config`. It reads TOML with the `toml`
  crate. A folder the config names replaces the default, and a tool's previous
  worktrees folders count while they exist.
- A missing config file or key gives the tool's default folder. A read fails
  when the config can't be read or parsed, or when its value has the wrong
  type, such as a number. balai then suggests the default folder, and the
  plan reports the failure as a skipped check, in the form of the others:

  ```
  tool config unreadable: T3 Code
    ~/.t3/userdata/settings.json: worktreesDirectory isn't a path
    default used: ~/.t3/worktrees
  ```

  Settings shows the same lines beside its suggestions. A failed read doesn't
  change the exit code, and the weekly check still counts as done.
- A value relative to each repository, such as Orca's `workspaceDir =
  ".orca/worktrees"`, places worktrees the way that doesn't qualify, so balai
  suggests nothing for that folder and says nothing. Any other value that
  doesn't start with `/` or `~/` is a failed read. A folder that doesn't exist
  gives no suggestion and no message.
- balai never suggests the home folder itself as a tool's folder, such as
  VS Code's `git.defaultCloneDirectory = "~"`. The scan of the home folder
  covers it.

The first list of known tools. Each depth is the number of levels from the
folder down to a repository or worktree. A depth marked _to verify_ is
inferred and needs a source before it's built.

| Known tool | Folder | Read from | Default | Depth |
| --- | --- | --- | --- | --- |
| T3 Code | Worktrees | `worktreesDirectory`, `previousWorktreesDirectories` in `~/.t3/userdata/settings.json` | `~/.t3/worktrees` | 2 |
| T3 Code | Repositories | `addProjectBaseDirectory` in the same file | None | 1, or 3 with `ghqCloneLayout` |
| Orca | Worktrees | `workspaceDir`, `workspaceDirHistory` in `profile-state.db` | `~/orca/workspaces` | 2 with `nestWorkspaces`, else 1 |
| Orca | Repositories | Default only | `~/orca/projects` | 1 |
| `ghq` | Repositories | `ghq root --all`, else `git config --get-all ghq.root` | `~/ghq` | 3 |
| `gwq` | Worktrees | `gwq config get worktree.basedir`, else `~/.config/gwq/config.toml` | `~/worktrees` | 4 with the default `naming.template` |
| VS Code | Repositories | `git.defaultCloneDirectory` in its user `settings.json` | None | 1 |
| Kiro | Repositories | `git.defaultCloneDirectory` in `~/Library/Application Support/Kiro/User/settings.json` | None | 1 |
| Conductor | Worktrees | Default only | `~/conductor/workspaces` | 2 |
| Codex app and CLI | Worktrees | `git-worktree-root` under `[desktop]` in `$CODEX_HOME/config.toml` | `$CODEX_HOME/worktrees` | 2 |
| Claude Squad | Worktrees | Default only | `~/.claude-squad/worktrees` | 1 |
| Windsurf | Worktrees | Default only | `~/.windsurf/worktrees` | 2 |
| Cursor | Worktrees | Default only | `~/.cursor/worktrees` | 2, _to verify_ |
| Herdr | Worktrees | `directory` under `[worktrees]` in `~/.config/herdr/config.toml`, or the file `HERDR_CONFIG_PATH` names | `~/.herdr/worktrees` | 2 |
| RepoBar | Repositories | `localProjects.rootPath` from `repobar settings show --json`, else its user defaults, `com.steipete.repobar` | None | `localProjects.maxDepth` from the same source, 4 when unset |
| GitHub Desktop | Repositories | Default only, its setting is in LevelDB | `~/Documents/GitHub` | 1 |
| JetBrains IDEs | Repositories | Default only, their settings are in XML per product and version | `~/IdeaProjects`, `~/PycharmProjects`, `~/WebstormProjects`, `~/GolandProjects`, `~/PhpstormProjects`, `~/RubymineProjects`, `~/CLionProjects`, `~/RiderProjects`, `~/RustroverProjects`, `~/RustProjects`, `~/DataspellProjects`, `~/DataGripProjects`, `~/AndroidStudioProjects` | 1 |

### Targets

- Users add path targets and command targets in the config, in the same
  format as the built-in ones. A path target removes matching paths older than
  an age. A command target runs a tool's cleanup command when the tool is
  installed.
- A path target's `paths` are patterns that start with `/` or `~/`. In each
  part of a pattern, `*` matches any part of a name and `?` one character,
  and neither matches the `.` that starts a hidden name. `older_than` is a
  number of days, such as `"14d"`. A match is old when nothing in it, down
  to the last file of a folder, changed within that age. balai lists a match
  inside another old match once, as part of it. `type = "file"` limits the
  target to regular files: the plan leaves out a match of another type, such
  as a folder or a symlink. Without `type`, a match of any type goes, except a
  socket or a folder that holds one, which no path target matches.
- Two path targets are built in and on by default: `codex-tmp` removes
  Codex's temporary checkouts, `~/.codex/.tmp/git-*`, and `t3-logs` removes
  the log files in T3 Code's logs folder, `~/.t3/userdata/logs/*`, and in its
  subfolders, `~/.t3/userdata/logs/*/*`, with `type = "file"`, so the
  subfolders stay, each after 14 days. A run plans path targets in the order of their names.
- The built-in path targets use these fixed paths and don't read `CODEX_HOME`
  or `T3CODE_HOME`, so an automatic run plans the same paths as an
  interactive one. When a tool's home folder is elsewhere, set `paths` in the
  target's table, such as `paths = ["~/work/codex/.tmp/git-*"]` in
  `[targets.codex-tmp]`. A built-in target whose tool isn't present matches
  nothing and plans nothing, with no skipped check.
- The `tmp` path target is built in and on by default, and doesn't run
  unattended by default. It removes what agents and test runners leave in
  `/private/tmp` after 1 day: its entries, `/private/tmp/*`, and each Claude
  Code session folder, `/private/tmp/claude-*/*/*`, since the `claude-<uid>`
  folder stays fresh while any session runs. It never matches a socket or a
  folder that holds one, and it
  skips an entry that a running process of the current user has as its
  working folder, or that holds such a folder, from the folders one
  `lsof -a -d cwd -u <uid>` call lists. When that call fails, balai skips
  the target and reports a skipped check. macOS
  deletes these files after 3 days or on restart; the target shortens the
  wait. `$TMPDIR` stays with macOS, because running apps keep live state
  there. An automatic run reads the `$TMPDIR` launchd gives it, not one
  that only a shell sets.
- A command target's `command` and optional `dry_run` are argument lists that
  balai runs without a shell. They run from the home folder, whatever folder
  balai started in, so an automatic run plans the same as an interactive one.
  `requires` names the program that must be on `PATH`. When that program isn't
  installed, balai skips the target and reports a skipped check. The plan
  shows the dry run's output, stdout then stderr, or the command when the
  target has no dry run. A dry run without output plans nothing, and a dry run
  that fails is a failed step. A dry run has 30 seconds and a command 5
  minutes.
- Two command targets are built in and on by default: `brew-autoremove` runs
  `brew autoremove`, with `brew autoremove --dry-run` as its dry run, and
  `mise-prune` runs `mise prune --yes`, with `mise ls --prunable`, which
  needs mise 2025.1.5 or newer and lists the versions `mise prune` would
  delete even when `MISE_QUIET` hides the output of `mise prune --dry-run`. A
  run plans command targets after path targets, in the order of their names.
- The container target, `containers`, is built in and on by default. It
  prunes Docker when a daemon answers `docker info` (Docker Desktop, OrbStack
  or Colima) and Podman when `podman info` answers, which on macOS needs a
  running machine. In each, it removes stopped containers, unused images and
  unused networks created more than 7 days before the plan, and never pods,
  volumes or build cache. Each runtime runs `container prune`,
  `image prune --all` and `network prune`, each with `--filter until=` the
  plan's cutoff. The plan lists the candidates from each runtime's list
  commands, filtered the same way. Podman's prunes don't report the space they
  free, so its summary names no size. After the prune, balai trims the VM
  disk with `fstrim` for Colima (when `docker info` names a Colima VM) and for
  the Podman machine; Docker Desktop and OrbStack reclaim the space
  themselves. When no runtime answers, balai reports a skipped check. A run
  plans it last.
- Worktrees are built into the code, because their rules need git.
- The Worktrunk trash target is built in and on by default. In each
  repository, it removes the entries that
  [Worktrunk](https://github.com/max-sixty/worktrunk) staged in its trash
  folder, `.git/wt/trash/`, more than 24 hours ago and that haven't changed
  since. Worktrunk stages a removed worktree there as `<name>-<unix time>`,
  and balai leaves every other entry alone.
- The `git-tmp` target is built in, on by default, and runs unattended. In
  each repository, it removes the temporary files that git leaves when a fetch
  stops halfway, such as `objects/pack/tmp_pack_*`, once they are 14 days old,
  git's own grace period. It matches what `git prune` treats as temporary, in
  the repository's common git folder: `objects/tmp_*`, `objects/pack/tmp_*`
  and `objects/<xx>/tmp_obj_*`. balai removes them itself and runs no git
  command: `git prune` also deletes unreachable commits, such as those of a
  deleted review with a detached HEAD, and `git gc` also repacks and expires
  reflogs. A download in progress keeps its file fresh, so balai takes no git
  lock, and it checks each file's age again right before removing it. The
  plan lists one line per repository, with the number of files and their
  size. A run plans it after the Worktrunk trash target.

### Runs

- Scheduling is off by default. Settings turns it on, writes a LaunchAgent, and
  suggests weekdays at 12:00. For each target, you choose whether it runs
  unattended.
- The schedule is the LaunchAgent's `StartCalendarInterval` dicts, and no
  config key holds it. A preset is a set of dicts: weekdays at a time is one
  dict per weekday from Monday to Friday, and every day at a time is one dict
  with no weekday.
- A custom schedule is a cron expression of 5 fields: minute, hour, day of
  month, month and day of week. Each field takes `*`, a number, a list `a,b`,
  a range `a-b`, or a step `*/n` or `a-b/n`. Day of week takes 0 to 7, with 0
  and 7 both Sunday. Names, `@` macros and the `L`, `W`, `?` and `#`
  extensions are refused with a hint. A field that holds every value it
  takes, such as `0-7` for day of week, counts as `*`. When both day fields
  are written without `*` and one holds every day, cron runs every day, so
  `0 9 1-31 * 1-5` is every day at 09:00. When one day field starts with `*`
  and both are restricted, as in `0 9 */2 * 1`, cron runs only on days both
  match, which launchd can't express, so the expression is refused with a
  hint.
- balai turns the expression into dicts: each restricted field becomes the
  set of its values, the dicts are the product of the restricted fields, and
  an unrestricted field is left out of every dict. When both day of month and
  day of week are restricted, cron runs on either, so balai writes the union
  of the two products. An expression that needs more than 100 dicts is
  refused with the count.
- Reading the LaunchAgent back gives the preset whose dicts it holds, in any
  order. Otherwise it gives the cron expression that writes those dicts, in
  normal form: each field as a list, with a range for 3 or more values in a
  row, so `*/15` reads back as `0,15,30,45`. Dicts no cron expression writes,
  such as a LaunchAgent written by hand, read back as a custom launchd
  schedule. A `StartCalendarInterval` with a key or value launchd doesn't
  take can't be read.
- Once every 7 days, an interactive run checks for suggested scan folders
  after it takes the lock and before it builds the plan. It reads the configs
  of the tools it knows and scans the home folder for up to 10 seconds, as
  Settings does. A dry run, a `--repo` run and an automatic run never check.
  balai stores the date of the last check in
  `~/Library/Application Support/balai/weekly-check.toml`, apart from the run
  record. The check is due when that date is 7 or more days old, or when the
  file is missing or unreadable. It writes the date when the check finishes:
  every question is answered, or there is none to ask. After Ctrl-C at a
  question, the next interactive run checks again. Settings writes the date too
  when it saves, so the next run doesn't ask again about the folders Settings
  listed. Leaving Settings writes nothing.
- A folder is a suggested scan folder unless `never_suggest` leaves it out or
  it holds only repositories that balai already finds through the scan
  folders. So a scan folder too shallow for a tool's folder comes back, for
  its depth. For each suggested scan folder, tool folders first, the run asks
  "Add `~/wt`?", or "Set depth 2 for `~/worktrees`?" for a scan folder too
  shallow. Yes adds the scan folder, or raises its depth, and plans it in this
  run. No asks again at the next weekly check. Never ask again adds the folder
  to `never_suggest`. balai writes each answer to the config right away,
  keeping its comments and order. After each Yes, the run works out the
  remaining suggested scan folders again, so it doesn't ask about a folder
  whose repositories the new scan folder finds.
- balai suggests a folder once, however many sources name it. Two paths name
  the same folder once balai expands `~` and resolves symlinks. The suggestion
  names every known tool that names the folder, such as "T3 Code, gwq", and
  leaves out the scan of the home folder when a tool names the folder. The
  scan folder gets the largest depth a source gives, and the path the first
  source in the list of known tools gives, with the home folder written as
  `~/`.
- The weekly check runs on the normal screen. While it reads and scans, the
  live line names the tool or the folder it's at, such as `Reading tool
  configs, 5 of 14: VS Code`, then `Scanning home folder: ~/code (8 s)`. Then
  it lists the suggested scan folders once under a heading, one line each: the
  folder, the change (`new`, or `1 → 2 levels deep`), the known tools that
  name it or `found in home folder`, and the number of repositories balai misses there. The list
  doesn't change as you answer. Then, before the live line of planning starts,
  the run asks each question with balai's one-question prompt on the normal
  screen. Only the weekly check keeps that prompt: the plan view and the Settings
  view replace it elsewhere. Under each question, a line names the sources and
  the repositories balai misses there. When the scan of the
  home folder stops at 10 seconds, the heading says so: `Weekly check  3 new
  folders · home scan stopped at 10 s`. The choices are Yes (`y`), No (`n`)
  and Never ask again (`x`), with No highlighted. A letter moves the
  highlight to its choice, only Enter answers, and Esc answers No. Each
  answer stays in the scrollback as one line with its question, and there is
  no going back to a question. A last line says how many answers balai saved
  and where. Ctrl-C at a question stops the run with exit code 130 and keeps
  the answers already saved. With no suggested scan folder, the run asks
  nothing and goes on to plan.

  ```
  Weekly check  3 new folders
    ~/worktrees             1 → 2 levels deep  T3 Code               2 repos
    ~/conductor/workspaces  new                Conductor             1 repo
    ~/code                  new                found in home folder  3 repos

  ? Set depth 2 for ~/worktrees? Yes
  ? Add ~/conductor/workspaces?
    Conductor · misses webapp-legacy
    y  Yes
  ➤ n  No
    x  Never ask again

  Saved 2 answers to ~/.config/balai/config.toml
  ```
- Settings lists the same suggested scan folders, and you pick any number of
  them. It lists a folder inside another suggested scan folder too, because a
  repository two scan folders find counts once. Each suggested scan folder
  shows the weekly check's four columns: the folder, the change, the sources
  and the number of repositories. A new folder starts unpicked, on a first run
  too. A folder you leave unpicked counts as No: Settings writes nothing for it,
  and the next weekly check can suggest it again. Settings has no Never ask
  again. A scan folder in the config starts picked, and unpicking it removes
  it from `scan_folders` with its depth. A scan folder too shallow for a
  tool's folder, such as `~/worktrees  1 → 2 levels deep  T3 Code  2 repos`, starts
  on the new depth, and you can keep its depth instead, which counts as No, or
  remove it. Settings never lowers a depth.
- An interactive run lists the merged worktrees and asks once to remove all of
  them. Then it asks about each review.
- After the worktree questions, an interactive run asks once for each other
  target with candidates, such as "Remove 3 worktrees in Worktrunk's trash (1.2 GB)?",
  or "Run mise prune --yes?" for a command target. The container question
  warns that stopped containers go with their data.
  No keeps that target's candidates and leaves the other targets as they are.
  A target with no candidates adds nothing to the plan and asks nothing.
- The same question gives the number of branches balai deletes and of
  repositories whose stale records it prunes. balai prunes only after you
  answer yes. It runs `git worktree prune` in each of those repositories, so
  it also prunes a record that went stale after the plan, and the summary
  counts the records that went.
- The plan lists the reviews by what deleting them would lose: uncommitted
  changes, submodules, commits not in the default branch, a failed fetch, an
  open pull request, no commits, a closed pull request, then a worktree
  outside every scan folder, which loses nothing. The review questions follow
  the same order.
- The plan and the final summary show the size of each candidate they list
  and each target's total. The plan ends with `Total` and the sum across
  targets. When a target removed or ran something, the summary ends with the
  space freed across targets, such as `Freed  1.2 GB`. When balai
  can't measure a candidate, the plan's sizes are a lower bound, and the
  summary shows the part it measured.
  A command target's size is unknown: the plan says so, and the summary shows
  the command's output. The container target's size is unknown too, and the
  summary shows the space Docker reports as freed. A command that exits with
  an error is a failed step with its output.
- A step that fails is logged, and the run continues.
- `balai` and `balai clean` exit with one of these codes, in a dry run too. A
  command started from the home screen gives its own code.
  - `0`: the run finished, found nothing to do, or you quit. Answering no,
    keeping a review, and a skipped check don't change the code. Quitting the
    home screen with `q` or Esc gives 0 too, and so does an
    automatic run that finds the lock held: it says so and removes nothing.
  - `1`: a step failed, such as a failed fetch, a fetch or `gh` call that
    didn't answer in time, or a removal that balai refused. balai also exits
    with 1 when it stops before the plan on a setup error: no config, a config
    it can't read or parse, no `scan_folders`, an invalid scan folder, or an
    invalid `never_suggest` entry. With no config, the error's hint says to
    run `balai settings`. Outside a dry run, a held lock (except in an
    automatic run) or no terminal that can move the cursor also gives 1, and
    so does bare `balai` without a terminal.
  - `2`: the arguments are wrong, or a `--repo` value matches no repository.
    balai stops before any fetch.
  - `130`: you pressed Ctrl-C on the home screen, in the plan view, in Settings,
    or at a question of the weekly check. It takes precedence over 1.
- Quitting the plan view removes nothing. balai leaves the view, drops the
  answers given so far, prints the plan's failed steps, then
  `Nothing removed.`. Ctrl-C adds `Stopped.` and exits with 130. `q` exits
  with 0, or with 1 when a step failed.
- Ctrl-C while balai plans, fetches, removes, or reads a worktree in the plan
  view ends the running `git` and `gh` calls and command targets' commands,
  and then the signal itself ends balai, with no summary. Your shell reports status 130. SIGTERM and SIGHUP
  end balai the same way, on any screen. On the home screen and in the plan
  view, balai first shows the cursor, leaves the alternate screen, and
  restores the terminal mode, as it does when it panics. Sent to balai alone,
  they don't reach a running `git` call, such as `git worktree remove`, which
  can keep running.
- After a run that asked a question, the summary opens with
  `Cleanup complete`, or `Cleanup incomplete` when a step failed.
- The summary lists each target under its heading, with a row for each thing
  that happened, such as `✓ Removed 7 merged  1.2 GB`, `✓ Deleted 7 branches`,
  `· Kept 22 you decided on`, `· Kept 161 used in the last 3 days` and
  `– Left 22 alone`. After the plan view, it repeats each target's skipped
  checks, since the plan view's screen is gone.
- Each target's failed steps are `✗` rows under its heading, the plan's first,
  such as a failed fetch, a failed dry run, or a call that didn't answer in
  time, then the removal's, so the scrollback explains every exit with 1.
- balai reports each skipped check, such as the pull request check when `gh`
  isn't installed, as a `◎` row under its target. A missing scan folder
  reads `folder not found: ~/code`, and one with no repositories reads
  `no repositories 2 levels down: ~/worktrees`. The hint is
  `if repositories sit deeper, set a depth for it in the config` at depth 1,
  and `if repositories sit deeper, raise its depth in the config` above it. A
  repository whose `origin` isn't on GitHub has no pull request check: its
  line among the worktrees to decide on says so, with the host.
- An automatic run writes its plan and its outcome to
  `~/Library/Logs/balai/balai.log`. It sends no macOS notification. Each run
  appends one block: a header with the time in UTC, `unattended run`, and
  balai's version, then what the run prints on stdout without colour, and an
  error that stops it, then the exit code. A run that finds the lock held
  appends one line. When a run starts, balai trims the log to the last 30
  runs. A dry run and an interactive run write nothing. A log balai can't
  write is a failed step, and the run continues.
- A finished interactive run, a finished automatic run, and a run stopped by
  a setup error write the run record to
  `~/Library/Application Support/balai/last-run.toml`, replacing the last one.
  The record holds when the run happened, whether it was interactive or
  unattended, the space it freed, its failed steps, its skipped checks, and
  each held candidate with its space and why it was held: you answered no, an
  automatic run keeps reviews, or its target doesn't run unattended. After a
  setup error, it holds the error and when it happened instead.
- An automatic run starts no program, runs no fetch, and looks up no pull
  requests for a target that doesn't run unattended. Its record holds that
  target's candidates found without them: a command target without a dry run
  holds its command. It lacks
  the candidates of a command target with a dry run and of container runtimes.
- These runs write no run record: a dry run, a run that finds the lock held, a
  plan view quit with `q` or Ctrl-C, and a run ended by a signal. A quit run
  removed nothing, and its record would clear the home screen's notice.
- balai writes the run record to a temporary file, then renames it, so a
  reader never sees half a record. A reader treats a record that lacks a field
  or has an unknown one, such as one from another balai version, as
  unreadable.
- Only one run works at a time. A second run stops with a message. A run that
  can remove takes the lock before it reads the config, so a setup error can
  write the run record. A dry run doesn't take it, so it works while another
  run removes.

### Screens

balai draws three screens, as [Mole](https://github.com/tw93/Mole) does: the
home screen, the plan view and the Settings screen. See
[ADR 0005](adr/0005-draw-the-interface-by-hand.md).

- The home screen and the plan view lay out at the terminal's width, from 40
  to 80 columns, with ASCII glyphs and without colour too. The Settings screen
  doesn't yet. A wider terminal gets the 80-column
  layout. Below 80 columns, text that doesn't fit wraps: the home screen's
  tagline and status move to their own lines, and an entry's description
  wraps under itself. The plan view wraps its plan, the review card, the
  question and the hint, and its header puts the question count on a second
  row. A resize wraps everything again at the new width.
- A screen needs 40 columns, and the rows its layout takes at the current
  width: the whole home screen, or the plan view's header, rules, question,
  choices, hint and one body row, up to 24 rows. A taller question scrolls in
  the body, and a resize brings it back into sight. Below that, a screen shows one line at the top left,
  `Make the window at least 52x12 (now 52x10).  Q Quit`, with an ASCII `x`
  and no colour. The size it names is the layout width and the rows needed
  at that width. Narrower than that line, it reads
  `Need 40x15 (now 36x24).  Q Quit`, cut to the width, so it stays one row.
  Only `q` and Ctrl-C work, with their meaning on that screen. The full
  screen comes back when the terminal grows.
- A resize repaints the screen at once. Each screen waits in one `select()` on
  the terminal and on signal-hook's self-pipe, wakes for a key, SIGWINCH,
  SIGTERM or SIGHUP, and reads a key only once a byte is ready.
- The terminal stays in raw mode for the whole screen, so Ctrl-C arrives as a
  key. Ctrl-Z and `Ctrl-\` do nothing.
- balai reads no mouse events. On the alternate screen, Mac terminals are
  expected to send the mouse wheel as arrow keys, which move the choice
  (not verified).
- Colours, emphasis, glyphs and the shared parts of every screen follow
  [`DESIGN.md`](../DESIGN.md).

#### Progress

- Planning, removal and a dry run show their progress as rows on the normal
  screen, as Mole does. The rows are append-only and stay in the scrollback.
  The current row is the live line: a spinner and its work, as
  [Copy](#copy) describes. When the work ends, the row gets `✓` in green and
  a short result, `◎` and the reason for a skipped check, or `✗` in the
  warning colour for a failure, whose output goes in the summary. A finished
  row that took 2 seconds or more ends with its seconds, such as `· 12s`.
  Without UTF-8 the marks read `+`, `-` and `x`, and without colour they are
  plain. There are no pending rows and no section headers.
- Planning shows one row per phase, then one per target that does its own
  work, such as a command target's dry run or the containers. Removal shows
  one row per target.

  ```
  ✓ Found 38 repositories in 3 scan folders
  ✓ Checked 180 worktrees
  ✓ Fetched 38 repositories · 12s
  ✓ Checked pull requests on GitHub for 21 repositories
  ✓ Measured sizes · 4.2 GB
  ✓ brew autoremove · found work
  ✗ mise prune --yes · dry run failed
  ◎ Containers · skipped, Docker and Podman aren't running
  ```

- The plan keeps its skipped-check rows, so the plan view still lists
  skipped checks.
- Each row is cut to fit the terminal width it reads when it draws.
- `balai clean --unattended`, with or without `--dry-run`, leaves no rows: its
  live line rewrites itself until the plan.

#### Home screen

- Bare `balai` draws the home screen at the top of the normal screen, not on
  the alternate screen, and it stays above the prompt when you quit:

  ```
  balai 0.2.0                                   Picking up after agents since 2026
  ────────────────────────────────────────────────────────────────────────────────
  Last clean  today, freed 84.9 MB          Automatic  weekdays at 12:00

  3 worktrees need your decision, since today.

  ➤ 1  Clean     Remove merged worktrees and leftovers
    2  Settings  Change balai settings

  ↑↓  |  Enter  |  1-2  |  Q Quit
  ```

- The masthead is one line: `balai` in bold blue with the version in grey on
  the left, and the tagline in green on the right, then a grey rule. The
  status line under it reads the run record and the LaunchAgent. Last clean
  shows when the last run happened and what it did (`freed 84.9 MB`,
  `no space freed` or `stopped`), or `never`. When balai measured none of
  what the run freed, it shows only when, such as `today`. Automatic shows the schedule,
  such as `weekdays at 12:00`, `cron 0 9,17 * * 1-5` or `custom launchd
  schedule`, or `off`. A file
  balai can't read shows `can't read`. The selected entry is
  cyan with `➤`, and the others are indented by two spaces. The hint line is
  grey. With ASCII glyphs, `➤` becomes `>`, `─` becomes `-` and `↑↓` becomes
  `up/down`. Without colour, the `>` alone marks the selection.
- ↑↓ move the selection and wrap around at either end, Enter starts the
  selected entry, and `1` and `2` start an entry directly. `q`,
  Esc and Ctrl-C quit and print nothing, Ctrl-C with 130. `j` and `k` do
  nothing.
- The home screen has no Dry run entry: Clean removes nothing until every
  question in the plan view is answered, and `q` leaves it with nothing
  removed. `balai clean --dry-run` stays for scripts and the schedule.
- Choosing an entry erases the home screen from the top and starts its
  command. Clean is `balai clean` and Settings is `balai settings`. The command runs
  as if you had typed it, then comes back to the home screen. A command typed
  directly exits when it ends. Ctrl-C exits everywhere.
- After the removal rows and the summary, a Clean started from the home
  screen waits on `Enter Home  |  V Details  |  Q Quit`. Enter goes back to
  the home screen, `v` prints the full summary below, as `--verbose` lists it,
  and `q` exits. A plan view quit with `q` goes back to the home screen at
  once, since nothing was removed. Settings goes back right after
  `Saved to <path>`.
- A notice line sits between the banner and the entries when there is
  something to do, and nothing shows on other days. It reads only the run
  record, the LaunchAgent `~/Library/LaunchAgents/io.github.osrim.balai.plist`
  the way Settings reads it back, and whether the log file exists: no `git`,
  `gh`, `launchctl` or network. A missing or unreadable file shows no notice.
  Only a run record of an automatic run counts, because you saw the summary
  of an interactive run. Clean replaces the run record, so the notice clears.
- One notice shows, the highest of these:
  1. **Missed runs:** the schedule is on, and two scheduled runs, counted from
     the LaunchAgent's dicts, were due since the later of the run record and
     when the LaunchAgent file last changed.
  2. **Setup error** in the last automatic run.
  3. **Failed step** in the last automatic run.
  4. **Held candidates** of the last automatic run.

  The widest form of each:

  ```
  No automatic run since Wed 10 Dec. Check it in Settings.
  The automatic run on Wed 10 Dec stopped. Log: ~/Library/Logs/balai/balai.log
  12 steps failed on Wed 10 Dec. Log: ~/Library/Logs/balai/balai.log
  12 worktrees need your decision and 15 items wait, since Wed 10 Dec.
  ```

  The held candidates line has two shorter forms,
  `3 worktrees need your decision, since today.` and
  `5 items wait to be removed, since today.`. Dates read `today`,
  `yesterday`, or `on Tue 9 Dec` (`since Tue 9 Dec` after "since"), in English
  and the Mac's local time. `Log: <log>` shows only when the log file exists.
  Each line uses only ASCII. The first three use the plan's warning style, and
  the held candidates line is plain.

#### Plan view

- An interactive run, from Clean or from `balai clean` typed directly, shows
  its progress as rows on the normal screen (see [Progress](#progress)).
  `balai clean` starts at the cursor and clears nothing. balai then opens the
  plan view on the alternate screen, which shows the plan and asks every
  question. balai removes nothing while the view is open. When you answer the
  last question, the view closes, and balai removes what got a yes, with the
  removal rows and the summary on the normal screen. The progress rows, the
  removal rows and the summary stay in the scrollback. There is no final
  "Remove now?" question. When the plan has no question, no view opens: balai
  prints the plan as plain text.

  ```
  Clean  2.6 GB to free in 8 cleanups                             question 9 of 12
  ────────────────────────────────────────────────────────────────────────────────

  Worktrees  194 in 40 repositories
    ✓ Will remove 4 merged  44.9 MB
    ✓ Decided on 5: deleting 1, keeping 4
    · Keep 161 used in the last 3 days

  Worktrunk trash
    ✓ Will remove 2  1.2 GB

  Codex temporary checkouts
    · Will keep 2

  T3 Code logs
    ➤ Remove 9  48.2 MB

  ────────────────────────────────────────────────────────────────────────────────
  ? Remove 9 T3 Code logs (48.2 MB)?
    y  Yes
  ➤ n  No
  ↑↓  |  Enter  |  V Details  |  ←→ Scroll  |  ⌫ Back  |  Q Quit
  ```

- The header is one line, then a rule. On the left go `Clean`, the planned
  total and the number of targets with candidates, or `Worktree 2 of 5` and
  the worktree during a review. On the right goes the question count, such as
  `question 9 of 12`.
- The body shows the plan as a dry run prints it, grouped under each
  target's heading, with the worktree reviews on one row, such as
  `? 21 need your decision  4.2 GB`. The row being asked about has a cyan,
  bold `➤` in place of its glyph. An answered row reads `✓ Will remove ...`
  in green for yes, `· Will keep ...` (or `· Won't run ...` for a command
  target) dimmed for no, and `✓ Decided on 5: deleting 1, keeping 4` once
  every review is answered.
- `v` toggles the details of the current section, the one marked `➤`: its
  full listing, as `--verbose` prints it, such as each path or a command
  target's output. When the details fit, the view keeps the lines above them
  in sight. A review card stays as it is.
- The rules hold the count of hidden lines, `↑ 5 more` in the header's and
  `↓ 18 more` in the footer's. There is no scrollbar.
- For a review, the review card replaces the body and scrolls in it. It shows
  the worktree's folder, why it's here, the last commit, the last change, the
  pull request, the commits not in the default branch, one per line
  (`4c1a9e2  Split the payment step`), the uncommitted files, and the warning
  (see [Worktree removal](#worktree-removal)). After the review, the body
  shows the plan again.
- `Last change` dates the newest change to the worktree's files or git state,
  the date the idle check uses, as `12 days ago (2026-12-02)` in the Mac's
  local time. A worktree with fresh edits on an old commit shows the date of
  the edits. A deleted file leaves no date. The card shows it even when the
  checkout changed since the plan, with the date the plan saw. The plan and
  `--verbose` don't show it.
- The footer holds the question, then one choice per line with its letter. A
  yes/no question offers `y  Yes` and `n  No` and starts on No. A review
  offers Keep it, Keep it and the N after it, Open the pull request (or the
  branch), Open the folder, Delete the worktree..., and Delete it and the
  other N in <repository>..., and starts on `k  Keep it`. For "Delete this worktree?", the lines that say what deleting removes go
  in the footer above the question, so the card stays in view.
- With `confirm_delete = false`, Delete reads what deleting loses and takes it
  as the answer without asking "Delete this worktree?", and the next question
  comes. It still asks when the losses hold something the card didn't show:
  an uncommitted file past the ones the card lists, submodules when the card's
  reason isn't `has submodules`, or any difference from the uncommitted files
  or the commits in no branch the card read. The removal checks the losses
  read at Delete again, as after a yes. An automatic run keeps every review
  whatever `confirm_delete` says.
- `r  Delete it and the other N in <repository>...` names the repository as
  the review's heading does. N counts the later unanswered reviews of the
  same repository whose checkout didn't change since the plan. Reviews are
  sorted by risk, not by repository, so they may come anywhere later. The
  choice shows only when N is 1 or more and Delete is offered.
- Delete it and the other N checks each covered checkout again, leaves out
  one that changed for its own turn, reads what deleting loses for the rest,
  then asks `? Delete these N worktrees?`, N counting this one,
  whatever `confirm_delete` says. The footer above the question lists each
  worktree's folder and its losses, as for "Delete this worktree?", with
  every uncommitted file of the worktrees the card didn't show. A worktree
  whose losses can't be read gets a `failed` line instead, and a yes keeps it
  and lists it under Failed. The question starts on No, and Esc chooses No.
  A yes answers Delete for each covered review, with its own losses: their
  turns are skipped, and the question count drops them.
- While balai reads a review's card, and while it reads what deleting loses
  after you choose Delete, a live line in the [Copy](#copy) form takes the
  footer's place, such as `⠹ Reading worktree, 4 of 12: ~/worktrees/app/fix`
  or `⠹ Reading what deleting loses: ~/worktrees/app/feature (3 s)`. The read
  runs off the screen's thread, so the spinner turns, and the seconds show
  after 2 quiet seconds. The body keeps what it showed. A resize redraws at
  once, and keys do nothing until the read ends, except Ctrl-C, which ends
  the read and balai as it does while balai plans (see [Runs](#runs)).
- ↑↓ move the choice, and Enter chooses it. A choice's letter chooses it at
  once: `y` and `n` answer a yes/no question, and on a review `k` keeps the
  worktree, `d` chooses Delete, `r` chooses Delete it and the other N, and
  `p`, `b` and `f` open the pull request,
  the branch or the folder. The view removes nothing until the last question
  is answered, and Backspace goes back, so a stray letter costs one
  Backspace. ←→ scroll the body by a page. Page Up, Page Down, Home and End
  scroll too, and stay out of the hint. No key scrolls by one line. Esc
  chooses No on a question and Keep it on a review, and stays out of the
  hint. `j` does nothing. Choice letters are lowercase, and none is `q`.
- Backspace goes back to the previous question with its earlier answer
  selected, and you can change it. From "Delete this worktree?", and from the question
  after a review, it goes back to the review's choices. After Delete it and
  the other N, that undoes the answer for every review it covered. On the first question
  it does nothing.
- `q` quits the view without asking, and Ctrl-C quits it too (see
  [Runs](#runs)).
- With ASCII glyphs, `➤` becomes `>`, `✓` becomes `+`, `·` becomes `-`, `─`
  becomes `-`, `↑↓` becomes `up/down`, `←→` becomes `left/right`, and `⌫`
  becomes `Bksp`. The hint line then reads
  `up/down  |  Enter  |  V Details  |  left/right Scroll  |  Bksp Back  |  Q Quit`.
  Without colour, the marker and the `✓` and `·` glyphs alone carry the
  meaning.

#### Settings screen

Settings asks its questions in a view on the alternate screen, laid out like the
plan view: a header, a body that scrolls, and a footer with the question. It
uses the plan view's glyphs, colours and ASCII forms. The weekly check keeps
its prompt on the normal screen.

- On the normal screen, Settings first prints the three lines for a missing
  config (see [Commands](#commands)), then a live line while it reads the
  tools' configs and scans the home folder, as the weekly check does. Then it
  opens the view.
- The header shows `Settings`, with `first run` after two spaces when balai has
  no config, and the step count on the right, such as `step 2 of 6`. The
  steps are Where to look, Idle period, Ask before deleting, Clean
  automatically, What to clean and Fetch first. The last two show only while
  the schedule is on. Until then, a dimmed line
  says they come once it's on.
- The body lists the steps. An answered step folds to one green line with its
  answer, the current step has a cyan, bold `➤` and shows its content, and a
  later step is one dimmed line:

  ```
  Settings  first run                                                  step 5 of 6
  ────────────────────────────────────────────────────────────────────────────────
  ✓ Where to look  3 folders: ~/.t3/worktrees and 2 more
  ✓ Idle period  3 days
  ✓ Ask before deleting  yes
  ✓ Clean automatically  weekdays at 12:00
  ➤ What to clean
    ➤ [x] Merged worktrees
      [x] Worktrees in Worktrunk's trash
      [ ] Old temporary files
      [ ] Stopped containers and unused images
  · Fetch first

  ────────────────────────────────────────────────────────────────────────────────
  ? What should the automatic run clean?
  Merged worktrees. Worktrees that need your decision always wait for you.
  ↑↓  |  Space Check  |  Enter Next  |  ⌫ Back  |  Q Quit
  ```

- Scan folders lists the suggested scan folders and the scan folders in the
  config, each with a `[x]` or `[ ]` box and the weekly check's four columns,
  then `+   Add a folder...`. A scan folder in the config starts
  checked, and a suggested folder unchecked (see [Runs](#runs)). A scan
  folder too shallow for a tool's folder is one row, and Space cycles its box
  through `[x]` (new depth), `[~]` (keep its depth) and `[ ]` (remove the scan
  folder). The line about the row says what the box leaves balai scanning,
  with no sentence about the box itself. A tool config Settings can't read adds
  its `tool config unreadable`
  lines (see [Known tools](#known-tools)) below the rows, dimmed, before the
  last row. The last row opens a field in the footer,
  `? Folder: ~/`. Enter adds the folder, checked, when it follows the rules for scan folders.
  Otherwise the footer shows why under the field, in the warning colour, and
  the field stays open.
- Idle period asks `? Leave worktrees alone for how long after their last
  change?` with `1  1 day`, `3  3 days`, `7  1 week` and `o  Other...`, and
  starts on the config's `idle_days`, or on 3 days. A value that isn't one of
  these shows as its own choice, such as `c  5 days`, in order of days.
  Other opens a `Days:` field in the footer that takes a whole number of 1 or
  more. Otherwise the footer shows why under the field, in the warning colour,
  and the field stays open. Settings asks it whether the schedule is on or off, and
  writes `idle_days` only when the answer differs from the config's value, or
  from 3 on a first run.
- Ask before deleting shows, whether the schedule is on or off, that with No
  balai still asks when deleting would lose something the review card didn't
  show, and asks `? Ask again before deleting a worktree?` with Yes and No,
  starting on `confirm_delete`.
- Clean automatically asks `? Clean automatically?` with `o  No, only when I run it`,
  `w  Weekdays at 12:00`, `e  Every day at 12:00` and
  `c  Custom schedule...`, and starts on the current schedule, or on No.
  The presets show 12:00, or the time of a preset schedule read back. Custom
  schedule opens a `Cron expression:` field in the footer (see
  [Runs](#runs)). A valid expression turns the schedule on, as the preset
  its dicts match when they match one. Otherwise the footer shows why under
  the field, in the warning colour, and the field stays open. A cron schedule read back
  adds `r  Cron 0 9,17 * * 1-5` before Custom schedule, and a custom launchd
  schedule adds `l  Custom launchd schedule` there. The question starts on
  either. Choosing the custom launchd schedule leaves the LaunchAgent as it
  is.
- What to clean lists every target by its label with a box, checked when it
  runs unattended, by the config's value or the default.
- Fetch first shows what `unattended_fetch` changes and its warnings in the
  body, and asks `? Fetch first, to catch work merged since your last fetch?`
  with Yes and No, starting on the config's value.
- The footer holds the question, the choices, a line about the row in focus,
  such as `~/.t3/worktrees: used by T3 Code, 14 repos, looks 2 levels deep.`,
  and the hint line. The rows with a box, on Where to look and What to clean,
  stay in the body under their step, and the body scrolls to keep the row in
  focus in sight. A field shows `Enter  |  Esc Close` as its hint.
- On Where to look, a folder's repository count is dimmed, and
  `+   Add a folder...` is dimmed until it has focus. The other colours are
  the questions' (see [`DESIGN.md`](../DESIGN.md#components)).
- ↑↓ move, Space checks a box, a choice's letter chooses it at once, and
  Enter chooses or goes to the next step. Backspace goes back one step and
  keeps its answers. On Where to look it does nothing, and the hint leaves it
  out. ←→, Page Up and Page Down scroll the body by a page, and Home and End
  scroll to either end; they stay out of the hint. `q`, Esc and Ctrl-C leave Settings (see
  [Commands](#commands)). In a field, every key types, Backspace deletes, Esc
  closes the field, and Enter submits it.
- After the last step, Settings closes the view, writes the config, and prints
  a summary on the normal screen, then `Saved to <path>`. It then writes the
  LaunchAgent and prints its pointer to a dry run:

  ```
  Settings
    Where to look        ~/.t3/worktrees, ~/code and 2 more
    Idle period          3 days
    Ask before deleting  yes
    Clean automatically  weekdays at 12:00
    What to clean        7 of 9
    Fetch first          no
  Saved to ~/.config/balai/config.toml
  ```

  With the schedule off, the summary has only Where to look, Idle period, Ask
  before deleting and Clean automatically.

### Safety

- balai never removes a path outside `$HOME`, or `$HOME` itself, after
  resolving symlinks. This applies to paths from user-defined targets too,
  but not to command targets or the container target: their tools remove
  files wherever they can write, such as `brew autoremove` in
  `/opt/homebrew`, or inside a VM. One exception: a path target may remove
  an entry inside `/private/tmp` that the current user owns, but never
  `/private/tmp` itself, nor an entry that is, holds, or sits inside a git
  checkout, nor `$TMPDIR`, an entry that holds it, or an entry inside it.
  Worktrees get no such exception.
  balai checks a worktree against this rule twice. When it builds the plan,
  it lists a clean merged worktree outside `$HOME` as skipped, which keeps
  exit code 0. Right before each removal, including a review's Delete, it
  checks again and keeps a worktree that fails the rule as a failed step.
  A path target checks each match the same way: the plan lists a match that
  fails the rule as skipped, whatever its age or type, including a symlink
  that points outside `$HOME`. In a target without `type`, a match that is a
  symlink inside `$HOME` goes as the link itself, never what it points at.
  Right before each removal, balai checks the match against the rule, its
  type and its age again, and keeps a match that changed since the plan.
- balai deletes permanently. It doesn't move files to the Trash.
- balai never forces the removal of a merged worktree. A merged worktree that
  has submodules becomes a review with the reason `has submodules`, because
  forcing its removal deletes commits that exist only in the submodule.
  Deleting a review asks a second question that names the folder and what is
  lost, unless `confirm_delete` is off and the card showed every loss.
  Deleting the rest of a repository always asks, naming each folder and what
  it loses. balai
  forces the removal only when the losses read at Delete held uncommitted
  files or submodules. It keeps the worktree when its uncommitted files, their
  contents, its submodules, or its commits in no branch changed after
  Delete.

### Copy

People read balai's output at a glance. These rules cover everything balai
prints: the plan, questions, progress, summaries, errors, hints and the
one-line descriptions in `--help`. The paragraphs of `--help`
are documentation and follow the docs' style.

- **Words:** name the object and the action, in words a first-time user
  knows. Address the person as "you" when a sentence is about them, as Mole
  does, such as `Worktrees that need your decision wait for you.` Leave out
  "please", "successfully" and exclamation marks. A question reads "Add
  `~/wt`?", never "Do you want balai to add `~/wt` to your scan folders?"
- **States:** one word per state, everywhere: `removed`, `deleted`, `kept`,
  `skipped`, `failed`, `pruned`, `stopped`.
- **Headings:** a noun, then extras after two spaces, such as
  `Worktrees  194 in 40 repositories` or `Weekly check  3 new folders`.
  Sentence case, no period.
- **Rows:** a verb, the count, and what the heading doesn't already say, then
  extras after two spaces, such as `Remove 4 merged  44.9 MB`. In a dry run,
  a row starts with `Would`, such as `Would remove 4 merged  44.9 MB`.
- **Extras:** on one line, joined with ` · `, such as
  `44.9 MB · and their 4 branches`.
- **Questions:** one clause that names the object exactly and ends with `?`,
  such as `? Remove 4 merged worktrees (44.9 MB) and delete 4 branches?`.
  Context goes on a line under the question.
- **Choices:** a verb phrase, such as `Keep it` or `Open the folder`. `...`
  ends only a choice that asks a follow-up question, such as
  `Delete the worktree...`.
- **Rows:** aligned columns, two spaces apart. A status tag is lowercase and
  one to three words, such as `uncommitted`, `PR open` or `new`.
- **Labels:** `<subject>: <state>`, lowercase, no period, such as
  `folder not found: ~/code`.
- **Errors:** an `error:` line names the one cause, and a `hint:` line gives
  the one thing to do next, starting with a verb, such as
  `hint: start it with / or ~/`.
- **Progress:** `<Verb>ing <noun>: <item>`, with `, N of M` before the colon
  when the total is known, and the elapsed time after 2 quiet seconds, such
  as `Fetching latest changes, 3 of 12: infra (24 s)` or
  `Scanning home folder: ~/code (8 s)`. The spinner shows that work goes on,
  so progress has no `...`.
- **Outcomes:** past tense, verb first, one row each, with no period, such as
  `Removed 3 merged  44.6 MB`. A sentence outside a row, such as
  `Nothing to clean.`, ends with a period, unless it ends with a path or a
  command, so it copies cleanly.
- **Lists in a line:** joined with `, ` and ` and `, with no serial comma. A
  list too long for the line ends with `and N more`.
- **Numbers:** digits, with the singular for 1: `1 repo`, `2 repos`.
  Durations read `24 s`, and sizes `44.9 MB`. A finished progress row is the
  exception: it reads `· 12s`.
- **Sizes:** a plan's size that misses what balai couldn't measure reads
  `at least 44.9 MB`, in the dry run, the plan view and its header, and
  `Total`. An outcome shows the bytes measured alone, such as
  `Removed 3 merged  44.6 MB` or `Freed  44.6 MB`, and no size when balai
  measured none of it.
- **Short forms:** `PR` and `repo` appear only in tags and columns. Headings,
  questions and sentences spell out `pull request` and `repository`.
- **Paths:** start with `~/` for the home folder, never in quotes.
- **Terms:** the ones [`GLOSSARY.md`](../GLOSSARY.md) defines, never the
  synonyms it avoids, with the interface names it gives: a built-in target
  shows its label, such as `Codex temporary checkouts`, and a target a user
  adds shows its config name. Tools keep their own names, such as `T3 Code`
  and `gwq`.
- **Width:** every line fits 80 columns, and a longer line wraps with a
  hanging indent. Each glyph, such as `→`, `·`, `✓` or `✗`, has an ASCII
  fallback.

### Implementation

- balai runs the `git` and `gh` CLIs instead of using libraries. See
  [ADR 0001](adr/0001-run-git-and-gh-clis.md).
- The crates are `clap`, `clap_complete` for the shell completion scripts,
  `serde`, `toml`, `console` to read keys and measure text width on the
  screens and at the questions balai draws, `anyhow`,
  `anstyle` for styled output, `rustix` for terminal and process control,
  with its `event` feature for the screens' `select()`, and `signal-hook` to
  end the `git` and `gh` calls on Ctrl-C, SIGTERM and SIGHUP, to wake the
  screens through its self-pipe, and to restore the terminal, with `tempfile`
  for tests. balai writes the escape sequences for the alternate screen and
  cursor positioning itself. See
  [ADR 0005](adr/0005-draw-the-interface-by-hand.md).
- One rendering path serves the plain output and the screens. The tests run
  balai in a pty whose emulator knows the alternate screen, cursor
  positioning and resizes, and snapshot each frame as text.
- The code is one crate, organized by concern: command line, config,
  worktrees, the `git` and `gh` runners, and the report. Each run builds a
  plan, then applies it, so a dry run stops after the plan. Each target
  implements the `Target` trait, which plans, lists the plan, applies it, and
  sums up the outcome. Worktrees are its first implementation.
- balai writes control characters in the text it prints as escapes, such as
  `\u{1b}` for ESC. This covers paths, names, commit subjects, `git` and `gh`
  output, and error messages, with or without colour. balai escapes the text,
  not the output stream, so its own styling and the live line's erase
  sequences reach the terminal. Usage errors, which `clap` prints, are
  exempt.

## Worktree removal

A worktree is **merged** when one of these is true:

- Its HEAD is in the default branch.
- Its HEAD is the exact commit of a merged pull request.

balai looks only at linked worktrees that are idle. The main checkout is never
a candidate. A linked worktree is idle when neither its files nor its git
state changed within its idle period, which defaults to 3 days. When balai
reads the git folder from the worktree's `.git` file, it checks the git state
first and does not inspect a recently used worktree further. Otherwise it lists
the files first.

For each idle linked worktree, balai does one of these:

- **Removes it** when it is merged, is clean, is unlocked, and has no
  submodules. A worktree has submodules in either of these cases:
  - Its git folder keeps submodule repositories. They stay after
    `git submodule deinit`.
  - A path that git tracks as a commit (a gitlink) holds a repository. This
    covers an initialized submodule and an embedded repository, a nested clone
    added with `git add`.

  balai also deletes the local branch when the branch points at the merged
  HEAD. Losing gitignored files, such as `.env` or local config, is accepted.
- **Skips it** when it's locked.
- **Makes it a review** in every other case. Examples are an open pull
  request, a pull request closed without merging, no pull request, a merged
  worktree with changes or submodules, or a worktree outside every scan folder
  (see [Config](#config)). An interactive run asks about each review. An
  automatic run keeps it.

For a review, an interactive run shows the last commit, the last change, the
commits ahead of the default branch, the commits that exist only in this branch, the pull
request state, and the uncommitted files. It reads the history at the commit
the plan saw. It offers to keep the worktree, open the pull request or branch
in the browser, open the folder, or delete the worktree. When the checkout's
HEAD or branch changed since the plan, it shows only the plan's facts and a
warning, and doesn't offer to delete the worktree. Deleting a review keeps its local branch, so its commits stay
recoverable.

The merge check works like this:

- An interactive run fetches the default branch first. An automatic run
  fetches only when you turn that on in Settings, because SSH agents that ask for
  approval could prompt with nobody present. See
  [ADR 0003](adr/0003-unattended-runs-do-not-fetch.md).
- After a failed fetch, balai skips the default-branch comparison. Only
  an exact HEAD match to a merged pull request can establish that a
  worktree is merged.
- balai fetches the first repository alone, then up to 8 at once.
- Each fetch passes `--no-auto-maintenance`, so git starts no background
  maintenance, `--no-write-fetch-head`, so git leaves `FETCH_HEAD` as it was,
  and `--no-recurse-submodules`, so git fetches nothing for submodules. These
  flags need git 2.29 or newer.
- balai runs each fetch and `gh` call without a terminal, so nothing can ask
  in the terminal for a passphrase, a host key, or a login. A fetch that needs
  one fails. An SSH agent's approval dialog, an askpass program, or a
  credential helper can still ask in a window.
- Each fetch and `gh` call has 30 seconds. When a host doesn't answer in time,
  balai stops every fetch to that host for the rest of the run, and those
  fetches fail. When a pull request lookup doesn't answer in time, balai looks
  up nothing more in that run.
- A repository without a remote uses its local default branch.
- The pull request rule needs `gh` 2.57 or newer, a GitHub remote, and a
  branch name that is valid UTF-8. Otherwise balai skips that check and
  reports it.
- balai asks `gh` about up to 50 of a repository's branches in one call, and
  runs one call at a time. See
  [ADR 0004](adr/0004-one-graphql-query-through-gh-api.md).
- A deleted remote branch alone doesn't prove that a worktree is merged.

## Open decisions

There are no open decisions. When one comes up, list it here, propose 2 or 3
options with a recommendation, and wait for a decision before you write code.
When the decision is made, move it to [Product decisions](#product-decisions).
