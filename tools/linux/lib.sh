# sourced by the tools/linux scripts. Provides sandbox guards and small PipeWire helpers.
# shellcheck shell=bash
FS_LIN=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd) # tools/linux
fs_here() { cd "$(dirname "${BASH_SOURCE[1]}")" && pwd; }
fs_require_sandbox() {
  : "${SANDBOX_DIR:?run this inside tools/pw-sandbox/run.sh (it exports SANDBOX_DIR)}"
  case "${XDG_RUNTIME_DIR:-}" in /run/user/*|"") echo "refusing: XDG_RUNTIME_DIR is not a sandbox path" >&2; exit 1;; esac
  case "${PIPEWIRE_RUNTIME_DIR:-}${PIPEWIRE_REMOTE:-}" in */run/user/*) echo "refusing: PIPEWIRE_RUNTIME_DIR/PIPEWIRE_REMOTE point at a live session" >&2; exit 1;; esac
}
# fs_quantum: the graph's current quantum as seen by the metadata (clock.force-quantum if set, else clock.quantum)
fs_quantum() {
  pw-dump 2>/dev/null | jq -r '[.[]|select(.type=="PipeWire:Interface:Metadata" and .props["metadata.name"]=="settings")|.metadata[]|select(.key=="clock.force-quantum" or .key=="clock.quantum")] as $m
    | (($m|map(select(.key=="clock.force-quantum" and (.value|tonumber)>0))|.[0].value) // ($m|map(select(.key=="clock.quantum"))|.[0].value) // "1024")'
}
# fs_force_quantum N   (sandbox only; 0 releases). pw-metadata one-shot output is flaky (plan correction C7): verify through pw-dump.
fs_force_quantum() {
  pw-metadata -n settings 0 clock.force-quantum "$1" >/dev/null 2>&1 || true
  for _ in $(seq 40); do
    cur=$(pw-dump 2>/dev/null | jq -r '.[]|select(.type=="PipeWire:Interface:Metadata" and .props["metadata.name"]=="settings")|.metadata[]|select(.key=="clock.force-quantum")|.value' | tail -n1)
    [ "${cur:-0}" = "$1" ] && return 0; sleep 0.1
  done; echo "quantum $1 not applied" >&2; return 1
}
# fs_xruns: xruns "caused by us". With the daemon (FS_DPID set by fs_target_up) that is the engine's own count, `ctl engine_stats`;
# without it (stand-in or --pid), the ERR column of pw-top over all nodes (needs the profiler module in the sandbox's pipewire.conf).
# Prints "unknown" when pw-top cannot report (the sandbox loads no profiler: "no Profiler Interface found"), never a made-up 0.
fs_xruns() {
  if [ -n "${FS_DPID:-}" ]; then fs_ctl engine_stats 2>/dev/null | jq -r '.xruns // "unknown"'; return; fi
  pw-top -b -n 2 2>/dev/null | awk 'BEGIN{n=0} /^S +ID/{n++; next} n>=2 && ($1=="R"||$1=="I"||$1=="S"||$1=="C") && $2 ~ /^[0-9]+$/ {e+=$9} END{if(n<2) print "unknown"; else print e+0}'
}
# fs_num <value>: the value if it is an integer, else 0 (for arithmetic on a possible "unknown")
fs_num() { case "$1" in ''|*[!0-9]*) echo 0;; *) echo "$1";; esac; }
# fs_mem <pid>: "private_dirty_kb vmswap_kb" of a process. Private_Dirty + VmSwap is the anonymous memory that is really ours;
# RSS alone falls when the host reclaims clean file pages, which is no leak signal either way.
fs_mem() { echo "$(awk '$1=="Private_Dirty:"{print $2+0}' "/proc/$1/smaps_rollup") $(awk '$1=="VmSwap:"{print $2+0}' "/proc/$1/status")"; }
# ---- the graph under test: the real daemon (FS_DAEMON=<freeseriesd binary>) or, without it, the stand-in (standin.sh) -------------
# fs_target_up <variant> [outputs...]   sets PID PLAY TAP OWN and, for the daemon, FS_DPID. Daemon outputs default to test.headphones;
#   several outputs (e.g. test.headphones test.speakers) are listed in the plan in that order (the first present one is used).
# fs_target_down                        stops what fs_target_up started (only by pid, never by name).
fs_ctl() { "$FS_DAEMON" ctl "$@"; }
fs_target_up() {
  local variant=$1; shift
  if [ -z "${FS_DAEMON:-}" ]; then
    "$FS_LIN/standin.sh" start "$variant" >/dev/null; PID=$("$FS_LIN/standin.sh" pid); PLAY=fsx.media; TAP=test.speakers; OWN=standin; return 0
  fi
  [ -x "$FS_DAEMON" ] || { echo "FS_DAEMON=$FS_DAEMON is not executable" >&2; exit 2; }
  local outs=("$@"); [ ${#outs[@]} -gt 0 ] || outs=(test.headphones)
  # every policy area on, as the shipped Stage 2 daemon (the budget tests do the same); the UI is never launched
  local a; for a in PLAN AGENT PLACEMENT DIAL TRAY HOTKEYS SCREEN; do export "FREESERIES_${a}_FORCE=1"; done
  export FREESERIES_OWNS_ALL=1
  env -u FREESERIES_INSTANCE -u JOURNAL_STREAM "$FS_DAEMON" run >"$SANDBOX_DIR/freeseriesd.log" 2>&1 </dev/null & FS_DPID=$!
  local i; for i in $(seq 100); do fs_ctl snapshot >/dev/null 2>&1 && break; sleep 0.1; done
  fs_ctl snapshot >/dev/null 2>&1 || { echo "the daemon did not answer" >&2; tail -5 "$SANDBOX_DIR/freeseriesd.log" >&2; exit 2; }
  # a second daemon in the same sandbox finds the nodes of the first one in its settings: "already exist" is fine
  fs_ctl install_device >/dev/null || true; fs_ctl add_channel_device >/dev/null || true; fs_ctl add_channel_device >/dev/null || true
  fs_set_plan "${outs[@]}"
  for i in $(seq 100); do [ "$(fs_ctl snapshot | jq -r .status.state)" = running ] && break; sleep 0.1; done
  [ "$(fs_ctl snapshot | jq -r .status.state)" = running ] || { echo "the engine did not reach running" >&2; exit 2; }
  PID=$FS_DPID; PLAY=freeseries.media; TAP=${outs[0]}; OWN=daemon
}
# fs_set_plan <output>...: the three channels with a ten-band preset each (a realistic S1 load) and the given outputs.
fs_set_plan() {
  local o; local outs='[]'
  for o in "$@"; do outs=$(jq -c --arg o "pw:$o" '. + [{id:$o, preset:$p}]' --argjson p "$FS_PRESET" <<<"$outs"); done
  fs_ctl set_plan "$(jq -nc --argjson p "$FS_PRESET" --argjson outs "$outs" \
    '{plan:{channels:(["main","media","chat"]|map({id:., from:("pw:freeseries."+.), volume:1.0, preset:$p})), outputs:$outs}}')" >/dev/null
}
FS_PRESET=$(jq -nc '{preampDb:-3.0, bands:[range(10)|{kind:(["peak","lowShelf","highShelf"][.%3]), fc:(60.0*pow(1.6;.)), gainDb:(if .%2==0 then 2.0 else -2.0 end), q:0.9}]}')
fs_target_down() {
  if [ "${OWN:-}" = standin ]; then "$FS_LIN/standin.sh" stop || true; fi
  if [ "${OWN:-}" = daemon ] && [ -n "${FS_DPID:-}" ]; then
    # every command may fail (the daemon is usually gone after SIGTERM) and `set -e` of the caller must not turn that into its exit status
    kill -TERM "$FS_DPID" 2>/dev/null || true; for _ in $(seq 40); do kill -0 "$FS_DPID" 2>/dev/null || break; sleep 0.1; done
    kill -KILL "$FS_DPID" 2>/dev/null || true; wait "$FS_DPID" 2>/dev/null || true; FS_DPID=""
  fi
  return 0
}
# fs_xrun_watch_start FILE samples about twice a second (max over samples, minus the reading at the start: the daemon's count
# runs from session open, pw-top's counters reset when a node suspends); fs_xrun_watch_stop prints that max, or "unknown"
# when the count cannot be read at all (stand-in or --pid without a profiler), so a tool never reports a made-up 0.
fs_xrun_watch_start() { FS_XW_FILE=$1; FS_XW_BASE=$(fs_xruns); echo 0 > "$FS_XW_FILE"; [ "$FS_XW_BASE" = unknown ] && echo unknown > "$FS_XW_FILE"
  ( m=0; while :; do x=$(fs_xruns); if [ "$x" != unknown ]; then x=$(( x - $(fs_num "$FS_XW_BASE") )); [ "$x" -gt "$m" ] && { m=$x; echo "$m" > "$FS_XW_FILE"; }; fi; sleep 0.5; done ) & FS_XW_PID=$!; }
fs_xrun_watch_stop() { kill "$FS_XW_PID" 2>/dev/null || true; wait "$FS_XW_PID" 2>/dev/null || true; cat "$FS_XW_FILE"; }
