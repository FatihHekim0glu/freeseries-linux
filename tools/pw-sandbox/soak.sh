#!/usr/bin/env bash
# soak.sh [--minutes 120] [--interval 30] [--variant eq10] [--pid PID --play-to NODE --tap NODE --tap-pre NODE] [--out DIR]   (inside run.sh)
#   WP30 soak: "2 h sandbox soak: RSS drift under 100 KB, 0 xruns caused by us". Runs examples/soak.rs (continuous tone,
#   dropout / phase-jump analysis) for N minutes against the graph and, every --interval seconds, records through
#   tools/budget.sh: Rss, Pss, Private_Dirty, threads and per-thread wakeups of the process under test, plus the server
#   side (pipewire, wireplumber Private_Dirty: plan correction C6 asks the soak to watch pipewire's) and the xruns pw-top
#   counts. What it measures: with FS_DAEMON=<freeseriesd binary> the real daemon (started here with a ten-band plan on
#   test.headphones, play-to freeseries.media, tap test.headphones; STATE defaults to S1; xruns = `ctl engine_stats`);
#   with --pid an already running process; with neither, the stand-in (fsx.*), a test fixture for the tools themselves.
#   The env goes inside run.sh's env -i:  run.sh bash -c 'FS_DAEMON=target/dist/freeseriesd tools/pw-sandbox/soak.sh --minutes 120'
#   Writes DIR/soak.csv; prints a verdict. Limits: DRIFT_KB (default 100), XRUNS (0), DROPOUTS (0), JUMPS (0), and, when
#   STATE is set (S0|S1|S2), the section 13 limits through budget-assert.sh over a 10 s window that ends ~15 s before the
#   tone stops (measured WHILE it plays: after it stops, data-loop.0 idles and main sees teardown wakeups, verified).
#   Drift = median of the last 5 samples minus median of the samples 2..6 (the first sample is warm-up), in kB. Asserted: the
#   Private_Dirty + VmSwap of the process (DRIFT_KB, default 100) and of the sandbox's pipewire and wireplumber (SERVER_DRIFT_KB,
#   default 1024). RSS + VmSwap is printed but only advisory: a host under memory pressure drops clean file pages and swaps
#   idle ones out, so RSS can fall by MBs (-3.5 and -4.5 MB seen) and would hide a leak of that size; the verdict warns then.
#   --tap-pre NODE (the daemon default is its media sink, freeseries.media) adds a second tap BEFORE the engine in the same
#   capture stream; the tone log then says whether a glitch was already there (player or server) or only after the engine.
#   Xruns come from `ctl engine_stats` (daemon) or pw-top; when neither can be read they are reported as "not measured".
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
lin=$here; [ -f "$lin/lib.sh" ] || lin=$(cd "$here/../linux" && pwd) # works from tools/linux/ and from tools/pw-sandbox/ (WP30's path)
. "$lin/lib.sh"; fs_require_sandbox
root=$(cd "$here/../.." && pwd); : "${CARGO_TARGET_DIR:=$root/target}"; soak="$CARGO_TARGET_DIR/release/examples/soak"; budget="$here/../budget.sh"
minutes=120; interval=30; variant=eq10; pid=""; play=""; tap=""; pre=""; out="${SOAK_OUT:-${TMPDIR:-/tmp}/fs-soak-$(date +%Y%m%d-%H%M%S)}"
while [ $# -gt 0 ]; do case $1 in --minutes) minutes=$2; shift 2;; --interval) interval=$2; shift 2;; --variant) variant=$2; shift 2;;
  --pid) pid=$2; shift 2;; --play-to) play=$2; shift 2;; --tap) tap=$2; shift 2;; --tap-pre) pre=$2; shift 2;; --out) out=$2; shift 2;; *) sed -n 2,22p "${BASH_SOURCE[0]}"; exit 2;; esac; done
mkdir -p "$out"; csv="$out/soak.csv"
ap=""; trap '[ -n "$ap" ] && { pkill -P "$ap" 2>/dev/null; kill "$ap" 2>/dev/null; }; fs_target_down' EXIT
if [ -z "$pid" ]; then fs_target_up "$variant"; pid=$PID; else OWN=; fi # --pid: someone else started the graph
play=${play:-${PLAY:-fsx.media}}; tap=${tap:-${TAP:-test.speakers}}
[ "${OWN:-}" = daemon ] && { STATE=${STATE-S1}; pre=${pre:-$PLAY}; }
secs=$((minutes * 60))
echo "t_s,rss_kb,pss_kb,private_dirty_kb,threads,wakeups_total,pw_private_dirty_kb,wp_private_dirty_kb,xruns,vmswap_kb,pw_vmswap_kb,wp_vmswap_kb" > "$csv"
"$soak" --play-to "$play" --tap "$tap" ${pre:+--tap-pre "$pre"} --seconds "$secs" --progress 300 --max-dropouts "${DROPOUTS:-0}" --max-jumps "${JUMPS:-0}" > "$out/tone.log" 2>&1 & sp=$!
sleep 2; t0=$SECONDS; last=""
if [ -n "${STATE:-}" ]; then # minutes >= 1, so secs - 27 >= 33
  ( sleep $((secs - 27)); exec "$lin/budget-assert.sh" state "$STATE" "$pid" --secs 10 ${BUDGET_ARGS:-} ) > "$out/state.log" 2>&1 & ap=$!
fi
pd() { awk '$1=="Private_Dirty:"{print $2}' /proc/$1/smaps_rollup; }
vs() { awk '$1=="VmSwap:"{print $2+0}' /proc/$1/status; }
while kill -0 $sp 2>/dev/null; do
  [ $((SECONDS - t0 + interval)) -gt $((secs - 3)) ] && break # a window that overlaps the tone stopping skews the last row
  m=$("$budget" "$pid" "$interval" 2>/dev/null) || { echo "budget.sh failed (process gone?)" >&2; break; }
  g() { sed -n "s/^BUDGET $1=//p" <<<"$m"; }
  w=$(sed -n 's/^BUDGET wakeups\.[^=]*=//p' <<<"$m" | awk '{s+=$1} END{print s+0}')
  # reading the daemon's xruns is a `ctl` call, which wakes its main thread: keep it out of the STATE window (about secs-27 .. secs-15)
  if [ -n "$ap" ] && [ $((SECONDS - t0)) -gt $((secs - 32)) ] && [ $((SECONDS - t0)) -lt $((secs - 13)) ]; then xr_now=${xr_now:-0}; else xr_now=$(fs_xruns); fi
  row="$((SECONDS - t0)),$(g rss_kb),$(g pss_kb),$(g private_dirty_kb),$(g threads),$w,$(pd "${SANDBOX_PW_PID:-$pid}"),$(pd "${SANDBOX_WP_PID:-$pid}"),$xr_now,$(vs "$pid"),$(vs "${SANDBOX_PW_PID:-$pid}"),$(vs "${SANDBOX_WP_PID:-$pid}")"
  echo "$row" >> "$csv"; echo "  $row"; last=$m
done
xr_end=0 # pw-top's counters are cumulative while the nodes run: one last read just before the tone stops covers the tail
if kill -0 $sp 2>/dev/null; then r=$((secs - 4 - (SECONDS - t0))); [ $r -gt 0 ] && sleep $r; xr_end=$(fs_xruns); fi
wait $sp && tone_rc=0 || tone_rc=$?
echo "--- tone"; grep -v '^  t=' "$out/tone.log" || true
n=$(( $(wc -l < "$csv") - 1 )); [ "$n" -ge 1 ] || { echo "no samples" >&2; exit 2; }
drift() { # $1 = column, or A+B for the sum of two (RSS + VmSwap: the kernel swapping idle pages out is not drift, verified); median(last 5) - median(rows 2..6); falls back to last - first when fewer than 7 samples
  awk -F, -v c="$1" 'NR>1{split(c,cc,"+"); v[NR-1]=$cc[1]+(cc[2]?$cc[2]:0); n=NR-1} END{
    if(n<7){print v[n]-v[1]; exit}
    for(i=0;i<5;i++){a[i]=v[2+i]; b[i]=v[n-4+i]}
    for(i=0;i<5;i++)for(j=i+1;j<5;j++){if(a[j]<a[i]){t=a[i];a[i]=a[j];a[j]=t} if(b[j]<b[i]){t=b[i];b[i]=b[j];b[j]=t}}
    print b[2]-a[2]}' "$csv"; }
dr=$(drift 2+10); drss=$(drift 2); dps=$(drift 4+10); dp=$(drift 3); dd=$(drift 4); dpw=$(drift 7+11); dwp=$(drift 8+12)
xr=$(awk -F, -v e="$xr_end" 'BEGIN{m=(e=="unknown")?0:e+0} NR>1 && $9!="unknown" && $9+0>m{m=$9+0} END{print m+0}' "$csv")
xr_known=$(awk -F, -v e="$xr_end" 'BEGIN{k=(e!="unknown")} NR>1 && $9!="unknown"{k=1} END{print k+0}' "$csv")
echo "SOAK_DRIFT samples=$n rss_kb=$drss rss_plus_swap_kb=$dr private_dirty_plus_swap_kb=$dps pss_kb=$dp private_dirty_kb=$dd pipewire_private_dirty_plus_swap_kb=$dpw wireplumber_private_dirty_plus_swap_kb=$dwp xruns=$xr"
rc=0
lim=${DRIFT_KB:-100}; slim=${SERVER_DRIFT_KB:-1024}
[ "$dps" -le "$lim" ] && echo "ok   private_dirty+swap drift ${dps} kB <= $lim" || { echo "FAIL private_dirty+swap drift ${dps} kB > $lim"; rc=1; }
[ "$dpw" -le "$slim" ] && echo "ok   pipewire private_dirty+swap drift ${dpw} kB <= $slim" || { echo "FAIL pipewire private_dirty+swap drift ${dpw} kB > $slim"; rc=1; }
[ "$dwp" -le "$slim" ] && echo "ok   wireplumber private_dirty+swap drift ${dwp} kB <= $slim" || { echo "FAIL wireplumber private_dirty+swap drift ${dwp} kB > $slim"; rc=1; }
echo "info rss+swap drift ${dr} kB (advisory)"
[ "$dr" -lt "-$lim" ] && echo "WARN rss+swap fell ${dr} kB: the host reclaimed clean file pages, so RSS drift cannot show a leak this run; the private_dirty+swap lines above are the verdict"
if [ "$xr_known" = 1 ]; then [ "$xr" -le "${XRUNS:-0}" ] && echo "ok   xruns $xr <= ${XRUNS:-0}" || { echo "FAIL xruns $xr > ${XRUNS:-0}"; rc=1; }
else echo "WARN xruns NOT MEASURED (no daemon engine_stats and no pw-top profiler in this sandbox)"; fi
[ "$tone_rc" = 0 ] && echo "ok   tone: no dropouts / phase jumps beyond limits" || { echo "FAIL tone test (exit $tone_rc)"; rc=1; }
if [ -n "$ap" ]; then wait "$ap" && arc=0 || arc=$?; ap=""; cat "$out/state.log"; [ "$arc" = 0 ] || rc=1; fi
[ $rc = 0 ] && echo "SOAK PASS$([ "$xr_known" = 1 ] || echo " (xruns not measured)")" || echo "SOAK FAIL"
echo "csv: $csv"; exit $rc
