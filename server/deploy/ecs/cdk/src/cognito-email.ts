import { join } from "node:path";
import {
  RemovalPolicy, aws_cognito as cognito, aws_lambda as lambda, aws_lambda_nodejs as nodejs,
  aws_logs as logs, aws_route53 as route53, aws_ses as ses,
} from "aws-cdk-lib";
import type { Construct } from "constructs";
import type { SesSender } from "./settings";

export function addMailDomain(scope: Construct, domain: string, hostedZoneId: string) {
  // The sender can be a subdomain of the zone. Use SES's full DKIM names and regional targets.
  const identity = new ses.EmailIdentity(scope, "Sender", { identity: ses.Identity.domain(domain), dkimSigning: true });
  identity.dkimRecords.forEach(({ name, value }, index) => {
    new route53.CfnRecordSet(scope, `Dkim${index + 1}`, {
      hostedZoneId, name, type: "CNAME", ttl: "1800", resourceRecords: [value],
    });
  });
}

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
