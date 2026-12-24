#!/bin/bash
# Usage: process.sh <label> <binary in the VM> <memory> [qualify_process options…]
# Runs one failure or recovery trial with the scripts of this checkout. $SOURCE names
# the commit of the binary, by default that of the checkout. Needs a VM without other trials.
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"; V=$CRAB_TRIALS; LABEL=$1; BINARY=$2; MEMORY=$3; shift 3
REPO=$(git -C "$H" rev-parse --show-toplevel)
SOURCE=${SOURCE:-$(git -C "$REPO" rev-parse HEAD)}; BUCKET=pr-$(openssl rand -hex 6)
python3 "$H/s3.py" bucket $BUCKET || exit 1
cd "$REPO" && COPYFILE_DISABLE=1 tar --no-xattrs --no-mac-metadata -cf - crab/scripts/release crates/crab-server/tests/actions | "$H/vm.sh" 'mkdir -p ~/repo; tar -xf - -C ~/repo'
"$H/vm.sh" 'cat > ~/release.pub' < "$V/keys/release.pub"
"$H/vm.sh" "bash -s -- $LABEL $BINARY $SOURCE $BUCKET $MEMORY $*" <<'VM'
LABEL=$1; BINARY=$2; SOURCE=$3; BUCKET=$4; MEMORY=$5; shift 5
. ~/s3.env
mkdir -p ~/results/$LABEL ~/proc
chmod 700 ~/proc
START=$(date +%s)
# The whole trial lives in one cgroup, so the server sees the memory of a small host.
# Separate roles mask the Docker socket of the API process, which needs root.
RUN="systemd-run --user --scope --quiet -p MemoryMax=$MEMORY"
case " $* " in *" --split "*) RUN="sudo -E env TMPDIR=$HOME/proc systemd-run --scope --quiet -p MemoryMax=$MEMORY" ;; esac
TMPDIR=~/proc $RUN \
  python3 -u -B ~/repo/crates/crab-server/tests/actions/qualify_process.py --binary $BINARY --bucket $BUCKET \
  --media ~/media --key ~/release.pub --source $SOURCE "$@" 2>&1 | tee ~/results/$LABEL/log
echo "exit ${PIPESTATUS[0]} after $(( $(date +%s) - START )) s" | tee -a ~/results/$LABEL/log
echo "containers left $(docker ps -aq | wc -l)"
VM
