# Issue tracker: Linear

Issues and specs for this repo live in Linear, in the `balai` project of the
`personal` team. Use the tools of the Linear MCP server. Each tool describes
its own parameters, so read them before the first call. If no Linear tools are
available, stop and tell the user to add the server, as the
[Linear MCP docs](https://linear.app/docs/mcp) describe.

## Conventions

- **Create an issue**: in the `personal` team and the `balai` project, with a
  Markdown body.
- **Read an issue**: by its identifier or URL, with its comments, labels,
  state, and relations.
- **List issues**: filter by the `balai` project, then by state or label.
- **Make an issue a sub-issue of a parent**: set the child's parent issue.
- **Blocking**: Linear's "blocked by" relation. A ticket is unblocked when
  every blocking issue is in a completed or canceled state.
- **Comment on an issue**: add a comment to the issue.
- **Apply / remove labels**: use team labels of the `personal` team. If a
  label is missing, create it on the team, not on the workspace.
- **Close**: post the explanation as a comment, then move the issue to a
  completed state, or to a canceled state when it won't be done.

File issues only into the `balai` project of the `personal` team.

## Pull requests as a triage surface

**PRs as a request surface: no.** _(Set to `yes` if this repo treats external
PRs as feature requests; `/triage` reads this flag.)_

When set to `yes`, triage open external pull requests on GitHub
(`osrim/balai`) with `gh pr view`, `gh pr diff`, `gh pr comment`,
`gh pr edit --add-label`, and `gh pr close`.

## When a skill says "publish to the issue tracker"

Create a Linear issue in the `balai` project.

## When a skill says "fetch the relevant ticket"

Read the Linear issue by its identifier or URL.

## Wayfinding operations

Used by `/wayfinder`. The **map** is a single issue with **child** issues as
sub-issues.

- **Map**: a single issue labelled `wayfinder:map`, holding the Notes /
  Decisions-so-far / Fog body.
- **Child ticket**: a sub-issue of the map, labelled `wayfinder:<type>`
  (`research`/`prototype`/`grilling`/`task`). Once claimed, the ticket is
  assigned to the driving dev.
- **Blocking**: see **Blocking** under Conventions.
- **Frontier query**: list the map's sub-issues that are open, unassigned, and
  have no open blocker, in the map's sub-issue order; the first wins.
- **Claim**: assign the issue to yourself, the session's first write.
- **Resolve**: comment the answer, move the issue to a completed state, then
  append a context pointer (gist + link) to the map's Decisions-so-far.
