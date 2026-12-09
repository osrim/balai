# Run the git and gh CLIs

balai runs the `git` and `gh` command-line tools instead of linking a git
library (`gix` or `git2`) or calling the GitHub API itself. The CLIs use the
user's own git config, SSH agent, credential helpers, and `gh` login, so balai
stores no credentials, and `git worktree remove` behaves exactly as users
expect. Starting a process costs little for a tool that runs about once a day.

## Considered options

- **`gix`:** pure Rust and fast, but its worktree removal and its support for
  fetch credentials are less complete than git's.
- **`git2`:** mature, but it adds a C dependency, and it handles worktrees and
  credential helpers differently from git.
- **GitHub API with a token balai manages:** works without `gh`, but makes
  balai store a credential.
