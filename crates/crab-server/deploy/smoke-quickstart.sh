#!/usr/bin/env bash
# Exercise the root command in a disposable project, including a cold restart.
set -euo pipefail

export CRAB_SERVER_PORT="${CRAB_SERVER_PORT:-8788}"
compose=(docker compose --project-name "crab-quickstart-smoke-$$")
if [[ ${1:-} == oci://* ]]; then
    source_file=$1
    up=(up --yes)
else
    : "${CRAB_SERVER_IMAGE:?set CRAB_SERVER_IMAGE to the image under test}"
    source_file="$(dirname "$0")/../../../compose.yaml"
    up=(up)
fi
work="$(mktemp -d)"
trap '"${compose[@]}" down --volumes >/dev/null 2>&1 || true; rm -rf "$work"' EXIT

start() {
    if ! "${compose[@]}" --file "$source_file" "${up[@]}" --detach --wait --wait-timeout 240; then
        "${compose[@]}" ps --all
        "${compose[@]}" logs --tail 80 server bucket-init
        exit 1
    fi
}
start
origin="http://127.0.0.1:$CRAB_SERVER_PORT"
url="$origin/git/crab/hello.git"
api="$origin/api/repos/crab/hello"
curl -fsS "$origin/crab/hello" | grep -F '<div id="root">' >/dev/null
repo=$(curl -fsS "$origin/api/repos" | jq -er '.repositories[] | select(.owner=="crab" and .name=="hello") | .id')

git clone --quiet "$url" "$work/push"
git -C "$work/push" show origin/sample:observations.csv | grep -Fx 'Lagoon,4'
git -C "$work/push" lfs install --local
git -C "$work/push" lfs track '*.bin'
head -c 1048576 /dev/urandom > "$work/push/example.bin"
git -C "$work/push" add .gitattributes example.bin
git -C "$work/push" -c user.name=smoke -c user.email=smoke@example.invalid \
    commit --quiet --message "Quickstart smoke"
git -C "$work/push" show HEAD:example.bin | git lfs pointer --check --stdin
git -C "$work/push" push --quiet origin HEAD:main
issue=$(curl -fsS "$api/issues" -H "Origin: $origin" -H "X-Crab-Repository-Id: $repo" \
    -H 'Content-Type: application/json' \
    -d "$(jq -nc --arg id "$(uuidgen)" '{request_id:$id,title:"Check persistence",body:"Created before restart"}')" |
    jq -er .number)

"${compose[@]}" down
start
curl -fsS "$api/issues/$issue" | jq -e '.title == "Check persistence"'
git clone --quiet "$url" "$work/clone"
git -C "$work/clone" lfs pull
cmp "$work/push/example.bin" "$work/clone/example.bin"
test "$(git -C "$work/clone" rev-parse HEAD)" = "$(git -C "$work/push" rev-parse HEAD)"
echo "Quickstart with ${CRAB_SERVER_IMAGE:-$source_file} succeeded."
