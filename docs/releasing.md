# Releasing

For maintainers. A release is a commit `chore: release vX.Y.Z` on `main`, a
`vX.Y.Z` tag, the version's entry in [`CHANGELOG.md`](../CHANGELOG.md), a
GitHub release with the binaries, and, for a stable version, the `balai`
formula in the Homebrew tap [`osrim/tap`](https://github.com/osrim/homebrew-tap).

## Version scheme

balai follows semver and is 0.x. A breaking change bumps the minor version.
Anything else bumps the patch version. `balai --version` prints the version.

The version lives in `Cargo.toml`. The tag is the version with a `v` prefix.
`0.1.0` is the first stable release.

An alpha is a numbered prerelease of the next version, such as
`0.1.0-alpha.1`. Alpha tags rehearse the release before a stable version
ships.

## Release notes

The release notes are the version's entry in `CHANGELOG.md`, under the heading
`## [X.Y.Z](...)`. Draft notes for an upcoming release go under
`## Unreleased`.

To draft an entry in Claude Code:

1. Run `nik install --agent claude` once per checkout. It links the
   `start-release` skill from `niksi-lock.json`.
2. On `main`, run `/start-release X.Y.Z`.

The skill drafts the entry from the commits since the previous release and
writes it to `CHANGELOG.draft.md`, which git ignores. It folds each
`Unreleased` bullet into the entry or drops it. It replies with the dropped
commits and the next steps.

An alpha's entry is one line. A stable version's entry covers every commit
since the previous stable version, alphas included, because stable users never
saw the alphas. The first stable version describes the feature set in
Highlights, with no bullet per commit.

## Release command

On `main`, up to date, with `CHANGELOG.draft.md` as the only change, run a dry
run first:

```sh
cargo release X.Y.Z
```

The dry run changes nothing. It stops when the branch isn't `main`, the
working tree has a change, or the draft is missing, empty, or drafted from
another commit than `HEAD`. After a pull, run `/start-release X.Y.Z` again.
Then release:

```sh
cargo release X.Y.Z --execute
```

[`cargo-release`](https://github.com/crate-ci/cargo-release) writes the
version to `Cargo.toml`, then runs `scripts/release-hook.sh`. The hook
replaces the `## Unreleased` section with an empty one, followed by the
version's heading and the draft, and deletes the draft. `cargo-release` then
commits `chore: release vX.Y.Z`, tags `vX.Y.Z`, and pushes both. Its config is
in `release.toml`. The tag starts the [release workflow](#release-workflow).

`cargo-release` is pinned in `mise.toml`. Without mise activated in your
shell, run `mise exec -- cargo release X.Y.Z`.

## Release workflow

A `v*` tag starts `.github/workflows/release.yml` on the tagged commit. The
workflow restores no cache, so nothing saved by another workflow feeds the
build. It runs these steps:

1. The build job runs `mise run ci` on macOS, then builds balai for each
   [supported platform](#supported-platforms) on `macos-latest`, with the
   Rust version from `mise.toml`. The release profile in `Cargo.toml` strips
   symbols and uses LTO with one codegen unit.
2. `scripts/smoke-test.sh` checks each binary. `balai --version` must print
   `balai X.Y.Z`, and `balai clean --dry-run` against a temporary config must
   list the merged worktree of a fixture repository. The runner is Apple
   silicon, so the x86_64 binary runs under Rosetta.
3. The build job packs each binary into `balai-<triple>.tar.gz`, with
   `LICENSE` and `README.md`.
4. The release job installs nothing and holds the only write permission.
   `scripts/release-notes.sh` stops the release when the version in
   `Cargo.toml` differs from the tag, or when `CHANGELOG.md` has no entry for
   the version. It writes the notes: the version's entry and a link to the
   README's Install section.
5. The release job writes `checksums.txt`, creates the GitHub release as a
   draft, uploads the archives and the checksums, and publishes it. A tag
   that contains `-`, such as `v0.1.0-alpha.1`, becomes a prerelease.
6. The formula job writes the `balai` formula with `scripts/brew-formula.sh`,
   from the published `checksums.txt`. The formula downloads the archive for
   the Mac's architecture, installs the shell completions from
   `balai completion`, and tests `balai --version`. The job puts the formula
   in a local tap, then runs `brew style`, `brew install`, `brew audit`, and
   `brew test` on it. It runs for every tag, so an alpha rehearses the
   formula.
7. For a stable tag, the tap job pushes the formula to `osrim/homebrew-tap`
   as `github-actions[bot]`. It runs last, because the archives must be
   public before the formula points at them. When the tap already has the
   same formula, it pushes nothing. A prerelease tag skips this job.

## Supported platforms

| Platform             | Target triple          | Archive                             |
| -------------------- | ---------------------- | ----------------------------------- |
| macOS, Apple silicon | `aarch64-apple-darwin` | `balai-aarch64-apple-darwin.tar.gz` |
| macOS, Intel         | `x86_64-apple-darwin`  | `balai-x86_64-apple-darwin.tar.gz`  |

### No signing or notarization

The binaries aren't signed with a Developer ID or notarized. A Homebrew
formula install isn't quarantined, so Gatekeeper doesn't check the binary. On
Apple silicon, the linker's ad-hoc signature covers the requirement that
every binary is signed.

## Repository settings

These settings are a one-time setup, and osrim/balai has both:

- **Release immutability:** once a release is published, its assets and its
  tag can't change.
- **Tag ruleset `release tags`:** restricts updates and deletions of `v*`
  tags, with no bypass. A pushed release tag is permanent.

To set them up again, run these commands from a clone, with the admin role on
the repository:

```sh
gh api -X PUT repos/{owner}/{repo}/immutable-releases

gh api -X POST repos/{owner}/{repo}/rulesets --input - <<'EOF'
{
  "name": "release tags",
  "target": "tag",
  "enforcement": "active",
  "bypass_actors": [],
  "conditions": {
    "ref_name": { "include": ["refs/tags/v*"], "exclude": [] }
  },
  "rules": [{ "type": "update" }, { "type": "deletion" }]
}
EOF
```

The [repository settings checklist](repository-settings.md) lists the rest
of the repository's settings.

## Homebrew tap setup

This setup is a one-time step, and osrim/balai has it:

- **Deploy key:** a write deploy key titled `balai release` on
  osrim/homebrew-tap. Only balai uses it.
- **Environment `release`:** on osrim/balai, it allows only `v*` tags to
  deploy.
- **Secret `TAP_DEPLOY_KEY`:** the private half of the deploy key, as a
  secret of the `release` environment, not of the repository. The tap job is
  the only job that names the environment, so no other job can read the key.

To set it up again, run these commands with the admin role on both
repositories. The private key goes from a temporary file into the secret,
and is never printed:

```sh
dir=$(mktemp -d)
ssh-keygen -q -t ed25519 -N '' -C 'balai release' -f "$dir/key"
gh repo deploy-key add "$dir/key.pub" --repo osrim/homebrew-tap \
  --title 'balai release' --allow-write

gh api -X PUT repos/osrim/balai/environments/release --input - <<'EOF'
{
  "deployment_branch_policy": {
    "protected_branches": false,
    "custom_branch_policies": true
  }
}
EOF
gh api -X POST repos/osrim/balai/environments/release/deployment-branch-policies \
  -f name='v*' -f type=tag

gh secret set TAP_DEPLOY_KEY --env release --repo osrim/balai < "$dir/key"
rm -rf "$dir"
```

GitHub removes a deploy key that `gh` added when you revoke the `gh` token
that added it, and the tap job then fails to clone the tap. To replace only
the key, run the commands without the two `gh api` commands.

## When a release fails

Find the failed run with `gh run list --workflow release.yml`, and read its
log with `gh run view <run-id> --log-failed`. What to do depends on the cause:

- **A runner or network failure:** run the failed jobs again with
  `gh run rerun <run-id> --failed`. To start a new run for the tag, run
  `gh workflow run release.yml --ref vX.Y.Z -f tag=vX.Y.Z`. The `release`
  environment allows only `v*` tags, so a run started from a branch fails at
  the tap job. Build archives expire after a day, so a later `--failed` re-run
  stops at the checksums for want of the other archive: start a new run
  instead. While the release is a draft, a new run replaces its assets. Once
  the release is published, a new run leaves it unchanged and goes on with the
  formula and the tap.
- **The formula check failed:** the GitHub release is published, and the tap
  is unchanged. Fix the formula script on `main`, then release the next
  version.
- **A check failed:** the version check, `mise run ci`, or a smoke test. The
  workflow published nothing, and the tag can't move. Fix the cause on `main`,
  then release the next version, such as `0.1.1` or `0.1.0-alpha.2`.
- **More than one release has the tag:** delete the extra drafts on the
  repository's **Releases** page, then run the workflow again for the tag.
- **A published release is wrong:** it can't change. Release the next version
  with the fix.
