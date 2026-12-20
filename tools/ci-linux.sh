#!/usr/bin/env bash
# Linux CI, one script for the workflow and for a local run (docs/linux-port.md sections 16 and 17).
#
#   tools/ci-linux.sh              every stage
#   tools/ci-linux.sh pkg windows  only the named stages, in the order of the list below
#
# Stages: lint root daemon clippy sandbox ui client windows pkg
# A stage whose inputs do not exist yet (no daemon crate, no sandbox tests, no PKGBUILD) prints
# "SKIP <stage>: <why>" and succeeds, so the script can land early and grow with the work packages.
# A missing tool is a failure, unless CI_SKIP_MISSING_TOOLS=1 (local runs on a partial machine).
#
# Environment:
#   CI_OUT          output directory (default: <repo>/target/ci): package build dir, packages, SHA256SUMS
#   MAKEPKG_FLAGS   extra makepkg flags, for example -s to install makedepends locally
#   SANDBOX_PROFILE cargo profile of the sandbox stage (default dist, the profile the package ships: the
#                   memory gates of the section 13 budget are only meaningful on it; a release build is
#                   1 MB of PSS bigger)
#
# Nothing here touches the live audio session: the sandbox stage runs in tools/pw-sandbox/run.sh.
set -euo pipefail

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
cd "$root"
[ -r "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
[ -d "$HOME/.local/opt/node/bin" ] && export PATH="$HOME/.local/opt/node/bin:$PATH"
out=${CI_OUT:-$root/target/ci}
mkdir -p "$out"

all_stages=(lint root daemon clippy sandbox ui client windows pkg)
stages=("$@")
((${#stages[@]})) || stages=("${all_stages[@]}")

ran=() skipped=()
skip() { echo "SKIP $1: $2"; skipped+=("$1"); }
need() { # need <stage> <tool>...: returns 1 (after printing SKIP) when a tool is missing and allowed to be
	local s=$1 t; shift
	for t in "$@"; do
		command -v "$t" >/dev/null && continue
		if [ "${CI_SKIP_MISSING_TOOLS:-0}" = 1 ]; then skip "$s" "tool '$t' not installed"; return 1; fi
		echo "FAIL $s: tool '$t' not installed" >&2; exit 1
	done
}
has_daemon() { [ -f linux/freeseriesd/Cargo.toml ]; }
cargo_version() { sed -n 's/^version *= *"\(.*\)"/\1/p' Cargo.toml | head -1; }

stage_lint() { # static checks of the packaging files and scripts; needs no build
	local f ran_any=0
	for f in scripts/upgrade.sh tools/ci-linux.sh tools/budget.sh tools/pw-sandbox/*.sh; do
		[ -f "$f" ] && bash -n "$f"
	done
	if [ -f packaging/desktop/dev.freeseries.app.desktop ]; then
		need lint desktop-file-validate && desktop-file-validate packaging/desktop/dev.freeseries.app.desktop
		ran_any=1
	fi
	if [ -f packaging/udev/70-freeseries.rules ]; then
		need lint udevadm && udevadm verify packaging/udev/70-freeseries.rules
		ran_any=1
	fi
	if [ -f packaging/systemd/freeseriesd.service ]; then
		# verify wants the ExecStart binary to exist: point it at /bin/true in a temp copy.
		# --user needs XDG_RUNTIME_DIR ("Failed to initialize manager" without it), which a CI
		# container under sudo does not have: give it the temp dir.
		need lint systemd-analyze || return 0
		# verify exits 0 for a bad value or an unknown key ("Failed to parse RestartSec=banana,
		# ignoring"), so any diagnostic that names the unit file fails the stage too.
		local t v rc=0; t=$(mktemp -d)
		sed 's#/usr/bin/freeseriesd#/usr/bin/true#' packaging/systemd/freeseriesd.service >"$t/freeseriesd.service"
		v=$(XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-$t} systemd-analyze --user verify "$t/freeseriesd.service" 2>&1) || rc=$?
		rm -rf "$t"
		[ -z "$v" ] || echo "$v"
		if ((rc)) || grep -q 'freeseriesd\.service' <<<"$v"; then
			echo "FAIL lint: systemd-analyze --user verify reported problems in the unit" >&2; exit 1
		fi
		ran_any=1
	fi
	((ran_any)) || skip lint "no packaging files yet"
}

stage_root() { need root cargo || return 0; cargo test --release --locked --lib; }

stage_daemon() {
	has_daemon || { skip daemon "linux/freeseriesd does not exist yet"; return 0; }
	need daemon cargo || return 0
	cargo test --release --locked -p freeseriesd
}

stage_clippy() {
	has_daemon || { skip clippy "linux/freeseriesd does not exist yet"; return 0; }
	need clippy cargo || return 0
	# --no-deps: the root crate (upstream code, plan 5.2) is not held to the daemon's lint bar
	cargo clippy --release --locked -p freeseriesd --all-targets --no-deps -- -D warnings
}

stage_sandbox() {
	[ -x tools/pw-sandbox/run.sh ] || { skip sandbox "tools/pw-sandbox/run.sh missing"; return 0; }
	need sandbox pipewire wireplumber dbus-run-session pw-dump jq || return 0
	# Smoke: the private instance starts and shows only its test nodes (never the host's devices).
	tools/pw-sandbox/run.sh sh -c 'pw-dump | jq -e "[.[]|select(.type==\"PipeWire:Interface:Node\")|.info.props.\"node.name\"] | index(\"test.speakers\") != null" >/dev/null'
	if has_daemon && compgen -G 'linux/freeseriesd/tests/sandbox_*.rs' >/dev/null; then
		need sandbox cargo || return 0
		# One test per sandbox: some tests kill the sandbox's PipeWire, one runs the daemon inside
		# the test process, and they share the daemon log (see the header of sandbox_daemon.rs).
		# Only sandbox_*.rs targets run here: other #[ignore] tests (hid, dbus) have their own stages.
		local f t n failed=() total=0 prof=${SANDBOX_PROFILE:-dist}
		for f in linux/freeseriesd/tests/sandbox_*.rs; do
			n=$(basename "$f" .rs)
			cargo test --profile "$prof" --locked -p freeseriesd --test "$n" --no-run
			while read -r t; do
				total=$((total + 1))
				echo "--- sandbox $n::$t"
				tools/pw-sandbox/run.sh cargo test --profile "$prof" --locked -p freeseriesd --test "$n" -- --ignored --exact "$t" || failed+=("$n::$t")
			done < <(cargo test --profile "$prof" --locked -p freeseriesd --test "$n" -- --ignored --list --format=terse 2>/dev/null | sed -n 's/: test$//p')
		done
		((total)) || { echo "FAIL sandbox: sandbox_*.rs lists no #[ignore] tests" >&2; exit 1; }
		if ((${#failed[@]})); then
			echo "FAIL sandbox: ${#failed[@]} of $total failed: ${failed[*]}" >&2; exit 1
		fi
		echo "sandbox: $total tests passed, one sandbox each"
	else
		echo "NOTE sandbox: no sandbox_*.rs tests yet, ran the smoke only"
	fi
}

stage_ui() {
	[ -f app/package-lock.json ] || { skip ui "app/package-lock.json missing"; return 0; }
	need ui node npm || return 0
	(cd app && npm ci --no-audit --no-fund && npm run check:linux && npm run build)
}

stage_client() { # the Linux thin client compiles (WebKitGTK headers needed)
	grep -q linux_client app/src-tauri/src/main.rs 2>/dev/null || { skip client "app/src-tauri has no linux_client yet"; return 0; }
	need client cargo || return 0
	[ -d app/dist ] || mkdir -p app/dist # tauri::generate_context! wants frontendDist to exist
	cargo check --release --locked --manifest-path app/src-tauri/Cargo.toml
}

stage_windows() { # plan 5.3: the Windows build keeps compiling (check only; it does not link)
	need windows cargo rustup || return 0
	rustup target add x86_64-pc-windows-gnu
	cargo check --release --locked --lib --target x86_64-pc-windows-gnu
	local base= b
	for b in origin/master master; do
		git rev-parse --verify -q "$b" >/dev/null 2>&1 && { base=$b; break; }
	done
	if [ -n "$base" ]; then
		# plan 5.3: these must stay byte-identical to master
		git diff --exit-code "$base" -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml
	else
		echo "NOTE windows: neither origin/master nor master exists, skipped the unchanged-files diff"
	fi
}

stage_pkg() {
	[ -f packaging/arch/PKGBUILD ] || { skip pkg "packaging/arch/PKGBUILD missing"; return 0; }
	need pkg makepkg namcap || return 0
	local want have
	want=$(cargo_version); have=$(sed -n 's/^pkgver=//p' packaging/arch/PKGBUILD)
	[ "$want" = "$have" ] || { echo "FAIL pkg: PKGBUILD pkgver=$have but Cargo.toml version=$want" >&2; exit 1; }
	[ "$(id -u)" -ne 0 ] || { echo "FAIL pkg: makepkg refuses to run as root" >&2; exit 1; }

	local pkgdest=$out/pkg
	rm -rf "$pkgdest" "$out/build"; mkdir -p "$pkgdest" "$out/build"
	# shellcheck disable=SC2086
	(cd packaging/arch && BUILDDIR=$out/build PKGDEST=$pkgdest makepkg -fC --noconfirm ${MAKEPKG_FLAGS:-})

	local nm=0 f
	echo "--- namcap PKGBUILD"; namcap -i packaging/arch/PKGBUILD | tee "$out/namcap.log" || true
	for f in "$pkgdest"/*.pkg.tar.*; do
		echo "--- namcap $(basename "$f")"; namcap -i "$f" | tee -a "$out/namcap.log" || true
	done
	# namcap prints "name E: message" for a package and "PKGBUILD (name) E: message" for the
	# PKGBUILD (note the space), "W:" for warnings: errors fail the stage.
	if grep -E '^[^:]+ E: ' "$out/namcap.log"; then nm=1; fi
	((nm == 0)) || { echo "FAIL pkg: namcap reported errors" >&2; exit 1; }

	# Plan 16 file list; nothing may ship an enabled unit (no *.wants entries).
	local listing; listing=$(for f in "$pkgdest"/*.pkg.tar.*; do pacman -Qlp "$f" | awk '{print $2}'; done)
	for f in usr/bin/freeseriesd usr/bin/freeseries usr/lib/systemd/user/freeseriesd.service \
		usr/lib/udev/rules.d/70-freeseries.rules usr/share/applications/dev.freeseries.app.desktop \
		usr/share/icons/hicolor/scalable/apps/dev.freeseries.app.svg; do
		grep -qx "/$f" <<<"$listing" || { echo "FAIL pkg: package lacks /$f" >&2; exit 1; }
	done
	if grep -E '\.wants/' <<<"$listing"; then echo "FAIL pkg: package enables a unit" >&2; exit 1; fi

	(cd "$pkgdest" && sha256sum -- *.pkg.tar.* | tee SHA256SUMS)
}

for s in "${stages[@]}"; do
	declare -F "stage_$s" >/dev/null || { echo "unknown stage '$s' (have: ${all_stages[*]})" >&2; exit 2; }
done
for s in "${all_stages[@]}"; do
	[[ " ${stages[*]} " == *" $s "* ]] || continue
	echo "=== $s ($(date +%T))"
	before=${#skipped[@]}
	"stage_$s"
	((${#skipped[@]} > before)) || ran+=("$s")
done
echo "=== done: ran ${ran[*]}; skipped ${skipped[*]:-none}"
