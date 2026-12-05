import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  CfnOutput,
  CfnParameter,
  CustomResource,
  Duration,
  Names,
  RemovalPolicy,
  Stack,
  type StackProps,
  aws_backup as backup,
  aws_certificatemanager as acm,
  aws_cloudwatch as cloudwatch,
  aws_cloudwatch_actions as cwActions,
  aws_cognito as cognito,
  aws_ec2 as ec2,
  aws_ecr as ecr,
  aws_ecs as ecs,
  aws_elasticloadbalancingv2 as elb,
  aws_iam as iam,
  aws_kms as kms,
  aws_lambda as lambda,
  aws_lambda_nodejs as nodejs,
  aws_logs as logs,
  aws_route53 as route53,
  aws_route53_targets as targets,
  aws_s3 as s3,
  aws_secretsmanager as secretsmanager,
  aws_sns as sns,
  custom_resources as custom,
} from "aws-cdk-lib";
import { Construct } from "constructs";
import { deploymentUrls, requireLocalArn, type Deployment } from "./settings";

interface CrabServerStackProps extends StackProps {
  settings: Deployment;
}

const repositoryPrefix = "repositories";
const proxyPort = 8080;
const scratch = "/var/lib/crab/server";

export class CrabServerStack extends Stack {
  constructor(scope: Construct, id: string, props: CrabServerStackProps) {
    super(scope, id, props);

    const { hostname, image, dns, identity, alarmTopicArn, taskNetwork } = props.settings;
    const { hostedZoneId, hostedZoneName, certificateArn } = dns;
    const zone = hostedZoneId && hostedZoneName
      ? route53.HostedZone.fromHostedZoneAttributes(this, "HostedZone", { hostedZoneId, zoneName: hostedZoneName })
      : undefined;
    if (certificateArn) requireLocalArn(certificateArn, this.account, this.region);
    if (alarmTopicArn) requireLocalArn(alarmTopicArn, this.account, this.region);

    const urls = deploymentUrls(hostname);
    const firstUserEmail = identity.provider === "cognito" ? new CfnParameter(this, "FirstUserEmail", {
      type: "String",
      noEcho: true,
      allowedPattern: "[^\\s@]+@[^\\s@]+\\.[^\\s@]+",
      description: "Email address of the first Crab user. This address receives password recovery mail when requested.",
    }) : undefined;
    const bucket = new s3.Bucket(this, "Repositories", {
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      enforceSSL: true,
      versioned: true,
      encryption: s3.BucketEncryption.S3_MANAGED,
      objectOwnership: s3.ObjectOwnership.BUCKET_OWNER_ENFORCED,
      removalPolicy: RemovalPolicy.RETAIN,
      lifecycleRules: [{
        prefix: `${repositoryPrefix}/`,
        abortIncompleteMultipartUploadAfter: Duration.days(1),
        noncurrentVersionExpiration: Duration.days(90),
      }],
    });
    bucket.policy?.applyRemovalPolicy(RemovalPolicy.RETAIN);
    if (props.settings.backup) {
      const { planId, roleArn } = props.settings.backup;
      requireLocalArn(roleArn, this.account, "");
      new backup.CfnBackupSelection(this, "RepositoryBackup", {
        backupPlanId: planId,
        backupSelection: {
          selectionName: `crab-repositories-${createHash("sha256").update(this.stackName).digest("hex").slice(0, 12)}`,
          iamRoleArn: roleArn,
          resources: [bucket.bucketArn],
        },
      });
    }
    const managed = identity.provider === "cognito" ? this.addManagedIdentity(urls) : undefined;
    const issuer = identity.provider === "github" ? "https://github.com"
      : identity.provider === "oidc" ? identity.issuer : managed!.userPool.userPoolProviderUrl;
    const clientId = identity.provider === "cognito" ? managed!.client.userPoolClientId : identity.clientId;
    const identityMaterials: Record<string, ecs.Secret> = {};
    const authConfig = [
      `provider = "${identity.provider === "github" ? "github" : "oidc"}"`,
      `issuer = ${JSON.stringify(issuer)}`,
      `client_id = ${JSON.stringify(clientId)}`,
      `public_url = ${JSON.stringify(urls.origin)}`,
      `state_key_file = "${scratch}/state-key"`,
    ];
    const importSecret = (id: string, arn: string, kmsKeyArn?: string) => {
      requireLocalArn(arn, this.account, this.region);
      if (kmsKeyArn) requireLocalArn(kmsKeyArn, this.account, this.region);
      return ecs.Secret.fromSecretsManager(secretsmanager.Secret.fromSecretAttributes(this, id, {
        secretCompleteArn: arn,
        encryptionKey: kmsKeyArn ? kms.Key.fromKeyArn(this, `${id}Key`, kmsKeyArn) : undefined,
      }));
    };
    if (identity.provider !== "cognito" && identity.clientSecret) {
      identityMaterials.CRAB_IDENTITY_CLIENT_SECRET = importSecret("IdentityClientSecret", identity.clientSecret.arn, identity.clientSecret.kmsKeyArn);
      authConfig.push(`client_secret_file = "${scratch}/identity-client-secret"`);
    }
    if (identity.provider === "oidc" && identity.scimToken) {
      identityMaterials.CRAB_SCIM_TOKEN = importSecret("ScimToken", identity.scimToken.arn, identity.scimToken.kmsKeyArn);
      authConfig.push(`scim_token_file = "${scratch}/scim-token"`);
    }
    const organization = identity.provider === "cognito" ? undefined : identity.organization;
    const state = new secretsmanager.Secret(this, "State", {
      removalPolicy: RemovalPolicy.RETAIN,
      generateSecretString: {
        secretStringTemplate: JSON.stringify({ storageInitialized: "false" }),
        generateStringKey: "stateKey",
        passwordLength: 64,
        excludePunctuation: true,
      },
    });
    const initialize = new nodejs.NodejsFunction(this, "Initialize", {
      runtime: lambda.Runtime.NODEJS_22_X,
      entry: join(__dirname, "initialize.ts"),
      handler: "handler",
      timeout: Duration.seconds(60),
      bundling: { externalModules: [] },
      logGroup: new logs.LogGroup(this, "InitializeLogs", {
        retention: logs.RetentionDays.TWO_WEEKS,
        removalPolicy: RemovalPolicy.DESTROY,
      }),
    });
    initialize.addToRolePolicy(new iam.PolicyStatement({
      actions: ["secretsmanager:GetSecretValue", "secretsmanager:PutSecretValue"],
      resources: [state.secretArn],
    }));
    managed?.userPool.grant(initialize, "cognito-idp:AdminGetUser", "cognito-idp:AdminCreateUser", "cognito-idp:AdminSetUserPassword");
    const provider = new custom.Provider(this, "Initializer", {
      onEventHandler: initialize,
      frameworkLambdaLoggingLevel: lambda.ApplicationLogLevel.ERROR,
      logGroup: new logs.LogGroup(this, "InitializerLogs", {
        retention: logs.RetentionDays.TWO_WEEKS,
        removalPolicy: RemovalPolicy.DESTROY,
      }),
    });
    const material = new CustomResource(this, "InitializePeerIdentity", {
      serviceToken: provider.serviceToken,
      properties: {
        Operation: "peer",
        SecretArn: state.secretArn,
        Binding: JSON.stringify([hostname, identity.provider, issuer, clientId,
          createHash("sha256").update(JSON.stringify(organization ?? null)).digest("hex")]),
      },
    });

    const privateTasks = taskNetwork === "private";
    const vpc = new ec2.Vpc(this, "Network", {
      maxAzs: 2,
      natGateways: privateTasks ? 2 : 0,
      subnetConfiguration: [
        { name: "Public", subnetType: ec2.SubnetType.PUBLIC, cidrMask: 24 },
        ...(privateTasks ? [{ name: "Workload", subnetType: ec2.SubnetType.PRIVATE_WITH_EGRESS, cidrMask: 24 }] : []),
      ],
    });
    vpc.addGatewayEndpoint("S3", { service: ec2.GatewayVpcEndpointAwsService.S3 });
    const cluster = new ecs.Cluster(this, "Cluster", { vpc });
    const task = new ecs.FargateTaskDefinition(this, "Task", {
      cpu: 1024,
      memoryLimitMiB: 3072,
      ephemeralStorageGiB: 50,
      runtimePlatform: { cpuArchitecture: ecs.CpuArchitecture.X86_64, operatingSystemFamily: ecs.OperatingSystemFamily.LINUX },
    });
    task.addToTaskRolePolicy(new iam.PolicyStatement({
      actions: ["s3:GetBucketLocation"],
      resources: [bucket.bucketArn],
    }));
    task.addToTaskRolePolicy(new iam.PolicyStatement({
      actions: ["s3:ListBucket"],
      resources: [bucket.bucketArn],
      conditions: { StringLike: { "s3:prefix": [repositoryPrefix, `${repositoryPrefix}/*`] } },
    }));
    task.addToTaskRolePolicy(new iam.PolicyStatement({
      actions: ["s3:GetObject", "s3:PutObject", "s3:DeleteObject", "s3:AbortMultipartUpload"],
      resources: [bucket.arnForObjects(`${repositoryPrefix}/*`)],
    }));
    const privateEcr = /^(\d{12})\.dkr\.ecr\.([a-z0-9-]+)\.amazonaws\.com(?:\.cn)?\/(.+)@(sha256:[0-9a-f]{64})$/.exec(image);
    let containerImage: ecs.ContainerImage = ecs.ContainerImage.fromRegistry(image);
    if (privateEcr) {
      const [, account, region, repository, digest] = privateEcr;
      if (account !== this.account || region !== this.region) {
        throw new Error("Use a private ECR image in the deployment account and region.");
      }
      containerImage = ecs.ContainerImage.fromEcrRepository(
        ecr.Repository.fromRepositoryName(this, "ImageRepository", repository),
        digest,
      );
    }
    const container = task.addContainer("Crab", {
      image: containerImage,
      user: "10001:10001",
      entryPoint: ["/bin/bash", "-c"],
      command: [readFileSync(join(__dirname, "start-crab.sh"), "utf8")],
      environment: {
        AWS_REGION: this.region,
        AWS_EC2_METADATA_DISABLED: "true",
        ...(organization ? {
          CRAB_ORGANIZATION_ID: organization.id,
          CRAB_ORGANIZATION_INPUT: JSON.stringify({
            owner: { issuer, subject: organization.ownerSubject },
            handle: organization.handle,
            name: organization.name,
          }),
        } : {}),
        CRAB_SERVER_CONFIG: `listen = "127.0.0.1:8788"
management_listen = "127.0.0.1:8789"

[storage]
url = "s3://${bucket.bucketName}/${repositoryPrefix}"
region = "${this.region}"

[cells]
data_dir = "/var/lib/crab/cells"
local_disk_limit_bytes = 34359738368
peer_advertise = "https://localhost:8789"
peer_certificate = "${scratch}/peer.crt"
peer_private_key = "${scratch}/peer.key"
peer_ca = "${scratch}/peer-ca.crt"
durability = "object"

[auth]
${authConfig.join("\n")}
`,
      },
      secrets: {
        ...identityMaterials,
        CRAB_STATE_KEY: ecs.Secret.fromSecretsManager(state, "stateKey"),
        CRAB_PEER_CA: ecs.Secret.fromSecretsManager(state, "peerCa"),
        CRAB_PEER_CERTIFICATE: ecs.Secret.fromSecretsManager(state, "peerCertificate"),
        CRAB_PEER_PRIVATE_KEY: ecs.Secret.fromSecretsManager(state, "peerPrivateKey"),
        CRAB_STORAGE_INITIALIZED: ecs.Secret.fromSecretsManager(state, "storageInitialized"),
      },
      logging: ecs.LogDrivers.awsLogs({
        streamPrefix: "crab",
        logGroup: new logs.LogGroup(this, "ServerLogs", {
          retention: logs.RetentionDays.TWO_WEEKS,
          removalPolicy: RemovalPolicy.DESTROY,
        }),
      }),
      healthCheck: {
        command: ["CMD", "/usr/local/bin/crab-server", "--config", `${scratch}/server.toml`, "healthcheck"],
        startPeriod: Duration.seconds(120),
      },
      stopTimeout: Duration.seconds(120),
    });
    container.addPortMappings({ containerPort: proxyPort });

    const albGroup = new ec2.SecurityGroup(this, "LoadBalancerSecurity", { vpc, allowAllOutbound: false, disableInlineRules: true });
    const taskGroup = new ec2.SecurityGroup(this, "TaskSecurity", { vpc, disableInlineRules: true });
    albGroup.addIngressRule(ec2.Peer.anyIpv4(), ec2.Port.tcp(443));
    albGroup.addEgressRule(taskGroup, ec2.Port.tcp(proxyPort));
    taskGroup.addIngressRule(albGroup, ec2.Port.tcp(proxyPort));
    const alb = new elb.ApplicationLoadBalancer(this, "LoadBalancer", {
      vpc,
      internetFacing: true,
      vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      securityGroup: albGroup,
      dropInvalidHeaderFields: true,
      preserveHostHeader: true,
      idleTimeout: Duration.minutes(10),
    });
    const certificate = certificateArn
      ? acm.Certificate.fromCertificateArn(this, "Certificate", certificateArn)
      : new acm.Certificate(this, "Certificate", { domainName: hostname, validation: acm.CertificateValidation.fromDns(zone) });
    const https = alb.addListener("Https", {
      port: 443,
      protocol: elb.ApplicationProtocol.HTTPS,
      sslPolicy: elb.SslPolicy.RECOMMENDED_TLS,
      certificates: [certificate],
      open: false,
      defaultAction: elb.ListenerAction.fixedResponse(404),
    });
    const service = new ecs.FargateService(this, "Service", {
      cluster,
      taskDefinition: task,
      desiredCount: 1,
      // The singleton advertises one logical peer address. Replacement tasks must run serially.
      minHealthyPercent: 0,
      maxHealthyPercent: 100,
      circuitBreaker: { rollback: true },
      assignPublicIp: !privateTasks,
      vpcSubnets: { subnetType: privateTasks ? ec2.SubnetType.PRIVATE_WITH_EGRESS : ec2.SubnetType.PUBLIC },
      securityGroups: [taskGroup],
      healthCheckGracePeriod: Duration.minutes(3),
      enableExecuteCommand: true,
    });
    service.node.addDependency(material);
    const targetGroup = https.addTargets("Crab", {
      port: proxyPort,
      protocol: elb.ApplicationProtocol.HTTP,
      priority: 10,
      conditions: [elb.ListenerCondition.hostHeaders([hostname])],
      targets: [service.loadBalancerTarget({ containerName: container.containerName, containerPort: proxyPort })],
      healthCheck: { path: "/livez" },
      deregistrationDelay: Duration.seconds(120),
    });
    const ready = new CustomResource(this, "FinalizeBootstrap", {
      serviceToken: provider.serviceToken,
      properties: {
        Operation: "finalize",
        SecretArn: state.secretArn,
        ...(managed && firstUserEmail ? {
          UserPoolId: managed.userPool.userPoolId,
          FirstUserEmail: firstUserEmail.valueAsString,
        } : {}),
      },
    });
    // ALB health proves the initial private preparation finished before the first user can sign in.
    ready.node.addDependency(service);
    if (managed) ready.node.addDependency(managed.client, managed.domain);

    if (alarmTopicArn) {
      const topic = sns.Topic.fromTopicArn(this, "AlarmTopic", alarmTopicArn);
      const action = new cwActions.SnsAction(topic);
      const unavailable = targetGroup.metrics.healthyHostCount({ statistic: "Minimum" }).createAlarm(this, "NoHealthyTargets", {
        threshold: 1,
        evaluationPeriods: 2,
        comparisonOperator: cloudwatch.ComparisonOperator.LESS_THAN_THRESHOLD,
        treatMissingData: cloudwatch.TreatMissingData.BREACHING,
      });
      const errors = alb.metrics.httpCodeElb(elb.HttpCodeElb.ELB_5XX_COUNT, { statistic: "Sum" }).createAlarm(this, "LoadBalancerErrors", {
        threshold: 1,
        evaluationPeriods: 2,
        comparisonOperator: cloudwatch.ComparisonOperator.GREATER_THAN_OR_EQUAL_TO_THRESHOLD,
        treatMissingData: cloudwatch.TreatMissingData.NOT_BREACHING,
      });
      unavailable.addAlarmAction(action);
      errors.addAlarmAction(action);
    }

    if (zone) {
      new route53.ARecord(this, "Host", {
        zone,
        recordName: `${hostname}.`,
        target: route53.RecordTarget.fromAlias(new targets.LoadBalancerTarget(alb)),
      });
    }
    new CfnOutput(this, "Url", { value: urls.origin });
    new CfnOutput(this, "OAuthCallbackUrl", { value: urls.callback });
    if (identity.provider === "oidc") {
      new CfnOutput(this, "OidcBackchannelLogoutUrl", { value: urls.backchannelLogout });
      if (identity.scimToken) new CfnOutput(this, "ScimBaseUrl", { value: urls.scim });
    }
    new CfnOutput(this, "LoadBalancerDnsName", { value: alb.loadBalancerDnsName });
    new CfnOutput(this, "RepositoryBucket", { value: bucket.bucketName });
    new CfnOutput(this, "StateSecretArn", { value: state.secretArn });
    if (managed) new CfnOutput(this, "UserPoolId", { value: managed.userPool.userPoolId });
    new CfnOutput(this, "ClusterName", { value: cluster.clusterName });
    new CfnOutput(this, "ServiceName", { value: service.serviceName });
  }

  private addManagedIdentity(urls: ReturnType<typeof deploymentUrls>) {
    const userPool = new cognito.UserPool(this, "Users", {
      featurePlan: cognito.FeaturePlan.LITE,
      selfSignUpEnabled: false,
      signInAliases: { email: true },
      autoVerify: { email: true },
      signInCaseSensitive: false,
      accountRecovery: cognito.AccountRecovery.EMAIL_ONLY,
      passwordPolicy: { minLength: 14 },
      deletionProtection: true,
      removalPolicy: RemovalPolicy.RETAIN,
    });
    const client = userPool.addClient("Crab", {
      generateSecret: false,
      preventUserExistenceErrors: true,
      authFlows: { userSrp: true },
      supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
      oAuth: {
        flows: { authorizationCodeGrant: true },
        scopes: [cognito.OAuthScope.OPENID, cognito.OAuthScope.PROFILE, cognito.OAuthScope.EMAIL],
        callbackUrls: [urls.callback],
        logoutUrls: [`${urls.origin}/`],
      },
    });
    const domain = userPool.addDomain("Login", {
      cognitoDomain: {
        domainPrefix: `crab-${this.account}-${this.region}-${Names.uniqueId(userPool).slice(-8).toLowerCase()}`,
      },
      managedLoginVersion: cognito.ManagedLoginVersion.CLASSIC_HOSTED_UI,
    });

    return { userPool, client, domain };
  }
}
