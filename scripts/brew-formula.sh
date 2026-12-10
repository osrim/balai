#!/bin/sh
# Prints the Homebrew formula for balai version $1, with the archive checksums from checksums.txt $2.
set -eu

version=$1
checksums=$2

url_and_sha() {
  archive=balai-$1.tar.gz
  sha=$(awk -v archive="$archive" '$2 == archive { print $1 }' "$checksums")
  if ! echo "$sha" | grep -Eqx '[0-9a-f]{64}'; then
    echo "error: $checksums has no checksum for $archive." >&2
    exit 1
  fi
  printf '      url "https://github.com/osrim/balai/releases/download/v%s/%s"\n' "$version" "$archive"
  printf '      sha256 "%s"\n' "$sha"
}

arm=$(url_and_sha aarch64-apple-darwin)
intel=$(url_and_sha x86_64-apple-darwin)

# Homebrew reads 0.1.0 from a v0.1.0-alpha.1 URL, and rejects a version line that repeats the URL's.
version_line=
case $version in *-*) version_line="
  version \"$version\"" ;; esac

cat <<EOF
class Balai < Formula
  desc "Cleans up what software development leaves on a developer's Mac"
  homepage "https://github.com/osrim/balai"$version_line
  license "AGPL-3.0-only"

  on_macos do
    if Hardware::CPU.arm?
$arm
    else
$intel
    end
  end

  def install
    bin.install "balai"
    generate_completions_from_executable(bin/"balai", "completion")
  end

  test do
    assert_equal "balai #{version}\n", shell_output("#{bin}/balai --version")
  end
end
EOF
