#!/bin/bash
# Usage: disk.sh <label> <binary> <commit> <case…>. Runs these cases with
# sandboxes of 2 GiB, then restores Docker's settings.
LABEL=$1; BINARY=$2; SOURCE=$3; shift 3
sudo cp /etc/docker/daemon.json ~/daemon.json.before-disk
restore() {
  sudo cp ~/daemon.json.before-disk /etc/docker/daemon.json
  sudo systemctl restart docker
  sudo grep overlay2 /etc/docker/daemon.json
}
trap restore EXIT
sudo sed -i 's/size=134217728/size=2147483648/' /etc/docker/daemon.json
grep overlay2 /etc/docker/daemon.json
sudo systemctl restart docker
. ~/s3.env
bash ~/e2e-dir/run.sh $LABEL $BINARY $SOURCE "$@"
tail -1 ~/results/$LABEL/log
