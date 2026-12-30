"""Build a reviewed Crab tree inside the offline Agent guest."""
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time


def run(stage, *args):
    start = time.monotonic()
    result = subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(stage, round(time.monotonic() - start, 3), result.returncode, flush=True)
    if result.returncode:
        raise SystemExit(1)


def verify_inputs(target):
    if target:
        # Only the repair guest has edits. Reconstruct its expected index
        # without Git filters before checking every file against the review.
        for path in ("crates/crab-server/src/api/agents/excerpt.rs", "packages/ui/src/features/agents/issue.tsx"):
            oid = subprocess.check_output(["git", "hash-object", "-w", "--no-filters", path], text=True)
            subprocess.run(["git", "update-index", "--cacheinfo", "100644", oid.strip(), path], check=True)
    else:
        target = subprocess.check_output(["git", "rev-parse", "HEAD^{tree}"], text=True).strip()
    # Each command has a fresh checkout. A previous guest's receipt cannot
    # establish which bytes this guest will compile.
    verifier = Path(__file__).with_name("verify_agent_tree.py")
    subprocess.run([sys.executable, "-I", "-S", verifier, target], check=True,
                   stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def issue_regression(repaired):
    # The broken tree lacks the regression tests. Run an independent assertion
    # on both revisions and include the restored unit tests on the second.
    probe = '''
#[path="crates/crab-server/src/api/agents/excerpt.rs"] mod excerpt;
#[test]
fn issue_body() {
    let body = "🦀".repeat(1024);
    let (text, last, clipped) = excerpt::lines(&body, 1, 100);
    assert_eq!((text, last), (body, 1));
    if clipped { std::process::exit(7); }
}
'''
    with tempfile.TemporaryDirectory() as directory:
        test = Path(directory) / "issue"
        subprocess.run(["rustc", "--edition=2024", "--test", "-", "-o", test],
                       input=probe.encode(), stderr=subprocess.DEVNULL, check=True)
        result = subprocess.run([test, "--test-threads=1"], stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL)
    if not repaired:
        if result.returncode != 7:
            raise SystemExit(1)
        print("excerpt clipped")
        raise SystemExit(7)
    result.check_returncode()
    print("excerpt complete", flush=True)


def ui(mode):
    os.chdir("packages/ui")
    assert not Path("node_modules").exists() and not Path("dist").exists()
    run("install", "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
    if mode == "repair":
        run("tests", "npm", "test", "--", "--maxWorkers=1")
    manifest = Path("dist/.crab-ui-build.json")
    for stage in (("cold", "warm") if mode == "ui" else ("cold",)):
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


def server(binary, digest, revision=None):
    target = Path.home() / "target"
    os.environ["CARGO_TARGET_DIR"] = str(target)
    executable = target / "debug/crab-server"
    receipt = "debug/build/crab-server-*/output"
    # Only dependency artifacts may come from the prepared image.
    assert not any(target.glob(receipt)) and not os.path.lexists(executable)
    if binary:
        # A repaired guest still has the broken base as HEAD. Use the pinned
        # source revision only after checking the complete corrected tree.
        if revision is None:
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
    if not __debug__ or len(sys.argv) < 2:
        raise SystemExit(2)
    mode, *args = sys.argv[1:]
    if mode == "repair":
        if len(args) != 2 or not all(re.fullmatch("[0-9a-f]{40}", item) for item in args):
            raise SystemExit(2)
    elif args or mode not in ("ui", "server", "binary", "regression"):
        raise SystemExit(2)
    os.environ.update(RAYON_NUM_THREADS="2", GOMAXPROCS="2", npm_config_offline="true",
                      CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0", TOKIO_WORKER_THREADS="2")
    try:
        verify_inputs(args[0] if args else None)
        if mode in ("repair", "regression"):
            issue_regression(mode == "repair")
        manifest_digest = ui(mode)
        if mode != "ui":
            server(mode in ("binary", "repair"), manifest_digest, args[1] if args else None)
    except Exception:
        # Only fixed status markers and numeric receipts may leave the guest.
        raise SystemExit(1) from None
