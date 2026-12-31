#!/usr/bin/env bash
# Run in the new candidate directory, with a clean archive of the approved tree.
set -euo pipefail
work=$PWD
mkdir -p context/downloads context/seed/{cargo/{registry,git},npm}
while read -r digest url; do
    file=${url##*/}
    curl -fsSL --retry 3 "$url" -o "context/downloads/$file"
    echo "$digest  $file" >>context/downloads/checksums
done <source/crab/scripts/release/ci-amd64.sha256
(cd context/downloads && sha256sum --strict -c checksums)

# Only pass fresh dependency stores to BuildKit. A developer home can include
# credentials, unrelated repositories and executable configuration.
cd source
CARGO_HOME="$work/cargo" CARGO_NET_GIT_FETCH_WITH_CLI=true GIT_TERMINAL_PROMPT=0 cargo fetch --locked
for package in packages/ui packages/web crates/crab-server/tests/actions/language; do
    npm ci --prefix "$package" --cache "$work/npm" --ignore-scripts --no-fund --no-audit
done
cd "$work"
mv cargo/registry/{index,cache} context/seed/cargo/registry/
mv cargo/git/db context/seed/cargo/git/
mv npm/_cacache context/seed/npm/
