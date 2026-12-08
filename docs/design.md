# Design

balai cleans up what software development leaves on a developer's Mac. This
page lists the decisions that shape balai, the rules for removing worktrees,
and the decisions that are still open.

## Scope

balai cleans these targets:

- Finished git worktrees.
- Rebuildable artifacts, such as `node_modules`.
- Stale package manager caches and container data.
- AI agent leftovers, such as temporary directories and logs.

balai leaves these out:

- General macOS cleanup. [Mole](https://github.com/tw93/Mole) handles it, and
  the README points to Mole. Before you add a target, check that Mole doesn't
  already clean it.
- Hugging Face caches.

## Product decisions

- **Language:** Rust, shipped as a single CLI binary.
- **Platform:** macOS. Linux support comes later.
- **Distribution:** Homebrew, through the tap `osrim/tap`.
- **Portability:** balai works on any developer's setup. It hardcodes no
  paths and no tools to one machine, and skips a tool that isn't installed.
- **Modes:** balai runs unattended on a schedule, and interactively.
- **Setup:** a setup or config command offers to customize the schedule, the
  cleanup targets, and other settings.
- **SwiftBar:** a SwiftBar plugin comes later, on top of the CLI. It isn't
  part of the first version.

## Worktree removal

A worktree has **landed** when one of these is true:

- Its HEAD is in the default branch.
- Its HEAD is the exact commit of a merged pull request.

balai applies these rules:

- balai removes a worktree automatically only when it has landed. Losing
  gitignored files with it, such as `.env` or local config, is accepted.
- A deleted remote branch alone doesn't prove that a worktree has landed.
- balai never removes a worktree automatically when its pull request was
  closed without merging. Interactive mode asks about each one, and offers to
  open the repository before you decide.
- In any other case where balai can't be certain that a worktree has landed,
  interactive mode asks, and unattended runs keep the worktree.

## Open decisions

These decisions are open. For each one, propose 2 or 3 options with a
recommendation, and wait for a decision before you write code:

- The command shape.
- The config format and location.
- How users add their own cleanup targets.
- The crates and the module layout.

When a decision is made, move it to [Product decisions](#product-decisions).
