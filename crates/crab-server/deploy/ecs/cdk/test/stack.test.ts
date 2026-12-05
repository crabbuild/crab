import assert from "node:assert/strict";
import { createPrivateKey, X509Certificate } from "node:crypto";
import test from "node:test";
import { App } from "aws-cdk-lib";
import { Match, Template } from "aws-cdk-lib/assertions";
import { generatePeerIdentity } from "../src/initialize";
import { CrabServerStack } from "../src/stack";

const digest = `sha256:${"a".repeat(64)}`;
const env = { account: "123456789012", region: "us-west-2" };
const hostname = "crab.example.com";

test("synthesizes HTTPS, scoped storage, and Cognito for a serial Fargate service", () => {
  const template = Template.fromStack(new CrabServerStack(new App(), "Example", {
    env,
    hostname,
    hostedZoneId: "Z0123456789EXAMPLE",
    hostedZoneName: "example.com",
    image: `ghcr.io/crabbuild/crab-server@${digest}`,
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
    Properties: { AdminCreateUserConfig: { AllowAdminCreateUserOnly: true } },
  });
  template.hasResourceProperties("AWS::Cognito::UserPoolClient", {
    AllowedOAuthFlows: ["code"],
    CallbackURLs: [`https://${hostname}/auth/callback`],
    GenerateSecret: false,
  });
  template.resourceCountIs("AWS::Route53::RecordSet", 1);
});

test("supports external DNS with a regional certificate and a digest-pinned ECR image", () => {
  const template = Template.fromStack(new CrabServerStack(new App(), "ExternalDns", {
    env,
    hostname,
    certificateArn: "arn:aws:acm:us-west-2:123456789012:certificate/8d91594d-1a02-4643-934d-b717e26759f3",
    image: `123456789012.dkr.ecr.us-west-2.amazonaws.com/crab-server@${digest}`,
  }));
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
