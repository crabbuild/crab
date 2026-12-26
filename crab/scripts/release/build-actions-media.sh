#!/usr/bin/env bash
# Build the unsigned candidate on the native Linux architecture.
set -euo pipefail
if [[ $# != 3 || ! $1 =~ ^[0-9a-f]{40}$ || ! $2 =~ ^[0-9]+$ ]]; then
    echo "Usage: $0 SOURCE_SHA EXPIRES_UNIX NEW_DIRECTORY" >&2
    exit 2
fi
revision=$1
expires=$2
root=$(cd "$(dirname "$0")/../../.." && pwd)
server=$root/crates/crab-server
example=$server/examples/actions
verify=$root/crab/scripts/release/verify_actions_catalog.py
mkdir "$3"
cd "$3"
mkdir media
case $(uname -m) in
    aarch64) arch=arm64 ;;
    x86_64) arch=x64 ;;
    *) echo 'Unsupported Linux architecture' >&2; exit 1 ;;
esac

# Use the same action sources, Node versions and installer as the Linux probes.
cp "$server/tests/actions/install_inputs.sh" media/
while read -r digest file; do
    case $file in
        node-*-linux-"$arch".tar.gz)
            version=${file#node-}
            url="https://nodejs.org/dist/${version%%-*}/$file" ;;
        node-*) continue ;;
        *)
            name=${file%-*}
            commit=${file##*-}
            url="https://codeload.github.com/actions/$name/tar.gz/${commit%.tar.gz}" ;;
    esac
    curl -fsSL --retry 3 "$url" -o "media/$file"
    echo "$digest  $file" >>media/archives.sha256
done <"$server/tests/actions/inputs.sha256"
(cd media && sha256sum --strict -c archives.sha256)

for image in fence runner; do
    docker buildx build --target "$image" --provenance=false --sbom=false -f "$example/Dockerfile" \
        --output "type=oci,dest=$image.tar,compression=gzip" media
done
mv runner.tar fence.tar media/
manifest() {
    tar -xOf "media/$1.tar" index.json | jq -er '.manifests | select(length == 1) | .[0].digest'
}
runner=$(manifest runner)
fence=$(manifest fence)
platform=$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}')
python3 -B "$verify" media --source "$revision" --platform "$platform" --prepare \
    --runner-manifest "$runner" --image "$runner" --fence-manifest "$fence" --fence-image "$fence" \
    --expires "$expires" >media/catalog.json
