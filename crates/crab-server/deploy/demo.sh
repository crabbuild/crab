#!/bin/bash
# Compose post_start can race both container setup and the proxy.
set -Eeuo pipefail
state=/var/lib/crab/server
samples=/etc/crab/samples
origin=http://127.0.0.1:8080
# Only contact GitHub on an explicit check. Releases can precede their images.
if [[ ${1:-} == check ]]; then
    installed=$(crab-server --version)
    latest=$(curl -fsS --max-time 15 'https://api.github.com/repos/crabbuild/crab/releases?per_page=100' |
        jq -r '.[] | select(.prerelease and (.draft | not)) | .tag_name' |
        grep -E '^v[0-9]+\.[0-9]+\.[0-9]+-alpha\.[0-9]+$' | sort -V | tail -1)
    echo "Installed $installed. Latest announced alpha $latest."
    current=${installed#crab-server }
    if [[ $(printf '%s\n' "v$current" "$latest" | sort -V | head -1) != "$latest" ]]; then
        echo "Newer alpha announced. Rerun the Playground launch command once its images are published."
    fi
    exit 0
fi
# Detached Compose hides post_start output. Also send milestones to docker logs.
progress() {
    echo "Crab Playground: $*"
    if [[ -w /proc/1/fd/1 ]]; then echo "Crab Playground: $*" >/proc/1/fd/1; fi
}
trap 'progress "Setup failed. Check the server logs, then retry with --force-recreate. Keep the data volumes."' ERR
exec 9>"$state/demo.lock"
flock -n 9 || { echo "Playground setup is already running." >&2; exit 1; }
progress "Waiting for the local proxy"
for ((i=0; i<120; i++)); do
    if (echo > /dev/tcp/127.0.0.1/8080) 2>/dev/null; then break; fi
    sleep 1
done
if ((i == 120)); then
    progress "The local proxy did not become ready. Check the server logs for startup failures."
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

seed() {
    local name=$1 description=$2 url="$origin/git/$owner/$1.git"
    progress "Preparing $owner/$name"
    # Creation is idempotent only for this catalog placement. Never adopt
    # another repository or replace refs after an interrupted atomic push.
    if ! crab-server --config /etc/crab/server.toml repository create \
        --owner "$owner" --name "$name" --prefix "$owner/$name" \
        --description "$description" >"$work/create.log" 2>&1; then
        tail -10 "$work/create.log" >&2
        return 1
    fi
    for ((i=0; i<90; i++)); do
        if git ls-remote "$url" >"$work/refs" 2>/dev/null; then break; fi
        sleep 1
    done
    if ((i == 90)); then
        progress "$owner/$name did not become visible. Check storage and retry with --force-recreate."
        exit 1
    fi
    if [[ -s "$work/refs" ]]; then return; fi
    git init -q -b main "$work/$name"
    cd "$work/$name"
    git config user.name "Crab demo"
    git config user.email "demo@example.invalid"
    case "$name" in
        hello)
            printf '%s\n' '# Welcome to Crab' '' \
                'Open observations.csv to preview the data. Compare the sample branch with main to open a pull request.' \
                '' 'Use Issues to record a change, then merge the pull request and reload this page.' >README.md
            printf 'site,count\nHarbour,12\nReef,7\n' >observations.csv
            git add README.md observations.csv
            git commit -qm "Start a local field notebook"
            git switch -qc sample
            printf 'Lagoon,4\n' >>observations.csv
            git commit -qam "Include the lagoon observation"
            ;;
        datasets)
            printf '%s\n' '# Shore survey' '' 'Open survey.parquet in Data Studio. Compare total sightings by site using SQL.' \
                '' '    SELECT site, SUM(sightings) FROM data GROUP BY site ORDER BY site' \
                '' 'The CSV contains the same six observations. Can you find the busiest site?' >README.md
            cp "$samples/survey.csv" .
            git add .
            git commit -qm "Record morning and evening sightings"
            cp "$samples/survey.parquet" .
            git add .
            git commit -qm "Add a columnar copy of the survey"
            git switch -qc notes
            printf '\nEach row counts one visit. Repeat visits can include the same animals.\n' >>README.md
            git commit -qam "Clarify what a sighting means"
            ;;
        models)
            printf '%s\n' '# Tide classifier' '' 'Inspect classifier.safetensors, a tiny example weight matrix tracked with Git LFS.' \
                'Clone with Git LFS installed to get the weights. Compare the downloaded bytes with the SHA-256 in the pointer.' >README.md
            git lfs install --local >/dev/null
            git lfs track '*.safetensors' >/dev/null
            git add .
            git commit -qm "Document the example classifier and configure Git LFS"
            cp "$samples/classifier.safetensors" .
            git add .
            git commit -qm "Store classifier weights in Git LFS"
            ;;
        gallery)
            printf '%s\n' '# Tidal pools' '' 'Open lagoon.svg and use History to compare the two palettes.' >README.md
            sed 's/#ffe2ab/#c1d8f2/g;s/#fa754b/#fdf9dc/g' "$samples/lagoon.svg" >lagoon.svg
            git add .
            git commit -qm "Sketch the lagoon at dawn"
            cp "$samples/lagoon.svg" .
            git commit -qam "Warm the sky and sun at sunrise"
            ;;
    esac
    git push -q --atomic --all "$url"
}

owner=crab
if [[ ! -d "$samples" ]]; then
    # The checkout can still run against the published alpha.2 runtime,
    # which has Git but no LFS or fixtures. Drop when alpha.3 is the minimum.
    if [[ ! -f "$state/demo-created" ]]; then seed hello "Explore Git and data on your local Crab Server"; fi
    touch "$state/demo-created"
    exit 0
fi

snapshot="$state/playground.json"
if [[ -s "$snapshot" ]]; then owner=$(jq -er .owner "$snapshot"); fi
if [[ -f "$state/demo-pending" ]]; then
    owner=$(cat "$state/demo-pending")
elif [[ ${1:-} == replay ]]; then
    # Make a new namespace, leaving all edits, issues and forks intact.
    owner="crab-$(cut -c1-8 /proc/sys/kernel/random/uuid)"
    echo "$owner" >"$state/demo-pending"
fi
if [[ ! -s "$snapshot" || -f "$state/demo-pending" ]]; then
    seed hello "Explore Git and data on your local Crab Server"
    seed datasets "Query a shore survey in CSV and Parquet"
    seed models "Inspect a tiny model stored in Git LFS"
    seed gallery "Compare two versions of an illustration"
    id=$(curl -fsS "$origin/api/repos?owner=$owner&name=datasets" | jq -er '.repositories[0].id')
    # Stable request IDs make retries after either POST safe.
    post() {
        curl -fsS "$origin/api/repos/$owner/datasets/$1" -H "Origin: $origin" \
            -H "X-Crab-Repository-Id: $id" -H 'Content-Type: application/json' -d "$2" >/dev/null
    }
    post issues '{"request_id":"da4ce558-b404-4439-b515-4e1a9194ea8d","title":"Compare survey sites","body":"Use Data Studio to find the site with the highest total sightings. Share the result here."}'
    post pulls '{"request_id":"7546617f-eef6-47fe-888a-6f3bb6427d15","title":"Explain repeat sightings","body":"Review the survey notes before interpreting the totals.","base_ref":"refs/heads/main","head_ref":"refs/heads/notes"}'
fi
# Report the shared filesystem at startup without scanning repository contents.
read -r used available < <(df -Pk "$state" | awk 'END {print $3, $4}')
jq -n --arg owner "$owner" --arg version "$(crab-server --version)" \
    --argjson used "$used" --argjson available "$available" \
    '{owner:$owner,version:$version,used_kib:$used,free_kib:$available,started_at:now}' >"$snapshot.tmp"
mv "$snapshot.tmp" "$snapshot"
rm -f "$state/demo-pending"
touch "$state/demo-created"
progress "Ready. Open http://127.0.0.1:${CRAB_SERVER_PORT:-8788}/ to explore $owner/hello."
