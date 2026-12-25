#!/usr/bin/env bash
# Install the pinned Zig compiler for a job that builds or checks release files.
# The setup-zig action restores the compiler from a cache that other CI jobs can
# write, and checks its signature only after a fresh download.
#
# Usage: scripts/install-zig.sh <new directory>     (x86-64 Linux)
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/agent-tools.sh
# From https://ziglang.org/download/index.json, checked against the archive's
# Minisign signature. Update it together with GAMELINK_ZIG_VERSION.
sha256=c61c5da6edeea14ca51ecd5e4520c6f4189ef5250383db33d01848293bfafe05
directory="${1:?usage: scripts/install-zig.sh <new directory>}"
archive="zig-x86_64-linux-$GAMELINK_ZIG_VERSION.tar.xz"
mkdir "$directory"
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --retry 3 \
    --output "$directory/$archive" "https://ziglang.org/download/$GAMELINK_ZIG_VERSION/$archive"
echo "$sha256  $directory/$archive" | sha256sum --check --strict
tar -xJf "$directory/$archive" -C "$directory" --strip-components=1
rm -- "$directory/$archive"
[[ "$("$directory/zig" version)" == "$GAMELINK_ZIG_VERSION" ]]
