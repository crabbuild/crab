"""Exercise the embedded guest against a synthetic Git pack on a disposable Linux daemon."""
import argparse
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", help="Local image ID (sha256:...) with Python 3, git and prlimit")
    parser.add_argument("--docker", nargs=argparse.REMAINDER, default=["docker"])
    args = parser.parse_args()
    if not re.fullmatch("sha256:[0-9a-f]{64}", args.image):
        parser.error("expected a local image ID")
    guest = (Path(__file__).resolve().parents[1] / "src/cells/agents/guest.py").read_text()
    label = f"crab.agent.trial={uuid.uuid4()}"
    info = json.loads(subprocess.check_output([*args.docker, "info", "--format",
                                               "{{json .Runtimes.runsc}}"]))["runtimeArgs"]
    assert "--overlay2=root:self,size=134217728" in info, "requires a 128 MiB runsc overlay"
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

        def run(command, edits, expected, seconds=5, outputs=()):
            spec = json.dumps(dict(command=command, files=edits, commit=commit, seconds=seconds,
                                   outputs=outputs))
            start = time.monotonic()
            name = f"agent-guest-{uuid.uuid4()}"
            cmd = [*args.docker, "run", "--name", name, "--label", label,
                   "--rm", "-i", "--pull=never", "--runtime=runsc", "--network=none",
                   "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
                   "--pids-limit=128", "--cpus=1", "--memory=512m", "--memory-swap=512m",
                   "--entrypoint=/usr/bin/env", args.image, "-i", "PATH=/usr/bin:/bin",
                   "/usr/bin/prlimit", "--nproc=100:100", "--", "/bin/sh", "-ec",
                   'mkdir /tmp/job; cd /tmp/job; cat >source.pack; exec python3 -I -S -c "$1" "$2"',
                   "guest", guest, spec]
            try:
                result = subprocess.run(cmd, input=pack, stdout=subprocess.PIPE, timeout=25)
            except subprocess.TimeoutExpired:
                subprocess.run([*args.docker, "rm", "-f", name], check=False)
                raise
            assert result.returncode == expected, (result.returncode, result.stdout[:256])
            output = json.loads(result.stdout)
            assert (expected == 125) == (output.get("omitted") == "checkout_refused")
            print(f"exit {expected:3} in {time.monotonic()-start:.2f}s, {len(output['log'])} chars")
            return output

        run("./test", {}, 7)
        large = "x" * (20 * 1024)
        run('test "$(wc -c <large)" = 20480', {"large": edit(None, large)}, 0)
        run("exit 0", {"large": edit(None, large + "x")}, 125)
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
        output = run("yes test | head -c 1000000 >&2", {}, 0)
        assert output["truncated"] and len(output["log"]) == 4096
        # One compressed object can occupy many times the overlay capacity.
        blob = git("hash-object", "-w", "--stdin", data=b"x" * (1 << 20)).strip()
        index = b"".join(b"100644 " + blob + f"\tcopy-{i}\n".encode() for i in range(130))
        git("update-index", "--index-info", data=index)
        tree = git("write-tree").strip().decode()
        commit = git("-c", "user.name=Test", "-c", "user.email=test@example.invalid",
                     "commit-tree", tree, "-m", "expanded").strip().decode()
        pack = git("pack-objects", "--stdout", "--revs", data=f"{commit}\n".encode())
        assert len(pack) < 64 * 1024
        run("exit 0", {}, 125)
        left = subprocess.check_output([*args.docker, "ps", "-aq", "--filter", f"label={label}"])
        assert not left, "the trial left containers"
        print(f"base={base_bytes} bytes, repeated blob pack={len(pack)} bytes, remaining containers=0")


if __name__ == "__main__":
    main()
