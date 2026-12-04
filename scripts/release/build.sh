#!/bin/sh
# Build the release archive of the haydn executable for one Rust target.
#
#   scripts/release/build.sh RUST_TARGET OUTPUT_DIR
#
# RUST_TARGET is one of aarch64-apple-darwin, x86_64-apple-darwin,
# aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu. The archive is
# OUTPUT_DIR/haydn_VERSION_OS_ARCH.tar.gz and unpacks to
# haydn_VERSION_OS_ARCH/bin/haydn, the layout plugin/scripts/install.sh expects.
set -eu

[ $# -eq 2 ] || { printf '%s\n' "usage: $0 RUST_TARGET OUTPUT_DIR" >&2; exit 2; }
target="$1"
output="$2"
root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"

case "$target" in
    aarch64-apple-darwin) os=darwin; arch=arm64 ;;
    x86_64-apple-darwin) os=darwin; arch=amd64 ;;
    aarch64-unknown-linux-gnu) os=linux; arch=arm64 ;;
    x86_64-unknown-linux-gnu) os=linux; arch=amd64 ;;
    *) printf '%s\n' "unsupported target: $target" >&2; exit 2 ;;
esac

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)"
name="haydn_${version}_${os}_${arch}"
cargo build --locked --release --target "$target" --target-dir "$root/target"

stage="$root/target/release-stage/$name"
rm -rf "$stage"
mkdir -p "$stage/bin"
cp "$root/target/$target/release/haydn" "$stage/bin/"
chmod 755 "$stage/bin/haydn"

mkdir -p "$output"
python3 "$root/scripts/release/pack.py" "$stage" "$output/$name.tar.gz" --prefix "$name"
