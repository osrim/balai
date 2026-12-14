# balai

Picking up after agents since 2026.

balai cleans up what software development and AI coding agents leave on your
Mac.

## Features

- Removes git worktrees whose work is merged, with the local branch that
  points at the merged commit, and prunes the records of worktrees whose
  folders are gone.
- Asks about every other idle worktree, one at a time, uncommitted changes
  first.
- Removes old leftovers: the [Worktrunk](https://github.com/max-sixty/worktrunk)
  trash, git's temporary fetch files, Codex temporary checkouts, T3 Code logs,
  and what agents and test runners leave in `/private/tmp`.
- Prunes stopped containers, unused images, and unused networks from Docker
  and Podman, and runs `brew autoremove` and `mise prune`.
- Cleans the paths and runs the cleanup commands you add to the config.
- Shows the plan, with sizes, and asks every question before it removes
  anything.
- Runs on a schedule, without questions, when you turn it on.

## Safety

balai removes a worktree without asking only when its work is merged: its HEAD
is in the default branch, or is the exact commit of a merged pull request.
Removing a merged worktree also removes its gitignored files, such as `.env`.

When balai can't be certain that the work is merged, it keeps the worktree and
asks you about it. A pull request closed without merging, or a deleted remote
branch, doesn't prove that the work is merged.

## Install

balai requires macOS and git 2.39 or newer. Install it from the Homebrew tap
`osrim/tap`:

```sh
brew install osrim/tap/balai
```

The [GitHub CLI](https://cli.github.com) (`gh`), logged in, lets balai see
merged pull requests. For the requirements, a source install, and shell
completions, see [Install](docs/install.md).

## Quick start

1. Choose the folders that hold your repositories, and whether to clean on a
   schedule:

   ```sh
   balai settings
   ```

2. See the plan. A dry run removes nothing and asks nothing:

   ```sh
   balai clean --dry-run
   ```

3. Answer the questions and clean up:

   ```sh
   balai clean
   ```

`balai` with no command opens the home screen, which starts either one.

## Documentation

- [Install](docs/install.md): requirements, Homebrew, source install, and
  shell completions.
- [Usage](docs/usage.md): the home screen, `balai clean`, the weekly check,
  automatic runs, and the schedule.
- [Configuration](docs/configuration.md): the config file and every target.

## balai and Mole

[Mole](https://github.com/tw93/Mole) cleans up macOS in general, including
system and app caches and the leftovers of uninstalled apps. `mo clean` also
clears package manager caches, and `mo purge` removes rebuildable artifacts,
such as `node_modules`. balai covers what software development leaves behind
that Mole doesn't clean, with git-aware rules for worktrees.

## Development

balai is written in Rust. Before you change what balai removes, read the
[design](docs/design.md), which also lists the planned targets and commands.
The [reference script](docs/reference-script.md) shows cleanup behavior that
already works in practice.

The project pins its tools in `mise.toml`, and CI runs `mise run ci` on macOS.
To try your changes, run `cargo dev` followed by balai's arguments, such as
`cargo dev clean --dry-run`. It builds and runs the worktree you're in, and
leaves an installed `balai` untouched. To cut a release, read
[Releasing](docs/releasing.md).

## License

This project is licensed under the
[GNU Affero General Public License v3.0](LICENSE).
