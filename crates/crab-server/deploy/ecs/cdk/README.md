# Deploy Crab Server on AWS with CDK

This CDK app provisions an HTTPS Application Load Balancer and private, versioned
S3 storage in the deployment region. Choose EKS Auto Mode for the multi-replica
team candidate or ECS Fargate for the single-task evaluation profile. The UI, API,
Git, and Git LFS share one hostname. Choose managed Cognito, direct GitHub
OAuth, or an external OIDC provider for sign-in.

The [ECS evaluation profile](../README.md) runs one Linux amd64
task with 1 vCPU, 3 GiB of memory, and 50 GiB of scratch. ECS replaces its
singleton serially, so deployments can interrupt service. Fargate can stop
the container after 120 seconds, while Crab permits longer Git, LFS, and
archive transfers. The EKS profile runs the existing [team chart](../../helm/crab-server/README.md).
Qualify interrupted writes, backup and restore, and the exact upgrade pair
before moving critical repositories.

## Register the identity client

Choose the real public DNS hostname first. Use Node.js 22 or newer, AWS CLI v2,
credentials for the target account, and the server image pinned by digest.
Install the CDK app dependencies:

```sh
npm ci
```

For GitHub or an external OIDC provider, set `CRAB_HOSTNAME` to the hostname
you own and `CRAB_IDENTITY_PROVIDER` to `github` or `oidc`. For OIDC, set
`CRAB_OIDC_ISSUER` to the provider's exact issuer:

```sh
set -- --hostname "$CRAB_HOSTNAME" --provider "$CRAB_IDENTITY_PROVIDER"
if [ "$CRAB_IDENTITY_PROVIDER" = oidc ]; then
  set -- "$@" --issuer "$CRAB_OIDC_ISSUER"
fi
npm run onboarding -- "$@"
```

The command prints the callback URL for the specified hostname. For OIDC, it
also checks discovery and prints the back-channel logout and SCIM URLs. Use the
printed values to register the application and assign the initial owner in
GitHub or the company provider. A broker can register GitHub and company login
upstream and expose one OIDC issuer to Crab. External client registration,
tenant consent, and user or group assignment require access to that provider.

- **GitHub**. Register an organization-owned OAuth App. Use its client ID and
  store the client secret as a plaintext string value in Secrets Manager. Use
  the first owner's numeric GitHub user ID for `ownerSubject`. Crab uses the
  GitHub account for identity and Crab roles for authorization.
- **External OIDC**. Register an authorization-code client with S256 PKCE.
  Request the `openid`, `profile`, and `email` scopes. Use the exact signed
  `sub` the provider issues for the owner and this client. For a confidential
  client, store its secret in Secrets Manager. For a public PKCE client, omit
  `clientSecret`. To enable signed subject-scoped logout, register the printed
  back-channel URL with session-required disabled.
- **SCIM**. For OIDC deployments using SCIM, store a dedicated random 32–512
  character token in Secrets Manager. Configure the provider with that token and
  the printed SCIM URL. Map `externalId` to the exact OIDC `sub` and provision
  the owner before their first login. Organization owners link provisioned groups
  to Crab teams after sign-in. See [team sign-in](../../../docs/sign-in.md).
- **Managed Cognito for ECS**. CDK registers the client, callback, and invitation-only
  user pool. Set `CRAB_FIRST_USER_EMAIL` privately for the first deploy. The
  Cognito sign-in page's **Forgot your password?** flow sets the first user's
  password by email. Grant them access through Crab after sign-in.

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
  AWS CLI profile from CloudFormation.
- `eks.publicApiCidrs` lists the IPv4 egress CIDRs from which those
  operators and pipelines connect. The cluster also exposes a private API
  endpoint inside the VPC.

CDK creates a private workload network across three Availability Zones.
EKS Pod Identity scopes the Crab ServiceAccount to the repository prefix.
EKS Auto Mode manages the compute nodes. Helm uses three AMD64 nodes across
three zones, a disruption budget, and the existing chart's 630-second drain
budget. The deploy command prepares the fresh root and first owner, runs
`team-preflight` on the ready replicas, runs the Helm storage probe, then
registers the service with the HTTPS ALB and waits for three healthy targets.

The command can be rerun with the same settings after an interrupted deployment.
Use the [coordinated upgrade and restore runbook](../../operations.md#replace-a-version-or-restore-a-deployment)
to change the server image on an existing EKS deployment. To perform planned
maintenance, drain one node at a time and verify a replacement and Git reads
before moving to the next node.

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

The command checks the selected AWS account, Route 53 delegation and CAA policy or an imported
ACM certificate, identity discovery and secret references, and any configured
backup or alarm integration, then runs CDK deploy. Use `--preflight-only` to
run the checks without creating AWS resources. A pipeline can pass
`--require-approval never` after reviewing the stack changes. External DNS
operators add the DNS record after receiving the load balancer output.

Open the stack's `Url`. Test browser sign-in, a private repository push and
fetch, and an LFS round trip. For OIDC and SCIM, verify offboarding with both
an existing browser session and Git credential. Secret rotation requires a
new ECS task to pick up the new value. Keep the auth state key stable across
replacements. Follow the preparation and backup procedures for image updates
that change persistent formats.

For ECS, the task role accesses the repository prefix through an S3 gateway
endpoint. The execution role retrieves configured secrets. Management and peer
TLS stay on task loopback. Use the `ClusterName` and `ServiceName` outputs for
ECS Exec. For EKS, credentials come from Pod Identity, and management traffic
is restricted to cluster peers. Treat Kubernetes access to the Crab namespace
as privileged access to the application's Secrets Manager material.

ALB, the selected compute and control plane, storage, NAT gateways in private
mode, and enabled integrations incur AWS charges. Remove the serving infrastructure with
`npm run cdk -- destroy -c "config=$CRAB_CONFIG"`. Remove external DNS separately.
CloudFormation retains the versioned repository bucket, any managed Cognito
pool, and the authentication state secret. Follow the restore runbook before
pointing a replacement deployment at existing data.
