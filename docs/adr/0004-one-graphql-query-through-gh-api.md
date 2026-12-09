# Look up pull requests with one GraphQL query through `gh api`

balai looks up the pull requests of a repository's worktrees with one
read-only GraphQL query, which it sends through `gh api graphql`. The query
has one aliased `pullRequests(headRefName:)` field per branch, for at most 50
branches per call, and calls run one at a time; a branch with over 100 pull
requests can need follow-up calls. Branch names, the repository,
and page cursors travel as `-f` string variables and never enter the query
text. `gh` still owns the login, so balai stores no credential, as
[ADR 0001](0001-run-git-and-gh-clis.md) requires. One `gh pr list` per branch
made 50 worktrees wait about 20 seconds; one query answered them in under 1.5
seconds on github.com.

## Considered options

- **One `gh pr list --head` per branch:** no query in balai, but a call per
  worktree, which is too slow on a typical network.
- **One `gh pr list --state all` per repository, filtered by balai:** no query
  in balai, but any limit on the list replaces the per-branch limit of 1,000
  pull requests with a window shared by every branch, which can miss an old
  merged pull request.
