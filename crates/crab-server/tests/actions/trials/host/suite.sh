#!/bin/bash
# Runs every test of the server library in five parallel groups, which takes about 10 minutes.
# Usage: suite.sh <label> [test binary]. Builds this checkout if there is no binary.
# Needs packages/ui/dist of this commit. Logs: $CRAB_TRIALS/suite/<label>-*.log
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"
label=$1 binary=${2:-} logs=$CRAB_TRIALS/suite
export RUST_MIN_STACK=8388608
mkdir -p "$logs"
cd "$H/../../../.."
if [ -z "$binary" ]; then
  cargo test -p crab-server --lib --no-run --locked --message-format json-render-diagnostics > "$logs/$label.json"
  binary=$(python3 -c 'import json, sys
print([row["executable"] for row in map(json.loads, open(sys.argv[1])) if row.get("executable")][-1])' "$logs/$label.json")
  rm "$logs/$label.json"
fi
group() {
  local log="$logs/$label-$1.log" code=0; shift
  "$binary" "$@" --test-threads=2 > "$log" 2>&1 || code=$?
  echo "exit $code" >> "$log"
}
pages=(api::pulls api::issues api::organizations api::projects api::discussion)
others=(--skip api:: --skip cells:: --skip git:: --skip server:: --skip repository::)
group pages "${pages[@]}" --skip cells:: &
group api api:: --skip cells:: $(printf -- '--skip %s ' "${pages[@]}") &
group cells cells:: &
group git git:: server:: repository:: --skip cells:: --skip api:: &
group other "${others[@]}" &
wait
for name in pages api cells git other; do
  echo "$name: $(grep '^test result' "$logs/$label-$name.log" | tail -1) [$(tail -1 "$logs/$label-$name.log")]"
done
grep -h '^test .*FAILED$' "$logs/$label"-*.log || echo "no failed test"
