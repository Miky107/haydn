#!/bin/sh
set -eu

root="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$root"
cargo build --locked --release --target-dir "$root/target" "$@"
cargo build --locked --release --target-dir "$root/target/complexity" \
    --manifest-path "$root/providers/complexity/Cargo.toml" "$@"

go_binary="${HAYDN_GO:-go}"
if [ "$(GOENV=off GOTOOLCHAIN=local "$go_binary" env GOVERSION)" != go1.27.4 ]; then
    printf '%s\n' 'Haydn packaging requires Go 1.27.4. Set HAYDN_GO to its executable.' >&2
    exit 1
fi
for option do
    case "$option" in
        --offline|--frozen) export GOPROXY=off ;;
    esac
done

mkdir -p "$root/target/go-complexity"
cd "$root/providers/go-complexity"
GOENV=off GOWORK=off GOTOOLCHAIN=local GOFLAGS= CGO_ENABLED=0 "$go_binary" build \
    -mod=readonly -trimpath -buildvcs=false -o "$root/target/go-complexity/haydn-go-complexity" .
