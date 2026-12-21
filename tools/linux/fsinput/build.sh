#!/usr/bin/env bash
# Builds fsinput (a client of KWin's org_kde_kwin_fake_input) into $1 (default $TMPDIR/fsinput). Needs gcc, wayland-scanner, libwayland-client.
# Commands on stdin, one per line: `m X Y` pointer to X,Y | `c` click | `d`/`u` button down/up | `r` right click | `a N` wheel
# | `h N` horizontal wheel | `k CODE` evdev key | `t TEXT` type | `w MS` wait. Prints `ok` after each. The compositor must
# be a private one started with KWIN_WAYLAND_NO_PERMISSION_CHECKS=1 (tools/linux/mic-drive.sh does that).
set -eu
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=${1:-${TMPDIR:-$HOME/.cache}/fsinput}
mkdir -p "$out"
wayland-scanner client-header "$here/fake-input.xml" "$out/fake-input-client.h"
wayland-scanner private-code "$here/fake-input.xml" "$out/fake-input-code.c"
gcc -O1 -I"$out" -o "$out/fsinput" "$here/fsinput.c" "$out/fake-input-code.c" $(pkg-config --cflags --libs wayland-client)
echo "$out/fsinput"
