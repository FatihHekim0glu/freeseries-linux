#!/usr/bin/env bash
# Headless smoke test of the native window: starts under a private kwin_wayland --virtual with the daemon, checks that
# the window is mapped, connected (a second launch exits 0), shows the daemon's state, that closing the window ends
# the process, and that nothing of the sandbox survives. Needs the binaries: tools/linux/slint-sandbox.sh build
exec "$(dirname "${BASH_SOURCE[0]}")/../../../tools/linux/slint-sandbox.sh" smoke
