import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, statSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import {
  AdminCreateUserCommand,
  AdminGetUserCommand,
  AdminSetUserPasswordCommand,
  CognitoIdentityProviderClient,
  UserNotFoundException,
} from "@aws-sdk/client-cognito-identity-provider";
import { GetSecretValueCommand, PutSecretValueCommand, SecretsManagerClient } from "@aws-sdk/client-secrets-manager";
import { handler } from "../src/initialize";

test("bootstrap replays keep the peer keys, state key, and first user's password", async ({ mock }) => {
  const initialKey = "x".repeat(64);
  let secret = JSON.stringify({ stateKey: initialKey, storageInitialized: "false" });
  let writes = 0;
  mock.method(SecretsManagerClient.prototype, "send", async (command: unknown) => {
    if (command instanceof GetSecretValueCommand) {
      return { SecretString: secret };
    }
    assert.ok(command instanceof PutSecretValueCommand);
    secret = command.input.SecretString ?? "";
    writes++;
    return {};
  });
  let accountCreated = false;
  let passwordSets = 0;
  mock.method(CognitoIdentityProviderClient.prototype, "send", async (command: unknown) => {
    if (command instanceof AdminGetUserCommand) {
      if (!accountCreated) {
        throw new UserNotFoundException({ $metadata: {}, message: "User does not exist" });
      }
      return { Username: "account-subject", UserStatus: passwordSets ? "CONFIRMED" : "FORCE_CHANGE_PASSWORD" };
    }
    if (command instanceof AdminCreateUserCommand) {
      assert.equal(command.input.MessageAction, "SUPPRESS");
      accountCreated = true;
      return { User: { Username: "account-subject" } };
    }
    assert.ok(command instanceof AdminSetUserPasswordCommand);
    assert.equal(command.input.Username, "account-subject");
    assert.equal(command.input.Permanent, true);
    passwordSets++;
    return {};
  });

  const peer = {
    Operation: "peer",
    Binding: "initial binding",
    SecretArn: "arn:aws:secretsmanager:us-west-2:123456789012:secret:example",
  } as const;
  const finalize = {
    ...peer, Operation: "finalize", UserPoolId: "us-west-2_example", FirstUserEmail: "first@example.com",
  } as const;
  await handler({ RequestType: "Create", ResourceProperties: peer });
  const material = JSON.parse(secret);
  assert.equal(material.storageInitialized, "false");
  assert.equal(accountCreated, false);
  await handler({ RequestType: "Create", ResourceProperties: peer });
  await handler({ RequestType: "Create", ResourceProperties: finalize });
  await handler({ RequestType: "Update", ResourceProperties: finalize });
  await handler({ RequestType: "Delete", ResourceProperties: finalize });
  assert.deepEqual(JSON.parse(secret), { ...material, stateKey: initialKey, storageInitialized: "true" });
  await assert.rejects(handler({
    RequestType: "Update", ResourceProperties: { ...peer, Binding: "changed binding" },
  }), /requires a separate migration/);
  await handler({ RequestType: "Update", ResourceProperties: peer });
  assert.equal(writes, 2);
  assert.equal(passwordSets, 1);
});


test("writes certificate files with the separator required by the management CLI", () => {
  const output = process.env.CDK_OUTDIR ?? tmpdir();
  mkdirSync(output, { recursive: true });
  const directory = mkdtempSync(join(output, "peer-files-"));
  try {
    const startup = readFileSync(join(__dirname, "../src/start-crab.sh"), "utf8");
    const files = startup.split("\ncrab() {")[0].replace("state=/var/lib/crab/server", 'state="$1"');
    execFileSync("/bin/bash", ["-c", files, "write-peer-files", directory], {
      env: {
        ...process.env,
        CRAB_SERVER_CONFIG: "fixture",
        CRAB_STATE_KEY: "state",
        CRAB_PEER_CA: "-----END CERTIFICATE-----",
        CRAB_PEER_CERTIFICATE: "-----END CERTIFICATE-----",
        CRAB_PEER_PRIVATE_KEY: "-----BEGIN PRIVATE KEY-----",
        CRAB_STORAGE_INITIALIZED: "false",
        CRAB_IDENTITY_CLIENT_SECRET: "client secret",
        CRAB_SCIM_TOKEN: "scim token",
      },
    });
    const identity = readFileSync(join(directory, "peer.crt"), "utf8") +
      readFileSync(join(directory, "peer.key"), "utf8");
    assert.equal(identity, "-----END CERTIFICATE-----\n-----BEGIN PRIVATE KEY-----\n");
    for (const [name, expected] of [["identity-client-secret", "client secret"], ["scim-token", "scim token"]]) {
      const path = join(directory, name);
      assert.equal(readFileSync(path, "utf8"), expected);
      assert.equal(statSync(path).mode & 0o777, 0o600);
    }
  } finally {
    rmSync(directory, { recursive: true });
  }
});
