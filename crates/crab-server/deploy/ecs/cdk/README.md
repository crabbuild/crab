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
- **Managed Cognito for ECS**. CDK registers the client, callback, and a user
  pool that defaults to invitation-only. Set `CRAB_FIRST_USER_EMAIL` privately
  for the first deploy. The **Forgot your password?** flow sets the first
  user's password by email. Grant them access through Crab after sign-in.
  To allow anyone to register with email verification, set
  `identity.selfSignUpEnabled` to `true` on the `cognito` profile. Review
  [managed login costs and rollout](#cognito-managed-login) before deploying.
  For branded verification and password reset emails, configure
  [optional SES delivery](#optional-ses-delivery).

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
budget. The deploy command prepares the fresh root and first owner, runs
`team-preflight` on the ready replicas, runs the Helm storage probe, then
registers the service with the HTTPS ALB and waits for three ready replicas
to become healthy targets.

The command can be rerun with the same settings after an interrupted deployment.
Use the [coordinated upgrade and restore runbook](../../operations.md#replace-a-version-or-restore-a-deployment)
to change the server image on an existing EKS deployment. For a canonical
hostname migration, stage DNS, TLS, and the new identity callbacks before
draining the replicas. Preserve the existing state key, issuer, app client,
and repository root through the cutover. A changed `hostname` alone fails the
deployment's state binding check. To perform planned node maintenance, drain
one node at a time and verify a replacement and Git reads before moving to
the next node.

## Cognito managed login

The ECS Cognito profile uses Essentials and managed login version 2. Moving
from Lite to Essentials can change the cost per monthly active user. Check
[feature plans](https://docs.aws.amazon.com/cognito/latest/developerguide/cognito-sign-in-feature-plans.html)
and [Cognito pricing](https://aws.amazon.com/cognito/pricing/) before updating.
The domain's login version applies to every app client using that domain.
Each app client needs its own [branding style](https://docs.aws.amazon.com/cognito/latest/developerguide/cognito-user-pools-managed-login.html).

Crab shows a direct sign-up link when the provider advertises the OIDC
`create` prompt. Otherwise, select **Continue to sign in** and use the
registration link on Cognito's page if enrollment is open. Cognito hosts
the email, password, verification, recovery, and configured provider
controls. The same lightweight Git graph SVG and Crab logo appear on both
sides of the redirect. The light Cognito form places configured provider
buttons above the email fields. The ECS profile starts with email alone.
Branding does not enable a provider or change the pool's enrollment policy.

For external OIDC deployments, including EKS, manage branding in the
identity stack. Keep the existing issuer and client. For a client without
a style, use the shared helper from this CDK app with an Essentials or
Plus pool and a version 2 domain. For example, with L1 constructs:

```ts
import { crabLoginBranding } from "./src/login-branding";

const branding = crabLoginBranding(stack, userPool.ref, appClient.ref);
domain.managedLoginVersion = 2;
domain.addDependency(branding);
```

If the client already has a style, update it through its owner. Review
all clients before switching a shared domain. Test email sign-in, password
recovery, the intended registration policy, and return to a deep link
in a private browser window before directing users to the new pages.

### Optional SES delivery

Leave `identity.ses` out for evaluation. Cognito keeps its default sender
and templates, and CDK creates no email resources. For a **new sender
domain**, replace the example values in this `identity` object:

```json
{
  "provider": "cognito",
  "ses": {
    "fromEmail": "no-reply@mail.example.com",
    "hostedZoneId": "Z0123456789EXAMPLE"
  }
}
```

Choose the public Route 53 zone that serves DKIM for the sender in the
deployment account. It can differ from the app's zone. A zone delegated
only for `console.example.com` cannot publish records for `example.com`.
If the parent uses another DNS provider, delegate a mail subdomain to a
public Route 53 zone and use that subdomain in `fromEmail`, or use an
existing SES identity.

| SES identity in the deployment region | Fields under `identity.ses` |
| --- | --- |
| New domain managed by CDK | `fromEmail` and `hostedZoneId`. CDK derives the domain from the address. |
| Existing verified domain | `fromEmail` and `verifiedDomain` equal to the address's lowercase domain. The owner retains DNS management. |
| Existing verified mailbox | `fromEmail` alone. |

The sender name is **Crab**. SES delivery leaves registration policy
unchanged. Enable `identity.selfSignUpEnabled` separately for public signup.

1. Grant the deployment principal `ses:GetEmailIdentity` and `ses:GetAccount`.
   Managed domains also need `route53:GetHostedZone` and a CloudFormation
   execution role that can manage the SES identity and Route 53 records.
   Run `npm run deploy -- --config "$CRAB_CONFIG" --region "$AWS_REGION" --preflight-only`
   to check public delegation or an existing sender without creating resources.
   Request [SES production access](https://docs.aws.amazon.com/ses/latest/dg/request-production-access.html)
   before onboarding users. In the sandbox, verify test recipients too.
2. Run the same command without `--preflight-only`. For managed domains,
   use this wrapper so verification finishes before the server deploys.
   It deploys a separate `<stack>-Mail-<hash>` stack with the regional SES
   identity and all three Easy DKIM CNAMEs, then waits up to 20 minutes
   for verification and signing. If still pending, check DNS and rerun
   the command. The mail stack stays in place and the app remains untouched.
   [SES verification](https://docs.aws.amazon.com/ses/latest/dg/creating-identities.html)
   can take up to 72 hours.
3. After deployment, request **Forgot password?** for a test account and
   complete the reset. In a pool with registration enabled, sign up with a
   fresh address, resend the code, and complete verification. Check the
   From address and both subjects, **Verify your email for Crab** and
   **Reset your Crab password**.

A [custom message trigger](https://docs.aws.amazon.com/cognito/latest/developerguide/user-pool-lambda-custom-message.html)
formats the HTML. Cognito inserts the code, sends through SES, and validates
the response. Invitations and MFA keep their Cognito templates. SES and
Lambda usage can incur charges.

To restore default mail, remove `identity.ses` and redeploy. Do this before
deleting a stack if you plan to reuse its retained user pool, since the
stack owns the trigger function. Switching sender domains creates a new
mail stack. Keep the previous stack until the cutover succeeds, then
delete it through CloudFormation after checking for other consumers.

For external OIDC pools including EKS,
configure the owning identity stack instead. The `crabEmail` helper in
`src/cognito-email.ts` returns `email` and `lambdaTriggers.customMessage`
for a CDK `UserPool`. Preserve other triggers when merging those properties.

## Email and social sign-in on EKS

Keep Crab configured with `identity.provider: "oidc"` and the same Cognito
user pool issuer and app client. Cognito issues the tokens Crab uses for
repository access. Add the sign-in methods to the identity deployment so
Git, provisioning, and existing memberships continue to use the same
Cognito subjects.

Configure the Cognito app client to allow the OAuth authorization code flow
with `openid`, `email`, and `profile`. Use `https://<crab-host>/auth/callback`
as the Crab callback. Google and the GitHub broker each redirect back to
`https://<cognito-managed-login-host>/oauth2/idpresponse`. Keep the current
app client ID when adding providers.

Cognito supports Google directly. For GitHub, use an OIDC broker with a
GitHub OAuth connection. Configure that broker's dedicated application to
allow GitHub, request verified email when available, and use a stable
provider subject. GitHub's OAuth user login cannot be configured as a
Cognito OIDC issuer. See [Cognito social identity
providers](https://docs.aws.amazon.com/cognito/latest/developerguide/cognito-user-pools-social-idp.html)
and [Authenticating with GitHub through Auth0](https://auth0.com/docs/authenticate/identity-providers/social-identity-providers/github).

For a user pool and app client already managed by CDK, add the providers
to the identity stack. This example uses the existing L1 app client
construct. Store both upstream client secrets in Secrets Manager and
resolve them only during deployment.

```ts
import { SecretValue, aws_cognito as cognito } from "aws-cdk-lib";

const google = new cognito.CfnUserPoolIdentityProvider(stack, "GoogleLogin", {
  userPoolId,
  providerName: "Google",
  providerType: "Google",
  providerDetails: {
    client_id: googleClientId,
    client_secret: SecretValue.secretsManager(googleSecretArn).unsafeUnwrap(),
    authorize_scopes: "openid email profile",
  },
  attributeMapping: { email: "email" },
});

const github = new cognito.CfnUserPoolIdentityProvider(stack, "GitHubLogin", {
  userPoolId,
  providerName: "GitHub",
  providerType: "OIDC",
  providerDetails: {
    oidc_issuer: githubBrokerIssuer,
    client_id: githubBrokerClientId,
    client_secret: SecretValue.secretsManager(githubBrokerSecretArn).unsafeUnwrap(),
    authorize_scopes: "openid email profile",
    attributes_request_method: "GET",
  },
  attributeMapping: { email: "email" },
});

appClient.supportedIdentityProviders = [
  ...new Set(["COGNITO", ...(appClient.supportedIdentityProviders ?? []), google.ref, github.ref]),
];
```

### Provider icons

The style enables provider icons. Use Cognito's native Google provider for
the Google mark. GitHub comes through a custom OIDC provider, so assign
[the GitHub mark](src/github.svg) to its light-mode button in the
[branding editor](https://docs.aws.amazon.com/cognito/latest/developerguide/managed-login-brandingeditor.html).
The mark is the same Primer Octicon used by Crab's direct GitHub sign-in.

To retain that binding in CDK, read the client's
[branding export](https://docs.aws.amazon.com/cli/latest/reference/cognito-idp/describe-managed-login-branding-by-client.html).
Pass the GitHub `IDP_BUTTON_ICON` asset's `ResourceId` and the exported
`Settings.components.idpButton.custom` together to the existing style
definition.

```ts
const branding = crabLoginBranding(stack, userPool.ref, appClient.ref, {
  resourceId: githubIconResourceId,
  custom: exportedButtonSettings,
});
```

Check both buttons in managed login and account creation. Keep the
provider names visible alongside the icons.

### Client configuration

For an externally managed app client, deploy the provider resources
against the existing pool ID and add their names to the existing
client's supported provider list through its owning deployment. Preserve
its other allowed providers, callbacks, token validity, and security
settings. [Cognito app client
reference](https://docs.aws.amazon.com/AWSCloudFormation/latest/TemplateReference/aws-resource-cognito-userpoolclient.html).

For a new email-first pool, configure `signInAliases: { email: true }`,
`autoVerify: { email: true }`, and `selfSignUpEnabled: true`. Cognito's
managed login can then provide email sign-in, password reset, and verified
account creation. Sign-in aliases for an existing pool are fixed at
creation. For an existing username-only pool, preserve the issuer and offer
email-first registration through a broker identity provider, or plan a
separate pool and subject migration. [Cognito sign-in
attributes](https://docs.aws.amazon.com/cognito/latest/developerguide/user-pool-settings-attributes.html).

Link a user's new federated identity to their current Cognito profile
before their first social sign-in when they need to keep existing access.
Use a verified provider identity and its stable subject for the link.
A matching email address alone is insufficient to authorize account
linking. Qualify email registration and verification, both social flows,
password recovery, and sign-in by an existing repository owner. Check that
a newly registered account has no access to another user's private
repositories. [Cognito account
linking](https://docs.aws.amazon.com/cognito/latest/developerguide/cognito-user-pools-identity-federation-consolidate-users.html).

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
integration, then runs CDK deploy. Use `--preflight-only` to
run the checks without creating AWS resources. For private ECR, grant the
deployment principal `ecr:BatchGetImage` on the image repository. A pipeline can pass
`--require-approval never` after reviewing the stack changes. External DNS
operators add the DNS record after receiving the load balancer output.
Deployments to independent stacks can run from the same checkout.

Open the stack's `Url`. Test browser sign-in, a private repository push and
fetch, and an LFS round trip. For OIDC and SCIM, verify offboarding with both
an existing browser session and Git credential. For OAuth client secret or SCIM
token rotation, make the new value `AWSCURRENT` in Secrets Manager and rerun
`npm run deploy` with the same config. ECS pins the version in the task
definition and EKS rolls the Helm workload when a provider secret version changes.
Allow for the profile's coordinated restart. Verify fresh sign-in or provisioning
before retiring the previous provider credential. Keep the auth state key stable
across replacements. Follow the preparation and backup procedures for image
updates that change persistent formats.

For ECS, the task role accesses the repository prefix through an S3 gateway
endpoint. The execution role retrieves configured secrets. Management and peer
TLS stay on task loopback. Use the `ClusterName` and `ServiceName` outputs for
ECS Exec. For EKS, credentials come from Pod Identity, and management traffic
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
