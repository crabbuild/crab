#!/usr/bin/env python3
"""Prepare and start a single-host Crab Server deployment."""

import argparse
import getpass
import hashlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import socket
import ssl
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from urllib.parse import urlsplit
import uuid


DEPLOY = Path(__file__).resolve().parent
DEFAULT_DIRECTORY = Path.home() / ".config" / "crab-server"
RUNTIME_FILES = ("server.toml", "organization.json", "state-key", "client-secret")
LOOPBACK = {"127.0.0.1", "localhost", "::1"}


def ask(label, default=None, valid=bool, error="Enter a value."):
    suffix = f" [{default}]" if default is not None else ""
    while True:
        value = input(f"{label}{suffix}: ").strip()
        if not value and default is not None:
            value = default
        if valid(value):
            return value
        print(error, file=sys.stderr)


def valid_bucket(value):
    return (
        re.fullmatch(r"[a-z0-9][a-z0-9.-]{1,61}[a-z0-9]", value) is not None
        and ".." not in value
    )


def valid_url(value, *, root=False, allow_http=False):
    try:
        url = urlsplit(value)
        port = url.port
    except ValueError:
        return False
    return (
        (url.scheme == "https" or (allow_http and url.scheme == "http"))
        and bool(url.hostname)
        and (port is None or port > 0)
        and url.username is None
        and not url.query
        and not url.fragment
        and (not root or url.path in ("", "/"))
    )


def valid_browser_origin(value):
    if not valid_url(value, root=True, allow_http=True):
        return False
    url = urlsplit(value)
    return url.scheme == "https" or url.hostname in {"127.0.0.1", "localhost"}


def localhost_name(host):
    return host == "localhost" or bool(host and re.fullmatch(
        r"(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+localhost", host
    ))


def browser_origin(value):
    if localhost_name(value.lower()):
        return f"https://{value.lower()}:8443"
    return value.rstrip("/")


def managed_https(origin):
    return origin.scheme == "https" and localhost_name(origin.hostname)


def valid_issuer(value, loopback):
    if not valid_url(value, allow_http=loopback):
        return False
    url = urlsplit(value)
    return url.scheme == "https" or url.hostname in LOOPBACK


def collect():
    print("Crab Server setup")
    print("Use private RustFS or an existing S3 bucket for repository storage.")
    storage = ask("Storage (1 = bundled RustFS, 2 = existing S3)", "1", {"1", "2"}.__contains__)
    bundled = storage == "1"
    bucket = ask("Bucket name", "crab" if bundled else None, valid_bucket,
                 "Use a lowercase S3 bucket name of 3–63 characters.")
    prefix = ask("Storage prefix", "repositories",
                 lambda value: all(
                     part not in (".", "..") and re.fullmatch(r"[A-Za-z0-9._-]+", part)
                     for part in value.split("/")
                 ), "Use slash-separated names with letters, digits, dots, underscores, or hyphens.")
    region = "us-east-1" if bundled else ask(
        "Bucket region", "us-east-1", lambda value: bool(re.fullmatch(r"[A-Za-z0-9-]{1,63}", value)),
        "Enter a signing region such as us-east-1.")
    if bundled:
        endpoint = "http://rustfs:9000"
        access_key = secrets.token_hex(16)
        secret_key = secrets.token_hex(24)
        session_token = ""
    else:
        endpoint = ask("S3 endpoint (blank for AWS)", "",
                       lambda value: not value or valid_url(value, root=True, allow_http=True),
                       "Enter an HTTP or HTTPS endpoint without a path.")
        access_key = getpass.getpass("S3 access key ID: ")
        secret_key = getpass.getpass("S3 secret access key: ")
        if not access_key or not secret_key:
            raise ValueError("An S3 access key ID and secret key are required for an existing bucket.")
        session_token = getpass.getpass("S3 session token (blank for long-lived credentials): ")

    public_url = browser_origin(ask(
        "Browser origin (or a name like crab.localhost)", "http://127.0.0.1:8788",
        lambda value: valid_browser_origin(browser_origin(value)),
        "Use an HTTPS origin, a .localhost name, or a loopback HTTP origin without a path.",
    ))
    browser = urlsplit(public_url)
    if browser.scheme == "http":
        port = browser.port or 80
    elif managed_https(browser):
        port = browser.port or 443
        print(f"Compose will provide local HTTPS at {public_url}.")
    else:
        port = int(ask("Local port for your HTTPS reverse proxy", "8788",
                       lambda value: bool(re.fullmatch(r"[0-9]{1,5}", value)) and 0 < int(value) < 65536,
                       "Enter a port from 1 to 65535."))
        print(f"Route {public_url} to http://127.0.0.1:{port} and preserve its Host header.")
    print(f"Register this sign-in callback in your identity provider: {public_url}/auth/callback")
    provider = ask("Sign-in provider (oidc or github)", "oidc", {"oidc", "github"}.__contains__)
    issuer = "https://github.com" if provider == "github" else ask(
        "OIDC issuer URL", valid=lambda value: valid_issuer(value, browser.scheme == "http"),
        error="Enter an HTTPS issuer, or a loopback HTTP issuer for loopback development.")
    client_id = ask("OAuth client ID")
    client_secret = getpass.getpass(
        "OAuth client secret: " if provider == "github"
        else "OAuth client secret (blank for a public PKCE client): ")
    if provider == "github" and not client_secret:
        raise ValueError("GitHub OAuth requires a client secret.")
    subject = ask(
        "First owner's numeric GitHub user ID" if provider == "github" else "First owner's exact OIDC sub",
        valid=(lambda value: value.isascii() and value.isdecimal()) if provider == "github" else bool,
        error="Enter the first owner's provider subject.")
    name = ask("Organization name")
    organization = uuid.uuid4()
    storage_url = f"s3://{bucket}/{prefix}"
    server = (DEPLOY / "container.server.toml").read_text()
    server = server.replace("s3://${AWS_BUCKET}/repositories", storage_url).replace("${AWS_REGION}", region)
    server += "\n[auth]\n"
    auth = {
        "provider": provider, "issuer": issuer, "client_id": client_id,
        "public_url": public_url, "state_key_file": "state-key",
    }
    if client_secret:
        auth["client_secret_file"] = "client-secret"
    for key, value in auth.items():
        server += f"{key} = {json.dumps(value, ensure_ascii=False)}\n"

    settings = {
        "project": f"crab-{organization.hex[:12]}", "bundled": bundled,
        "bucket": bucket, "region": region, "endpoint": endpoint,
        "access_key": access_key, "secret_key": secret_key, "session_token": session_token,
        "storage_url": storage_url, "port": port, "organization": str(organization),
    }
    files = {
        "deployment.json": json.dumps(settings, indent=2).encode() + b"\n",
        "server.toml": server.encode(),
        "organization.json": json.dumps({
            "name": name, "description": "", "owner": {"issuer": issuer, "subject": subject},
        }, indent=2).encode() + b"\n",
        "state-key": secrets.token_bytes(32),
    }
    if client_secret:
        files["client-secret"] = client_secret.encode()
    return files


def write_deployment(directory, files):
    directory.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix=".crab-setup-", dir=directory.parent) as temporary:
        staging = Path(temporary)
        for name, data in files.items():
            path = staging / name
            with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as output:
                output.write(data)
        staging.rename(directory)


def runtime_archive(directory):
    files = {name: (directory / name).read_bytes() for name in RUNTIME_FILES
             if name != "client-secret" or (directory / name).is_file()}
    archive = io.BytesIO()
    with tarfile.open(fileobj=archive, mode="w") as bundle:
        for name, data in files.items():
            entry = tarfile.TarInfo(name)
            entry.mode = 0o600
            entry.size = len(data)
            bundle.addfile(entry, io.BytesIO(data))
    return archive.getvalue()


def compose(settings, archive, public_url, overrides):
    command = [
        "docker", "compose", "--project-name", settings["project"],
        "--file", str(DEPLOY / "compose.self-hosted.yaml"),
    ]
    if settings["bundled"]:
        command += ["--profile", "rustfs"]
    browser = urlsplit(public_url)
    local_https = managed_https(browser)
    if local_https:
        command += ["--file", str(DEPLOY / "compose.local-https.yaml")]
    for override in overrides:
        command += ["--file", str(override.resolve())]
    env = dict(os.environ)
    env.pop("COMPOSE_PROFILES", None)
    env.update({
        "COMPOSE_DISABLE_ENV_FILE": "1",
        "CRAB_SETUP_REVISION": hashlib.sha256(archive).hexdigest(),
        "CRAB_SETUP_BUCKET": settings["bucket"],
        "CRAB_SETUP_ORGANIZATION": settings["organization"],
        "CRAB_SETUP_PORT": str(settings["port"]),
        "AWS_ACCESS_KEY_ID": settings["access_key"],
        "AWS_SECRET_ACCESS_KEY": settings["secret_key"],
        "AWS_DEFAULT_REGION": settings["region"],
        "AWS_ALLOW_HTTP": str(settings["endpoint"].startswith("http://")).lower(),
    })
    if local_https:
        env["CRAB_LOCAL_HTTPS_HOST"] = browser.hostname
        env["CRAB_LOCAL_HTTPS_ORIGIN"] = public_url
    for key, value in (("AWS_ENDPOINT_URL_S3", settings["endpoint"]),
                       ("AWS_SESSION_TOKEN", settings["session_token"])):
        if value:
            env[key] = value
        else:
            env.pop(key, None)
    return command, env


def offer_local_ca_trust(ca_path, public_url):
    if sys.platform != "darwin" or not (sys.stdin.isatty() and sys.stdout.isatty()):
        return

    browser = urlsplit(public_url)
    port = browser.port or 443
    # Verify the published listener against only the CA exported by this proxy
    # before offering to add that CA to the host trust store.
    try:
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_verify_locations(cafile=ca_path)
        with socket.create_connection(("127.0.0.1", port), timeout=5) as connection:
            with context.wrap_socket(connection, server_hostname=browser.hostname):
                pass
    except OSError as error:
        print(f"Could not verify the local HTTPS certificate at {public_url}. {error}", file=sys.stderr)
        return

    probe = ["/usr/bin/curl", "-q", "--fail", "--silent", "--output", "/dev/null",
             "--max-time", "5", "--noproxy", "*", "--resolve",
             f"{browser.hostname}:{port}:127.0.0.1", f"{public_url}/livez"]
    env = dict(os.environ)
    for key in ("CURL_CA_BUNDLE", "SSL_CERT_FILE", "SSL_CERT_DIR"):
        env.pop(key, None)
    status = subprocess.run(probe, env=env).returncode
    if status == 0:
        print("macOS already trusts this local HTTPS connection.")
        return
    # Curl's peer-verification failure is the only probe result that asks to
    # change trust. A failed HTTP health check is not a Keychain problem.
    if status != 60:
        print(f"macOS could not check {public_url}/livez (curl exit {status}).", file=sys.stderr)
        return

    try:
        choice = ask("Trust this deployment's CA for SSL in your macOS login keychain? (yes/no)", "no",
                     lambda value: value.lower() in {"y", "yes", "n", "no"}, "Enter yes or no.")
    except EOFError:
        return
    if choice.lower() not in {"y", "yes"}:
        return
    print("Approve the macOS Keychain prompt if it appears.", flush=True)
    keychain = Path.home() / "Library" / "Keychains" / "login.keychain-db"
    installed = subprocess.run([
        "/usr/bin/security", "add-trusted-cert", "-r", "trustRoot", "-p", "ssl",
        "-k", str(keychain), str(ca_path),
    ]).returncode == 0
    if installed and subprocess.run(probe, env=env).returncode == 0:
        print("macOS verified local HTTPS using the login keychain.")
    else:
        print(f"macOS could not verify trust. You can import {ca_path} in Keychain Access.", file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=DEFAULT_DIRECTORY,
                        help="private deployment directory (default: %(default)s)")
    parser.add_argument("--configure-only", action="store_true", help="save configuration without starting")
    parser.add_argument("--no-build", action="store_true", help="use the available CRAB_SERVER_IMAGE and CADDY_IMAGE")
    parser.add_argument("--compose-file", type=Path, action="append", default=[],
                        help="apply an additional Docker Compose file")
    parser.add_argument("operation", nargs=argparse.REMAINDER,
                        help="forward a command after 'compose', for example 'compose ps'")
    args = parser.parse_args()
    if args.operation and (args.operation[0] != "compose" or len(args.operation) < 2
                           or args.configure_only or args.no_build):
        parser.error("expected 'compose COMMAND' without --configure-only or --no-build")
    directory = args.directory.expanduser().resolve()
    if not directory.exists():
        if args.operation or not sys.stdin.isatty():
            raise ValueError("Run setup in an interactive terminal to create the deployment.")
        write_deployment(directory, collect())
        print(f"Saved configuration in {directory}")
    if directory.stat().st_mode & 0o077:
        raise ValueError("The deployment directory must be private (mode 0700).")
    settings = json.loads((directory / "deployment.json").read_text())
    if args.configure_only:
        return

    config = tomllib.loads((directory / "server.toml").read_text())
    public_url = config["auth"]["public_url"].rstrip("/")
    browser = urlsplit(public_url)
    local_https = managed_https(browser)
    archive = runtime_archive(directory)
    command, env = compose(settings, archive, public_url, args.compose_file)
    if args.operation:
        subprocess.run(command + args.operation[1:], check=True, env=env)
        return
    if config["storage"]["url"] != settings["storage_url"]:
        raise ValueError("Use a new deployment directory to configure a different storage root.")
    if not valid_browser_origin(public_url) or (
        browser.scheme == "http" and (browser.port or 80) != settings["port"]
    ):
        raise ValueError("Use an HTTPS origin or the configured IPv4 loopback port.")
    if local_https and (browser.port or 443) != settings["port"]:
        raise ValueError("Use the deployment's configured port for managed local HTTPS.")
    if not args.no_build:
        subprocess.run(command + ["build", "server", "proxy"], check=True, env=env)
    subprocess.run(command + ["run", "--rm", "--no-deps", "-T", "settings-init"],
                   input=archive, check=True, env=env)
    subprocess.run(command + ["up", "--detach", "--no-build", "--wait"],
                   check=True, env=env)
    print(f"Crab is ready on 127.0.0.1:{settings['port']}.")
    if local_https:
        ca = subprocess.check_output(command + [
            "exec", "-T", "proxy", "cat", "/data/caddy/pki/authorities/local/root.crt",
        ], env=env)
        ca_path = directory / "local-ca.crt"
        ca_path.write_bytes(ca)
        print(f"Local HTTPS CA certificate: {ca_path}")
        offer_local_ca_trust(ca_path, public_url)
    organization_url = f"{public_url}/-/organizations/{settings['organization']}"
    print(f"Sign in as the first owner at {organization_url}.")
    print("Create repositories and invite team members from your organization.")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        print("Docker Compose could not complete startup or the requested operation. Configuration is saved.",
              file=sys.stderr)
        sys.exit(error.returncode)
    except (OSError, ValueError, KeyError, EOFError, KeyboardInterrupt) as error:
        print(f"Setup stopped: {error or 'input cancelled'}", file=sys.stderr)
        sys.exit(1)
