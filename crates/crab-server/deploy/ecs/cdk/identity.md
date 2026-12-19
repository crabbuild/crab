# Configure sign-in for the CDK deployment

[Back to cdk](README.md)

Run these commands from `crates/crab-server/deploy/ecs/cdk/`.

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
GitHub or the company provider.

A broker can register GitHub and company login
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
controls.

The same lightweight Git graph SVG and Crab logo appear on both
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
creation.

For an existing username-only pool, preserve the issuer and offer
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
repositories.
[Cognito account
linking](https://docs.aws.amazon.com/cognito/latest/developerguide/cognito-user-pools-identity-federation-consolidate-users.html).
