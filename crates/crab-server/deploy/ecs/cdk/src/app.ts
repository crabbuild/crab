import { App } from "aws-cdk-lib";
import { CrabEksStack } from "./eks-stack";
import { loadDeployment } from "./settings";
import { CrabServerStack } from "./stack";

const app = new App();
const settings = loadDeployment(app.node.tryGetContext("config"));
const DeploymentStack = settings.eks ? CrabEksStack : CrabServerStack;
new DeploymentStack(app, settings.stackName, {
  env: {
    account: process.env.CDK_DEFAULT_ACCOUNT,
    region: process.env.CDK_DEFAULT_REGION,
  },
  settings,
});
