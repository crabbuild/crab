#!/bin/bash
# Signs the offline media for the commit of this checkout and copies it with a
# server binary into the VM. Usage: sign.sh <linux server binary> <name in the VM>
# Needs $CRAB_TRIALS/keys/{release,installer}.pem and release.pub. Never use production keys.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd)
. "$H/env.sh"
V=$CRAB_TRIALS
binary=$1 name=$2
cd "$(git -C "$H" rev-parse --show-toplevel)"
export TMPDIR=$V/run/tmp
mkdir -p "$TMPDIR"
umask 077
source=$(git rev-parse HEAD)
expires=$(( $(date +%s) + 86400*3 ))
# The manifests of the images `crab-runsc-probe` and `crab-probe-fence` in the VM.
runner=${RUNNER:-sha256:2d3e4c0385d8733d8973fbb121e4cd295d6b2239ac52e0af4375aae3e5b7ab98}
fence=${FENCE:-sha256:95d5e2f33d4dd3443768adc201d8da95c12f7678a6f1dc2afe6bce1e203ed06b}
rm -f "$V/media/catalog.json" "$V/media/catalog.sig"
python3 -B crab/scripts/release/verify_actions_catalog.py "$V/media" --prepare --source "$source" \
  --platform linux/arm64 --runner-manifest $runner --fence-manifest $fence \
  --image $runner --fence-image $fence --expires $expires > "$V/run/catalog.json"
mv "$V/run/catalog.json" "$V/media/catalog.json"
openssl pkeyutl -sign -rawin -inkey "$V/keys/release.pem" -in "$V/media/catalog.json" -out "$V/media/catalog.sig"
rm -rf "$V/release"
python3 -B crab/scripts/release/package_actions.py "$V/media" --output "$V/release" \
  --key "$V/keys/release.pub" --source "$source" --platform linux/arm64 > "$V/run/receipt.json"
openssl pkeyutl -sign -rawin -inkey "$V/keys/installer.pem" -in "$V/release/crab-actions.pyz" -out "$V/release/installer.sig"
"$H/vm.sh" 'cat > ~/media/catalog.json' < "$V/media/catalog.json"
"$H/vm.sh" 'cat > ~/media/catalog.sig' < "$V/media/catalog.sig"
"$H/vm.sh" 'cat > ~/receipt.json' < "$V/run/receipt.json"
"$H/vm.sh" "cat > ~/$name && chmod +x ~/$name && ls -la ~/$name" < "$binary"
echo "signed $source"
