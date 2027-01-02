"""Exercise real Git history and two distinct large files on private loopback RustFS.

Run with a local source repository, a scratch volume and the built crab binary.
Set --file-mib 21504 for two 21 GiB files. Only the disposable clone is changed.
Timings include process launch. The printed byte counts describe logical payloads.
"""

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

from run_add_commit_push_rustfs_smoke import sha256_file
from run_large_file_edits_rustfs import GIB, MIB, write_payload
from run_serverless_git_rustfs import main


def qualify(root, env, source, mib):
    size = mib * MIB
    writer = root / "writer"
    reader = root / "reader"
    fetcher = root / "fetcher"
    remote = "crab://real-transfers/models"
    for client in (writer, reader, fetcher):
        (root / (client.name + "-home")).mkdir()

    def run(client, *args, cwd=None, label=None):
        home = root / (client.name + "-home")
        measure_rss = label and sys.platform == "darwin"
        command = ["/usr/bin/time", "-l", *args] if measure_rss else args
        client_env = dict(env, HOME=str(home), CRAB_CACHE_DIR=str(home / "cache"))
        started = time.monotonic()
        result = subprocess.run(command, cwd=cwd or client, env=client_env,
                                capture_output=True, timeout=3600)
        elapsed = time.monotonic() - started
        if result.returncode:
            message = result.stderr.decode(errors="replace")
            for key in ("AWS_ACCESS_KEY_ID", "AWS_SECRET_ACCESS_KEY"):
                message = message.replace(env[key], "[redacted]")
            raise RuntimeError(f"{args[0]} {args[1]} exited {result.returncode}: {message[-2000:]}")
        if label:
            record = {"operation": label, "seconds": round(elapsed, 4)}
            if measure_rss:
                rss = re.search(rb"(\d+) +maximum resident set size", result.stderr)
                record["peak_rss_bytes"] = int(rss[1])
            print(json.dumps(record), flush=True)
        return result.stdout

    def tip(client, revision="HEAD"):
        return run(client, "git", "rev-parse", revision).decode().strip()

    run(writer, "aws", "--endpoint-url", env["AWS_ENDPOINT_URL"], "s3api",
        "create-bucket", "--bucket", "real-transfers", cwd=root)
    run(writer, "git", "clone", "--no-local", "--no-tags", "--single-branch",
        str(source), writer.name, cwd=root)
    run(writer, "git", "remote", "set-head", "origin", "--delete")
    run(writer, "git", "remote", "remove", "origin")
    run(writer, "git", "branch", "-M", "main")
    base = tip(writer)
    count = int(run(writer, "git", "rev-list", "--count", "HEAD"))
    print(json.dumps({"source": base, "commits": count, "file_bytes": size}), flush=True)
    run(writer, "crab", "configure", remote, "--provider", "s3", "--track", "*.crabdata")
    run(writer, "git", "add", "crab.toml", ".gitattributes")
    run(writer, "git", "commit", "-qm", "Configure storage")
    run(writer, "crab", "push", "origin", "HEAD:refs/heads/main", label="seed")
    seed = tip(writer)
    run(reader, "crab", "clone", "--branch", "main", "--lazy", remote, reader.name,
        cwd=root, label="seed_clone")
    assert tip(reader) == seed
    expected = {}
    for name in ("first.crabdata", "second.crabdata"):
        path = writer / name
        print(f"Writing {name}", flush=True)
        write_payload(path, mib, "entropy", name)
        assert path.stat().st_size == size
        expected[name] = sha256_file(path)
        print(json.dumps({"file": name, "sha256": expected[name]}), flush=True)
        run(writer, "crab", "add", name, label=f"add_{name}")
        run(writer, "git", "commit", "-qm", f"Add {name}")
        assert int(run(writer, "git", "cat-file", "-s", f"HEAD:{name}")) <= 256
        pointer = run(writer, "git", "show", f"HEAD:{name}")
        assert f"size {size}".encode() in pointer.splitlines()
        run(writer, "crab", "push", "origin", "main", label=f"push_{name}")
        # Retain only the pointer between pushes to bound space on the test disk.
        path.write_bytes(pointer)
    head = tip(writer)
    assert len(set(expected.values())) == 2
    # Both readers must recover from the object store without the source or its cache.
    shutil.rmtree(writer)
    shutil.rmtree(root / "writer-home")
    run(reader, "git", "fetch", "origin", label="git_fetch")
    assert tip(reader, "origin/main") == head and tip(reader) == seed
    assert all(not (reader / name).exists() for name in expected)

    run(fetcher, "crab", "clone", "--branch", "main", "--lazy", remote, fetcher.name,
        cwd=root, label="lazy_clone")
    assert tip(fetcher) == head
    pointers = {name: run(fetcher, "git", "show", f"HEAD:{name}") for name in expected}
    fetched = json.loads(run(fetcher, "crab", "fetch", "--include", "*.crabdata", "--json",
                             label="crab_fetch"))["data"]
    assert fetched["objects_fetched"] == 2 and fetched["bytes_downloaded"] == 2 * size, fetched
    for name, pointer in pointers.items():
        assert (fetcher / name).stat().st_size == len(pointer)
        assert (fetcher / name).read_bytes() == pointer
    shutil.rmtree(fetcher)
    shutil.rmtree(root / "fetcher-home")

    (reader / ".crab/local.toml").write_text(
        '[checkout]\nlazy = true\n[hydrate]\nauto = true\ninclude = ["*.crabdata"]\n'
    )
    pulled = json.loads(run(reader, "crab", "pull", "--json", label="crab_pull"))["data"]
    assert pulled["changed_files"] == 2 and pulled["hydrated"] == 2, pulled
    assert tip(reader) == head and tip(reader, "HEAD~3") == base
    for name, digest in expected.items():
        path = reader / name
        assert path.stat().st_size == size and sha256_file(path) == digest, name
    run(reader, "git", "fsck", "--full")
    print(json.dumps({"verified_bytes": 2 * size, "head": head}), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--source", type=Path, required=True)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--file-mib", type=int, default=16)
    args = parser.parse_args()
    if not __debug__ or not args.source.is_dir() or args.file_mib < 1:
        parser.error("Use a local repository, positive size and Python assertions")
    if shutil.disk_usage(args.root).free < args.file_mib * MIB * 6 + 10 * GIB:
        parser.error("Insufficient space for two files, staging, store, cache and reserve")
    with tempfile.TemporaryDirectory(prefix="crab-transfers-", dir=args.root) as scratch:
        main(Path(scratch), args.binary.resolve(), standalone=lambda root, env:
             qualify(root, env, args.source.resolve(), args.file_mib))
