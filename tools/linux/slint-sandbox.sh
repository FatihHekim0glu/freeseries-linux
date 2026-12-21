#!/usr/bin/env bash
# Runs the daemon and the native Slint window (linux/freeseries-ui) under a headless compositor, inside the
# PipeWire sandbox, with a fully private environment: private XDG_RUNTIME_DIR, private D-Bus, private PipeWire
# (tools/pw-sandbox/run.sh), a private kwin_wayland --virtual. WAYLAND_DISPLAY/DISPLAY never point at the user's
# session and nothing can appear on the user's screen. Every process started here is killed on exit.
#
#   tools/linux/slint-sandbox.sh build                       build the dist binary, the screenshot binary and the daemon
#   tools/linux/slint-sandbox.sh shot <page> <out.png> [ms]  screenshot of one page (mixer|eq|devices|setup|ear|mic|
#                                                            headset|settings|log), taken `ms` (2500) after start
#   tools/linux/slint-sandbox.sh smoke                       window starts, connects, shows daemon state, closes,
#                                                            nothing is left (exit 0 = all PASS)
#   tools/linux/slint-sandbox.sh budget [secs] [page]        RSS/PSS/Private_Dirty/threads/CPU/startup (slint-budget.sh)
#   tools/linux/slint-sandbox.sh budget-assert [secs] [page]  the same, then FAIL when the open window is over its limits
#                                                            (RSS_KB, PSS_KB, PD_KB, THREADS, CPU_MILLI [1/1000 %], CSW_PER_S [x100], START_MS)
#   tools/linux/slint-sandbox.sh launch                      the daemon starts the window (ctl open_ui, as the tray does) from FREESERIES_UI
#                                                            (default: the dist window), a second open raises it, closing it leaves no UI process
#   tools/linux/slint-sandbox.sh run <cmd...>                run <cmd> with the daemon + compositor up (env: UI, UI_SHOT)
#
# Env: CARGO_TARGET_DIR (default <repo>/linux/freeseries-ui/target-ui), FREESERIESD (daemon binary),
#      FREESERIES_UI_BIN (dist UI), FREESERIES_UI_SHOT_BIN (UI built with --features shot), SANDBOX_TMP (scratch,
#      default ~/.cache/freeseries-wt/tmp; never /tmp, which is RAM).
set -u
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
ui_dir=$repo/linux/freeseries-ui
T=${CARGO_TARGET_DIR:-$repo/target}
export TMPDIR=${SANDBOX_TMP:-$HOME/.cache/freeseries-wt/tmp}; mkdir -p "$TMPDIR"
UI=${FREESERIES_UI_BIN:-$T/dist/freeseries-ui}
UI_SHOT=${FREESERIES_UI_SHOT_BIN:-${T}-shot/debug/freeseries-ui}
D=${FREESERIESD:-${T}-d/dist/freeseriesd}

if [ "${1:-}" = build ] || [ "${1:-}" = build-dist ]; then   # build-dist: only the dist window and daemon (smoke, budget-assert), no screenshot rig
  . ~/.cargo/env
  (cd "$ui_dir" && CARGO_TARGET_DIR=$T cargo build --profile dist) || exit 1
  [ "$1" = build-dist ] || \
  (cd "$ui_dir" && CARGO_TARGET_DIR=${T}-shot cargo build --features shot) || exit 1
  (cd "$repo" && CARGO_TARGET_DIR=${T}-d cargo build --profile dist -p freeseriesd) || exit 1
  exit 0
fi

if [ "${1:-}" != --inner ]; then
  [ $# -ge 1 ] || { sed -n '2,20p' "${BASH_SOURCE[0]}"; exit 2; }
  exec "$repo/tools/pw-sandbox/run.sh" "${BASH_SOURCE[0]}" --inner "$@"
fi
shift
mode=${1:-}; shift || true

# ---- inside the PipeWire sandbox (private runtime dir, private session bus) ----
case "$XDG_RUNTIME_DIR" in /run/user/*) echo "refusing: live XDG_RUNTIME_DIR" >&2; exit 1;; esac
unset WAYLAND_DISPLAY DISPLAY
export FREESERIES_START_CMD=/bin/true
W=$SANDBOX_DIR; pids=(); fail=0
for b in "$D" "$UI" ; do [ -x "$b" ] || { echo "missing binary $b (run: $0 build)" >&2; exit 1; }; done
check() { if [ "$2" = "$3" ]; then echo "PASS $1"; else echo "FAIL $1 (got $2, want $3)"; fail=1; fi; }
cleanup() { for ((i=${#pids[@]}-1; i>=0; i--)); do kill "${pids[i]}" 2>/dev/null; done; wait 2>/dev/null; }
trap cleanup EXIT
now_ms() { date +%H:%M:%S.%N | awk -F'[:.]' '{print ($1*3600+$2*60+$3)*1000+int($4/1000000)}'; }  # ms since midnight (WAYLAND_DEBUG stamps are wall clock)

"$D" >"$W/daemon.log" 2>&1 & dpid=$!; pids+=("$dpid")
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] || { echo "daemon did not start"; tail "$W/daemon.log"; exit 1; }
kwin_wayland --virtual --socket fsw-ui --no-lockscreen --width 1280 --height 800 >"$W/kwin.log" 2>&1 & kpid=$!; pids+=("$kpid")
for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/fsw-ui" ] && break; sleep 0.1; done
[ -S "$XDG_RUNTIME_DIR/fsw-ui" ] || { echo "kwin did not start"; tail "$W/kwin.log"; exit 1; }
export WAYLAND_DISPLAY=fsw-ui

kscript() { # JS body -> run in KWin
  printf '%s\n' "$1" >"$W/k.js"
  local id; id=$(busctl --user call org.kde.KWin /Scripting org.kde.kwin.Scripting loadScript ss "$W/k.js" "k$RANDOM" | awk '{print $2}')
  busctl --user call org.kde.KWin /Scripting/Script$id org.kde.kwin.Script run >/dev/null 2>&1 || busctl --user call org.kde.KWin /$id org.kde.kwin.Script run >/dev/null 2>&1
  sleep 0.5
}
vis() { # how many "FreeSeries" windows KWin shows
  : >"$W/mon.txt"; busctl --user monitor >"$W/mon.txt" 2>&1 & local m=$!; sleep 0.3
  kscript 'var n = 0; workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") n++; }); callDBus("fs.probe", "/p", "fs.probe", "count", "N" + n);'
  kill $m 2>/dev/null; wait $m 2>/dev/null; grep -o 'N[0-9]' "$W/mon.txt" | tail -1
}
smaps() { awk -v k="$2" '$1==k":" {print $2}' /proc/$1/smaps_rollup; }
status_kb() { awk -v k="$2" '$1==k":" {print $2}' /proc/$1/status; }
leftovers() { # processes of this sandbox still alive (by environment), excluding ourselves
  local n=0 p
  for p in $(pgrep -u "$(id -u)" -x 'freeseries-ui|kwin_wayland|freeseriesd'); do
    { tr "\0" "\n" <"/proc/$p/environ"; } 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" && n=$((n+1))
  done; echo $n
}

case "$mode" in
shot)
  page=${1:-mixer}; out=${2:-$PWD/shot.png}; ms=${3:-2500}
  FREESERIES_UI_SHOT=$out FREESERIES_UI_SHOT_MS=$ms "$UI_SHOT" --page "$page" 2>"$W/ui.log"; rc=$?
  cat "$W/ui.log" | grep -v "^$" | head -5
  [ -s "$out" ] && echo "wrote $out" || { echo "no screenshot (rc=$rc)"; exit 1; } ;;
run)
  export UI UI_SHOT D W; "$@" ;;
smoke)
  FREESERIES_UI_TRACE=1 "$UI" >"$W/ui.log" 2>&1 & ui=$!; pids+=("$ui")
  for _ in $(seq 20); do [ "$(vis)" = N1 ] && break; sleep 1; done
  check "window visible in the compositor" "$(vis)" N1
  check "process alive" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
  sleep 1
  check "shows the daemon's state (status line traced)" "$(grep -c '^trace: status ' "$W/ui.log" | awk '{print ($1>0)?"yes":"no"}')" yes
  check "connected as THE ui (a second launch exits 0 at once)" "$(timeout 5 "$UI" >/dev/null 2>&1; echo $?)" 0
  check "first window survives the second launch" "$([ -d /proc/$ui ] && echo yes || echo no)" yes
  kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
  for _ in $(seq 30); do [ -d /proc/$ui ] || break; sleep 0.1; done
  check "closing the window exits the process" "$([ -d /proc/$ui ] && echo alive || echo gone)" gone
  check "no window left" "$(vis)" N0
  kill "$dpid" "$kpid" 2>/dev/null
  for _ in $(seq 50); do [ "$(leftovers)" = 0 ] && break; sleep 0.1; done
  check "nothing of the sandbox survives (freeseries-ui, kwin, daemon)" "$(leftovers)" 0
  exit $fail ;;
budget)
  secs=${1:-30}; page=${2:-mixer}; ticks=$(getconf CLK_TCK)
  t0=$(now_ms)
  WAYLAND_DEBUG=1 "$UI" --page "$page" >"$W/ui.log" 2>"$W/wl.log" & ui=$!; pids+=("$ui")
  for _ in $(seq 100); do grep -q 'wl_surface#[0-9]*.commit' "$W/wl.log" 2>/dev/null && break; sleep 0.02; done
  first=$(grep -m1 'wl_surface#[0-9]*.commit' "$W/wl.log" | sed -E 's/^\[([0-9]+):([0-9]+):([0-9]+)\.([0-9]{3}).*/\1 \2 \3 \4/' | awk '{print ($1*3600+$2*60+$3)*1000+$4}')
  [ -n "$first" ] && echo "startup to first committed frame: $((first - t0)) ms (process start to first wl_surface.commit, WAYLAND_DEBUG)"
  sleep 3
  : >"$W/wl.log"  # the debug log is only for the start-up time; stop it growing while idle
  echo "binary: $(stat -c %s "$UI") bytes ($UI)"
  echo "threads: $(ls /proc/$ui/task | wc -l)"
  echo "VmRSS: $(status_kb $ui VmRSS) kB  RssAnon: $(status_kb $ui RssAnon) kB  RssFile: $(status_kb $ui RssFile) kB  RssShmem: $(status_kb $ui RssShmem) kB"
  echo "PSS: $(smaps $ui Pss) kB  Private_Dirty: $(smaps $ui Private_Dirty) kB  Private_Clean: $(smaps $ui Private_Clean) kB"
  c0=$(awk '{print $14+$15}' /proc/$ui/stat); v0=$(cat /proc/$ui/task/*/status | awk '/^(non)?voluntary_ctxt_switches/ {s+=$2} END{print s}')
  sleep "$secs"
  c1=$(awk '{print $14+$15}' /proc/$ui/stat); v1=$(cat /proc/$ui/task/*/status | awk '/^(non)?voluntary_ctxt_switches/ {s+=$2} END{print s}')
  echo "CPU over ${secs} s idle: $(awk -v a=$c0 -v b=$c1 -v t=$ticks -v s=$secs 'BEGIN{printf "%.3f", (b-a)/t/s*100}') %  ($((c1 - c0)) ticks)"
  echo "context switches over ${secs} s idle: $((v1 - v0)) ($(awk -v a=$v0 -v b=$v1 -v s=$secs 'BEGIN{printf "%.2f", (b-a)/s}')/s)"
  echo "VmRSS after: $(status_kb $ui VmRSS) kB" ;;
launch)
  # a daemon that sees the compositor (the tray click runs inside the daemon), restarted with WAYLAND_DISPLAY
  kill "$dpid" 2>/dev/null; wait "$dpid" 2>/dev/null
  FREESERIES_UI=$UI "$D" >"$W/daemon.log" 2>&1 & dpid=$!; pids+=("$dpid")
  for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/freeseries/daemon.sock" ] && break; sleep 0.1; done
  uis() { pgrep -u "$(id -u)" -x freeseries-ui | while read -r p; do { tr "\0" "\n" <"/proc/$p/environ"; } 2>/dev/null | grep -qx "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" && echo "$p"; done | wc -l; }
  # (the sandbox has no StatusNotifierWatcher, so the daemon opens the window at start, plan 11.3: close that one first)
  for _ in $(seq 120); do [ "$(uis)" = 1 ] && break; sleep 0.5; done
  check "no tray host: the daemon opens the window at start" "$(uis)" 1
  for _ in $(seq 60); do [ "$(vis)" = N1 ] && break; sleep 1; done
  kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
  for _ in $(seq 40); do [ "$(uis)" = 0 ] && break; sleep 0.25; done
  check "closing it leaves no UI process" "$(uis)" 0
  "$D" ctl open_ui '{}' >"$W/ctl.log" 2>&1
  for _ in $(seq 120); do [ "$(vis)" = N1 ] && break; sleep 1; done
  check "ctl open_ui (the tray's Open) starts the window" "$(vis)" N1
  check "exactly one window process" "$(uis)" 1
  "$D" ctl open_ui '{"page":"ear"}' >>"$W/ctl.log" 2>&1; sleep 3
  check "a second open raises the same window, no second process" "$(uis)" 1
  kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
  for _ in $(seq 40); do [ "$(uis)" = 0 ] && break; sleep 0.25; done
  check "closing the window leaves no UI process" "$(uis)" 0
  check "the daemon is still running with the window closed" "$([ -d /proc/$dpid ] && echo yes || echo no)" yes
  "$D" ctl open_ui '{}' >>"$W/ctl.log" 2>&1
  for _ in $(seq 120); do [ "$(uis)" = 1 ] && break; sleep 0.5; done
  check "it opens again after a close" "$(uis)" 1
  exit $fail ;;
selftest)
  "$UI" --selftest >"$W/st.log" 2>&1; check "--selftest with a daemon exits 0" "$?" 0
  check "--selftest opens no window" "$(vis)" N0
  FREESERIES_SOCK=$W/none.sock "$UI" --selftest >"$W/st.log" 2>&1; check "--selftest without a daemon exits 1" "$?" 1
  env -u XDG_RUNTIME_DIR -u FREESERIES_SOCK FREESERIES_START_CMD=/bin/true "$UI" >"$W/st.log" 2>&1; check "no XDG_RUNTIME_DIR: exit 1" "$?" 1
  check "... with one clear line" "$(grep -c XDG_RUNTIME_DIR "$W/st.log")" 1
  "$UI" --bogus >"$W/st.log" 2>&1; check "unknown flag exits 2, no window" "$?" 2
  exit $fail ;;
budget-assert)
  secs=${1:-20}; page=${2:-mixer}; ticks=$(getconf CLK_TCK)
  # Limits: a little above the measured open window (docs/linux-measurements.md, "Slint window"), dist build.
  # POPULATE=1 (default, devices installed, output added, engine running): mixer RSS 22.7 MB, 6.8 wakeups/s (500 ms level poll);
  #   EQ RSS 30.8 MB (RssAnon 4.3 MB with the graph layers), PSS 24.6 MB, Private_Dirty 14.7 MB, 0.30 % CPU, 20 wakeups/s (analyser poll).
  # POPULATE=0 (first run, no output, engine stopped): RSS 21.5-24.9 MB, 0 wakeups on mixer and settings, EQ no graph and no stream.
  if [ "${POPULATE:-1}" = 1 ]; then
    lim_rss=${RSS_KB:-36000}; lim_pss=${PSS_KB:-29000}; lim_pd=${PD_KB:-17500}
    case $page in
      eq|mic) lim_cpu=${CPU_MILLI:-600}; lim_csw=${CSW_PER_S_X100:-3000} ;;
      mixer) lim_cpu=${CPU_MILLI:-100}; lim_csw=${CSW_PER_S_X100:-1200} ;;
      *) lim_cpu=${CPU_MILLI:-120}; lim_csw=${CSW_PER_S_X100:-2000} ;;
    esac
  else
    lim_rss=${RSS_KB:-28000}; lim_pss=${PSS_KB:-21500}; lim_pd=${PD_KB:-11500}
    case $page in
      ear|mic|devices) lim_cpu=${CPU_MILLI:-120}; lim_csw=${CSW_PER_S_X100:-2000} ;;
      *) lim_cpu=${CPU_MILLI:-30}; lim_csw=${CSW_PER_S_X100:-100} ;;   # mixer, settings, eq (no graph, no stream)
    esac
  fi
  lim_thr=${THREADS:-6}
  # What a user has most of the time: the FreeSeries devices installed, a real (fake) output chosen, the engine running.
  # POPULATE=0 measures the empty first-run state instead (no output, engine stopped, EQ shows its empty state).
  if [ "${POPULATE:-1}" = 1 ]; then
    "$D" ctl install_device '{}' >"$W/populate.log" 2>&1
    "$D" ctl output_add '{"id":"pw:test.speakers"}' >>"$W/populate.log" 2>&1
    "$D" ctl settings_patch '{"patch":{"running":true}}' >>"$W/populate.log" 2>&1
    for _ in $(seq 50); do "$D" ctl state_get '{}' 2>/dev/null | grep -q '"running": *true' && break; sleep 0.2; done
    "$D" ctl state_get '{}' 2>/dev/null | grep -q '"running": *true' && echo "populated: devices installed, test.speakers added, engine running" || { echo "FAIL could not populate the sandbox"; cat "$W/populate.log"; fail=1; }
  fi
  "$UI" --page "$page" >"$W/ui.log" 2>&1 & ui=$!; pids+=("$ui")
  # up and settled: the window is mapped and drawn (RSS above 10 MB) and stops growing (a slow machine takes a while)
  prev=0
  for _ in $(seq 120); do
    cur=$(status_kb $ui VmRSS); cur=${cur:-0}
    [ "$cur" -gt 10000 ] && [ $((cur - prev)) -lt 200 ] && [ $((prev - cur)) -lt 200 ] && break
    prev=$cur; sleep 1
  done
  check "window visible in the compositor" "$(vis)" N1
  sleep 2
  # memory: the larger of a reading now and one after the idle window (a host short of memory swaps an idle window out,
  # which only ever lowers a reading)
  rss0=$(status_kb $ui VmRSS); pss0=$(smaps $ui Pss); pd0=$(smaps $ui Private_Dirty)
  c0=$(awk '{print $14+$15}' /proc/$ui/stat); v0=$(cat /proc/$ui/task/*/status | awk '/^(non)?voluntary_ctxt_switches/ {s+=$2} END{print s}')
  sleep "$secs"
  c1=$(awk '{print $14+$15}' /proc/$ui/stat); v1=$(cat /proc/$ui/task/*/status | awk '/^(non)?voluntary_ctxt_switches/ {s+=$2} END{print s}')
  rss=$(status_kb $ui VmRSS); pss=$(smaps $ui Pss); pd=$(smaps $ui Private_Dirty); thr=$(ls /proc/$ui/task | wc -l)
  [ "$rss0" -gt "$rss" ] && rss=$rss0; [ "$pss0" -gt "$pss" ] && pss=$pss0; [ "$pd0" -gt "$pd" ] && pd=$pd0
  cpu=$(awk -v a=$c0 -v b=$c1 -v t=$ticks -v s=$secs 'BEGIN{printf "%d", (b-a)/t/s*100000}')
  csw=$(awk -v a=$v0 -v b=$v1 -v s=$secs 'BEGIN{printf "%d", (b-a)/s*100}')
  tail -5 "$W/ui.log"; echo "open window ($page, ${secs} s idle): VmSwap $(status_kb $ui VmSwap) kB, RssAnon $(status_kb $ui RssAnon) kB, RSS $rss kB, PSS $pss kB, Private_Dirty $pd kB, threads $thr, CPU $cpu/1000 %, context switches $csw/100 per s"
  # A host short of memory swaps an idle window out: the readings are then too LOW (never too high), so a pass proves nothing.
  [ "$(status_kb $ui VmSwap)" -gt 0 ] 2>/dev/null && echo "NOTE the window was partly swapped out (VmSwap > 0): memory readings are low, run again on a quiet host"
  le() { if [ "$2" -le "$3" ]; then echo "PASS $1 $2 <= $3"; else echo "FAIL $1 $2 > $3"; fail=1; fi; }
  le "RSS kB" "$rss" "$lim_rss"; le "PSS kB" "$pss" "$lim_pss"; le "Private_Dirty kB" "$pd" "$lim_pd"
  le "threads" "$thr" "$lim_thr"; le "CPU (1/1000 %)" "$cpu" "$lim_cpu"; le "context switches (x100 per s)" "$csw" "$lim_csw"
  kscript 'workspace.windowList().forEach(function(w){ if (w.caption == "FreeSeries") w.closeWindow(); });'
  for _ in $(seq 30); do [ -d /proc/$ui ] || break; sleep 0.1; done
  check "closing the window exits the process" "$([ -d /proc/$ui ] && echo alive || echo gone)" gone
  exit $fail ;;
*) echo "unknown mode '$mode'" >&2; exit 2 ;;
esac
