import { join } from "node:path";
import {
  RemovalPolicy, aws_cognito as cognito, aws_lambda as lambda, aws_lambda_nodejs as nodejs, aws_logs as logs,
} from "aws-cdk-lib";
import type { Construct } from "constructs";
import type { SesSender } from "./settings";

export function crabEmail(scope: Construct, sender: SesSender) {
  const email = cognito.UserPoolEmail.withSES({
    fromEmail: sender.fromEmail,
    fromName: "Crab",
    sesVerifiedDomain: sender.verifiedDomain,
  });
  const customMessage = new nodejs.NodejsFunction(scope, "CrabEmail", {
    runtime: lambda.Runtime.NODEJS_22_X,
    entry: join(__dirname, "email-message.ts"),
    handler: "handler",
    logGroup: new logs.LogGroup(scope, "CrabEmailLogs", {
      retention: logs.RetentionDays.TWO_WEEKS,
      removalPolicy: RemovalPolicy.DESTROY,
    }),
  });
  return { email, lambdaTriggers: { customMessage } };
}
