import "reflect-metadata";
import { createHash, randomBytes } from "node:crypto";
import {
  AdminCreateUserCommand,
  AdminGetUserCommand,
  AdminSetUserPasswordCommand,
  CognitoIdentityProviderClient,
  UserNotFoundException,
  UsernameExistsException,
} from "@aws-sdk/client-cognito-identity-provider";
import { GetSecretValueCommand, PutSecretValueCommand, SecretsManagerClient } from "@aws-sdk/client-secrets-manager";
import {
  BasicConstraintsExtension,
  ExtendedKeyUsage,
  ExtendedKeyUsageExtension,
  KeyUsageFlags,
  KeyUsagesExtension,
  SubjectAlternativeNameExtension,
  X509CertificateGenerator,
} from "@peculiar/x509";

export async function generatePeerIdentity(peerName = "localhost") {
  const algorithm = { name: "Ed25519" };
  const caKeys = await crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]) as CryptoKeyPair;
  const peerKeys = await crypto.subtle.generateKey(algorithm, true, ["sign", "verify"]) as CryptoKeyPair;
  const now = Date.now();
  const validity = {
    notBefore: new Date(now - 5 * 60_000),
    notAfter: new Date(now + 10 * 365 * 24 * 60 * 60_000),
    signingAlgorithm: algorithm,
  };
  const ca = await X509CertificateGenerator.createSelfSigned({
    ...validity,
    name: "CN=Crab Peer CA",
    keys: caKeys,
    extensions: [
      new BasicConstraintsExtension(true, 0, true),
      new KeyUsagesExtension(KeyUsageFlags.keyCertSign | KeyUsageFlags.cRLSign, true),
    ],
  });
  const certificate = await X509CertificateGenerator.create({
    ...validity,
    subject: `CN=${peerName}`,
    issuer: ca.subject,
    publicKey: peerKeys.publicKey,
    signingKey: caKeys.privateKey,
    extensions: [
      new BasicConstraintsExtension(false, undefined, true),
      new KeyUsagesExtension(KeyUsageFlags.digitalSignature, true),
      new ExtendedKeyUsageExtension([ExtendedKeyUsage.serverAuth, ExtendedKeyUsage.clientAuth]),
      new SubjectAlternativeNameExtension([{ type: "dns", value: peerName }]),
    ],
  });
  const bytes = await crypto.subtle.exportKey("pkcs8", peerKeys.privateKey);
  const lines = Buffer.from(bytes).toString("base64").match(/.{1,64}/g)?.join("\n");
  return {
    peerCa: ca.toString("pem"),
    peerCertificate: certificate.toString("pem"),
    peerPrivateKey: `-----BEGIN PRIVATE KEY-----\n${lines}\n-----END PRIVATE KEY-----\n`,
  };
}

type Operation = "peer" | "bind" | "finalize";
type ResourceProperties = { Operation: "peer"; SecretArn: string; Binding?: string; PeerName?: string }
  | { Operation: "finalize"; SecretArn: string; UserPoolId?: string; FirstUserEmail?: string };
type Event = {
  RequestType: "Create" | "Update" | "Delete";
  PhysicalResourceId?: string;
  ResourceProperties: ResourceProperties;
};
type Material = {
  stateKey: string;
  storageInitialized: "true" | "false";
  peerCa?: string;
  peerCertificate?: string;
  peerPrivateKey?: string;
  binding?: string;
};

class IdentityChange extends Error {
  constructor() {
    super("Changing the canonical hostname, identity client, or organization bootstrap requires a separate migration.");
  }
}

const secrets = new SecretsManagerClient({});
const cognito = new CognitoIdentityProviderClient({});

function peerReady(material: Material) {
  return Boolean(material.peerCa && material.peerCertificate && material.peerPrivateKey);
}

async function readState(secretId: string): Promise<Material> {
  const result = await secrets.send(new GetSecretValueCommand({ SecretId: secretId }));
  const value = JSON.parse(result.SecretString ?? "{}") as Material;
  if (typeof value.stateKey !== "string" || value.stateKey.length < 32
    || !["true", "false"].includes(value.storageInitialized)) {
    throw new Error("Crab bootstrap secret is incomplete.");
  }
  return value;
}

async function writeState(secretId: string, operation: Operation, state: Material) {
  // Each phase has a stable version token. Retries can observe a completed phase
  // without overwriting keys already mounted by a task.
  const version = createHash("sha256").update(`crab-bootstrap:${secretId}:${operation}`).digest("hex");
  try {
    await secrets.send(new PutSecretValueCommand({
      SecretId: secretId,
      ClientRequestToken: version,
      SecretString: JSON.stringify(state),
    }));
  } catch (error) {
    const current = await readState(secretId);
    const written = operation === "bind" ? current.binding === state.binding
      : operation === "peer" ? peerReady(current) && current.binding === state.binding
        : current.storageInitialized === "true";
    if (!written) {
      throw error;
    }
  }
}

async function enroll(poolId: string, email: string) {
  const lookup = () => cognito.send(new AdminGetUserCommand({ UserPoolId: poolId, Username: email }));
  let username: string | undefined;
  try {
    const existing = await lookup();
    if (existing.UserStatus !== "FORCE_CHANGE_PASSWORD") {
      return;
    }
    username = existing.Username;
  } catch (error) {
    if (!(error instanceof UserNotFoundException)) {
      throw error;
    }
    try {
      const created = await cognito.send(new AdminCreateUserCommand({
        UserPoolId: poolId,
        Username: email,
        TemporaryPassword: `New1!${randomBytes(32).toString("base64url")}`,
        MessageAction: "SUPPRESS",
        UserAttributes: [
          { Name: "email", Value: email },
          { Name: "email_verified", Value: "true" },
        ],
      }));
      username = created.User?.Username;
    } catch (createError) {
      if (!(createError instanceof UsernameExistsException)) {
        throw createError;
      }
      const existing = await lookup();
      if (existing.UserStatus !== "FORCE_CHANGE_PASSWORD") {
        return;
      }
      username = existing.Username;
    }
  }
  if (!username) {
    throw new Error("Cognito did not return the initial user.");
  }
  await cognito.send(new AdminSetUserPasswordCommand({
    UserPoolId: poolId,
    Username: username,
    Permanent: true,
    Password: `Start1!${randomBytes(32).toString("base64url")}`,
  }));
}

export async function handler(event: Event) {
  const properties = event.ResourceProperties;
  const id = event.PhysicalResourceId ?? `${properties.SecretArn}:${properties.Operation}`;
  if (event.RequestType === "Delete") {
    return { PhysicalResourceId: id };
  }
  try {
    const current = await readState(properties.SecretArn);
    if (properties.Operation === "peer") {
      if (current.binding && current.binding !== properties.Binding) {
        throw new IdentityChange();
      }
      if (!peerReady(current)) {
        if (current.peerCa || current.peerCertificate || current.peerPrivateKey || current.storageInitialized === "true") {
          throw new Error("Crab peer identity is incomplete.");
        }
        await writeState(properties.SecretArn, "peer", {
          ...current, ...await generatePeerIdentity(properties.PeerName), binding: properties.Binding,
        });
      } else if (!current.binding && properties.Binding) {
        await writeState(properties.SecretArn, "bind", { ...current, binding: properties.Binding });
      }
    } else {
      if (!peerReady(current)) {
        throw new Error("Crab peer identity was not prepared.");
      }
      if (current.storageInitialized !== "true") {
        await writeState(properties.SecretArn, "finalize", { ...current, storageInitialized: "true" });
      }
      if (properties.UserPoolId && properties.FirstUserEmail) {
        await enroll(properties.UserPoolId, properties.FirstUserEmail);
      }
    }
  } catch (error) {
    if (error instanceof IdentityChange) throw error;
    // Cognito errors can contain the submitted username. Keep CloudFormation
    // status and logs free of user email and material from the secret.
    throw new Error(`Crab ${properties.Operation} initialization failed (${error instanceof Error ? error.name : "unknown"}).`);
  }
  return { PhysicalResourceId: id, NoEcho: true };
}
