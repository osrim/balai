# balai

balai cleans up what software development and AI coding agents leave on a
developer's Mac.

## Language

### Cleanup

**Target**:
A kind of thing balai cleans, such as worktrees or container data. The
interface counts targets as cleanups and shows a built-in target by its
label, such as "Codex temporary checkouts".
_Avoid_: step, cleaner

**Candidate**:
One item a target found that balai may remove, such as one worktree.
_Avoid_: item, entry

**Review**:
A worktree that balai removes only after a person decides about it alone. The
interface calls it a worktree that needs your decision.
_Avoid_: prompt, question

**Held candidate**:
A candidate a run left for a person: a review it kept, a candidate you
answered no to, or a candidate of a target that doesn't run unattended.
_Avoid_: waiting, pending

**Path target**:
A target that removes paths matching a pattern once they are older than a set
age.

**Command target**:
A target that runs a tool's own cleanup command when the tool is installed.

**Repository target**:
A target that works in each repository balai finds, such as worktrees or
Worktrunk trash.

**Plan**:
Everything one run would do: the candidates it removes, its reviews, and its
skipped checks.
_Avoid_: report, preview

**Skipped check**:
A check balai couldn't run, such as the pull request check when `gh` isn't
installed, which it reports under "Couldn't check".

### Worktrees

**Scan folder**:
A folder balai looks in for repositories and worktrees, such as a projects
folder or a tool's worktrees folder.
_Avoid_: root, project folder, search folder

**Suggested scan folder**:
A folder balai found, in a tool's config or under the home folder, that it
offers to add to the scan folders, or a scan folder it offers to look deeper
in.
_Avoid_: candidate, found folder

**Merged**:
A worktree is merged when its HEAD is in the default branch, or is the exact
commit of a merged pull request.
_Avoid_: landed, done, finished

**Idle**:
A worktree is idle when neither its files nor its git state changed within its
idle period.
_Avoid_: inactive, stale

**Last change**:
The newest change to an idle worktree's files or git state, the time the idle
check reads. The review card dates it.
_Avoid_: last modified, last activity

**Stale record**:
A repository's record of a worktree whose folder is gone. `git worktree prune`
removes every stale record of a repository at once, and keeps the locked ones.
The interface calls them git's records of deleted worktrees.

**Known tool**:
A developer tool whose repositories or worktrees folder balai can find, from
the tool's config or its default folder, such as T3 Code or `ghq`.
_Avoid_: integration, provider, source

### Runs

**Interactive run**:
A run with a person present, which asks about each review.

**Automatic run**:
A run with no person present, which never asks and keeps every review. The
`--unattended` flag starts it.
_Avoid_: unattended run, background run, cron run

**Dry run**:
A run that builds the plan, prints it, and removes nothing.
_Avoid_: preview, simulation

**Run record**:
What the last run removed and left behind: when it ran, the space it freed,
its failed steps and skipped checks, its held candidates, or the error that
stopped it.
_Avoid_: state, status, history

### Interface

**Home screen**:
What `balai` with no command opens: it starts Clean or Settings, and a run started
there comes back to it. Errors and `--help` call it the menu.
_Avoid_: dashboard, launcher

**First run**:
Running `balai` with no command when balai has no config: it opens Settings in
place of the home screen.
_Avoid_: onboarding, first launch

**Plan view**:
The screen of an interactive run that shows the plan and asks every question
before anything is removed.
_Avoid_: picker, review screen

**Review card**:
What the plan view shows in place of the plan while it asks about one review:
the worktree's folder, why it's here, its last commit and last change, and what
deleting it would lose.
_Avoid_: review screen, details

**Delete the rest**:
The review choice that deletes the worktree under review and the later
unanswered reviews of its repository whose checkout didn't change since the
plan, after one question that lists each worktree and what it loses. The
interface calls it "Delete it and the other N in <repository>...".
