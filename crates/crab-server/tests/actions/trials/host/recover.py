#!/usr/bin/env python3
"""Runs failure and recovery trials one after another and answers their prompts.

Usage: recover.py <label> <binary in the VM> <trial>...
"""
import subprocess, sys, time
from pathlib import Path

HERE = str(Path(__file__).resolve().parent)
TRIALS = {
    "base": ("6400M", ""),
    "rerun": ("6400M", "--rerun --cold-replay"),
    "parallel": ("11520M", "--parallel"),
    "worker": ("6400M", "--worker-loss"),
    "worker-parallel": ("11520M", "--worker-loss --parallel"),
    "outage-recover": ("6400M", "--runtime-outage recover"),
    "outage-cancel": ("6400M", "--runtime-outage cancel"),
    "outage-expire": ("6400M", "--runtime-outage expire"),
    "split-late": ("6400M", "--split late"),
    "split-cancel": ("6400M", "--split cancel"),
    "split-restart": ("6400M", "--split restart"),
    "partition": ("6400M", "--storage-partition --supervise"),
    "startup-pressure": ("11520M", "--parallel --startup-pressure"),
}
DAEMON = "/etc/docker/daemon.json"
SAVED = DAEMON + ".trials"
RESTORE = [HERE + "/vm.sh", f"sudo cp {SAVED} {DAEMON} && sudo systemctl reload docker"]
WITHDRAW = [HERE + "/vm.sh", f"""sudo test -e {SAVED} || sudo cp {DAEMON} {SAVED}
sudo python3 -c 'import json
d = json.load(open("{SAVED}")); d["runtimes"].pop("runsc"); json.dump(d, open("{DAEMON}", "w"), indent=2)' && sudo systemctl reload docker"""]
ANSWERS = {
    "Withdraw runsc": WITHDRAW,
    "Restore runsc": RESTORE,
    "Disconnect storage": ["python3", HERE + "/s3.py", "cut"],
    "Restore storage": ["python3", HERE + "/s3.py", "start"],
}

label, binary, *names = sys.argv[1:]
bad = 0
for name in names:
    memory, options = TRIALS[name]
    print(time.strftime("%H:%M:%S"), "==", name, options, flush=True)
    trial = subprocess.Popen(["bash", HERE + "/process.sh", f"{label}-{name}", binary, memory, *options.split()],
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    ended = "no result"
    withdrawn = False
    for line in trial.stdout:
        line = line.rstrip()
        print(time.strftime("%H:%M:%S"), "  ", line[:300], flush=True)
        if line in ANSWERS:
            done = subprocess.run(ANSWERS[line], capture_output=True, text=True)
            withdrawn = line == "Withdraw runsc" or withdrawn and line != "Restore runsc"
            print(time.strftime("%H:%M:%S"), "   answered", line, done.returncode, done.stderr.strip()[-200:], flush=True)
        if line.startswith("exit "):
            ended = line
    trial.wait()
    if withdrawn:
        subprocess.run(RESTORE)
    bad += not ended.startswith("exit 0 ")
    print(time.strftime("%H:%M:%S"), "==", name, ended, flush=True)
print("failed trials", bad)
sys.exit(bad != 0)
