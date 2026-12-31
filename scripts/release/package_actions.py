#!/usr/bin/env python3
"""Build an offline Actions installer and a separate, data-only platform archive."""

import argparse
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
from zipfile import ZipFile, ZipInfo

if __package__:
    from . import verify_actions_catalog as catalog
else:
    import verify_actions_catalog as catalog


def package(media, output, key, source, platform):
    catalog.require(not output.exists(), "distribution directory already exists")
    with tempfile.TemporaryDirectory(dir=output.parent) as temp:
        stage = Path(temp) / "release"
        stage.mkdir()
        installer = stage / "crab-actions.pyz"
        # Publish code and pins separately from the media they authenticate.
        # Fixed ZipInfo timestamps keep identical builds byte-for-byte reproducible.
        with ZipFile(installer, "x") as app:
            for name, path in (("__main__.py", Path(catalog.__file__)),
                               ("actions_image.py", Path(__file__).with_name("actions_image.py")),
                               ("inputs.sha256", catalog.PINS)):
                app.writestr(ZipInfo(name), path.read_bytes())

        bundle = stage / "media.tar"
        with tarfile.open(bundle, "x", format=tarfile.USTAR_FORMAT) as archive:
            for name in ("catalog.json", "catalog.sig", *catalog.payloads(platform)):
                path = media / name
                catalog.require(path.is_file() and not path.is_symlink(), f"expected regular file: {name}")
                entry = catalog.bundle_entry(name, path.stat().st_size)
                with path.open("rb") as data:
                    archive.addfile(entry, data)

        # Check the final bytes with the exact standalone installer being shipped.
        # A failed signature, changed input or bad build must leave no release.
        result = subprocess.run([
            sys.executable, "-I", installer, bundle, "--key", key, "--source", source,
            "--platform", platform, "--unpack-to", Path(temp) / "verified",
        ], check=True, stdout=subprocess.PIPE)
        receipt = json.loads(result.stdout)
        for artifact in (installer, bundle):
            with artifact.open("rb") as data:
                receipt[artifact.name] = catalog.digest(data)
        stage.rename(output)
        return receipt


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("media", type=Path)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--key", type=Path, required=True)
    parser.add_argument("--source", required=True)
    parser.add_argument("--platform", choices=["linux/arm64", "linux/amd64"], required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(package(**vars(args)), sort_keys=True))
    except (OSError, ValueError, subprocess.CalledProcessError, tarfile.TarError) as error:
        sys.exit(f"Actions packaging failed: {error}")
