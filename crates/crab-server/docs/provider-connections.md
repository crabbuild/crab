# Organization provider connections

## Decision

Authorize a GitHub App installation once and reuse it across independently pinned workflows
and published checks. Keep credentials inside the Organization Cell. A repository admin
can attach a job but cannot browse the installation or obtain its key. Maintain repository
ownership epochs, required-check identity, and existing runner credentials.

## Data and authority

| Owner | Record | Lifetime |
| --- | --- | --- |
| Organization | Provider ID, GitHub App and installation IDs, account, capabilities, credential version | Until the owner disconnects the provider |
| Organization | One separately encrypted PEM per provider ID | Replaced on rotation, deleted on disconnect |
| Organization | Integration ID, provider reference, pinned job and policy choices | Independent of credential rotation |
| Repository | Existing binding ID and ownership-scoped revision | Existing attach and transfer rules |

Use Cellar's transactional documents and the existing shared state key. Derive a separate
vault key with BLAKE3. Bind XChaCha20-Poly1305 encryption to the organization,
provider ID, installation identity and credential version. Never send a PEM to a repository,
store it in linked jobs, or persist installation tokens. A server with the state key can
decrypt credentials. Losing that key still requires recovery from separately managed key
material. Local deletion removes active state, not historical backups or GitHub access.

## Flow and failure semantics

1. Owner registers a [private App](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest)
   or selects an existing connection. Default to just the requested capability. Allow
   explicit opt-in to both. Validate the installation with GitHub before persisting it.
2. Issue ten-minute encrypted discovery grants bound to owner, organization, purpose
   and provider version. Discover only installed repositories and request
   [scoped installation tokens](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app).
   Keep Actions private and pinned to the approved default branch commit. Checks use
   a sample commit only to select a publisher and check name.
3. Validate the grant and credential version again when committing the job. Resolve
   the current credential at execution and test time. A missing binding or unreadable
   key cannot supply passing evidence. Never reuse one job's runner tokens for another.
4. Validate a replacement key against the same App and installation. Compare versions
   in the Cell transaction. Stale discovery and concurrent writes fail. Job revisions
   and attached repositories stay unchanged.
5. Serialize disconnect with organization merge policy writes. In one transaction
   retire the provider, delete the key and retire its dependent jobs. Existing
   attachments lose eligibility, including previously successful results. Do not
   remove required rules or silently attach a new identity. Already dispatched
   provider work may finish. Uninstall or revoke the App on GitHub separately.

## Implementation plan and gates

1. Add the organization vault and transactional metadata, version checks and retirement.
2. Integrate GitHub registration, reuse, selection, saved tests and runtime lookup.
   Keep manual jobs and other providers independent. Support explicit owner adoption
   of an existing App-backed job without changing its ID or pin. Never group credentials
   by account name or broaden a token-only connection into App authority.
3. Add owner controls for accounts, capabilities, dependencies, rotation, removal and
   existing-job adoption. Reuse the current repository attachment UI.
4. Exercise grant scope, failed rotations, races, reuse and cascading removal with
   server fixtures. Cover the owner workflow with browser tests. Qualify a temporary
   installation on a private repository, verify persisted reuse after restart, test a
   pinned resource, then remove test data and the installation.

Deploy matching server and UI versions to all replicas before enabling linked jobs.
An older binary cannot resolve the new key references. Before rollback remove linked
jobs or restore a consistent pre-upgrade snapshot. Other vendor adapters, upstream
revocation, external KMS and generic OAuth refresh are outside this first slice.

## API and consistency

All actions below run under the existing organization integrations route,
`/api/organizations/{id}/integrations`. Browser mutations use the existing CSRF
boundary. The owner list returns `accounts` and an optional `authorization` ID on
linked items. The repository picker still returns only eligible job summaries.

| Operation | Request | Server check |
| --- | --- | --- |
| Register | POST `github/setup`, step `register` | Exchange manifest code, return an expiring encrypted registration |
| Save installation | POST `github/connections`, action `connect` | Verify a single active installation and selected capability |
| Reuse | POST `github/connections`, action `use` | Match ID, expected version and purpose |
| Discover | POST `github/setup`, steps `repositories` and `choices` | Resolve the reference, list installed repositories, issue a scoped choice |
| Bind | POST to the integrations route with `setup_grant` | Validate owner, scope and provider version, atomically save the encrypted target and index |
| Adopt | POST `github/connections`, action `adopt` | Match binding and expected job version, verify App identity and rewrite that job atomically |
| Rotate | POST `github/connections`, action `rotate` | Verify PEM against the pinned installation, compare versions and invalidate in-flight tests |
| Disconnect | POST `github/connections`, action `revoke` | Match expected provider version and ordered dependent job IDs before retiring them |

Under the Organization Cell, `organization/v1/providers` holds the bounded account
index and `organization/v1/credentials/{id}` holds the encrypted PEM. The existing
`organization/v1/integrations/{id}` document for a linked job contains the
authorization ID, job and policy choices. These names are logical Cell keys.
The repository never accepts a provider ID as a substitute for an approved job ID.

## Release verification

Use a private test repository with one active workflow and one unambiguous
published check. Keep it separate from production and scope the installation to
that repository. Verify the following through the UI.

- Register once with both permissions. Save the workflow and a check using the
  same account. Confirm the second operation never asks to create an App.
- Attach the check in two repositories. Confirm neither attachment issues a
  runner credential. Restart the serving process with the same state key and
  object store. Test the saved workflow and the exact SHA for the check.
- Rotate the App key. Confirm previously opened setup choices are rejected and
  the selected workflow and check are unchanged. Test with a wrong key first
  and verify both integrations still work after that failed attempt.
- Delete the provider after reviewing both jobs. Confirm neither repository can
  use the removed binding. Check that a required rule stays blocked until an
  administrator changes the rule. Remove the test App separately on GitHub.

### GitHub qualification record

With a temporary private App installed on one repository, the organization owner
saved an Actions workflow, restarted Crab against the same object store and
verified the workflow again. The same installation discovered a published
check without another registration. Both integrations attached to two Crab
repositories. A malformed replacement key was rejected and the original
workflow still verified.

Disconnecting the App left zero shared integrations. Both repositories
showed both attachments as unavailable. The temporary installation and App
were removed separately on GitHub.

GitHub returned four runs for the sample SHA, publisher and check name.
Crab rejected that ambiguous result. Successful single-run verification and
successful key rotation use provider fixtures. Workflow discovery does not
exercise runner dispatch or merge enforcement.
