#!/usr/bin/env bash
set -euo pipefail

# Reuse the server builds from the browser and HTTP contracts. Workspace
# feature unification otherwise recompiles both. Run both groups even if one
# fails, as with a single --no-fail-fast invocation. VFS owns a separate job.
status=0
cargo test -j 1 -p crab-server --locked --no-fail-fast -- --test-threads=2 || status=$?
cargo test --workspace --exclude crab-server --exclude crab-vfs --locked --no-fail-fast -- --test-threads=2 || status=$?
exit "$status"
