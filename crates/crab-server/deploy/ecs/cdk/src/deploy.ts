import { execFileSync, spawnSync } from "node:child_process";
import { Resolver, resolve4, resolveCaa, resolveNs } from "node:dns/promises";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { checkAmazonCaa, checkMailZone } from "./dns";
import { checkEksTools, deployEksWorkload } from "./eks-workload";
import { checkDiscovery, runCli } from "./onboarding";
import { waitForMail } from "./verify-mail";
import { loadDeployment, managedMail, privateEcrImage, requireLocalArn, type Deployment } from "./settings";

function aws<T>(region: string, ...args: string[]): T {
  try {
    return JSON.parse(execFileSync("aws", ["--region", region, ...args, "--output", "json", "--no-cli-pager"], {
      encoding: "utf8", stdio: ["ignore", "pipe", "pipe"], timeout: 30_000,
    })) as T;
  } catch {
    throw new Error(`AWS ${args.slice(0, 2).join(" ")} failed. Check the selected AWS profile, region, resource, and permissions.`);
  }
}

function covers(hostname: string, domain: string) {
  return domain === hostname || (domain.startsWith("*.") && domain.slice(2) === hostname.split(".").slice(1).join("."));
}

async function publicZone(region: string, id: string, expectedName?: string) {
  const { HostedZone, DelegationSet } = aws<{
    HostedZone: { Name: string; Config?: { PrivateZone?: boolean } };
    DelegationSet?: { NameServers: string[] };
  }>(region, "route53", "get-hosted-zone", "--id", id);
  const zone = HostedZone.Name.toLowerCase().replace(/\.$/, "");
  if ((expectedName && zone !== expectedName) || HostedZone.Config?.PrivateZone || !DelegationSet) {
    throw new Error("The hosted zone ID must identify the configured public Route 53 zone.");
  }
  const normalize = (names: string[]) => names.map((name) => name.toLowerCase().replace(/\.$/, "")).sort().join(",");
  if (normalize(DelegationSet.NameServers) !== normalize(await resolveNs(zone))) {
    throw new Error(`Public DNS must delegate ${zone} to the Route 53 name servers before deployment.`);
  }
  return { zone, servers: DelegationSet.NameServers };
}

async function preflight(settings: Deployment, account: string, region: string) {
  const { dns, identity, hostname, alarmTopicArn, backup, eks } = settings;
  const image = privateEcrImage(settings.image);
  if (image) {
    if (image.account !== account || image.region !== region) {
      throw new Error("Use a private ECR image in the deployment account and region.");
    }
    // Check before creating infrastructure so a missing image cannot leave a
    // new deployment waiting for tasks or pods that will never start.
    const { images } = aws<{ images?: { imageId?: { imageDigest?: string } }[] }>(region,
      "ecr", "batch-get-image", "--repository-name", image.repository, "--image-ids", `imageDigest=${image.digest}`);
    if (!images?.some(({ imageId }) => imageId?.imageDigest === image.digest)) {
      throw new Error("The pinned image digest is unavailable in the configured private ECR repository.");
    }
  }
  if (eks) {
    requireLocalArn(eks.adminPrincipalArn, account, "");
    const { AvailabilityZones } = aws<{ AvailabilityZones: unknown[] }>(
      region, "ec2", "describe-availability-zones", "--filters", "Name=state,Values=available", "Name=zone-type,Values=availability-zone",
    );
    if (AvailabilityZones.length < 3) throw new Error("EKS needs three available Availability Zones.");
    const versions = aws<{ clusterVersions: { clusterVersion: string; versionStatus: string }[] }>(
      region, "eks", "describe-cluster-versions", "--cluster-versions", eks.version,
    );
    if (!versions.clusterVersions.some(({ clusterVersion, versionStatus }) => clusterVersion === eks.version && versionStatus === "STANDARD_SUPPORT")) {
      throw new Error("Choose an EKS Kubernetes version in standard support.");
    }
  }
  if (dns.hostedZoneId) {
    const { zone, servers } = await publicZone(region, dns.hostedZoneId, dns.hostedZoneName);
    if (!dns.certificateArn) {
      // Query the delegated zone directly so a recently corrected CAA record
      // does not fail preflight due to a recursive resolver's negative cache.
      const authority = new Resolver({ timeout: 2500, tries: 2 });
      authority.setServers((await Promise.all(servers.map((server) => resolve4(server)))).flat());
      await checkAmazonCaa(hostname, (name) => name === zone || name.endsWith(`.${zone}`)
        ? authority.resolveCaa(name) : resolveCaa(name));
    }
  }
  if (dns.certificateArn) {
    requireLocalArn(dns.certificateArn, account, region);
    const { Certificate } = aws<{
      Certificate: { Status: string; DomainName: string; SubjectAlternativeNames?: string[]; NotAfter: string | number };
    }>(region, "acm", "describe-certificate", "--certificate-arn", dns.certificateArn);
    const expires = typeof Certificate.NotAfter === "number" ? Certificate.NotAfter * 1000 : Date.parse(Certificate.NotAfter);
    if (Certificate.Status !== "ISSUED" || !(expires > Date.now())
      || ![Certificate.DomainName, ...(Certificate.SubjectAlternativeNames ?? [])].some((domain) => covers(hostname, domain))) {
      throw new Error("The ACM certificate must be issued, unexpired, and cover the configured hostname.");
    }
  }
  if (alarmTopicArn) {
    requireLocalArn(alarmTopicArn, account, region);
    aws(region, "sns", "get-topic-attributes", "--topic-arn", alarmTopicArn);
  }
  if (backup) {
    requireLocalArn(backup.roleArn, account, "");
    aws(region, "backup", "get-backup-plan", "--backup-plan-id", backup.planId);
    if (aws<{ ResourceTypeOptInPreference: Record<string, boolean> }>(region, "backup", "describe-region-settings").ResourceTypeOptInPreference.S3 !== true) {
      throw new Error("Enable S3 in the regional AWS Backup service opt-in settings.");
    }
  }
  if (identity.provider === "cognito" && identity.ses) {
    const { fromEmail, verifiedDomain, hostedZoneId } = identity.ses;
    if (hostedZoneId) {
      const zone = hostedZoneId === dns.hostedZoneId ? dns.hostedZoneName : (await publicZone(region, hostedZoneId)).zone;
      await checkMailZone(verifiedDomain, zone);
    } else {
      const sender = aws<{ VerifiedForSendingStatus: boolean }>(
        region, "sesv2", "get-email-identity", "--email-identity", verifiedDomain ?? fromEmail,
      );
      if (!sender.VerifiedForSendingStatus) throw new Error("Verify the SES sender in the deployment region before deploying.");
    }
    const ses = aws<{ SendingEnabled: boolean; ProductionAccessEnabled: boolean }>(region, "sesv2", "get-account");
    if (!ses.SendingEnabled) throw new Error("SES sending is disabled in the deployment region.");
    if (!ses.ProductionAccessEnabled) {
      console.warn("SES is in the sandbox. Verify test recipients or request production access before onboarding users.");
    }
  }
  const clientVersion = identity.provider !== "cognito" && identity.clientSecret
    ? checkSecret(identity.clientSecret, account, region) : undefined;
  let scimVersion: string | undefined;
  if (identity.provider === "oidc") {
    await checkDiscovery(identity.issuer);
    if (identity.scimToken) scimVersion = checkSecret(identity.scimToken, account, region);
  }
  return { clientVersion, scimVersion };
}

function checkSecret(secretRef: { arn: string; kmsKeyArn?: string }, account: string, region: string) {
  const { arn, kmsKeyArn } = secretRef;
  requireLocalArn(arn, account, region);
  const secret = aws<{ DeletedDate?: string; KmsKeyId?: string; VersionIdsToStages?: Record<string, string[]> }>(
    region, "secretsmanager", "describe-secret", "--secret-id", arn,
  );
  const current = Object.entries(secret.VersionIdsToStages ?? {}).find(([, stages]) => stages.includes("AWSCURRENT"));
  if (secret.DeletedDate || !current) {
    throw new Error("Provide an active Secrets Manager secret with an AWSCURRENT version.");
  }
  if (secret.KmsKeyId || kmsKeyArn) {
    if (!secret.KmsKeyId || !kmsKeyArn) {
      throw new Error("The secret reference must include its customer-managed KMS key ARN, when configured.");
    }
    requireLocalArn(kmsKeyArn, account, region);
    const { KeyMetadata } = aws<{ KeyMetadata: { Arn: string; Enabled: boolean } }>(
      region, "kms", "describe-key", "--key-id", secret.KmsKeyId,
    );
    if (KeyMetadata.Arn !== kmsKeyArn || !KeyMetadata.Enabled) {
      throw new Error("The supplied KMS key must be active and match the key that encrypts the secret.");
    }
  }
  return current[0];
}

void runCli(async () => {
  const { values } = parseArgs({ options: {
    config: { type: "string" },
    region: { type: "string" },
    "preflight-only": { type: "boolean" },
    "kube-profile": { type: "string" },
    "require-approval": { type: "string" },
  } });
  if (!values.config || !values.region) throw new Error("Provide --config and --region.");
  const approval = values["require-approval"];
  if (approval && !["never", "broadening", "destructive", "any-change"].includes(approval)) {
    throw new Error("Choose never, broadening, destructive, or any-change for --require-approval.");
  }
  const config = resolve(values.config);
  const settings = loadDeployment(config);
  const kubeProfile = values["kube-profile"];
  if (kubeProfile && !settings.eks) throw new Error("The Kubernetes profile is specific to EKS.");
  type Caller = { Account: string; Arn: string };
  const caller = aws<Caller>(values.region, "sts", "get-caller-identity");
  if (settings.eks) {
    const operator = kubeProfile
      ? aws<Caller>(values.region, "sts", "get-caller-identity", "--profile", kubeProfile)
      : caller;
    if (operator.Arn.endsWith(":root")) {
      throw new Error("Supply a non-root --kube-profile for EKS. Account root credentials cannot authenticate to Kubernetes or assume the operator role.");
    }
    if (operator.Account !== caller.Account) {
      throw new Error("Use a Kubernetes AWS CLI profile in the deployment account.");
    }
  }
  const { clientVersion, scimVersion } = await preflight(settings, caller.Account, values.region);
  console.log("Crab deployment preflight passed.");
  if (values["preflight-only"]) return;

  if (settings.eks) checkEksTools();
  const args = ["deploy", "-c", `config=${config}`];
  if (approval) args.push("--require-approval", approval);
  const region = values.region;
  const mail = managedMail(settings);
  // Independent stacks share the checkout. Give every deploy its own CDK assembly.
  const assembly = mkdtempSync(join(tmpdir(), "crab-cdk-"));
  function deploy(...options: string[]) {
    const result = spawnSync(process.execPath, [require.resolve("aws-cdk/bin/cdk"), ...args, ...options, "--output", assembly], {
      stdio: "inherit",
      env: { ...process.env, AWS_REGION: region, AWS_DEFAULT_REGION: region },
    });
    if (result.error) throw result.error;
    process.exitCode = result.status ?? 1;
    return result.status === 0;
  }
  try {
    if (mail) {
      if (!deploy(mail.stackName)) return;
      console.log(`Waiting for SES to verify ${mail.domain} and Easy DKIM in ${region}.`);
      await waitForMail(mail.domain, () => aws(region, "sesv2", "get-email-identity", "--email-identity", mail.domain));
      // Reuse the exact assembly that created the mail records, without redeploying its dependency.
      args.push("--app", assembly, "--exclusively", settings.stackName);
    }
    if (!settings.eks) {
      if (clientVersion) args.push("--parameters", `OAuthCredentialVersion=${clientVersion}`);
      if (scimVersion) args.push("--parameters", `ScimCredentialVersion=${scimVersion}`);
    }
    if (settings.identity.provider === "cognito" && process.env.CRAB_FIRST_USER_EMAIL) {
      args.push("--parameters", `FirstUserEmail=${process.env.CRAB_FIRST_USER_EMAIL}`);
    }
    if (!deploy()) return;
    if (settings.eks) {
      await deployEksWorkload(settings, region, (...args) => aws(region, ...args), kubeProfile);
    }
  } finally {
    rmSync(assembly, { recursive: true, force: true });
  }
});
