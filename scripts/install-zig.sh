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
# Zig asks CI to try its community mirrors first. The digest makes any source safe.
for source in https://pkg.machengine.org/zig https://zig.linus.dev/zig \
    "https://ziglang.org/download/$GAMELINK_ZIG_VERSION"; do
    if curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
        --connect-timeout 20 --max-time 300 --output "$directory/$archive" "$source/$archive" &&
        echo "$sha256  $directory/$archive" | sha256sum --check --strict; then
        break
    fi
    echo "could not get Zig from $source" >&2
    rm -f -- "$directory/$archive"
done
[[ -f "$directory/$archive" ]] || { echo "no source had the pinned Zig archive" >&2; exit 1; }
tar -xJf "$directory/$archive" -C "$directory" --strip-components=1
rm -- "$directory/$archive"
[[ "$("$directory/zig" version)" == "$GAMELINK_ZIG_VERSION" ]]
