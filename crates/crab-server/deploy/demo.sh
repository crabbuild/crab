#!/bin/bash
# Compose post_start can race both container setup and the proxy.
set -euo pipefail
trap 'echo "Demo setup failed. Check the server logs, then retry up with --force-recreate. Keep the data volumes." >&2' ERR
for ((i=0; i<120; i++)); do
    if (echo > /dev/tcp/127.0.0.1/8080) 2>/dev/null; then break; fi
    sleep 1
done
if ((i == 120)); then
    echo "The local proxy did not become ready. Check the server logs for startup failures." >&2
    exit 1
fi

marker=/var/lib/crab/server/demo-created
if [[ -f "$marker" ]]; then
    exit 0
fi

# Creation is idempotent for the same catalog identity. A different placement
# must fail rather than accepting a same-named repository as the demo.
crab-server --config /etc/crab/server.toml repository create \
    --owner crab --name hello --prefix crab/hello \
    --description "Explore Git and data on your local Crab Server" >/dev/null

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
url=http://127.0.0.1:8080/git/crab/hello.git
for ((i=0; i<90; i++)); do
    if git ls-remote "$url" >"$work/refs" 2>/dev/null; then break; fi
    sleep 1
done
if ((i == 90)); then
    echo "The demo repository did not become visible. Check storage and retry up with --force-recreate." >&2
    exit 1
fi
# An interrupted first run may already have published both branches.
if [[ ! -s "$work/refs" ]]; then
    git init -q -b main "$work/demo"
    cd "$work/demo"
    git config user.name "Crab demo"
    git config user.email "demo@example.invalid"
    printf '%s\n' '# Welcome to Crab' '' \
        'Open observations.csv to preview the data. Compare the sample branch with main to open a pull request.' \
        '' 'Use Issues to record a change, then merge the pull request and reload this page.' >README.md
    printf 'site,count\nHarbour,12\nReef,7\n' >observations.csv
    git add README.md observations.csv
    git commit -qm "Start a local field notebook"
    git switch -qc sample
    printf 'Lagoon,4\n' >>observations.csv
    git commit -qam "Include the lagoon observation"
    git push -q --atomic "$url" main sample
fi
touch "$marker"
