#!/bin/bash
# Builds the server and its tests for the VM from this checkout. Usage: build.sh <name> [server|tests]
# Writes $CRAB_TRIALS/bin/<name>-server and <name>-tests. Needs aarch64-linux-gnu-gcc and
# packages/ui/dist of this commit.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"
name=$1 only=${2:-}
cd "$(git -C "$H" rev-parse --show-toplevel)"
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc RUST_MIN_STACK=8388608
# The server refuses signed media of another commit.
GIT_SHA=$(git rev-parse HEAD); export GIT_SHA
mkdir -p "$CRAB_TRIALS/bin"
one() { # part, cargo arguments…
  local part=$1 json; shift
  [ -z "$only" ] || [ "$only" = "$part" ] || return 0
  json=$(mktemp "$CRAB_TRIALS/bin/build.XXXXXX")
  cargo "$@" --locked --target aarch64-unknown-linux-gnu --message-format json-render-diagnostics > "$json"
  cp "$(python3 -c 'import json, sys
print([row["executable"] for row in map(json.loads, open(sys.argv[1])) if row.get("executable")][-1])' "$json")" "$CRAB_TRIALS/bin/$name-$part"
  rm "$json"
}
one server build -p crab-server --bin crab-server
one tests test -p crab-server --lib --no-run
ls -la "$CRAB_TRIALS/bin/$name"-*
