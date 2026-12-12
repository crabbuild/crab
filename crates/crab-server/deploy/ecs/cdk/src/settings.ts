import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { isIPv4 } from "node:net";

export const eksWorkload = {
  namespace: "crab",
  service: "crab-server",
  prefix: "repositories",
  peerName: "crab-server-peer",
  port: 8788,
};

interface Organization {
  id: string;
  handle: string;
  name: string;
  ownerSubject: string;
}

interface ProviderSecret {
  arn: string;
  kmsKeyArn?: string;
}

export type SesSender = { fromEmail: string } & (
  | { verifiedDomain?: string; hostedZoneId?: never }
  | { verifiedDomain: string; hostedZoneId: string }
);

export interface CognitoIdentity {
  provider: "cognito";
  selfSignUpEnabled?: boolean;
  ses?: SesSender;
}

type Identity = CognitoIdentity
  | { provider: "github"; clientId: string; clientSecret: ProviderSecret; organization: Organization }
  | {
    provider: "oidc";
    issuer: string;
    clientId: string;
    clientSecret?: ProviderSecret;
    scimToken?: ProviderSecret;
    organization: Organization;
  };

type Dns = { hostedZoneId: string; hostedZoneName: string; certificateArn?: string }
  | { certificateArn: string; hostedZoneId?: never; hostedZoneName?: never };

interface EksSettings {
  version: string;
  adminPrincipalArn: string;
  assumeAdminRole: boolean;
  publicApiCidrs: string[];
}

export interface Deployment {
  stackName: string;
  hostname: string;
  image: string;
  dns: Dns;
  identity: Identity;
  alarmTopicArn?: string;
  taskNetwork?: "private" | "public";
  eks?: EksSettings;
  backup?: { planId: string; roleArn: string };
}

const arnPrefix = "arn:[a-z0-9-]+";
const secretArn = new RegExp(`^${arnPrefix}:secretsmanager:[a-z0-9-]+:\\d{12}:secret:[A-Za-z0-9/_+=.@-]+-[A-Za-z0-9]{6}$`);
const kmsArn = new RegExp(`^${arnPrefix}:kms:[a-z0-9-]+:\\d{12}:key/(?:[0-9a-f-]{36}|mrk-[0-9a-f]{32})$`);
const acmArn = new RegExp(`^${arnPrefix}:acm:[a-z0-9-]+:\\d{12}:certificate/[0-9a-f-]{36}$`);
const iamRoleArn = new RegExp(`^${arnPrefix}:iam::\\d{12}:role/[A-Za-z0-9/_+=.@-]+$`);
const iamPrincipalArn = new RegExp(`^${arnPrefix}:iam::\\d{12}:(?:role|user)/[A-Za-z0-9/_+=.@-]+$`);
const topicArn = new RegExp(`^${arnPrefix}:sns:[a-z0-9-]+:\\d{12}:[A-Za-z0-9_-]+$`);
const zoneId = /^Z[A-Z0-9]+$/;
const dnsName = /^(?=.{1,253}$)(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z](?:[a-z0-9-]{0,61}[a-z0-9])?$/;
const reservedDns = /(?:^|\.)(?:example\.(?:com|net|org)|example|invalid|localhost|test)$/;

function record(value: unknown, name: string, keys: string[]): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    throw new Error(`Provide ${name} as an object.`);
  }
  const fields = value as Record<string, unknown>;
  if (Object.keys(fields).some((key) => !keys.includes(key))) {
    throw new Error(`Unknown field in ${name}. Allowed fields are ${keys.join(", ")}.`);
  }
  return fields;
}

function field(value: unknown, name: string, pattern: RegExp): string {
  if (typeof value !== "string" || !pattern.test(value)) {
    throw new Error(`Provide a valid ${name}.`);
  }
  return value;
}

function optional(value: unknown, name: string, pattern: RegExp) {
  return value === undefined ? undefined : field(value, name, pattern);
}

function sesSender(value: unknown): SesSender {
  const ses = record(value, "identity.ses", ["fromEmail", "verifiedDomain", "hostedZoneId"]);
  const fromEmail = field(ses.fromEmail, "SES sender email", /^[a-zA-Z0-9_+.-]{1,64}@[^@]+$/);
  const [mailbox, domain] = fromEmail.split("@");
  if (fromEmail.length > 254 || mailbox.startsWith(".") || mailbox.endsWith(".") || mailbox.includes("..")
    || !dnsName.test(domain) || reservedDns.test(domain)) {
    throw new Error("Provide a valid SES sender email with a lowercase domain.");
  }
  const verifiedDomain = optional(ses.verifiedDomain, "SES verified domain", dnsName);
  const hostedZoneId = optional(ses.hostedZoneId, "SES Route 53 zone ID", zoneId);
  if (hostedZoneId) {
    if (verifiedDomain) throw new Error("Choose hostedZoneId for a new SES domain or verifiedDomain for an existing identity.");
    return { fromEmail, verifiedDomain: domain, hostedZoneId };
  }
  if (verifiedDomain && verifiedDomain !== domain) {
    throw new Error("identity.ses.verifiedDomain must match the domain of fromEmail.");
  }
  return { fromEmail, verifiedDomain };
}

export function managedMail({ identity, stackName }: Deployment) {
  if (identity.provider !== "cognito" || !identity.ses?.hostedZoneId) return undefined;
  const { verifiedDomain: domain, hostedZoneId } = identity.ses;
  // A domain change must leave the current sender usable until the replacement is verified.
  const suffix = createHash("sha256").update(JSON.stringify([stackName, domain])).digest("hex").slice(0, 12);
  return { domain, hostedZoneId, stackName: `${stackName.slice(0, 110)}-Mail-${suffix}` };
}

function providerSecret(value: unknown, name: string): ProviderSecret {
  const secret = record(value, name, ["arn", "kmsKeyArn"]);
  return { arn: field(secret.arn, `${name} ARN`, secretArn), kmsKeyArn: optional(secret.kmsKeyArn, `${name} KMS key ARN`, kmsArn) };
}

export function deploymentUrls(hostname: unknown) {
  const host = field(hostname, "lowercase public DNS hostname", dnsName);
  if (reservedDns.test(host)) {
    throw new Error("Use the real DNS hostname for this deployment.");
  }
  const origin = `https://${host}`;
  return {
    origin,
    callback: `${origin}/auth/callback`,
    backchannelLogout: `${origin}/auth/backchannel-logout`,
    scim: `${origin}/scim/v2`,
  };
}

export function privateEcrImage(image: string) {
  const match = /^(\d{12})\.dkr\.ecr\.([a-z0-9-]+)\.amazonaws\.com(?:\.cn)?\/(.+)@(sha256:[0-9a-f]{64})$/.exec(image);
  if (!match) return undefined;
  const [, account, region, repository, digest] = match;
  return { account, region, repository, digest };
}

export function httpsUrl(value: unknown, name: string, allowQuery = false): string {
  const url = typeof value === "string" && /^https:\/\/[^\s\u0000-\u001f\u007f]+$/.test(value) ? URL.parse(value) : null;
  if (typeof value !== "string" || !url || url.username || url.password || url.hash || (!allowQuery && url.search)) {
    throw new Error(`Provide ${name} as a valid HTTPS URL.`);
  }
  return value;
}

export function loadDeployment(path: unknown): Deployment {
  if (typeof path !== "string" || !path) {
    throw new Error("Provide -c config with the path to your deployment JSON.");
  }
  return parseDeployment(JSON.parse(readFileSync(path, "utf8")));
}

export function parseDeployment(input: unknown): Deployment {
  const fields = record(input, "deployment", ["stackName", "hostname", "image", "dns", "identity", "alarmTopicArn", "taskNetwork", "backup", "eks"]);
  const stackName = field(fields.stackName, "CloudFormation stack name", /^[A-Za-z][A-Za-z0-9-]{0,127}$/);
  const hostname = field(fields.hostname, "hostname", dnsName);
  deploymentUrls(hostname);
  const image = field(fields.image, "Linux amd64 server image pinned by SHA-256 digest", /^[a-z0-9./:_-]+@sha256:[0-9a-f]{64}$/);
  const dns = record(fields.dns, "dns", ["hostedZoneId", "hostedZoneName", "certificateArn"]);
  const certificateArn = optional(dns.certificateArn, "ACM certificate ARN", acmArn);
  const hostedZoneId = optional(dns.hostedZoneId, "Route 53 zone ID", zoneId);
  const hostedZoneName = optional(dns.hostedZoneName, "Route 53 zone name without a trailing dot", dnsName);
  let dnsConfig: Dns;
  if (hostedZoneId && hostedZoneName) {
    if (hostname !== hostedZoneName && !hostname.endsWith(`.${hostedZoneName}`)) {
      throw new Error("The hostname must belong to the Route 53 hosted zone.");
    }
    dnsConfig = { hostedZoneId, hostedZoneName, certificateArn };
  } else if (!hostedZoneId && !hostedZoneName && certificateArn) {
    dnsConfig = { certificateArn };
  } else {
    throw new Error("Provide both Route 53 zone fields or an issued ACM certificate ARN for external DNS.");
  }

  const identityFields = fields.identity as { provider?: unknown } | undefined;
  const provider = identityFields?.provider;
  let identity: Identity;
  if (provider === "cognito") {
    const { selfSignUpEnabled, ses } = record(fields.identity, "identity", ["provider", "selfSignUpEnabled", "ses"]);
    if (selfSignUpEnabled !== undefined && typeof selfSignUpEnabled !== "boolean") {
      throw new Error("identity.selfSignUpEnabled must be a boolean.");
    }
    identity = { provider, selfSignUpEnabled };
    if (ses !== undefined) identity.ses = sesSender(ses);
  } else if (provider === "github" || provider === "oidc") {
    const keys = ["provider", "clientId", "clientSecret", "organization"];
    if (provider === "oidc") keys.push("issuer", "scimToken");
    const auth = record(fields.identity, "identity", keys);
    const clientId = field(auth.clientId, "identity client ID", /^[^\s\u0000-\u001f\u007f]{1,512}$/);
    const org = record(auth.organization, "identity.organization", ["id", "handle", "name", "ownerSubject"]);
    const organization = {
      id: field(org.id, "organization UUID", /^(?!00000000-0000-0000-0000-000000000000$)[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/),
      handle: field(org.handle, "organization handle", /^(?=.{1,39}$)[a-z0-9]+(?:-[a-z0-9]+)*$/),
      name: field(org.name, "organization name", /^[^\u0000-\u001f\u007f]{1,100}$/),
      ownerSubject: field(org.ownerSubject, "organization owner's stable identity subject",
        provider === "github" ? /^[1-9]\d{0,19}$/ : /^[^\s\u0000-\u001f\u007f]{1,255}$/),
    };
    if (provider === "github") {
      identity = { provider, clientId, organization, clientSecret: providerSecret(auth.clientSecret, "GitHub client secret") };
    } else {
      const issuer = httpsUrl(auth.issuer, "OIDC issuer");
      const clientSecret = auth.clientSecret === undefined ? undefined : providerSecret(auth.clientSecret, "OIDC client secret");
      const scimToken = auth.scimToken === undefined ? undefined : providerSecret(auth.scimToken, "SCIM token");
      if (scimToken && clientSecret?.arn === scimToken.arn) {
        throw new Error("Use a separate Secrets Manager secret for the SCIM token.");
      }
      identity = { provider, issuer, clientId, clientSecret, scimToken, organization };
    }
  } else {
    throw new Error("Choose an identity provider of cognito, github, or oidc.");
  }

  const taskNetwork = fields.taskNetwork;
  let eks: EksSettings | undefined;
  if (fields.eks !== undefined) {
    if (taskNetwork !== undefined) throw new Error("taskNetwork applies only to ECS.");
    if (identity.provider === "cognito") throw new Error("EKS requires a GitHub or external OIDC identity.");
    const options = record(fields.eks, "eks", ["version", "adminPrincipalArn", "publicApiCidrs", "assumeAdminRole"]);
    const cidrs = options.publicApiCidrs;
    if (!Array.isArray(cidrs) || cidrs.length === 0 || !cidrs.every((cidr: unknown) => {
      if (typeof cidr !== "string") return false;
      const parts = cidr.split("/");
      return parts.length === 2 && isIPv4(parts[0]) && /^(?:[1-9]|[12]\d|3[0-2])$/.test(parts[1]);
    })) {
      throw new Error("Provide restricted IPv4 CIDRs for the EKS public API endpoint.");
    }
    if (options.assumeAdminRole !== undefined && typeof options.assumeAdminRole !== "boolean") {
      throw new Error("assumeAdminRole must be a boolean.");
    }
    eks = {
      version: field(options.version, "EKS Kubernetes version", /^1\.\d{2}$/),
      adminPrincipalArn: field(options.adminPrincipalArn, "EKS IAM principal ARN", iamPrincipalArn),
      publicApiCidrs: cidrs as string[],
      assumeAdminRole: options.assumeAdminRole === true,
    };
    if (eks.assumeAdminRole && !iamRoleArn.test(eks.adminPrincipalArn)) {
      throw new Error("Supply an IAM role to assume for Kubernetes access.");
    }
  } else if (taskNetwork !== "private" && taskNetwork !== "public") {
    throw new Error("Choose private or public taskNetwork for ECS.");
  }
  const backup = fields.backup === undefined ? undefined : record(fields.backup, "backup", ["planId", "roleArn"]);
  return {
    stackName, hostname, image, dns: dnsConfig, identity, eks,
    taskNetwork: taskNetwork === "private" || taskNetwork === "public" ? taskNetwork : undefined,
    alarmTopicArn: optional(fields.alarmTopicArn, "SNS alarm topic ARN", topicArn),
    backup: backup && {
      planId: field(backup.planId, "AWS Backup plan ID", /^[0-9a-f-]{36}$/),
      roleArn: field(backup.roleArn, "AWS Backup role ARN", iamRoleArn),
    },
  };
}

export function requireLocalArn(arn: string, account: string, region: string) {
  const [, , service, arnRegion, arnAccount] = arn.split(":");
  if (region !== arnRegion || account !== arnAccount) {
    throw new Error(`The ${service} resource must be in the deployment account and region.`);
  }
}
