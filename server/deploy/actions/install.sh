#!/usr/bin/env bash
# Install on a fresh runner. Activation is separate so peers can enroll together.
set -euo pipefail
umask 077
if [[ $EUID != 0 || $# != 3 || ! $2 =~ ^[0-9a-f]{40}$ || ! $3 =~ ^[0-9a-f]{64}$ ]]; then
    echo "Usage: sudo $0 TRANSFER_DIRECTORY SOURCE_SHA SERVER_SHA256" >&2
    exit 2
fi
case $(uname -m) in
    aarch64) platform=linux/arm64 ;;
    x86_64) platform=linux/amd64 ;;
    *) echo "Unsupported runner architecture" >&2; exit 1 ;;
esac
exec 9>/run/crab-runner-install.lock
flock -n 9
dest=/opt/crab-runner
unit=/etc/systemd/system/crab-actions-runner.service
trust=/etc/crab-runner
if [[ -e $dest || -L $dest || -e $unit || -L $unit ]] || systemctl is-active --quiet crab-actions-runner; then
    echo "Provision a new host. Drain existing peers before replacement." >&2
    exit 1
fi
getent passwd crab-runner >/dev/null
getent group docker >/dev/null
stage=$(mktemp -d /opt/.crab-runner.XXXXXXXX)
trap 'rm -rf "$stage"' EXIT
# Authenticate immutable private copies before executing anything from the transfer.
install -m 755 "$1/crab-server" "$stage/crab-server"
echo "$3  $stage/crab-server" | sha256sum --check -
install -m 600 "$1/crab-actions.pyz" "$stage/installer.pyz"
openssl pkeyutl -verify -pubin -inkey "$trust/installer.pub" -rawin \
    -in "$stage/installer.pyz" -sigfile "$1/installer.sig"
python3 -I "$stage/installer.pyz" "$1/media.tar" --key "$trust/release.pub" \
    --source "$2" --platform "$platform" --unpack-to "$stage/media" \
    --install-socket /var/run/docker.sock > "$stage/receipt.json"
install -m 644 "$stage/media/catalog.json" "$stage/media/catalog.sig" "$stage/"
rm -rf "${stage:?}/media" "$stage/installer.pyz"
chmod 755 "$stage"
runuser -u crab-runner -- "$stage/crab-server" --config "$trust/runner.toml" cells runtime |
    jq -e --arg source "$2" '.build.source_revision == $source' >/dev/null
python3 -I - "$trust/runner.toml" "$stage/receipt.json" "$2" <<'PYTHON'
import json
import sys
import tomllib

with open(sys.argv[1], "rb") as file:
    config = tomllib.load(file)["cells"]["actions_executor"]
with open(sys.argv[2]) as file:
    receipt = json.load(file)
if (config.get("placement", "local") != "local" or config["server_source"] != sys.argv[3]
        or config["release_key"] != receipt["release_key"]
        or config["catalog"] != "/opt/crab-runner/catalog.json"
        or config["catalog_signature"] != "/opt/crab-runner/catalog.sig"):
    sys.exit("runner.toml must enroll the installed local release")
PYTHON
mv -T "$stage" "$dest"
install -m 644 "$(dirname "$0")/crab-actions-runner.service" "$unit"
systemctl daemon-reload
cat "$dest/receipt.json"
