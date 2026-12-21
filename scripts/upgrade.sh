#!/usr/bin/env bash
# Linux counterpart of app/scripts/upgrade.ps1: builds the packages from this working tree,
# installs them over the installed ones and starts the new daemon.
#
#   ./scripts/upgrade.sh [--build-only] [--no-ui] [--no-restart] [--sync-deps | --nodeps]
#
#   --build-only   makepkg only; print the package paths, install nothing, touch no service
#   --no-ui        build and install only the freeseries (daemon) package
#   --no-restart   do not restart the daemon or the UI afterwards
#   --sync-deps    makepkg -s: install missing makedepends with sudo pacman
#   --nodeps       makepkg -d: skip the dependency check (toolchain installed outside pacman)
#
# Audio of the FreeSeries sinks is gone for the few seconds the daemon restarts, as on Windows.
# Needs makepkg and, to install, sudo with pacman (the only sudo use besides --sync-deps). Never run it as root: makepkg refuses.
set -euo pipefail

build_only=0 want_ui=1 restart=1 mpflags=()
for a in "$@"; do
	case $a in
	--build-only) build_only=1 ;;
	--no-ui) want_ui=0 ;;
	--no-restart) restart=0 ;;
	--sync-deps) mpflags+=(-s) ;;
	--nodeps) mpflags+=(-d) ;;
	-h | --help) sed -n '2,14p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
	*) echo "upgrade.sh: unknown option $a" >&2; exit 2 ;;
	esac
done
[ "$(id -u)" -ne 0 ] || { echo "upgrade.sh: do not run as root" >&2; exit 1; }

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
# A toolchain installed in the home directory (rustup, node) is not on PATH in a fresh shell.
[ -r "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
[ -d "$HOME/.local/opt/node/bin" ] && export PATH="$HOME/.local/opt/node/bin:$PATH"
# PKGDEST on disk too (/tmp is a tmpfs): kept for --build-only, cleared before each build.
dest=$root/target/makepkg/pkg
rm -rf "$dest"; mkdir -p "$dest"

cd "$root/packaging/arch"
# -f replaces a previous build; -C cleans srcdir. Missing makedepends fail here with a list.
# BUILDDIR: on disk under the git-ignored target/ (not packaging/arch/src, and not /tmp, which is
# a tmpfs on Arch and would hold the cargo target dirs in RAM).
BUILDDIR=$root/target/makepkg PKGDEST=$dest makepkg -fC --noconfirm "${mpflags[@]}"
pkgs=("$dest"/freeseries-[0-9]*.pkg.tar.*)
if ((want_ui)); then
	# the Slint window; the WebKit one only when it was built (FREESERIES_WEBKIT=1)
	for f in "$dest"/freeseries-ui-[0-9]*.pkg.tar.* "$dest"/freeseries-ui-webkit-[0-9]*.pkg.tar.*; do [ -e "$f" ] && pkgs+=("$f"); done
fi
printf 'Built %s\n' "${pkgs[@]##*/}"

if ((build_only)); then
	# The packages stay in $dest.
	printf '%s\n' "${pkgs[@]}"
	exit 0
fi

# The UI binary is replaced under a running window otherwise; stop it and start it again later.
ui_was_running=0
if ((want_ui)) && pgrep -x 'freeseries|freeseries-ui|freeseries-webkit' >/dev/null; then
	ui_was_running=1
	# A glob that matches no unit still exits 0, so pkill always runs for UIs started outside a unit.
	systemctl --user stop 'app-dev.freeseries.app@*.service' 2>/dev/null || true
	pkill -x 'freeseries|freeseries-ui|freeseries-webkit' || true
fi

echo "Installing ${pkgs[*]##*/}"
sudo pacman -U --noconfirm "${pkgs[@]}"

if ((restart)); then
	# restart (plan section 16), like upgrade.ps1's /R: the new version runs afterwards even if the
	# daemon was stopped. This starts the unit; it does not enable it.
	systemctl --user daemon-reload
	systemctl --user restart freeseriesd.service
	if ((ui_was_running)); then
		# Through the daemon: the window gets its own cgroup and app id (plan section 11.4).
		freeseriesd ctl open_ui >/dev/null 2>&1 || true
	fi
fi
