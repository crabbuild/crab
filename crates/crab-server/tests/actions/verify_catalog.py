"""Check a signature-verified build context against the planner's local catalog."""

import hashlib
from pathlib import Path
import sys
import tarfile


def verify(probe, catalog, arch):
    node = {"arm64": "arm64", "amd64": "x64"}[arch]
    entries = {}
    selected = bytearray()
    for line in catalog.read_bytes().splitlines(keepends=True):
        digest, name = line.decode("ascii").rstrip("\n").split("  ")
        if name.startswith("node-") and not name.endswith(f"-linux-{node}.tar.gz"):
            continue
        if name in entries or not name.endswith(".tar.gz") or Path(name).name != name:
            raise ValueError("invalid catalog entry")
        entries[name] = digest
        selected.extend(line)
    entries["archives.sha256"] = hashlib.sha256(selected).hexdigest()
    for name in ("Runsc.Dockerfile", "install_inputs.sh"):
        entries[name] = hashlib.sha256(Path(__file__).with_name(name).read_bytes()).hexdigest()
    # The outer signature covers the compiled engine and frozen corpus file.
    entries.update({"engine.test": None, "workflow-native.yml": None})
    with tarfile.open(probe, "r|") as bundle:
        for item in bundle:
            if not item.isfile() or item.name not in entries:
                raise ValueError("unexpected or repeated bundle member")
            expected = entries.pop(item.name)
            if expected is not None:
                with bundle.extractfile(item) as data:
                    actual = hashlib.sha256()
                    for block in iter(lambda: data.read(1024 * 1024), b""):
                        actual.update(block)
                if actual.hexdigest() != expected:
                    raise ValueError(f"catalog mismatch for {item.name}")
    if entries:
        raise ValueError(f"missing bundle members: {sorted(entries)}")


if __name__ == "__main__":
    verify(Path(sys.argv[1]), Path(sys.argv[2]), sys.argv[3])
