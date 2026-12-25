"""Render the local users stack for Compose publish, without checkout mounts."""

import base64
import json
from pathlib import Path
import subprocess
import sys

DEPLOY = Path(__file__).resolve().parents[1]
OIDC = DEPLOY / "oidc"
LOGIN = OIDC / "themes/crab/login"
FONTS = LOGIN / "resources/fonts"
PACKAGES = DEPLOY.parents[2] / "packages"


def main():
    # Resolve extends once. Leave volume and network names project-relative
    # so a second playground cannot attach to the first one's identity store.
    model = json.loads(subprocess.check_output([
        "docker", "compose", "-f", str(DEPLOY / "compose.users.yaml"),
        "config", "--no-normalize", "--format", "json",
    ]))
    # Publish only the reviewed development fixtures. A future bind mount
    # must not silently package private files from the build machine.
    inputs = {
        OIDC / "demo-members.toml", OIDC / "crab-dev-realm.json",
        LOGIN / "theme.properties", LOGIN / "messages", LOGIN / "resources/css/crab.css",
        FONTS, PACKAGES / "web/crab.optimized.svg", PACKAGES / "ui/src/styles/theme.css",
    }
    configs = model["configs"] = {}

    def include(service, source, target):
        text = source.read_text()
        if source.name == "crab.css":
            font = FONTS / "geist-latin-wght-normal.woff2"
            encoded = base64.b64encode(font.read_bytes()).decode("ascii")
            text = text.replace(f"../fonts/{font.name}", f"data:font/woff2;base64,{encoded}")
        name = source.name
        # Keycloak's realm contains literal dollar expressions.
        configs[name] = {"content": text.replace("$", "$$")}
        service.setdefault("configs", []).append({"source": name, "target": target})

    for service in model["services"].values():
        for mount in list(service.get("volumes", [])):
            if mount["type"] != "bind":
                continue
            source = Path(mount["source"])
            inputs.remove(source)
            target = mount["target"]
            if source == FONTS:
                include(service, source / "OFL.txt", target + "/OFL.txt")
            elif source == LOGIN / "messages":
                include(service, source / "messages_en.properties", target + "/messages_en.properties")
            else:
                include(service, source, target)
            service["volumes"].remove(mount)
    if inputs:
        raise ValueError("Missing team fixture mounts")
    json.dump(model, sys.stdout)


if __name__ == "__main__":
    main()
