#!/usr/bin/env bash
# Exercise the root command in a disposable project, including a cold restart.
set -euo pipefail

export CRAB_SERVER_PORT="${CRAB_SERVER_PORT:-8788}"
project="crab-quickstart-smoke-$$"
compose=(docker compose --project-name "$project")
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
curl -fsS "$origin/-/playground.json" | jq -e --arg project "$project" '.project==$project and .owner=="crab" and .free_kib > 0 and .field_guide'
survey="$origin/api/repos/crab/datasets"
rev=$(curl -fsS "$survey/refs" | jq -er .head.oid)
curl -fsS "$survey/datasets/splits?rev=$rev" | jq -e '
    .splits[0].files == ["survey.parquet"] and
    ([.splits[] | select(.config=="expedition") | .split] | sort) == ["test","train","validation"]'
curl -fsS "$survey/issues/1" | jq -e '.title=="Compare survey sites"'
curl -fsS "$survey/pulls/1" | jq -e '.state=="open"'
for name in models gallery; do
    curl -fsS "$origin/api/repos/crab/$name/issues/1" | jq -e '.state=="open"'
    curl -fsS "$origin/api/repos/crab/$name/pulls/1" | jq -e '.state=="open"'
done
git clone --quiet "$origin/git/crab/gallery.git" "$work/gallery"
git -C "$work/gallery" diff --name-only HEAD~ HEAD | grep -Fx lagoon.svg
git -C "$work/gallery" diff --name-only draft-v1 HEAD | grep -Fx field-guide.svg
git -C "$work/gallery" show draft-v1:sightings.svg | grep -F "Morning"
grep -F "Full day" "$work/gallery/sightings.svg"
git clone --quiet "$origin/git/crab/models.git" "$work/models"
git -C "$work/models" lfs pull
git -C "$work/models" show HEAD:classifier.safetensors | git lfs pointer --check --stdin
git -C "$work/models" lfs fsck
test "$(wc -c < "$work/models/classifier.safetensors")" -eq 104

git -C "$work/models" show baseline-v1:baseline.safetensors | git lfs pointer --check --stdin
# Run only the trusted checkout's evaluator against the downloaded weights.
cp "$(dirname "$0")/playground/kit/models/evaluate.py" "$work/models/"
python3 -I "$work/models/evaluate.py"

git clone --quiet "$url" "$work/push"
git -C "$work/push" show origin/sample:observations.csv | grep -Fx 'Lagoon,4'
git -C "$work/push" show origin/second-count:observations.csv | grep -Fx 'Lagoon,3'
git -C "$work/push" show morning-v1:observations.csv | grep -Fx 'Harbour,12'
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

# Replay must create an independent walkthrough, even after edits and a restart.
"${compose[@]}" exec -T server bash /etc/crab/demo.sh replay | grep -F "Ready. Open $origin/"
owner=$(curl -fsS "$origin/-/playground.json" | jq -er '.owner | select(startswith("crab-"))')
curl -fsS "$origin/api/repos/$owner/models/pulls/1" | jq -e '.state=="open"'
curl -fsS "$origin/api/repos/$owner/datasets/pulls/1" | jq -e '.state=="open"'
test "$(git ls-remote "$url" refs/heads/main | cut -f1)" = "$(git -C "$work/push" rev-parse HEAD)"
curl -fsS "$api/issues/$issue" | jq -e '.title == "Check persistence"'
echo "Quickstart with ${CRAB_SERVER_IMAGE:-$source_file} succeeded."
