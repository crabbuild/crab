"""Disposable Docker containers and private, size-limited voter disks in Colima."""

import os
import re
import secrets
import subprocess
from contextlib import contextmanager

from compare import NODES, check


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=120).strip()


class Cluster:
    def __init__(self, image, prefix, disks, root):
        self.image = image
        self.prefix = prefix
        self.disks = disks
        self.root = root

    def name(self, n):
        return f"{self.prefix}-{n}"

    def run(self, n, command, *args):
        if command == "cells":
            return [
                "docker",
                "exec",
                self.name(n),
                "/usr/local/bin/crab-server",
                "--config",
                f"/data/{n}.toml",
                command,
                *args,
            ]
        return [
            "docker",
            "run",
            "--rm",
            "--name",
            self.name(n),
            # Use the isolated VM's loopback for unauthenticated Git. The
            # Colima port forwarder makes that listener available on host loopback.
            "--network=host",
            "--cpus=2",
            "--memory=4g",
            "--memory-swap=4g",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges=true",
            "--user",
            "10001:10001",
            "-v",
            f"{self.disks}/{n}:/data",
            "-e",
            "TMPDIR=/data",
            "-e",
            "HOME=/data",
            "-e",
            "RUST_LOG",
            "-e",
            "NO_COLOR=1",
            "-e",
            "AWS_ACCESS_KEY_ID",
            "-e",
            "AWS_SECRET_ACCESS_KEY",
            "-e",
            "AWS_ENDPOINT_URL_S3",
            "-e",
            "AWS_ALLOW_HTTP=true",
            "-e",
            "AWS_REGION=us-east-1",
            "-e",
            "AWS_DEFAULT_REGION=us-east-1",
            "-e",
            "AWS_VIRTUAL_HOSTED_STYLE_REQUEST=false",
            "-e",
            "AWS_EC2_METADATA_DISABLED=true",
            "--entrypoint",
            "/usr/local/bin/crab-server",
            self.image,
            "--config",
            f"/data/{n}.toml",
            command,
            *args,
        ]

    def copy(self, n, files):
        command = [
            "docker",
            "run",
            "--rm",
            "-i",
            "--network",
            "none",
            "--user",
            "10001:10001",
            "-v",
            f"{self.disks}/{n}:/data",
            "--entrypoint",
            "tar",
            self.image,
            "-xf",
            "-",
            "-C",
            "/data",
        ]
        with subprocess.Popen(
            ["tar", "-cf", "-", *files],
            cwd=self.root,
            stdout=subprocess.PIPE,
            env=dict(os.environ, COPYFILE_DISABLE="1"),
        ) as archive:
            subprocess.run(command, stdin=archive.stdout, check=True, timeout=60)
            check(archive.wait(timeout=30) == 0, "test configuration transfer failed")


@contextmanager
def colima(profile, image, root):
    def guest(*args, script=None):
        return subprocess.check_output(
            ["colima", "-p", profile, "ssh", "--", *args],
            input=script,
            text=True,
            timeout=120,
        ).strip()

    host = docker("info", "--format", "{{.ID}}")
    check(
        host and guest("docker", "info", "--format", "{{.ID}}") == host,
        "Docker must target the selected Colima VM",
    )
    prefix = "crab-" + secrets.token_hex(8)
    disks = None
    try:
        # Create loop files on the VM's Docker disk, outside the container layers.
        # Only a newly allocated test directory is eligible for cleanup.
        check(re.fullmatch(r"[a-z0-9-]+", profile), "invalid Colima profile")
        volume = "/mnt/lima-colima-" + profile
        guest("mountpoint", "-q", volume)
        disks = guest("sudo", "mktemp", "-d", volume + "/crab-trial.XXXXXXXXXX")
        check(
            re.fullmatch(re.escape(volume) + r"/crab-trial\.[A-Za-z0-9]{10}", disks),
            "invalid test disk directory",
        )
        guest(
            "sudo",
            "sh",
            "-se",
            script=f"""cd {disks}
for n in 1 2 3; do
  mkdir "$n"
  truncate -s 20G "$n.img"
  mkfs.ext4 -q -m 0 "$n.img"
  mount -o loop,nodev,nosuid "$n.img" "$n"
  chown 10001:10001 "$n"
done
""",
        )
        yield Cluster(image, prefix, disks, root)
    finally:
        for n in NODES:
            name = f"{prefix}-{n}"
            if docker("ps", "-aq", "--filter", f"name=^/{name}$"):
                docker("rm", "-f", name)
        if disks and re.fullmatch(
            re.escape(volume) + r"/crab-trial\.[A-Za-z0-9]{10}", disks
        ):
            guest(
                "sudo",
                "sh",
                "-se",
                script=f"""cd {disks}
for n in 1 2 3; do
  if mountpoint -q "$n"; then umount "$n"; fi
  if test -d "$n"; then rmdir "$n"; fi
  rm -f "$n.img"
done
cd ..
rmdir {disks}
""",
            )
