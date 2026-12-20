#!/bin/sh
# usage: chromium-run.sh page.html  -> the serialized DOM on stdout.
# Headless Chromium (no window, no GPU, software 2D canvas), en-US so toLocaleTimeString is deterministic.
# Isolated from the desktop session: an empty environment (no DISPLAY, WAYLAND_DISPLAY or session bus address),
# a private XDG_RUNTIME_DIR (so no PipeWire, Pulse or Wayland socket can be reached), a private session bus that can
# start no services (headless Chromium otherwise activates xdg-document-portal, which mounts a FUSE file system in
# the runtime dir), and a throw-away HOME, XDG_CONFIG_HOME and XDG_CACHE_HOME (neither the user's profile, nor ~/.pki,
# nor a user fontconfig file is read or written). Fonts therefore come from the system fontconfig only.
set -eu
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT INT TERM
mkdir -p "$T/run" "$T/home" "$T/config" "$T/cache" "$T/profile"
chmod 700 "$T" "$T/run"
cat > "$T/bus.conf" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:dir=$T/run</listen>
  <auth>EXTERNAL</auth>
  <policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy>
</busconfig>
EOF
env -i PATH=/usr/bin:/bin LANG=en_US.UTF-8 TZ=UTC HOME="$T/home" XDG_RUNTIME_DIR="$T/run" XDG_CONFIG_HOME="$T/config" \
  XDG_CACHE_HOME="$T/cache" XDG_DATA_HOME="$T/home/.local/share" \
  dbus-run-session --config-file="$T/bus.conf" -- timeout 600 chromium --headless=new --no-sandbox --disable-gpu \
  --disable-extensions --mute-audio --no-first-run --lang=en-US --user-data-dir="$T/profile" --virtual-time-budget=60000 \
  --dump-dom "file://$1" 2>/dev/null
