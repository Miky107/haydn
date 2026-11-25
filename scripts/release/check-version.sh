#!/bin/sh
# Fail unless TAG (vX.Y.Z) matches every place that declares Haydn's version.
#
#   scripts/release/check-version.sh vX.Y.Z
set -eu

[ $# -eq 1 ] || { printf '%s\n' "usage: $0 vX.Y.Z" >&2; exit 2; }
root="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
version="${1#v}"
status=0

check() {
    # check FILE FOUND
    if [ "$2" != "$version" ]; then
        printf '%s declares %s, tag says %s\n' "$1" "${2:-nothing}" "$version" >&2
        status=1
    fi
}

check Cargo.toml "$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)"
for manifest in plugin/plugin.json plugin/.claude-plugin/plugin.json \
    plugin/.codex-plugin/plugin.json plugin/.cursor-plugin/plugin.json \
    plugin/hosts/omp/package.json; do
    check "$manifest" "$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["version"])' "$root/$manifest")"
done
for script in plugin/scripts/haydn plugin/scripts/install.sh; do
    check "$script" "$(sed -n 's/^HAYDN_VERSION="\(.*\)"$/\1/p' "$root/$script")"
done
exit "$status"
