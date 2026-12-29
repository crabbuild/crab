"""Build a reviewed Crab tree inside the offline Agent guest."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time


def run(stage, *args):
    start = time.monotonic()
    result = subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(stage, round(time.monotonic() - start, 3), result.returncode, flush=True)
    if result.returncode:
        raise SystemExit(1)


def ui(repeat):
    os.chdir("packages/ui")
    assert not Path("node_modules").exists() and not Path("dist").exists()
    run("install", "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
    manifest = Path("dist/.crab-ui-build.json")
    for stage in (("cold", "warm") if repeat else ("cold",)):
        manifest.unlink(missing_ok=True)
        run(stage, "npm", "run", "build")
        raw = manifest.read_bytes()
        data = json.loads(raw)
        assert data["schema"] == 1 and "index.html" in data["assets"]
        assets = {p.relative_to("dist").as_posix(): p for p in Path("dist").rglob("*")
                  if p.is_file() and p != manifest}
        assert {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in assets.items()} == data["assets"]
        print("assets", len(assets), sum(p.stat().st_size for p in assets.values()), flush=True)
    os.chdir("../..")
    return hashlib.sha256(raw).hexdigest()


def server(binary, digest):
    target = Path.home() / "target"
    os.environ["CARGO_TARGET_DIR"] = str(target)
    executable = target / "debug/crab-server"
    receipt = "debug/build/crab-server-*/output"
    # Only dependency artifacts may come from the prepared image.
    assert not any(target.glob(receipt)) and not os.path.lexists(executable)
    if binary:
        revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
        os.environ["GIT_SHA"] = revision
    for stage in (("build",) if binary else ("check", "recheck")):
        run(stage, "cargo", "build" if binary else "check", "--offline", "--locked", "-j1", "-p", "crab-server")
        path, = target.glob(receipt)
        assert "cargo:rustc-env=CRAB_UI_MANIFEST_SHA256=" + digest in path.read_text().splitlines()
    if binary:
        start = time.monotonic()
        # Runtime validates the config but opens no repository or listener.
        command = [executable, "--config", "crates/crab-server/deploy/server.example.toml", "cells", "runtime"]
        info = json.loads(subprocess.check_output(command, stderr=subprocess.DEVNULL))
        assert info["runtime"] == "cellar" and info["build"]["source_revision"] == revision
        assert info["build"]["ui_manifest_sha256"] == digest
        print("runtime", round(time.monotonic() - start, 3), 0, flush=True)


if __name__ == "__main__":
    if not __debug__ or sys.argv[1:] not in (["ui"], ["server"], ["binary"]):
        raise SystemExit(2)
    os.environ.update(RAYON_NUM_THREADS="2", GOMAXPROCS="2", npm_config_offline="true",
                      CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", TOKIO_WORKER_THREADS="2")
    try:
        manifest_digest = ui(sys.argv[1] == "ui")
        if sys.argv[1] != "ui":
            server(sys.argv[1] == "binary", manifest_digest)
    except Exception:
        # Only the fixed numeric receipts may cross the guest boundary.
        raise SystemExit(1) from None
