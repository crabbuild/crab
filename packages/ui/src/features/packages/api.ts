import type { Organization } from "@/lib/contracts";
import { organizationHref } from "@/lib/organization-route";

export type RegistryVisibility = "private" | "internal" | "public";

export interface RegistryRoute {
  owner: string;
  slug: string;
  registry_id: string;
  ecosystem: string;
  state: "reserved" | "active" | "retiring" | "retired";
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
  writes_paused: boolean;
  short_lived_writers: boolean;
  quota_bytes: number;
  stored_bytes: number;
  retired: boolean;
  created_at_ms: number;
  updated_at_ms: number;
  retention: RetentionPolicy | null;
}

/** Keeps each package's newest `keep_latest` versions and removes older ones
 * published at least `delete_after_days` days ago (0 means any age). */
export interface RetentionPolicy {
  delete_after_days: number;
  keep_latest: number;
}

export interface RetentionCandidate {
  package: string;
  version: string;
  created_at_ms: number;
  size: number;
}

export interface RetentionPreview {
  policy: RetentionPolicy | null;
  versions: RetentionCandidate[];
  total: number;
  total_size: number;
  truncated: boolean;
}

export interface RetentionApplied {
  removed: number;
  more: boolean;
}

/** Parses the retention form, or returns null when a field is out of the
 * range the server accepts. */
export function retentionRules(
  days: string,
  keep: string,
): RetentionPolicy | null {
  const whole = (value: string, min: number, max: number) => {
    const parsed = /^\d+$/.test(value.trim()) ? Number(value) : NaN;
    return parsed >= min && parsed <= max ? parsed : null;
  };
  const delete_after_days = whole(days, 0, 3650);
  const keep_latest = whole(keep, 1, 1000);
  return delete_after_days === null || keep_latest === null
    ? null
    : { delete_after_days, keep_latest };
}

export interface RegistrySampleItem {
  name: string;
  reference: string | null;
  size_bytes: number;
  updated_at_ms: number;
}

export interface RegistryUsageSummary {
  package_count: number;
  version_count: number;
  asset_count: number;
  total_size_bytes: number;
  latest_updated_at_ms: number | null;
  sample_items: RegistrySampleItem[];
}

export interface RegistriesResponse {
  items: RegistryRoute[];
  next_slug: string | null;
  registries: RegistryRecord[];
  stats?: Record<string, RegistryUsageSummary>;
}

export function registryPageUrl(
  url: string,
  ecosystem?: PackageEcosystem,
  prefix?: string,
  after?: string,
) {
  const params = new URLSearchParams({ limit: "12", include_usage: "false" });
  if (ecosystem) params.set("ecosystem", ecosystem);
  if (prefix) params.set("prefix", prefix);
  if (after) params.set("after", after);
  return `${url}?${params}`;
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
  summaries: ImageSummary[];
  total: number | null;
  more: boolean;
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

export type PackageEcosystem =
  | "oci"
  | "npm"
  | "pypi"
  | "cargo"
  | "maven"
  | "nuget"
  | "rubygems"
  | "generic";

export interface EcosystemInfo {
  id: PackageEcosystem;
  label: string;
  shortLabel: string;
  defaultSlug: string;
  description: string;
}

export const ECOSYSTEM_LIST: EcosystemInfo[] = [
  {
    id: "oci",
    label: "OCI / Docker Containers",
    shortLabel: "OCI",
    defaultSlug: "containers",
    description: "Docker, Buildx multi-arch images, Helm OCI & ORAS referrers",
  },
  {
    id: "pypi",
    label: "Python / PyPI",
    shortLabel: "PyPI",
    defaultSlug: "python",
    description: "Twine / uv publish, PEP 503 HTML & PEP 691 JSON Simple API",
  },
  {
    id: "npm",
    label: "JavaScript / npm",
    shortLabel: "npm",
    defaultSlug: "npm",
    description:
      "Scoped @org/pkg & unscoped tarballs, dist-tags & SRI integrity",
  },
  {
    id: "cargo",
    label: "Rust / Cargo",
    shortLabel: "Cargo",
    defaultSlug: "crates",
    description:
      "Cargo sparse index (v2), crate publish, download & yank/unyank",
  },
  {
    id: "maven",
    label: "Java / Maven & Gradle",
    shortLabel: "Maven",
    defaultSlug: "maven",
    description:
      "POM/JAR artifacts, auto-generated checksums & maven-metadata.xml",
  },
  {
    id: "nuget",
    label: ".NET / NuGet",
    shortLabel: "NuGet",
    defaultSlug: "nuget",
    description:
      "dotnet nuget push & unlist, V3 restore, registrations & search",
  },
  {
    id: "rubygems",
    label: "Ruby / RubyGems",
    shortLabel: "RubyGems",
    defaultSlug: "gems",
    description: "gem push & yank, Bundler compact index & gem install",
  },
  {
    id: "generic",
    label: "Generic Artifacts",
    shortLabel: "Generic",
    defaultSlug: "releases",
    description: "Versioned tarballs, models & release binaries via HTTP/curl",
  },
];

export function isPackageEcosystem(value: string): value is PackageEcosystem {
  return ECOSYSTEM_LIST.some((item) => item.id === value);
}

export function ecosystemInfo(ecosystem: string): EcosystemInfo {
  return (
    ECOSYSTEM_LIST.find((item) => item.id === ecosystem) ?? {
      id: "generic",
      label: ecosystem.toUpperCase(),
      shortLabel: ecosystem.toUpperCase(),
      defaultSlug: ecosystem,
      description: "Organization package registry",
    }
  );
}

export interface PackageTagView {
  tag: string;
  version: string;
  revision: number;
  updated_by: string;
  updated_at_ms: number;
}

export interface PackageTagHistoryEntry {
  id: number;
  tag: string;
  previous_version: string | null;
  new_version: string | null;
  actor: string;
  created_at_ms: number;
}

export interface PackageSummary {
  package: string;
  display_name: string;
  latest_version: string | null;
  version_count: number;
  asset_count: number;
  total_size_bytes: number;
  summary: string;
  license: string | null;
  tags: PackageTagView[];
  updated_at_ms: number;
}

/** One page of a registry's packages, in name order. */
export interface PackagesListResponse {
  packages: PackageSummary[];
  total: number | null;
  more: boolean;
}

export interface PackageVersionRecord {
  package: string;
  version: string;
  display_name: string;
  publication_id: string;
  summary: string;
  description: string;
  license: string | null;
  author: string | null;
  homepage: string | null;
  metadata_json: string | null;
  yanked: boolean;
  yank_reason: string | null;
  deleted_at_ms: number | null;
  published_by: string;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface PackageAssetView {
  package: string;
  version: string;
  filename: string;
  digest: string;
  sha1: string | null;
  sha512_sri: string | null;
  md5: string | null;
  media_type: string;
  size: number;
  asset_metadata_json: string | null;
  created_at_ms: number;
  storage_kind: BlobStorageKind;
  xet_recipe: XetRecipeSummary | null;
  download_path: string;
  browser_download_path: string;
}

export interface PackageFilePage {
  files: PackageAssetView[];
  more: boolean;
}

export interface PackageVersionSummary {
  version: string;
  yanked: boolean;
  deleted_at_ms: number | null;
  created_at_ms: number;
  asset_count: number;
  /** The digest of the version's first file by name. */
  digest: string | null;
}

/** Versions newest first; `more` is set while older ones remain. */
export interface PackageVersionPage {
  versions: PackageVersionSummary[];
  more: boolean;
}

/** One version with the first page of its files, and counts over every
 * version of the package, deleted ones included. */
export interface PackageDetailResponse {
  registry: RegistryRecord;
  package: string;
  display_name: string;
  version: PackageVersionRecord;
  asset_count: number;
  total_size_bytes: number;
  files: PackageFilePage;
  version_count: number;
  yanked_count: number;
  deleted_count: number;
  tags: PackageTagView[];
  tag_history: PackageTagHistoryEntry[];
}

export interface TokensResponse {
  more: boolean;
  tokens: TokenSummary[];
}

export interface CreatedRegistryToken {
  summary: TokenSummary;
  secret: string;
}

export interface PackagesRouteParams {
  ecosystem?: PackageEcosystem;
  registry?: string;
  image?: string;
  ref?: string;
  pkg?: string;
  ver?: string;
  view?: "catalog" | "tokens" | "settings" | "deleted";
  subtab?: string;
}

export function packagesHref(
  organization: Organization,
  params: PackagesRouteParams = {},
) {
  const query = new URLSearchParams();
  query.set("tab", "packages");
  if (params.ecosystem) query.set("ecosystem", params.ecosystem);
  if (params.registry) query.set("registry", params.registry);
  if (params.image) query.set("image", params.image);
  if (params.ref) query.set("ref", params.ref);
  if (params.pkg) query.set("pkg", params.pkg);
  if (params.ver) query.set("ver", params.ver);
  if (params.view && params.view !== "catalog") query.set("view", params.view);
  if (params.subtab) query.set("subtab", params.subtab);
  return organizationHref(organization, `?${query.toString()}`);
}

export function parsePackagesRouteState(url: URL): PackagesRouteParams {
  const rawEco = url.searchParams.get("ecosystem");
  const ecosystem = rawEco && isPackageEcosystem(rawEco) ? rawEco : undefined;
  const registry = url.searchParams.get("registry") ?? undefined;
  const image = url.searchParams.get("image") ?? undefined;
  const ref = url.searchParams.get("ref") ?? undefined;
  const pkg = url.searchParams.get("pkg") ?? undefined;
  const ver = url.searchParams.get("ver") ?? undefined;
  const rawView = url.searchParams.get("view");
  const view =
    rawView === "settings" || rawView === "tokens" || rawView === "deleted"
      ? rawView
      : "catalog";
  const subtab = url.searchParams.get("subtab") ?? undefined;
  return { ecosystem, registry, image, ref, pkg, ver, view, subtab };
}

function registryOrigin(host: string) {
  if (typeof window !== "undefined" && window.location.host === host) {
    return window.location.origin;
  }
  return /^(localhost|127\.0\.0\.1|\[::1\])(:\d+)?$/.test(host)
    ? `http://${host}`
    : `https://${host}`;
}

export function ecosystemEndpointDisplay(
  ecosystem: string,
  host: string,
  owner: string,
  slug: string,
) {
  const origin = registryOrigin(host);
  if (ecosystem === "oci") return `${host}/${owner}/${slug}`;
  const base = `${origin}/pkg/${owner}/${slug}/${ecosystem}`;
  if (ecosystem === "cargo") return `sparse+${base}/index/`;
  if (ecosystem === "pypi") return `${base}/simple/`;
  if (ecosystem === "nuget") return `${base}/v3/index.json`;
  if (ecosystem === "rubygems") return `${base}/`;
  return base;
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

/** Helm stores each chart as an OCI artifact with this config media type. */
const HELM_CHART_CONFIG = "application/vnd.cncf.helm.config.v1+json";

export function isHelmChart(manifest?: ManifestRecord | null) {
  return manifest?.artifact_type === HELM_CHART_CONFIG;
}

export interface IntegrationSnippets {
  repoPath: string;
  imageRef: string;
  dockerLogin: string;
  dockerBuildPush: string;
  dockerPull: string;
  helmLogin: string;
  helmPush: string;
  helmPull: string;
  helmInstall: string;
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
  tokenPlaceholder = "$CRAB_PKG_TOKEN",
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
  // Helm pushes a chart into the repository above its name and tags it with
  // the chart version, writing SemVer build metadata's "+" as "_". Without a
  // version, Helm takes the newest chart.
  const chart = targetImage.split("/").pop() || targetImage;
  const chartVersion =
    reference.startsWith("sha256:") || reference === "latest"
      ? null
      : reference.replace(/_/g, "+");
  const chartRef = chartVersion
    ? `oci://${repoPath} --version ${chartVersion}`
    : `oci://${reference === "latest" ? repoPath : imageRef}`;
  const plainHttp = registryOrigin(host).startsWith("http://")
    ? " --plain-http"
    : "";

  return {
    repoPath,
    imageRef,
    dockerLogin: `echo "${tokenPlaceholder}" | docker login ${host} -u crab --password-stdin`,
    dockerBuildPush: [
      `docker build -t ${repoPath}:${reference.startsWith("sha256:") ? "latest" : reference} .`,
      `docker push ${repoPath}:${reference.startsWith("sha256:") ? "latest" : reference}`,
    ].join("\n"),
    dockerPull: `docker pull ${imageRef}`,
    helmLogin: `echo "${tokenPlaceholder}" | helm registry login ${host} -u crab --password-stdin${plainHttp}`,
    helmPush: [
      `helm package ./${chart}`,
      `helm push ${chart}-${chartVersion ?? "0.1.0"}.tgz oci://${repoPath.slice(0, -chart.length - 1)}${plainHttp}`,
    ].join("\n"),
    helmPull: `helm pull ${chartRef}${plainHttp}`,
    helmInstall: `helm install ${chart} ${chartRef}${plainHttp}`,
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
      `  --docker-password="${tokenPlaceholder}"`,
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

export function buildInstallCommand({
  ecosystem,
  host,
  owner,
  registrySlug,
  packageName,
  displayName,
  version,
  filename,
  visibility,
}: {
  ecosystem: string;
  host: string;
  owner: string;
  registrySlug: string;
  packageName: string;
  /** The package's own spelling, where its registry key is normalized. */
  displayName?: string | null;
  version?: string | null;
  filename?: string | null;
  visibility?: RegistryVisibility;
}) {
  const origin = registryOrigin(host);
  const base = `${origin}/pkg/${owner}/${registrySlug}/${ecosystem}`;
  switch (ecosystem) {
    case "pypi":
      return version
        ? `pip install --index-url ${base}/simple/ ${packageName}==${version}`
        : `pip install --index-url ${base}/simple/ ${packageName}`;
    case "npm":
      return version
        ? `npm install ${packageName}@${version} --registry=${base}`
        : `npm install ${packageName} --registry=${base}`;
    case "cargo":
      return version
        ? `cargo add ${packageName}@${version} --registry crab-${registrySlug}`
        : `cargo add ${packageName} --registry crab-${registrySlug}`;
    case "maven": {
      const [group = "com.example", artifact = packageName] =
        packageName.split(":");
      return `implementation("${group}:${artifact}:${version ?? "1.0.0"}")`;
    }
    case "nuget": {
      // dotnet writes the id as typed into the project's PackageReference.
      const id = displayName || packageName;
      return version
        ? `dotnet add package ${id} --version ${version} --source ${base}/v3/index.json`
        : `dotnet add package ${id} --source ${base}/v3/index.json`;
    }
    case "rubygems": {
      // A platform gem's version is stored as VERSION-PLATFORM; gem install
      // takes the gem version alone and picks the platform itself.
      const gemVersion = version?.split("-")[0];
      return gemVersion
        ? `gem install ${packageName} -v ${gemVersion} --source ${base}/`
        : `gem install ${packageName} --source ${base}/`;
    }
    default: {
      if (!version || !filename) return null;
      const path = [packageName, version, filename]
        .map(encodeURIComponent)
        .join("/");
      const auth =
        visibility === "public"
          ? ""
          : ' -H "Authorization: Bearer $CRAB_PKG_TOKEN"';
      return `curl -fsS${auth} -O "${base}/${path}"`;
    }
  }
}

export interface EcosystemSnippetTab {
  key: string;
  label: string;
  blocks: { title: string; description?: string; code: string }[];
}

export function buildEcosystemSnippets({
  ecosystem,
  host,
  owner,
  registrySlug,
  packageName,
  filename,
  visibility,
  version = "1.0.0",
}: {
  ecosystem: string;
  host: string;
  owner: string;
  registrySlug: string;
  packageName?: string;
  filename?: string;
  visibility?: RegistryVisibility;
  version?: string;
}): { endpointUrl: string; tabs: EcosystemSnippetTab[] } {
  const origin = registryOrigin(host);
  const base = `${origin}/pkg/${owner}/${registrySlug}/${ecosystem}`;

  if (ecosystem === "pypi") {
    const pkg = packageName || "acme-sdk";
    const index =
      visibility === "public"
        ? `${base}/simple/`
        : `${base.replace("://", "://crab:$CRAB_PKG_TOKEN@")}/simple/`;
    return {
      endpointUrl: `${base}/simple/`,
      tabs: [
        {
          key: "pip",
          label: "pip / uv",
          blocks: [
            {
              title: "Install with pip",
              description:
                "Use a read-scoped token or anonymous access if public.",
              code: `pip install --index-url ${index} ${pkg}==${version}`,
            },
            {
              title: "Install with uv",
              code: `uv pip install --default-index ${index} ${pkg}`,
            },
          ],
        },
        {
          key: "publish",
          label: "Twine / uv publish",
          blocks: [
            {
              title: "Configure ~/.pypirc",
              code: `[distutils]\nindex-servers =\n  crab-${registrySlug}\n\n[crab-${registrySlug}]\nrepository: ${base}/\nusername: crab`,
            },
            {
              title: "Build & Upload Wheels / Source Dist",
              code: `python -m build\nTWINE_PASSWORD="$CRAB_PKG_TOKEN" twine upload -r crab-${registrySlug} dist/*`,
            },
          ],
        },
        {
          key: "gha",
          label: "GitHub Actions",
          blocks: [
            {
              title: "Publish Python Package in CI",
              code: `name: Publish Python Package\non:\n  push:\n    tags: ["v*"]\njobs:\n  publish:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/setup-python@v5\n        with: { python-version: "3.12" }\n      - run: pip install build twine && python -m build\n      - run: twine upload --repository-url ${base}/ -u crab -p "\${{ secrets.CRAB_PKG_TOKEN }}" dist/*`,
            },
          ],
        },
      ],
    };
  }

  if (ecosystem === "npm") {
    const pkg = packageName || `@${owner}/sdk`;
    const scopedRegistry = pkg.startsWith("@")
      ? `${pkg.split("/")[0]}:registry=${base}/\n`
      : "";
    return {
      endpointUrl: base,
      tabs: [
        {
          key: "npm",
          label: ".npmrc & CLI",
          blocks: [
            {
              title: "Configure .npmrc",
              code: `${scopedRegistry}//${host}/pkg/${owner}/${registrySlug}/npm/:_authToken=\${CRAB_PKG_TOKEN}`,
            },
            {
              title: "Install & Publish",
              code: `npm install ${pkg}@${version} --registry=${base}/\nnpm publish --registry=${base}/`,
            },
          ],
        },
        {
          key: "dist-tags",
          label: "Dist-Tags",
          blocks: [
            {
              title: "Promote or Inspect dist-tags",
              code: `npm dist-tag ls ${pkg} --registry=${base}/\nnpm dist-tag add ${pkg}@${version} stable --registry=${base}/`,
            },
          ],
        },
        {
          key: "gha",
          label: "GitHub Actions",
          blocks: [
            {
              title: "Publish npm Package in CI",
              code: `name: Publish npm Package\non:\n  push:\n    tags: ["v*"]\njobs:\n  npm:\n    runs-on: ubuntu-latest\n    steps:\n      - uses: actions/checkout@v4\n      - uses: actions/setup-node@v4\n        with:\n          node-version: "22"\n          registry-url: "${base}/"\n      - run: npm ci && npm publish\n        env:\n          NODE_AUTH_TOKEN: \${{ secrets.CRAB_PKG_TOKEN }}`,
            },
          ],
        },
      ],
    };
  }

  if (ecosystem === "cargo") {
    const crateName = packageName || "acme-core";
    return {
      endpointUrl: `sparse+${base}/index/`,
      tabs: [
        {
          key: "cargo",
          label: "Cargo Config & CLI",
          blocks: [
            {
              title: "Add Registry to .cargo/config.toml",
              // Cargo sends tokens to a registry that requires authentication
              // only through an explicitly configured credential provider.
              code: `[registries.crab-${registrySlug}]\nindex = "sparse+${base}/index/"\ncredential-provider = "cargo:token"`,
            },
            {
              title: "Login, Publish & Add Dependency",
              code: `cargo login --registry crab-${registrySlug} "$CRAB_PKG_TOKEN"\ncargo publish --registry crab-${registrySlug}\ncargo add ${crateName} --registry crab-${registrySlug}`,
            },
          ],
        },
        {
          key: "yank",
          label: "Yank / Unyank",
          blocks: [
            {
              title: "Yank or Unyank a Crate Version",
              code: `cargo yank --registry crab-${registrySlug} --version ${version} ${crateName}\ncargo yank --registry crab-${registrySlug} --undo --version ${version} ${crateName}`,
            },
          ],
        },
      ],
    };
  }

  if (ecosystem === "maven") {
    const [group = `com.${owner}`, artifact = "sdk-core"] = (
      packageName || `com.${owner}:sdk-core`
    ).split(":");
    return {
      endpointUrl: base,
      tabs: [
        {
          key: "gradle",
          label: "Gradle (Kotlin DSL)",
          blocks: [
            {
              title: "Repository & Dependency in build.gradle.kts",
              code: `repositories {\n  maven {\n    url = uri("${base}")\n    credentials {\n      username = "crab"\n      password = System.getenv("CRAB_PKG_TOKEN")\n    }\n  }\n}\n\ndependencies {\n  implementation("${group}:${artifact}:${version}")\n}`,
            },
          ],
        },
        {
          key: "maven",
          label: "Maven settings.xml / pom.xml",
          blocks: [
            {
              title: "settings.xml Server Credentials",
              code: `<server>\n  <id>crab-${registrySlug}</id>\n  <username>crab</username>\n  <password>\${env.CRAB_PKG_TOKEN}</password>\n</server>`,
            },
            {
              title: "pom.xml Repository & Dependency",
              code: `<repositories>\n  <repository>\n    <id>crab-${registrySlug}</id>\n    <url>${base}</url>\n  </repository>\n</repositories>\n\n<dependencies>\n  <dependency>\n    <groupId>${group}</groupId>\n    <artifactId>${artifact}</artifactId>\n    <version>${version}</version>\n  </dependency>\n</dependencies>`,
            },
            {
              title: "pom.xml Distribution Management",
              code: `<distributionManagement>\n  <repository>\n    <id>crab-${registrySlug}</id>\n    <url>${base}</url>\n  </repository>\n</distributionManagement>`,
            },
          ],
        },
      ],
    };
  }

  if (ecosystem === "nuget") {
    const id = packageName || "Acme.Sdk";
    const source = `${base}/v3/index.json`;
    const name = `crab-${registrySlug}`;
    // NuGet refuses a plain HTTP source unless its configuration allows it.
    const insecure = origin.startsWith("http://")
      ? " --allow-insecure-connections"
      : "";
    return {
      endpointUrl: source,
      tabs: [
        {
          key: "dotnet",
          label: "dotnet CLI",
          blocks: [
            {
              title: "Add the Source",
              description:
                "NuGet saves this token in clear text. Use a read token and keep the configuration out of source control.",
              code: `dotnet nuget add source ${source} --name ${name} --username crab --password $CRAB_PKG_TOKEN --store-password-in-clear-text${insecure}`,
            },
            {
              title: "Add a Package",
              code: `dotnet add package ${id} --version ${version} --source ${name}`,
            },
            {
              title: "Pack & Push a Package",
              code: `dotnet pack -c Release -o ./nupkgs\ndotnet nuget push ./nupkgs/${id}.${version}.nupkg --source ${name} --api-key $CRAB_PKG_TOKEN`,
            },
          ],
        },
        {
          key: "unlist",
          label: "Unlist",
          blocks: [
            {
              title: "Unlist a Package Version",
              description:
                "Unlisted versions leave search and dotnet add package; projects that pin them still restore.",
              code: `dotnet nuget delete ${id} ${version} --source ${name} --api-key $CRAB_PKG_TOKEN --non-interactive`,
            },
          ],
        },
      ],
    };
  }

  if (ecosystem === "rubygems") {
    const gem = packageName || "acme_sdk";
    const gemVersion = version.split("-")[0];
    const source =
      visibility === "public"
        ? `${base}/`
        : `${base.replace("://", "://crab:$CRAB_PKG_TOKEN@")}/`;
    return {
      endpointUrl: `${base}/`,
      tabs: [
        {
          key: "bundler",
          label: "Bundler",
          blocks: [
            {
              title: "Add the Source to Your Gemfile",
              code: `source "${base}/" do\n  gem "${gem}", "~> ${gemVersion}"\nend`,
            },
            {
              title: "Store the Token & Install",
              description:
                "Use a read-scoped token or anonymous access if public.",
              code: `bundle config set --global ${base}/ crab:$CRAB_PKG_TOKEN\nbundle install`,
            },
          ],
        },
        {
          key: "gem",
          label: "gem CLI",
          blocks: [
            {
              title: "Build & Push a Gem",
              description: `If gem prompts for sign-in, add the exact URL ${base} as a YAML key in ~/.gem/credentials with a write token as its value. Limit file permissions to 0600.`,
              code: `gem build ${gem}.gemspec\nGEM_HOST_API_KEY=$CRAB_PKG_TOKEN gem push --host ${base} ${gem}-${gemVersion}.gem`,
            },
            {
              title: "Install a Gem",
              code: `gem install ${gem} --clear-sources --source ${source}`,
            },
          ],
        },
        {
          key: "yank",
          label: "Yank",
          blocks: [
            {
              title: "Withdraw a Gem Version",
              description:
                "Yanked versions leave every index and stop downloading.",
              code: `GEM_HOST_API_KEY=$CRAB_PKG_TOKEN gem yank ${gem} -v ${gemVersion} --host ${base}`,
            },
          ],
        },
      ],
    };
  }

  const pkg = packageName || "release-bundle";
  const file = filename || "artifact.tar.gz";
  const path = [pkg, version, file].map(encodeURIComponent).join("/");
  const download = buildInstallCommand({
    ecosystem,
    host,
    owner,
    registrySlug,
    packageName: pkg,
    version,
    filename: file,
    visibility,
  });
  return {
    endpointUrl: base,
    tabs: [
      {
        key: "curl",
        label: "curl",
        blocks: [
          {
            title: "Download artifact",
            description:
              visibility === "public"
                ? "Public downloads need no token."
                : "Set CRAB_PKG_TOKEN to a read token in your environment.",
            code: download ?? "",
          },
          {
            title: "Upload artifact",
            description:
              "Set CRAB_PKG_TOKEN to a write token. Replace ./artifact with your file and choose a new version for changed content.",
            code: `curl -fsS -H "Authorization: Bearer $CRAB_PKG_TOKEN" --upload-file ./artifact "${base}/${path}"`,
          },
        ],
      },
    ],
  };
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
  if (response.status === 204) return undefined;
  if (parsed === null)
    throw new Error(
      "The server did not confirm the change. Refresh before retrying.",
    );
  return parsed as T;
}
