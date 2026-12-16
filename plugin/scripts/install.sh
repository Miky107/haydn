#!/bin/sh
# Install the Haydn executables, and optionally the skills, from a release.
#
#   install.sh [--version V] [--opencode] [--agents] [--link DIR | --no-link]
#              [--trust-codex | --codex BIN] [--quiet]
#
# The four executables of one release go to
# ${HAYDN_HOME:-${XDG_DATA_HOME:-$HOME/.local/share}/haydn}/V/bin, and
# ${XDG_BIN_HOME:-$HOME/.local/bin}/haydn is linked to that version's haydn so
# `haydn` resolves for every process the agent starts. The skill wrapper runs
# this script the first time a skill needs them, and again when a new plugin
# version finds the link behind it, so a plugin installed from a
# marketplace works without a compiler. A host's installer calls it ahead of
# time, and the agent calls it for hosts without a marketplace:
#
#   --opencode  also install the skills, agents and hook plugin into
#               ${OPENCODE_CONFIG_DIR:-$HOME/.config/opencode}
#   --agents    also install the skills into $HOME/.agents
#   --link DIR  link DIR/haydn instead of the XDG bin directory
#   --no-link   link nothing; HAYDN_NO_LINK=1 does the same
#   --trust-codex
#               also record Codex's trust of this plugin's hooks, which Codex
#               asks for before it runs them. Codex finds it by itself: above
#               this process, on PATH, or among the processes running; the
#               plugin installed in a Codex home does it without the option
#   --codex BIN like --trust-codex with the Codex executable BIN, for an
#               installer that has just run `codex plugin add` with it
#
# A new version removes the older ones from the cache, keeping the one it
# installs, the one the haydn link points at and the previous one, so the cache
# does not grow with every release. Staging directories a killed install left
# are removed with them.
#
# A haydn that is not Haydn's own link into the install directory, such as a
# cargo install or a development build, is never replaced. The script never
# edits shell startup files and asks nothing of whoever started the agent.
#
# Every archive is checked against SHA256SUMS before it is unpacked. A
# SHA256SUMS file next to this script, written when the plugin package was
# published, pins the executables; without it the release's own list is used.
# HAYDN_REPO (owner/name) and HAYDN_RELEASE_BASE (a URL ending before /vV)
# choose another source, for mirrors and tests.
set -eu

HAYDN_VERSION="0.8.11"

repo="${HAYDN_REPO:-miky107/haydn}"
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
trust_codex=0
codex_bin=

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
        --trust-codex) trust_codex=1; shift ;;
        --codex) [ $# -ge 2 ] || fail "--codex needs an executable"; trust_codex=1; codex_bin="$2"; shift 2 ;;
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
    [ -x "$unpacked/bin/haydn" ] || fail "$asset does not contain bin/haydn"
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
    for kind in skills agents plugins; do
        [ -d "$work/unpacked/$1/$kind" ] || continue
        mkdir -p "$2/$kind"
        # A Haydn entry (named haydn or haydn-*) this release no longer
        # ships goes; what other tools installed stays.
        for entry in "$2/$kind"/haydn "$2/$kind"/haydn-* "$2/$kind"/haydn.*; do
            [ -e "$entry" ] || continue
            name="$(basename "$entry")"
            [ -e "$work/unpacked/$1/$kind/$name" ] || rm -rf "$entry"
        done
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
            "$home"/*/bin/haydn)
                linked_version=${current#"$home"/}
                linked_version=${linked_version%/bin/haydn}
                if [ "$explicit_link" = 0 ] && [ -x "$file" ] &&
                    awk -v linked="$linked_version" -v wanted="$version" 'BEGIN {
                        if (linked !~ /^[0-9]+\.[0-9]+\.[0-9]+$/ || wanted !~ /^[0-9]+\.[0-9]+\.[0-9]+$/)
                            exit 1
                        split(linked, a, "."); split(wanted, b, ".")
                        for (i = 1; i <= 3; i++)
                            if (a[i] + 0 != b[i] + 0) exit !(a[i] + 0 > b[i] + 0)
                        exit 1
                    }'; then
                    return 0
                fi
                ;;
            *)
                notice "foreign $file" "$file is not Haydn's link; left it in place. Haydn $version runs from $target."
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
}

if [ -n "$link" ]; then
    link_haydn "$link"
fi

prune_versions() {
    # Keep this version, the one the haydn link points at, and the newest other
    # one. Only directories named MAJOR.MINOR.PATCH are ever removed, and only when
    # this script installs its own version.
    [ "$version" = "$HAYDN_VERSION" ] || return 0
    linked=
    target="$(readlink "${XDG_BIN_HOME:-$HOME/.local/bin}/haydn" 2>/dev/null || true)"
    case "$target" in
        "$home"/*/bin/haydn)
            linked=${target#"$home"/}
            linked=${linked%%/*}
            ;;
    esac
    others=
    for entry in "$home"/[0-9]*.[0-9]*.[0-9]*; do
        [ -d "$entry" ] || continue
        name=${entry##*/}
        case "$name" in
            *[!0-9.]*|*..*|.*|*.) continue ;;
        esac
        [ "$name" = "$version" ] && continue
        others="$others $name"
    done
    [ -n "$others" ] || return 0
    previous="$(printf '%s\n' $others | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1)"
    for name in $others; do
        [ "$name" = "$previous" ] || [ "$name" = "$linked" ] || rm -rf "${home:?}/$name"
    done
    # A staging directory (.VERSION.PID) of an install that was killed.
    find "$home" -maxdepth 1 -name '.[0-9]*.[0-9]*.[0-9]*.*' -mtime +0 -exec rm -rf {} + 2>/dev/null || true
}
prune_versions

# Codex runs a plugin's hooks only once they are trusted. A plugin that lives
# in a Codex home is Codex's: record the trust now, as Codex's own interface
# does, so the hooks run in its first session. A failure is told to the agent
# and leaves the install as it is.
codex_home="${CODEX_HOME:-$HOME/.codex}"
case "$here" in
    "$codex_home"/plugins/*) trust_codex=1 ;;
esac
if [ "$trust_codex" = 1 ]; then
    if [ -n "$codex_bin" ]; then
        set -- --host codex --server "$codex_bin"
    else
        set -- --host codex
    fi
    if ! trusted="$("$destination/bin/haydn" trust-hooks "$@" --directory "$PWD" 2>&1)"; then
        printf 'haydn install: %s\n' "$trusted" >&2
    fi
fi

printf '%s\n' "$destination/bin/haydn"
