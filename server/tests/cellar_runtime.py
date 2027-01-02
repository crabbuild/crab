"""Check the SDK identity in server qualification against the workspace lock."""

from pathlib import Path
import tomllib


def verify_cellar_runtime(runtime):
    # Match server/build.rs. Different Git revisions can share the same SDK version.
    with (Path(__file__).resolve().parents[2] / "Cargo.lock").open("rb") as lock:
        packages = tomllib.load(lock)["package"]
    (sdk,) = (package for package in packages if package["name"] == "cellule")
    version = sdk["version"]
    revision = sdk.get("source", "").rpartition("#")[2]
    if len(revision) >= 9:
        version += "+" + revision[:9]
    actual = runtime["runtime"], runtime["version"]
    if actual != ("cellar", version):
        raise AssertionError(f"Expected cellar {version}, got {actual!r}")
