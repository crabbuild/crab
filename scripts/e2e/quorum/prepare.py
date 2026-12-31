"""Assemble a loopback-only benchmark in a private copy of Cellule's pinned perf lab."""

import shutil
import subprocess
import sys
from pathlib import Path

REVISION = "f104f93858d2877ca4ff40c5dee4701af2e67c56"


def prepare(source, dest):
    dest.mkdir(mode=0o700)
    archive = dest / "lab.tar"
    subprocess.run(
        ["git", "-C", source, "archive", "-o", archive, REVISION], check=True
    )
    subprocess.run(["tar", "-xf", archive, "-C", dest], check=True)
    archive.unlink()
    # Only the performance hosts change. Build with the archived SDK and lockfile.
    perf = dest / "tools/perf"
    app = perf / "primitive_app.rs"
    app.rename(perf / "fixture.rs")
    shutil.copyfile(Path(__file__).with_name("ref_cell.rs"), app)
    cells = Path(__file__).resolve().parents[3] / "server/src/cells"
    shutil.copyfile(cells / "repository/git_log/authority.rs", perf / "authority.rs")
    shutil.copyfile(cells / "schema.sql", perf / "schema.sql")
    shutil.copyfile(Path(__file__).with_name("git.rs"), perf / "git.rs")
    host = perf / "raft_node.rs"
    original = host.read_text()
    # Retain the three-voter placement and TLS transport from the lab.
    host.write_text(
        original[: original.index("#[path =")]
        + "mod object_clients; mod primitive_app; mod primitive_raft; mod raft_setup; "
        "mod raft_groups; mod raft_limits; mod embedded;\n"
        + original[original.index("use anyhow::") : original.index("fn graph(")]
        + original[
            original.index("#[derive(Clone, Copy)]") : original.index("#[tokio::main")
        ]
        .replace(
            '|port| format!("{network}.{}:{port}", n + 10).parse()',
            "|port| -> Result<std::net::SocketAddr> { Ok(socket(n, port)?.parse()?) }",
        )
        .replace(
            "raft_disaster::node_id(n, generation)?",
            "NodeId::new([n + generation * 32; 16])?",
        )
        .replace('"/config/process', '"config/process')
        + Path(__file__).with_name("loopback.rs").read_text()
    )
    raft = perf / "primitive_raft.rs"
    text = (
        raft.read_text()
        .replace(
            "LogOpenMode::Create",
            'if std::env::var_os("CRAB_RESUME").is_some() {LogOpenMode::Resume} else {LogOpenMode::Create}',
        )
        .replace('"/config/', '"config/')
        .replace(
            'PathBuf::from("/data")',
            'PathBuf::from(std::env::var("CELLULE_PERF_DATA_DIR")?)',
        )
        .replace('"http://rustfs:9000"', 'std::env::var("STORE_URL")?')
        .replace('format!("{network}.{}:8081", i + 10)', "socket(i, 8081)?")
    )
    for port in (8080, 8081, 8082):
        text = text.replace(f'"0.0.0.0:{port}"', f"socket(i, {port})?")
    if "0.0.0.0:" in text:
        raise RuntimeError("expected loopback listeners only")
    raft.write_text(text)


if __name__ == "__main__":
    prepare(Path(sys.argv[1]), Path(sys.argv[2]).resolve())
