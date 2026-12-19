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
  pw-metadata -n default 0 default.configured.audio.sink "{\"name\":\"test.headphones\"}" Spa:String:JSON >/dev/null
  for _ in $(seq 100); do pw-dump 2>/dev/null | jq -e "[.[]|select(.info.props[\"node.name\"]==\"test.headphones\" and .info[\"n-output-ports\"]+.info[\"n-input-ports\"]>0)]|length==1" >/dev/null && break; sleep 0.1; done
  pw-dump 2>/dev/null | jq -r "(.[]|select(.type==\"PipeWire:Interface:Node\")|\"N \"+.info.props[\"node.name\"]+\" \"+((.info[\"n-input-ports\"]+.info[\"n-output-ports\"])|tostring)),
    \"D \"+([.[]|select(.type==\"PipeWire:Interface:Device\")]|length|tostring),
    \"S \"+([.[]|select(.type==\"PipeWire:Interface:Metadata\" and .props[\"metadata.name\"]==\"default\")|.metadata[]?|select(.key==\"default.audio.sink\")|.value.name]|first//\"none\")"' )
echo "$names" | tr '\n' ';'; echo
names_only=$(grep '^N ' <<<"$names" | awk '{print $2}' | sort | tr '\n' ' ')
noports=$(grep '^N ' <<<"$names" | awk '$3==0 && $2!="Dummy-Driver"{print $2}' | tr '\n' ' ')
ndev=$(sed -n 's/^D //p' <<<"$names"); defsink=$(sed -n 's/^S //p' <<<"$names")
[ -z "$noports" ] || { echo "FAIL: nodes without ports (WirePlumber stalled?): $noports"; exit 1; }
[ "$ndev" = 0 ] || { echo "FAIL: sandbox has $ndev Device objects"; exit 1; }
[ "$defsink" = test.headphones ] || { echo "FAIL: default.audio.sink is '$defsink', expected test.headphones"; exit 1; }
names=$names_only
[ "$names" = "Dummy-Driver test.headphones test.mic test.speakers " ] || { echo "FAIL: unexpected sandbox nodes"; exit 1; }
"$here/live-snapshot.sh" > "$t/after.json"
if diff -q "$t/before.json" "$t/after.json" >/dev/null; then
  echo "PASS: live session snapshot identical ($(jq '.nodes|length' "$t/after.json") nodes, $(jq '.metadata|length' "$t/after.json") metadata objects)"
else diff "$t/before.json" "$t/after.json"; echo "FAIL: live session changed"; exit 1; fi
