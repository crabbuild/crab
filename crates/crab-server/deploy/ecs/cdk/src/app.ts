import { App } from "aws-cdk-lib";
import { loadDeployment } from "./settings";
import { CrabServerStack } from "./stack";

const app = new App();
const settings = loadDeployment(app.node.tryGetContext("config"));
new CrabServerStack(app, settings.stackName, {
  env: {
    account: process.env.CDK_DEFAULT_ACCOUNT,
    region: process.env.CDK_DEFAULT_REGION,
  },
  settings,
});
