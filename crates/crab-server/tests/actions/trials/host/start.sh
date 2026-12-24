#!/bin/bash
# Starts the VM and its storage, and checks a sandbox. Repeat it after each stop: Colima
# then uses another SSH port and forgets the address pool, and the VM forgets its firewall.
set -euo pipefail
H=$(cd "$(dirname "$0")" && pwd); . "$H/env.sh"
colima status --profile qa > /dev/null 2>&1 || colima start --profile qa
colima ssh-config --profile qa > "$CRAB_TRIALS/ssh_config"
# A reboot of the Mac removes the RAM disk with the data of old trials.
grep -q av-ram "$CRAB_TRIALS/s3/state.json" 2> /dev/null && [ ! -d /Volumes/av-ram ] && python3 "$H/s3.py" ram
python3 "$H/s3.py" start
"$H/vm.sh" 'bash -s' <<'VM'
set -euo pipefail
sudo python3 - <<'PY'
import json, subprocess
path = "/etc/docker/daemon.json"
settings = json.load(open(path))
# Each server start leaves two networks until the next one on the same port.
pools = [{"base": "10.200.0.0/16", "size": 24}]
if settings.get("default-address-pools") != pools:
    settings["default-address-pools"] = pools
    with open(path, "w") as file:
        json.dump(settings, file, indent=2)
    subprocess.run(["systemctl", "restart", "docker"], check=True)
PY
sudo nft list table inet crab_actions_trial > /dev/null 2>&1 || sudo nft -f ~/offline.nft
docker run --rm --runtime runsc --network none crab-runsc-probe sh -c 'echo "sandbox works on $(uname -m)"'
. ~/s3.env
curl -s -o /dev/null -w 'storage answers with status %{http_code}\n' "$AWS_ENDPOINT_URL_S3"
VM
