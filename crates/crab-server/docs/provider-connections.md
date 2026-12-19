# Provider connections and credential storage

```text
Organization account → integration for one target
                                  ↓
                        attach to a repository

Repository-only job → isolated credential
```

## Decision

Use one organization credential per explicitly saved account. Each integration
binds a specific target to that account. Repository admins can attach a shared
integration without seeing the account inventory or credentials. Repository-only
jobs have isolated credentials. Operator-provisioned files stay under operator
control.

| Credential | Allowed use |
| --- | --- |
| GitHub App | Actions and Checks according to verified installation permissions |
| GitHub token | GitHub Checks only |
| GitLab CI/CD token | Pipelines and commit statuses |
| GitLab status token | Commit statuses only |
| Buildkite, Azure Pipelines, CircleCI, Bitrise | Same provider only |
| Vercel, Cloudflare Pages, Netlify, Render | Same provider only, including Netlify OAuth grants |
| Codecov | Coverage checks |
| External connector or SonarQube | Same provider and exact normalized endpoint, including path |

Policy presets use the configured result source or runner. Advisory reviewers
use separate Crab-issued credentials. Public GitHub Checks, Codecov and SonarQube
targets can omit a credential. No empty account is created.

## Hard cutover

There is no legacy credential reader, background import or adoption action.
Before upgrading, inventory jobs, permissions, pins and required rules. Arrange
fresh credentials or upstream authorization. Back up the state key and Cell
data together. Drain old replicas, then deploy matching server and UI builds.

1. Reconnect organization providers, including existing GitHub Apps. Save each
   additional integration by choosing the account. Install the new runner
   credentials for dispatching jobs. Organization runner tokens use a new
   derivation domain to prevent an old token from regaining access.
2. Recreate repository-only managed jobs. Old local jobs and organization
   attachments appear unavailable. Replace attachments and required rules
   after verifying the new jobs. Disconnect obsolete rows. Keep rules in
   place until their replacements pass. Operator file bindings are unaffected.
3. Revoke obsolete credentials upstream. Old encrypted documents and backups
   follow storage retention. This release does not erase historical bytes.
   Rollback requires restoring the pre-upgrade snapshot and matching binaries.

## Storage and authority

| Cell | Logical key | Contents |
| --- | --- | --- |
| Organization | `organization/v2/providers` | Up to 32 account identities, scopes and versions |
| Organization | `organization/v2/credentials/{id}` | One encrypted PEM or token per account |
| Organization | `organization/v2/integrations` | Up to 32 jobs with names, revisions, versions and optional account IDs |
| Organization | `organization/v2/integrations/{id}` | Encrypted target, policy choices and optional account ID |
| Repository | `ci/v2/configurations/{id}` | Encrypted target, policies and optional credential reference |
| Repository | `ci/v2/credentials/{id}` | Encrypted credential for one repository-managed job |

The existing shared state key feeds separate BLAKE3 derivation domains for
job and credential encryption. XChaCha20-Poly1305 binds each organization
credential to its organization, account identity and version. Repository
credentials bind to the repository, job ID and credential reference.
The first save derives a retry-stable reference from the scope, job ID and
submitted credential using a keyed hash.

Equal tokens on independent jobs
are never automatically shared. Linked job revisions exclude rotating secrets.
Anyone with the shared state key and stored data can decrypt these records.
This is application encryption within Cellar. External KMS is outside this design.

## API and lifecycle

Organization-owner requests use `/api/organizations/{id}/integrations` and
the existing browser CSRF boundary. The list returns public account metadata
and an optional `authorization` on each job. Repository pickers return job
summaries only.

1. Choose a [GitHub App](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest)
   through `github/setup` and `connections` with `connect` or `use`. Request
   [scoped installation tokens](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-an-installation-access-token-for-a-github-app)
   as needed. The saved App remains available when setup is cancelled.
2. Token-based `setup`, `resources` and manual `configuration` accept a
   `secret` string for first use or a saved reference object containing
   `id` and `version`. First-use Netlify OAuth exchanges go through
   `netlify/oauth`. Encrypted setup continuations expire after ten minutes
   and bind to the organization, actor and purpose. Saved-account selections
   carry the reference only. Each lookup validates its provider.
3. POST the selected `setup_grant` or manual configuration. Validate the
   target and policies. Commit a new token account with its first job, or
   compare the selected account version in the same transaction as the job.
   Resolve the credential at test and execution time.
4. POST `connections` with `rotate`, account ID, expected version and new
   `secret`. Tokens receive syntax validation. App PEMs require installation
   verification. Increment dependent job versions to invalidate concurrent
   tests and edits. Preserve their revisions and repository ownership epochs.
5. POST `connections` with `revoke`, ID, expected version and ordered `jobs`
   IDs. Check the exact dependencies under the organization policy write
   lease. Retire those jobs and remove their active documents and account
   credential in one Cell transaction. Already dispatched work may finish.
   Removing a single job leaves the account available.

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
