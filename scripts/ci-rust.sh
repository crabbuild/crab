#!/usr/bin/env bash
# The workflow selects the same toolchain for this check and all later Cargo steps.
set -euo pipefail

if [[ "$RUNNER_ENVIRONMENT" == github-hosted ]]; then
    rustup toolchain install "$RUSTUP_TOOLCHAIN" --profile minimal \
        --component rustfmt,clippy --no-self-update
fi

for tool in rustc cargo; do
    version="$("$tool" --version)"
    echo "$version"
    if [[ "$version" != "$tool $RUSTUP_TOOLCHAIN "* ]]; then
        echo "Expected $tool $RUSTUP_TOOLCHAIN on $RUNNER_ENVIRONMENT" >&2
        exit 1
    fi
done
cargo fmt --version
cargo clippy --version
