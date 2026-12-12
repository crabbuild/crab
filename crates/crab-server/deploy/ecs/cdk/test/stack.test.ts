import assert from "node:assert/strict";
import { createPrivateKey, X509Certificate } from "node:crypto";
import test from "node:test";
import { App, Stack } from "aws-cdk-lib";
import { Match, Template } from "aws-cdk-lib/assertions";
import { generatePeerIdentity } from "../src/initialize";
import { crabLoginBranding } from "../src/login-branding";
import { parseDeployment } from "../src/settings";
import { CrabServerStack } from "../src/stack";

const digest = `sha256:${"a".repeat(64)}`;
const env = { account: "123456789012", region: "us-west-2" };
const hostname = "git.fixture-dev.net";

test("synthesizes HTTPS, scoped storage, and Cognito for a serial Fargate service", () => {
  const template = Template.fromStack(new CrabServerStack(new App(), "Example", {
    env,
    settings: {
      stackName: "CrabTest",
      hostname,
      taskNetwork: "public",
      dns: { hostedZoneId: "Z0123456789TEST", hostedZoneName: "fixture-dev.net" },
      image: `ghcr.io/crabbuild/crab-server@${digest}`,
      identity: { provider: "cognito" },
    },
  }));
  template.hasResourceProperties("AWS::ECS::Service", {
    DesiredCount: 1,
    DeploymentConfiguration: { MinimumHealthyPercent: 0, MaximumPercent: 100 },
  });
  template.hasResourceProperties("AWS::ECS::TaskDefinition", {
    Cpu: "1024",
    Memory: "3072",
    EphemeralStorage: { SizeInGiB: 50 },
    ContainerDefinitions: [Match.objectLike({
      Image: `ghcr.io/crabbuild/crab-server@${digest}`,
      PortMappings: [Match.objectLike({ ContainerPort: 8080 })],
      StopTimeout: 120,
    })],
  });
  template.hasResourceProperties("AWS::ElasticLoadBalancingV2::Listener", {
    Port: 443,
    Protocol: "HTTPS",
    DefaultActions: [{ Type: "fixed-response", FixedResponseConfig: { StatusCode: "404" } }],
  });
  template.hasResourceProperties("AWS::ElasticLoadBalancingV2::ListenerRule", {
    Conditions: [{ Field: "host-header", HostHeaderConfig: { Values: [hostname] } }],
  });
  template.hasResourceProperties("AWS::ElasticLoadBalancingV2::TargetGroup", {
    TargetType: "ip",
    HealthCheckPath: "/livez",
  });
  template.hasResourceProperties("AWS::EC2::SecurityGroupIngress", {
    FromPort: 8080,
    ToPort: 8080,
    CidrIp: Match.absent(),
    SourceSecurityGroupId: Match.anyValue(),
  });
  template.hasResource("AWS::S3::Bucket", {
    DeletionPolicy: "Retain",
    Properties: {
      VersioningConfiguration: { Status: "Enabled" },
      PublicAccessBlockConfiguration: {
        BlockPublicAcls: true,
        BlockPublicPolicy: true,
        IgnorePublicAcls: true,
        RestrictPublicBuckets: true,
      },
      LifecycleConfiguration: { Rules: [
        Match.objectLike({ Prefix: "repositories/", ExpirationInDays: Match.absent() }),
      ] },
    },
  });
  template.hasResource("AWS::S3::BucketPolicy", { DeletionPolicy: "Retain" });
  template.hasResource("AWS::SecretsManager::Secret", { DeletionPolicy: "Retain" });
  template.hasResource("AWS::Cognito::UserPool", {
    DeletionPolicy: "Retain",
    Properties: {
      UserPoolTier: "ESSENTIALS",
      AdminCreateUserConfig: { AllowAdminCreateUserOnly: true },
      EmailConfiguration: Match.absent(),
      LambdaConfig: Match.absent(),
    },
  });
  template.hasResourceProperties("AWS::Cognito::UserPoolDomain", { ManagedLoginVersion: 2 });
  const [client] = Object.keys(template.findResources("AWS::Cognito::UserPoolClient"));
  template.hasResourceProperties("AWS::Cognito::ManagedLoginBranding", {
    ClientId: { Ref: client },
    Assets: [
      Match.objectLike({ Category: "PAGE_BACKGROUND", Extension: "SVG", Bytes: Match.stringLikeRegexp("^PHN2Z") }),
      Match.objectLike({ Category: "FORM_LOGO", Extension: "SVG", Bytes: Match.stringLikeRegexp("^PHN2Z") }),
    ],
    Settings: {
      componentClasses: { idpButtons: { icons: { enabled: true } } },
      components: { form: { logo: { enabled: true } }, pageBackground: { image: { enabled: true } } },
      categories: {
        auth: {
          authMethodOrder: [[
            { type: "FEDERATED", display: "BUTTON" },
            { type: "USERNAME_PASSWORD", display: "INPUT" },
          ]],
          federation: { interfaceStyle: "BUTTON_LIST" },
        },
      },
    },
  });
  template.hasResourceProperties("AWS::Cognito::UserPoolClient", {
    AllowedOAuthFlows: ["code"],
    CallbackURLs: [`https://${hostname}/auth/callback`],
    GenerateSecret: false,
  });
  template.resourceCountIs("AWS::Route53::RecordSet", 1);
});

test("the brokered GitHub button keeps its Cognito icon binding", () => {
  const stack = new Stack(new App(), "SocialLogin");
  const githubIcon = { resourceId: "fixture-icon", custom: { GitHub: { icon: "fixture-icon" } } };
  crabLoginBranding(stack, "us-west-2_fixture", "fixtureclient", githubIcon);
  Template.fromStack(stack).hasResourceProperties("AWS::Cognito::ManagedLoginBranding", {
    Assets: Match.arrayWith([Match.objectLike({
      Category: "IDP_BUTTON_ICON",
      Extension: "SVG",
      ResourceId: githubIcon.resourceId,
      Bytes: Match.stringLikeRegexp("^PHN2Z"),
    })]),
    Settings: {
      componentClasses: { idpButtons: { icons: { enabled: true } } },
      components: { idpButton: { custom: githubIcon.custom } },
    },
  });
});

test("supports external DNS with a regional certificate and a digest-pinned ECR image", () => {
  const template = Template.fromStack(new CrabServerStack(new App(), "ExternalDns", {
    env,
    settings: {
      stackName: "CrabTest",
      hostname,
      taskNetwork: "public",
      dns: { certificateArn: "arn:aws:acm:us-west-2:123456789012:certificate/8d91594d-1a02-4643-934d-b717e26759f3" },
      image: `123456789012.dkr.ecr.us-west-2.amazonaws.com/crab-server@${digest}`,
      identity: { provider: "cognito", selfSignUpEnabled: true },
    },
  }));
  template.hasResourceProperties("AWS::Cognito::UserPool", {
    AdminCreateUserConfig: { AllowAdminCreateUserOnly: false },
  });
  template.resourceCountIs("AWS::Route53::RecordSet", 0);
  template.resourceCountIs("AWS::CertificateManager::Certificate", 0);
  const [task] = Object.values(template.findResources("AWS::ECS::TaskDefinition"));
  assert.match(JSON.stringify(task.Properties.ContainerDefinitions[0].Image), new RegExp(`@${digest}`));
});

test("generates an Ed25519 peer key and a CA-signed localhost certificate", async () => {
  const peer = await generatePeerIdentity();
  const ca = new X509Certificate(peer.peerCa);
  const cert = new X509Certificate(peer.peerCertificate);
  assert.equal(ca.ca, true);
  assert.equal(cert.ca, false);
  assert.equal(cert.publicKey.asymmetricKeyType, "ed25519");
  assert.equal(cert.checkHost("localhost"), "localhost");
  assert.equal(cert.verify(ca.publicKey), true);
  assert.equal(cert.checkPrivateKey(createPrivateKey(peer.peerPrivateKey)), true);
  assert.deepEqual(cert.keyUsage?.sort(), ["1.3.6.1.5.5.7.3.1", "1.3.6.1.5.5.7.3.2"]);
});

const fixture = {
  stackName: "CrabTest",
  hostname,
  taskNetwork: "private" as const,
  dns: { hostedZoneId: "Z0123456789TEST", hostedZoneName: "fixture-dev.net" },
  image: `ghcr.io/crabbuild/crab-server@${digest}`,
};
const organization = {
  id: "0a7eac9b-b0ed-460e-b019-4e1cbc72eea7",
  handle: "team",
  name: "Team",
  ownerSubject: "12345",
};
const secretPrefix = "arn:aws:secretsmanager:us-west-2:123456789012:secret:";
const clientSecret = { arn: `${secretPrefix}crab-identity-a1b2c3` };

test("SES routes Cognito mail through the selected identity and scopes its message trigger to the pool", () => {
  const fromEmail = "no-reply@fixture-dev.net";
  for (const verifiedDomain of ["fixture-dev.net", undefined]) {
    const settings = parseDeployment({ ...fixture, identity: { provider: "cognito", ses: { fromEmail, verifiedDomain } } });
    const template = Template.fromStack(new CrabServerStack(new App(), "Mail", { env, settings }));
    const [pool] = Object.keys(template.findResources("AWS::Cognito::UserPool"));
    template.hasResourceProperties("AWS::Cognito::UserPool", {
      AdminCreateUserConfig: { AllowAdminCreateUserOnly: true },
      AutoVerifiedAttributes: ["email"],
      AccountRecoverySetting: { RecoveryMechanisms: [{ Name: "verified_email", Priority: 1 }] },
      EmailConfiguration: {
        EmailSendingAccount: "DEVELOPER",
        From: `Crab <${fromEmail}>`,
        SourceArn: { "Fn::Join": ["", [
          "arn:", { Ref: "AWS::Partition" }, `:ses:${env.region}:${env.account}:identity/${verifiedDomain ?? fromEmail}`,
        ]] },
      },
    });
    const trigger = template.toJSON().Resources[pool].Properties.LambdaConfig.CustomMessage;
    template.hasResourceProperties("AWS::Lambda::Permission", {
      Principal: "cognito-idp.amazonaws.com",
      Action: "lambda:InvokeFunction",
      SourceArn: { "Fn::GetAtt": [pool, "Arn"] },
      FunctionName: trigger,
    });
  }
});

test("GitHub uses the requested origin, secret reference, and first-owner subject", () => {
  const template = Template.fromStack(new CrabServerStack(new App(), "GitHub", {
    env,
    settings: { ...fixture, identity: { provider: "github", clientId: "github-app", clientSecret, organization } },
  }));
  template.resourceCountIs("AWS::Cognito::UserPool", 0);
  template.resourceCountIs("AWS::Cognito::ManagedLoginBranding", 0);
  template.hasOutput("OAuthCallbackUrl", { Value: `https://${hostname}/auth/callback` });
  template.hasParameter("OAuthCredentialVersion", { Type: "String" });
  template.hasResourceProperties("AWS::ECS::TaskDefinition", {
    ContainerDefinitions: [Match.objectLike({
      Secrets: Match.arrayWith([{
        Name: "CRAB_IDENTITY_CLIENT_SECRET",
        ValueFrom: { "Fn::Join": ["", [`${clientSecret.arn}:::`, { Ref: "OAuthCredentialVersion" }]] },
      }]),
      Environment: Match.arrayWith([{ Name: "CRAB_ORGANIZATION_INPUT", Value: JSON.stringify({
        owner: { issuer: "https://github.com", subject: organization.ownerSubject },
        handle: organization.handle,
        name: organization.name,
      }) }]),
    })],
  });
  const [task] = Object.values(template.findResources("AWS::ECS::TaskDefinition"));
  assert.match(JSON.stringify(task.Properties.ContainerDefinitions[0].Environment), /provider = \\"github\\"/);
  template.hasResourceProperties("AWS::ECS::Service", {
    NetworkConfiguration: { AwsvpcConfiguration: { AssignPublicIp: "DISABLED" } },
  });
});

test("enterprise inputs wire SCIM, a backup selection, and alarm routing", () => {
  const tokenArn = `${secretPrefix}crab-scim-f6e5d4`;
  const topic = "arn:aws:sns:us-west-2:123456789012:operations";
  const backup = {
    planId: "68b85fbe-85d8-46b6-b293-e02a40fbf7a2",
    roleArn: "arn:aws:iam::123456789012:role/CrabBackup",
  };
  const template = Template.fromStack(new CrabServerStack(new App(), "Enterprise", {
    env,
    settings: {
      ...fixture, backup, alarmTopicArn: topic,
      identity: {
        provider: "oidc", issuer: "https://login.fixture-dev.net/tenant", clientId: "enterprise",
        organization, scimToken: { arn: tokenArn },
      },
    },
  }));
  template.hasOutput("OidcBackchannelLogoutUrl", { Value: `https://${hostname}/auth/backchannel-logout` });
  template.hasOutput("ScimBaseUrl", { Value: `https://${hostname}/scim/v2` });
  template.hasParameter("ScimCredentialVersion", { Type: "String" });
  template.hasResourceProperties("AWS::ECS::TaskDefinition", {
    ContainerDefinitions: [Match.objectLike({
      Secrets: Match.arrayWith([{
        Name: "CRAB_SCIM_TOKEN",
        ValueFrom: { "Fn::Join": ["", [`${tokenArn}:::`, { Ref: "ScimCredentialVersion" }]] },
      }]),
    })],
  });
  template.hasResourceProperties("AWS::CloudWatch::Alarm", {
    AlarmActions: [topic],
    EvaluationPeriods: 3,
    DatapointsToAlarm: 2,
    Metrics: Match.arrayWith([
      Match.objectLike({ Expression: "FILL(errors, 0)" }),
      Match.objectLike({ MetricStat: Match.objectLike({ Period: 60, Stat: "Sum" }) }),
    ]),
  });
  template.hasResourceProperties("AWS::Backup::BackupSelection", {
    BackupPlanId: backup.planId,
    BackupSelection: Match.objectLike({ IamRoleArn: backup.roleArn }),
  });
});
