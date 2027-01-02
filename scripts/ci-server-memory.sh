#!/usr/bin/env bash
# Only the disposable GitHub VM owns this swap file and its lifetime.
set -euo pipefail
[[ ${RUNNER_ENVIRONMENT:-} == github-hosted && ${RUNNER_OS:-} == Linux ]] || exit 0

free -h
df -h "$RUNNER_TEMP"
# The server test binary builds in one compiler process even with -j 1.
# Keep 14 GiB available for Cargo artifacts, containers and RustFS fixtures.
memory=$(awk '/^(MemTotal|SwapTotal):/ { kb += $2 } END { print int(kb / 1024) }' /proc/meminfo)
available=$(df -Pm "$RUNNER_TEMP" | awk 'NR == 2 { print $4 }')
size=$((24 * 1024 - memory))
if (( size > 8192 )); then size=8192; fi
if (( size > available - 14 * 1024 )); then size=$((available - 14 * 1024)); fi
if (( size < 256 )); then exit 0; fi

swap=$(sudo mktemp "$RUNNER_TEMP/crab-server-swap.XXXXXXXX")
sudo fallocate -l "${size}M" "$swap"
sudo mkswap "$swap"
sudo swapon "$swap"
free -h
