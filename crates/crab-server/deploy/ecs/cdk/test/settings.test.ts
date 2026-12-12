import assert from "node:assert/strict";
import test from "node:test";
import { checkAmazonCaa } from "../src/dns";
import { checkDiscovery } from "../src/onboarding";
import { deploymentUrls, parseDeployment } from "../src/settings";

const hostname = "git.fixture-dev.net";
const issuer = "https://login.fixture-dev.net/tenant";
const settings = {
  stackName: "CrabTest",
  hostname,
  taskNetwork: "private",
  image: `ghcr.io/crabbuild/crab-server@sha256:${"b".repeat(64)}`,
  dns: { hostedZoneId: "Z0123456789TEST", hostedZoneName: "fixture-dev.net" },
  identity: {
    provider: "oidc",
    issuer,
    clientId: "oidc-client",
    organization: {
      id: "3be1e639-8181-4272-a8a1-cdbd3808293b",
      handle: "team",
      name: "Team",
      ownerSubject: "exact-owner-sub",
    },
  },
};

test("registration URLs come from the configured host, and reserved domains fail", () => {
  assert.deepEqual(deploymentUrls(hostname), {
    origin: `https://${hostname}`,
    callback: `https://${hostname}/auth/callback`,
    backchannelLogout: `https://${hostname}/auth/backchannel-logout`,
    scim: `https://${hostname}/scim/v2`,
  });
  for (const invalid of ["git.example.com", "https://git.fixture-dev.net", "git.fixture-dev.net:443"]) {
    assert.throws(() => deploymentUrls(invalid), /DNS hostname/);
  }
});

test("configuration rejects unknown values and secret text in place of an ARN", () => {
  assert.throws(() => parseDeployment({ ...settings, callback: hostname }), /Unknown field/);
  assert.throws(() => parseDeployment({ ...settings, identity: {
    ...settings.identity, clientSecret: { arn: "secret-text" },
  } }), /OIDC client secret ARN/);
  assert.throws(() => parseDeployment({ ...settings, dns: { hostedZoneId: "Z0123456789TEST" } }), /both Route 53/);
  assert.equal(parseDeployment(settings).identity.provider, "oidc");
});

test("Cognito registration requires an explicit boolean", () => {
  const identity = { provider: "cognito", selfSignUpEnabled: true };
  assert.deepEqual(parseDeployment({ ...settings, identity }).identity, identity);
  assert.throws(() => parseDeployment({
    ...settings, identity: { ...identity, selfSignUpEnabled: "false" },
  }), /selfSignUpEnabled must be a boolean/);
});

test("only managed Cognito accepts an SES sender with a matching verified identity", () => {
  const fromEmail = "no-reply@fixture-dev.net";
  const sender = { fromEmail, verifiedDomain: "fixture-dev.net" };
  const parse = (ses: unknown) => parseDeployment({ ...settings, identity: { provider: "cognito", ses } });
  assert.equal(parse(sender).identity.provider, "cognito");
  assert.throws(() => parseDeployment({ ...settings, identity: { ...settings.identity, ses: sender } }), /Unknown field/);
  for (const invalid of [null, {}, { fromEmail: "crab" }, { fromEmail: "Crab <" + fromEmail + ">" },
    { fromEmail: fromEmail + "\r\nCc: other@fixture-dev.net" }, { fromEmail, verifiedDomain: "other.net" }]) {
    assert.throws(() => parse(invalid), /SES|identity.ses/);
  }
});

test("OIDC discovery verifies the exact issuer and HTTPS endpoints", async ({ mock }) => {
  const metadata = {
    issuer,
    authorization_endpoint: `${issuer}/authorize`,
    token_endpoint: `${issuer}/token`,
    jwks_uri: `${issuer}/keys`,
    code_challenge_methods_supported: ["S256"],
  };
  mock.method(globalThis, "fetch", async (url: string) => {
    assert.equal(url, `${issuer}/.well-known/openid-configuration`);
    return Response.json(metadata);
  });
  await checkDiscovery(issuer);
  metadata.token_endpoint = "http://login.fixture-dev.net/token";
  await assert.rejects(checkDiscovery(issuer), /HTTPS URL/);
  metadata.issuer = `${issuer}/`;
  await assert.rejects(checkDiscovery(issuer), /exactly match/);
});


test("ACM preflight honors inherited CAA and a more specific delegation", async () => {
  const restrictiveParent = [{ critical: 0, issue: "letsencrypt.org" }];
  await assert.rejects(
    checkAmazonCaa(hostname, async (name) => name === hostname ? [] : restrictiveParent),
    /CAA records at fixture-dev.net must authorize Amazon/,
  );
  await checkAmazonCaa(hostname, async (name) => name === hostname
    ? [{ critical: 0, issue: "amazon.com; validationmethods=dns-01" }]
    : restrictiveParent);
});
