import assert from "node:assert/strict";
import test from "node:test";
import { App, Stack } from "aws-cdk-lib";
import { Template } from "aws-cdk-lib/assertions";
import { addMailDomain } from "../src/cognito-email";
import { checkMailZone } from "../src/dns";
import { managedMail, parseDeployment } from "../src/settings";
import { waitForMail } from "../src/verify-mail";

const zone = "fixture-dev.net";
const domain = `mail.${zone}`;
const hostedZoneId = "Z0123456789TEST";
const fromEmail = `no-reply@${domain}`;

function deployment(ses?: unknown) {
  return parseDeployment({
    stackName: "Sample", hostname: `git.${zone}`, taskNetwork: "public",
    image: `ghcr.io/crabbuild/crab-server@sha256:${"a".repeat(64)}`,
    dns: { hostedZoneName: `git.${zone}`, hostedZoneId: "Z0987654321TEST" },
    identity: { provider: "cognito", ses },
  });
}

test("only explicit Route 53 management creates a mail stack for the sender domain", () => {
  for (const ses of [undefined, { fromEmail }, { fromEmail, verifiedDomain: domain }]) {
    assert.equal(managedMail(deployment(ses)), undefined);
  }
  assert.throws(() => deployment({ fromEmail, hostedZoneId, verifiedDomain: domain }), /existing identity/);
  assert.throws(() => deployment({ fromEmail, hostedZoneId: "invalid" }), /zone ID/);
  const mail = managedMail(deployment({ fromEmail, hostedZoneId }));
  assert.ok(mail);
  assert.equal(mail.domain, domain);
  assert.equal(mail.hostedZoneId, hostedZoneId);
  const renamed = managedMail(deployment({ fromEmail: `support@${domain}`, hostedZoneId }));
  const replacement = managedMail(deployment({ fromEmail: `support@${zone}`, hostedZoneId }));
  assert.equal(renamed?.stackName, mail.stackName);
  assert.notEqual(replacement?.stackName, mail.stackName);
});

test("Easy DKIM publishes all three SES name and target pairs into the sender zone", () => {
  const stack = new Stack(new App(), "Mail");
  addMailDomain(stack, domain, hostedZoneId);
  const template = Template.fromStack(stack);
  template.resourceCountIs("AWS::SES::EmailIdentity", 1);
  template.hasResourceProperties("AWS::SES::EmailIdentity", {
    EmailIdentity: domain, DkimAttributes: { SigningEnabled: true },
  });
  const [id] = Object.keys(template.findResources("AWS::SES::EmailIdentity"));
  template.resourceCountIs("AWS::Route53::RecordSet", 3);
  for (const index of [1, 2, 3]) {
    template.hasResourceProperties("AWS::Route53::RecordSet", {
      HostedZoneId: hostedZoneId, Type: "CNAME",
      Name: { "Fn::GetAtt": [id, `DkimDNSTokenName${index}`] },
      ResourceRecords: [{ "Fn::GetAtt": [id, `DkimDNSTokenValue${index}`] }],
    });
  }
});

test("the mail zone must serve DKIM without an intervening delegation", async () => {
  const noNs = async () => { throw Object.assign(new Error(), { code: "ENODATA" }); };
  await checkMailZone(domain, zone, noNs);
  await checkMailZone(zone, zone, noNs);
  await assert.rejects(checkMailZone(zone, `git.${zone}`, noNs), /outside/);
  await assert.rejects(checkMailZone(domain, zone, async name => name === domain ? ["ns1"] : []), /delegated/);
  await assert.rejects(checkMailZone(domain, zone, async () => { throw new Error(); }), /Could not check/);
});

test("deployment waits for both SES verification and DKIM signing", async ({ mock }) => {
  mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const verified = { VerifiedForSendingStatus: true, VerificationStatus: "SUCCESS" };
  const signed = { DkimAttributes: { SigningEnabled: true, Status: "SUCCESS" } };
  const states = [
    { ...verified, DkimAttributes: { SigningEnabled: true, Status: "PENDING" } },
    { ...signed, VerificationStatus: "PENDING", VerifiedForSendingStatus: false },
    { ...verified, ...signed },
  ];
  const ready = waitForMail(domain, () => states.shift()!);
  mock.timers.tick(15_000);
  await Promise.resolve();
  mock.timers.tick(15_000);
  await ready;
  assert.equal(states.length, 0);
});

test("verification fails closed on terminal errors and reports a resumable DNS timeout", async ({ mock }) => {
  for (const status of [{ VerificationStatus: "FAILED" }, { DkimAttributes: { Status: "FAILED" } },
    { DkimAttributes: { SigningEnabled: false, Status: "SUCCESS" } }]) {
    await assert.rejects(waitForMail(domain, () => status), /failed or signing is disabled/);
  }
  mock.timers.enable({ apis: ["setTimeout", "Date"] });
  const pending = waitForMail(domain, () => ({ VerificationStatus: "PENDING" }));
  mock.timers.tick(20 * 60_000);
  await assert.rejects(pending, /rerun deploy/);
});
