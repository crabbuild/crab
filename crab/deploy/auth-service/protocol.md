# Crab Auth requests and responses

[Back to auth-service](README.md)

## Protocol

Implements the crab-auth protocol as documented in
[Crab Auth endpoint protocol](https://crab.build/docs/cli/configuration/auth/enterprise-auth-crab-auth).

### Request

```http
POST /v1/credentials
Authorization: Bearer <id_token>
Content-Type: application/json

{
  "id_token": "<jwt>",
  "repo_url": "crab://bucket/repo/path",
  "operation": "fetch",
  "client_version": "0.1.0"
}
```

### Response

```json
{
  "provider": "aws",
  "credentials": {
    "access_key_id": "ASIAXXX...",
    "secret_access_key": "...",
    "session_token": "...",
    "region": "us-west-2"
  },
  "expires_at": "2026-04-24T18:00:00Z",
  "permissions": ["read"]
}
```

Path-scoped reads include `storage_scope` and return credentials scoped to the
materialized filtered view. Clients must use the returned `repo_prefix` and
`global_prefix`; the original repo prefix and bucket-level `.crab` globals are
not readable with view credentials.

### Retain a projected read view

`POST /v1/views/retention` takes the same `id_token` and source `repo_url` as
the credentials endpoint. The request also includes `view_prefix` from
`storage_scope.repo_prefix`, a fresh `reader_nonce` of 32 random bytes encoded
as lowercase hexadecimal, the `target` digest of the selected native storage
transport (also 32 bytes encoded as lowercase hexadecimal), `read_operation`
set to `mount` or `fetch`, and an `operation` object.

| `operation.action` | Additional operation field | Successful response |
| --- | --- | --- |
| `acquire` | — | `acquired`, `repo_prefix`, `view_state_digest`, `revision`, `remaining_ms` |
| `renew` | `revision` from the preceding response | `renewed`, `revision`, `remaining_ms` |
| `release` | `revision` from the last acknowledged response | `released` |

The caller keeps the same nonce, native target, and projected view for the
life of the claim. Crab Auth checks the verified issuer, subject, and policy
for the same `read_operation` on every request.

The native helper compares the target against its
resolved transport before accessing the claim and confirms that the source
still matches the view on acquisition. Renewal keeps the exact admitted view
while the same scope remains authorized, even if the source advances.

Use the request's monotonic start time plus the returned `remaining_ms` as
the local deadline. Stop serving new reads after denial, loss of the acknowledged
revision, or expiry. Drain outstanding reads before release. A `409` indicates
that the helper could not acknowledge the requested view or revision. A `503`
leaves its outcome uncertain. A subsequent `acquire` uses a fresh nonce.

For storage credential renewal, send `retained_view` to `/v1/credentials`
with the same `mount` or `fetch` operation.
This object holds `view_prefix`, `target`,
`reader_nonce`, and the `incarnation` returned by acquisition.

The issuer
evaluates the current read policy and verifies that the exact native claim is
still active before issuing read-only credentials for the retained prefix. A
lease renewal can advance its sequence while a credential request is in flight.

The verified incarnation stays the same until that claim ends.

The helper runs with the issuer's native storage identity. For each deployed
view it needs the same source and view reads as materialization, plus writes
to the view's `v2/readers/` subtree and repository GC clock.

AWS Lambda
operators must scope that native access to the function execution role. The
existing permission to assume the role for viewer credentials covers a
separate part of the request. The retention reply contains lease metadata only.

### Push Flow

Push uses the existing crab-auth service as a server-verified receive boundary:

1. `POST /v1/push/prepare` verifies the token, resolves repo-level push
   provider policy, snapshots the source ref state, prepares any filtered read
   view needed for the caller's current read scope, and returns short-lived
   staging-only immutable-write credentials.
   Clients can write only under `<repo>/staging/<push_id>/`.
2. The client uploads immutable push objects under the returned `upload_prefix`
   and writes `push-plan.json`.
3. `POST /v1/push/finalize` invokes the packaged `crab-auth-receive` helper.
   The helper reads staged data, verifies object hashes, computes changed paths
   from Git objects, and returns verified paths to Python.
4. Python rechecks policy against verified paths. If allowed, the helper
   promotes immutable objects and CAS-writes `{repo}/manifest`. Stale manifests
   return `409`.

Clients that use `/v1/credentials` for `operation: "push"` are rejected.

Prepare and finalize both use the same atomic ref-update list:

```json
{
  "id_token": "<jwt>",
  "repo_url": "crab://bucket/repo/path",
  "ref_updates": [
    {
      "ref_name": "refs/heads/main",
      "old_oid": "0123456789abcdef0123456789abcdef01234567",
      "new_oid": "89abcdef0123456789abcdef0123456789abcdef"
    }
  ],
  "client_version": "1.0.0"
}
```

Finalize includes the `push_id` returned by prepare.
`push_id` is a server-generated 32-character lowercase hex token and is the
only valid staging directory name under `<repo>/staging/`.

Clients do not send changed paths. Finalize enforces policy against paths
computed by `crab-auth-receive` from the staged Git objects, including both the
ref-tip tree delta and paths touched by commits introduced by the push.

Path-scoped push rules require at least one verified changed path; use a
non-path-scoped push rule for intentional ref-only or metadata-only updates.
Changed path lists must contain unique relative Git paths with no empty,
absolute, parent-directory, doubled-slash, trailing-slash, whitespace-padded,
or control-character components.

Protected push accepts branch ref updates only and the receive helper rejects
non-fast-forward updates server-side. Force/history-rewrite pushes require a
future explicit policy operation; they cannot be smuggled through staged data.

Implicit `--follow-tags` is rejected for protected Crab Auth pushes; push tag
refs explicitly so they are included in the prepare/finalize ref-update list.

### Active-active protected pushes

When a repository is configured for active-active replication, CrabAuth remains
the policy gate. The Crab client sends active-active context to
`/v1/push/finalize`; the service verifies the staged bundle and changed-path
policy first, then passes the approved context to `crab-auth-receive commit`.

The receive helper commits refs through the managed coordinator, materializes
the exact regional Capsule transaction, and returns `operation_id`,
`coordinator_epoch`, `writer_region`, `manifest_generation`, and `commit_state`
to the client. The managed v1 contract shipped in v1.2.4 retains
`manifest_generation: 0` for native Capsules; it does not expose the coordinator
commit sequence.

Set `CRAB_AUTH_ACTIVE_ACTIVE_CONFIG_JSON` on the CrabAuth service to the exact
approved active-active payload shape:

```json
{
  "replication": {
    "mode": "active-active",
    "coordinator": {
      "kind": "managed",
      "url": "dynamodb://crab-coordinator",
      "region": "us-west-2",
      "failover_regions": ["us-east-1"],
      "consistency": "linearizable"
    },
    "writers": [
      {
        "name": "west",
        "url": "crab://bucket/repo",
        "region": "us-west-2",
        "enabled": true
      }
    ]
  },
  "writer": "west"
}
```

If that variable is missing or does not exactly match the finalize payload,
active-active protected push fails closed with `403`. For local tests only,
`CRAB_AUTH_ACTIVE_ACTIVE_ALLOW_CLIENT_CONFIG=true` lets the service accept the
client-sent active-active config without a service-owned allowlist.
