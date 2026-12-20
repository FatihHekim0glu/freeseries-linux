#!/usr/bin/env bash
# tools/budget.sh <pid> [seconds=10] [--check KEY=MAX ...]
#
# Reports for one process (and its threads) over <seconds>:
#   Rss, Pss, Private_Dirty, Pss_Shmem (from smaps_rollup), RssShmem (from status), thread count,
#   and per-thread voluntary_ctxt_switches deltas (wakeups) over the window.
# Output: a human table, then machine lines "BUDGET key=value" (kB / counts).
# Thresholds (docs/linux-port.md section 13): --check rss_kb=14336 pss_kb=6144 threads=4
# exits 1 if any measured value exceeds its limit, 2 on a malformed limit or unknown key.
# Keys: rss_kb pss_kb private_dirty_kb pss_shmem_kb shmem_kb threads, and wakeups.<thread-name> (the
# maximum over threads with that comm name, e.g. wakeups.engine=0). No dependencies beyond coreutils/awk.
set -euo pipefail
pid=${1:?usage: budget.sh <pid> [seconds] [--check key=max ...]}; shift
secs=10; if [[ ${1:-} =~ ^[0-9]+$ ]]; then secs=$1; shift; fi
checks=(); if [ "${1:-}" = "--check" ]; then shift; checks=("$@"); fi
[ -d /proc/$pid ] || { echo "no such pid $pid" >&2; exit 2; }
for c in ${checks[@]+"${checks[@]}"}; do
  [[ $c =~ ^(rss_kb|pss_kb|private_dirty_kb|pss_shmem_kb|shmem_kb|threads|wakeups\.[^=]+)=[0-9]+$ ]] || { echo "bad --check '$c' (want KEY=INTEGER, KEY in rss_kb pss_kb private_dirty_kb pss_shmem_kb shmem_kb threads wakeups.<thread>)" >&2; exit 2; }
done

sw() { for t in /proc/$pid/task/*; do
  printf '%s\t%s\t%s\n' "${t##*/}" "$(tr -d '\n' < "$t/comm")" "$(awk '/^voluntary_ctxt_switches/{print $2}' "$t/status")"; done; }
declare -A before wmax
while IFS=$'\t' read -r tid comm n; do before[$tid]="$comm	$n"; done < <(sw)
sleep "$secs"
[ -d /proc/$pid ] || { echo "process $pid exited during measurement" >&2; exit 2; }

roll() { awk -v k="$1:" '$1==k{print $2}' /proc/$pid/smaps_rollup; }
rss=$(roll Rss); pss=$(roll Pss); pd=$(roll Private_Dirty); psh=$(roll Pss_Shmem); psh=${psh:-0}; swp=$(roll SwapPss); swp=${swp:-0}
shm=$(awk '/^RssShmem:/{print $2}' /proc/$pid/status)
threads=$(ls /proc/$pid/task | wc -l)
printf 'pid %s (%s)  window %ss\n' "$pid" "$(tr -d '\n' < /proc/$pid/comm)" "$secs"
printf '  Rss %s kB   Pss %s kB   Private_Dirty %s kB   Pss_Shmem %s kB   RssShmem %s kB   threads %s\n' "$rss" "$pss" "$pd" "$psh" "$shm" "$threads"
printf '  %-8s %-16s %s\n' TID COMM "voluntary ctxt switches in window"
while IFS=$'\t' read -r tid comm n; do
  b=${before[$tid]:-}; if [ -n "$b" ]; then d=$((n - ${b#*	})); else d="$n (new)"; fi
  printf '  %-8s %-16s %s\n' "$tid" "$comm" "$d"
  echo "BUDGET wakeups.$comm.$tid=${d%% *}"
  [ "${d%% *}" -gt "${wmax[$comm]:--1}" ] && wmax[$comm]=${d%% *}
done < <(sw)
echo "BUDGET rss_kb=$rss"; echo "BUDGET pss_kb=$pss"; echo "BUDGET private_dirty_kb=$pd"
echo "BUDGET swap_pss_kb=$swp"; echo "BUDGET pss_shmem_kb=$psh"; echo "BUDGET shmem_kb=${shm:-0}"; echo "BUDGET threads=$threads"
[ "$swp" -eq 0 ] || echo "WARN $swp kB of this process is swapped out: Rss, Pss and Private_Dirty read low, the limits below prove nothing (host memory pressure)"
declare -A val=([rss_kb]=$rss [pss_kb]=$pss [private_dirty_kb]=$pd [pss_shmem_kb]=$psh [shmem_kb]=${shm:-0} [threads]=$threads)
rc=0
for c in ${checks[@]+"${checks[@]}"}; do k=${c%%=*}; m=${c#*=}
  if [[ $k == wakeups.* ]]; then val[$k]=${wmax[${k#wakeups.}]:-0}; fi
  if [ "${val[$k]}" -gt "$m" ]; then echo "FAIL $k=${val[$k]} > $m"; rc=1; else echo "ok   $k=${val[$k]} <= $m"; fi; done
exit $rc
