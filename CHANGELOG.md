# Changelog

What each release changes for people who run `balai`. To add an entry, run
`/start-release X.Y.Z`, as [Releasing](docs/releasing.md) describes.

## Unreleased

## [0.1.0](https://github.com/osrim/balai/releases/tag/v0.1.0) (2026-12-10)

balai 0.1.0 is the first stable release. It cleans up the worktrees, temporary checkouts, logs, and container data that development and AI coding agents leave on your Mac. Install it with `brew install osrim/tap/balai`, then list your scan folders in `~/.config/balai/config.toml`.

### Highlights

`balai clean` removes each worktree in your scan folders that has landed: its HEAD is in the default branch, or is the exact commit of a merged pull request. A local branch that points at the landed commit goes with it. balai asks about every other idle worktree one at a time, uncommitted changes first: keep it, keep it and the rest, open its pull request, branch, or folder, or delete it after a second question. It also prunes the records of worktrees whose folders are gone.

Beyond worktrees, balai removes the Worktrunk trash older than 24 hours, Codex temporary checkouts and T3 Code logs older than 14 days, and runs `brew autoremove` and `mise prune`. It prunes stopped containers, unused images, and unused networks older than 7 days from Docker and Podman. To clean more, add a path target, which removes paths older than an age, or a command target, which runs a tool's own cleanup command, under `[targets.<name>]` in the config.

Every run shows the plan, with sizes, before it removes anything, and ends with the space it frees. `balai clean --dry-run` (`-n`) stops at the plan, `--verbose` lists every worktree, and `--repo` limits a run to the repositories you name. A skipped check, such as the pull request check without `gh`, comes with its effect and a hint. `balai completion` prints the completions for zsh, bash, and fish, and the Homebrew formula installs them.
