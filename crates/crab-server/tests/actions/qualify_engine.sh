#!/usr/bin/env bash
# Isolated engine experiment only. Docker supplies the test environment outside Crab.
set -euo pipefail
if [[ $# != 3 ]]; then
    echo "Usage: $0 LOCAL_LINUX_IMAGE SCRATCH_DIRECTORY INPUT_DIRECTORY" >&2
    exit 2
fi

image=$(docker image inspect --format '{{.Id}}' "$1")
arch=$(docker image inspect --format '{{.Architecture}}' "$image")
scratch=$(cd "$2" && pwd -P)
probe=$(cd "$(dirname "$0")" && pwd -P)
inputs=$(cd "$3" && pwd -P)
export TMPDIR="$scratch" GOPATH="$scratch/go" GOCACHE="$scratch/go-build"
export GOTOOLCHAIN=go1.26.11 GOWORK=off

# Include admission failures in this run's evidence even when reusing the Go cache.
qualify() {
    if ! docker info --format '{{json .Runtimes}}' | jq -e 'has("runsc")' >/dev/null; then
        echo "This probe requires a Docker daemon with runsc registered." >&2
        return 1
    fi
    case "$arch" in
        amd64) node_arch=x64 ;;
        arm64) node_arch=arm64 ;;
        *) echo "Unsupported Linux architecture: $arch" >&2; exit 1 ;;
    esac
    # Resolve all inputs before building. No action or Node downloads at runtime.
    archives=()
    : > "$scratch/archives.sha256"
    while read -r digest file; do
        if [[ $file == node-* && $file != *-linux-"$node_arch".tar.gz ]]; then continue; fi
        (cd "$inputs" && printf '%s  %s\n' "$digest" "$file" | shasum -a 256 -c -)
        printf '%s  %s\n' "$digest" "$file" >> "$scratch/archives.sha256"
        archives+=("$file")
    done < "$probe/inputs.sha256"

    # Use the upstream release's dependency graph without adding it to the server.
    cd "$scratch"
    module=github.com/nektos/act@v0.2.99
    sum='h1:ge3mREx5jgi+wIulPotmJ7fJfMVma6MGxSCyv/lPKkA='
    src=$(go mod download -json "$module" | jq -er --arg sum "$sum" 'select(.Sum == $sum) | .Dir')
    cd "$src"
    CGO_ENABLED=0 GOOS=linux GOARCH="$arch" go test -mod=readonly -c -o "$scratch/engine.test" "$probe"/*_test.go

    # act host mode runs inside the disposable filesystem with no host workspace or socket.
    printf '%s %s %s linux/%s %s\n' "$module" "$sum" "$(go env GOVERSION)" "$arch" "$image"
    (cd "$probe" && shasum -a 256 ./*_test.go ./*.yml inputs.sha256 Runsc.Dockerfile install_inputs.sh)
    # Freeze the original mixed-OS workflow even as the repository's CI evolves.
    git -C "$probe" cat-file blob 0167e4c100f045ac3d98d4e06e4f42b7a8ea783f > "$scratch/workflow-native.yml"
    (cd "$scratch" && shasum -a 256 engine.test workflow-native.yml)
    # Reuse precisely the tested files as the offline Cellar image build context.
    COPYFILE_DISABLE=1 tar -cf "$scratch/probe.tar" -C "$scratch" engine.test workflow-native.yml archives.sha256 \
        -C "$probe" Runsc.Dockerfile install_inputs.sh -C "$inputs" "${archives[@]}"
    (cd "$scratch" && shasum -a 256 probe.tar)
    docker run --runtime=runsc --rm -i --pull=never --network=none --read-only --user 65534:65534 \
        --cap-drop=ALL --security-opt=no-new-privileges --pids-limit=64 \
        --cpus=1 --memory=1g --tmpfs /probe:exec,size=512m,mode=1777 \
        --entrypoint /bin/sh "$image" -ec '
            cd /probe
            test "$(id -u)" = 65534
            test ! -S /var/run/docker.sock
            test "$(df -B1 --output=size . | tail -1)" -eq 536870912
            tar -xf -
            sh install_inputs.sh
            exec env -i PATH=/probe/runtime/bin:/usr/bin:/bin HOME=/probe TMPDIR=/probe \
                npm_config_offline=true ./engine.test -test.v -test.timeout=60s
        ' < "$scratch/probe.tar"
}
qualify 2>&1 | tee "$scratch/engine.log"
