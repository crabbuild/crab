# Deploy Crab Server on AWS with CDK

This CDK app provisions one Linux amd64 Fargate task, an HTTPS Application Load
Balancer, versioned private S3 storage in the deployment region, and an
invitation-only Cognito user pool. It serves the bundled UI, Git, and APIs
through the same hostname. Crab uses Cognito for OIDC and owns sessions and
repository permissions.

This is the [ECS evaluation profile](../README.md). The singleton uses 1 vCPU,
3 GiB memory, and 50 GiB temporary storage. A replacement can interrupt service.
The 120-second Fargate stop limit can interrupt a long Git, LFS, or archive
transfer. Qualify replacement, restore, and upgrade before moving critical
repositories to this profile.

## Deploy

Use Node.js 22 or newer, AWS credentials for the target account and region, and
a public DNS name you control. Supply a qualified Linux amd64
`crab-server` image pinned by digest. Use the image reference from your Crab
release evidence or an image built with the
[server Dockerfile](../../Dockerfile) and published to ECR in the deployment
account and region.

From this directory, configure your AWS profile and run:

```sh
npm ci
npm run cdk -- bootstrap

read -r crab_admin_email
npm run cdk -- deploy \
  -c hostname=crab.example.com \
  -c hostedZoneId=Z0123456789EXAMPLE \
  -c hostedZoneName=example.com \
  -c 'image=ghcr.io/crabbuild/crab-server@sha256:<qualified-digest>' \
  --parameters "FirstUserEmail=$crab_admin_email"
```

Enter the first user's email at the `read` prompt. Replace the full image
reference with the pinned reference for your build. The hosted zone must be a
public Route 53 zone that already answers for the selected hostname. CDK
validates the ACM certificate and adds the ALB alias.

For external DNS, omit the hosted zone settings and pass
`-c certificateArn=<issued-ACM-certificate-ARN>`. The ACM certificate must
cover the hostname and belong to the deployment region. Create a DNS-only CNAME
from your hostname to the stack's `LoadBalancerDnsName` output.

The task uses its IAM role to access the `repositories/` prefix through an S3
gateway endpoint. The VPC uses two public subnets without a NAT gateway. The
task's security group accepts ingress on the proxy port only from the ALB
security group. Management and peer TLS remain on loopback.

## Sign in

Open the stack's `Url`, select **Continue to sign in**, then **Forgot your
password?** to set a password for the first account through email verification.
The stack provisions the account without sending an invitation email. Add
additional users in Cognito and grant them access through Crab's repository or
organization settings. Use the Cognito user's stable OIDC subject for explicit
repository grants, as described in [Team sign-in](../../../docs/sign-in.md).

## Operate and remove the stack

The first deployment prepares the new S3 root and waits for private Crab
preflight before the ALB can route traffic. Secrets Manager preserves the peer
identity and authentication state key across task replacement. For upgrades
that change persistent formats, follow the
[preparation and backup procedures](../../operations.md#manage-membership-and-sessions)
before reopening ingress. The startup preflight blocks traffic until the
operator prepares an existing root.

Repeat the CDK command with the same context and an updated image digest to
change images. Use the `ClusterName` and `ServiceName` outputs for ECS Exec
administration. Container config lives at `/var/lib/crab/server/server.toml`.
Test browser sign-in, an authenticated Git push and fetch, and an LFS
round-trip against a dedicated test repository for each qualified image.

Deploying the stack incurs AWS charges for the ALB, Fargate task, public IPv4
addresses, storage, and usage of the supporting services. Run
`npm run cdk -- destroy` with the same context to remove the serving
infrastructure. Remove any external DNS record separately. CloudFormation
retains the versioned repository bucket, Cognito pool, and Secrets Manager
state on deletion. Restore or import those retained resources through a
separate recovery procedure before pointing a fresh stack at existing data.
