#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "${SCRIPT_DIR}/../.." && pwd)"

PREFIX="/usr/local"
BIN_SRC="${REPO_ROOT}/target/release/rustdesk"
BIN_DST="${PREFIX}/bin/rustdesk"
ICON_SRC="${REPO_ROOT}/res/128x128.png"
ICON_DIR="${PREFIX}/share/icons/hicolor/128x128/apps"
ICON_DST="${ICON_DIR}/rustdesk.png"
DESKTOP_SRC="${SCRIPT_DIR}/rustdesk.desktop"
DESKTOP_DIR="${PREFIX}/share/applications"
DESKTOP_DST="${DESKTOP_DIR}/rustdesk.desktop"
RC_SRC="${SCRIPT_DIR}/rustdesk.rc"
RC_DST="${PREFIX}/etc/rc.d/rustdesk"

DO_BUILD=0
WITH_SERVICE=0
DO_UNINSTALL=0

usage() {
    cat <<EOF
Usage: $(basename "$0") [OPTIONS]

Install or uninstall RustDesk natively on FreeBSD / GhostBSD.

Options:
  --build          Build target/release/rustdesk before installing
  --with-service   Also install, enable, and start the rc.d service
  --uninstall      Stop service and remove installed files
  -h, --help       Show this help message
EOF
}

for arg in "$@"; do
    case "$arg" in
        --build)
            DO_BUILD=1
            ;;
        --with-service)
            WITH_SERVICE=1
            ;;
        --uninstall)
            DO_UNINSTALL=1
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            usage >&2
            exit 1
            ;;
    esac
done

as_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo "$@"
    fi
}

refresh_desktop_caches() {
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        as_root gtk-update-icon-cache -f "${PREFIX}/share/icons/hicolor" >/dev/null 2>&1 || true
    fi
    if command -v update-desktop-database >/dev/null 2>&1; then
        as_root update-desktop-database "${DESKTOP_DIR}" >/dev/null 2>&1 || true
    fi
}

if [ "${DO_UNINSTALL}" -eq 1 ]; then
    echo "Uninstalling RustDesk from ${PREFIX}..."
    if [ -x "${RC_DST}" ]; then
        as_root service rustdesk stop >/dev/null 2>&1 || true
        as_root service rustdesk disable >/dev/null 2>&1 || true
    fi
    as_root rm -f "${BIN_DST}" "${RC_DST}" "${DESKTOP_DST}" "${ICON_DST}"
    refresh_desktop_caches
    echo "RustDesk uninstalled."
    exit 0
fi

if [ "${DO_BUILD}" -eq 1 ] || [ ! -x "${BIN_SRC}" ]; then
    echo "Building RustDesk release binary..."
    (
        cd "${REPO_ROOT}"
        cargo build --release --bin rustdesk --features linux-pkg-config
    )
fi

if [ ! -f "${BIN_SRC}" ] || [ -L "${BIN_SRC}" ] || [ ! -x "${BIN_SRC}" ]; then
    echo "Release binary not found (or invalid symlink) at ${BIN_SRC}" >&2
    exit 1
fi

echo "Installing binary to ${BIN_DST}..."
as_root install -m 0755 "${BIN_SRC}" "${BIN_DST}"

echo "Installing icon to ${ICON_DST}..."
as_root install -d "${ICON_DIR}"
as_root install -m 0644 "${ICON_SRC}" "${ICON_DST}"

echo "Installing desktop launcher to ${DESKTOP_DST}..."
as_root install -d "${DESKTOP_DIR}"
as_root install -m 0644 "${DESKTOP_SRC}" "${DESKTOP_DST}"

if [ "${WITH_SERVICE}" -eq 1 ]; then
    echo "Installing and enabling rc.d service at ${RC_DST}..."
    as_root install -m 0555 "${RC_SRC}" "${RC_DST}"
    as_root service rustdesk enable
    as_root service rustdesk restart || as_root service rustdesk start
fi

refresh_desktop_caches

echo "Done! Launch RustDesk from your Applications menu or by running: rustdesk"
