# balai

balai cleans up what software development and AI coding agents leave on your
Mac.

> [!NOTE]
> balai is in early development and has no release yet.

## Features

- Removes git worktrees whose work has landed in the default branch or in a
  merged pull request.
- Removes rebuildable artifacts, such as `node_modules`.
- Prunes package manager caches and old container data.
- Removes temporary files and logs that AI coding agents leave behind.
- Runs unattended on a schedule, or interactively. A setup command lets you
  choose the schedule and what to clean.

## Safety

balai removes a worktree automatically only when its work has landed, which
means one of these is true:

- The worktree's HEAD is in the default branch.
- The worktree's HEAD is the exact commit of a merged pull request.

Removing a landed worktree also removes its gitignored files, such as `.env`
and local config.

When balai can't be certain that the work landed, it keeps the worktree, and
interactive mode asks you about it. Two common cases:

- The pull request was closed without merging. balai asks about each of these
  worktrees, and offers to open the repository before you decide.
- The remote branch was deleted. A deleted branch alone doesn't prove that the
  work landed.

## Install

balai requires macOS. Linux support is planned.

balai will ship as a single binary through the Homebrew tap `osrim/tap`.

## balai and Mole

[Mole](https://github.com/tw93/Mole) cleans up macOS in general, including
system and app caches and the leftovers of uninstalled apps. balai covers what
software development leaves behind, with git-aware rules for worktrees, and
leaves general cleanup to Mole.

## Development

balai is written in Rust. To learn what balai must and must not remove, read
the [design](docs/design.md). For cleanup behavior that already works in
practice, read the [reference script](docs/reference-script.md).

The project pins its tools in `mise.toml`, and CI runs `mise run ci`.

## License

This project is licensed under the
[GNU Affero General Public License v3.0](LICENSE).
