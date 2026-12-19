# crab-auth-server

A managed service invokes these two helpers as processes. Each reads a
request, performs one operation and returns JSON. The service controls
authorization and finalization.

## Choose a helper

| Task | Entry point | Test |
| --- | --- | --- |
| Verify and publish a protected push | [crab-auth-receive](src/receive/) | [Receive sessions](src/receive/session_tests.rs) |
| Build a repository with only the allowed paths | [crab-auth-view](src/view/) | [Filtered views](src/view/tests.rs) |

![Crab Auth checks the requested push, grants staging access and rechecks policy before publishing the verified bundle.](../../diagram/crab-auth-acl/protected-push.svg)

Before changing either helper, run the [prerequisite checks](#usage).
For the verification order and cleanup rules, see [receive and view lifetimes](docs/helpers.md).

Both binaries emit JSON on stdout only for successful results. Errors are plain
text on stderr; output formatting does not redact arbitrary error content.
`Doctor` reports the Git version and helper readiness. Cleanup is attempted after receive
verification and commit, but cleanup warnings do not turn a successful
finalization into a false failure.

## Process output contract

The result renderer uses the following mapping after argument parsing. CLI help,
version output, and argument errors are handled separately by Clap; receive
cleanup warnings can appear on stderr even when the result succeeds.

| Result | Helper | stderr prefix | Exit code |
| --- | --- | --- | --- |
| Success | Both | No result error; JSON goes to stdout | 0 |
| CAS conflict or non-fast-forward | Receive | `conflict:` | 2 |
| Corrupt object, missing object, invalid configuration | Receive | `invalid:` | 1 |
| Other errors | Receive | `error:` | 1 |
| Stale or unavailable native revision, or conditional conflict | View retention | `conflict:` | 2 |
| Other failures | View retention | `error:` | 1 |
| Any error | View materialization and doctor | `error:` | 1 |

Consumers must check the exit code before parsing stdout. View retention prints
generic errors to keep provider diagnostics out of the HTTP issuer. The other
commands print their errors' display text, so error constructors must keep
credentials out of messages. JSON serialization failures follow the same
output policy.

## Usage

Check helper prerequisites:

```text
crab-auth-receive doctor
crab-auth-view doctor
```

A protected-push orchestration sequence is:

```text
crab-auth-receive prepare \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3 \
  --ref-updates-json '[...]'

crab-auth-receive verify \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3

crab-auth-receive commit \
  --repo-url s3://example-bucket/team/repository \
  --push-id push-123 \
  --provider s3 \
  --plan-digest <digest-from-verify>
```

Use real authorization-issued URLs, providers, ref-update JSON, and plan
digests in production. Never pass raw credentials through command arguments or
log helper output containing token material.

## Boundaries

- [`crab-auth`](../crab-auth/README.md) owns auth and protected-push wire
  contracts; this crate executes the server-side workflow.
- [`crab-staging`](../crab-staging/README.md) owns local staged bytes and
  recovery; receive verifies them before publication.
- [`crab-coordination`](../crab-coordination/README.md) owns ref/write
  serialization; receive does not replace its CAS authority.
- [`crab-read`](../crab-read/README.md) owns canonical reconstruction used by
  the view pipeline.
