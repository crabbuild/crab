# Downloads and CDN delivery

```text
Directory download of an LFS or Xet file
  ├─ [downloads] configured → authorized edge redirect
  └─ No edge configured     → stream from Crab Server

Preview or S3 read          → return bytes directly
```

## Browser downloads

Browser downloads can also use the separate [logical-file CDN deployment](../deploy/downloads/README.md).
Set `[downloads].url` after deploying its edge authorization gate. Download
actions redirect LFS and native Crab/Xet payloads to the edge; previews and
S3 readers retain their byte responses. The directory table shows logical sizes,
storage badges and commit-pinned download links. This browser delivery path
uses the existing readers and does not promote physical-storage CDN scopes.

Without `[downloads]`, both formats stream directly from Crab to the browser's
download manager. The ignored `browser_downloads_large_lfs_and_xet_without_cdn`
qualification clicks the real directory actions against local RustFS/S3 storage,
downloads 2 GiB + 12,345 bytes per format, checks the saved SHA-256 and filename,
and verifies two-request range resume, HEAD metadata, invalid ranges and denied
anonymous access.

It prepares nonrepeating bytes with the native Xet publisher;
payloads are not mocked or assembled in browser JavaScript.

Run with built UI assets, `agent-browser`, Docker and the AWS CLI, using this
checkout's external Cargo directory. Allow 16 GiB of scratch space.

The runner starts an isolated RustFS container bound only to loopback, stores its data on
the mounted workspace, and removes its container and payload data on exit.
It retains `browser-origin-downloads.json` and a directory screenshot in that
target directory on success. No cloud account or CDN is needed.

```sh
CARGO_TARGET_DIR="$HOME/Workspace/crabbuild-target/crab-your-worktree" \
  python3 crates/crab-server/tests/qualify_browser_downloads.py
```

This local origin proof does not qualify a cloud provider, proxy timeout,
deployed CDN, or a browser engine other than the Chromium used by the harness.
The native CloudFront runner, isolated AWS resources, required credentials and
cleanup command are documented in [live AWS browser qualification](../deploy/downloads/README.md#live-aws-browser-qualification).

## Provider CDN qualification

Build with `--features provider-cdn-qualification` to test CDN delivery for
verified repository reads. Bind the exact physical catalog prefix, including the
root from `storage.url`. For example, a server rooted at
`gs://team-repos/repositories` can configure this private binding.

```toml
[storage.cdn."repositories/org/models"]
origin = "gs://team-repos"
base_url = "https://downloads.example.com"
access = "private"
approval_sha256 = "<reviewed private-binding receipt SHA-256>"

[storage.cdn."repositories/org/models".issuer]
endpoint = "https://auth.example.com/v1/credentials"
oidc_issuer = "https://login.example.com"
client_id = "crab-server"
token_cache_directory = "/var/lib/crab/server/issuer-tokens"
```

Use an installed Crab Auth login for the server process that authorizes
the exact full repository and deployment. Pin the same private approval
digest in the issuer. Explicit `access = "public"`
requires `export_origin` for a separate approved bucket or container in the
same cloud.

To accelerate a public binding, add `publication` with the
absolute receipt `path` and publisher-reported `sha256`. Unlisted objects
use native storage. Storage origins can
be native S3, GCS, or Azure Blob Storage. Browser and native Git read
handlers authorize the requesting user, then verified immutable Git and full
LFS downloads can use CDN.

Complete eligible LFS downloads can populate a
verified disk cache within the Cellar data directory. The service reserves
up to 512 MiB from its measured disk capacity for this cache while preserving
capacity for a Git receive. Partial LFS requests keep their native version
proof.

Catalog and Cellar operations, ref controls, writes and maintenance
use the native storage paths. Container builds include `provider-cdn` and
enable only qualified scopes. Pass the checkout's full commit as the
`GIT_SHA` Docker build argument to capture build identity for qualification.
See [CDN release evidence](../../../crab/docs/guides/provider-qualification.md#cdn-release-evidence)
for the required provider reports and verification command.

The repository HTTP smoke test covers full Git and LFS delivery with native
body reads blocked, a verified LFS cache repeat, native LFS ranges, and
Git and LFS rollback with the same ETags.
Run `ordinary_http_reads_use_verified_edge_bodies_and_keep_native_controls`
from the library test suite after building the embedded UI.
