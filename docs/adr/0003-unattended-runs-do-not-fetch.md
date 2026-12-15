# Unattended runs don't fetch by default

An interactive run fetches the default branch before the merge check. An
unattended run doesn't, unless the user turns fetching on in Settings. A fetch
over SSH can trigger a passphrase prompt, or an approval dialog from an agent
such as 1Password or Secretive, at a time when nobody is at the Mac. Without
a fetch, the merge check uses the last fetched refs, which has two costs. A
stale `origin/<default>` can hide a merge, so a merged worktree waits for a
later run, and Settings says so. A stale ref can also make a worktree look merged
when it isn't: after someone rewrites the default branch with a force push,
the stale ref still holds the commits the rewrite dropped, so balai can remove
a worktree whose HEAD is one of them and delete its branch. A run that fetches
uses a forced refspec, so it compares with the rewritten branch. After a
failed fetch, only an exact HEAD match to a merged pull request can establish
that a worktree is merged.

## Considered options

- **Always fetch, with prompts turned off and a timeout:** this still leaves
  approval dialogs from SSH agents.
- **Ask GitHub through `gh` whether HEAD is in the default branch:** this
  avoids SSH, but works only for GitHub remotes and adds a second way to run
  the same check.
