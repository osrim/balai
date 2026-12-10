---
name: start-release
description: Draft the CHANGELOG.md entry for the version you choose, then give the steps to ship it.
argument-hint: X.Y.Z or X.Y.Z-alpha.N
disable-model-invocation: true
---

Draft the `CHANGELOG.md` entry for the version in the argument. The reader
runs `balai` on their Mac, and skims: keep what they would notice, drop the
rest. Without a version in the argument, ask for one and stop.

The version scheme, alphas, and the release command are in
`docs/releasing.md`.

## Steps

1. Run `git fetch origin`. Check that the repository is on `main`, up to date
   with `origin/main`, with a clean working tree. Otherwise, say what's off
   and stop.
2. List the commits since the previous release:
   `git log --format='%h %an %s' <previous>..HEAD`. For an alpha, the
   previous release is the newest tag, `git describe --tags --abbrev=0`. For a
   stable version, it is the newest stable tag,
   `git describe --tags --abbrev=0 --exclude='*-*'`: stable users never saw
   the alphas, so their entry covers the alphas' commits too. Without such a
   tag, list every commit: `git log --format='%h %an %s'`.
3. Read each commit: `gh pr view <n> --json body` for a `(#n)` title,
   `git show --stat` otherwise. For a `renovate[bot]` commit, read only the
   title and `git show --stat`: its PR body quotes upstream release notes,
   which are not ours to repeat. Done when every commit sits in the entry, is
   folded into another bullet, or is on the dropped list (`chore: release`
   commits, CI, tests, refactors, tooling, contributor docs, dependency bumps
   with no visible effect).
4. Check the range for upgrade changes: commit types with `!`, and
   `git diff --stat <previous>..HEAD -- README.md docs/design.md src/cli.rs src/config.rs`.
   A change that makes an existing setup behave differently (a command, flag,
   exit code, or config key) is an Upgrading bullet, even under a `chore:`
   title. A change to what balai removes without a review is always an
   Upgrading bullet. If one breaks a setup and the version bumps only the
   patch, open the reply with that. Skip this step when the format below
   leaves out Upgrading.
5. Fold each bullet under `## Unreleased` in `CHANGELOG.md` into the entry,
   or drop it: the release replaces that section. Leave `CHANGELOG.md` as it
   is, since `cargo release` refuses to run with an uncommitted change.
6. Write the entry, without a heading, to `CHANGELOG.draft.md` at the
   repository root, below a first line `<!-- drafted from <sha> -->` with the
   output of `git rev-parse HEAD`. The file is gitignored. The release adds
   the heading and the date, and stops when `HEAD` has moved since the draft.
7. Reply with the entry, the dropped commits and `Unreleased` bullets one per
   line, and these steps with the version filled in:
   1. Read the entry in `CHANGELOG.draft.md`, not in this reply: the file is
      what ships as the release notes. Edit it or ask the agent to, and keep
      its first line.
   2. Run `cargo release X.Y.Z` for a dry run. It changes nothing, and stops
      when it finds a problem.
   3. Run `cargo release X.Y.Z --execute`. It moves the draft into
      `CHANGELOG.md`, writes the version to `Cargo.toml`, commits
      `chore: release vX.Y.Z`, tags `vX.Y.Z`, and pushes.

## Format

Sections in this order, each only when it has content:

- A lead of one or two sentences, with no heading.
- `### Upgrading`: what an existing setup must change, or will see change.
  An item that needs action comes first, starts with **Action required**, and
  gives the exact command, flag, or config key.
- `### Highlights`: up to three changes to how someone uses `balai`, a short
  paragraph each.
- `### Changes`
- `### Fixes`

Two entries leave out the sections:

- An alpha: a lead of one line, on what the alpha lets a tester try.
- A stable version with no earlier stable tag: a lead, then `### Highlights`
  that describe the feature set, with no per-commit bullets.

A bullet is one sentence on what the reader can now do or see, in the words
of `GLOSSARY.md`, with commands, flags, files, and config keys in code spans
and `(#n)` at the end. Commit types, issue ids, source file names, and
implementation detail stay out. Fold PRs that extend one feature, such as
new known tools, into one bullet that ends with every PR number.

Commit: `feat(target): end the plan and the summary with the run's total (#88)`
Bullet: `` The plan and the summary end with the space the run frees. (#88) ``

Commit: `fix(target): run command targets from the home folder (#89)`
Bullet: `` A command target runs from the home folder, whatever folder you run `balai` in. (#89) ``
