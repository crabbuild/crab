#!/usr/bin/env bash
# Run only on an idle, disposable qualification VM with the offline probe image.
set -euo pipefail
containers=$(docker ps -aq)
[[ -z $containers ]]
[[ $(docker info --format '{{json .Runtimes.runsc.Args}}') == '["--overlay2=root:self,size=134217728"]' ]]
image=$(docker image inspect --format '{{.Id}}' crab-runsc-probe)
echo "Qualifying $image"
id=
cleanup() {
    if [[ -n $id ]]; then
        docker stop -t 1 "$id" >/dev/null
        docker rm "$id" >/dev/null
        id=
    fi
}
trap cleanup EXIT
probe() {
    local name=$1 pids=$2 code=$3 state
    id=$(docker create --runtime runsc --network none --pull never --cpus 0.25 \
        --memory 1g --memory-swap 1g --pids-limit "$pids" --cap-drop ALL \
        --security-opt=no-new-privileges --entrypoint /probe/runtime/bin/node "$image" -e "$code" "$name")
    docker start "$id" >/dev/null
    for _ in {1..60}; do
        [[ $(docker inspect --format '{{.State.Running}}' "$id") == false ]] && break
        sleep 1
    done
    state=$(docker inspect --format '{{.State.Status}} {{.State.ExitCode}} {{.State.OOMKilled}}' "$id")
    echo "$name $state"
    docker logs "$id"
    if [[ $name == memory ]]; then
        [[ $state == 'exited 137 true' ]]
    else
        [[ $state == 'exited 0 false' ]]
    fi
    cleanup
}

probe memory 1024 '
const pages = [];
for (let i = 1; i <= 272; ++i) {
    pages.push(Buffer.alloc(4 * 1024 * 1024, 7));
    if (i % 32 === 0) console.log(i * 4, "MiB");
}'

# Keep memory and load fixed. A failure in both runs is inconclusive.
children='
const children = [];
const spawn = require("node:child_process").spawn;
let refused;
try {
    for (let i = 0; i < 65; ++i) {
        const child = spawn("/bin/sleep", ["30"], {stdio: "ignore"});
        child.on("error", err => { refused = err.code; });
        if (!child.pid) break;
        children.push(child);
    }
} catch (err) {
    refused = err.code;
}
console.log("children", children.length);
for (const child of children) child.kill();
process.on("beforeExit", () => {
    console.log("refused", refused);
    const limited = children.length > 0 && children.length < 64 && ["ENOMEM", "EAGAIN"].includes(refused);
    if (process.argv[1] === "control" ? children.length !== 65 || refused : !limited) process.exitCode = 1;
});'
probe control 256 "$children"
probe limited 64 "$children"
