#!/bin/bash
# Copies a build and the trial scripts into the VM and signs its media.
# Usage: prepare.sh <name>, after build.sh <name> from the same commit. No trial may run.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"
name=$1
bash "$H/sign.sh" "$CRAB_TRIALS/bin/$name-server" "server-$name"
"$H/vm.sh" 'cat > ~/server-tests && chmod +x ~/server-tests' < "$CRAB_TRIALS/bin/$name-tests"
COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata --exclude __pycache__ -C "$H/../guest" -cf - . | "$H/vm.sh" 'mkdir -p ~/e2e-dir && tar -xf - -C ~/e2e-dir'
# An upgrade trial needs the signature of each build.
"$H/vm.sh" "mkdir -p ~/signed-$name && cp ~/media/catalog.json ~/media/catalog.sig ~/receipt.json ~/signed-$name/ && df -h / | tail -1"
