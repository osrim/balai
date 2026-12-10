#!/bin/sh
# cargo-release's pre-release-hook: moves CHANGELOG.draft.md into CHANGELOG.md under the version heading.
set -eu

date=$1
changelog=CHANGELOG.md
draft=CHANGELOG.draft.md

if [ ! -f "$draft" ]; then
  echo "error: $draft is missing. Run /start-release $NEW_VERSION first." >&2
  exit 1
fi
drafted_from=$(sed -n '1s/^<!-- drafted from \([0-9a-f]*\) -->$/\1/p' "$draft")
head=$(git rev-parse HEAD)
if [ "$drafted_from" != "$head" ]; then
  echo "error: $draft was drafted from ${drafted_from:-an unknown commit}, not HEAD ($head). Run /start-release $NEW_VERSION again." >&2
  exit 1
fi
ENTRY=$(sed '1d' "$draft" | sed '/./,$!d')
if [ -z "$(printf '%s' "$ENTRY" | tr -d '[:space:]')" ]; then
  echo "error: $draft is empty. Run /start-release $NEW_VERSION first." >&2
  exit 1
fi
if ! grep -qx '## Unreleased' "$changelog"; then
  echo "error: $changelog has no '## Unreleased' heading to put the entry under." >&2
  exit 1
fi
if [ "$DRY_RUN" = true ]; then
  exit 0
fi

export HEADING="## [$NEW_VERSION](https://github.com/osrim/balai/releases/tag/v$NEW_VERSION) ($date)"
export ENTRY
awk '
  skipping && /^## / { print ""; skipping = 0 }
  skipping { next }
  $0 == "## Unreleased" { print; print ""; print ENVIRON["HEADING"]; print ""; print ENVIRON["ENTRY"]; skipping = 1; next }
  { print }
' "$changelog" > "$changelog.tmp"
mv "$changelog.tmp" "$changelog"
rm "$draft"
