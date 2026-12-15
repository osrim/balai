# Changelog

What each release changes for people who run `balai`. To add an entry, run
`/start-release X.Y.Z`, as [Releasing](docs/releasing.md) describes.

## Unreleased

## [0.3.0](https://github.com/osrim/balai/releases/tag/v0.3.0) (2026-12-15)

balai 0.3.0 makes reviewing worktrees take fewer keys: a letter answers at once, and one answer can delete the rest of a repository's reviews. `balai setup` is now `balai settings`, which also sets the idle period, whether Delete asks again, and a custom schedule.

### Upgrading

- **Action required:** `balai setup` is now `balai settings`, with no alias, so replace it in your scripts and shell aliases. The home screen's Setup entry is now Settings. (#145)
- In the plan view and in Settings, a choice's letter chooses it at once, where it used to only move the highlight. The plan view still removes nothing until the last answer, and Backspace goes back. (#145)
- A config with `confirm_delete`, or a LaunchAgent with a custom schedule, stops balai 0.2.0 with an error: remove them before you go back to it. (#145)

### Highlights

Reviewing worktrees takes fewer keys. `k` keeps a worktree and `d` deletes it, with no Enter. Set `confirm_delete = false` in `[targets.worktrees]`, and Delete stops asking "Delete this worktree?" unless deleting would lose something the review card didn't show. `r` deletes the worktree and the other unanswered reviews of its repository, after one question that lists each worktree and what it loses. (#145)

`balai settings` asks for the idle period and whether Delete asks again, beside the scan folders and the schedule. The schedule takes a cron expression, such as `0 9,17 * * 1-5`, in place of a time, and the home screen shows it. Settings leaves a LaunchAgent schedule you wrote by hand as it is. (#145)

### Changes

- The review card shows the worktree's last change, such as `12 days ago (2026-12-02)`, so fresh edits on an old commit no longer look abandoned. (#145)
- While balai reads a worktree for its review card, or reads what deleting it loses, a live line in the footer shows the progress, and Ctrl-C stops balai. (#145)

### Fixes

- The summary and the home screen show what a run freed without "at least", and leave the size out when balai measured none of it. (#145)

## [0.2.0](https://github.com/osrim/balai/releases/tag/v0.2.0) (2026-12-12)

balai 0.2.0 cleans on a schedule with nobody at the Mac, and asks every question on one screen before it removes anything. `balai setup` writes the config for you, with scan folders suggested from the developer tools you use.

### Upgrading

- `balai` with no command opens the home screen, or `balai setup` when there is no config, where it used to print the help. `balai --help` still prints it. (#113)
- Two new targets are on by default. `git-tmp` removes the temporary files a stopped git fetch leaves in a repository once they are 14 days old, and automatic runs run it. `tmp` removes your entries in `/private/tmp` once they are 1 day old, and only an interactive run asks about it. Set `enabled = false` in `[targets.git-tmp]` or `[targets.tmp]` to turn one off. (#112, #114)
- A path target you added may now remove an entry you own in `/private/tmp`, where it used to skip it, and no path target removes a socket or a folder that holds one. (#114)
- Once every 7 days, an interactive `balai clean` runs the weekly check before it plans: it asks about each folder it would add as a scan folder, and writes your answer to `scan_folders` or `never_suggest`. Set `tools = false` and `home = false` under `[discovery]` to turn it off. (#130)

### Highlights

`balai clean --unattended` starts an automatic run: it needs no terminal, asks nothing, removes what meets the rules, and keeps every worktree that needs your decision. It runs only the targets whose table sets `unattended = true`. `balai setup` schedules it through a LaunchAgent, on weekdays or every day at a time you pick. Each automatic run appends what it did to `~/Library/Logs/balai/balai.log`, and the home screen shows a notice when a run was missed, failed a step, or left worktrees for you. (#100, #102, #104, #122, #123, #124, #125)

`balai` opens the home screen: when the last clean ran, when the automatic run is due, and entries for Clean and Setup. A run started there comes back to it. An interactive run shows the plan and asks every question in the plan view, and removes nothing until the last answer. Backspace goes back a question, and a worktree's review card now lists each commit ahead of the default branch. Both screens fit a terminal from 40 columns wide and redraw on a resize. (#109, #113, #116, #117, #121, #131, #132)

`balai setup` asks for your scan folders, the schedule, and the targets automatic runs run, then writes the config, keeping your comments and the keys it doesn't ask about. It suggests scan folders from the folders that known tools use, such as T3 Code, Codex, Conductor, `ghq` and JetBrains IDEs, read from each tool's settings where it has them, and from the repositories under your home folder. (#103, #118, #119, #120)

### Changes

- A scan folder takes a depth, such as `{ path = "~/worktrees", depth = 2 }`, for tools that nest worktrees more than one folder deep. (#115)
- `never_suggest` lists the folders that setup and the weekly check never suggest. (#110)
- `unattended_fetch = true` in `[targets.worktrees]` makes automatic runs fetch before they check which worktrees are merged. (#101)
- A worktree outside every scan folder, in a repository balai finds, now needs your decision, where balai used to leave it out of the plan. (#111)
- The plan and the summary show one heading per target with one marked row per outcome, and `--verbose` lists each item. (#132, #143)
- The interface says merged where it said landed, and names each built-in target by a label, such as "Codex temporary checkouts". (#129, #133)
- A run plans faster: targets plan at the same time, worktree sizes are measured during the merge check, and the worktrees target makes fewer git calls. (#136, #137, #138, #139, #140, #141)

### Fixes

- `q` or Ctrl-C during the questions removes nothing, where each answer's removals used to run before the next question. (#108)

## [0.1.0](https://github.com/osrim/balai/releases/tag/v0.1.0) (2026-12-10)

balai 0.1.0 is the first stable release. It cleans up the worktrees, temporary checkouts, logs, and container data that development and AI coding agents leave on your Mac. Install it with `brew install osrim/tap/balai`, then list your scan folders in `~/.config/balai/config.toml`.

### Highlights

`balai clean` removes each worktree in your scan folders that has landed: its HEAD is in the default branch, or is the exact commit of a merged pull request. A local branch that points at the landed commit goes with it. balai asks about every other idle worktree one at a time, uncommitted changes first: keep it, keep it and the rest, open its pull request, branch, or folder, or delete it after a second question. It also prunes the records of worktrees whose folders are gone.

Beyond worktrees, balai removes the Worktrunk trash older than 24 hours, Codex temporary checkouts and T3 Code logs older than 14 days, and runs `brew autoremove` and `mise prune`. It prunes stopped containers, unused images, and unused networks older than 7 days from Docker and Podman. To clean more, add a path target, which removes paths older than an age, or a command target, which runs a tool's own cleanup command, under `[targets.<name>]` in the config.

Every run shows the plan, with sizes, before it removes anything, and ends with the space it frees. `balai clean --dry-run` (`-n`) stops at the plan, `--verbose` lists every worktree, and `--repo` limits a run to the repositories you name. A skipped check, such as the pull request check without `gh`, comes with its effect and a hint. `balai completion` prints the completions for zsh, bash, and fish, and the Homebrew formula installs them.
