#!/usr/bin/env bash
# Linux CI, one script for the workflow and for a local run (docs/linux-port.md sections 16 and 17).
#
#   tools/ci-linux.sh              every stage
#   tools/ci-linux.sh pkg windows  only the named stages, in the order of the list below
#
# Stages: lint root daemon clippy sandbox desktop ui slint client windows winapp pkg
# Every selected stage runs, whatever an earlier one did; the script prints a summary and exits non-zero when any
# stage failed.
# A stage whose inputs do not exist yet (no daemon crate, no sandbox tests, no PKGBUILD) prints
# "SKIP <stage>: <why>" and succeeds, so the script can land early and grow with the work packages.
# A missing tool is a failure, unless CI_SKIP_MISSING_TOOLS=1 (local runs on a partial machine).
# CI_REQUIRE_ALL=1 (the workflow sets it) turns every SKIP into a FAIL, and is handed to the tests, where a
# skipped test (no curl, no SOFA file, no headless KWin) fails too.
#
# Environment:
#   CI_OUT          output directory (default: <repo>/target/ci): package build dir, packages, SHA256SUMS
#   MAKEPKG_FLAGS   extra makepkg flags, for example -s to install makedepends locally
#   FSD_KWIN        socket of a private headless KWin for the two idle tests of the desktop stage (the path must
#                   contain /run/kwin. and end in /wayland-fsd); without it the stage starts one itself when
#                   kwin_wayland is installed
#   SANDBOX_PROFILE cargo profile of the sandbox and desktop stages (default dist, the profile the package ships: the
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

all_stages=(lint root daemon clippy sandbox desktop ui slint client windows winapp pkg)
stages=("$@")
((${#stages[@]})) || stages=("${all_stages[@]}")

# Each stage runs in a subshell (so that one failing stage does not stop the rest): what it has to report
# back goes through files under $out.
skipfile=$out/skipped.list; : >"$skipfile"
require_all() { [ "${CI_REQUIRE_ALL:-0}" = 1 ]; }
if require_all; then export CI_REQUIRE_ALL FS_REQUIRE_SOFA=1; fi
skip() {
	if require_all; then echo "FAIL $1: $2 (CI_REQUIRE_ALL=1: a skip is a failure)" >&2; exit 1; fi
	echo "SKIP $1: $2"; echo "$1" >>"$skipfile"
}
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
	if has_daemon; then
		need lint cargo && cargo fmt -p freeseriesd --check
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

# run_ignored <stage> <test target>...: every #[ignore] test of the targets, ONE test per sandbox (some tests kill
# the sandbox's PipeWire, one runs the daemon inside the test process, they share the daemon log and the bus
# names). Tests named in $run_ignored_skip (an extended regexp) are run by the caller with their own setup, and
# `helper_*` are the helper processes some tests start from their own binary (not tests). Failures are collected.
run_ignored() {
	local stage=$1 n t failed=() total=0 before prof=${SANDBOX_PROFILE:-dist}; shift
	need "$stage" cargo || return 0
	for n in "$@"; do
		# (a function called from a `||` list runs without set -e: a target that does not build must fail here)
		cargo test --profile "$prof" --locked -p freeseriesd --test "$n" --no-run || { echo "FAIL $stage: $n does not build" >&2; return 1; }
		before=$total
		while read -r t; do
			[[ $t == helper_* ]] && continue
			[ -n "${run_ignored_skip:-}" ] && [[ $t =~ ^($run_ignored_skip)$ ]] && continue
			total=$((total + 1))
			echo "--- $stage $n::$t"
			tools/pw-sandbox/run.sh cargo test --profile "$prof" --locked -p freeseriesd --test "$n" -- --ignored --exact "$t" || failed+=("$n::$t")
		done < <(cargo test --profile "$prof" --locked -p freeseriesd --test "$n" -- --ignored --list --format=terse 2>/dev/null | sed -n 's/: test$//p')
		((total > before)) || { echo "FAIL $stage: test target $n lists no #[ignore] tests" >&2; return 1; }
	done
	((total)) || { echo "FAIL $stage: $* list no #[ignore] tests" >&2; return 1; }
	if ((${#failed[@]})); then
		echo "FAIL $stage: ${#failed[@]} of $total failed: ${failed[*]}" >&2; return 1
	fi
	echo "$stage: $total tests passed, one sandbox each"
}

stage_sandbox() {
	[ -x tools/pw-sandbox/run.sh ] || { skip sandbox "tools/pw-sandbox/run.sh missing"; return 0; }
	need sandbox pipewire wireplumber dbus-run-session pw-dump jq || return 0
	# Smoke: the private instance starts and shows only its test nodes (never the host's devices).
	tools/pw-sandbox/run.sh sh -c 'pw-dump | jq -e "[.[]|select(.type==\"PipeWire:Interface:Node\")|.info.props.\"node.name\"] | index(\"test.speakers\") != null" >/dev/null'
	if has_daemon && compgen -G 'linux/freeseriesd/tests/sandbox_*.rs' >/dev/null; then
		need sandbox cargo || return 0
		local prof=${SANDBOX_PROFILE:-dist} f t rc=0 targets=()
		for f in linux/freeseriesd/tests/sandbox_*.rs; do targets+=("$(basename "$f" .rs)"); done
		# Three tests need something the generic loop does not give them: they run below.
		local soak=soak_eq_edits_without_rt_allocation_or_xruns
		local pulse=(pulse_apps_with_one_process_id_stay_separate a_flatpak_pulse_app_has_the_portal_app_id_as_its_icon_key)
		# Only sandbox_*.rs targets run here: other #[ignore] tests (hid, dbus) have their own stages.
		run_ignored_skip="$soak|${pulse[0]}|${pulse[1]}" run_ignored sandbox "${targets[@]}" || rc=1
		# The soak: the allocation guard is a feature of the test build, FS_SOAK_SECS its length (run.sh starts
		# from `env -i`, so the variable goes in through env).
		echo "--- sandbox sandbox_engine::$soak (rt-alloc-guard, 60 s)"
		tools/pw-sandbox/run.sh env FS_SOAK_SECS=60 cargo test --profile "$prof" --locked -p freeseriesd \
			--features rt-alloc-guard --test sandbox_engine -- --ignored --exact "$soak" || { echo "FAIL sandbox: $soak" >&2; rc=1; }
		# The pulse tests need pipewire-pulse in the sandbox: run.sh starts it from the exported SANDBOX_PULSE.
		for t in "${pulse[@]}"; do
			echo "--- sandbox sandbox_routing::$t (SANDBOX_PULSE=1)"
			SANDBOX_PULSE=1 tools/pw-sandbox/run.sh cargo test --profile "$prof" --locked -p freeseriesd --test sandbox_routing -- --ignored --exact "$t" || { echo "FAIL sandbox: $t" >&2; rc=1; }
		done
		((rc == 0)) || exit 1
	else
		echo "NOTE sandbox: no sandbox_*.rs tests yet, ran the smoke only"
	fi
}

# A headless KWin with the virtual backend, in a fully private environment (own runtime dir, a private bus with
# no service directory): nothing reaches the user's screen, session bus or PipeWire. Sets FSD_KWIN, and
# kwin_pid for the caller to kill.
start_private_kwin() {
	local t; mkdir -p "$out/run"; t=$(mktemp -d "$out/run/kwin.XXXXXX")
	mkdir -p "$t/rt" "$t/cfg" "$t/state" "$t/data" "$t/cache" "$t/home"; chmod 700 "$t/rt"
	cat >"$t/bus.conf" <<EOF
<busconfig><type>session</type><keep_umask/><listen>unix:dir=$t</listen><auth>EXTERNAL</auth>
<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
EOF
	# Own session and process group: kwin_wayland has file capabilities, so /proc/<pid>/environ is unreadable and
	# the runtime-dir match used for the sandbox cannot find it; the group can be signalled whole instead.
	setsid env -i PATH=/usr/bin:/bin HOME="$t/home" XDG_RUNTIME_DIR="$t/rt" XDG_CONFIG_HOME="$t/cfg" XDG_STATE_HOME="$t/state" \
		XDG_DATA_HOME="$t/data" XDG_CACHE_HOME="$t/cache" QT_QPA_PLATFORM=offscreen \
		dbus-run-session --config-file="$t/bus.conf" -- kwin_wayland --virtual --no-lockscreen --no-global-shortcuts \
		--no-kactivities --socket wayland-fsd --width 640 --height 480 >"$t/kwin.log" 2>&1 &
	kwin_pid=$! kwin_dir=$t
	local i; for i in $(seq 100); do [ -S "$t/rt/wayland-fsd" ] && break; sleep 0.1; done
	[ -S "$t/rt/wayland-fsd" ] || { echo "FAIL desktop: the private headless KWin did not start"; tail -n 20 "$t/kwin.log"; return 1; }
	export FSD_KWIN="$t/rt/wayland-fsd"
}
stop_private_kwin() { # kills what start_private_kwin started: its whole process group (bus, KWin)
	[ -n "${kwin_dir:-}" ] || return 0
	kill -TERM -- "-$kwin_pid" 2>/dev/null || true
	local i; for i in $(seq 20); do kill -0 -- "-$kwin_pid" 2>/dev/null || break; sleep 0.1; done
	kill -KILL -- "-$kwin_pid" 2>/dev/null || true
	rm -rf "$kwin_dir"; kwin_dir=
}

stage_desktop() { # the D-Bus desktop side: tray, portal, systemd, activation (24 #[ignore] tests, one sandbox each)
	[ -x tools/pw-sandbox/run.sh ] || { skip desktop "tools/pw-sandbox/run.sh missing"; return 0; }
	has_daemon && [ -f linux/freeseriesd/tests/dbus_desktop.rs ] || { skip desktop "no dbus tests yet"; return 0; }
	need desktop pipewire wireplumber dbus-run-session pw-dump jq || return 0
	local kwin_pid= kwin_dir= rc=0
	if [ -z "${FSD_KWIN:-}" ]; then
		if command -v kwin_wayland >/dev/null; then
			trap stop_private_kwin EXIT
			start_private_kwin || exit 1
		else
			echo "NOTE desktop: no FSD_KWIN and no kwin_wayland: the two idle tests with kwin in their name will fail" >&2
		fi
	fi
	run_ignored desktop dbus_asm dbus_desktop dbus_stage2 portal || rc=1
	stop_private_kwin; trap - EXIT
	exit $rc
}

stage_ui() {
	[ -f app/package-lock.json ] || { skip ui "app/package-lock.json missing"; return 0; }
	need ui node npm || return 0
	(cd app && npm ci --no-audit --no-fund && npm run check:linux && npm run build)
}

stage_slint() { # the native window (the default one): unit tests, build, headless smoke test, open-window budget
	[ -f linux/freeseries-ui/Cargo.toml ] || { skip slint "linux/freeseries-ui missing"; return 0; }
	need slint cargo kwin_wayland busctl || return 0
	local t=${SLINT_TARGET:-$root/target/slint}
	(cd linux/freeseries-ui && CARGO_TARGET_DIR=$t cargo test --locked)
	# build = the dist window and the dist daemon (in $t, $t-d)
	CARGO_TARGET_DIR=$t tools/linux/slint-sandbox.sh build-dist
	export CARGO_TARGET_DIR=$t
	tools/linux/slint-sandbox.sh smoke
	# The budget gate: RSS, PSS, Private_Dirty, threads, idle CPU and wakeups of the OPEN window stay under the limits
	# of docs/linux-measurements.md ("Slint window"); a regression fails here.
	tools/linux/slint-sandbox.sh budget-assert 20 mixer
	tools/linux/slint-sandbox.sh budget-assert 20 eq
	POPULATE=0 tools/linux/slint-sandbox.sh budget-assert 20 eq   # empty first-run state: no graph, no stream
	tools/linux/slint-sandbox.sh selftest
}

stage_client() { # the optional WebKit client compiles (WebKitGTK headers needed)
	grep -q linux_client app/src-tauri/src/main.rs 2>/dev/null || { skip client "app/src-tauri has no linux_client yet"; return 0; }
	need client cargo || return 0
	[ -d app/dist ] || mkdir -p app/dist # tauri::generate_context! wants frontendDist to exist
	cargo check --release --locked --manifest-path app/src-tauri/Cargo.toml
}

stage_windows() { # plan 5.3: the Windows build keeps compiling (check only; it does not link)
	need windows cargo rustup || return 0
	rustup target add x86_64-pc-windows-gnu
	cargo check --release --locked --lib --target x86_64-pc-windows-gnu
	local base= b mb
	for b in origin/master master; do
		git rev-parse --verify -q "$b" >/dev/null 2>&1 && { base=$b; break; }
	done
	if [ -n "$base" ]; then
		# plan 5.3: these must stay byte-identical to master. Against the fork point, not the tip: upstream
		# commits that master gained since are not this branch's changes.
		mb=$(git merge-base HEAD "$base") || { echo "FAIL windows: no merge base of HEAD and $base (shallow clone?)" >&2; exit 1; }
		git diff --exit-code "$mb" -- examples/ app/src-tauri/tauri.conf.json .github/workflows/build.yml
	else
		skip windows "neither origin/master nor master exists: the unchanged-files diff was not run"
	fi
}

stage_winapp() { # the Windows shell (app/src-tauri) compiles for Windows: check only, no mingw needed
	[ -f app/src-tauri/Cargo.toml ] || { skip winapp "app/src-tauri missing"; return 0; }
	need winapp cargo rustup clang llvm-rc || return 0
	rustup target add x86_64-pc-windows-gnu
	[ -d app/dist ] || mkdir -p app/dist # tauri::generate_context! wants frontendDist to exist
	# tauri-build 2.6 guesses the target dir as OUT_DIR/../../.. (the old build/<pkg>-<hash>/out layout): cargo's
	# build/<pkg>/<hash>/out lands one level off, so build/build must point at build (docs/linux-port-status.md, wave 1).
	local t=$root/target/winapp
	mkdir -p "$t/x86_64-pc-windows-gnu/debug/build"
	ln -sfn . "$t/x86_64-pc-windows-gnu/debug/build/build"
	CARGO_TARGET_DIR=$t CC_x86_64_pc_windows_gnu=clang RC_x86_64_pc_windows_gnu=llvm-rc \
		cargo check --locked --manifest-path app/src-tauri/Cargo.toml --target x86_64-pc-windows-gnu --all-targets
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
ran=() failed=()
for s in "${all_stages[@]}"; do
	[[ " ${stages[*]} " == *" $s "* ]] || continue
	echo "=== $s ($(date +%T))"
	before=$(wc -l <"$skipfile")
	rc=0
	set +e; ( set -e; "stage_$s" ); rc=$?; set -e # (a subshell tested with || would ignore set -e)
	if ((rc)); then echo "=== FAILED $s (exit $rc)" >&2; failed+=("$s")
	elif (($(wc -l <"$skipfile") > before)); then :
	else ran+=("$s"); fi
done
echo "=== done: ran ${ran[*]:-none}; skipped $(tr '\n' ' ' <"$skipfile" | sed 's/ $//' | grep . || echo none)"
if ((${#failed[@]})); then echo "=== FAILED stages: ${failed[*]}" >&2; exit 1; fi
