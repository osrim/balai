# Agents

## Project

Before you design or change what balai removes, read
[`docs/design.md`](docs/design.md): scope, the **landed** rule for worktrees,
and the open decisions that need options before code.
[`docs/reference-script.md`](docs/reference-script.md) describes the bash
script balai replaces.
Before you change how anything looks, read [`DESIGN.md`](DESIGN.md): the
colour roles, emphasis, glyphs, layout and shared components.

Pin tools in `mise.toml`, and define the checks as the `ci` task there. CI runs
`mise run ci` on macOS.

## Writing

Load `docs-writer` for documentation. Keep delivery plans and issue status in
the project's issue tracker.

Comments are a last resort. Make the code self-documenting: rename or
restructure first. Comment only what the code cannot say, in one line.

## Agent skills

### Issue tracker

Issues live in Linear, in the `balai` project of the `personal` team. See
`docs/agents/issue-tracker.md`.

### Triage labels

The five default triage labels, as Linear team labels. See
`docs/agents/triage-labels.md`.

### Domain docs

Single-context: `GLOSSARY.md` and `docs/adr/` at the repo root. See
`docs/agents/domain.md`.
