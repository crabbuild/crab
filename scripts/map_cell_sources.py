"""Print a source inventory for a pinned server checkout. No Cargo build required."""

import argparse
from collections import defaultdict
from pathlib import Path
import re


ROOT = Path(__file__).resolve().parents[1] / "server/src"
OP = re.compile(
    r"impl (?:crate::cells::application::)?(Read|Mutation) for (\w+) \{"
    r"[^{}]*?const ID: u32 = ([\d_]+);"
)
DIRECT = re.compile(r"\b(?:crate|super)::\w+(?:::\w+)*")
USE = re.compile(r"^\s*(?:pub(?:\([^)]+\))? )?use ((?:crate|super|self)::[^;]+);", re.M)


def test_file(path):
    return "tests" in path.parts or path.stem == "tests" or path.stem.endswith("_tests")


def operations(files):
    classes = {}
    for path in files:
        if path.parts[0] != "cells":
            continue
        text = (ROOT / path).read_text()
        name = re.search(r'const CLASS: &str = "(\w+)";', text)
        namespace = re.search(r'const NAMESPACE: &str = "(\w+)";', text)
        if name and namespace:
            classes[path.parts[1].split(".")[0]] = (name[1], namespace[1])

    # The log implements a read for ActionRun. The external organization
    # fixtures inherit Bootstrap::CLASS rather than declaring a new class.
    classes["action_logs"] = classes["actions"]
    classes["organization_sources"] = classes["organization"]
    rows = {}
    for path in files:
        text = (ROOT / path).read_text()
        matches = list(OP.finditer(text))
        if len(matches) != len(re.findall(r"const\s+ID\s*:\s*u32\s*=", text)):
            raise ValueError(f"{path}: inspect unrecognized operation definitions")
        for match in matches:
            name, namespace = classes[path.parts[1].split(".")[0]]
            key = name, match[1], int(match[3])
            if key in rows:
                raise ValueError(f"duplicate {key}: {path} and {rows[key]}")
            line = text.count("\n", 0, match.start()) + 1
            fixture = test_file(path) or text[:match.start()].rstrip().endswith("#[cfg(test)]")
            rows[key] = namespace, match[2], "test" if fixture else "source", f"{path}:{line}"
    if not rows:
        raise ValueError("expected numeric operations in the Phase 4 baseline checkout")
    yield "class", "kind", "id", "namespace", "command", "scope", "implementation"
    for key, row in sorted(rows.items()):
        yield key + row


def leaves(tree):
    """Expand grouped imports, including nested braces, one path per leaf."""
    stack = []
    path = []
    for token in re.findall(r"\w+|[{},*]", re.sub(r"//[^\n]*", "", tree)):
        if token == "{":
            stack.append(path)
            path = []
        elif token in (",", "}"):
            if path:
                yield sum(stack, []) + path
            path = []
            if token == "}":
                stack.pop()
        else:
            path.append(token)
    if path:
        yield path


def area(parts, cell_modules):
    if not parts or not parts[0].islower():
        return "root"
    if parts[0] == "cells" and len(parts) > 1 and parts[1] in cell_modules:
        return "cells/" + parts[1]
    return parts[0]


def imports(files):
    modules = {p.parts[1].split(".")[0] for p in files if p.parts[0] == "cells"}
    edges = defaultdict(set)
    for path in files:
        if test_file(path):
            continue
        parts = list(path.with_suffix("").parts)
        if parts[-1] in {"mod", "lib", "main"}:
            parts.pop()
        source = area(parts, modules)
        text = re.sub(r"//[^\n]*", "", (ROOT / path).read_text())
        text = re.sub(r"pub\(in [^)]+\)", "", text)
        paths = [leaf for tree in USE.findall(text) for leaf in leaves(tree)]
        paths.extend(p.split("::") for p in DIRECT.findall(USE.sub("", text)))
        for leaf in paths:
            target = [] if leaf[0] == "crate" else parts.copy()
            for part in leaf:
                if part == "super":
                    target = target[:-1]
                elif part not in ("crate", "self"):
                    target.append(part)
            dest = area(target, modules)
            if source != dest and (source.startswith("cells") or dest.startswith("cells")):
                edges[source, dest].add(str(path))
    yield "importer", "imports", "file_count", "example"
    for key, paths in sorted(edges.items()):
        yield key + (len(paths), min(paths))


def state(files):
    yield "file", "Server", "Arc<Server>"
    for path in files:
        if test_file(path) or path.parts[0] != "cells":
            continue
        text = re.sub(r"//[^\n]*", "", (ROOT / path).read_text())
        count = len(re.findall(r"\bServer\b", text))
        if count:
            yield path, count, len(re.findall(r"\bArc<(?:(?:\w+)::)*Server>", text))


if __name__ == "__main__":
    reports = {"operations": operations, "imports": imports, "state": state}
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", choices=reports)
    args = parser.parse_args()
    for row in reports[args.report](sorted(p.relative_to(ROOT) for p in ROOT.rglob("*.rs"))):
        print(*row, sep="\t")
