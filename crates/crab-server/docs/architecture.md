# Architecture and ownership

## Bind browser mutations to repository identity

Repository catalog responses expose an immutable `id` UUID. Session-authenticated
and local-trust mutations under `/api/repos/{owner}/{name}/...` must send exactly
one `X-Crab-Repository-Id` header containing the UUID captured when the repository
was opened. Keep it with the original intent through retries; do not resolve a
new UUID just to make an old action pass.

The shared HTTP boundary compares the header with the decoded route's current
repository after authentication, CSRF and durable membership checks. On resolved,
authorized routes, missing, malformed, duplicate or different UUIDs return
409 `repository_changed` before
Cell, Git, upload or catalog mutation effects. The admitted principal retains an
immutable repository constraint through routing and grant refreshes, including
local trust. Case-insensitive membership resolution also requires that constraint;
unresolved or unauthorized targets retain a hidden 404. This error has no proven-rejection
marker: an earlier attempt may have committed in the original repository. Resolve
the original outcome before starting another action. An unknown repository or
revoked membership retains the usual hidden/not-found behavior.

The embedded UI and browser clients send this precondition for discussion edits,
reviews/merge, metadata catalogs, settings, files, branches, uploads and releases.
Repository component state is keyed by UUID; a replacement cannot inherit the old
repository's draft or pending controller. Account/organization APIs do not address
repositories by these routes. Native Git and status/check integration tokens
already bind their authenticated scope to a repository UUID and do not use this
browser header. This updates the unreleased browser/API contract; no name-only
mutation fallback or storage migration is introduced.

## Understand the runtime architecture

Crab owns HTTP authentication and authorization, repository policy, the durable
catalog, Git publication, and embedded browser assets. Cellar owns native Cell
routing, leases, activation, SQLite/LTX persistence, replication, and recovery.

### Know which component owns each boundary

| Owner | Responsibility |
| --- | --- |
| `crab-server` | Product HTTP, catalog, authorization, typed repository operations, and private mTLS transport |
| Cellar 0.1.2 | Native execution domain, ownership, persistence, output durability, and peer protocol |
| Shared Crab crates | Git objects, storage mechanics, read/write publication, and metadata contracts |

### Follow one repository read

The HTTP boundary authorizes the principal against the repository catalog.
`cells/client.rs` sends the typed operation through native ingress;
`cells/application.rs` routes by repository UUID and executes a bounded SQL
transaction. The native SDK supplies the current owner and its output gate.
Read receipts bind repository identity and application revision. Serving never
creates missing application schema.

## Ownership

Object storage is the repository authority. Runtime caches and temporary files are disposable.

New collaboration data needs a versioned storage and concurrency contract under the repository prefix. It must not reuse Git object, metadata, or lock namespaces.

The service account needs object reads plus conditional writes and deletes for:

- Repository metadata, manifests, refs, packs, visibility, and locator state
- Ref-journal transactions, prepared heads, and cleanup
- Per-ref, namespace, generation-owner, and GC coordination keys
- The complete `app/v1` application namespace
- LFS objects, lock records, and multipart lifecycle
- The server catalog and shared OIDC/session/Git-token namespace

Preserve source errors across crate boundaries. Map them at the HTTP boundary only when the status code or client action changes.

## Integration sources

The interface follows these upstream contracts:

- [Git pack protocol](https://git-scm.com/docs/pack-protocol)
- [Git credential contexts](https://git-scm.com/docs/gitcredentials#_configuration_options)
- [Git LFS File Locking API](https://github.com/git-lfs/git-lfs/blob/main/docs/api/locking.md)
- [Git LFS extensions](https://github.com/git-lfs/git-lfs/blob/main/docs/extensions.md)
- [RFC 9110 HTTP range semantics](https://www.rfc-editor.org/rfc/rfc9110.html#section-14)
- [Pierre Diffs documentation](https://diffs.com/docs)
- [Pierre Trees documentation](https://trees.software/docs)
- [Primer React guidance](https://primer.style/product/getting-started/react/)
- [GitHub default-branch administration](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-branches-in-your-repository/changing-the-default-branch)
- [GitHub repository rulesets](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-rulesets/about-rulesets)
- [GitHub classic branch protection](https://docs.github.com/en/repositories/configuring-branches-and-merges-in-your-repository/managing-protected-branches/managing-a-branch-protection-rule)
- [GitHub repository archive behavior](https://docs.github.com/en/repositories/archiving-a-github-repository/archiving-repositories)

The OIDC dependency includes `rsa` for public-key signature verification. [RUSTSEC-2023-0071](https://rustsec.org/advisories/RUSTSEC-2023-0071.html) concerns private-key timing leakage. This relying party holds no RSA signing keys and decrypts no RSA ciphertext. The test issuer uses Ed25519 only in the test harness. No advisory suppression or dependency override is present; a complete dependency audit remains part of production qualification.
