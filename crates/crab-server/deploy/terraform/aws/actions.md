# Qualify Crab Actions on AWS staging

Run [Crab Actions AWS qualification](../../../../../.github/workflows/actions-aws-qualification.yml)
from `main` against a dedicated EKS deployment, S3 root and private EC2
runner. The workflow never applies Terraform, installs software or signs
approvals. Use a disposable organization with trusted writers only.

## Prepare staging

1. Provision the [AWS storage and identity root](../README.md) and install
   the [team chart](../../helm/crab-server/README.md) with Actions off.
   Use the chart-managed `server.toml`, NetworkPolicy, HTTPS ingress and
   Keycloak with a dedicated browser account. Give it private repository
   creation in one test organization with default branch `main`. Allow the
   account to push, dispatch, rerun and manage its own PRs and branches.
2. Create the GitHub environment `actions-staging`. Restrict deployments to
   `main`, require reviewer approval and bind the AWS OIDC role to this
   repository and environment. The Ubuntu workflow host must reach EKS,
   Crab HTTPS and the Keycloak realm. For private endpoints, use a dedicated
   ephemeral workflow host with private routes. Keep it separate from the
   Crab execution host.
3. Grant the role `eks:DescribeCluster` on that cluster and Kubernetes
   `get` on the named Deployment, ConfigMap and NetworkPolicy in the test
   namespace. For verification add `ec2:DescribeInstances`,
   `ssm:GetCommandInvocation` and `ssm:SendCommand` limited to **both**
   the Terraform document and its one tagged EC2 target. Anyone with this
   role can restart that runner. Exclude shell documents, S3 access,
   Kubernetes Secrets, pod exec and deployment writes.

Set environment secrets `CRAB_USERNAME` and `CRAB_PASSWORD` for a Keycloak
account that can use the standard login form unattended. Each invocation
uses a new session and signs out on exit. Keep all signing keys outside CI.

| Environment variable | Value |
| --- | --- |
| `CRAB_QUALIFICATION_ROLE`, `CRAB_AWS_ACCOUNT`, `CRAB_AWS_REGION` | OIDC role ARN, account ID and region |
| `CRAB_CLUSTER`, `CRAB_NAMESPACE`, `CRAB_RELEASE` | Cluster, namespace and rendered Deployment name |
| `CRAB_IMAGE_DIGEST`, `CRAB_STORAGE` | Verified API image digest including `sha256:` and exact Terraform `storage_url` |
| `CRAB_ORIGIN`, `CRAB_ISSUER` | HTTPS origin and HTTPS Keycloak issuer ending in `/realms/NAME`, without trailing slashes |
| `CRAB_REPOSITORY` | Fresh lowercase `owner/actions-demo` in the test organization |
| `CRAB_REPOSITORY_ID` | Leave unset until seeding, then pin the new UUID |
| `CRAB_SOURCE`, `CRAB_INSTANCE` | For verification, full 40-character server commit and runner instance ID |

## Seed and enroll once

1. Choose **Actions → Crab Actions AWS qualification → Run workflow → seed**.
   This checks EKS, creates a private repository, pushes the unchanged
   [smoke workflow](../../../examples/actions/smoke.yml) and previews all
   three plans. Pin `repository` from `seed.json` in `CRAB_REPOSITORY_ID`.
   If creation succeeded but seeding failed, inspect the new repository
   before retrying with a fresh name. Seed never resets an existing repo.
2. Independently inspect the workflow, commit, repository, owner epoch and
   plan digests. Follow [executor enrollment](../../../CELLAR.md#actions-executor-enrollment)
   to sign a manual approval and a combined push and pull request approval.
   Include `Checkout verified` and `Artifact verified` in `log_lines`.
3. To provision a host, set the optional input below in the same staging
   Terraform root. Substitute a trusted Ubuntu 24.04 ARM64 AMI with a
   current SSM Agent using `ssmmessages`, a private subnet and a dedicated
   security group on the API peers. Review the plan before applying.

   ```hcl
   actions_runner = {
     ami_id                 = "<trusted-ami-id>"
     subnet_id              = "<private-subnet-id>"
     peer_security_group_id = "<api-peer-group-id>"
   }
   ```

   This creates an encrypted 100 GiB disk, one `m7g.xlarge`, a dedicated
   instance role with the staging storage policy, private peer rules and a
   restricted SSM document. Provide outbound HTTPS for S3, SSM and package
   access, and direct routes with API egress to the runner on TCP 8789.
   Use the `actions_runner` output for the instance ID, document and
   chart `actions.runnerCIDRs` entry. Keep the host out of production.
4. [Install and verify signed media](../../actions/README.md) on EC2.
   [Roll out the matching remote executor](../../helm/crab-server/actions.md)
   and run the Helm storage test. Set the remaining environment variables.
   Remove repository creation permission when no longer needed.

## Verify and recover

1. Run **verify**. Expect `check.json` and `verify.json` with `ok: true` in
   the seven-day evidence artifact. The checks cover a new push to `main`,
   dispatch, rerun on the same commit and a same-repository PR test merge.
   Each attempt must have two successful jobs, both log markers, released
   claims and a sealed ZIP with matching byte count, SHA-256, commit,
   event and attempt. Inspect the run IDs in Crab Actions.
2. **Restart interrupts other jobs.** Reserve the host exclusively and
   drain unrelated work. Run **restart** to repeat verification and then
   restart only `crab-actions-runner.service`. Require a changed systemd
   invocation in `restart.json`, identical prior proof and a fresh successful
   dispatch in `recover.json`. This tests a clean restart after completion.
   Host loss during execution and cancellation still need separate tests.
3. On failure check the report stage, run ID and service journal. The
   verifier closes its PR and removes its branch only at the expected tip.
   After interruption inspect leftover PRs and `qualification-*` branches
   before cleanup. Commits on `main` and run history remain for inspection.

There is no scheduled polling. Budget four two-job attempts per verification
and one more for restart on an otherwise idle repository. Each proof is
limited to 64 KiB with one-day retention. Status polling runs every 2.5
seconds for up to three minutes per wait. EC2, disk, networking and storage
costs continue while provisioned. To retire the runner, drain, disable
Actions on the chart, stop the service, then review a Terraform plan with
`actions_runner = null`. Removing the host destroys its local disk.

## Exercise the verifier locally

Start the [isolated Lima demo](../../../examples/actions/README.md) and
install UI dependencies with `npm ci --prefix packages/ui`. From the
repository root use Node 24 and an empty report directory. The local flag
targets only the demo on port 19140 and skips AWS and OIDC.

```sh
mkdir evidence
node packages/ui/scripts/qualify-actions.mjs verify evidence --local
limactl shell --workdir / crab-actions-demo sudo systemctl restart crab-demo
curl -fsS --retry 20 --retry-all-errors --retry-delay 2 http://127.0.0.1:19140/api/session >/dev/null
node packages/ui/scripts/qualify-actions.mjs recover evidence --local
```

Expect four verified attempts and two recovery records with `ok: true`.
