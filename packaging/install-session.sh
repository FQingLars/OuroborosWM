#!/bin/sh
# Install OuroborosWM as a Wayland session for SDDM/plasmalogin.
set -eu

ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
BIN=${BIN:-"$ROOT/target/release/ouroboroswm"}
SESSION_DIR=${SESSION_DIR:-/usr/share/wayland-sessions}

if [ "$(id -u)" -ne 0 ]; then
    echo "run as root: sudo $0" >&2
    exit 1
fi
if [ ! -x "$BIN" ]; then
    echo "missing release binary: $BIN (cargo build --release -p ouroboroswm)" >&2
    exit 1
fi

install -Dm755 "$BIN" /usr/local/bin/ouroboroswm
install -Dm644 "$ROOT/packaging/ouroboroswm.desktop" \
    "$SESSION_DIR/ouroboroswm.desktop"

echo "installed /usr/local/bin/ouroboroswm"
echo "installed $SESSION_DIR/ouroboroswm.desktop"
echo "log out and pick OuroborosWM in plasmalogin/SDDM"
