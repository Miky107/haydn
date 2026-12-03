#!/bin/sh
# Install the Haydn executables, and optionally the skills, from a release.
#
#   install.sh [--version V] [--opencode] [--agents] [--link DIR | --no-link] [--quiet]
#
# The four executables of one release go to
# ${HAYDN_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/haydn}/V/bin, and
# ${XDG_BIN_HOME:-$HOME/.local/bin}/haydn is linked to that version's haydn so
# operator commands run from any terminal. The skill wrapper runs this script
# the first time a skill needs them, and again when a new plugin version finds
# the link pointing at another one, so a plugin installed from a marketplace
# works without a compiler. Run it by hand to install ahead of time or for
# hosts without a marketplace:
#
#   --opencode  also install the skills and the reviewer agent into
#               ${OPENCODE_CONFIG_DIR:-$HOME/.config/opencode}
#   --agents    also install the skills into $HOME/.agents
#   --link DIR  link DIR/haydn instead of the XDG bin directory
#   --no-link   link nothing; HAYDN_NO_LINK=1 does the same
#
# A haydn that is not Haydn's own link into the install directory, such as a
# cargo install or a development build, is never replaced. When the link's
# directory is not on PATH, the script says once which line to add; it never
# edits shell startup files.
#
# Every archive is checked against SHA256SUMS before it is unpacked. A
# SHA256SUMS file next to this script, written when the plugin package was
# published, pins the executables; without it the release's own list is used.
# HAYDN_REPO (owner/name) and HAYDN_RELEASE_BASE (a URL ending before /vV)
# choose another source, for mirrors and tests.
set -eu

HAYDN_VERSION="0.6.0"

repo="${HAYDN_REPO:-miguelcsx/haydn}"
base="${HAYDN_RELEASE_BASE:-https://github.com/$repo/releases/download}"
here="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
version="$HAYDN_VERSION"
opencode=0
agents=0
link="${XDG_BIN_HOME:-$HOME/.local/bin}"
explicit_link=0
case "${HAYDN_NO_LINK:-}" in
    ''|0) ;;
    *) link= ;;
esac
quiet=0

fail() {
    printf 'haydn install: %s\n' "$*" >&2
    exit 1
}

say() {
    [ "$quiet" = 1 ] || printf '%s\n' "$*" >&2
}

while [ $# -gt 0 ]; do
    case "$1" in
        --version) [ $# -ge 2 ] || fail "--version needs a value"; version="${2#v}"; shift 2 ;;
        --opencode) opencode=1; shift ;;
        --agents) agents=1; shift ;;
        --link) [ $# -ge 2 ] || fail "--link needs a directory"; link="$2"; explicit_link=1; shift 2 ;;
        --no-link) link=; explicit_link=0; shift ;;
        --quiet) quiet=1; shift ;;
        -h|--help) sed -n '2,/^set -eu$/p' "$0" | sed '$d' | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) fail "unknown option: $1" ;;
    esac
done

platform() {
    os="$(uname -s)"
    arch="$(uname -m)"
    case "$os" in
        Darwin) os=darwin ;;
        Linux) os=linux ;;
        *) fail "no release build for $os; build from source with scripts/build-binaries.sh" ;;
    esac
    case "$arch" in
        arm64|aarch64) arch=arm64 ;;
        x86_64|amd64) arch=amd64 ;;
        *) fail "no release build for $arch; build from source with scripts/build-binaries.sh" ;;
    esac
    # A shell under Rosetta reports x86_64 on Apple silicon; prefer native code.
    if [ "$os" = darwin ] && [ "$arch" = amd64 ] &&
        [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then
        arch=arm64
    fi
    if [ "$os" = linux ] && ! ls /lib*/ld-linux* /lib/*/ld-linux* >/dev/null 2>&1; then
        fail "the Linux build needs glibc; build from source with scripts/build-binaries.sh"
    fi
    printf '%s_%s\n' "$os" "$arch"
}

fetch() {
    # fetch ASSET FILE
    # Each client's failure stays quiet while another may still succeed.
    if command -v curl >/dev/null 2>&1 &&
        curl -fsSL --connect-timeout 10 --retry 2 -o "$2" "$base/v$version/$1" 2>/dev/null; then
        return 0
    fi
    if command -v wget >/dev/null 2>&1 && wget -q -O "$2" "$base/v$version/$1"; then
        return 0
    fi
    if command -v gh >/dev/null 2>&1 &&
        gh release download "v$version" -R "$repo" -p "$1" -O "$2" --clobber >/dev/null 2>&1; then
        return 0
    fi
    fail "could not download $1 for v$version from $base (needs curl, wget or gh)"
}

sha256() {
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | cut -d' ' -f1
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | cut -d' ' -f1
    else
        openssl dgst -sha256 -r "$1" | cut -d' ' -f1
    fi
}

verify() {
    # verify ASSET FILE SUMS
    expected="$(awk -v name="$1" '$2 == name || $2 == "*" name { print $1 }' "$3")"
    [ -n "$expected" ] || fail "$1 is not listed in SHA256SUMS"
    actual="$(sha256 "$2")"
    [ "$actual" = "$expected" ] || fail "checksum mismatch for $1"
}

work="$(mktemp -d "${TMPDIR:-/tmp}/haydn-install.XXXXXX")"
trap 'rm -rf "$work"' EXIT INT TERM

sums="$work/SHA256SUMS"
release_sums_loaded=0
load_release_sums() {
    if [ "$release_sums_loaded" = 0 ]; then
        fetch SHA256SUMS "$work/release-SHA256SUMS"
        release_sums_loaded=1
    fi
    cp "$work/release-SHA256SUMS" "$sums"
}

download() {
    # download ASSET -> unpacked directory in $work/unpacked/ASSET
    if [ -f "$here/SHA256SUMS" ] && [ "$version" = "$HAYDN_VERSION" ] &&
        grep -q " \*\{0,1\}$1\$" "$here/SHA256SUMS"; then
        cp "$here/SHA256SUMS" "$sums"
    else
        load_release_sums
    fi
    fetch "$1" "$work/$1"
    verify "$1" "$work/$1" "$sums"
    mkdir -p "$work/unpacked/$1"
    tar -xzf "$work/$1" -C "$work/unpacked/$1"
}

home="${HAYDN_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/haydn}"
destination="$home/$version"

if [ ! -x "$destination/bin/haydn" ]; then
    target="$(platform)"
    asset="haydn_${version}_${target}.tar.gz"
    say "Installing Haydn $version ($target) into $destination"
    download "$asset"
    unpacked="$work/unpacked/$asset/haydn_${version}_${target}"
    for name in haydn haydn-structural haydn-complexity haydn-go-complexity; do
        [ -x "$unpacked/bin/$name" ] || fail "$asset does not contain bin/$name"
    done
    reported="$("$unpacked/bin/haydn" --version 2>/dev/null || true)"
    [ "$reported" = "haydn $version" ] || fail "$asset reports '$reported', expected 'haydn $version'"
    mkdir -p "$home"
    staging="$home/.$version.$$"
    rm -rf "$staging"
    mv "$unpacked" "$staging"
    # Another skill may have finished the same install first; keep that one.
    if [ -e "$destination" ]; then
        rm -rf "$staging"
    else
        mv "$staging" "$destination" 2>/dev/null || rm -rf "$staging"
        rm -rf "$destination/.$version.$$"
    fi
    [ -x "$destination/bin/haydn" ] || fail "install into $destination did not complete"
fi

install_tree() {
    # install_tree ASSET TARGET_DIR
    download "$1"
    mkdir -p "$2"
    for kind in skills agents; do
        [ -d "$work/unpacked/$1/$kind" ] || continue
        mkdir -p "$2/$kind"
        for entry in "$work/unpacked/$1/$kind"/*; do
            name="$(basename "$entry")"
            rm -rf "$2/$kind/$name"
            cp -R "$entry" "$2/$kind/$name"
        done
    done
    say "Installed Haydn skills into $2"
}

if [ "$opencode" = 1 ]; then
    install_tree "haydn-opencode_$version.tar.gz" "${OPENCODE_CONFIG_DIR:-$HOME/.config/opencode}"
fi
if [ "$agents" = 1 ]; then
    install_tree "haydn-agents_$version.tar.gz" "$HOME/.agents"
fi
notice() {
    # notice KEY MESSAGE: print MESSAGE on stderr once per KEY, even with
    # --quiet, because the skill wrapper runs this script quietly and the user
    # must still learn it. An explicit --link always prints.
    notices="$home/.notices"
    if [ "$explicit_link" = 0 ] && grep -qxF "$1" "$notices" 2>/dev/null; then
        return 0
    fi
    printf 'haydn install: %s\n' "$2" >&2
    printf '%s\n' "$1" >> "$notices" 2>/dev/null || true
}

link_haydn() {
    # link_haydn DIR: point DIR/haydn at this version, unless something other
    # than Haydn's own link into $home is there. A failure warns and leaves
    # the install as it is.
    file="$1/haydn"
    target="$destination/bin/haydn"
    current="$(readlink "$file" 2>/dev/null || true)"
    if [ -L "$file" ] || [ -e "$file" ]; then
        case "$current" in
            "$target") ;;
            "$home"/*/bin/haydn) ;;
            *)
                notice "foreign $file" "$file is not Haydn's link; left it in place. Remove it to run Haydn $version as haydn."
                return 0
                ;;
        esac
    fi
    if [ "$current" != "$target" ]; then
        # A new link renamed over the old one, so no reader sees it missing.
        if ! { mkdir -p "$1" && ln -s "$target" "$1/.haydn.$$" &&
            mv -f "$1/.haydn.$$" "$file"; } 2>/dev/null; then
            rm -f "$1/.haydn.$$"
            printf 'haydn install: could not link %s\n' "$file" >&2
            return 0
        fi
        say "Linked $file to Haydn $version"
    fi
    case ":$PATH:" in
        *":$1:"*) ;;
        *) notice "path $1" "$1 is not on your PATH, so haydn will not be found there. Add this line to your shell profile: export PATH=\"$1:\$PATH\"" ;;
    esac
}

if [ -n "$link" ]; then
    link_haydn "$link"
fi

printf '%s\n' "$destination/bin/haydn"
