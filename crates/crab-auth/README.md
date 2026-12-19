# crab-auth

Crab keeps hosted Git logins separate from direct storage credentials.
Check the remote URL before choosing a command.

```text
HTTPS on Crab Server → crab auth status → account for that host
crab:// remote → crab storage auth status → storage provider
```

For a storage login, follow the [token cache](src/token_cache.rs)
and its [read and write tests](src/token_cache_tests.rs).
[crab-auth-store](../crab-auth-store/README.md) turns resolved credentials
into a [storage client](../crab-storage/README.md).

## Crab Server login storage

`ServerLogins` stores an opaque personal access token, login, stable user ID
and generation for each HTTPS host and port. The CLI verifies identity and
scopes before calling `replace`. Writers compare the generation under the
cache lock, then atomically replace the encrypted account map.

A failed
decryption or parse leaves the file untouched. The file lives under
`~/.config/crab/server/` and uses a separate suffix from provider tokens,
so provider logout cannot sweep server accounts.

## Storage credentials and protected pushes

Cloud credentials arrive through several incompatible mechanisms: static SDK
environment chains, AWS STS/OIDC, GCP Workload Identity Federation, Azure
Entra ID, and a managed Crab Auth service. Keeping those flows here prevents
storage, Git, and workflow code from each inventing token refresh, expiry, or
scope handling.

The crate also owns the wire contracts used by protected pushes and managed
transfer grants. A caller can therefore validate an auth response before any
credential is handed to an object-store builder.

### When to retire staged data

A successful protected finalize response requires `status: updated`. If it
includes coordinator metadata, the complete metadata must attest `Committed`
or `Materialized`; pending, uploaded-only and aborted states are rejected before
a caller can retire its local staging payloads.

The managed API v1 wire contract
shipped in v1.2.4 retains `manifest_generation`; native Capsule publication sends
zero because it has no manifest generation. This field authorizes no v1 storage
path. The API does not expose the consensus commit sequence; clients must not
invent one from this diagnostic field.

Exposing it requires a versioned API.

## Architecture

```text
CredentialProvider.resolve(bucket, prefix, operation)
  └─ CredentialResolution
       ├─ CloudCredentials → provider credentials
       └─ StorageScope     → optional path restriction
```

`CredentialProvider` exposes `resolve`, `needs_refresh`, `refresh`, and an
optional identity. Implementations may use local token caches and OIDC
exchanges, but the trait does not depend on an object-store client. The
`CloudCredentials` variants cover AWS, GCP, Azure, split Azure read/write
scopes, and the `StaticEnv` sentinel for a cloud SDK's default chain.

The `managed` module contains versioned discovery, profile, transfer-grant,
protected-push, and administrative contracts. OIDC and provider-specific
clients are opt-in features so a minimal static-credentials build does not
pull in network clients.

### Scope a transfer grant

Managed services can advertise transfer-grant versions `[1, 2]` through
authenticated capabilities. For an authorized read, repository resolution can
also return a `cdn_read_binding` with the approved native origin, physical
repository prefix, viewer URL, and operator approval digest.

S3 bindings
also identify the signing region. Crab requests v2 only when the binding's
direct mode is eligible. The request carries `cdn_approval_sha256` and the
grant echoes it. A viewer envelope is optional and its expiry is bounded by
the parent grant.

### Limit who receives a binding

Issue the binding only to readers of the selected repository and only after
verifying the operator's deployment approval. Recheck placement before
issuing a v2 grant. If approval changed, reject the request. The client
holds the same binding across renewals and rejects a different version,
placement, viewer URL, or approval digest.

V1 reads and staging grants keep
their original wire shape. Each transfer grant POST is issued once.

### Protect credentials in logs and on disk

The `crab_auth::managed::cdn` debug target reports authenticated resolution
and the observed status, schema versions, and acceptance decision for each
read grant exchange. It uses fingerprints for the issuer, repository, and
native or viewer placement. Qualification uses these observations to check
v2 reads, v1 peers, and terminal denial.

The encrypted token cache commits managed OIDC refresh responses only for the
current login. The response preserves the original issuer and subject.
Private direct CDN reads also pin the original issuer and subject. They use
the same conditional cache write for ID-token refresh and retain the
ID-token-only cache format.

A fresh read is required after a login change.
Origin-only builds omit viewer negotiation while keeping that principal and
the issuer's native read scope.

## Usage

Resolve static environment credentials through the same interface used by
dynamic providers:

```rust
use crab_auth::{
    CredentialProviderConfig, StaticAuthConfig, create_credential_provider,
};
use crab_types::storage::StorageProviderKind;

async fn example() -> Result<(), Box<dyn std::error::Error>> {
    let provider =
        create_credential_provider(CredentialProviderConfig::Static(StaticAuthConfig {
            storage_provider: StorageProviderKind::S3,
        }))?;

    let resolution = provider
        .resolve("bucket", "repositories/team", "fetch")
        .await?;
    assert!(resolution.storage_scope.is_none());
    Ok(())
}
```

In a consuming Crab workspace member, enable only the provider clients needed
by the deployment. This crate is not published to the registry:

```toml
[dependencies]
crab-auth = { workspace = true, features = ["oidc-client", "aws-oidc-client"] }
```

Credential and token types omit secrets from `Debug` output. Their string fields
and serialized payloads still contain credentials: pass resolutions directly to
the storage adapter and keep those fields out of logs.

## Token-cache key handling

| Source | Representation | Invalid input |
| --- | --- | --- |
| macOS Keychain | 64 ASCII hex characters | Returns a key-store error; initialization follows its existing key-file path |
| Key file | Exactly 32 raw bytes | Returns a key-store error for an incorrect length |

The Keychain loader creates without replacing an existing item. If insertion
fails, it rereads the stored key so concurrent initializers converge on the
winner. It never returns a candidate that was not successfully stored.

Key files are prepared and synced in a sibling temporary file before publication.
Publication never replaces an existing key, and a failed write cannot expose a
short key at the final path. Unix key files retain private `0600` permissions.

Decoder errors never include the supplied key. Token-cache tests use synthetic
keys and temporary directories; they do not qualify live Keychain integration.

## Boundaries

- `azure-management` acquires a sensitive bearer header for Azure Resource
  Manager. Public CDN placement reads use this opt-in credential path.
- Use [`crab-types`](../crab-types/README.md) for shared storage and scope
  types, not ad-hoc provider strings.
- Use [`crab-auth-store`](../crab-auth-store/README.md) to turn a resolution
  into a `Store`, including refresh and protected-push behavior.
- Use [`crab-coordination`](../crab-coordination/README.md) for write
  serialization and commit authority; authentication does not decide ref
  ownership.

## Token-cache reads

`TokenCache::load` returns `None` for a missing token file and preserves lock,
read, decryption, and decoding failures as errors. It reads under the cache lock;
there is no separate existence probe that can race logout or hide I/O errors.

The current lock implementation serializes Unix processes. Non-Unix locking is
a no-op and still needs platform qualification; atomic file replacement alone
does not provide a cross-process transaction around login or logout.
