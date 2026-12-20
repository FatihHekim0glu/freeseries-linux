#!/usr/bin/env bash
# Prints what the open native window costs: startup time to the first frame, binary size, threads, RSS / PSS /
# Private_Dirty, CPU % and context switches over N seconds (default 30) of idle. Runs in the private sandbox.
#   tools/linux/slint-budget.sh [secs] [page]
exec "$(dirname "${BASH_SOURCE[0]}")/slint-sandbox.sh" budget "$@"
