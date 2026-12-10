#!/bin/sh
# Prints the GitHub release notes for tag $1, after it checks the tag against Cargo.toml and CHANGELOG.md.
set -eu

tag=$1
version=${tag#v}

cargo_version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
if [ "v$cargo_version" != "$tag" ]; then
  echo "error: Cargo.toml has version $cargo_version, but the tag is $tag." >&2
  exit 1
fi

entry=$(awk -v heading="## [$version]" '
  /^## / { inside = index($0, heading) == 1; next }
  inside && /[^[:space:]]/ { printf "%s", blanks; blanks = ""; print; started = 1; next }
  inside && started { blanks = blanks $0 "\n" }
' CHANGELOG.md)
if [ -z "$entry" ]; then
  echo "error: CHANGELOG.md has no entry for $version." >&2
  exit 1
fi

printf '%s\n\nSee [Install](https://github.com/osrim/balai/blob/%s/README.md#install) in the README.\n' "$entry" "$tag"
