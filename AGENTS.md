# Agents

## Project

Before you design or change what balai removes, read
[`docs/design.md`](docs/design.md): scope, the **landed** rule for worktrees,
and the open decisions that need options before code.
[`docs/reference-script.md`](docs/reference-script.md) describes the bash
script balai replaces.

Pin tools in `mise.toml`, and define the checks as the `ci` task there. CI runs
`mise run ci`.

## Writing

Load `docs-writer` for documentation. Keep delivery plans and issue status in
the project's issue tracker.

Comments are a last resort. Make the code self-documenting: rename or
restructure first. Comment only what the code cannot say, in one line.
