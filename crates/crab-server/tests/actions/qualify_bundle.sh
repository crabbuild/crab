#!/usr/bin/env bash
# Test-only consumer of offline media. Install the verifying key separately.
set -euo pipefail
if [[ $# != 4 ]]; then
    echo "Usage: $0 TRUSTED_PUBLIC_KEY LOCAL_BASE_IMAGE PROBE_TAR DETACHED_SIGNATURE" >&2
    exit 2
fi
key=$1
probe=$(cd "$(dirname "$0")" && pwd -P)
image=$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$2")
[[ $image =~ ^sha256:[a-f0-9]{64}\ linux/(amd64|arm64)$ ]]
# Check the same private copy we later send to Docker. Never source a
# manifest or execute an installer from the supplied media before verification.
stage=$(mktemp -d "${TMPDIR:?set TMPDIR to the scratch volume}/actions.XXXXXXXX")
trap 'rm -f "$stage/probe.tar" "$stage/inputs.sha256"; rmdir "$stage"' EXIT
cp "$3" "$stage/probe.tar"
cp "$probe/inputs.sha256" "$stage/inputs.sha256"
catalog=$(shasum -a 256 <"$stage/inputs.sha256")
digest=$(shasum -a 256 <"$stage/probe.tar")
printf 'crab-actions-probe-v2\n%s\n%s\n%s\n' "$image" "${catalog%% *}" "${digest%% *}" |
    openssl dgst -sha256 -verify "$key" -signature "$4"
python3 "$probe/verify_catalog.py" "$stage/probe.tar" "$stage/inputs.sha256" "${image##*/}"
docker build --pull=false --network=none --build-arg BASE="${image%% *}" \
    -f Runsc.Dockerfile -t crab-runsc-probe - <"$stage/probe.tar"
