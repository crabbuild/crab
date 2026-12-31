"""Prepare an offline registry build layer from a reviewed Crab checkout."""
import argparse
import io
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import tomllib
import uuid


def manifests():
    """Replace local targets, including build scripts, with empty entry points."""
    buffer = io.BytesIO()
    names = []
    with tarfile.open(fileobj=buffer, mode="w") as bundle:
        def put(path, data):
            if path.is_absolute() or ".." in path.parts:
                raise ValueError("expected a checkout-relative path")
            info = tarfile.TarInfo(str(path))
            info.size = len(data)
            bundle.addfile(info, io.BytesIO(data))

        for path in map(Path, ("Cargo.toml", "Cargo.lock", ".cargo/config.toml")):
            put(path, path.read_bytes())
        root = tomllib.loads(Path("Cargo.toml").read_text())
        patches = root["patch"]["crates-io"].values()
        for member in [*root["workspace"]["members"], *(p["path"] for p in patches)]:
            manifest = Path(member) / "Cargo.toml"
            put(manifest, manifest.read_bytes())
            config = tomllib.loads(manifest.read_text())
            names.append(config["package"]["name"])
            paths = {"src/lib.rs", "src/main.rs", "build.rs"}
            for kind, folder in (("bin", "src/bin"), ("example", "examples"),
                                 ("test", "tests"), ("bench", "benches")):
                for target in config.get(kind, []):
                    if "path" in target:
                        paths.add(target["path"])
                    else:
                        base = folder + "/" + target["name"]
                        paths.update([base + ".rs", base + "/main.rs"])
            for path in sorted(paths):
                source = Path(member) / path
                if source.is_file():
                    put(source, b"" if path == "src/lib.rs" else b"fn main() {}\n")
        put(Path("members"), ("\n".join(names) + "\n").encode())
    return buffer.getvalue(), names


def verify(archive, names):
    # Inspect before Docker unpacks this layer. Registry build scripts can
    # leave files behind outside Cargo's own dependency directory.
    crates = "|".join(re.escape(name.replace("-", "_")) for name in names)
    local = re.compile(rf"(?:lib)?(?:{crates})(?:_[a-f0-9]{{16}})?(?:\.|$)")
    files = set()
    with tarfile.open(archive, "r:") as bundle:
        for entry in bundle:
            path = Path(entry.name)
            if not path.is_relative_to("target") or ".." in path.parts:
                raise ValueError("unexpected build artifact path")
            if entry.isdir():
                continue
            if not entry.isfile() and not (entry.islnk() and entry.linkname in files):
                raise ValueError("unexpected build artifact type")
            if any(local.match(part.replace("-", "_")) for part in path.parts):
                raise ValueError("local package in registry layer")
            files.add(entry.name)
    if not any(name.startswith("target/debug/deps/") for name in files):
        raise ValueError("missing registry artifacts")


# Cargo resolves the reviewed feature graph. Remove every local package
# before exporting so its build script and sources must run in the guest.
PREPARE = """
mkdir /tmp/job/manifests
cd /tmp/job/manifests
tar -xf -
export CARGO_TARGET_DIR=/tmp/job/target
cargo "$1" --offline --locked -j1 -p crab-server >&2
set --
while read -r name; do set -- "$@" -p "$name"; done <members
test "$#" -gt 0
cargo clean --offline "$@" >&2
tar -C /tmp/job -cf - target
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="Local toolchain image ID")
    parser.add_argument("output", type=Path, help="New target.tar in a private staging directory")
    parser.add_argument("--binary", action="store_true", help="Prepare compiled dependencies for cargo build")
    args = parser.parse_args()
    if not re.fullmatch("sha256:[0-9a-f]{64}", args.image):
        parser.error("expected a local image ID")
    data, names = manifests()
    name = f"crab-agent-prepare-{uuid.uuid4()}"
    command = ["docker", "run", "--rm", "-i", "--name", name, "--pull=never",
               "--runtime=runsc", "--network=none", "--cap-drop=ALL",
               "--security-opt=no-new-privileges", "--user=65534:65534",
               "--pids-limit=128", "--cpus=2", "--memory=4g", "--memory-swap=9g",
               "--entrypoint=/usr/bin/env", args.image, "-i", "PATH=/usr/local/bin:/usr/bin:/bin",
               "HOME=/tmp/job", "TMPDIR=/tmp/job", "LANG=C.UTF-8", "CARGO_INCREMENTAL=0",
               "CARGO_PROFILE_DEV_DEBUG=0", "RAYON_NUM_THREADS=2", "GOMAXPROCS=2",
               "/usr/bin/prlimit", "--nproc=100:100", "--", "/bin/sh", "-euc", PREPARE,
               "prepare", "build" if args.binary else "check"]
    with tempfile.TemporaryDirectory(dir=args.output.parent) as stage:
        archive = Path(stage) / "target.tar"
        try:
            with archive.open("wb") as output:
                subprocess.run(command, input=data, stdout=output, check=True, timeout=5400)
        except BaseException:
            subprocess.run(["docker", "rm", "-f", name], check=False, timeout=30)
            raise
        verify(archive, names)
        args.output.hardlink_to(archive)


if __name__ == "__main__":
    main()
