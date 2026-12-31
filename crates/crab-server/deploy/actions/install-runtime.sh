#!/usr/bin/env bash
# First boot only. Changing a shared daemon can strand live Cellar jobs.
set -euo pipefail
[[ $EUID == 0 && $# == 1 ]] || {
    echo "Run as root on a fresh Linux host with the gvisor.tar.zstd path." >&2
    exit 2
}
containers=$(docker --host unix:///var/run/docker.sock ps -aq)
if [[ -n $containers || -e /etc/docker/daemon.json || -e /usr/local/bin/gvisor-bin ]] ||
    command -v runsc || command -v containerd-shim-runsc-v1; then
    echo "Expected a dedicated empty Docker host without an existing runtime configuration." >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
install -m 600 "$1" "$work/gvisor.tar.zstd"
cd "$work"
# gVisor release 20261225.0
case $(uname -m) in
    aarch64) digest=6e93280ae22421526288dee45e6b034d5c31a807759392f781e6de932c14cd857563506e1b3d70fe1777bce9720763048f14459619e4f6fe8c96522fe907c5cb ;;
    x86_64) digest=d210c3ad2b3f05310d884e153e9a6fedd96b4a243e7756d8f5ae40137f380633a7b0c5189e62ec09fe0f9ac7f4453abd043e727abb185903e2837459851f3c59 ;;
    *) echo "Unsupported runner architecture" >&2; exit 1 ;;
esac
echo "$digest  gvisor.tar.zstd" | sha512sum -c -
tar --no-same-owner --zstd -xf gvisor.tar.zstd -C /usr/local/bin
/usr/local/bin/runsc install -- --overlay2=root:self,size=68719476736
systemctl restart docker
