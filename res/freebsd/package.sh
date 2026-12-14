#!/bin/sh
#
# Package a built target/release/rustdesk as a FreeBSD .pkg and a binary tarball.
#
# Usage: res/freebsd/package.sh <tag> [outdir]
#   <tag>     release tag, e.g. v1.5.4-freebsd.1
#   [outdir]  where to write the artifacts (default: dist)
#
# RUSTDESK_BIN overrides the binary path (default: target/release/rustdesk).
#
# Tag v<upstream>-freebsd.<N> becomes pkg version <upstream> for N=1 and
# <upstream>_<N-1> afterwards, matching DISTVERSION + PORTREVISION in the port.

set -eu

TAG="${1:?usage: $0 <tag> [outdir]}"
OUTDIR="${2:-dist}"

case "${TAG}" in
    v*-freebsd.*) ;;
    *)
        echo "tag must look like v1.5.4-freebsd.1, got: ${TAG}" >&2
        exit 1
        ;;
esac

UPSTREAM="${TAG#v}"
UPSTREAM="${UPSTREAM%%-freebsd.*}"
REV="${TAG##*-freebsd.}"
if [ "${REV}" -le 1 ]; then
    PKGVER="${UPSTREAM}"
else
    PKGVER="${UPSTREAM}_$((REV - 1))"
fi

REPO_ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
BIN="${RUSTDESK_BIN:-${REPO_ROOT}/target/release/rustdesk}"
[ -x "${BIN}" ] || { echo "missing ${BIN}; build it first" >&2; exit 1; }

ABI="$(pkg config abi)"
ARCH="$(uname -m)"
OSMAJOR="$(uname -r | cut -d. -f1)"

WORK="$(mktemp -d -t rustdesk-pkg)"
trap 'rm -rf "${WORK}"' EXIT
STAGE="${WORK}/stage"
PREFIX=/usr/local

install -d "${STAGE}${PREFIX}/bin" \
    "${STAGE}${PREFIX}/etc/rc.d" \
    "${STAGE}${PREFIX}/share/applications" \
    "${STAGE}${PREFIX}/share/icons/hicolor/128x128/apps"
install -m 0755 -s "${BIN}" "${STAGE}${PREFIX}/bin/rustdesk"
install -m 0555 "${REPO_ROOT}/res/freebsd/rustdesk.rc" "${STAGE}${PREFIX}/etc/rc.d/rustdesk"
install -m 0644 "${REPO_ROOT}/res/freebsd/rustdesk.desktop" "${STAGE}${PREFIX}/share/applications/rustdesk.desktop"
install -m 0644 "${REPO_ROOT}/res/128x128.png" "${STAGE}${PREFIX}/share/icons/hicolor/128x128/apps/rustdesk.png"

# Packages owning the shared libraries the binary links, plus tools it runs or dlopens.
# Base-system libraries are owned by no package (or by FreeBSD-*/GhostBSD-* pkgbase packages) and are skipped.
deps_names() {
    ldd "${BIN}" | awk '/=>/ { print $3 }' | while read -r lib; do
        pkg which -q "${lib}" 2>/dev/null || true
    done
    for tool in xdotool consolekit2 sudo xrandr; do
        pkg query '%n-%v' "${tool}" 2>/dev/null || true
    done
}

{
    echo "deps: {"
    deps_names | sort -u | grep -Ev '^(FreeBSD|GhostBSD)-' | while read -r namever; do
        [ -n "${namever}" ] || continue
        name="${namever%-*}"
        pkg query '  "%n": { origin: "%o", version: "%v" },' "${name}"
    done
    echo "}"
} > "${WORK}/deps.ucl"

cat > "${WORK}/+MANIFEST" <<EOF
name: rustdesk
version: "${PKGVER}"
origin: net/rustdesk
comment: "Remote desktop client and host (native FreeBSD build)"
www: "https://github.com/mbnunes/rustdesk"
maintainer: "ports@FreeBSD.org"
prefix: "${PREFIX}"
abi: "${ABI}"
licenselogic: single
licenses: [ AGPLv3 ]
categories: [ net ]
desc: <<EOD
RustDesk is an open source remote desktop application. This package is a
native FreeBSD build (X11 + PulseAudio + ConsoleKit2) with a GTK3 interface.
EOD
messages: [
  { message: "To let RustDesk accept incoming connections, enable the service. It needs D-Bus running for ConsoleKit2:\n  sysrc dbus_enable=YES\n  service dbus start\n  sysrc rustdesk_enable=YES\n  service rustdesk start" }
]
EOF
cat "${WORK}/deps.ucl" >> "${WORK}/+MANIFEST"

(cd "${STAGE}" && find . -type f | sed 's|^\./|/|' | sort) > "${WORK}/plist"

mkdir -p "${OUTDIR}"
pkg create -M "${WORK}/+MANIFEST" -r "${STAGE}" -p "${WORK}/plist" -o "${OUTDIR}"

TARBALL="${OUTDIR}/rustdesk-${TAG}-freebsd${OSMAJOR}-${ARCH}.tar.gz"
tar -czf "${TARBALL}" -C "${STAGE}${PREFIX}" bin etc share

(cd "${OUTDIR}" && sha256 -r ./*.pkg ./*.tar.gz > SHA256SUMS)
ls -l "${OUTDIR}"
