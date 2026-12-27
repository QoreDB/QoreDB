#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
#
# Starts the Linux x86-64 binaries under an emulated CPU without AVX (Nehalem,
# x86-64-v2). An instruction above that baseline kills the process with SIGILL,
# which is how https://github.com/QoreDB/QoreDB/issues/89 reached users.
#
# Usage: scripts/check-cpu-baseline.sh <directory holding qoredb, qore, qore-mcp>

set -euo pipefail

bin_dir="${1:?usage: $0 <release directory>}"
qemu="${QEMU_X86_64:-qemu-x86_64}"
cpu="Nehalem"
gui_seconds="${GUI_SECONDS:-60}"
home="$(mktemp -d)"
trap 'rm -rf "$home"' EXIT

command -v "$qemu" >/dev/null || { echo "$qemu is required (package qemu-user)" >&2; exit 1; }
command -v xvfb-run >/dev/null || { echo "xvfb-run is required (package xvfb)" >&2; exit 1; }

emulated() {
  env HOME="$home" XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" \
    timeout 120 "$qemu" -cpu "$cpu" "$@"
}

status=0
report() {
  echo "$1: $2"
  [ "$2" = "ok" ] || status=1
}

if emulated "$bin_dir/qore" --help >/dev/null; then report qore ok; else report qore "failed ($?)"; fi

request='{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"cpu-baseline","version":"1"}}}'
if answer="$(printf '%s\n' "$request" | emulated "$bin_dir/qore-mcp" 2>/dev/null)" \
  && grep -q '"serverInfo"' <<<"$answer"; then
  report qore-mcp ok
else
  report qore-mcp "no initialize answer"
fi

# The desktop app never exits by itself: still running at the deadline is the
# success case, any earlier exit is a crash.
code=0
timeout "$gui_seconds" xvfb-run -a env HOME="$home" "$qemu" -cpu "$cpu" "$bin_dir/qoredb" \
  >"$home/qoredb.log" 2>&1 || code=$?
if [ "$code" -eq 124 ]; then
  report qoredb ok
else
  tail -n 20 "$home/qoredb.log" >&2
  report qoredb "exited early ($code)"
fi

exit "$status"
