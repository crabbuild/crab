#!/bin/bash
# Runs the planner tests of this checkout. Usage: run.sh [filter…]
# The survey reads other projects:
#   SURVEY=/path/one:/path/two DEFS=/path/with/action/definitions run.sh survey --ignored --nocapture
set -euo pipefail
cd "$(dirname "$0")"
# Same versions as the server. Cargo drops the packages that this crate does not use.
cp ../../../../../../Cargo.lock Cargo.lock
RUST_MIN_STACK=8388608 cargo test --message-format short -- "$@"
