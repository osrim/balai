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

Built so far: the worktree, Worktrunk trash, path, command, and container
targets, and `balai clean`, with `--dry-run` (or `-n`), `--verbose` (or `-v`) and `--repo`. The other
decisions on this page are settled and come later: root depths, the reviews
of worktrees outside every root, the weekly check for suggested roots,
unattended runs,
`balai setup`, the known tools, the schedule, the log, the Homebrew tap,
and every other target.

- **Language:** Rust, shipped as a single CLI binary.
- **Platform:** macOS. Linux support comes later.
- **Distribution:** Homebrew, through the tap `osrim/tap`.
- **Portability:** balai works on any developer's setup. It hardcodes no
  paths and no tools to one machine, and skips a tool that isn't installed.
- **SwiftBar:** a SwiftBar plugin comes later, on top of the CLI. It isn't
  part of the first version.

### Commands

- `balai clean` starts an interactive run.
- `balai clean --dry-run` (or `-n`) prints the plan and removes nothing.
- `balai clean --verbose` (or `-v`) lists every worktree in the plan with its
  folder. Without it, a dry run sums up the landed worktrees in one line and
  counts the skipped ones.
- `balai clean --repo <REPO>` limits a run to the repositories it names, by
  the folder name of a main checkout or a path to it, among those found under
  the roots. Repeat it to name more. balai still finds every repository, but
  lists, fetches, reviews and prunes only the named ones. `--repo` limits the
  run to the repository targets: worktrees, Worktrunk trash and git temporary
  files. The targets
  that belong to no repository, such as path, command and container targets,
  sit out, and the plan names them.
- `balai clean --unattended` starts an unattended run. The schedule uses it.
- `balai setup` configures the schedule, the targets, and other settings. It
  writes the config and the LaunchAgent only after its last question. When
  you leave it earlier, it writes nothing and prints `Nothing saved.`: Ctrl-C
  exits with 130, and `q` or Esc with 0.
- On a first run, when balai has no config, `balai` with no command opens
  setup in place of the home screen, and exits when setup ends. A config that
  balai can't read or parse, or that has no `roots` or an invalid root, isn't
  a first run: balai stops with the setup error. `balai clean` never opens
  setup. The home screen's Setup entry, `balai setup` and a first run open the
  same setup.

A flag that removes more or skips a question never gets a short form, so a
mistyped letter can't widen a run. Examples, hints and docs spell flags in full.

A flag sets the mode. balai never guesses it from whether a terminal is
attached, so an unattended run never waits for input.

### Config

- balai reads TOML from `$XDG_CONFIG_HOME/balai/config.toml`, which defaults
  to `~/.config/balai/config.toml`. See
  [ADR 0002](adr/0002-config-in-xdg-config-home.md).
- The config lists the roots, the folders balai looks in for repositories and
  worktrees, such as a projects folder or a tool's worktrees folder. balai
  looks for git repositories one level below each root. Setup suggests roots
  by reading the configs of the developer tools it knows and by finding
  repositories under your home folder. A run reads only `config.toml`, apart
  from the weekly check (see [Runs](#runs)).
- The `[discovery]` table controls the weekly check. `tools = false` stops it
  from reading the tools' configs, and `home = false` stops it from scanning
  the home folder. Both default to `true`, and neither changes what setup
  suggests.
- `never_suggest` lists the folders that setup and the weekly check never
  suggest, such as `never_suggest = ["~/Desktop", "~/scratch/*"]`. Each entry
  is a pattern with the rules of a path target's `paths` (see
  [Targets](#targets)), and balai resolves symlinks before it compares. As in
  a `.gitignore`, a folder is left out when it matches an entry or sits inside
  a folder that matches one: `~/scratch/*` leaves out every folder below
  `~/scratch`, but not `~/scratch` itself. "Never ask again" adds the exact
  folder.
- A root can set a depth for a tool that nests its worktrees, such as
  `{ path = "~/worktrees", depth = 2 }` for `<folder>/<repo>/<name>`. balai
  then looks up to that many levels below the root, and never inside a
  repository or worktree it found. The depth defaults to 1.
- balai runs the git calls that act on a whole repository, such as the fetch,
  `git worktree list`, `git worktree prune`, and `git worktree remove`, from
  its main checkout, which it resolves through git's common directory.
- balai resolves symlinks before comparing paths to the configured roots.
  A main checkout or bare repository under a root brings all its linked
  worktrees into scope. A linked worktree under a root brings in its
  repository even when the main checkout is outside every root. balai then
  checks the repository's linked worktrees outside every root by the usual
  rules, and makes each one it would remove a review with the reason
  `outside every root` (tag `outside roots`). For such a repository, balai
  reports unresolvable paths and in-root stale records under Skipped, and
  skips pruning.
- Each target has its own table, `[targets.<name>]`. `enabled = false` turns
  the target off. A built-in target's table uses the target's name, such as
  `[targets.worktrunk-trash]`. The Worktrunk trash, git temporary files and
  container tables take only `enabled`. A user's table for a built-in target overrides
  only the keys it sets. Path targets add `paths`, `older_than` and `type`, and
  command targets add `command`, `requires` and `dry_run`. A table with any
  other name adds a target. balai stops with a config error that names the
  target and the key when a table has an unknown key, lacks `paths` or
  `older_than`, has an invalid one, or mixes path keys with command keys.
- Each root starts with `/` or `~/`, or is `~` alone. When a root has any
  other form, such as `projects` or `~other/projects`, balai stops with an
  error that names the root and the config file, and exits with code 1. It
  doesn't resolve such a root against the current folder.

### Known tools

- Setup and the weekly check suggest the folders of the known tools as roots.
  The list of known tools is part of balai's code: each tool names its
  repositories folder, its worktrees folder, or both, each with a default and
  a depth. When you use a tool balai doesn't know, add its folder as a root.
- A tool qualifies when it names one folder that can be a root. Tools that
  place worktrees relative to each repository, such as Worktrunk, Claude Code,
  Zed, and VS Code's worktrees, don't qualify: a repository under a root
  already brings in its linked worktrees.
- balai doesn't read the lists of folders a tool has opened, such as Claude
  Code's `projects` in `~/.claude.json` or Codex's `[projects]` tables. The
  scan of the home folder finds those repositories, and you add any other
  folder as a root.
- balai counts a known tool when its config or one of its folders exists, and
  never checks that the app is installed. It honors the tools' environment
  variables, such as `T3CODE_HOME`, `CODEX_HOME`, and `GHQ_ROOT`.
- To find a folder, balai asks the tool's own CLI when it prints the folder,
  such as `ghq root --all`. Otherwise, or when the CLI exits with an error or
  doesn't answer within 2 seconds, it reads the tool's config with programs
  macOS ships: `plutil -extract` for JSON, with or without comments, `sqlite3`
  with `immutable=1` for SQLite, and `git config` for git config. It reads
  TOML with the `toml` crate. A folder the config names replaces the default,
  and a tool's previous worktrees folders count while they exist.
- A missing config file or key gives the tool's default folder. A read fails
  when the config can't be read or parsed, or when its value has the wrong
  type, such as a number. balai then suggests the default folder, and the
  plan reports the failure under Skipped checks, in the form of the other
  skipped checks:

  ```
  tool config unreadable: T3 Code
    ~/.t3/userdata/settings.json: worktreesDirectory isn't a path
    default used: ~/.t3/worktrees
  ```

  Setup shows the same lines beside its suggestions. A failed read doesn't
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
| RepoBar | Repositories | `localProjects.rootPath` from `repobar settings show --json`, else its user defaults, `com.steipete.repobar` | None | 1 |
| GitHub Desktop | Repositories | Default only, its setting is in LevelDB | `~/Documents/GitHub` | 1 |
| JetBrains IDEs | Repositories | Default only, their settings are in XML per product and version | `~/IdeaProjects` and the other `~/<Product>Projects` | 1 |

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
  as a folder or a symlink. Without `type`, a match of any type goes.
- Two path targets are built in and on by default: `codex-tmp` removes
  Codex's temporary checkouts, `~/.codex/.tmp/git-*`, and `t3-logs` removes
  the log files in T3 Code's logs folder, `~/.t3/userdata/logs/*`, and in its
  subfolders, `~/.t3/userdata/logs/*/*`, with `type = "file"`, so the
  subfolders stay, each after 14 days. A run plans path targets in the order of their names.
- The built-in path targets use these fixed paths and don't read `CODEX_HOME`
  or `T3CODE_HOME`, so an unattended run plans the same paths as an
  interactive one. When a tool's home folder is elsewhere, set `paths` in the
  target's table, such as `paths = ["~/work/codex/.tmp/git-*"]` in
  `[targets.codex-tmp]`. A built-in target whose tool isn't present matches
  nothing and plans nothing, with no skipped check.
- The `tmp` path target is built in and on by default, and doesn't run
  unattended by default. It removes what agents and test runners leave in
  `/private/tmp` after 1 day: its entries, `/private/tmp/*`, and each Claude
  Code session folder, `/private/tmp/claude-*/*/*`, since the `claude-<uid>`
  folder stays fresh while any session runs. It never matches a socket, and it
  skips an entry that a running process of the current user has as its
  working folder, which one `lsof -a -d cwd -u <uid>` call lists. When that
  call fails, balai skips the target and reports a skipped check. macOS
  deletes these files after 3 days or on restart; the target shortens the
  wait. `$TMPDIR` stays with macOS, because running apps keep live state
  there.
- A command target's `command` and optional `dry_run` are argument lists that
  balai runs without a shell, and `requires` names the program that must be
  on `PATH`. When that program isn't installed, balai skips the target and
  reports a skipped check. The plan shows the dry run's output, stdout then
  stderr, or the command when the target has no dry run. A dry run without
  output plans nothing, and a dry run that fails is a failed step. A dry run
  has 30 seconds and a command 5 minutes.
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

- Scheduling is off by default. Setup turns it on, writes a LaunchAgent, and
  suggests weekdays at 12:00. For each target, you choose whether it runs
  unattended.
- Once every 7 days, an interactive run checks for suggested roots before it
  builds the plan. It reads the configs of the tools it knows and scans the
  home folder for up to 10 seconds, as setup does. A dry run, a `--repo` run
  and an unattended run never check. balai stores the date of the last check
  with the run record.
- A folder is a suggested root unless `never_suggest` leaves it out or it
  holds only repositories that balai already finds through the roots. So a
  root too shallow for a tool's folder comes back, for its depth. For each
  suggested root, tool folders first, the run asks "Add `~/wt`?", or "Set
  depth 2 for `~/worktrees`?" for a root too shallow. Yes adds the
  root, or raises its depth, and plans it in this run. No asks again at the
  next weekly check. Never ask again adds the folder to `never_suggest`.
  balai writes each answer to the config right away, keeping its comments and
  order. After each Yes, the run works out the remaining suggested roots
  again, so it doesn't ask about a folder whose repositories the new root
  finds.
- balai suggests a folder once, however many sources name it. Two paths name
  the same folder once balai expands `~` and resolves symlinks. The suggestion
  names every known tool that names the folder, such as "T3 Code, gwq", and
  leaves out the scan of the home folder when a tool names the folder. The
  root gets the largest depth a source gives, and the path the first source
  in the list of known tools gives, with the home folder written as `~/`.
- The weekly check runs on the normal screen. While it reads and scans, the
  live line names the tool or the folder it's at, such as
  `Reading tool configs, 5 of 14: VS Code`, then
  `Scanning home folder: ~/code (8 s)`. Then it lists the suggested
  roots once under a heading, one line each: the folder, the change (`add`,
  or `depth 1 → 2`), the known tools that name it or `home scan`, and the
  number of repositories balai misses there. The list doesn't change as you
  answer. Then the run asks with the prompt setup uses, before the live line
  of planning starts. Under each question, a line names the sources and the
  repositories balai misses there. When the scan of the home folder stops at
  10 seconds, the heading says so: `Weekly check  3 new folders · home scan
  stopped at 10 s`. The choices are Yes (`y`), No (`n`) and
  Never ask again (`x`), with No highlighted, and Esc answers No. Each answer
  stays in the scrollback as one line with its question, and there is no
  going back to a question. A last line says how many answers balai saved and
  where. Ctrl-C at a question stops the run with exit code 130 and keeps the
  answers already saved. With no suggested root, the run asks nothing and goes
  on to plan.

  ```
  Weekly check  3 new folders
    ~/worktrees             depth 1 → 2  T3 Code    2 repos
    ~/conductor/workspaces  add          Conductor  1 repo
    ~/code                  add          home scan  3 repos

  ? Set depth 2 for ~/worktrees? Yes
  ? Add ~/conductor/workspaces?
    Conductor · misses webapp-legacy
    y  Yes
  > n  No
    x  Never ask again

  Saved 2 answers to ~/.config/balai/config.toml
  ```
- Setup lists the same suggested roots, and you pick any number of them. It
  lists a folder inside another suggested root too, because a repository two
  roots find counts once. Each suggested root shows the weekly check's four
  columns: the folder, the change, the sources and the number of
  repositories. A root too shallow for a tool's folder, such as
  `~/worktrees  depth 1 → 2  T3 Code  2 repos`, starts picked. Keeping it
  picked writes the depth. Setup never lowers a depth.
- An interactive run lists the landed worktrees and asks once to remove all of
  them. Then it asks about each review.
- After the worktree questions, an interactive run asks once for each other
  target with candidates, such as "Remove 3 Worktrunk trash entries (1.2 GB)?",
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
  open pull request, no commits, then a closed pull request. The review
  questions follow the same order.
- The plan and the final summary show the size of each candidate they list
  and each target's total. When two or more targets list candidates, the plan
  ends with `Total` and their sum. When two or more targets remove or run
  something, the summary ends with the space they freed, such as
  `Freed 1.2 GB in total.` When balai can't measure a candidate, a total is a
  lower bound, and a total with nothing measured in it doesn't show.
  A command target's size is unknown: the plan says so, and the summary shows
  the command's output. The container target's size is unknown too, and the
  summary shows the space Docker reports as freed. A command that exits with
  an error is a failed step with its output.
- A step that fails is logged, and the run continues.
- `balai clean` exits with one of these codes, in a dry run too:
  - `0`: the run finished, or found nothing to do. Answering no, keeping a
    review, and a skipped check don't change the code.
  - `1`: a step failed, such as a failed fetch, a fetch or `gh` call that
    didn't answer in time, or a removal that balai refused. balai also exits
    with 1 when it stops before the plan on a setup error: no config, a
    config it can't read or parse, no `roots`, or an invalid root. With no
    config, the error's hint says to run `balai setup`. Outside a
    dry run, a held lock or no terminal that can move the cursor also gives 1.
  - `2`: the arguments are wrong, or a `--repo` value matches no repository.
    balai stops before any fetch.
  - `130`: in an interactive run, you pressed Ctrl-C at a question. balai
    prints the summary so far, ends it with `Stopped.`, and removes nothing
    more.
- Ctrl-C at any other time, while balai plans, fetches, or removes, ends the
  running `git` and `gh` calls and command targets' commands, and then the
  signal itself ends balai, with no summary. Your shell reports status 130.
  SIGTERM and SIGHUP end balai, its fetch and `gh` calls, and the commands the
  same way. Sent to balai alone, they don't reach a
  running `git` call, such as `git worktree remove`, which can keep running.
- balai reports each skipped check, such as the pull request check when `gh`
  isn't installed. A repository whose `origin` isn't on GitHub has no pull
  request check: its line in the Review section says so, with the host.
- An unattended run writes its plan and its outcome to
  `~/Library/Logs/balai/balai.log`. It sends no macOS notification.
- Only one run works at a time. A second run stops with a message. A run that
  can remove takes the lock before it builds the plan. A dry run doesn't take
  it, so it works while another run removes.

### Safety

- balai never removes a path outside `$HOME`, or `$HOME` itself, after
  resolving symlinks. This applies to paths from user-defined targets too,
  but not to command targets or the container target: their tools remove
  files wherever they can write, such as `brew autoremove` in
  `/opt/homebrew`, or inside a VM. One exception: a path target may remove
  an entry inside `/private/tmp` that the current user owns, but never
  `/private/tmp` itself. Worktrees get no such exception.
  balai checks a worktree against this rule twice. When it builds the plan,
  it lists a clean landed worktree outside `$HOME` as skipped, which keeps
  exit code 0. Right before each removal, including a review's Delete, it
  checks again and keeps a worktree that fails the rule as a failed step.
  A path target checks each match the same way: the plan lists a match that
  fails the rule as skipped, whatever its age or type, including a symlink
  that points outside `$HOME`. In a target without `type`, a match that is a
  symlink inside `$HOME` goes as the link itself, never what it points at.
  Right before each removal, balai checks the match against the rule, its
  type and its age again, and keeps a match that changed since the plan.
- balai deletes permanently. It doesn't move files to the Trash.
- balai never forces the removal of a landed worktree. A landed worktree that
  has submodules becomes a review with the reason `has submodules`, because
  forcing its removal deletes commits that exist only in the submodule.
  Deleting a review asks a second question that names the folder and what is
  lost. balai forces the removal only when that question named uncommitted
  files or submodules. It keeps the worktree when its uncommitted files, their
  contents, its submodules, or its commits in no branch changed after the
  question.

### Copy

People read balai's output at a glance. These rules cover everything balai
prints: the plan, questions, progress, summaries, errors, hints and the
one-line descriptions in `--help`. The paragraphs of `--help`
are documentation and follow the docs' style.

- **Words:** name the object and the action. Leave out "balai" as the
  subject, "you", "please", "successfully" and exclamation marks. A question
  reads "Add `~/wt`?", never "Do you want balai to add `~/wt` to your roots?"
- **States:** one word per state, everywhere: `removed`, `deleted`, `kept`,
  `skipped`, `failed`, `pruned`, `stopped`.
- **Headings:** a verb or noun, the count and the noun, then extras after two
  spaces, such as `Remove 4 landed worktrees  44.9 MB` or
  `Weekly check  3 new folders`. Sentence case, no period.
- **Extras:** on one line, joined with ` · `, such as
  `44.9 MB · deletes 4 branches`.
- **Questions:** one clause that names the object exactly and ends with `?`,
  such as `? Remove 4 landed worktrees (44.9 MB) and delete 4 branches?`.
  Context goes on a line under the question.
- **Choices:** a verb phrase, such as `Keep it` or `Open the folder`. `...`
  ends only a choice that asks a follow-up question, such as
  `Delete the worktree...`.
- **Rows:** aligned columns, two spaces apart. A status tag is lowercase and
  one to three words, such as `uncommitted`, `PR open` or `add`.
- **Labels:** `<subject>: <state>`, lowercase, no period, such as
  `root not found: ~/code`.
- **Errors:** an `error:` line names the one cause, and a `hint:` line gives
  the one thing to do next, starting with a verb, such as
  `hint: start it with / or ~/`.
- **Progress:** `<Verb>ing <noun>: <item>`, with `, N of M` before the colon
  when the total is known, and the elapsed time after 2 quiet seconds, such
  as `Fetching repositories, 3 of 12: infra (24 s)` or
  `Scanning home folder: ~/code (8 s)`. The spinner shows that work goes on,
  so progress has no `...`.
- **Outcomes:** past tense, verb first, one sentence each, ending with a
  period, such as `Removed 3 landed worktrees. Freed 44.6 MB.` A line that
  ends with a path or a command has no period, so it copies cleanly.
- **Lists in a line:** joined with `, ` and ` and `, with no serial comma. A
  list too long for the line ends with `and N more`.
- **Numbers:** digits, with the singular for 1: `1 repo`, `2 repos`.
  Durations read `24 s`, and sizes `44.9 MB`.
- **Short forms:** `PR` and `repo` appear only in tags and columns. Headings,
  questions and sentences spell out `pull request` and `repository`.
- **Paths:** start with `~/` for the home folder, never in quotes.
- **Terms:** the ones [`GLOSSARY.md`](../GLOSSARY.md) defines, never the
  synonyms it avoids. Tools keep their own names, such as `T3 Code` and `gwq`.
- **Width:** every line fits 80 columns, and a longer line wraps with a
  hanging indent. Each glyph, such as `→`, `·`, `✓` or `✗`, has an ASCII
  fallback.

### Implementation

- balai runs the `git` and `gh` CLIs instead of using libraries. See
  [ADR 0001](adr/0001-run-git-and-gh-clis.md).
- The crates are `clap`, `serde`, `toml`, `console` to read the keys of the
  questions balai draws, `anyhow`, `anstyle` for styled output, `rustix` for
  terminal and process control, and `signal-hook` to end the `git` and `gh`
  calls on Ctrl-C, with `tempfile` for tests.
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

A worktree has **landed** when one of these is true:

- Its HEAD is in the default branch.
- Its HEAD is the exact commit of a merged pull request.

balai looks only at linked worktrees that are idle. The main checkout is never
a candidate. A linked worktree is idle when neither its files nor its git
state changed within its idle period, which defaults to 3 days. When balai
reads the git folder from the worktree's `.git` file, it checks the git state
first and does not inspect a recently used worktree further. Otherwise it lists
the files first.

For each idle linked worktree, balai does one of these:

- **Removes it** when it has landed, is clean, is unlocked, and has no
  submodules. A worktree has submodules in either of these cases:
  - Its git folder keeps submodule repositories. They stay after
    `git submodule deinit`.
  - A path that git tracks as a commit (a gitlink) holds a repository. This
    covers an initialized submodule and an embedded repository, a nested clone
    added with `git add`.

  balai also deletes the local branch when the branch points at the landed
  HEAD. Losing gitignored files, such as `.env` or local config, is accepted.
- **Skips it** when it's locked.
- **Makes it a review** in every other case. Examples are an open pull
  request, a pull request closed without merging, no pull request, a landed
  worktree with changes or submodules, or a worktree outside every root (see
  [Config](#config)). An interactive run asks about each
  review. An unattended run keeps it.

For a review, an interactive run shows the last commit, the commits ahead of
the default branch, the commits that exist only in this branch, the pull
request state, and the uncommitted files. It reads the history at the commit
the plan saw. It offers to keep the worktree, open the pull request or branch
in the browser, open the folder, or delete the worktree. When the checkout's
HEAD or branch changed since the plan, it shows only the plan's facts and a
warning, and doesn't offer to delete the worktree. Deleting a review keeps its local branch, so its commits stay
recoverable.

The landed check works like this:

- An interactive run fetches the default branch first. An unattended run
  fetches only when you turn that on in setup, because SSH agents that ask for
  approval could prompt with nobody present. See
  [ADR 0003](adr/0003-unattended-runs-do-not-fetch.md).
- After a failed fetch, balai skips the default-branch comparison. Only
  an exact HEAD match to a merged pull request can establish landing.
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
- A deleted remote branch alone doesn't prove that a worktree has landed.

## Open decisions

There are no open decisions. When one comes up, list it here, propose 2 or 3
options with a recommendation, and wait for a decision before you write code.
When the decision is made, move it to [Product decisions](#product-decisions).
