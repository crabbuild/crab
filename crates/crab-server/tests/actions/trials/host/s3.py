#!/usr/bin/env python3
"""Start or stop this trial's loopback RustFS and its SSH tunnel into the VM."""
import json, os, secrets, shutil, signal, socket, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
V = Path(os.environ.get("CRAB_TRIALS", "/Volumes/Workspace/CrabBuild/av"))
S3 = V / "s3"
STATE = S3 / "state.json"
GUEST = 19000


def listening(port):
    try:
        with socket.create_connection(("127.0.0.1", port), timeout=1):
            return True
    except OSError:
        return False


def alive(state, name):
    # After a reboot, another program can have this process ID.
    if not state.get(name):
        return False
    command = subprocess.run(["ps", "-o", "command=", "-p", str(state[name])], capture_output=True, text=True).stdout
    return {"tunnel": str(V / "ssh_config"), "store": "rustfs server"}[name] in command


def tunnel(port):
    return subprocess.Popen(
        ["ssh", "-F", str(V / "ssh_config"), "-N", "-o", "ControlPath=none", "-o", "ControlMaster=no", "-o", "LogLevel=ERROR",
         "-o", "ExitOnForwardFailure=yes", "-o", "ServerAliveInterval=15", "-R", f"127.0.0.1:{GUEST}:127.0.0.1:{port}", "colima-qa"],
        stdin=subprocess.DEVNULL, stdout=open(S3 / "tunnel.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)


def start():
    if STATE.exists():
        state = json.loads(STATE.read_text())
    else:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        state = dict(port=port, access=secrets.token_hex(9), secret=secrets.token_hex(20), bucket="qa-" + secrets.token_hex(6))
    if not listening(state["port"]):
        env = dict(PATH=os.environ["PATH"], HOME=str(S3), TMPDIR=str(S3), RUSTFS_CONSOLE_ENABLE="false", RUSTFS_OBS_LOG_DIRECTORY=str(S3 / "logs"),
                   RUSTFS_ACCESS_KEY=state["access"], RUSTFS_SECRET_KEY=state["secret"])
        store = subprocess.Popen(["/opt/homebrew/bin/rustfs", "server", "--address", f"127.0.0.1:{state['port']}", state.get("data") or str(S3 / "data")], env=env,
                                 stdin=subprocess.DEVNULL, stdout=open(S3 / "rustfs.log", "a"), stderr=subprocess.STDOUT, start_new_session=True)
        state["store"] = store.pid
        for _ in range(200):
            if store.poll() is not None:
                raise SystemExit("RustFS stopped")
            if listening(state["port"]):
                break
            time.sleep(0.1)
        old = os.umask(0o077)
        STATE.write_text(json.dumps(state))
        os.umask(old)
        env = dict(PATH=os.environ["PATH"], HOME=str(S3), AWS_ACCESS_KEY_ID=state["access"], AWS_SECRET_ACCESS_KEY=state["secret"], AWS_DEFAULT_REGION="us-east-1",
                   AWS_EC2_METADATA_DISABLED="true", AWS_PAGER="")
        for _ in range(30):
            made = subprocess.run(["aws", "--endpoint-url", f"http://127.0.0.1:{state['port']}", "s3api", "create-bucket", "--bucket", state["bucket"]], env=env, capture_output=True, text=True)
            if made.returncode == 0 or "AlreadyOwned" in made.stderr or "AlreadyExists" in made.stderr:
                break
            time.sleep(1)
        else:
            raise SystemExit("bucket: " + made.stderr[-300:])
    if not alive(state, "tunnel"):
        state["tunnel"] = tunnel(state["port"]).pid
        time.sleep(1.5)
        if not alive(state, "tunnel"):
            raise SystemExit("tunnel stopped")
    old = os.umask(0o077)
    STATE.write_text(json.dumps(state))
    guest = "\n".join([f"export AWS_ENDPOINT_URL_S3=http://127.0.0.1:{GUEST}", f"export AWS_ACCESS_KEY_ID={state['access']}",
                       f"export AWS_SECRET_ACCESS_KEY={state['secret']}", f"export QA_BUCKET={state['bucket']}", ""])
    subprocess.run([str(HERE / "vm.sh"), "umask 077; cat > ~/s3.env"], input=guest, text=True, check=True)
    os.umask(old)
    print("storage ready on guest port", GUEST)


def cut():
    state = json.loads(STATE.read_text())
    if alive(state, "tunnel"):
        os.kill(state["tunnel"], signal.SIGTERM)
    print("tunnel cut")


def stop():
    state = json.loads(STATE.read_text())
    for name in ("tunnel", "store"):
        if alive(state, name):
            os.kill(state[name], signal.SIGTERM)
    print("stopped")


def bucket():
    """Create one more bucket: a recovery trial needs a fresh one."""
    state = json.loads(STATE.read_text())
    env = dict(PATH=os.environ["PATH"], HOME=str(S3), AWS_ACCESS_KEY_ID=state["access"], AWS_SECRET_ACCESS_KEY=state["secret"],
               AWS_DEFAULT_REGION="us-east-1", AWS_EC2_METADATA_DISABLED="true", AWS_PAGER="")
    made = subprocess.run(["aws", "--endpoint-url", f"http://127.0.0.1:{state['port']}", "s3api", "create-bucket", "--bucket", sys.argv[2]],
                          env=env, capture_output=True, text=True)
    print("bucket", sys.argv[2], "ready" if made.returncode == 0 else made.stderr[-200:])


def ram():
    """Move the store to memory, so that other work on the disk cannot stall it. Starts empty."""
    state = json.loads(STATE.read_text())
    volume = Path("/Volumes/av-ram")
    if not volume.exists():
        # 1 GiB in sectors of 512 bytes.
        device = subprocess.check_output(["hdiutil", "attach", "-nomount", "ram://2097152"], text=True).split()[0]
        subprocess.run(["diskutil", "erasevolume", "APFS", volume.name, device], check=True, capture_output=True)
        state["device"] = device
    state["data"] = str(volume / "data")
    Path(state["data"]).mkdir(exist_ok=True)
    old = os.umask(0o077)
    STATE.write_text(json.dumps(state))
    os.umask(old)
    stop()
    for _ in range(100):
        if not listening(state["port"]) and not alive(state, "tunnel"):
            break
        time.sleep(0.1)
    start()


def clear():
    """Drop the data of all finished trials and start again with an empty bucket."""
    state = json.loads(STATE.read_text())
    data = Path(state["data"])
    assert data == Path("/Volumes/av-ram/data"), data
    stop()
    for _ in range(100):
        if not listening(state["port"]) and not alive(state, "store"):
            break
        time.sleep(0.1)
    for entry in data.iterdir():
        assert entry.name.startswith(("qa-", "pr-", "probe-", ".")), entry
        shutil.rmtree(entry)
    start()
    used()


def used():
    volume = shutil.disk_usage("/Volumes/av-ram")
    print("storage uses", volume.used >> 20, "of", volume.total >> 20, "MiB")


{"start": start, "cut": cut, "stop": stop, "bucket": bucket, "ram": ram, "clear": clear, "used": used}[sys.argv[1]]()
