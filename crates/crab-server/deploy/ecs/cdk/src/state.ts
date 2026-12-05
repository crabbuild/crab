import { join } from "node:path";
import {
  CustomResource, Duration, RemovalPolicy, aws_iam as iam, aws_lambda as lambda,
  aws_lambda_nodejs as nodejs, aws_logs as logs, aws_secretsmanager as secretsmanager, custom_resources as custom,
} from "aws-cdk-lib";
import type { Construct } from "constructs";

export function deploymentState(scope: Construct, binding: string, peerName?: string) {
  const state = new secretsmanager.Secret(scope, "State", {
    removalPolicy: RemovalPolicy.RETAIN,
    generateSecretString: {
      secretStringTemplate: JSON.stringify({ storageInitialized: "false" }),
      generateStringKey: "stateKey",
      passwordLength: 64,
      excludePunctuation: true,
    },
  });
  const initialize = new nodejs.NodejsFunction(scope, "Initialize", {
    runtime: lambda.Runtime.NODEJS_22_X,
    entry: join(__dirname, "initialize.ts"),
    handler: "handler",
    timeout: Duration.seconds(60),
    bundling: { externalModules: [] },
    logGroup: new logs.LogGroup(scope, "InitializeLogs", {
      retention: logs.RetentionDays.TWO_WEEKS,
      removalPolicy: RemovalPolicy.DESTROY,
    }),
  });
  initialize.addToRolePolicy(new iam.PolicyStatement({
    actions: ["secretsmanager:GetSecretValue", "secretsmanager:PutSecretValue"],
    resources: [state.secretArn],
  }));
  const provider = new custom.Provider(scope, "Initializer", {
    onEventHandler: initialize,
    frameworkLambdaLoggingLevel: lambda.ApplicationLogLevel.ERROR,
    logGroup: new logs.LogGroup(scope, "InitializerLogs", {
      retention: logs.RetentionDays.TWO_WEEKS,
      removalPolicy: RemovalPolicy.DESTROY,
    }),
  });
  const material = new CustomResource(scope, "InitializePeerIdentity", {
    serviceToken: provider.serviceToken,
    properties: {
      Operation: "peer", SecretArn: state.secretArn, Binding: binding, PeerName: peerName,
    },
  });
  return { state, material, initialize, provider };
}
