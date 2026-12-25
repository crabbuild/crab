#!/bin/sh
# Both Linux fixtures consume the same verified, architecture-specific tar.
set -eu
# Recheck the staged bytes inside both environments before extraction.
sha256sum --strict -c archives.sha256
case "$(uname -m)" in
    x86_64) arch=x64 ;;
    aarch64) arch=arm64 ;;
    *) exit 1 ;;
esac
mkdir checkout setup-node runtime
tar -xzf checkout-*.tar.gz -C checkout --strip-components=1
tar -xzf setup-node-*.tar.gz -C setup-node --strip-components=1
tar -xzf node-v20*-linux-"$arch".tar.gz -C runtime --strip-components=1 --wildcards "*/bin/node"
tool=cache/tool_cache/node/22.24.0/$arch
mkdir -p "$tool"
tar -xzf node-v22*-linux-"$arch".tar.gz -C "$tool" --strip-components=1
touch "$tool.complete"
