import type { Organization } from "@/lib/contracts";
import { organizationHref } from "@/lib/organization-route";

export type RegistryVisibility = "private" | "internal" | "public";

export interface RegistryRoute {
  owner: string;
  slug: string;
  registry_id: string;
  ecosystem: string;
  state: "staging" | "active" | "retiring";
  updated_at_ms: number;
}

export interface RegistryRecord {
  id: string;
  owner: string;
  slug: string;
  ecosystem: string;
  display_name: string;
  description: string;
  visibility: RegistryVisibility;
  storage_generation: number;
  policy_revision: number;
  retired: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface RegistriesResponse {
  items: RegistryRoute[];
  next_slug: string | null;
  registries: RegistryRecord[];
}

export interface TagAliasView {
  tag: string;
  revision: number;
  updated_at_ms: number;
}

export interface ManifestRecord {
  image: string;
  digest: string;
  publication_id: string;
  media_type: string;
  artifact_type: string | null;
  subject_digest: string | null;
  size: number;
  locator_id: string;
  storage_generation: number;
  config_digest: string | null;
  annotations_json: string | null;
  deleted_at_ms: number | null;
  created_at_ms: number;
}

export interface ImageSummary {
  image: string;
  manifest_count: number;
  tag_count: number;
  tags: TagAliasView[];
  latest_manifest: ManifestRecord | null;
  total_size_bytes: number;
  platforms: string[];
  updated_at_ms: number;
}

export interface ImagesResponse {
  images: string[];
  summaries: ImageSummary[];
}

export interface ManifestEdgeInput {
  child_kind: "config" | "layer" | "manifest";
  child_digest: string;
  media_type: string;
  size: number;
  platform_json: string | null;
}

export interface VersionSummary {
  manifest: ManifestRecord;
  tags: TagAliasView[];
  edges: ManifestEdgeInput[];
}

export interface VersionsResponse {
  items: VersionSummary[];
  next_digest: string | null;
}

export type BlobStorageKind = "whole" | "xet";

export interface XetRecipeSummary {
  version: number;
  total_bytes: number;
  chunk_count: number;
  term_count: number;
  unique_xorbs: number;
  packed_bytes: number;
}

export interface InspectPlatformEntry {
  digest: string;
  media_type: string;
  size: number;
  os: string | null;
  architecture: string | null;
  variant: string | null;
  annotations: Record<string, string>;
  present: boolean;
}

export interface InspectHistoryEntry {
  index: number;
  created: string | null;
  created_by: string | null;
  comment: string | null;
  empty_layer: boolean;
  matched_layer_digest: string | null;
}

export interface InspectImageConfig {
  digest: string;
  size: number;
  media_type: string | null;
  architecture: string | null;
  os: string | null;
  variant: string | null;
  author: string | null;
  created: string | null;
  env: string[];
  entrypoint: string[];
  cmd: string[];
  working_dir: string | null;
  user: string | null;
  exposed_ports: string[];
  volumes: string[];
  labels: Record<string, string>;
  history: InspectHistoryEntry[];
  rootfs_diff_ids: string[];
}

export interface InspectLayerView {
  index: number;
  digest: string;
  diff_id: string | null;
  media_type: string;
  size: number;
  annotations: Record<string, string>;
  storage_kind: BlobStorageKind;
  xet_recipe: XetRecipeSummary | null;
  created_by: string | null;
  comment: string | null;
  created: string | null;
}

export interface TagHistoryEntry {
  id: number;
  tag: string;
  previous_digest: string | null;
  new_digest: string | null;
  actor: string;
  created_at_ms: number;
}

export interface InspectResponse {
  registry: RegistryRecord;
  manifest: ManifestRecord;
  resolved_tag: string | null;
  tags: TagAliasView[];
  raw_manifest: unknown;
  is_index: boolean;
  platforms: InspectPlatformEntry[];
  target_manifest: ManifestRecord;
  raw_target_manifest: unknown;
  config: InspectImageConfig | null;
  layers: InspectLayerView[];
  referrers: ManifestRecord[];
  tag_history: TagHistoryEntry[];
}

export type TokenScope = "read" | "write" | "admin";

export interface TokenSummary {
  token_id: string;
  name: string;
  scope: TokenScope;
  created_by: string;
  created_at_ms: number;
  expires_at_ms: number | null;
  revoked_at_ms: number | null;
}

export interface TokensResponse {
  tokens: TokenSummary[];
}

export interface CreatedRegistryToken {
  summary: TokenSummary;
  secret: string;
}

export interface PackagesRouteParams {
  registry?: string;
  image?: string;
  ref?: string;
  view?: "catalog" | "settings";
  subtab?: string;
}

export function packagesHref(
  organization: Organization,
  params: PackagesRouteParams = {},
) {
  const query = new URLSearchParams();
  query.set("tab", "packages");
  if (params.registry) query.set("registry", params.registry);
  if (params.image) query.set("image", params.image);
  if (params.ref) query.set("ref", params.ref);
  if (params.view && params.view !== "catalog") query.set("view", params.view);
  if (params.subtab) query.set("subtab", params.subtab);
  return organizationHref(organization, `?${query.toString()}`);
}

export function parsePackagesRouteState(url: URL): PackagesRouteParams {
  const registry = url.searchParams.get("registry") ?? undefined;
  const image = url.searchParams.get("image") ?? undefined;
  const ref = url.searchParams.get("ref") ?? undefined;
  const rawView = url.searchParams.get("view");
  const view = rawView === "settings" ? "settings" : "catalog";
  const subtab = url.searchParams.get("subtab") ?? undefined;
  return { registry, image, ref, view, subtab };
}

export function shortDigest(digest: string, chars = 12) {
  if (digest.startsWith("sha256:")) {
    return `sha256:${digest.slice(7, 7 + chars)}`;
  }
  return digest.slice(0, chars);
}

export function normalizeDockerInstruction(raw?: string | null) {
  if (!raw) return { kind: "LAYER", command: "Filesystem tar layer" };
  let cleaned = raw.trim();
  if (cleaned.startsWith("/bin/sh -c #(nop)")) {
    cleaned = cleaned.slice("/bin/sh -c #(nop)".length).trim();
  } else if (cleaned.startsWith("/bin/sh -c ")) {
    cleaned = `RUN ${cleaned.slice("/bin/sh -c ".length).trim()}`;
  }
  const match = /^([A-Z]+)\s+([\s\S]*)$/.exec(cleaned);
  if (match) {
    return { kind: match[1], command: cleaned };
  }
  if (cleaned.startsWith("buildkit.")) {
    return { kind: "META", command: cleaned };
  }
  return { kind: "RUN", command: cleaned };
}

export interface XetLayerAggregate {
  totalBytes: number;
  xetLayers: number;
  wholeLayers: number;
  totalChunks: number;
  uniqueXorbs: number;
  totalPackedBytes: number;
  dedupRatioLabel: string;
}

export function summarizeXetLayers(
  layers: InspectLayerView[],
): XetLayerAggregate {
  let totalBytes = 0;
  let xetLayers = 0;
  let wholeLayers = 0;
  let totalChunks = 0;
  let uniqueXorbs = 0;
  let totalPackedBytes = 0;

  for (const layer of layers) {
    totalBytes += layer.size;
    if (layer.storage_kind === "xet") {
      xetLayers += 1;
      if (layer.xet_recipe) {
        totalChunks += layer.xet_recipe.chunk_count;
        uniqueXorbs += layer.xet_recipe.unique_xorbs;
        totalPackedBytes += layer.xet_recipe.packed_bytes;
      }
    } else {
      wholeLayers += 1;
    }
  }

  let dedupRatioLabel = "Whole blob storage";
  if (xetLayers > 0 && totalPackedBytes > 0) {
    const xetLogicalBytes = layers
      .filter((layer) => layer.storage_kind === "xet")
      .reduce((sum, layer) => sum + layer.size, 0);
    const pct = Math.round((1 - totalPackedBytes / xetLogicalBytes) * 100);
    dedupRatioLabel =
      pct > 0
        ? `${pct}% compressed via Xet XORBs`
        : `${totalChunks.toLocaleString()} CDC chunks`;
  } else if (xetLayers > 0) {
    dedupRatioLabel = "Xet chunked storage";
  }

  return {
    totalBytes,
    xetLayers,
    wholeLayers,
    totalChunks,
    uniqueXorbs,
    totalPackedBytes,
    dedupRatioLabel,
  };
}

export function registryHostFromLocation() {
  if (typeof window === "undefined") return "registry.crab.build";
  return window.location.host || "localhost:8788";
}

export interface IntegrationSnippets {
  repoPath: string;
  imageRef: string;
  dockerLogin: string;
  dockerBuildPush: string;
  dockerPull: string;
  githubActions: string;
  kubernetesSecret: string;
  kubernetesPod: string;
  skopeoInspect: string;
  orasAttach: string;
}

export function buildIntegrationSnippets({
  host,
  owner,
  registrySlug,
  image,
  reference = "latest",
  tokenPlaceholder = "<CRAB_PKG_TOKEN>",
}: {
  host: string;
  owner: string;
  registrySlug: string;
  image?: string;
  reference?: string;
  tokenPlaceholder?: string;
}): IntegrationSnippets {
  const targetImage = image || "service";
  const repoPath = `${host}/${owner}/${registrySlug}/${targetImage}`;
  const imageRef = reference.startsWith("sha256:")
    ? `${repoPath}@${reference}`
    : `${repoPath}:${reference}`;

  return {
    repoPath,
    imageRef,
    dockerLogin: `echo "${tokenPlaceholder}" | docker login ${host} -u crab --password-stdin`,
    dockerBuildPush: [
      `docker build -t ${repoPath}:${reference.startsWith("sha256:") ? "latest" : reference} .`,
      `docker push ${repoPath}:${reference.startsWith("sha256:") ? "latest" : reference}`,
    ].join("\n"),
    dockerPull: `docker pull ${imageRef}`,
    githubActions: [
      "name: Publish Container Image",
      "on:",
      "  push:",
      "    branches: [main]",
      "jobs:",
      "  docker:",
      "    runs-on: ubuntu-latest",
      "    steps:",
      "      - uses: actions/checkout@v4",
      "      - uses: docker/login-action@v3",
      "        with:",
      `          registry: ${host}`,
      "          username: crab",
      "          password: ${{ secrets.CRAB_REGISTRY_TOKEN }}",
      "      - uses: docker/build-push-action@v6",
      "        with:",
      "          push: true",
      "          tags: |",
      `            ${repoPath}:latest`,
      `            ${repoPath}:\${{ github.sha }}`,
    ].join("\n"),
    kubernetesSecret: [
      `kubectl create secret docker-registry crab-${registrySlug}-pull \\`,
      `  --docker-server=${host} \\`,
      "  --docker-username=crab \\",
      `  --docker-password='${tokenPlaceholder}'`,
    ].join("\n"),
    kubernetesPod: [
      "apiVersion: apps/v1",
      "kind: Deployment",
      "metadata:",
      `  name: ${targetImage.split("/").pop() || "app"}`,
      "spec:",
      "  template:",
      "    spec:",
      "      imagePullSecrets:",
      `        - name: crab-${registrySlug}-pull`,
      "      containers:",
      `        - name: ${targetImage.split("/").pop() || "app"}`,
      `          image: ${imageRef}`,
    ].join("\n"),
    skopeoInspect: `skopeo inspect --creds "crab:${tokenPlaceholder}" docker://${imageRef}`,
    orasAttach: [
      `oras attach \\`,
      "  --artifact-type application/spdx+json \\",
      `  ${imageRef} \\`,
      "  ./sbom.spdx.json:application/spdx+json",
    ].join("\n"),
  };
}

export function formatPlatform(
  os?: string | null,
  architecture?: string | null,
  variant?: string | null,
) {
  const o = os || "unknown";
  const a = architecture || "unknown";
  return variant ? `${o}/${a}/${variant}` : `${o}/${a}`;
}

export function visibilityLabel(visibility: RegistryVisibility) {
  switch (visibility) {
    case "public":
      return "Public";
    case "internal":
      return "Internal";
    case "private":
      return "Private";
  }
}

export async function mutatePackage<T>(
  csrf: string,
  url: string,
  method: "POST" | "PATCH" | "PUT" | "DELETE",
  body?: unknown,
): Promise<T | undefined> {
  const headers: Record<string, string> = {
    Accept: "application/json",
    "X-CSRF-Token": csrf,
  };
  if (body !== undefined) {
    headers["Content-Type"] = "application/json";
  }
  const response = await fetch(url, {
    method,
    headers,
    body: body !== undefined ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(35_000),
  });
  const text = await response.text();
  let parsed: unknown = null;
  if (text.length > 0) {
    try {
      parsed = JSON.parse(text);
    } catch {
      parsed = null;
    }
  }
  if (!response.ok) {
    const failure = parsed as {
      error?: { message?: string; code?: string };
    } | null;
    throw new Error(
      failure?.error?.message ?? `Request failed (${response.status})`,
    );
  }
  return (parsed ?? undefined) as T | undefined;
}
