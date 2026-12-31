"""Verify the files installed by the offline Actions runner image build."""

import gzip
import hashlib
from pathlib import PurePosixPath
import re
import tarfile
import tempfile


LAYER = "application/vnd.oci.image.layer.v1.tar"
DOCKER_GZIP = "application/vnd.docker.image.rootfs.diff.tar.gzip"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def digest(stream):
    sha = hashlib.sha256()
    for block in iter(lambda: stream.read(1024 * 1024), b""):
        sha.update(block)
    return sha.hexdigest()


def path(name):
    value = PurePosixPath(name)
    require(not value.is_absolute() and ".." not in value.parts, "invalid image path")
    return value


def identity(archive, item, *, source=False):
    if item.issym():
        return ("link", item.linkname)
    require(item.isfile() and not item.issparse(), "expected regular runner file")
    with archive.extractfile(item) as data:
        # GNU tar masks the source archive's group write bit at install.
        return (item.mode & (0o7755 if source else 0o7777), digest(data))


class InstalledTools:
    """Compare an immutable install with the verified input trees, without extraction."""

    def __init__(self):
        self.files = {}
        self.roots = set()
        self.directories = set()

    def add(self, source, name, arch):
        # Mirror install_inputs.sh. Node 20 supplies only the action runtime.
        # Node 22 includes npm, symlinks and the tool cache completion marker.
        runtime = name.startswith("node-v20.")
        if runtime:
            root = PurePosixPath("probe/runtime")
        elif name.startswith("node-"):
            match = re.fullmatch(r"node-v(22\.\d+\.\d+)-linux-" + arch + r"\.tar\.gz", name)
            require(match, "unexpected Node distribution")
            root = PurePosixPath("probe/cache/tool_cache/node", match[1], arch)
            self.files[root.with_suffix(".complete")] = (0o644, hashlib.sha256(b"").hexdigest())
        else:
            match = re.fullmatch(r"(checkout|setup-node)-[0-9a-f]{40}\.tar\.gz", name)
            require(match, "unexpected action distribution")
            root = PurePosixPath("probe", match[1])
        require(root not in self.roots, "ambiguous runner input")
        self.roots.add(root)
        before = len(self.files)
        with tarfile.open(fileobj=source, mode="r|gz") as archive:
            for item in archive:
                if item.isdir():
                    continue
                parts = path(item.name).parts
                require(len(parts) > 1, "missing input archive prefix")
                if runtime and parts[1:] != ("bin", "node"):
                    continue
                target = root.joinpath(*parts[1:])
                require(target not in self.files, "duplicate runner input")
                self.files[target] = identity(archive, item, source=True)
                self.directories.update(target.parents)
        require(len(self.files) > before, "empty runner input")

    def check(self, archive):
        for item in archive:
            target = path(item.name)
            # Installation is additive. Never guess how a later overlay
            # removal, directory replacement or alias would change the tree.
            if target.parts in ((".wh.probe",), (".wh..wh..opq",)):
                raise ValueError("runner tree whiteout")
            if not target.parts or target.parts[0] != "probe":
                continue
            if target.name.startswith(".wh."):
                raise ValueError("runner tree whiteout")
            if len(target.parts) == 1:
                require(item.isdir() and item.mode & 1, "invalid runner root")
                continue
            if target.parts[1] not in ("runtime", "cache", "checkout", "setup-node"):
                continue
            if item.isdir():
                require(target in self.directories and item.mode & 1, f"invalid runner directory: {target}")
                continue
            expected = self.files.pop(target, None)
            require(expected is not None and identity(archive, item) == expected,
                    f"unexpected or changed runner file: {target}")

    def finish(self):
        if self.files:
            raise ValueError(f"missing runner file: {next(iter(self.files))}")


def uncompressed(stream, kind):
    if kind == LAYER:
        return stream
    if kind in (LAYER + "+gzip", DOCKER_GZIP):
        return gzip.GzipFile(fileobj=stream)
    require(kind == LAYER + "+zstd", "invalid OCI layer")
    try:
        from compression import zstd
    except ImportError as error:
        raise ValueError("zstd layers require Python 3.14 or newer") from error
    return zstd.ZstdFile(stream)


def check_layer(stream, kind, diff_id, remaining, tools):
    # The manifest identifies compressed bytes. The runtime also relies on
    # the configuration's digest of the uncompressed tar, including padding.
    sha = hashlib.sha256()
    with uncompressed(stream, kind) as data, tempfile.TemporaryFile() as layer:
        for block in iter(lambda: data.read(1024 * 1024), b""):
            remaining -= len(block)
            require(remaining >= 0, "excessive expanded image size")
            sha.update(block)
            if tools is not None:
                layer.write(block)
        require(diff_id == "sha256:" + sha.hexdigest(), "OCI DiffID mismatch")
        if tools is not None:
            layer.seek(0)
            with tarfile.open(fileobj=layer, mode="r:") as archive:
                tools.check(archive)
                layer.seek(archive.offset)
                for block in iter(lambda: layer.read(1024 * 1024), b""):
                    require(not block.strip(b"\x00"), "unexpected trailing layer content")
    return remaining
