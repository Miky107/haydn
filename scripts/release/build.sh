#!/bin/sh
# Build the release archive of the four executables for one Rust target.
#
#   scripts/release/build.sh RUST_TARGET OUTPUT_DIR
#
# RUST_TARGET is one of aarch64-apple-darwin, x86_64-apple-darwin,
# aarch64-unknown-linux-gnu, x86_64-unknown-linux-gnu. The archive is
# OUTPUT_DIR/haydn_VERSION_OS_ARCH.tar.gz and unpacks to
# haydn_VERSION_OS_ARCH/{bin/,third-party-licenses/,THIRD_PARTY_NOTICES}, the
# layout plugin/scripts/install.sh expects.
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
go_binary="${HAYDN_GO:-go}"
if [ "$(GOENV=off GOTOOLCHAIN=local "$go_binary" env GOVERSION)" != go1.27.4 ]; then
    printf '%s\n' 'Haydn releases require Go 1.27.4. Set HAYDN_GO to its executable.' >&2
    exit 1
fi

cargo build --locked --release --target "$target" --target-dir "$root/target"
cargo build --locked --release --target "$target" --target-dir "$root/target/complexity" \
    --manifest-path "$root/providers/complexity/Cargo.toml"
mkdir -p "$root/target/go-complexity/$target"
(
    cd "$root/providers/go-complexity"
    GOOS="$os" GOARCH="$arch" GOENV=off GOWORK=off GOTOOLCHAIN=local GOFLAGS= CGO_ENABLED=0 \
        "$go_binary" build -mod=readonly -trimpath -buildvcs=false \
        -o "$root/target/go-complexity/$target/haydn-go-complexity" .
)

stage="$root/target/release-stage/$name"
rm -rf "$stage"
mkdir -p "$stage/bin" "$stage/third-party-licenses"
cp "$root/target/$target/release/haydn" "$root/target/$target/release/haydn-structural" "$stage/bin/"
cp "$root/target/complexity/$target/release/haydn-complexity" "$stage/bin/"
cp "$root/target/go-complexity/$target/haydn-go-complexity" "$stage/bin/"
for provider in go-complexity structural; do
    for license in "$root/providers/$provider/licenses/"*.txt; do
        [ -f "$license" ] && cp "$license" "$stage/third-party-licenses/"
    done
done
[ -f "$root/providers/complexity/NOTICE" ] && cp "$root/providers/complexity/NOTICE" "$stage/THIRD_PARTY_NOTICES"
chmod 755 "$stage/bin/"*

mkdir -p "$output"
python3 "$root/scripts/release/pack.py" "$stage" "$output/$name.tar.gz" --prefix "$name"
