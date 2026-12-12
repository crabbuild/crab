#!/bin/bash
set -euo pipefail
umask 077

state=/var/lib/crab/server
config="$state/server.toml"
printf '%s' "$CRAB_SERVER_CONFIG" > "$config"
printf '%s' "$CRAB_STATE_KEY" > "$state/state-key"
# The management CLI concatenates the PEM certificate and private key.
printf '%s\n' "$CRAB_PEER_CA" > "$state/peer-ca.crt"
printf '%s\n' "$CRAB_PEER_CERTIFICATE" > "$state/peer.crt"
printf '%s\n' "$CRAB_PEER_PRIVATE_KEY" > "$state/peer.key"
if [[ -n "${CRAB_IDENTITY_CLIENT_SECRET+set}" ]]; then
    printf '%s' "$CRAB_IDENTITY_CLIENT_SECRET" > "$state/identity-client-secret"
fi
if [[ -n "${CRAB_SCIM_TOKEN+set}" ]]; then
    printf '%s' "$CRAB_SCIM_TOKEN" > "$state/scim-token"
fi
unset CRAB_IDENTITY_CLIENT_SECRET CRAB_SCIM_TOKEN
initialize="$CRAB_STORAGE_INITIALIZED"
organization_id="${CRAB_ORGANIZATION_ID:-}"
organization_input="${CRAB_ORGANIZATION_INPUT:-}"
unset CRAB_ORGANIZATION_ID CRAB_ORGANIZATION_INPUT
unset CRAB_SERVER_CONFIG CRAB_STATE_KEY CRAB_PEER_CA CRAB_PEER_CERTIFICATE CRAB_PEER_PRIVATE_KEY CRAB_STORAGE_INITIALIZED

crab() {
    /usr/local/bin/crab-server --config "$config" "$@"
}

children=()
cleanup() {
    trap - EXIT TERM INT
    kill -TERM "${children[@]}" 2>/dev/null || true
    wait "${children[@]}" 2>/dev/null || true
}
trap cleanup EXIT
trap 'cleanup; exit 0' TERM INT

/usr/local/bin/crab-server --config "$config" serve &
children+=("$!")
ready=false
for ((attempt = 0; attempt < 120; attempt++)); do
    if readiness_error=$(crab healthcheck --liveness 2>&1); then
        ready=true
        break
    fi
    if ! kill -0 "${children[0]}" 2>/dev/null; then
        wait "${children[0]}"
        exit 1
    fi
    sleep 1
done
if [[ "$ready" != true ]]; then
    printf 'Crab management listener did not become live. %s\n' "$readiness_error" >&2
    exit 1
fi

# First deployment owns a new storage root. Replacements require explicit operator
# preparation when persistent formats change.
case "$initialize" in
    false)
        crab cells initialize-directory >/dev/null
        crab cells prepare-security-audit >/dev/null
        crab accounts prepare-security-audit >/dev/null
        crab accounts prepare-credentials >/dev/null
        if [[ -n "$organization_id" ]]; then
            # Retries use the same organization UUID and qualified first owner.
            printf '%s' "$organization_input" | crab cells bootstrap-organization \
                --organization "$organization_id" --input-file /dev/stdin >/dev/null
        fi
        ;;
    true) ;;
    *) echo "Invalid Crab storage initialization state." >&2; exit 1 ;;
esac
crab team-preflight

/usr/local/bin/caddy run --config /etc/crab/container.Caddyfile --adapter caddyfile &
children+=("$!")
wait -n "${children[@]}"
