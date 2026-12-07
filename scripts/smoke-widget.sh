#!/usr/bin/env bash
# Exercise the real QuickShell controller and packaged CLI, not the running shell.
set -euo pipefail
binary=$(realpath "${1:?Usage: scripts/smoke-widget.sh /path/to/keystroke-noise}")
repo=$(cd "$(dirname "$0")/.." && pwd)
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir -m700 "$root"/{config,cache,runtime,state}
export XDG_CONFIG_HOME="$root/config" XDG_CACHE_HOME="$root/cache"
export XDG_RUNTIME_DIR="$root/runtime" XDG_STATE_HOME="$root/state"
export KEYSTROKE_NOISE_BIN="$binary" QT_QPA_PLATFORM=offscreen
unset WAYLAND_DISPLAY DISPLAY DBUS_SESSION_BUS_ADDRESS
cp "$repo/widgets/keystroke-noise/"{NoiseControl,LocalCommandAction}.qml "$root/"
cat >"$root/shell.qml" <<'QML'
import QtQuick
import Quickshell

Scope {
    id: root
    property int phase: 0
    NoiseControl { id: control }
    Timer {
        interval: 80
        repeat: true
        running: true
        onTriggered: {
            if (control.busy || !control.known)
                return
            if (root.phase === 0 && !control.optedIn) {
                root.phase++
                control.setEnabled(true)
            } else if (root.phase === 1 && control.optedIn) {
                root.phase++
                control.setEnabled(false)
            } else if (root.phase === 2 && !control.optedIn) {
                console.log("KeystrokeNoise widget off/on/off passed")
                Qt.quit()
            }
        }
    }
}
QML
timeout 15 quickshell --no-color --path "$root/shell.qml" >"$root/log" 2>&1 || { cat "$root/log"; exit 1; }
grep -F 'KeystrokeNoise widget off/on/off passed' "$root/log" || { cat "$root/log"; exit 1; }
test "$("$binary" status --settings-only | head -n1)" = enabled=false
