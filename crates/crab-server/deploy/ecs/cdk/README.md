# Deploy Crab Server on AWS with CDK

Run the CDK commands from `crates/crab-server/deploy/ecs/cdk/`.
Pick a deployment profile for your region.

```text
Browser, Git or LFS → one HTTPS hostname → load balancer
  ├─ Team candidate → EKS Auto Mode → multiple pods
  └─ Evaluation     → ECS Fargate   → single task

Both profiles use private, versioned S3 storage.
```

Choose [Cognito managed login](identity.md#cognito-managed-login),
direct GitHub OAuth or an external OpenID Connect provider.

The [ECS evaluation profile](../README.md) runs one Linux amd64
task with 1 vCPU, 3 GiB of memory, and 50 GiB of scratch. ECS replaces its
singleton serially, so deployments can interrupt service. Fargate can stop
the container after 120 seconds, while Crab permits longer Git, LFS, and
archive transfers.

The EKS profile runs the existing [team chart](../../helm/crab-server/README.md).
Qualify interrupted writes, backup and restore, and the exact upgrade pair
before moving critical repositories.

## Register the identity client

Follow [client registration](identity.md#register-the-identity-client)
before entering the deployment parameters. The guide covers the public
hostname, callbacks, managed login and optional email delivery.

## Supply deployment parameters

Save your deployment JSON outside version control and point `CRAB_CONFIG` to
it. The app requires these settings:

| Field | Value to supply |
| --- | --- |
| `stackName` | A stable CloudFormation stack name in your account and region. |
| `hostname` | Your real, lowercase public DNS hostname. CDK derives every identity URL from it. |
| `image` | Your verified Linux amd64 server image reference pinned by SHA-256 digest. A private ECR repository must be in the deployment account and region. |
| `taskNetwork` | Required for ECS. Use `private` for private ECS subnets with a NAT gateway in each of two zones, or `public` for the lower-cost pilot with direct task egress. The ALB is public in both modes, and only its security group can reach the task proxy. |
| `eks` | Supply this object for EKS instead of `taskNetwork`. See the EKS inputs below. |
| `dns` | Supply both `hostedZoneId` and `hostedZoneName` for an existing, publicly delegated Route 53 zone. CDK creates an ACM certificate and an ALB alias. For external DNS, supply `certificateArn` for an issued regional ACM certificate and create a DNS-only CNAME from `hostname` to the `LoadBalancerDnsName` output. A Route 53 zone may also use an imported certificate. |
| `identity` | An object with `provider` set to `cognito`, `github`, or `oidc`. OAuth clients supply `clientId`; OIDC also supplies `issuer`. GitHub requires `clientSecret`; OIDC may supply `clientSecret` and `scimToken`. Each secret reference contains the complete Secrets Manager `arn` and, if encrypted with a customer-managed key, its `kmsKeyArn`. |

GitHub and OIDC require `identity.organization` with the organization `id`
(a new UUID, kept for the lifetime of the deployment), `handle`, `name`, and
`ownerSubject`. Crab bootstraps that organization and exact first-owner
identity before exposing the service. Keep the hostname, client and owner
binding stable after provisioning. Changing them in a deployed stack requires
a separate migration. Manage later owner changes in Crab.

Optional organization-owned resources:

- `alarmTopicArn` links the unhealthy-target and ALB error alarms to an
  existing SNS topic. Confirm that the topic's notifications reach your
  operators.
- `backup` with `planId` and `roleArn` adds the repository bucket to your
  regional AWS Backup plan. Enable S3 in AWS Backup for the region. The
  role must trust AWS Backup and have access to back up the bucket. Use
  your plan's retention policy and verify scheduled backup and restore.
  Preserve the matching auth state key and other required material separately.
  The stack identifies its state secret in the `StateSecretArn` output.
  See [AWS Backup for S3](https://docs.aws.amazon.com/aws-backup/latest/devguide/s3-backups.html)
  and [Crab restore and replacement](../../operations.md#replace-a-version-or-restore-a-deployment).

### EKS inputs

Use a fresh stack name for the EKS profile. Install `kubectl` within one minor
version of the cluster and Helm. Use GitHub or an external OIDC client. A user
pool you manage can also serve as the external OIDC issuer.

- `eks.version` selects an EKS Kubernetes minor version in standard support.
- `eks.adminPrincipalArn` is the same-account IAM role or user the deployment
  command uses for Kubernetes access. CDK grants that principal cluster access.
  Set `eks.assumeAdminRole` when the Kubernetes CLI assumes this role.
  Pass `--kube-profile` to the deploy command when Kubernetes uses a different
  AWS CLI profile from CloudFormation. The Kubernetes profile must use a
  non-root identity in the same account.
- `eks.publicApiCidrs` lists the IPv4 egress CIDRs from which those
  operators and pipelines connect. The cluster also exposes a private API
  endpoint inside the VPC.

CDK creates a private workload network across three Availability Zones.
EKS Pod Identity scopes the Crab ServiceAccount to the repository prefix.
EKS Auto Mode manages the compute nodes. Helm uses three AMD64 nodes across
three zones, a disruption budget, and the existing chart's 630-second drain
budget.

The deploy command prepares the fresh root and first owner, runs
`team-preflight` on the ready replicas, runs the Helm storage probe, then
registers the service with the HTTPS ALB and waits for three ready replicas
to become healthy targets.

### Repeat a deployment

The command can be rerun with the same settings after an interrupted deployment.
Use the [coordinated upgrade and restore runbook](../../operations.md#replace-a-version-or-restore-a-deployment)
to change the server image on an existing EKS deployment. For a canonical
hostname migration, stage DNS, TLS, and the new identity callbacks before
draining the replicas.

Preserve the existing state key, issuer, app client,
and repository root through the cutover. A changed `hostname` alone fails the
deployment's state binding check. To perform planned node maintenance, drain
one node at a time and verify a replacement and Git reads before moving to
the next node.

## Cognito managed login

Use the [Cognito guide](identity.md#cognito-managed-login) for
[SES delivery](identity.md#optional-ses-delivery) and
[email or social sign-in on EKS](identity.md#email-and-social-sign-in-on-eks).

## Deploy and operate

Select your credentials with `AWS_PROFILE` and set `AWS_REGION`. Bootstrap
each account and region once:

```sh
npm run cdk -- bootstrap -c "config=$CRAB_CONFIG"
```

Then run:

```sh
npm run deploy -- --config "$CRAB_CONFIG" --region "$AWS_REGION"
```

The command checks the pinned private ECR image, the selected AWS account,
Route 53 delegation and CAA policy or an imported ACM certificate, identity
discovery and secret references, and any configured backup or alarm
integration, then runs CDK deploy.

Use `--preflight-only` to
run the checks without creating AWS resources. For private ECR, grant the
deployment principal `ecr:BatchGetImage` on the image repository. A pipeline can pass
`--require-approval never` after reviewing the stack changes. External DNS
operators add the DNS record after receiving the load balancer output.

Deployments to independent stacks can run from the same checkout.

### Test the deployed stack

Open the stack's `Url`. Test browser sign-in, a private repository push and
fetch, and an LFS round trip. For OIDC and SCIM, verify offboarding with both
an existing browser session and Git credential.

For OAuth client secret or SCIM
token rotation, make the new value `AWSCURRENT` in Secrets Manager and rerun
`npm run deploy` with the same config. ECS pins the version in the task
definition and EKS rolls the Helm workload when a provider secret version changes.

Allow for the profile's coordinated restart. Verify fresh sign-in or provisioning
before retiring the previous provider credential. Keep the auth state key stable
across replacements. Follow the preparation and backup procedures for image
updates that change persistent formats.

### Check workload identity

For ECS, the task role accesses the repository prefix through an S3 gateway
endpoint. The execution role retrieves configured secrets. Management and peer
TLS stay on task loopback. Use the `ClusterName` and `ServiceName` outputs for
ECS Exec.

For EKS, credentials come from Pod Identity, and management traffic
is restricted to cluster peers. Treat Kubernetes access to the Crab namespace
as privileged access to the application's Secrets Manager material.

## Retire a deployment

1. Inventory the deployment and any separate DNS, identity, backup, and
   monitoring stacks. Complete verification and decide which repository
   objects and recovery points to retain. Follow the
   [coordinated restore runbook](../../operations.md#replace-a-version-or-restore-a-deployment)
   before pointing a replacement deployment at retained data.
2. Stop public ingress and wait for writers to shut down. On EKS, drain the
   Crab workload and remove its `TargetGroupBinding` while the Kubernetes API
   is still reachable. On ECS, scale the service to zero and wait for its
   tasks to stop.
3. Stop the deployment's scheduled backups. If EKS or ALB deletion protection
   was enabled, disable it before running
   `npm run cdk -- destroy -c "config=$CRAB_CONFIG" <server-stack-name>`.
   If you used managed SES, remove the mail stack through CloudFormation
   after all senders have stopped using it. This removes the SES identity
   and three CNAME records. Check for previous domains and pending setups.
   Remove external DNS records and any parent NS delegation before deleting
   the delegated hosted zone.
4. CloudFormation retains the repository bucket, any managed Cognito pool,
   and the authentication state secret. If you are permanently retiring the
   data, remove all S3 object versions and delete markers, abort incomplete
   multipart uploads, and delete the buckets. Remove only the identity pools,
   secrets, ECR images, backup recovery points, and log groups owned by this
   deployment. Leave shared resources in place.
5. Check every region used by the deployment or its backup copies for
   remaining recovery points, EBS volumes, NAT gateways, public IPv4
   allocations, and load balancers. Include EKS-managed EC2 resources in
   the inventory. A deleted stack can leave retained resources that continue
   to accrue charges.
