#!/usr/bin/env bash
# Run as root on the runner with the independent packaging receipt.
set -euo pipefail
if [[ $EUID != 0 || $# != 1 ]]; then
    echo "Usage: sudo $0 RELEASE_RECEIPT" >&2
    exit 2
fi
systemctl is-active --quiet crab-actions-runner
jq -e --slurp 'length == 2 and (.[0] | del(.["media.tar"], .["crab-actions.pyz"])) == .[1]' \
    "$1" /opt/crab-runner/receipt.json >/dev/null
server=(runuser -u crab-runner -- /opt/crab-runner/crab-server --config /etc/crab-runner/runner.toml)
"${server[@]}" healthcheck
"${server[@]}" cells capacity --json |
    jq -e '.admission | select(.actions_slots > 0 and .actions.instance == "standard-4") | {actions_slots, actions, max_active_cells}'
