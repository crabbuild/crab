#!/usr/bin/env python3
"""Prepare, sign, install and check offline Linux ARM64 Pi worker media."""

import argparse
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = (Path(__file__).resolve().parent / "../../..").resolve()
NODE = "node-v24.15.0-linux-arm64"
NODE_SHA256 = "f3d5a797b5d210ce8e2cb265544c8e482eaedcb8aa409a8b46da7e8595d0dda0"
LIMIT = 256 << 20
LOCK = "package-lock.json"
INPUTS = {
    "worker.ts": "packages/agent-worker/worker.ts",
    LOCK: "packages/agent-worker/package-lock.json",
    "package.json": "packages/agent-worker/package.json",
    "gateway.rs": "crates/crab-server/src/api/agents/gateway.rs",
}
CORE = "node_modules/@earendil-works/pi-agent-core/package.json"


def require(ok, message):
    if not ok:
        raise ValueError(message)


def sha(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        while block := stream.read(1 << 20):
            digest.update(block)
    return digest.hexdigest()


def identity(source):
    require(re.fullmatch("[a-f0-9]{40}", source), "expected full server source revision")
    return {"schema": "crab.agent.worker.v1", "protocol": 1, "platform": "linux/arm64",
            "source": source, "node": NODE, "node_archive_sha256": NODE_SHA256}


def stage_inputs(root, source, tree):
    # A source label on dirty checkout bytes would misidentify the worker
    # embedded in the released server. Read the actual commit, including its lock.
    identity(source)
    git = ["git", "--no-replace-objects", "-C", root]
    require(subprocess.check_output([*git, "cat-file", "-t", source]) == b"commit\n",
            "source must be a Git commit")
    for name, path in INPUTS.items():
        entry = subprocess.check_output([*git, "ls-tree", source, "--", path])
        require(entry.startswith(b"100644 blob "), f"missing regular file at source: {path}")
        with (tree / name).open("xb") as dest:
            subprocess.run([*git, "cat-file", "blob", f"{source}:{path}"], stdout=dest, check=True)


def require_protected(path):
    # An owner can restore write permission even on a 0444 file.
    require(path.stat().st_uid != os.geteuid() and not os.access(path, os.W_OK),
            f"service account owns or can modify {path}")


def tree_entries(directory):
    # rglob can silently skip unreadable subtrees during verification.
    # Every directory in an installation must lead to a signed file.
    entries = list(directory.iterdir())
    require(entries, "empty directory in locked installation")
    for path in entries:
        require(not path.is_symlink(), "unexpected link in locked installation")
        yield path
        if path.is_dir():
            yield from tree_entries(path)


def archive_tree(tree, dest, *, installed=False):
    with tarfile.open(fileobj=dest, mode="w|", format=tarfile.PAX_FORMAT) as archive:
        for path in sorted(tree_entries(tree)):
            if installed:
                require_protected(path)
            if path.is_dir():
                continue
            require(path.is_file(), "unexpected special file in locked installation")
            entry = tarfile.TarInfo(path.relative_to(tree).as_posix())
            entry.mode = 0o555 if entry.name == "node" else 0o444
            entry.size = path.stat().st_size
            require(archive.offset + entry.size <= LIMIT, "oversized worker bundle")
            with path.open("rb") as stream:
                archive.addfile(entry, stream)


def manifest_bytes(tree, source, digest):
    manifest = identity(source)
    manifest["inputs"] = {name: sha(tree / name) for name in INPUTS}
    manifest["worker_sha256"] = digest
    return (json.dumps(manifest, sort_keys=True) + "\n").encode("ascii")


def pack(tree, media, source):
    bundle = media / "worker.tar"
    with bundle.open("xb") as dest:
        archive_tree(tree, dest)
    require(bundle.stat().st_size <= LIMIT, "oversized worker bundle")
    (media / "worker.json").write_bytes(manifest_bytes(tree, source, sha(bundle)))


def prepare(node, output, source):
    require(not output.exists() and not output.is_symlink(), "use a new versioned directory")
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        tree = Path(temp) / "worker"
        media = Path(temp) / "media"
        tree.mkdir()
        media.mkdir()
        stage_inputs(ROOT, source, tree)
        require(sha(node) == NODE_SHA256, "unexpected Node archive")
        with tarfile.open(node, "r:xz") as archive:
            member = archive.getmember(f"{NODE}/bin/node")
            require(member.isfile(), "missing Node binary")
            with archive.extractfile(member) as binary, (tree / "node").open("xb") as target:
                shutil.copyfileobj(binary, target)
        # Resolve solely from the release builder's populated cache. Never
        # collect the source checkout's node_modules or any npm credentials.
        subprocess.run(["npm", "ci", "--offline", "--omit=dev", "--ignore-scripts",
                        "--no-bin-links", "--no-audit", "--no-fund", "--os=linux", "--cpu=arm64"],
                       cwd=tree, check=True)
        require((tree / CORE).is_file(), "missing pinned Pi runtime")
        pack(tree, media, source)
        media.rename(output)


def read_manifest(media):
    path = media / "worker.json"
    require(path.is_file() and not path.is_symlink(), "expected regular worker.json")
    with path.open("rb") as manifest:
        raw = manifest.read(4097)
    require(len(raw) <= 4096, "oversized worker manifest")
    return raw


def copy_bundle(media, bundle):
    path = media / "worker.tar"
    require(path.is_file() and not path.is_symlink(), "expected regular worker.tar")
    with path.open("rb") as src, bundle.open("xb") as dest:
        total = 0
        while block := src.read(1 << 20):
            total += len(block)
            require(total <= LIMIT, "oversized worker bundle")
            dest.write(block)
    require(total, "empty worker bundle")
    # Authenticate the staged copy that will be unpacked or distributed.
    return sha(bundle)


def release_public_key(key):
    public = subprocess.run(["openssl", "pkey", "-pubin", "-in", key, "-outform", "DER"],
                            capture_output=True, check=True).stdout
    require(len(public) == 44 and public.startswith(bytes.fromhex("302a300506032b6570032100")),
            "expected an independent Ed25519 release public key")
    return public


def sign(media, output, source, sha256, release_key, key):
    require(not output.exists() and not output.is_symlink(), "use a new versioned directory")
    raw = read_manifest(media)
    require(hashlib.sha256(raw).hexdigest() == sha256, "expected the reviewed manifest SHA-256")
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp) / "dist"
        stage.mkdir()
        # Rebuild the manifest from trusted Git blobs and the actual distribution
        # bytes. The signer never extracts candidate files or runs package scripts.
        stage_inputs(ROOT, source, Path(temp))
        digest = copy_bundle(media, stage / "worker.tar")
        require(raw == manifest_bytes(Path(temp), source, digest),
                "candidate differs from reviewed source or archive")
        public = release_public_key(key)
        signer = subprocess.run(["openssl", "pkey", "-in", release_key, "-pubout", "-outform", "DER"],
                                capture_output=True, check=True).stdout
        require(public == signer, "signing key does not match release public key")
        manifest = stage / "worker.json"
        manifest.write_bytes(raw)
        subprocess.run(["openssl", "pkeyutl", "-sign", "-inkey", release_key, "-rawin",
                        "-in", manifest, "-out", stage / "worker.sig"], check=True, capture_output=True)
        record = verify(stage, key, source)
        stage.rename(output)
    print(json.dumps({"source": source, "platform": record["platform"], "protocol": record["protocol"],
                      "manifest_sha256": sha256, "worker_sha256": digest,
                      "public_key_sha256": hashlib.sha256(public).hexdigest()}, sort_keys=True))


def verify(media, key, source):
    raw = read_manifest(media)
    signature = media / "worker.sig"
    require(signature.is_file() and not signature.is_symlink() and signature.stat().st_size == 64,
            "invalid signed manifest")
    release_public_key(key)
    # Parse only the exact bytes OpenSSL verified, even for removable media.
    with tempfile.NamedTemporaryFile() as data:
        data.write(raw)
        data.flush()
        subprocess.run(["openssl", "pkeyutl", "-verify", "-pubin", "-inkey", key, "-rawin",
                        "-in", data.name, "-sigfile", signature], check=True, capture_output=True)
    manifest = json.loads(raw)
    expected = identity(source)
    require(isinstance(manifest, dict) and expected.items() <= manifest.items(),
            "different worker release")
    return manifest


def install(media, output, source, key):
    require(not output.exists() and not output.is_symlink(), "use a new versioned directory")
    require(sys.platform == "linux" and platform.machine() == "aarch64", "requires Linux ARM64")
    manifest = verify(media, key, source)
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        tree = Path(temp) / "worker"
        tree.mkdir()
        bundle = Path(temp) / "worker.tar"
        require(copy_bundle(media, bundle) == manifest["worker_sha256"], "worker digest mismatch")
        with tarfile.open(bundle, "r:") as archive:
            for entry in archive:
                name = PurePosixPath(entry.name)
                require(entry.type == tarfile.REGTYPE and not entry.sparse and not name.is_absolute()
                        and ".." not in name.parts and name.as_posix() == entry.name
                        and (entry.name in (*INPUTS, "node") or entry.name.startswith("node_modules/")),
                        "invalid worker member")
                target = tree / name
                target.parent.mkdir(parents=True, exist_ok=True)
                with archive.extractfile(entry) as stream, target.open("xb") as dest:
                    shutil.copyfileobj(stream, dest)
                target.chmod(0o555 if entry.name == "node" else 0o444)
        require((tree / "node").is_file() and (tree / CORE).is_file(), "incomplete worker")
        require(manifest["inputs"] == {name: sha(tree / name) for name in INPUTS}, "input mismatch")
        tree.rename(output)


class DigestSink:
    """Hash the same canonical tar stream without writing a second copy."""

    def __init__(self):
        self.digest = hashlib.sha256()

    def write(self, data):
        self.digest.update(data)
        return len(data)


def check_tree(worker, manifest):
    require(worker.is_absolute() and worker.resolve(strict=True) == worker,
            "use the absolute versioned installation path")
    for directory in (worker, *worker.parents):
        require_protected(directory)
    sink = DigestSink()
    archive_tree(worker, sink, installed=True)
    require(sink.digest.hexdigest() == manifest["worker_sha256"], "installed worker digest mismatch")
    require(manifest["inputs"] == {name: sha(worker / name) for name in INPUTS}, "input mismatch")
    require((worker / CORE).is_file() and os.access(worker / "node", os.X_OK),
            "incomplete worker or Node execution denied")


def probe(worker):
    # Match api/agents/worker.rs. Do not fall back to unsandboxed Node if
    # the serving account cannot create namespaces or traverse the installation.
    command = ["/usr/bin/bwrap", "--unshare-all", "--die-with-parent", "--new-session",
               "--cap-drop", "ALL", "--dev", "/dev", "--proc", "/proc", "--dir", "/worker"]
    for path in ("/lib", "/lib64", "/usr/lib", "/usr/lib64", "/usr/share", "/etc/ld.so.cache"):
        command.extend(("--ro-bind-try", path, path))
    command.extend(("--ro-bind", worker / "node_modules", "/worker/node_modules",
                    "--ro-bind", worker / "node", "/node", "--chdir", "/worker", "--", "/node",
                    "--permission", "--max-old-space-size=128", "--allow-fs-read=/worker/node_modules",
                    "--input-type=module-typescript", "--eval", (worker / "worker.ts").read_text("utf8")))
    tool = {"name": "search_code", "description": "Find literal text in source files",
            "parameters": {"type": "object", "properties": {"query": {"type": "string"},
                           "directory": {"type": "string"}}, "required": ["query"],
                           "additionalProperties": False}}
    ask = {"prompt": "Find blue", "system": "Offline check", "tools": [tool]}
    call = {"id": "lookup", "name": tool["name"], "arguments": {"query": "blue"}}
    answer = [{"type": "text", "text": "Found blue"}]

    def frame(seq, kind, data):
        return {"v": 1, "attempt": "preflight", "seq": seq, "type": kind, "data": data}

    inputs = [
        frame(0, "start", {"model": "deepseek-flash", "ask": ask}),
        frame(1, "model.complete", {"content": [{"type": "toolCall", **call}], "input": 5, "output": 2}),
        frame(2, "tool.result", "blue"),
        frame(3, "model.complete", {"content": answer, "input": 10, "output": 2}),
        frame(4, "finished", None),
    ]
    data = "".join(json.dumps(item) + "\n" for item in inputs).encode()
    try:
        result = subprocess.run(command, env={}, input=data, capture_output=True, timeout=20)
    except subprocess.TimeoutExpired:
        raise ValueError("isolated Pi check timed out") from None
    require(result.returncode == 0, "isolated Pi failed, check bwrap and installation access")
    messages = [{"role": "system", "content": ask["system"]}, {"role": "user", "content": ask["prompt"]}]
    tools = [{"type": "function", "function": tool}]
    history = messages + [
        {"role": "assistant", "content": None, "tool_calls": [{"type": "function", "id": call["id"],
         "function": {"name": tool["name"], "arguments": '{"query":"blue"}'}}]},
        {"role": "tool", "tool_call_id": call["id"], "content": "blue"},
    ]
    expected = [frame(1, "model.request", {"messages": messages, "tools": tools}),
                frame(2, "tool.call", call),
                frame(3, "model.request", {"messages": history, "tools": tools}),
                frame(4, "finish", answer)]
    require([json.loads(line) for line in result.stdout.splitlines()] == expected,
            "unexpected worker protocol transcript")


def check(media, worker, source, key):
    require(sys.platform == "linux" and platform.machine() == "aarch64", "requires Linux ARM64")
    require(os.geteuid() != 0, "run the check as the serving account")
    manifest = verify(media, key, source)
    check_tree(worker, manifest)
    probe(worker)
    print(json.dumps({"source": source, "worker_sha256": manifest["worker_sha256"],
                      "protocol": manifest["protocol"], "isolated_pi": "passed"}, sort_keys=True))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(required=True)
    for action in (prepare, sign, install, check):
        cmd = commands.add_parser(action.__name__)
        cmd.add_argument("--source", required=True)
        cmd.add_argument("--worker" if action == check else "--output", type=Path, required=True)
        cmd.set_defaults(action=action)
        if action == prepare:
            cmd.add_argument("--node", type=Path, required=True)
        else:
            cmd.add_argument("--media", type=Path, required=True)
            cmd.add_argument("--key", type=Path, required=True, help="trusted release public key")
        if action == sign:
            cmd.add_argument("--release-key", type=Path, required=True, help="offline Ed25519 private key")
            cmd.add_argument("--sha256", required=True, help="independently reviewed worker.json SHA-256")
    args = vars(parser.parse_args())
    try:
        args.pop("action")(**args)
    except (KeyError, OSError, ValueError, tarfile.TarError, subprocess.CalledProcessError) as error:
        sys.exit(f"Agent worker {error}")
