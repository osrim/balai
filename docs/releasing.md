# Releasing

For maintainers. A release is a commit `chore: release vX.Y.Z` on `main`, a
`vX.Y.Z` tag, and the version's entry in [`CHANGELOG.md`](../CHANGELOG.md).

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
in `release.toml`.

`cargo-release` is pinned in `mise.toml`. Without mise activated in your
shell, run `mise exec -- cargo release X.Y.Z`.
