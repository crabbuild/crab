#!/usr/bin/env bash
# Build the unsigned candidate on the native Linux architecture.
set -euo pipefail
if [[ ($# != 3 && ($# != 4 || $4 != --linux-ci)) || ! $1 =~ ^[0-9a-f]{40}$ || ! $2 =~ ^[0-9]+$ ]]; then
    echo "Usage: $0 SOURCE_SHA EXPIRES_UNIX NEW_DIRECTORY [--linux-ci]" >&2
    exit 2
fi
revision=$1
expires=$2
root=$(cd "$(dirname "$0")/../../.." && pwd)
server=$root/crates/crab-server
example=$server/examples/actions
verify=$root/crab/scripts/release/verify_actions_catalog.py
platform=$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}')
if [[ $# == 4 ]]; then
    [[ $platform == linux/amd64 && $(uname -m) == x86_64 ]] || {
        echo "Linux CI requires a native AMD64 build host and daemon" >&2
        exit 1
    }
    if [[ $(git -C "$root" rev-parse HEAD) != "$revision" ]] || ! git -C "$root" diff --quiet HEAD --; then
        echo "Linux CI requires a clean checkout of $revision" >&2
        exit 1
    fi
fi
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

build() {
    docker buildx build --platform "$platform" --target "$1" --provenance=false --sbom=false \
        -f "$example/$2" --output "type=oci,dest=$1.tar,compression=gzip" "$3"
}
build fence Dockerfile media
if [[ $# == 4 ]]; then
    mkdir source context
    trap 'rm -rf source context cargo npm' EXIT
    git -C "$root" archive "$revision" | tar -xf - -C source
    bash source/crab/scripts/release/prepare-actions-ci.sh
    rm -rf cargo npm source
    mv media context/actions
    build runner ci.Dockerfile context
    mv context/actions media
    rm -rf context
else
    build runner Dockerfile media
fi
mv runner.tar fence.tar media/
manifest() {
    tar -xOf "media/$1.tar" index.json | jq -er '.manifests | select(length == 1) | .[0].digest'
}
runner=$(manifest runner)
fence=$(manifest fence)
if [[ $# == 4 ]]; then
    # Test the archived bytes without mounting the checkout or sharing host credentials.
    docker image load --input media/runner.tar
    git -C "$root" archive "$revision" | docker run --rm -i --network none --pull never \
        "$runner" /usr/bin/prlimit --nproc=400:400 -- bash -c "$(cat "$root/crab/scripts/release/check-actions-ci.sh")"
fi
python3 -B "$verify" media --source "$revision" --platform "$platform" --prepare \
    --runner-manifest "$runner" --image "$runner" --fence-manifest "$fence" --fence-image "$fence" \
    --expires "$expires" >media/catalog.json
