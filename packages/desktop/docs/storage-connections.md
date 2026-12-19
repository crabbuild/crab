# Connect a desktop repository to storage

1. Open **Settings → Storage & Cache → Storage connections**.
2. Add a name, provider and credentials. Choose **Test connection**.
3. Save and choose **Use connection** for the open repository. Clone and
   setup share this picker.

**Test connection** makes one read-only listing request with a 30-second
deadline and no retry. A successful listing proves read/list access only.
Normal transfers keep their retries.

```text
Test → list bucket or container once
Save → encrypt credentials on this device
Use  → select a connection for this checkout
         ├─ SDK session
         └─ isolated CLI environment
```

If a transfer uses the wrong account, check the selected connection first.
Saving a connection leaves the global shell environment unchanged.
See the [connection tests](../tests/storage-connections.spec.ts).

Manage saved connections even during shell discovery or native startup
failure. Repair the prerequisite and retry in the running app. CLI startup
shares the asynchronous shell environment and supports cancellation.

| Provider | Built-in credentials | Repository URL |
| --- | --- | --- |
| AWS / S3-compatible, including R2 and MinIO | Access key, secret key, optional session token; signing region and optional endpoint | `s3://bucket/repository` or `crab://bucket/repository` |
| Google Cloud Storage | Service-account JSON; Signed authentication tokens refresh through the provider | `gs://bucket/repository` or `crab://bucket/repository` |
| Azure Blob | Storage account plus account key **or** SAS query string | `az://account/container/repository` or `crab://container/repository` |

## Local credential storage

Credentials are encrypted with a key stored in the OS credential store in the app's
user-data directory. Only metadata and a connection ID return to the renderer.
The OS keyring must be available; Linux's plaintext `basic_text` backend is
refused. Listing connection metadata initializes the keyring only when an
encrypted vault must be read.

Repositories using environment credentials can retry transfers without
initializing an unused keyring. Unsaved form values clear on save, cancel, or
provider change. Credentials never belong in repository URLs. Connections and
local checkout selections survive restart; cloning records the selection for the
destination checkout. Two endpoints with the same bucket name retain separate
identities.

## Select or rotate credentials

The selected connection supplies explicit SDK credentials and an isolated CLI
subprocess environment. It does not change global shell credentials. Repository
URLs must match its provider and bucket/container. **Forget** closes bound
remote SDK sessions and leaves an actionable missing-connection state; choose
another connection or explicitly select **Use default credentials**.

Reconnect failures never silently revert to the previous identity. To rotate
credentials, add a new connection, select it, then forget the old connection.

## Default credentials

Default credentials retain the core environment chain. Use a configured
`crab://` remote with `CRAB_STORAGE_PROVIDER` and the provider's environment
credentials. Explicit core auth policy, including OIDC, remains authoritative;
saved static credentials do not bypass it. Local connections are device-local
and are never forwarded to SSH hosts. Forge tokens remain separate.

Re-enter legacy desktop cloud-keychain credentials in the connection form; v1
`.crab/config.toml` is no longer read. Repository configuration uses v2
`crab.toml`.

## CDN bindings

Remote browsing reads `[[cdn]]` bindings from the user Crab configuration
at `~/.config/crab/config.toml` when it opens a repository. A binding must
match the repository prefix and native S3, GCS, or Azure origin. For a
`crab://` URL with default credentials, `[auth].storage_provider` selects the
provider when set. Azure also takes its account from
`[auth.azure].storage_account` or `AZURE_STORAGE_ACCOUNT_NAME`.

## Private and public exports

For a private export, select **Use default credentials** and sign in through the
configured Crab Auth issuer. Set `approval_sha256` in the private binding to the
reviewed digest pinned in the issuer. A sidecar built with
`provider-cdn-qualification` obtains the viewer grant and keeps it in memory.
Default builds use the authorized origin.

An approved public export can use the selected connection's native credentials.
Set the receipt's absolute `path` and publisher-reported `sha256` in the public
binding's `publication` field.

[Back to Crab Desktop](../README.md)
