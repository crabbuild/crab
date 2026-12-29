"""One command per offline gVisor guest. Invoked with python3 -I -S -c."""
import base64
import json
import os
import re
import selectors
import shutil
import signal
import subprocess
import sys
import time
import zlib
from pathlib import Path

JOB = Path("/tmp/job")
ROOT = JOB / "workspace"
ENV = {"HOME": str(JOB), "TMPDIR": str(JOB), "PATH": "/usr/local/bin:/usr/bin:/bin",
       "LANG": "C.UTF-8", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
       "GIT_TERMINAL_PROMPT": "0", "GIT_LFS_SKIP_SMUDGE": "1"}
LIMIT = 4096
RESERVE = 8 << 20


class CheckoutSpace(Exception):
    """The checkout would exceed its disk budget before a command starts."""


def require(ok):
    if not ok:
        raise ValueError("invalid checkout")


def unpack_text(value):
    if isinstance(value, str):
        require(len(value.encode()) <= 20 * 1024)
        return value
    require(set(value) == {"bytes", "zlib"} and len(value["zlib"]) <= 23 * 1024)
    size = value["bytes"]
    require(type(size) is int and 0 < size <= 64 * 1024)
    # Bound expansion before checking the claimed size. A trailing stream
    # or an incomplete checksum must never produce a partial checkout.
    decoder = zlib.decompressobj()
    data = decoder.decompress(base64.b64decode(value["zlib"], validate=True), size + 1)
    require(len(data) == size and decoder.eof and not decoder.unused_data)
    return data.decode()


def git(*args, stdin=None):
    return subprocess.run(["/usr/bin/git", "-c", "core.hooksPath=/dev/null", *args],
                          env=ENV, stdin=stdin, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL, check=True).stdout


def path_of(name):
    require(len(name) <= 4096 and not set(name).intersection("\\:\0"))
    require(all(part.lower() not in ("", ".", "..", ".git") for part in name.split("/")))
    return ROOT / name


def checkout(commit, files):
    require(re.fullmatch("[0-9a-f]{40}", commit) and len(files) <= 24)
    # An empty /tmp may be a separate tmpfs in runsc. Only the runner's
    # pre-created job directory on the approved root overlay is eligible.
    require(JOB.stat().st_dev == Path("/").stat().st_dev)
    ROOT.mkdir()
    os.chdir(ROOT)
    git("init", "--quiet", "--template=")
    with (JOB / "source.pack").open("rb") as pack:
        # index-pack --stdin temporarily needs a second copy of the pack.
        if os.fstat(pack.fileno()).st_size + RESERVE > shutil.disk_usage(ROOT).free:
            raise CheckoutSpace
        git("index-pack", "--stdin", stdin=pack)
    (JOB / "source.pack").unlink()
    Path(".git/shallow").write_text(commit + "\n")
    Path(".git/HEAD").write_text(commit + "\n")
    git("read-tree", commit)

    # Charge every path, including repeated blobs. Never invoke checkout filters,
    # attributes, submodule fetches or LFS. Index and work tree may differ by edits.
    entries = {}
    expanded = 0
    for entry in git("ls-tree", "-rzlt", commit).split(b"\0"):
        if not entry:
            continue
        header, raw = entry.split(b"\t", 1)
        mode, kind, oid, size = header.decode("ascii").split()
        name = raw.decode("utf-8")
        path_of(name)
        require(name not in entries and len(entries) < 100000)
        require(mode in ("040000", "100644", "100755", "120000", "160000"))
        length = int(size) if kind == "blob" else 0
        require(length <= 64 << 20)
        expanded += (1 + (length + 4095) // 4096) * 4096
        entries[name] = (int(mode, 8), oid, length)
    # Check free space again with Git's objects and index in place. Keep
    # expansion bounded even on large overlays intended for build output.
    if expanded + RESERVE > min(shutil.disk_usage(ROOT).free, 256 << 20):
        raise CheckoutSpace

    for name, edit in files.items():
        path = path_of(name)
        base = edit["base"]
        require(base["mode"] in (0o100644, 0o100755))
        require(entries.get(name, (0o100644, None))[:2] == (base["mode"], base["oid"]))
        for parent in path.relative_to(ROOT).parents:
            require(str(parent) not in files)
            if str(parent) in entries:
                require(entries[str(parent)][0] == 0o040000)
        if edit["text"] is None:
            require(name in entries)
        else:
            edit["text"] = unpack_text(edit["text"])
            require("\0" not in edit["text"])

    # All writes finish before any links are created or untrusted code starts.
    links = []
    with subprocess.Popen(["/usr/bin/git", "cat-file", "--batch"], env=ENV,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.DEVNULL) as batch:
        for name, (mode, oid, size) in entries.items():
            path = ROOT / name
            if mode in (0o040000, 0o160000):
                path.mkdir()
                continue
            if name in files:
                continue
            batch.stdin.write((oid + "\n").encode())
            batch.stdin.flush()
            require(batch.stdout.readline() == f"{oid} blob {size}\n".encode())
            data = batch.stdout.read(size)
            require(len(data) == size and batch.stdout.read(1) == b"\n")
            if mode == 0o120000:
                target = data.decode()
                path_of(target)
                links.append((path, target))
            else:
                with path.open("xb") as output:
                    output.write(data)
                path.chmod(mode & 0o777)
        batch.stdin.close()
        require(batch.wait() == 0)

    for name, edit in files.items():
        if edit["text"] is not None:
            path = ROOT / name
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("xb") as output:
                output.write(edit["text"].encode())
            path.chmod(edit["base"]["mode"] & 0o777)
    for path, target in links:
        path.symlink_to(target)


def collect(root, paths):
    require(1 <= len(paths) <= 8)
    files = {}
    available = 8192
    for name in paths:
        path_of(name)
        require(name not in files)
        # Hold each directory while opening the next component. A descendant
        # can rename a path after the command exits. Never follow a link or
        # block on a FIFO even if the directory entry changes during capture.
        parent = os.dup(root)
        try:
            *parts, leaf = name.split("/")
            for part in parts:
                child = os.open(part, os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
                os.close(parent)
                parent = child
            fd = os.open(leaf, os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        finally:
            os.close(parent)
        with os.fdopen(fd, "rb") as file:
            before = os.fstat(fd)
            require(before.st_mode in (0o100644, 0o100755) and before.st_nlink == 1)
            require(before.st_size <= available)
            data = file.read(available + 1)
            after = os.fstat(fd)
            require(len(data) == before.st_size == after.st_size and after.st_nlink == 1
                    and before.st_ctime_ns == after.st_ctime_ns and before.st_mode == after.st_mode)
        available -= len(data)
        files[name] = {"text": data.decode(), "mode": before.st_mode}
    require(len(json.dumps(files, ensure_ascii=False).encode()) <= 12288)
    return files


def run(command, seconds, outputs):
    require(0 < len(command.encode()) <= 2048 and type(seconds) is int and 1 <= seconds <= 480)
    root = os.open(".", os.O_DIRECTORY)
    end = time.monotonic() + seconds
    child = subprocess.Popen(["/bin/sh", "-c", command], env=ENV, start_new_session=True,
                             stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT)
    data = bytearray()
    expired = False
    try:
        with selectors.DefaultSelector() as selector:
            selector.register(child.stdout, selectors.EVENT_READ)
            while time.monotonic() < end and selector.select(end - time.monotonic()):
                chunk = os.read(child.stdout.fileno(), 65536)
                if not chunk:
                    child.wait(max(0, end - time.monotonic()))
                    break
                data.extend(chunk[:LIMIT + 1 - len(data)])
            else:
                expired = True
    except subprocess.TimeoutExpired:
        expired = True
    finally:
        try:
            os.killpg(child.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        child.wait()
    status = 124 if expired else child.returncode
    result = {"log": bytes(data[:LIMIT]).decode(errors="replace"),
              "truncated": len(data) > LIMIT, "timeout": expired}
    if outputs and status == 0:
        try:
            result["files"] = collect(root, outputs)
        except (OSError, ValueError):
            result["files"] = None
    os.close(root)
    sys.stdout.buffer.write(json.dumps(result, ensure_ascii=False).encode() + b"\n")
    return status if status >= 0 else 128 - status


def main():
    try:
        require(os.getuid() == os.getgid() == 65534 and Path.cwd() == JOB)
        spec = json.loads(sys.argv[1])
        checkout(spec["commit"], spec["files"])
    except CheckoutSpace:
        print('{"log":"","omitted":"checkout_space"}', flush=True)
        return 125
    except Exception:
        print('{"log":"","omitted":"checkout_refused"}', flush=True)
        return 125
    if "preview" in spec:
        os.execve("/usr/local/bin/node", ["node", "-e", spec["renderer"],
                  json.dumps(spec["preview"])], ENV)
    return run(spec["command"], spec["seconds"], spec["outputs"])


sys.exit(main())
