#!/usr/bin/env bash
# Push and clone through a CLI image against a throwaway RustFS store.
set -euo pipefail

image="${1:?usage: smoke.sh IMAGE}"
rustfs=ghcr.io/rustfs/rustfs:1.0.0-glibc@sha256:bffcab0c9d647aab0055d1c69d340b202d0909966b385932d4ead1aeb7602858
aws=public.ecr.aws/aws-cli/aws-cli:2.27.41@sha256:1c2d7a51b1ff4f460bc3f1e1ee46a6cef47c7429ad9089ef99012a95e472a1a5
name="crab-cli-smoke-$$"

cleanup() {
    docker rm --force "$name-rustfs" >/dev/null 2>&1 || true
    docker volume rm "$name-work" >/dev/null 2>&1 || true
    docker network rm "$name" >/dev/null 2>&1 || true
}
trap cleanup EXIT

storage=(
    -e AWS_ACCESS_KEY_ID=crab-smoke-access
    -e AWS_SECRET_ACCESS_KEY=crab-smoke-secret-key
    -e AWS_REGION=us-east-1
    -e AWS_ENDPOINT_URL=http://rustfs:9000
    -e AWS_ALLOW_HTTP=true
    -e AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false
)

docker network create "$name" >/dev/null
docker volume create "$name-work" >/dev/null
docker run --detach --name "$name-rustfs" --network "$name" --network-alias rustfs \
    -e RUSTFS_ACCESS_KEY=crab-smoke-access -e RUSTFS_SECRET_KEY=crab-smoke-secret-key \
    -e RUSTFS_CONSOLE_ENABLE=false "$rustfs" >/dev/null
for _ in $(seq 60); do
    docker exec "$name-rustfs" curl --fail --silent http://127.0.0.1:9000/health/ready >/dev/null 2>&1 && break
    sleep 1
done
docker run --rm --network "$name" "${storage[@]}" -e AWS_PAGER= "$aws" \
    --endpoint-url http://rustfs:9000 s3api create-bucket --bucket crab-smoke >/dev/null

run() {
    docker run --rm --network "$name" --volume "$name-work:/work" "${storage[@]}" \
        -e GIT_AUTHOR_NAME=smoke -e GIT_AUTHOR_EMAIL=smoke@example.invalid \
        -e GIT_COMMITTER_NAME=smoke -e GIT_COMMITTER_EMAIL=smoke@example.invalid \
        --entrypoint bash "$image" -euc "$1"
}

# A tracked 8 MiB file must travel as a pointer and hydrate byte-identically.
run 'git init --quiet --initial-branch main
     echo "hello from the crab image" > README.md
     head -c 8388608 /dev/urandom > model.bin
     crab configure s3://crab-smoke/demo
     git add .
     git commit --quiet --message "Initial commit"
     git cat-file blob HEAD:model.bin | head -1 | grep -q "^version https://crab.build/spec/"
     git push --quiet --set-upstream origin main
     sha256sum model.bin README.md > .git/expected.sha256'
run 'git clone --quiet crab://crab-smoke/demo /tmp/copy
     cd /tmp/copy
     crab hydrate --all >/dev/null
     sha256sum --check /work/.git/expected.sha256'
# Exercise the system LFS filters independently of Crab's own pointer driver.
run 'cd /tmp
     git init --quiet --initial-branch main --bare origin.git
     git clone --quiet origin.git writer
     cd writer
     git lfs track "*.bin"
     head -c 1048576 /dev/urandom > example.bin
     git add .gitattributes example.bin
     git commit --quiet -m "Store an LFS object"
     git lfs pointer --check --stdin < <(git show HEAD:example.bin)
     git push --quiet origin main
     cd ..
     git clone --quiet origin.git reader
     cmp writer/example.bin reader/example.bin'
echo "Round trip through $image succeeded."
