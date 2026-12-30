"""Compare the raw guest checkout with a pinned tree, without Git filters."""
import hashlib
import os
import stat
import subprocess
import sys
from pathlib import Path


def git(*args):
    return subprocess.check_output(["git", *args])


if not __debug__:
    raise SystemExit(2)
tree = sys.argv[1]
assert git("write-tree").decode().strip() == tree
assert not git("ls-files", "--others", "-z")
files = links = 0
for entry in git("ls-tree", "-rzt", tree).split(b"\0"):
    if not entry:
        continue
    header, raw = entry.split(b"\t", 1)
    mode, kind, oid = header.split()
    path = Path(raw.decode())
    actual = path.lstat().st_mode
    if kind == b"tree":
        assert stat.S_ISDIR(actual)
        continue
    if kind == b"commit":
        assert stat.S_ISDIR(actual) and not any(path.iterdir())
        continue
    if mode == b"120000":
        assert stat.S_ISLNK(actual)
        data = os.readlink(raw)
        links += 1
    else:
        assert actual == int(mode, 8)
        data = path.read_bytes()
        files += 1
    blob = b"blob %d\0" % len(data) + data
    assert hashlib.sha1(blob).hexdigest().encode() == oid
print("verified", files, "files and", links, "links")
