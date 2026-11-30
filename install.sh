#!/bin/sh
# rustam — first install.
#
#   curl -fsSL https://github.com/Rustam2704/rustam/releases/latest/download/install.sh | sh
#
# This script is glue only: it finds the newest release for this machine, downloads and unpacks it, and hands it to
# the release's own installer (`rustam-ctl install`), which puts the build under ~/.local/share/rustam/versions/,
# links the programs into ~/.local/bin and adds the launcher entry.
# What this first install trusts: GitHub and the TLS connection to it, like any install script. (The installer
# checks every file against the list inside the same archive — that catches a damaged download, not a forged one.)
# From then on the program trusts only releases signed with the keys compiled into it.
# Later updates are the program's own: «Update» in its account menu, or `rustam-ctl update`.
# Nothing is installed system-wide and nothing needs root.
set -eu

REPO=https://github.com/Rustam2704/rustam
say() { printf 'rustam install: %s\n' "$*" >&2; }
die() { say "$*"; exit 1; }

[ "$(uname -s)" = Linux ] || die "rustam runs on Linux only (this is $(uname -s))"
case "$(uname -m)" in
  x86_64)
    PLATFORM=x86_64-v3-linux-gnu
    grep -qw avx2 /proc/cpuinfo || die "this CPU has no AVX2 and the published build needs it; build from source: $REPO"
    ;;
  aarch64) PLATFORM=aarch64-linux-gnu ;;
  *) die "there is no published build for $(uname -m); build from source: $REPO" ;;
esac

# The published builds are made on Debian 12 and need glibc 2.35 or newer.
LIBC=$(getconf GNU_LIBC_VERSION 2>/dev/null | awk '{ print $2 }')
[ -n "$LIBC" ] || die "this system does not use glibc; the published build needs glibc 2.35 or newer (build from source: $REPO)"
echo "$LIBC" | awk -F. '{ exit !($1 > 2 || ($1 == 2 && $2 >= 35)) }' \
  || die "this system has glibc $LIBC; the published build needs 2.35 or newer (build from source: $REPO)"

[ -n "${WAYLAND_DISPLAY:-}" ] || die "no Wayland session here (WAYLAND_DISPLAY is not set); rustam is a Wayland program — run this from a terminal of your desktop session"
systemctl --user show-environment >/dev/null 2>&1 \
  || die "the systemd user manager does not answer (systemctl --user); rustam keeps its terminal sessions in systemd user units"
for tool in curl tar; do
  command -v "$tool" >/dev/null 2>&1 || die "'$tool' is needed for the install and was not found"
done

# The newest release: the address of "latest" redirects to its tag.
LATEST=$(curl -fsSLI -o /dev/null -w '%{url_effective}' "$REPO/releases/latest") \
  || die "GitHub could not be reached ($REPO/releases/latest)"
VERSION=${LATEST##*/v}
case "$VERSION" in
  ''|*[!0-9.]*) die "could not tell the newest release from $LATEST" ;;
esac

CACHE=${XDG_CACHE_HOME:-$HOME/.cache}
mkdir -p "$CACHE"
WORK=$(mktemp -d "$CACHE/rustam-install.XXXXXX")
trap 'rm -rf "$WORK"' EXIT INT TERM
ARCHIVE=rustam-$VERSION-$PLATFORM.tar.gz
say "downloading rustam $VERSION for $PLATFORM"
curl -fSL --progress-bar "$REPO/releases/download/v$VERSION/$ARCHIVE" -o "$WORK/$ARCHIVE" \
  || die "release $VERSION has no build for $PLATFORM, or the download failed ($REPO/releases/tag/v$VERSION)"
mkdir "$WORK/package"
tar -xzf "$WORK/$ARCHIVE" -C "$WORK/package" || die "the downloaded archive could not be unpacked"

# The window needs these libraries from the system; say which are missing instead of failing at its first start.
MISSING=$(ldd "$WORK/package/rustam" 2>/dev/null | awk '/not found/ { print $1 }' | tr '\n' ' ')
[ -z "$MISSING" ] || die "these libraries are missing on this system: $MISSING(install them with the system's package manager and run this again)"

"$WORK/package/rustam-ctl" install "$WORK/package"

# Where the installer linked the programs: $XDG_BIN_HOME when it names a folder, else ~/.local/bin.
case "${XDG_BIN_HOME:-}" in /*) BIN=$XDG_BIN_HOME ;; *) BIN=$HOME/.local/bin ;; esac
case ":$PATH:" in
  *":$BIN:"*) ;;
  *) say "note: $BIN is not in PATH; the launcher entry works without it, the commands rustam and rustam-ctl need it" ;;
esac
say "done: start «rustam» from your application launcher, or run $BIN/rustam"
