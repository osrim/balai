# Reference script

Before balai, a personal bash script did this cleanup on one Mac. It shows
behavior that works in practice, but it's hardcoded to that machine, so treat
it as evidence, not as a spec. The numbers on this page are the script's
values, not balai's defaults. For what balai must do, read the
[design](design.md).

## Runs and output

- A launchd agent runs the script on weekdays at noon.
- `--dry-run` logs each path it would remove and each command it would run,
  and totals the size of the listed paths. Cache prunes don't report sizes, so
  the total is a lower bound.
- A real run appends to a log file in `~/Library/Logs`, and also prints to the
  terminal when one is attached.
- At the end of a real run, a macOS notification shows the space freed, the
  free space, and the number of worktrees to review. If a step failed, the
  notification shows the number of failed steps instead.
- A failed step is logged, and the run continues.
- The script refuses to remove any path outside `$HOME`.

## Worktrees and projects

The script scans each git repository directly under a list of project roots.
For each repository, it does the following:

1. Runs `git worktree prune`.
2. Removes [Worktrunk](https://github.com/max-sixty/worktrunk) trash older
   than 24 hours. Worktrunk stages removed worktrees in
   `.git/wt/trash/<name>-<unix time>`.
3. Skips each worktree that isn't idle. A linked worktree must be idle for 3
   days, and the main checkout for 30 days.
4. For a linked worktree that is unlocked and clean (`git status --porcelain`
   prints nothing), runs the landed check:
   - If the worktree has landed, runs `git worktree remove`.
   - If its pull request was closed without merging, keeps it and lists it for
     review.
5. Removes every `node_modules` directory in each idle worktree that remains,
   including the main checkout.

### Idle check

A worktree is idle for N days when both are true:

- No file outside `.git` changed within N days. Gitignored files don't count.
- The worktree's git `HEAD`, `index`, and `logs/HEAD` didn't change within N
  days.

### Landed check

1. If HEAD is an ancestor of `origin/HEAD`, the worktree has landed. The script
   falls back to `origin/main` when `origin/HEAD` isn't set.
2. Otherwise, if HEAD is on a branch, the script lists the pull requests for
   that branch with `gh pr list --head <branch> --state all`, and keeps only
   those whose head commit is HEAD.
   - If any of them is merged, the worktree has landed.
   - Otherwise, if any of them is closed, the worktree goes to review.
3. In any other case, the script keeps the worktree.

The script doesn't fetch, so step 1 depends on how recent the local
`origin/HEAD` is. Step 2 works only for GitHub remotes.

## Package caches

The script runs each of these commands when the tool is installed:

```sh
npm cache verify
pnpm store prune
bun pm cache rm
uv cache prune
pip cache purge
brew cleanup --prune=30
brew autoremove
mise prune --yes
```

## Containers

When a Colima or Podman machine is running, the script prunes containers,
images, and networks older than 7 days, then trims the VM disk so macOS gets
the freed blocks back. Pruning skips volumes, because they hold local database
data.

```sh
docker system prune -f --filter until=168h
colima ssh -- sudo fstrim -a

podman system prune -f --filter until=168h
podman machine ssh sudo fstrim -av
```

## Agent temporary files and logs

The script removes these entries when they're older than 14 days:

- Codex temporary checkouts: `git-*` entries in `~/.codex/.tmp`.
- T3 Code logs: files in `~/.t3/userdata/logs`.
