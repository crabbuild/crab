import assert from "node:assert/strict";
import test from "node:test";
import { App } from "aws-cdk-lib";
import { Match, Template } from "aws-cdk-lib/assertions";
import { CrabEksStack } from "../src/eks-stack";
import { helmValues, targetGroupBinding } from "../src/eks-workload";
import { parseDeployment, type Deployment } from "../src/settings";

const account = "123456789012";
const region = "us-west-2";
const hostname = "git.fixture-dev.net";
const inputs = {
  stackName: "CrabEksTest",
  hostname,
  image: `ghcr.io/crabbuild/crab-server@sha256:${"b".repeat(64)}`,
  dns: { hostedZoneId: "Z0123456789TEST", hostedZoneName: "fixture-dev.net" },
  eks: {
    version: "1.35",
    adminPrincipalArn: `arn:aws:iam::${account}:role/platform`,
    publicApiCidrs: ["192.0.2.5/32"],
  },
  identity: {
    provider: "github" as const,
    clientId: "github-oauth",
    clientSecret: { arn: `arn:aws:secretsmanager:${region}:${account}:secret:github-A1B2C3` },
    organization: {
      id: "3be1e639-8181-4272-a8a1-cdbd3808293b", handle: "team", name: "Team", ownerSubject: "12345",
    },
  },
};

test("EKS provisions private multi-AZ capacity, a scoped storage identity, and HTTPS routing", () => {
  const template = Template.fromStack(new CrabEksStack(new App(), "Eks", {
    env: { account, region }, settings: parseDeployment(inputs),
  }));
  template.resourceCountIs("AWS::EC2::NatGateway", 3);
  template.hasResourceProperties("AWS::EKS::Cluster", {
    ComputeConfig: { Enabled: true, NodePools: ["general-purpose", "system"] },
    AccessConfig: { AuthenticationMode: "API", BootstrapClusterCreatorAdminPermissions: false },
    ResourcesVpcConfig: {
      EndpointPrivateAccess: true, EndpointPublicAccess: true, PublicAccessCidrs: inputs.eks.publicApiCidrs,
      SubnetIds: [Match.anyValue(), Match.anyValue(), Match.anyValue()],
    },
  });
  template.hasResourceProperties("AWS::EKS::AccessEntry", { PrincipalArn: inputs.eks.adminPrincipalArn });
  template.hasResourceProperties("AWS::EKS::PodIdentityAssociation", { Namespace: "crab", ServiceAccount: "crab-server" });
  template.hasResourceProperties("AWS::IAM::Policy", {
    PolicyDocument: { Statement: Match.arrayWith([
      Match.objectLike({ Action: "s3:ListBucket", Condition: { StringLike: { "s3:prefix": ["repositories", "repositories/*"] } } }),
    ]) },
  });
  template.hasResourceProperties("AWS::ElasticLoadBalancingV2::TargetGroup", {
    TargetType: "ip", HealthCheckPath: "/livez",
    Tags: Match.arrayWith([Match.objectLike({ Key: "eks:eks-cluster-name" })]),
  });
  template.hasOutput("OAuthCallbackUrl", { Value: `https://${hostname}/auth/callback` });
  template.resourceCountIs("AWS::ECS::Service", 0);
});

test("the admission check rejects an unrestricted EKS API and ECS-only settings", () => {
  assert.throws(() => parseDeployment({ ...inputs, eks: { ...inputs.eks, publicApiCidrs: ["0.0.0.0/0"] } }), /restricted IPv4/);
  assert.throws(() => parseDeployment({ ...inputs, taskNetwork: "private" }), /only to ECS/);
  assert.throws(() => parseDeployment({ ...inputs, identity: { provider: "cognito" } }), /external OIDC/);
});

test("the workload and load balancer use the same Kubernetes service", () => {
  const settings: Deployment & { identity: typeof inputs.identity } = { ...parseDeployment(inputs), identity: inputs.identity };
  const values = helmValues(settings, region, {
    ClusterName: "CrabEksTest", RepositoryBucket: "crab-storage", TargetGroupArn: "test-target",
    AlbSubnetCidrs: "10.0.0.0/24,10.0.1.0/24,10.0.2.0/24", StateSecretArn: "test-state", InitializerName: "test-init",
  });
  const binding = targetGroupBinding("test-target");
  assert.equal(values.fullnameOverride, binding.spec.serviceRef.name);
  assert.equal(values.config.storageUrl, "s3://crab-storage/repositories");
  assert.equal(values.config.auth.issuer, "https://github.com");
  assert.equal(values.config.auth.publicUrl, `https://${hostname}`);
  assert.equal(values.topologySpreadConstraints[0].minDomains, 3);
  assert.equal(values.networkPolicy.publicIngressFrom.length, 3);
  assert.equal(binding.apiVersion, "eks.amazonaws.com/v1");
});

test("provider secret rotation changes the rollout token for the same secret ARN", () => {
  const settings = { ...parseDeployment(inputs), identity: inputs.identity };
  const outputs = {
    ClusterName: "CrabEksTest", RepositoryBucket: "crab-storage", TargetGroupArn: "test-target",
    AlbSubnetCidrs: "10.0.0.0/24,10.0.1.0/24,10.0.2.0/24", StateSecretArn: "test-state", InitializerName: "test-init",
  };
  const version = (id: string) => helmValues(settings, region, outputs, [[inputs.identity.clientSecret.arn, id]]).rolloutToken;
  assert.match(version("original") ?? "", /^[a-f0-9]{64}$/);
  assert.equal(version("original"), version("original"));
  assert.notEqual(version("original"), version("rotated"));
});
