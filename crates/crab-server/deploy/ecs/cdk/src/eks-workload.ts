import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { deploymentUrls, eksWorkload as workload, type Deployment } from "./settings";

type EksIdentity = Exclude<Deployment["identity"], { provider: "cognito" }>;
type Aws = <T>(...args: string[]) => T;
interface Outputs {
  ClusterName: string;
  RepositoryBucket: string;
  TargetGroupArn: string;
  AlbSubnetCidrs: string;
  StateSecretArn: string;
  InitializerName: string;
}
interface Material {
  stateKey: string;
  peerCa: string;
  peerCertificate: string;
  peerPrivateKey: string;
  storageInitialized: "true" | "false";
}

function command(tool: string, args: string[], env: NodeJS.ProcessEnv, input?: string, sensitive = false) {
  try {
    return execFileSync(tool, args, {
      encoding: "utf8", input, env, timeout: 1_300_000, maxBuffer: 4 * 1024 * 1024,
      stdio: [input === undefined ? "ignore" : "pipe", "pipe", sensitive ? "pipe" : "inherit"],
    });
  } catch {
    throw new Error(`${tool} ${args[0]} failed. Check access and the deployment events.`);
  }
}

function issuer(identity: EksIdentity) {
  return identity.provider === "github" ? "https://github.com" : identity.issuer;
}

export function helmValues(
  settings: Deployment & { identity: EksIdentity }, region: string, outputs: Outputs,
  providerVersions: ReadonlyArray<readonly [arn: string, version: string]> = [],
) {
  const { identity } = settings;
  const [repository, digest] = settings.image.split("@");
  return {
    fullnameOverride: workload.service,
    // Crab reads credentials at startup. Version IDs trigger a rollout without
    // making any credential values part of the pod template or Helm history.
    rolloutToken: providerVersions.length
      ? createHash("sha256").update(JSON.stringify(providerVersions)).digest("hex") : undefined,
    image: { repository, digest },
    config: {
      storageUrl: `s3://${outputs.RepositoryBucket}/${workload.prefix}`,
      auth: {
        provider: identity.provider, issuer: issuer(identity), clientId: identity.clientId,
        publicUrl: deploymentUrls(settings.hostname).origin,
      },
    },
    serviceAccount: { name: workload.service },
    secrets: {
      existingSecret: "crab-auth",
      oidcClientSecretKey: identity.clientSecret ? "oidc-client-secret" : "",
      scimTokenKey: identity.provider === "oidc" && identity.scimToken ? "scim-token" : "",
    },
    cells: { existingSecret: "crab-peers", tlsServerName: workload.peerName },
    nodeSelector: { "kubernetes.io/arch": "amd64" },
    extraEnv: ["AWS_REGION", "AWS_DEFAULT_REGION"].map((name) => ({ name, value: region })),
    networkPolicy: { publicIngressFrom: outputs.AlbSubnetCidrs.split(",").map((cidr) => ({ ipBlock: { cidr } })) },
    topologySpreadConstraints: [
      { maxSkew: 1, minDomains: 3, topologyKey: "topology.kubernetes.io/zone", whenUnsatisfiable: "DoNotSchedule" },
      { maxSkew: 1, minDomains: 3, topologyKey: "kubernetes.io/hostname", whenUnsatisfiable: "DoNotSchedule" },
    ],
  };
}

export function targetGroupBinding(targetGroupArn: string) {
  return {
    apiVersion: "eks.amazonaws.com/v1", kind: "TargetGroupBinding", metadata: { name: workload.service },
    spec: { targetGroupARN: targetGroupArn, targetType: "ip", serviceRef: { name: workload.service, port: 80 } },
  };
}

const chart = join(__dirname, "../../../helm/crab-server");

export function checkEksTools() {
  command("kubectl", ["version", "--client"], process.env);
  command("helm", ["version", "--short"], process.env);
}

function stackOutputs(aws: Aws, stackName: string): Outputs {
  const result = aws<{ Stacks: [{ Outputs: { OutputKey: string; OutputValue: string }[] }] }>(
    "cloudformation", "describe-stacks", "--stack-name", stackName,
  );
  const outputs = Object.fromEntries(result.Stacks[0].Outputs.map(({ OutputKey, OutputValue }) => [OutputKey, OutputValue]));
  for (const key of ["ClusterName", "RepositoryBucket", "TargetGroupArn", "AlbSubnetCidrs", "StateSecretArn", "InitializerName"]) {
    if (!outputs[key]) throw new Error(`Missing EKS stack output ${key}.`);
  }
  return outputs as unknown as Outputs;
}

export async function deployEksWorkload(settings: Deployment, region: string, aws: Aws, kubeProfile?: string) {
  if (!settings.eks || settings.identity.provider === "cognito") throw new Error("EKS requires cluster settings and external identity.");
  const { identity } = settings;
  const outputs = stackOutputs(aws, settings.stackName);
  const directory = mkdtempSync(join(tmpdir(), "crab-eks-"));
  const env = { ...process.env, AWS_REGION: region, AWS_DEFAULT_REGION: region, KUBECONFIG: join(directory, "config") };
  const kubectl = (args: string[], input?: string, secret = false) => command("kubectl", args, env, input, secret);
  const namespaced = (args: string[], input?: string, secret = false) =>
    kubectl(["--namespace", workload.namespace, ...args], input, secret);
  const apply = (object: object, secret = false) =>
    namespaced(["apply", "--server-side", "--field-manager", "crab-cdk", "-f", "-"], JSON.stringify(object), secret);
  const helm = (args: string[], input?: string) => command("helm", ["--namespace", workload.namespace, ...args], env, input);

  try {
    const kubeconfig = ["eks", "update-kubeconfig", "--region", region, "--name", outputs.ClusterName, "--kubeconfig", env.KUBECONFIG];
    if (kubeProfile) kubeconfig.push("--profile", kubeProfile);
    if (settings.eks.assumeAdminRole) kubeconfig.push("--role-arn", settings.eks.adminPrincipalArn);
    command("aws", kubeconfig, env);
    kubectl(["apply", "--server-side", "--field-manager", "crab-cdk", "-f", "-"], JSON.stringify({
      apiVersion: "v1", kind: "Namespace", metadata: {
        name: workload.namespace,
        labels: Object.fromEntries(["enforce", "warn", "audit"].flatMap((mode) => [
          [`pod-security.kubernetes.io/${mode}`, "restricted"],
          [`pod-security.kubernetes.io/${mode}-version`, "v1.29"],
        ])),
      },
    }));
    const existingImage = namespaced(["get", "deployment", workload.service, "--ignore-not-found",
      "-o", "jsonpath={.spec.template.spec.containers[?(@.name=='crab-server')].image}"]);
    if (existingImage && existingImage !== settings.image) {
      throw new Error("Changing the running image requires the coordinated upgrade and restore runbook.");
    }

    const readSecret = (arn: string) => {
      const { SecretString, VersionId } = aws<{ SecretString?: string; VersionId?: string }>(
        "secretsmanager", "get-secret-value", "--secret-id", arn, "--version-stage", "AWSCURRENT",
      );
      if (!SecretString || !VersionId) throw new Error("The referenced Secrets Manager version must contain a nonempty string.");
      return { value: SecretString, version: VersionId };
    };
    const state = JSON.parse(readSecret(outputs.StateSecretArn).value) as Material;
    if (!state.stateKey || !state.peerCa || !state.peerCertificate || !state.peerPrivateKey
      || !["true", "false"].includes(state.storageInitialized)) {
      throw new Error("The stack's auth and peer state is incomplete.");
    }
    const auth: Record<string, string> = { "state-key": state.stateKey };
    const providerVersions: [string, string][] = [];
    const readProviderSecret = (arn: string) => {
      const { value, version } = readSecret(arn);
      providerVersions.push([arn, version]);
      return value;
    };
    if (identity.clientSecret) auth["oidc-client-secret"] = readProviderSecret(identity.clientSecret.arn);
    if (identity.provider === "oidc" && identity.scimToken) auth["scim-token"] = readProviderSecret(identity.scimToken.arn);
    const mountSecret = (name: string, fields: Record<string, string>) => apply({
      apiVersion: "v1", kind: "Secret", metadata: { name },
      // Server-side apply avoids the client-side last-applied annotation.
      data: Object.fromEntries(Object.entries(fields).map(([key, value]) => [key, Buffer.from(value).toString("base64")])),
    }, true);
    mountSecret("crab-auth", auth);
    // The management CLI concatenates the leaf certificate and key as PEM blocks.
    const pem = (value: string) => `${value.trimEnd()}\n`;
    mountSecret("crab-peers", {
      "ca.crt": pem(state.peerCa), "tls.crt": pem(state.peerCertificate), "tls.key": pem(state.peerPrivateKey),
    });

    const readyPods = () => {
      const { items } = JSON.parse(namespaced(["get", "pods", "-l",
        `app.kubernetes.io/instance=${workload.service}`, "-o", "json"])) as {
        items: { metadata: { name: string; deletionTimestamp?: string }; spec: { nodeName: string }; status: {
          podIP?: string; conditions?: { type: string; status: string }[];
        } }[];
      };
      return items.filter(({ metadata, status }) => !metadata.deletionTimestamp
        && status.conditions?.some(({ type, status: value }) => type === "Ready" && value === "True"));
    };
    const values = JSON.stringify(helmValues({ ...settings, identity }, region, outputs, providerVersions));
    console.log(helm(["upgrade", "--install", workload.service, chart, "--values", "-", "--wait", "--timeout", "20m"], values));
    const ready = readyPods();
    const readyNodes = new Set(ready.map((pod) => pod.spec.nodeName));
    const nodes = JSON.parse(kubectl(["get", "nodes", "-o", "json"])) as {
      items: { metadata: { name: string; labels: Record<string, string> } }[];
    };
    const zones = new Set(nodes.items.filter((node) => readyNodes.has(node.metadata.name))
      .map((node) => node.metadata.labels["topology.kubernetes.io/zone"]).filter(Boolean));
    if (ready.length < 3 || readyNodes.size < 3 || zones.size < 3) {
      throw new Error("Expected at least three ready Crab replicas in distinct Availability Zones.");
    }

    const run = (pod: string, args: string[], input?: string) => namespaced([
      "exec", ...(input !== undefined ? ["--stdin"] : []), pod, "--",
      "crab-server", "--config", "/etc/crab/http-server/server.toml", ...args,
    ], input);
    if (state.storageInitialized === "false") {
      const node = ready[0].metadata.name;
      run(node, ["cells", "initialize-directory"]);
      run(node, ["cells", "prepare-security-audit"]);
      run(node, ["accounts", "prepare-security-audit"]);
      run(node, ["accounts", "prepare-credentials"]);
      const organization = identity.organization;
      run(node, ["cells", "bootstrap-organization", "--organization", organization.id, "--input-file", "/dev/stdin"],
        JSON.stringify({ owner: { issuer: issuer(identity), subject: organization.ownerSubject }, name: organization.name, handle: organization.handle }));
    }
    for (const pod of ready) run(pod.metadata.name, ["team-preflight"]);
    console.log(helm(["test", workload.service, "--timeout", "5m"]));

    const receipt = aws<{ FunctionError?: string }>("lambda", "invoke",
      "--function-name", outputs.InitializerName, "--cli-binary-format", "raw-in-base64-out", "--payload",
      JSON.stringify({ RequestType: "Create", ResourceProperties: { Operation: "finalize", SecretArn: outputs.StateSecretArn } }), "/dev/null");
    if (receipt.FunctionError) throw new Error("Crab initialization could not be committed.");
    apply(targetGroupBinding(outputs.TargetGroupArn));

    for (let attempt = 0; attempt < 60; attempt++) {
      const health = aws<{ TargetHealthDescriptions: { Target: { Id: string }; TargetHealth: { State: string } }[] }>(
        "elbv2", "describe-target-health", "--target-group-arn", outputs.TargetGroupArn);
      const healthy = new Set(health.TargetHealthDescriptions
        .filter(({ TargetHealth }) => TargetHealth.State === "healthy").map(({ Target }) => Target.Id));
      // A replaced pod may still appear healthy until the ALB observes its removal.
      if (healthy.size >= 3 && readyPods().filter(({ status }) => status.podIP && healthy.has(status.podIP)).length >= 3) {
        console.log(`Crab's EKS targets are healthy. ${deploymentUrls(settings.hostname).origin}`);
        return;
      }
      await delay(10_000);
    }
    throw new Error("Three ready Crab pods did not become healthy ALB targets. Inspect the EKS TargetGroupBinding and ALB target health.");
  } finally {
    rmSync(directory, { recursive: true, force: true });
  }
}
