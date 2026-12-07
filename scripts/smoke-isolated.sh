#!/usr/bin/env bash
# Test only saved config and the disabled daemon. Never expose host input to it.
set -euo pipefail
binary=$(realpath "${1:?Usage: scripts/smoke-isolated.sh /path/to/keystroke-noise}")
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
export XDG_CONFIG_HOME="$root/config"
unset WAYLAND_DISPLAY DISPLAY PULSE_SERVER PIPEWIRE_REMOTE DBUS_SESSION_BUS_ADDRESS
test "$("$binary" status --settings-only | head -n1)" = enabled=false
test ! -e "$XDG_CONFIG_HOME"
"$binary" init
test -f "$XDG_CONFIG_HOME/keystroke-noise/sounds/mouse-left.wav"
test "$(stat -c %a "$XDG_CONFIG_HOME/keystroke-noise/config.toml")" = 600
test "$("$binary" enable)" = enabled=true
test "$("$binary" enable)" = enabled=true
test "$("$binary" status --settings-only | head -n1)" = enabled=true
test "$("$binary" disable)" = enabled=false
test "$("$binary" disable)" = enabled=false
if command -v bwrap >/dev/null; then
    # Prevent even accidental access to the host whitelist of input nodes.
    bwrap --bind / / --dev /dev -- timeout 1 "$binary" daemon >"$root/daemon.log" 2>&1 || test "$?" = 124
    grep -F 'ready (enabled=false)' "$root/daemon.log"
    ! grep -E 'rescan|cannot start audio' "$root/daemon.log"
else
    echo "SKIP disabled daemon: bubblewrap unavailable"
fi
"$binary" benchmark --iterations 20000
! "$binary" benchmark --iterations 0 >/dev/null 2>&1
echo "Isolated CLI smoke passed."
