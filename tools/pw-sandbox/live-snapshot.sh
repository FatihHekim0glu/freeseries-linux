#!/usr/bin/env bash
# live-snapshot.sh: READ-ONLY normalised snapshot of the LIVE PipeWire session (nodes,
# Device objects with Profile and Route (mute, channelVolumes), and the default/settings metadata) for before/after isolation checks.
# Must be run OUTSIDE the sandbox (it talks to the real $XDG_RUNTIME_DIR socket).
# Volatile fields (node state, timestamps, params) are dropped.
set -euo pipefail
pw-dump | jq -S '
  [ .[] | select(.type=="PipeWire:Interface:Node")
    | {id, name: .info.props["node.name"], class: .info.props["media.class"],
       app: .info.props["application.name"]} ] as $nodes
  | [ .[] | select(.type=="PipeWire:Interface:Metadata")
    | {id, name: .props["metadata.name"],
       entries: [ (.metadata // [])[] | select(.subject==0) | {key, value} ] | sort_by(.key)} ] as $meta
  | [ .[] | select(.type=="PipeWire:Interface:Device")
    | {id, name: .info.props["device.name"],
       profile: [ (.info.params.Profile // [])[] | {index, name} ],
       routes: [ (.info.params.Route // [])[] | {index, device, direction, mute: .props.mute, channelVolumes: .props.channelVolumes} ] } ] as $devs
  | {nodes: ($nodes | sort_by(.id)), devices: ($devs | sort_by(.id)), metadata: ($meta | sort_by(.id))}'
