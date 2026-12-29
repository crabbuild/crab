"""Exercise the embedded guest with synthetic packs and an optional Crab checkout."""
import argparse
import base64
import hashlib
import json
from pathlib import Path
import re
import shlex
import subprocess
import tempfile
import time
import uuid
import zlib


# Run the byte comparison in the guest before executing the repository tests.
# Reading paths directly avoids Git clean filters and line-ending conversion.
VERIFY = r"""
import hashlib, os, stat, subprocess, sys
from pathlib import Path
def git(*args):
    return subprocess.check_output(["git", *args])
assert git("rev-parse", "HEAD^{tree}").decode().strip() == sys.argv[1]
files = links = 0
for entry in git("ls-tree", "-rz", "HEAD").split(b"\0"):
    if not entry:
        continue
    header, raw = entry.split(b"\t", 1)
    mode, kind, oid = header.split()
    path = Path(raw.decode())
    actual = path.lstat().st_mode
    if kind == b"commit":
        assert stat.S_ISDIR(actual) and not any(path.iterdir())
        continue
    if mode == b"120000":
        assert stat.S_ISLNK(actual)
        data = os.readlink(raw)
        links += 1
    else:
        assert actual == int(mode, 8)
        data = path.read_bytes()
        files += 1
    blob = b"blob %d\0" % len(data) + data
    assert hashlib.sha1(blob).hexdigest().encode() == oid
print("verified", files, "files and", links, "links")
"""


# A prepared image may contain registry dependencies. Require a fresh
# server build script receipt bound to the UI produced by this command.
BUILD = r"""
import hashlib, json, os, subprocess, sys, time
from pathlib import Path
os.chdir("packages/ui")
os.environ.update(RAYON_NUM_THREADS="2", GOMAXPROCS="2", npm_config_offline="true",
                  CARGO_INCREMENTAL="0", CARGO_PROFILE_DEV_DEBUG="0")
def run(stage, *args):
    start = time.monotonic()
    result = subprocess.run(args, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    print(stage, round(time.monotonic() - start, 3), result.returncode, flush=True)
    if result.returncode:
        raise SystemExit(1)
assert not Path("node_modules").exists() and not Path("dist").exists()
run("install", "npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund")
manifest = Path("dist/.crab-ui-build.json")
for stage in (("cold", "warm") if sys.argv[1] == "ui" else ("cold",)):
    manifest.unlink(missing_ok=True)
    run(stage, "npm", "run", "build")
    data = json.loads(manifest.read_bytes())
    assert data["schema"] == 1 and "index.html" in data["assets"]
    assets = {p.relative_to("dist").as_posix(): p for p in Path("dist").rglob("*")
              if p.is_file() and p != manifest}
    assert {k: hashlib.sha256(p.read_bytes()).hexdigest() for k, p in assets.items()} == data["assets"]
    print("assets", len(assets), sum(p.stat().st_size for p in assets.values()), flush=True)
if sys.argv[1] == "server":
    digest = hashlib.sha256(manifest.read_bytes()).hexdigest()
    os.chdir("../..")
    target = Path.home() / "target"
    os.environ["CARGO_TARGET_DIR"] = str(target)
    receipt = "debug/build/crab-server-*/output"
    assert not any(target.glob(receipt))
    for stage in ("check", "recheck"):
        run(stage, "cargo", "check", "--offline", "--locked", "-j1", "-p", "crab-server")
        path, = target.glob(receipt)
        assert "cargo:rustc-env=CRAB_UI_MANIFEST_SHA256=" + digest in path.read_text().splitlines()
"""


def build_command(target):
    program = shlex.quote(f"exec({BUILD!r})")
    command = f"python3 -I -S -c {program} {shlex.quote(target)}"
    if not command.isprintable() or len(command.encode()) > 2048:
        raise SystemExit("build command exceeds the command tool limit")
    return command


def build_report(target, status, output):
    # Never echo toolchain output or repository text, even on failure.
    lines = output["log"].splitlines()
    repeat = ("warm", "assets") if target == "ui" else ("check", "recheck")
    stages = ("install", "cold", "assets", *repeat)
    verified = []
    for stage, line in zip(stages, lines):
        fields = (r"[1-9][0-9]{0,9} [1-9][0-9]{0,10}" if stage == "assets"
                  else r"[0-9]{1,3}\.[0-9]{1,3} -?[0-9]{1,3}")
        if not re.fullmatch(f"{stage} {fields}", line):
            break
        if stage != "assets" and not line.endswith(" 0"):
            raise SystemExit(f"build failed at {line}, completed steps {verified}")
        verified.append(line)
    if (status or output["timeout"] or output["truncated"]
            or len(verified) != len(stages) or len(lines) != len(stages)):
        raise SystemExit(f"build failed (exit {status}), completed steps {verified}")
    return "\n".join(verified)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="Local image ID (sha256:...) with Python 3, git and prlimit")
    parser.add_argument("--long-command", action="store_true", help="Verify execution beyond the default 30 seconds")
    parser.add_argument("--checkout", type=Path, help="Crab Server's exported checkout directory")
    parser.add_argument("--build", choices=("ui", "server"),
                        help="Build the exported UI, then repeat it or check crab-server twice")
    parser.add_argument("--docker", nargs=argparse.REMAINDER, default=["docker"])
    args = parser.parse_args()
    if not __debug__:
        parser.error("qualification requires Python assertions")
    if not re.fullmatch("sha256:[0-9a-f]{64}", args.image):
        parser.error("expected a local image ID")
    if args.build and not args.checkout:
        parser.error("--build requires --checkout")
    guest = (Path(__file__).resolve().parents[1] / "src/cells/agents/guest.py").read_text()
    label = f"crab.agent.trial={uuid.uuid4()}"
    info = json.loads(subprocess.check_output([*args.docker, "info", "--format",
                                               "{{json .Runtimes.runsc}}"]))["runtimeArgs"]
    overlays = [arg for arg in info if arg.startswith("--overlay")]
    assert len(overlays) == 1 and overlays[0].startswith("--overlay2=root:self,size=")
    capacity = int(overlays[0].split("=")[-1])
    if args.build:
        assert capacity == 16 << 30, "build trial requires a 16 GiB runsc overlay"
    else:
        assert capacity in (128 << 20, 512 << 20), "requires a 128 or 512 MiB runsc overlay"
    with tempfile.TemporaryDirectory() as tmp:
        repo = Path(tmp)

        def git(*options, data=None):
            return subprocess.check_output(["git", *options], input=data, cwd=repo,
                                           env={"PATH": "/usr/bin:/bin", "HOME": tmp,
                                                "GIT_CONFIG_NOSYSTEM": "1"})

        git("init", "--quiet", "--template=", "--object-format=sha1")
        (repo / "test").write_text('#!/bin/sh\n[ "$(cat src/answer)" = 42 ] || exit 7\n')
        (repo / "test").chmod(0o755)
        (repo / "src").mkdir()
        (repo / "src/answer").write_text("12\n")
        (repo / "link").symlink_to("src")
        (repo / "old").write_text("old\n")
        (repo / "pointer").write_text("version https://git-lfs.github.com/spec/v1\n"
                                     + "oid sha256:" + "1" * 64 + "\nsize 999999999\n")
        (repo / ".gitattributes").write_text("src/answer text eol=crlf\n")
        git("add", ".")
        git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
            "commit", "-qm", "fixture")
        commit = git("rev-parse", "HEAD").decode().strip()
        pack = git("pack-objects", "--stdout", "--revs", data=f"{commit}\n".encode())

        def edit(path, text):
            oid = git("rev-parse", f"HEAD:{path}").decode().strip() if path else None
            return {"base": {"mode": 0o100644, "oid": oid}, "text": text}

        base_bytes = len(pack)
        fixed = {"src/answer": edit("src/answer", "42\n"),
                 "old": edit("old", None), "new/item": edit(None, "new\n")}

        def run(command, edits, expected, seconds=5, outputs=(), refused="checkout_refused",
                separate_job=False, build=False):
            spec = json.dumps(dict(command=command, files=edits, commit=commit, seconds=seconds,
                                   outputs=outputs))
            start = time.monotonic()
            name = f"agent-guest-{uuid.uuid4()}"
            cpus, memory = (2, "4g") if build else (1, "512m")
            cmd = [*args.docker, "run", "--name", name, "--label", label,
                   "--rm", "-i", "--pull=never", "--runtime=runsc", "--network=none",
                   "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
                   "--pids-limit=128", f"--cpus={cpus}", f"--memory={memory}", f"--memory-swap={memory}",
                   *(["--tmpfs", "/tmp/job:rw,mode=1777"] if separate_job else []),
                   "--entrypoint=/usr/bin/env", args.image, "-i", "PATH=/usr/bin:/bin",
                   "/usr/bin/prlimit", "--nproc=100:100", "--", "/bin/sh", "-ec",
                   'cd /tmp/job; cat >source.pack; exec python3 -I -S -c "$1" "$2"',
                   "guest", guest, spec]
            try:
                # The command timer starts only after checkout. Use the same
                # extra minute as the session alarm for the full build.
                window = seconds + (60 if build else 20)
                result = subprocess.run(cmd, input=pack, stdout=subprocess.PIPE, timeout=window)
            except subprocess.TimeoutExpired:
                subprocess.run([*args.docker, "rm", "-f", name], check=False)
                raise
            if not result.stdout:
                raise SystemExit(f"no guest receipt (exit {result.returncode})")
            output = json.loads(result.stdout)
            if build:
                print(build_report(args.build, result.returncode, output))
            assert result.returncode == expected, (result.returncode, expected, len(result.stdout))
            assert output.get("omitted") == (refused if expected == 125 else None)
            print(f"exit {expected:3} in {time.monotonic()-start:.2f}s, {len(output['log'])} chars")
            return output

        run("./test", {}, 7)
        run("exit 0", {}, 125, separate_job=True)
        large = "x" * (20 * 1024)
        run('test "$(wc -c <large)" = 20480', {"large": edit(None, large)}, 0)
        run("exit 0", {"large": edit(None, large + "x")}, 125)
        raw = "✓\r\nabc".encode() * 8192
        encoded = zlib.compress(raw)
        packed = {"bytes": len(raw), "zlib": base64.b64encode(encoded).decode()}
        check_bytes = f"echo '{hashlib.sha256(raw).hexdigest()}  large' | sha256sum -c -"
        run(check_bytes, {"large": edit(None, packed)}, 0)
        for invalid in [
            {**packed, "bytes": len(raw) - 1},
            {**packed, "bytes": len(raw) + 1},
            {**packed, "zlib": base64.b64encode(encoded[:-1]).decode()},
            {**packed, "zlib": base64.b64encode(encoded + b"x").decode()},
            {"bytes": 1, "zlib": base64.b64encode(zlib.compress(b"\xff")).decode()},
        ]:
            run("exit 0", {"large": edit(None, invalid)}, 125)
        generated = run("echo repaired >src/answer; echo new >generated; echo unselected >temp",
                        {}, 0, outputs=["src/answer", "generated"])
        assert generated["files"] == {
            "src/answer": {"mode": 0o100644, "text": "repaired\n"},
            "generated": {"mode": 0o100644, "text": "new\n"},
        }
        assert "files" not in run("echo failed >old; exit 1", {}, 1, outputs=["old"])
        for command, path in [
            ("true", "link/answer"), ("ln -s old generated", "generated"),
            ("ln old generated", "generated"), ("mkfifo generated", "generated"),
            ("true", "../source.pack"), ("true", ".git/HEAD"), ("true", "missing"),
            ("head -c 8192 /dev/zero >generated", "generated"),
            ("printf '\\377' >generated", "generated"),
        ]:
            assert run(command, {}, 0, outputs=["src/answer", path])["files"] is None
        check = ('set -e; ./test; test ! -e old; test "$(cat new/item)" = new; '
                 'test "$(cat link/answer)" = 42; test -z "$(git remote)"; '
                 'grep -q "size 999999999" pointer; cat src/answer; echo discarded >src/answer')
        for _ in range(2):
            assert run(check, fixed, 0)["log"] == "42\n"
        run("./test", {}, 7)
        for path in ("link/escape", "../escape", ".git/config", "src/answer"):
            run("exit 0", {path: edit(None, "invalid")}, 125)
        run("exit 0", {"src/answer": edit("old", "wrong base")}, 125)
        assert run("sleep 10 & wait", {}, 124, seconds=1)["timeout"]
        if args.long_command:
            output = run("sleep 31; echo finished", {}, 0, seconds=90)
            assert output["log"] == "finished\n" and not output["timeout"]
        output = run("yes test | head -c 1000000 >&2", {}, 0)
        assert output["truncated"] and len(output["log"]) == 4096
        # The same small pack must fit a larger overlay. A repeated blob
        # beyond the expansion ceiling must still fail on that host.
        blob = git("hash-object", "-w", "--stdin", data=b"x" * (1 << 20)).strip()
        for copies in (130, 260):
            index = b"".join(b"100644 " + blob + f"\tcopy-{i}\n".encode() for i in range(copies))
            git("update-index", "--index-info", data=index)
            tree = git("write-tree").strip().decode()
            commit = git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                         "commit-tree", tree, "-m", "expanded").strip().decode()
            pack = git("pack-objects", "--stdout", "--revs", data=f"{commit}\n".encode())
            assert len(pack) < 64 * 1024
            expected = 0 if capacity >= 512 << 20 and copies == 130 else 125
            run('test "$(wc -c <copy-129)" = 1048576', {}, expected, refused="checkout_space")
        print(f"base={base_bytes} bytes, repeated blob pack={len(pack)} bytes")
        if args.checkout:
            source = json.loads((args.checkout / "source.json").read_bytes())
            commit, tree = source["commit"], source["tree"]
            assert all(re.fullmatch("[0-9a-f]{40}", oid) for oid in (commit, tree))
            path = args.checkout / "source.pack"
            assert path.stat().st_size <= 256 << 20
            pack = path.read_bytes()
            # The command tool admits one line, even for a multi-line verifier.
            program = shlex.quote(f"exec({VERIFY!r})")
            command = (f"python3 -I -S -c {program} {tree} && "
                       "python3 -B -S crates/crab-server/tests/test_qualify_agent_session.py")
            assert command.isprintable() and len(command.encode()) <= 2048
            expected = 0 if capacity >= 512 << 20 else 125
            output = run(command, {}, expected, seconds=30, refused="checkout_space")
            if expected == 0:
                assert output["log"].startswith("verified ") and output["log"].rstrip().endswith("OK")
                print(output["log"].splitlines()[0])
            print(f"Crab tree {tree}, pack={len(pack)} bytes")
            if args.build:
                run(build_command(args.build), {}, 0, seconds=480, build=True)
        left = subprocess.check_output([*args.docker, "ps", "-aq", "--filter", f"label={label}"])
        assert not left, "the trial left containers"
        print("remaining containers=0")


if __name__ == "__main__":
    main()
