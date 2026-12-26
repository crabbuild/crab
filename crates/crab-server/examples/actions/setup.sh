#!/usr/bin/env bash
# Run inside the disposable VM from local.sh, with its private Docker daemon.
set -euo pipefail
[[ $(hostname) == lima-crab-actions-demo && $PWD == "$HOME/demo" ]] || {
    echo "Run local.sh from the checkout to create the demo VM." >&2
    exit 1
}
umask 077
source_dir=$HOME/source
server=$source_dir/crates/crab-server
example=$server/examples/actions
verify=$source_dir/crab/scripts/release/verify_actions_catalog.py
revision=$1
mkdir media cells approvals
case $(uname -m) in
    aarch64) arch=arm64 ;;
    x86_64) arch=x64 ;;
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
    docker build --target "$image" --provenance=false --sbom=false -f "$example/Dockerfile" \
        --output "type=oci,dest=$image.tar,compression=gzip" media
done
mv runner.tar fence.tar media/
manifest() {
    tar -xOf "media/$1.tar" index.json | jq -er '.manifests | select(length == 1) | .[0].digest'
}
runner=$(manifest runner)
fence=$(manifest fence)
platform=$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}')
expires=$(date -d '+7 days' +%s)
openssl genpkey -algorithm ED25519 -out release.pem
openssl pkey -in release.pem -pubout -out release.pub
python3 -B "$verify" media --source "$revision" --platform "$platform" --prepare \
    --runner-manifest "$runner" --image "$runner" --fence-manifest "$fence" --fence-image "$fence" \
    --expires "$expires" >media/catalog.json
openssl pkeyutl -sign -rawin -inkey release.pem -in media/catalog.json -out media/catalog.sig
rm release.pem
python3 -B "$verify" media --source "$revision" --platform "$platform" --key release.pub \
    --install-socket /var/run/docker.sock >receipt.json

# Use a private bucket. Neither the storage credentials nor the management port
# leave the guest, and the runner never sees the server's environment.
access=$(openssl rand -hex 9)
secret=$(openssl rand -hex 20)
printf 'RUSTFS_ACCESS_KEY=%s\nRUSTFS_SECRET_KEY=%s\n' "$access" "$secret" >rustfs.env
rustfs=$(awk '$1=="image:" && $2 ~ /^ghcr.io\/rustfs\// {print $2;exit}' "$server/deploy/compose.quickstart.yaml")
docker run -d --restart unless-stopped --name demo-store --env-file rustfs.env \
    -e RUSTFS_CONSOLE_ENABLE=false -e RUSTFS_OBS_LOG_DIRECTORY=/data/logs \
    -v demo-data:/data -p 127.0.0.1:19000:9000 "$rustfs"
endpoint=http://127.0.0.1:19000
curl -fsS --retry 30 --retry-delay 1 --retry-all-errors -o /dev/null "$endpoint/health/ready"
printf 'user = "%s:%s"\n' "$access" "$secret" |
    curl -q -fsS --config - --aws-sigv4 aws:amz:us-east-1:s3 -X PUT "$endpoint/crab-actions-demo"
cat >server.env <<EOF
AWS_ACCESS_KEY_ID=$access
AWS_SECRET_ACCESS_KEY=$secret
AWS_REGION=us-east-1
AWS_ENDPOINT_URL_S3=$endpoint
AWS_ALLOW_HTTP=true
AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false
AWS_EC2_METADATA_DISABLED=true
EOF
openssl req -x509 -nodes -newkey ed25519 -keyout ca.key -out ca.crt -subj /CN=Local \
    -addext basicConstraints=critical,CA:TRUE -addext keyUsage=critical,keyCertSign,cRLSign -days 8
openssl req -new -newkey ed25519 -nodes -keyout peer.key -out peer.csr -subj /CN=localhost
openssl x509 -req -in peer.csr -CA ca.crt -CAkey ca.key -CAcreateserial -out peer.crt -days 8 \
    -extfile <(printf '%s\n' 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
        'extendedKeyUsage=serverAuth,clientAuth' 'keyUsage=critical,digitalSignature')
rm ca.key
cat >server.toml <<EOF
listen = "127.0.0.1:19140"
management_listen = "127.0.0.1:19141"
[storage]
url = "s3://crab-actions-demo/demo"
[cells]
durability = "object"
data_dir = "$PWD/cells"
local_disk_limit_bytes = 21474836480
peer_advertise = "https://127.0.0.1:19141"
peer_certificate = "$PWD/peer.crt"
peer_private_key = "$PWD/peer.key"
peer_ca = "$PWD/ca.crt"
EOF
admin() {
    ./crab-server --config "$PWD/server.toml" "$@"
}
admin cells runtime | jq -e --arg rev "$revision" '.build.source_revision == $rev' >/dev/null || {
    echo "Expected a crab-server build of $revision" >&2
    exit 1
}
(
    set -a
    # Credentials are generated only in the guest.
    # shellcheck source=/dev/null
    source server.env
    admin repository create --owner crab --name actions-demo --prefix crab/actions-demo >/dev/null
)

sudo tee /etc/systemd/system/crab-demo.service >/dev/null <<EOF
[Unit]
After=docker.service
Requires=docker.service
[Service]
User=$USER
SupplementaryGroups=docker
WorkingDirectory=$PWD
EnvironmentFile=$PWD/server.env
ExecStartPre=/usr/bin/curl -fsS --retry 30 --retry-delay 1 --retry-all-errors -o /dev/null $endpoint/health/ready
ExecStart=$PWD/crab-server --config $PWD/server.toml serve
Restart=on-failure
RestartSec=10
UMask=0077
[Install]
WantedBy=multi-user.target
EOF
sudo systemctl daemon-reload
sudo systemctl enable --now crab-demo
ready() {
    for _ in {1..60}; do
        if admin healthcheck >/dev/null 2>&1; then return; fi
        sleep 1
    done
    admin healthcheck
}
ready
admin cells initialize-directory >/dev/null
python3 "$example/demo.py" enroll
sudo systemctl restart crab-demo
ready
python3 "$example/demo.py" verify
