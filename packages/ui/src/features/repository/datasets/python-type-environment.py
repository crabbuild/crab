"""Collect bounded analyzer inputs from compatible packages installed in Pyodide."""

import re as _crab_re
from importlib.metadata import distributions as _crab_distributions
from pathlib import PurePosixPath as _crab_posix


def _crab_package_types(direct):
    files = {}
    remaining = 4_000_000
    candidates = []
    for package in _crab_distributions():
        if package.name in {"micropip", "pip"}:
            continue
        package_name = _crab_re.sub(r"[-_.]+", "-", package.name.lower())
        transitive = package_name not in direct
        paths = {str(path): path for path in package.files or ()}
        for name, path in paths.items():
            parts = _crab_posix(name).parts
            if not parts or any(
                part in {"/", "..", "__pycache__", "tests", "test"}
                or part.endswith((".dist-info", ".data"))
                for part in parts
            ):
                continue
            stub = path.suffix == ".pyi" or path.name == "py.typed"
            if not stub and (path.suffix != ".py" or str(path.with_suffix(".pyi")) in paths):
                continue
            # Keep import roots and the user's direct packages visible even when
            # a large transitive dependency could fill the entire analyzer budget.
            priority = (len(parts) > 2, transitive, not stub, len(parts), name)
            candidates.append((priority, package, path))
    for _, package, path in sorted(candidates, key=lambda item: item[0]):
        try:
            local = package.locate_file(path)
            size = local.stat().st_size
            if size > min(650_000, remaining):
                continue
            source = local.read_text(encoding="utf-8")
        except (OSError, UnicodeError):
            continue
        files["/crab-env/" + str(path)] = source
        remaining -= size
        if remaining <= 0 or len(files) >= 900:
            break
    return files
