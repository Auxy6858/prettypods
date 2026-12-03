#!/usr/bin/env bash
set -euo pipefail

UUID="prettypods@auxy"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC_DIR="${SCRIPT_DIR}/${UUID}"
DEST_ROOT="${HOME}/.local/share/gnome-shell/extensions"
DEST_DIR="${DEST_ROOT}/${UUID}"

mkdir -p "${DEST_ROOT}"

# Keep bundled SVG icons in sync with src/gnome_ui/assets
if [ -d "${SCRIPT_DIR}/../src/gnome_ui/assets" ]; then
    mkdir -p "${SRC_DIR}/icons"
    cp "${SCRIPT_DIR}/../src/gnome_ui/assets/"*.svg "${SRC_DIR}/icons/"
fi

if [ "${1:-}" = "--copy" ]; then
    rm -rf "${DEST_DIR}"
    cp -r "${SRC_DIR}" "${DEST_DIR}"
    echo "Copied extension to ${DEST_DIR}"
else
    ln -sfn "${SRC_DIR}" "${DEST_DIR}"
    echo "Symlinked ${DEST_DIR} -> ${SRC_DIR}"
fi

echo ""
echo "Next steps:"
echo "  1. Log out and back in (Wayland) so GNOME Shell discovers the new extension."
echo "  2. Enable it with:"
echo "       gnome-extensions enable ${UUID}"
echo "  3. Start Prettypods (pass --use-old-tray anytime to force the legacy ksni tray)."
