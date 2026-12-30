#!/usr/bin/env bash
# Provision only a new, disposable VM. Never install a runtime on the host daemon.
set -euo pipefail
vm=crab-actions-demo
if [[ $# == 2 && -f $1 && $2 =~ ^[0-9a-f]{40}$ ]]; then
    binary=$(cd "$(dirname "$1")" && pwd)/$(basename "$1")
elif [[ $# != 0 ]]; then
    echo "Usage: $0 [LINUX_BINARY FULL_GIT_SHA]" >&2
    exit 2
fi
cd "$(dirname "$0")/../../../.."
revision=${2:-$(git rev-parse HEAD)}
if (echo >/dev/tcp/127.0.0.1/19140) 2>/dev/null; then
    echo "Local port 19140 is already in use." >&2
    exit 1
fi

limactl create --tty=false --name="$vm" --cpus=4 --memory=20 --disk=128 \
    --mount-none --containerd=none --set='.portForwards = [
        {"guestPort":19140,"hostPort":19140,"hostIP":"127.0.0.1","proto":"tcp"},
        {"guestPortRange":[1,65535],"ignore":true,"proto":"any"}
    ]' template:ubuntu-24.04
limactl start --tty=false "$vm"
guest() {
    limactl shell --workdir / "$vm" "$@"
}

# Archive committed files only. In particular, do not copy .git or local credentials.
git archive HEAD Cargo.toml Cargo.lock .dockerignore crates crab vendor/nfs3_server \
    packages/desktop/agent packages/ui packages/web/crab.optimized.svg |
    guest bash -ec 'cd; mkdir source; tar xf - -C source; mkdir -m 700 demo'
if [[ $# == 2 ]]; then
    limactl copy "$binary" "$vm:demo/crab-server"
fi
guest bash -se -- "$revision" <<'GUEST'
set -euo pipefail
cd "$HOME"
# Lima syncs the guest to the host. A competing NTP clock can jump past a Cellar lease.
sudo timedatectl set-ntp false
curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o docker.asc
fingerprint=$(gpg --show-keys --with-colons docker.asc | awk -F: '$1=="fpr" {print $10;exit}')
test "$fingerprint" = 9DC858229FC7DD38854AE2D88D81803C0EBFCD88
sudo install -m 644 docker.asc /etc/apt/keyrings/docker.asc
echo "deb [signed-by=/etc/apt/keyrings/docker.asc] https://download.docker.com/linux/ubuntu noble stable" |
    sudo tee /etc/apt/sources.list.d/docker.list >/dev/null
sudo apt-get update -qq
sudo DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
    docker-ce docker-ce-cli containerd.io docker-buildx-plugin git jq

case $(uname -m) in
    aarch64) digest=6e93280ae22421526288dee45e6b034d5c31a807759392f781e6de932c14cd857563506e1b3d70fe1777bce9720763048f14459619e4f6fe8c96522fe907c5cb ;;
    x86_64) digest=d210c3ad2b3f05310d884e153e9a6fedd96b4a243e7756d8f5ae40137f380633a7b0c5189e62ec09fe0f9ac7f4453abd043e727abb185903e2837459851f3c59 ;;
    *) echo "Unsupported guest architecture" >&2; exit 1 ;;
esac
curl -fsSL "https://storage.googleapis.com/gvisor/releases/release/20261225.0/$(uname -m)/gvisor.tar.zstd" -o gvisor.tar.zstd
echo "$digest  gvisor.tar.zstd" | sha512sum -c -
sudo tar --zstd -xf gvisor.tar.zstd -C /usr/local/bin
sudo runsc install -- --overlay2=root:self,size=68719476736
sudo systemctl restart docker

if [[ ! -f demo/crab-server ]]; then
    # A cold Rust build can exceed the memory of a single-slot runner.
    sudo fallocate -l 16G /build.swap
    sudo chmod 600 /build.swap
    sudo mkswap /build.swap
    sudo swapon /build.swap
    sudo docker build --target builder --build-arg GIT_SHA="$1" \
        -f source/crates/crab-server/deploy/Dockerfile -t demo-builder source
    id=$(sudo docker create demo-builder)
    sudo docker cp "$id:/out/crab-server" demo/
    sudo docker rm -v "$id"
    sudo swapoff /build.swap
    sudo rm /build.swap
fi
cd demo
# Refresh group membership even when Lima reuses its SSH connection.
sudo usermod -aG docker "$USER"
sudo -u "$USER" bash ../source/crates/crab-server/examples/actions/setup.sh "$1"
GUEST
curl -fsS --retry 10 --retry-all-errors --retry-delay 1 -o /dev/null \
    http://127.0.0.1:19140/api/repos/crab/actions-demo/actions/workflows
echo 'Open http://127.0.0.1:19140/crab/actions-demo/actions'
