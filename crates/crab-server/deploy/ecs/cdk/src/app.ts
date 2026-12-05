import { App } from "aws-cdk-lib";
import { CrabServerStack } from "./stack";

const app = new App();
new CrabServerStack(app, "CrabServer", {
  env: {
    account: process.env.CDK_DEFAULT_ACCOUNT,
    region: process.env.CDK_DEFAULT_REGION,
  },
  hostname: app.node.tryGetContext("hostname"),
  image: app.node.tryGetContext("image"),
  hostedZoneId: app.node.tryGetContext("hostedZoneId"),
  hostedZoneName: app.node.tryGetContext("hostedZoneName"),
  certificateArn: app.node.tryGetContext("certificateArn"),
});
