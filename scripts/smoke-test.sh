#!/bin/sh
# Checks the balai binary $1: it prints version $2, and its dry run lists a merged worktree of a fixture repository.
set -eu

balai=$1
version=$2

printed=$("$balai" --version)
if [ "$printed" != "balai $version" ]; then
  echo "error: $balai printed $printed, not balai $version." >&2
  exit 1
fi

work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "$work"' EXIT
home=$work/home
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=balai GIT_AUTHOR_EMAIL=balai@example.com
export GIT_COMMITTER_NAME=balai GIT_COMMITTER_EMAIL=balai@example.com

git init -q -b main "$work/upstream"
git -C "$work/upstream" commit -q --allow-empty -m first
git clone -q "$work/upstream" "$home/projects/fixture"
git -C "$home/projects/fixture" worktree add -q -b merged "$home/worktrees/merged"

mkdir -p "$home/.config/balai"
cat > "$home/.config/balai/config.toml" <<'EOF'
scan_folders = ["~/projects"]

[targets.worktrees]
idle_days = 0

[targets.worktrunk-trash]
enabled = false

[targets.containers]
enabled = false

[targets.brew-autoremove]
enabled = false

[targets.mise-prune]
enabled = false
EOF

plan=$(env -u XDG_CONFIG_HOME HOME="$home" "$balai" clean --dry-run --verbose)
echo "$plan"
if ! echo "$plan" | grep -qx '    ~/worktrees/merged'; then
  echo "error: $balai didn't list the merged worktree in its dry run." >&2
  exit 1
fi
