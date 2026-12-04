#!/bin/sh
set -eu

root="$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)"
cd "$root"
cargo build --locked --release --target-dir "$root/target" "$@"
