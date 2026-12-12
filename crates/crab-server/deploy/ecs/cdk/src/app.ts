import { App, Stack } from "aws-cdk-lib";
import { addMailDomain } from "./cognito-email";
import { CrabEksStack } from "./eks-stack";
import { loadDeployment, managedMail } from "./settings";
import { CrabServerStack } from "./stack";

const app = new App();
const settings = loadDeployment(app.node.tryGetContext("config"));
const DeploymentStack = settings.eks ? CrabEksStack : CrabServerStack;
const env = { account: process.env.CDK_DEFAULT_ACCOUNT, region: process.env.CDK_DEFAULT_REGION };
const server = new DeploymentStack(app, settings.stackName, { env, settings });
const mail = managedMail(settings);
if (mail) {
  const stack = new Stack(app, mail.stackName, { env });
  addMailDomain(stack, mail.domain, mail.hostedZoneId);
  server.addStackDependency(stack);
}
