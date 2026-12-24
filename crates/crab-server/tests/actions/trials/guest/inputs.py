#!/usr/bin/env python3
"""Creates what the trials need besides this folder and the signed media.

Writes the projects `many` and `large` beside this file, and ~/net with a small
npm registry, a mirror of Node.js 20 and a certificate that is valid for 30 days.
Usage: inputs.py [media folder, default ~/media]
"""
import base64, hashlib, io, json, os, random, shutil, subprocess, sys, tarfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
NET = Path.home() / "net"
MEDIA = Path(sys.argv[1]) if len(sys.argv) > 1 else Path.home() / "media"
NODE = "20.20.2"
HOST = "npm.mirror.test"


def projects():
    """900 folders with seven small files each, and 20 MiB that no pack can shrink."""
    words = random.Random(1)
    for name in ("many", "large"):
        target = HERE / name
        if target.exists():
            continue
        shutil.copytree(HERE / "project", target)
        if name == "large":
            (target / "data").mkdir()
            for number in range(20):
                (target / f"data/{number}.bin").write_bytes(os.urandom(1 << 20))
            continue
        for a in range(10):
            for b in range(10):
                for c in range(9):
                    folder = target / f"src/a{a}/b{b}/c{c}"
                    folder.mkdir(parents=True)
                    for file in range(7):
                        text = " ".join(f"w{words.randrange(20_000):05}" for _ in range(words.randrange(300, 1200)))
                        (folder / f"f{file}.txt").write_text(text)


def registry():
    package = io.BytesIO()
    with tarfile.open(fileobj=package, mode="w:gz") as archive:
        manifest = json.dumps(dict(name="tiny", version="1.0.0", main="index.js"))
        for name, text in (("package.json", manifest), ("index.js", "module.exports = 'tiny works';\n")):
            entry = tarfile.TarInfo("package/" + name)
            entry.size = len(text)
            archive.addfile(entry, io.BytesIO(text.encode()))
    data = package.getvalue()
    files = NET / "www/tiny/-"
    files.mkdir(parents=True, exist_ok=True)
    (files / "tiny-1.0.0.tgz").write_bytes(data)
    integrity = "sha512-" + base64.b64encode(hashlib.sha512(data).digest()).decode()
    dist = dict(tarball=f"https://{HOST}:8443/tiny/-/tiny-1.0.0.tgz", integrity=integrity)
    version = dict(name="tiny", version="1.0.0", dist=dist)
    (NET / "www/tiny/index.html").write_text(json.dumps({"name": "tiny", "dist-tags": {"latest": "1.0.0"}, "versions": {"1.0.0": version}}))
    (NET / "www/small").write_text("small\n")


def node():
    archive = f"node-v{NODE}-linux-arm64.tar.gz"
    if not (MEDIA / archive).exists():
        archive = f"node-v{NODE}-linux-x64.tar.gz"
    target = NET / f"www/dist/v{NODE}"
    target.mkdir(parents=True, exist_ok=True)
    if not (target / archive).exists():
        shutil.copy(MEDIA / archive, target / archive)
    release = dict(version="v" + NODE, date="2026-03-24", files=["linux-arm64", "linux-x64"], npm="10.8.2", lts="Iron", security=False)
    (NET / "www/dist/index.json").write_text(json.dumps([release]))


def certificate():
    ca = NET / "ca"
    ca.mkdir(parents=True, exist_ok=True)
    (ca / "ext").write_text(f"subjectAltName=DNS:{HOST},DNS:other.mirror.test\n")

    def openssl(*arguments):
        subprocess.run(["openssl", *arguments], cwd=ca, check=True, stderr=subprocess.DEVNULL)

    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.crt", "-days", "30", "-subj", "/CN=Trial CA")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", "tls.key", "-out", "tls.csr", "-subj", f"/CN={HOST}")
    openssl("x509", "-req", "-in", "tls.csr", "-CA", "ca.crt", "-CAkey", "ca.key", "-CAcreateserial", "-out", "tls.crt", "-days", "30", "-extfile", "ext")


projects()
registry()
node()
certificate()
shutil.copy(HERE / "mirror.py", NET / "mirror.py")
print("inputs ready")
