#!/usr/bin/env bash
# check-isolation.sh: WP00 acceptance. Runs OUTSIDE the sandbox.
#  1. snapshot the live session (read-only), 2. run a sandbox session that lists nodes,
#     creates/removes the fake headset and sets metadata, 3. snapshot again and compare.
# Exit 0 only if the sandbox shows exactly the test nodes and the live snapshot is
# identical (live nodes/metadata can legitimately change if the user starts an app
# during the check; rerun in that case).
set -euo pipefail
here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
t=$(mktemp -d "${TMPDIR:-/tmp}/fsiso.XXXXXX"); trap 'rm -rf "$t"' EXIT
"$here/live-snapshot.sh" > "$t/before.json"
names=$("$here/run.sh" bash -c '
  "'"$here"'/fake-device.sh" stop >/dev/null; "'"$here"'/fake-device.sh" start >/dev/null
  pw-metadata -n default 0 default.configured.audio.sink "{\"name\":\"test.speakers\"}" Spa:String:JSON >/dev/null
  pw-dump 2>/dev/null | jq -r ".[]|select(.type==\"PipeWire:Interface:Node\")|.info.props[\"node.name\"]"' | sort | tr '\n' ' ')
echo "sandbox nodes: $names"
[ "$names" = "Dummy-Driver test.headphones test.mic test.speakers " ] || { echo "FAIL: unexpected sandbox nodes"; exit 1; }
"$here/live-snapshot.sh" > "$t/after.json"
if diff -q "$t/before.json" "$t/after.json" >/dev/null; then
  echo "PASS: live session snapshot identical ($(jq '.nodes|length' "$t/after.json") nodes, $(jq '.metadata|length' "$t/after.json") metadata objects)"
else diff "$t/before.json" "$t/after.json"; echo "FAIL: live session changed"; exit 1; fi
