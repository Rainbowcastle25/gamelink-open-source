#!/usr/bin/env bash
# Build the checked-out commit's Linux agent, its Debian package and the license
# archive twice, and compare the bytes. The two builds share no paths or caches:
# each has its own clone, Cargo home, Go caches, Zig cache and temporary
# directory. A shared cache would hand the second build the first build's output
# and hide a difference.
#
# Usage: scripts/check-reproducible.sh [amd64|arm64]...     (default: both)
# Uncommitted changes are not built. Both builds stay in .tools/ for comparison
# if they differ, and are deleted otherwise.
set -euo pipefail
cd "$(dirname "$0")/.."
arches=("$@")
[[ ${#arches[@]} -gt 0 ]] || arches=(amd64 arm64)
for arch in "${arches[@]}"; do
    case "$arch" in
        amd64 | arm64) ;;
        *) echo "unsupported Linux architecture: $arch" >&2; exit 2 ;;
    esac
done
commit="$(git rev-parse HEAD)"
[[ -z "$(git status --porcelain)" ]] || echo "note: uncommitted changes are not part of this check" >&2
mkdir -p .tools
work="$(mktemp -d "$PWD/.tools/reproducible.XXXXXXXX")"
# Embed the release pins, as a published agent does.
pins="$(tr '\n' ' ' < release/keys/manifest.pub)"
pins="${pins% }"

# The paths differ in length as well as in name.
builds=("$work/a" "$work/second-build/with/a/longer/path")
for build in "${builds[@]}"; do
    mkdir -p "$build/tmp" "$build/out"
    git clone --quiet --no-checkout "$PWD" "$build/source"
    git -C "$build/source" checkout --quiet --detach "$commit"
    for arch in "${arches[@]}"; do
        # -modcacherw keeps the module cache removable.
        env CARGO_HOME="$build/cargo" GOCACHE="$build/go-build" GOMODCACHE="$build/go-mod" GOFLAGS=-modcacherw \
            TMPDIR="$build/tmp" \
            ZIG_GLOBAL_CACHE_DIR="$build/zig" ZIG_LOCAL_CACHE_DIR="$build/zig-local" \
            GAMELINK_UPDATE_PUBLIC_KEYS="$pins" \
            bash "$build/source/scripts/build-agent.sh" "$arch" "$build/out/gamelink-agent-linux-$arch"
    done
    # Package them with the release code of the same commit.
    env TMPDIR="$build/tmp" PYTHONPATH="$build/source/scripts" python3 -B - "$build" "${arches[@]}" <<'PYTHON'
import os
from pathlib import Path
import sys

import release

build, arches = Path(sys.argv[1]), sys.argv[2:]
out, work = build / "out", build / "tmp"
version, _ = release.release_metadata(None, os.environ)
epoch = release.commit_epoch(os.environ)
licenses = out / release.LICENSES_ASSET
release.write_licenses(licenses, int(epoch))
nfpm = release.install_tool("nfpm", release.NFPM, work, work, os.environ)
for arch in arches:
    release.build_deb(nfpm, out / release.agent_name(arch), licenses, work, version, arch,
                      out / release.deb_name(version, arch), os.environ | {"SOURCE_DATE_EPOCH": epoch})
PYTHON
done

status=0
for file in "${builds[0]}/out"/*; do
    name="${file##*/}"
    other="${builds[1]}/out/$name"
    sha256sum "$file" "$other"
    if cmp "$file" "$other"; then
        echo "ok: $name is identical in both builds of $commit"
    else
        echo "NOT REPRODUCIBLE: $name differs between two builds of $commit" >&2
        status=1
    fi
    # A build path in the binary would break the comparison for anyone who
    # builds elsewhere, and can hold a user name. The archives are compressed,
    # and package this same agent.
    [[ "$name" == gamelink-agent-linux-* ]] || continue
    for path in "$work" "$HOME/"; do
        if grep -aqF -- "$path" "$file" "$other"; then
            echo "BUILD PATH in $name: it contains a directory of the build machine" >&2
            status=1
        fi
    done
done
if [[ $status == 0 ]]; then
    rm -rf -- "$work"
else
    echo "Both builds are in $work" >&2
fi
exit "$status"
