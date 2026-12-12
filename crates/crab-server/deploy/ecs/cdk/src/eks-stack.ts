import { createHash } from "node:crypto";
import {
  ArnFormat, CfnOutput, Duration, RemovalPolicy, Stack, Tags, type StackProps,
  aws_backup as backup, aws_certificatemanager as acm, aws_ec2 as ec2, aws_eks as eks,
  aws_elasticloadbalancingv2 as elb, aws_iam as iam, aws_route53 as route53,
  aws_route53_targets as targets, aws_s3 as s3,
} from "aws-cdk-lib";
import type { Construct } from "constructs";
import { deploymentUrls, requireLocalArn, eksWorkload as workload, type Deployment } from "./settings";
import { deploymentState } from "./state";
import { attachAlbAlarms } from "./alarms";

export class CrabEksStack extends Stack {
  constructor(scope: Construct, id: string, props: StackProps & { settings: Deployment }) {
    super(scope, id, props);
    const { eks: options, hostname, dns, identity } = props.settings;
    if (!options || identity.provider === "cognito") throw new Error("Supply EKS settings and external identity.");
    requireLocalArn(options.adminPrincipalArn, this.account, "");
    if (dns.certificateArn) requireLocalArn(dns.certificateArn, this.account, this.region);

    const vpc = new ec2.Vpc(this, "Network", {
      maxAzs: 3,
      natGateways: 3,
      subnetConfiguration: [
        { name: "Edge", subnetType: ec2.SubnetType.PUBLIC, cidrMask: 24 },
        { name: "Workload", subnetType: ec2.SubnetType.PRIVATE_WITH_EGRESS, cidrMask: 20 },
      ],
    });
    vpc.addGatewayEndpoint("S3", { service: ec2.GatewayVpcEndpointAwsService.S3 });
    for (const subnet of vpc.privateSubnets) Tags.of(subnet).add("kubernetes.io/role/internal-elb", "1");
    const autoClusterRole = new iam.Role(this, "ClusterRole", {
      assumedBy: new iam.ServicePrincipal("eks.amazonaws.com"),
      managedPolicies: [
        "AmazonEKSClusterPolicy", "AmazonEKSComputePolicy", "AmazonEKSNetworkingPolicy",
        "AmazonEKSLoadBalancingPolicy", "AmazonEKSBlockStoragePolicyV2",
      ].map((name) => iam.ManagedPolicy.fromAwsManagedPolicyName(name)),
    });
    autoClusterRole.assumeRolePolicy?.addStatements(new iam.PolicyStatement({
      principals: [new iam.ServicePrincipal("eks.amazonaws.com")],
      actions: ["sts:TagSession"],
    }));
    const autoNodeRole = new iam.Role(this, "NodeRole", {
      assumedBy: new iam.ServicePrincipal("ec2.amazonaws.com"),
      managedPolicies: ["AmazonEKSWorkerNodeMinimalPolicy", "AmazonEC2ContainerRegistryPullOnly"]
        .map((name) => iam.ManagedPolicy.fromAwsManagedPolicyName(name)),
    });
    const cluster = new eks.CfnCluster(this, "Cluster", {
      version: options.version,
      roleArn: autoClusterRole.roleArn,
      resourcesVpcConfig: {
        subnetIds: vpc.privateSubnets.map((subnet) => subnet.subnetId),
        endpointPrivateAccess: true,
        endpointPublicAccess: true,
        publicAccessCidrs: options.publicApiCidrs,
      },
      accessConfig: { authenticationMode: "API", bootstrapClusterCreatorAdminPermissions: false },
      bootstrapSelfManagedAddons: false,
      computeConfig: { enabled: true, nodePools: ["general-purpose", "system"], nodeRoleArn: autoNodeRole.roleArn },
      kubernetesNetworkConfig: { elasticLoadBalancing: { enabled: true } },
      storageConfig: { blockStorage: { enabled: true } },
      upgradePolicy: { supportType: "STANDARD" },
      logging: { clusterLogging: { enabledTypes: ["api", "audit", "authenticator"].map((type) => ({ type })) } },
    });
    new eks.CfnAccessEntry(this, "Operator", {
      clusterName: cluster.ref,
      principalArn: options.adminPrincipalArn,
      accessPolicies: [{
        policyArn: this.formatArn({ service: "eks", region: "", account: "aws", resource: "cluster-access-policy", resourceName: "AmazonEKSClusterAdminPolicy", arnFormat: ArnFormat.SLASH_RESOURCE_NAME }),
        accessScope: { type: "cluster" },
      }],
    });
    const bucket = new s3.Bucket(this, "Repositories", {
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      enforceSSL: true,
      versioned: true,
      encryption: s3.BucketEncryption.S3_MANAGED,
      objectOwnership: s3.ObjectOwnership.BUCKET_OWNER_ENFORCED,
      removalPolicy: RemovalPolicy.RETAIN,
      lifecycleRules: [{ prefix: `${workload.prefix}/`, abortIncompleteMultipartUploadAfter: Duration.days(1) }],
    });
    bucket.policy?.applyRemovalPolicy(RemovalPolicy.RETAIN);
    if (props.settings.backup) {
      const { planId, roleArn } = props.settings.backup;
      requireLocalArn(roleArn, this.account, "");
      new backup.CfnBackupSelection(this, "RepositoryBackup", {
        backupPlanId: planId,
        backupSelection: {
          selectionName: `crab-repositories-${createHash("sha256").update(this.stackName).digest("hex").slice(0, 12)}`,
          iamRoleArn: roleArn, resources: [bucket.bucketArn],
        },
      });
    }
    const role = new iam.Role(this, "RepositoryAccess", {
      assumedBy: new iam.ServicePrincipal("pods.eks.amazonaws.com", {
        conditions: { StringEquals: {
          "aws:RequestTag/eks-cluster-name": cluster.ref,
          "aws:RequestTag/kubernetes-namespace": workload.namespace,
          "aws:RequestTag/kubernetes-service-account": workload.service,
        } },
      }).withSessionTags(),
    });
    role.addToPolicy(new iam.PolicyStatement({ actions: ["s3:GetBucketLocation"], resources: [bucket.bucketArn] }));
    role.addToPolicy(new iam.PolicyStatement({
      actions: ["s3:ListBucket"], resources: [bucket.bucketArn],
      conditions: { StringLike: { "s3:prefix": [workload.prefix, `${workload.prefix}/*`] } },
    }));
    role.addToPolicy(new iam.PolicyStatement({
      actions: ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:AbortMultipartUpload"],
      resources: [bucket.arnForObjects(`${workload.prefix}/*`)],
    }));
    new eks.CfnPodIdentityAssociation(this, "RepositoryIdentity", {
      clusterName: cluster.ref, namespace: workload.namespace, serviceAccount: workload.service, roleArn: role.roleArn,
    });

    const issuer = identity.provider === "github" ? "https://github.com" : identity.issuer;
    const binding = JSON.stringify(["eks", hostname, identity.provider, issuer, identity.clientId,
      createHash("sha256").update(JSON.stringify(identity.organization)).digest("hex")]);
    const { state, initialize } = deploymentState(this, binding, workload.peerName);

    const edge = new ec2.SecurityGroup(this, "EdgeSecurity", { vpc, allowAllOutbound: false, disableInlineRules: true });
    const nodes = ec2.SecurityGroup.fromSecurityGroupId(this, "Nodes", cluster.attrClusterSecurityGroupId);
    edge.addIngressRule(ec2.Peer.anyIpv4(), ec2.Port.tcp(443));
    edge.addEgressRule(nodes, ec2.Port.tcp(workload.port));
    nodes.addIngressRule(edge, ec2.Port.tcp(workload.port));
    const alb = new elb.ApplicationLoadBalancer(this, "LoadBalancer", {
      vpc, vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      securityGroup: edge, internetFacing: true, preserveHostHeader: true, dropInvalidHeaderFields: true,
      idleTimeout: Duration.minutes(10),
    });
    const zone = dns.hostedZoneId && dns.hostedZoneName
      ? route53.HostedZone.fromHostedZoneAttributes(this, "HostedZone", { hostedZoneId: dns.hostedZoneId, zoneName: dns.hostedZoneName })
      : undefined;
    const certificate = dns.certificateArn
      ? acm.Certificate.fromCertificateArn(this, "Certificate", dns.certificateArn)
      : new acm.Certificate(this, "Certificate", { domainName: hostname, validation: acm.CertificateValidation.fromDns(zone) });
    const listener = alb.addListener("Https", {
      port: 443, protocol: elb.ApplicationProtocol.HTTPS, sslPolicy: elb.SslPolicy.RECOMMENDED_TLS,
      certificates: [certificate], open: false, defaultAction: elb.ListenerAction.fixedResponse(404),
    });
    const group = new elb.ApplicationTargetGroup(this, "CrabTargets", {
      vpc,
      protocol: elb.ApplicationProtocol.HTTP, port: workload.port, targetType: elb.TargetType.IP,
      healthCheck: { path: "/livez" }, deregistrationDelay: Duration.seconds(630),
    });
    Tags.of(group).add("eks:eks-cluster-name", cluster.ref);
    listener.addTargetGroups("Crab", {
      targetGroups: [group], priority: 10, conditions: [elb.ListenerCondition.hostHeaders([hostname])],
    });
    attachAlbAlarms(this, alb, group, props.settings.alarmTopicArn, 3);
    if (zone) {
      new route53.ARecord(this, "Host", {
        zone, recordName: `${hostname}.`, target: route53.RecordTarget.fromAlias(new targets.LoadBalancerTarget(alb)),
      });
    }

    const urls = deploymentUrls(hostname);
    const outputs = {
      ClusterName: cluster.ref, TargetGroupArn: group.targetGroupArn, RepositoryBucket: bucket.bucketName,
      AlbSubnetCidrs: vpc.publicSubnets.map((subnet) => subnet.ipv4CidrBlock).join(","),
      StateSecretArn: state.secretArn, InitializerName: initialize.functionName, Url: urls.origin,
      OAuthCallbackUrl: urls.callback, LoadBalancerDnsName: alb.loadBalancerDnsName,
    };
    for (const [name, value] of Object.entries(outputs)) new CfnOutput(this, name, { value });
    if (identity.provider === "oidc") {
      new CfnOutput(this, "OidcBackchannelLogoutUrl", { value: urls.backchannelLogout });
      if (identity.scimToken) new CfnOutput(this, "ScimBaseUrl", { value: urls.scim });
    }
  }
}
