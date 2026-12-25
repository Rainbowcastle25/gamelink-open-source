#!/usr/bin/env bash
# Build a fully static Linux agent with Rust + Go, using Zig's musl toolchain.
# Usage: scripts/build-agent.sh [amd64|arm64] [output]
set -euo pipefail
cd "$(dirname "$0")/.."
arch="${1:-amd64}"
case "$arch" in
    amd64) target=x86_64-unknown-linux-musl ;;
    arm64) target=aarch64-unknown-linux-musl ;;
    *) echo "unsupported Linux architecture: $arch" >&2; exit 2 ;;
esac
out="${2:-dist/gamelink-agent-linux-$arch}"
# Never accidentally ship the test-only panic method.
if [[ -n "${GAMELINK_FFI_FEATURES:-}" ]]; then
    echo "GAMELINK_FFI_FEATURES must be unset for release builds" >&2
    exit 2
fi
# Panic messages hold source paths. Replace the checkout and Cargo directories
# with fixed names, so the same commit gives the same bytes in any directory and
# the binary names no build machine. scripts/check-reproducible.sh checks this.
# Cargo's encoded form keeps a path that contains spaces in one flag.
flags=()
[[ -z "${RUSTFLAGS:-}" ]] || read -r -a flags <<< "$RUSTFLAGS"
flags+=("--remap-path-prefix=$PWD=/gamelink" "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo")
encode_flags() { local IFS=$'\x1f'; printf '%s' "$*"; }
CARGO_ENCODED_RUSTFLAGS="$(encode_flags "${flags[@]}")" bash scripts/build-agent-shim.sh "$target"
mkdir -p "$(dirname "$out")"
# Rust's bundled LLD and musl provide the final static runtime; Zig compiles
# the Go archive. This avoids two competing sets of C startup objects.
flags+=(-C linker=rust-lld -C linker-flavor=ld.lld -C relocation-model=static -C strip=symbols)
# Preserve the target's Cortex-A53 erratum workaround when bypassing cc.
[[ "$arch" != arm64 ]] || flags+=(-C link-arg=--fix-cortex-a53-843419)
# Cargo's TLS dependency also compiles C code for the musl target.
env "CC_${target//-/_}=$PWD/scripts/zig-cc-linux-$arch.sh" \
    CARGO_ENCODED_RUSTFLAGS="$(encode_flags "${flags[@]}")" \
    cargo build --manifest-path core/Cargo.toml --locked --release -p gamelink-agent --target "$target"
cp "core/target/$target/release/gamelink-agent" "$out"
