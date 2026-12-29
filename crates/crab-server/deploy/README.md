# Deployment profiles

The server embeds Cellar. Provider, fault, restore, scale, and upgrade
qualification remain required before release. See [the runtime contract](../CELLAR.md)
for version-specific verification.

[Start Crab Playground](#try-a-published-image) with one Docker command.
For local development, [build the Compose demo](#start-locally-with-docker-compose).
For a team, [choose a provider and deploy with Helm](#deploy-for-a-team).
For staging, [provision a private Actions runner](actions/README.md).

![The TLS edge sends requests to replicas that share an OIDC provider and one storage root for catalog, identity state and repositories.](../../../diagram/crab-server/team-storage.svg)

| Target | Deployment asset | Workload identity | Status |
| --- | --- | --- | --- |
| Local Docker | `compose.yaml` | Synthetic local credentials | Native process smoke passed; container qualification pending |
| Guided single-host Docker | `setup.py` | Bundled RustFS or operator-owned S3 credentials and OIDC/GitHub sign-in | Single-node Compose |
| EKS | [AWS CDK and Helm](ecs/cdk/README.md), or `helm/crab-server` | EKS Pod Identity association | Recommended team profile; live qualification required |
| GKE | `helm/crab-server` | GKE Workload Identity Federation | Recommended team profile; live qualification required |
| AKS | `helm/crab-server` | AKS Workload ID | Recommended team profile; live qualification required |
| ECS/Fargate | [AWS CDK](ecs/cdk/README.md), `ecs/task-definition.example.json` | ECS task role | Evaluation profile; replacement grace is too short |
| Cloudflare Containers / R2 | `cloudflare/` | Bucket-scoped S3 credentials behind Cloudflare Access | Single-operator evaluation; native release gates apply |

The Kubernetes chart generates configuration from typed values, runs three or more replicas,
private probes and Prometheus metrics, an optional Prometheus Operator
`PodMonitor` and alert rules, a disruption budget, ingress isolation, optional
Transport Layer Security (TLS) ingress, and optional autoscaling. A provider is
release-qualified only after its live test matrix passes.

The disruption budget protects ready replicas while allowing an unhealthy pod
to be evicted during a node drain, so a broken process cannot indefinitely
block cluster maintenance.

## Storage lifecycle

S3 and GCS Terraform roots bound noncurrent repository versions to a configurable
90-day recovery window and remove abandoned multipart uploads after one day.
Azure versions remain unexpired because its available lifecycle condition cannot
measure age since becoming noncurrent safely. Provider cost alerts and the
restore runbook remain operator responsibilities.

## What CI verifies

Container CI exercises repository creation, an issue mutation and identical replay,
Git push, and process restart against a private RustFS instance. It also runs the
[quickstart stack](#try-a-published-image). It retains a
native receipt bound to the exact source and image digest. Backup restore, LFS
faults, and broader provider matrices require new native qualification.

The browser's Git import workflow fetches branches, tags, and Git LFS
payloads over HTTPS straight into object storage, and pull mirrors keep
following their upstream the same way. Configure `[import].allowed_hosts` and
allow the server workload outbound HTTPS to those hosts (or through the
configured proxy) when this workflow is enabled. The image's system `git`
executable remains for copying forks between Crab repositories.

Qualified server releases stay disabled until native qualification binds the
exact source, image, SDK version, and provider configuration. The container
workflow builds candidates and retains process-smoke receipts. Alpha releases
publish [evaluation images](#try-a-published-image) that are not qualified.

## Try a published image

Crab Playground includes the embedded UI and local RustFS on Linux AMD64 and ARM64,
including Docker Desktop. It trusts local requests. Keep the port on loopback
and use disposable data.

1. Run this command in an empty directory with Docker Compose v5.8.1 or
   newer. No checkout or cloud account is required. The OCI package contains the Compose
   configuration and pins all three images by digest. Omit `--yes` to review
   Compose's prompts before startup.

   ```sh
   docker compose -f oci://ghcr.io/crabbuild/crab-server:playground up -d --wait --yes
   ```

2. Open the [dashboard](http://127.0.0.1:8788/). Choose **Open survey** and
   **Run query**. Harbour should have 20 sightings. Return to the dashboard to
   continue the checklist. You can skip it and resume later in this browser.
3. In [crab/hello](http://127.0.0.1:8788/crab/hello), preview
   `observations.csv`. Compare `sample` with `main`, open a pull request
   and merge it. The CSV on `main` should now include Lagoon.
4. Create an issue. Run `docker compose -p crab-demo down` and repeat step 1. The issue and
   merged change should still be there. The demo seeds once per server volume.

The `:playground` tag follows the latest tested alpha. Repeat the launch command
to pick up a new release. Running containers do not update on their own.
To stay on alpha.3, use `:playground-2.0.0-alpha.3`.

From a source checkout, run `docker compose up -d --wait` at the repository
root with Compose 2.30+ to use the rolling `:alpha` server image and the
local seed script.

### Explore the sample repositories

Fresh **Blue Planet** samples in a local build or the forthcoming alpha.4 package connect four repositories.
Alpha.3 includes the same six visits and one model, without the expedition splits. Rebuilding does
not modify existing repositories. Use replay to try new materials after upgrading.

| Repository | Investigation | Check your result |
| --- | --- | --- |
| [crab/hello](http://127.0.0.1:8788/crab/hello) | Merge `sample`, then compare `second-count`. | Three stations, 23 morning sightings and a disagreement about Lagoon. |
| [crab/datasets](http://127.0.0.1:8788/crab/datasets/datasets) | Compare CSV with Parquet, then run `queries/quality.sql` in **expedition → train**. | 80 of 8,000 readings lack a temperature. |
| [crab/models](http://127.0.0.1:8788/crab/models) | Compare the two Git LFS checkpoints and review pull request #1. | The revised rule gets 950 of 1,000 test cases right. |
| [crab/gallery](http://127.0.0.1:8788/crab/gallery) | Compare `draft-v1` and `main`. Check the chart against the survey. | Harbour leads Reef by two for the full day. |

On the dashboard, choose **Git** (5 min), **Data** (10 min) or **AI** (15 min).
Run the supplied query, save the issue, merge the sample and create a repository from the checklist to earn the Contributor badge. Progress is specific to this browser and sample set. In the other two
paths, open the evidence and return to enter your counts. **Retry this path**
asks before clearing its correct answers in this browser. The server keeps your issues and edits.
Older samples keep the original checklist until replay.

The browser exercises use bundled synthetic data. To reproduce the scores in
a clone of **models**, run `git lfs pull` and `python3 evaluate.py`. The evaluator
reads both weight matrices and checks its predictions against `metrics.json`.
It uses only the Python standard library.

Use **Playground settings** on the dashboard for commands scoped to the
current Compose project. If the project is unknown, match the port in
`docker compose ls` before stopping or replaying a stack.

To repeat the walkthrough on the default `crab-demo` project, run the following.
It creates a fresh owner with four new repositories. Previous work stays
intact. Each replay uses additional storage. Refresh the dashboard afterward.

```sh
docker compose -p crab-demo exec server bash /etc/crab/demo.sh replay
```

### Check the local setup

Run these checks before starting the OCI package. Docker must be running
with Linux containers on AMD64 or ARM64 and Compose v5.8.1 or newer.

```sh
docker info --format '{{.OSType}}/{{.Architecture}}'
docker compose version
```

During startup, follow `docker compose -p crab-demo logs -f server` in a
second terminal. Look for the Playground readiness message and browser URL.
Press Ctrl+C to stop following the log. The following optional check
contacts GitHub for announced releases. New images may still be building.

```sh
docker compose -p crab-demo exec server bash /etc/crab/demo.sh check
```

### Choose a server image

With the checkout, set `CRAB_SERVER_IMAGE` to test a specific image. The UI is embedded in the
image. Version `2.0.0-alpha.2` predates the dashboard checklist and the
**View file** fix. To use a [locally built image](#run-one-container-with-your-aws-bucket),
run `CRAB_SERVER_IMAGE=crab-server:local docker compose up -d --wait`.

To verify Git, Git LFS and persistence with the locally built Playground image, run the following from
the repository root with Git LFS, Python 3, curl, jq and uuidgen installed. It uses a
separate project and deletes only its own test volumes.

```sh
CRAB_SERVER_IMAGE=crab-server:local CRAB_SERVER_PORT=18788 \
  crates/crab-server/deploy/smoke-quickstart.sh
```

To start **without sample data**, use the standalone stack instead. Run these
commands in a clean directory, then select **New repository** on the dashboard
and enable **Add README**. This example pins both the file and the image.

```sh
curl -fsSLO https://raw.githubusercontent.com/crabbuild/crab/v2.0.0-alpha.2/crates/crab-server/deploy/compose.quickstart.yaml
export CRAB_SERVER_IMAGE=ghcr.io/crabbuild/crab-server:2.0.0-alpha.2
docker compose -f compose.quickstart.yaml up -d --wait
```

Use the same file selection with `down` to stop a stack. **Adding `--volumes`
permanently deletes its repositories, settings and identities.**

### Diagnose a local startup

Run these commands in the directory where you started the demo.

```sh
docker compose -p crab-demo ps --all
docker compose -p crab-demo logs --tail 60 rustfs bucket-init server
```

| Symptom | Recovery |
| --- | --- |
| Port 8788 is allocated | Set `CRAB_SERVER_PORT=18788` in your shell and repeat the launch. Use port 18788 in browser and Git URLs. |
| Registry denies access or cannot find the tag | Check the published prerelease and the exact demo tag. Alpha.2 has no OCI demo. |
| RustFS is unhealthy or bucket initialization failed | Check Docker disk space and RustFS logs. A successful bucket initializer exits with code 0. |
| Demo setup was interrupted | Repeat the same launch with `--force-recreate`. Keep both volumes. Setup skips a completed demo and preserves existing branches. |
| Server configuration or directory initialization failed | Check the server log for the failed phase. Keep the original storage and server state together. |

### Test with local users

The development realm uses known passwords. Never connect it to shared data
or expose it beyond loopback. Stop the single-operator demo first. Keep the
default project names so the two stacks use independent storage.

1. Start Keycloak, RustFS and Crab. Ports 8788 and 18080 must be free.
   Use Compose v5.8.1 or newer in an empty directory. The package includes the local users,
   permissions and sign-in theme.

   ```sh
   docker compose -f oci://ghcr.io/crabbuild/crab-server:playground-team up -d --wait --yes
   ```

   The rolling tag follows the newest tested alpha. Use
   `:playground-team-2.0.0-alpha.3` to pin the release. From a source
   checkout, the equivalent command is

   ```sh
   docker compose -f crates/crab-server/deploy/compose.users.yaml up -d --wait
   ```

2. Open [Crab](http://127.0.0.1:8788/) in separate browser profiles.
   Use **Continue to sign in** with the [local realm accounts](oidc/README.md#start-the-idp).
3. Check `demo/team`. Alice administers it, Bob can push, Reader can browse and
   open issues, and Outsider cannot see it. Try creating a label as Bob and
   Reader. Only Bob should succeed.
4. As Bob, open **Settings → Git access**. Select `demo/team`, choose **Write**
   and generate a [scoped Git token](../docs/git.md#create-a-scoped-git-token).
   Clone `http://127.0.0.1:8788/git/demo/team.git` with username `crab` and the
   token as the password. Keep the token out of URLs. Push a change, then
   sign out. The same token should no longer work. Reader can only generate
   a read token. These HTTP credentials are for this loopback test only.
5. Stop the stack with `docker compose -p crab-local-users down`.
   The volumes retain accounts, repository state and the authentication key.

## Run one container with your AWS bucket

The private single-operator profile requires an existing S3 bucket and standard
AWS credentials. It generates its own configuration and peer TLS identity,
prepares the native account directory, and runs the embedded UI behind a
bundled streaming proxy. The server and management listeners stay on container
loopback; publish only the proxy to host loopback.

Use a [published image](#try-a-published-image) in place of `crab-server:local`,
or build it from the repository root:

```sh
docker build -f crates/crab-server/deploy/Dockerfile -t crab-server:local .

docker run -d --name crab-server --restart unless-stopped --stop-timeout 180 \
  -p 127.0.0.1:8788:8080 \
  -v crab-server-data:/var/lib/crab \
  -e AWS_BUCKET=your-existing-bucket \
  -e AWS_ACCESS_KEY_ID -e AWS_SECRET_ACCESS_KEY -e AWS_SESSION_TOKEN \
  crab-server:local
```

Export the AWS credentials in your shell before running this command. Temporary
credentials also require `AWS_SESSION_TOKEN`. The bucket must already exist;
the identity needs list/read/write/delete access under `repositories/`.

The server discovers the AWS region and persists it in its generated config,
so later `docker exec` administration commands use the same signing region.
`AWS_REGION` or `AWS_DEFAULT_REGION` can explicitly select that region. An
S3-compatible service additionally needs `AWS_ENDPOINT_URL_S3`; its default
region is `us-east-1`.
Plain HTTP test endpoints need `AWS_ALLOW_HTTP=true`.

Open <http://127.0.0.1:8788>. A new bucket starts with an empty repository catalog.
Create your first repository, then open `/team/project`:

```sh
docker exec crab-server crab-server --config /etc/crab/server.toml \
  repository create --owner team --name project --prefix team/project
```

The repository command initializes v2 Git and native collaboration state before
publishing the ready catalog entry. Existing repositories can be cataloged with
`repository adopt` instead. Ordinary serving does not convert old application
schemas; existing deployments still require their documented explicit preparation.

| Default | Value |
| --- | --- |
| Published UI/Git endpoint | `http://127.0.0.1:8788` |
| Storage root | `s3://your-existing-bucket/repositories` |
| Config and stable peer identity | `/var/lib/crab/server` |
| Disposable native cache | `/var/lib/crab/cells` |
| Staging admission limit | 32 GiB, further bounded by filesystem capacity |
| Native mutation durability | Object-storage proof before acknowledgement |

Each push therefore waits for one object-storage write. For faster pushes, run
two or more nodes with [`fleet` durability](../DESIGN.md#log-branch-and-tag-pushes-in-the-cell),
the default. A push then waits for a disk sync on the other nodes instead.

Keep `crab-server-data` across container replacement. It preserves the peer
identity and bucket binding; a different bucket requires a separate volume.
The generated peer identity lasts ten years and is never silently replaced;
back it up privately and plan explicit rotation before certificate expiry.
Catalog, repository and account data remain authoritative in object storage.

Check readiness or stop without deleting the volume:

```sh
docker exec crab-server crab-server --config /etc/crab/server.toml healthcheck
docker logs --follow crab-server
docker stop --time 180 crab-server
```

The entrypoint supervises both processes and drains the server on stop or proxy
failure. The native runtime may need up to 110 seconds to shut down; preserve
the termination grace when replacing containers. Building the embedded Cellar
SDK requires a Docker build environment with sufficient memory; use at least
16 GiB for the checked native image build.

This profile trusts one local operator. Internet-facing or team service requires
an explicit config with OIDC/GitHub sign-in and a canonical HTTPS origin; use
`--config /etc/crab/server.toml` with the managed profiles below. Explicit
arguments bypass container setup and retain operator-owned TLS and initialization.
Native provider, restore, fault and scale qualification gates still apply.

## Start locally with Docker Compose

Use this Compose stack as the standard local deployment. Run it from the
repository root with a reachable Docker Engine and the Compose plugin. Allocate
16 GiB of memory to Docker for the first image build.

```sh
docker compose --file crates/crab-server/deploy/compose.yaml \
  up --detach --build --wait
```

Open <http://127.0.0.1:8788/crab/hello>. The first start builds the locked
server image, starts a private RustFS object store, creates its bucket, creates
the `crab/hello` Crab repository, and prepares the account Directory over
private mTLS before Caddy starts. Later starts are idempotent.

Port `8788` serves the embedded UI, API, and Git endpoint. The
[Vite development server](../../../packages/ui/README.md#development) is
optional for frontend changes and proxies API and sign-in requests to `8788`.
If `8788` is already in use, set `CRAB_SERVER_PORT` to a free port when running
Compose and use that port to open the embedded UI.

![Host port 8788 maps to Caddy on 8080. Caddy forwards to the server on shared loopback. Only the private network reaches RustFS.](../../../diagram/crab-server/compose.svg)

The proxy shares the server's network namespace. It is the only process bound
to Docker's published port; Crab still binds to loopback and keeps its
unauthenticated local-trust invariant. The management listener and RustFS are
not published to the host.

Compose creates the peer CA and leaf once in a
persistent identity volume, so ordinary container recreation remains in the
same Cell fleet. A partial identity volume fails closed instead of silently
creating a different fleet.

### Initialize the repository

The repository initializer publishes its initial native SQLite root before
server startup.
Compose then waits until the catalog is valid and every repository can open its
current Git view. This profile is for local development and evaluation, not
remote or multi-user service.

Caddy preserves the validated external loopback
authority, so Git LFS action URLs also follow a custom `CRAB_SERVER_PORT`.

### Operate the local stack

Use the one-shot repository service to manage the durable catalog:

```sh
docker compose --file crates/crab-server/deploy/compose.yaml run --rm \
  repository-init --config /etc/crab/server.toml repository create \
  --owner my-team --name my-project --prefix my-team/my-project

docker compose --file crates/crab-server/deploy/compose.yaml run --rm \
  repository-init --config /etc/crab/server.toml repository list
```

Create returns only after the initial repository SQLite/LTX root has been
published, restored, identity-checked and marked `cell_ready`. Adopted
repositories first verify their complete capsule-v2 Git and shard/xorb closure,
then follow the same empty-Cell initialization and readiness transition; old
collaboration application data is not imported.

Inspect or stop the stack without deleting repositories:

```sh
docker compose --file crates/crab-server/deploy/compose.yaml exec server \
  crab-server --config /etc/crab/server.toml cells capacity --json --live
docker compose --file crates/crab-server/deploy/compose.yaml logs --follow server proxy
docker compose --file crates/crab-server/deploy/compose.yaml down
```

The capacity report is the server's resource-derived admission envelope, not a
benchmark result. It reports the configured local-disk limit and current
filesystem free space separately, plus effective capacity as the smaller of
that limit and the backing filesystem total.

The configured limit is the
admission ceiling even when the host filesystem is larger. Record it beside
live RSS, file-descriptor, latency and RustFS measurements when qualifying a
node profile.

The local-disk limit bounds Crab staging and Crab's copies of repository data.
Native Cellar cache needs an appropriate filesystem quota; it does not share this
budget.

### Remove local data

`docker compose down --volumes` permanently removes the local RustFS and peer
identity volumes, including the catalog and every repository. The next start
therefore creates a new, empty Cell fleet. The defaults need no
`.env` file. These optional environment variables customize local operation:

| Variable | Default | Purpose |
|---|---|---|
| `CRAB_SERVER_PORT` | `8788` | Localhost port published by Docker |
| `CRAB_TMP_SIZE` | `2g` | Bounded scratch space for maintenance and archives. Pushes and clones stage their packs in the data directory |
| `CRAB_SERVER_IMAGE` | `crab-server:local` | Server image name or prebuilt image reference |

The local Compose stack and native process qualification pin RustFS `1.0.0-glibc` GA by its multi-platform image digest.
Use a fresh
project and volume for qualification; earlier beta.8 records retain their original
provider identity and do not qualify GA.

The GA image has passed local
Colima startup, bucket creation, peer certificate initialization and the
HTTP/mTLS remote-owner publication/recovery test. Full GA fleet measurements
remain a separate gate.

The server image and both Compose proxies share the Dockerfile's Caddy build,
which carries the `golang.org/x/net` fix for
[GO-2026-6860](https://pkg.go.dev/vuln/GO-2026-6860); the official Caddy
2.11.9 image does not. The Cloudflare image reuses the server image's binary.

The dependency images are version- and digest-pinned. `RUSTFS_IMAGE` and
`AWS_CLI_IMAGE` exist for controlled mirrors. `CADDY_IMAGE` selects a prebuilt
image of the Dockerfile's `proxy` target. Keep overrides pinned. To use prebuilt
images, set both `CRAB_SERVER_IMAGE` and `CADDY_IMAGE` to their manifest digests
and add `--no-build` to `up`:

```sh
CRAB_SERVER_IMAGE=ghcr.io/crabbuild/crab-server@sha256:qualified_digest_here \
CADDY_IMAGE=your-registry/crab-server-caddy@sha256:proxy_digest_here \
  docker compose --file crates/crab-server/deploy/compose.yaml \
    up --detach --no-build --wait
```

### Qualify the native runtime

Build the server from the checkout root. For the release build, pass
`--binary ./target/release/crab-server` and an `--artifacts` directory
to [the process check](../tests/qualify_cellar_process.py).
See [the runtime guide](../CELLAR.md) for the test environment.
The native peer tests cover mTLS routing and graceful owner handoff. The process
script covers HTTP, Git publication, and restart recovery against RustFS.

Native multi-process crash, partition, restore, scale, and provider matrices
remain release gates.

## Set up your own server on one host

Run the terminal setup from the checkout with Python 3.11 or newer and Docker
Compose:

```sh
python3 crates/crab-server/deploy/setup.py
```

Choose private RustFS or an existing S3 bucket and prefix, then enter your
browser origin, sign-in provider, and the first organization owner's account
identifier. For GitHub, use the numeric user ID. For OIDC, use the exact issuer
and the account's `sub` claim for this client. Register the callback URL the setup
prints. Sign-in accounts and passwords are managed by your identity provider.

For a shared deployment, use an HTTPS origin and route it to the indicated
loopback port through a reverse proxy on the same host. Preserve the original
Host header. The wizard also accepts loopback HTTP and managed local HTTPS.

### Finish setup

The server prepares the first organization and account Directory. For a newly
provisioned bundled RustFS bucket, setup also prepares the authentication audit
and credential state before opening the UI and Git endpoint. For existing
storage, complete the private preparation steps in the
[operations guide](operations.md#replace-a-version-or-restore-a-deployment)
before admitting public traffic.

The owner can create repositories and manage
membership from the organization page after signing in.

The first build needs 16 GiB of memory available to Docker. With compatible
prebuilt images, set `CRAB_SERVER_IMAGE` and `CADDY_IMAGE` and pass `--no-build`.

### Use a local HTTPS name

Enter `crab.localhost` at the browser origin prompt. The wizard uses
`https://crab.localhost:8443` and starts the HTTPS proxy in Compose. You can also
enter another `.localhost` name or a full local HTTPS URL to select the port.
This profile requires Docker Compose 2.24.4 or newer.

Register the exact callback the wizard prints, including the port. If you use
OIDC, supply an HTTPS issuer. After startup, the wizard exports the public CA
certificate as `local-ca.crt` in the deployment directory.

### Trust local HTTPS

On macOS, an
interactive run offers to trust it for SSL in your login keychain if macOS
can't already verify the connection. Approve the macOS prompt if it appears.
You can rerun setup to accept later.

Unattended runs and other platforms
export the certificate for you to import into your browser and Git client.
Clients with a separate trust store may also need to import it. The Compose
volume retains the CA across container recreation.

### Operate the installation

Setup saves `server.toml`, the initial organization input, and secrets in a
private directory at `~/.config/crab-server`. Use `--directory` for another
installation. Keep that directory and the Compose volumes with the deployment's
backup. Rerunning setup uses the saved configuration and state key, and checks
readiness and storage access again.

Pass
`--configure-only` to write the files and review or edit `server.toml` before
starting. The [server configuration reference](server.example.toml) describes
optional settings such as SCIM and S3 client access. Supply matching ports and
mounts with `--compose-file` when a setting needs additional Docker wiring.

Use a separate deployment directory for a different storage root.

Use the same directory and Compose overrides when operating the stack:

```sh
python3 crates/crab-server/deploy/setup.py compose ps
python3 crates/crab-server/deploy/setup.py compose logs --follow server directory-init proxy
python3 crates/crab-server/deploy/setup.py compose down
```

The guided stack keeps the published port and shared loopback network alive
while the Crab server restarts. Caddy resumes serving requests once Crab is
ready.

When upgrading an older guided stack whose `server` service publishes
the port, run `setup.py compose down` once before starting the updated stack
with the same deployment directory and overrides. The saved data and local CA
are retained by a normal `down`.

The guided profile provisions an empty organization and uses the existing
[storage and upgrade contracts](operations.md#replace-a-version-or-restore-a-deployment).

## Deploy for a team

Use the Helm chart on Amazon Elastic Kubernetes Service (EKS), Google Kubernetes Engine (GKE), or Azure Kubernetes Service (AKS). One chart preserves the server runtime contract across providers.

The shortest supported team path is:

| Owner | One-time setup | Per release |
| --- | --- | --- |
| Platform team | Apply one provider Terraform root; configure DNS, TLS, ingress, and workload identity | Review infrastructure drift |
| Identity team | Register the OIDC callback and store the client secret | Rotate under the runbook |
| Crab service owner | Create the namespace, stable state-key Secret, and team values | Verify the signed release record, change one image digest, and run `helm upgrade` plus `helm test` |

No repository list belongs in the server configuration. Create or adopt a
repository once through the management CLI; every replica discovers the shared
catalog update from object storage.

```text
Provider values ────┐
Image, OIDC, ingress ├─→ Helm release → 3+ pods → one storage root
Secret + state key ─┘                    ↑
                               Cloud workload identity
```

Complete the setup in this order:

1. Create versioned storage and provider workload identity with `terraform/aws`, `terraform/gcp`, or `terraform/azure`.
2. Grant the workload identity access only to the dedicated storage boundary.
3. Register the OpenID Connect (OIDC) callback `https://git.example.com/auth/callback`
   and Back-Channel Logout URI `https://git.example.com/auth/backchannel-logout`.
   Set `backchannel_logout_session_required=false`; Crab currently supports
   subject-scoped Logout Tokens, not `sid`-only delivery.
4. Export Terraform's generated provider values and edit the provider-neutral team values file.
5. Create a dedicated namespace with the Restricted Pod Security policy, create
   the Kubernetes Secret, and install the chart.
6. Run `helm test` to prove a fresh workload can read, list, write, conditionally update, and delete through its cloud workload identity.
7. Run [`cells bootstrap-organization`](../CELLAR.md#organization-authority) through
   a running pod to initialize the Directory and register the first owner. Keep
   the inputs and organization UUID for safe retries.
8. [Create the first repository](helm/crab-server/README.md#create-the-first-repository)
   and run `crab-server --config /etc/crab/http-server/server.toml team-preflight`
   in the pod. The preflight checks Directory readiness, private readiness, and
   workload storage access.
9. Complete the native multi-replica provider and fault qualification before
   admitting critical repositories. Verify OIDC, Git, and LFS through public
   ingress.

Do not grant team members direct write credentials for the storage root. Git,
LFS, browser, and administration traffic must pass through the server so its
authorization, locking, and atomic publication rules remain authoritative.
The production chart also rejects static cloud credentials, credential-source
overrides, unsigned or cleartext storage modes, and custom provider endpoints
in `extraEnv`; the provider ServiceAccount is the only supported credential
path.

[The infrastructure bootstrap guide](terraform/README.md) creates storage and
identity. [The Kubernetes deployment guide](helm/crab-server/README.md)
contains install commands. [The operations runbook](operations.md) covers
rollout, rollback, rotation, incidents, and restore qualification.

## Repository lifecycle

The server discovers repositories from a bounded, versioned catalog below the
configured storage root. It never scans a bucket and never treats GC metadata
as an application registry.

```sh
crab-server --config server.toml repository create \
  --owner my-team --name my-project --prefix my-team/my-project \
  --members-file members.toml

crab-server --config server.toml repository adopt \
  --owner my-team --name existing --prefix imports/existing \
  --members-file members.toml

crab-server --config server.toml repository set-members \
  --owner my-team --name my-project --members-file members.toml

crab-server --config server.toml repository list
```

### Upgrade Git root format 1 offline

Drain and stop every server replica and all other writers, including
older CLI and SDK clients, gateways, mirrors and maintenance processes.
Preserve the complete root and matching external keys using the
[replacement procedure](operations.md#replace-a-version-or-restore-a-deployment).

```sh
crab-server --config server.toml repository upgrade-format \
  --owner my-team --name my-project
```

Keep storage available. Run this binary once with the same configuration,
provider credentials and scratch access; do not invoke a live management HTTP
route or run it through a serving pod. It selects the existing catalog placement,
preserves adopted Git identity, and prints the exact resulting format/root
digest/ref epoch.

### Verify the upgrade

The upgrade accepts up to 2 GiB of authenticated metadata and frontier
data. If the reply is lost, repeat the command with all writers stopped.
A repository already on the current format stays unchanged. A signal requests cancellation and waits for cleanup.

Resume only compatible writers after successful receipts for all selected repositories;
this command does not migrate Cellar/application state or make mixed-version
rollback safe. Existing roots for pending creation/import entries can be upgraded
without changing catalog/application or job state.

Reserved import identity is
checked before effect; a missing root is an error, never an initialization request.
After restarting compatible servers, resume the original failed import normally.

### Set initial membership

Pass `--members-file -` to read the TOML membership document from standard
input, which is useful with `kubectl exec --stdin`. Authenticated deployments
require at least one `admin` member when creating or adopting a repository;
unauthenticated loopback deployments may omit membership.

`create` initializes canonical Crab layout and manifest objects, CAS-publishes
`empty_cell_pending`, provisions and verifies the initial SQLite/LTX root, then
CASes `cell_ready`. Exact retries retain the catalog UUID and restore the
published root before completing. `adopt` requires canonical Git objects,
publishes `empty_cell_pending`, initializes a new empty application Cell and
then publishes `cell_ready`.

### Replace existing members

`set-members` uses one conditional catalog update
and reports a conflict instead of replaying a stale decision over a concurrent
change. Browser Settings → Members uses the same revision contract and CSRF
protection. Both paths create one durable membership audit event with the
accepted catalog change.

Only version 3 catalogs with canonical relative audit
paths are accepted. Every running replica checks the catalog every five seconds and
swaps routing only after all records pass Cell readiness validation; in-flight
requests retain the previous repository handle.

### Invalidate sessions

Back-channel delivery invalidates all browser sessions and derived Git tokens
for the Logout Token's exact issuer and subject. The identity index is mandatory;
sessions without a matching marker require sign-in again. A valid or replayed delivery returns
200, while malformed or invalid tokens return 400.

## Why Lambda is excluded

Lambda is not a supported full data-plane target. Native receive, upload-pack,
LFS, archive downloads, and maintenance can stream for minutes and use large
bounded scratch space. API Gateway and Lambda buffering, payload, duration,
and ephemeral-runtime constraints change those semantics. A future Lambda
adapter may host bounded control-plane operations, but it must not be described
as the same server deployment.
