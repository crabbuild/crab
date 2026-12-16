import { useMemo, useState } from "react";
import {
  ArrowLeftIcon,
  DownloadIcon,
  FileCodeIcon,
  FileJsonIcon,
  HardDriveIcon,
  PackageIcon,
  RotateCcwIcon,
  TagIcon,
  TerminalIcon,
  Trash2Icon,
  AlertTriangleIcon,
} from "lucide-react";
import { RelativeTime } from "@/components/discussion/time";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "@/components/ui/table";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { useRequest } from "@/lib/api";
import { formatBytes } from "@/lib/format";
import {
  buildInstallCommand,
  ecosystemInfo,
  mutatePackage,
  registryHostFromLocation,
  shortDigest,
  visibilityLabel,
  type PackageAssetView,
  type PackageDetailResponse,
  type PackageVersionDetailView,
  type RegistryRecord,
} from "./api";
import { CopyButton } from "./copy-button";
import { IntegrationDialog } from "./integration-dialog";

function parseMetadata(raw: string | null): Record<string, unknown> {
  if (!raw) return {};
  try {
    const parsed: unknown = JSON.parse(raw);
    return parsed && typeof parsed === "object" && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : {};
  } catch {
    return {};
  }
}

function summarizePackageXet(assets: PackageAssetView[]) {
  let totalBytes = 0;
  let xetAssets = 0;
  let totalChunks = 0;
  let uniqueXorbs = 0;
  let packedBytes = 0;
  for (const a of assets) {
    totalBytes += a.size;
    if (a.storage_kind === "xet") {
      xetAssets += 1;
      if (a.xet_recipe) {
        totalChunks += a.xet_recipe.chunk_count;
        uniqueXorbs += a.xet_recipe.unique_xorbs;
        packedBytes += a.xet_recipe.packed_bytes;
      }
    }
  }
  return { totalBytes, xetAssets, totalChunks, uniqueXorbs, packedBytes };
}

export function PackageInspector({
  registry,
  packageName,
  selectedVersion,
  csrf,
  owner,
  initialSubtab = "assets",
  onBack,
  onSelectVersion,
  onChangeSubtab,
  onManageTokens,
}: {
  registry: RegistryRecord;
  packageName: string;
  selectedVersion?: string;
  csrf: string;
  owner: boolean;
  initialSubtab?: string;
  onBack: () => void;
  onSelectVersion: (version: string, subtab?: string) => void;
  onChangeSubtab: (subtab: string) => void;
  onManageTokens?: () => void;
}) {
  const [rev, setRev] = useState(0);
  const [integrateOpen, setIntegrateOpen] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string>();
  const [tagName, setTagName] = useState("latest");
  const [tagTargetVersion, setTagTargetVersion] = useState("");
  const [yankReason, setYankReason] = useState("");

  const activeSubtab = ["assets", "metadata", "versions", "raw"].includes(
    initialSubtab,
  )
    ? initialSubtab
    : "assets";

  const detailUrl = `/api/package-registries/${encodeURIComponent(registry.id)}/packages/detail?package=${encodeURIComponent(packageName)}&include_deleted=true`;
  const detailState = useRequest<PackageDetailResponse>(
    detailUrl,
    undefined,
    undefined,
    { revision: rev },
  );

  const host = registryHostFromLocation();
  const eco = ecosystemInfo(registry.ecosystem);

  const currentTagRevision = useMemo(() => {
    const trimmed = tagName.trim();
    if (!trimmed || !detailState.data) return 0;
    return detailState.data.tags.find((t) => t.tag === trimmed)?.revision ?? 0;
  }, [tagName, detailState.data]);

  async function assignTag(event: React.FormEvent, fallbackVer: string) {
    event.preventDefault();
    const t = tagName.trim();
    const target = (tagTargetVersion || fallbackVer).trim();
    if (!t || !target) return;
    setActionBusy(true);
    setActionError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/packages/tags`,
        "PUT",
        {
          package: packageName,
          tag: t,
          target_version: target,
          expected_revision: currentTagRevision,
        },
      );
      setRev((v) => v + 1);
    } catch (error) {
      setActionError(
        error instanceof Error ? error.message : "Failed to update tag",
      );
    } finally {
      setActionBusy(false);
    }
  }

  async function toggleYank(version: string, nextYanked: boolean) {
    setActionBusy(true);
    setActionError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/packages/yank`,
        "POST",
        {
          package: packageName,
          version,
          yanked: nextYanked,
          reason: nextYanked ? yankReason.trim() || undefined : undefined,
        },
      );
      setYankReason("");
      setRev((v) => v + 1);
    } catch (error) {
      setActionError(
        error instanceof Error ? error.message : "Failed to update yank status",
      );
    } finally {
      setActionBusy(false);
    }
  }

  async function softDeleteVersion(version: string) {
    setActionBusy(true);
    setActionError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/packages/versions?package=${encodeURIComponent(packageName)}&version=${encodeURIComponent(version)}`,
        "DELETE",
      );
      setRev((v) => v + 1);
    } catch (error) {
      setActionError(
        error instanceof Error ? error.message : "Failed to delete version",
      );
    } finally {
      setActionBusy(false);
    }
  }

  async function restoreVersion(version: string) {
    setActionBusy(true);
    setActionError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/packages/versions/restore?package=${encodeURIComponent(packageName)}&version=${encodeURIComponent(version)}`,
        "POST",
      );
      setRev((v) => v + 1);
    } catch (error) {
      setActionError(
        error instanceof Error ? error.message : "Failed to restore version",
      );
    } finally {
      setActionBusy(false);
    }
  }

  return (
    <Result state={detailState} timingLabel="Package details">
      {(detail) => {
        const currentVer: PackageVersionDetailView | null =
          detail.versions.find((v) => v.record.version === selectedVersion) ??
          detail.versions[0] ??
          null;
        const activeVersion = currentVer?.record.version ?? "1.0.0";
        const xetStats = summarizePackageXet(currentVer?.assets ?? []);
        const meta = parseMetadata(currentVer?.record.metadata_json ?? null);
        const installCmd = buildInstallCommand({
          ecosystem: registry.ecosystem,
          host,
          owner: registry.owner,
          registrySlug: registry.slug,
          packageName: detail.package,
          displayName: detail.display_name,
          version: activeVersion,
          filename: currentVer?.assets[0]?.filename,
        });

        const depsEntries: [string, string][] = (() => {
          const npmDeps = meta.dependencies;
          if (
            npmDeps &&
            typeof npmDeps === "object" &&
            !Array.isArray(npmDeps)
          ) {
            return Object.entries(npmDeps as Record<string, unknown>).map(
              ([k, v]) => [k, String(v)],
            );
          }
          const reqDist = meta.requires_dist;
          if (Array.isArray(reqDist)) {
            return reqDist.map((item, idx) => [
              `dep #${idx + 1}`,
              String(item),
            ]);
          }
          const cargoDeps = meta.deps;
          if (Array.isArray(cargoDeps)) {
            return cargoDeps.map((item) => {
              const obj = item as Record<string, unknown>;
              return [String(obj.name ?? "dep"), String(obj.req ?? "*")];
            });
          }
          const nugetGroups = meta.dependencyGroups;
          if (Array.isArray(nugetGroups)) {
            return nugetGroups.flatMap((group) => {
              const { targetFramework, dependencies } = group as {
                targetFramework?: string;
                dependencies?: { id: string; range?: string }[];
              };
              return (dependencies ?? []).map((dep): [string, string] => [
                dep.id,
                `${dep.range ?? "*"}${targetFramework ? ` (${targetFramework})` : ""}`,
              ]);
            });
          }
          return [];
        })();

        return (
          <div className="grid gap-5">
            <div className="flex flex-wrap items-start justify-between gap-3 rounded-xl border bg-card p-4">
              <div className="grid min-w-0 gap-1.5">
                <div className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                  <Button
                    type="button"
                    size="xs"
                    variant="ghost"
                    onClick={onBack}
                    className="-ml-2"
                  >
                    <ArrowLeftIcon />
                    Packages
                  </Button>
                  <span>/</span>
                  <span className="font-mono">
                    {registry.owner}/{registry.slug}
                  </span>
                  <Badge variant="secondary" className="font-mono">
                    {eco.shortLabel}
                  </Badge>
                  <Badge variant="outline">
                    {visibilityLabel(registry.visibility)}
                  </Badge>
                </div>
                <div className="flex flex-wrap items-center gap-2">
                  <h2 className="m-0 font-mono text-lg font-semibold wrap-anywhere">
                    {detail.display_name || detail.package}
                  </h2>
                  <Badge variant="secondary" className="font-mono">
                    v{activeVersion}
                  </Badge>
                  {currentVer?.record.yanked && (
                    <Badge variant="warning">Yanked</Badge>
                  )}
                  {currentVer?.record.deleted_at_ms !== null && (
                    <Badge variant="destructive">Soft-Deleted</Badge>
                  )}
                </div>
                {currentVer?.record.summary && (
                  <p className="m-0 text-sm text-muted-foreground">
                    {currentVer.record.summary}
                  </p>
                )}
                <div className="flex flex-wrap items-center gap-2 font-mono text-xs text-muted-foreground">
                  <span className="truncate">{installCmd}</span>
                  <CopyButton
                    value={installCmd}
                    label="Copy install"
                    size="xs"
                  />
                </div>
              </div>

              <div className="flex flex-wrap items-center gap-2">
                {detail.versions.length > 1 && (
                  <div className="flex flex-wrap gap-1">
                    {detail.versions.slice(0, 4).map((v) => (
                      <Button
                        key={v.record.version}
                        type="button"
                        size="xs"
                        variant={
                          v.record.version === activeVersion
                            ? "secondary"
                            : "outline"
                        }
                        onClick={() =>
                          onSelectVersion(v.record.version, activeSubtab)
                        }
                      >
                        v{v.record.version}
                      </Button>
                    ))}
                  </div>
                )}
                <Button
                  type="button"
                  size="sm"
                  onClick={() => setIntegrateOpen(true)}
                >
                  <TerminalIcon />
                  Integrate
                </Button>
              </div>
            </div>

            <IntegrationDialog
              open={integrateOpen}
              onOpenChange={setIntegrateOpen}
              ecosystem={registry.ecosystem}
              owner={registry.owner}
              registrySlug={registry.slug}
              packageName={detail.package}
              version={activeVersion}
              onManageTokens={onManageTokens}
            />

            <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
              <Card size="sm">
                <CardHeader>
                  <CardDescription>Version Assets</CardDescription>
                  <CardTitle className="font-mono text-xl">
                    {formatBytes(xetStats.totalBytes)}
                  </CardTitle>
                </CardHeader>
                <CardContent className="text-xs text-muted-foreground">
                  {currentVer?.assets.length ?? 0} files in v{activeVersion}
                </CardContent>
              </Card>

              <Card size="sm">
                <CardHeader>
                  <CardDescription>Xet Chunk Engine</CardDescription>
                  <CardTitle className="text-xl">
                    {xetStats.xetAssets > 0
                      ? `${xetStats.totalChunks.toLocaleString()} chunks`
                      : "Whole storage"}
                  </CardTitle>
                </CardHeader>
                <CardContent className="text-xs text-muted-foreground">
                  {xetStats.xetAssets > 0
                    ? `${xetStats.xetAssets} Xet assets · ${xetStats.uniqueXorbs} XORBs`
                    : "Files below 16 MiB Xet CDC threshold"}
                </CardContent>
              </Card>

              <Card size="sm">
                <CardHeader>
                  <CardDescription>Published Versions</CardDescription>
                  <CardTitle className="text-xl">
                    {detail.versions.length}
                  </CardTitle>
                </CardHeader>
                <CardContent className="text-xs text-muted-foreground">
                  {detail.versions.filter((v) => v.record.yanked).length} yanked
                  ·{" "}
                  {
                    detail.versions.filter(
                      (v) => v.record.deleted_at_ms !== null,
                    ).length
                  }{" "}
                  deleted
                </CardContent>
              </Card>

              <Card size="sm">
                <CardHeader>
                  <CardDescription>Channels / Tags</CardDescription>
                  <CardTitle className="text-xl">
                    {detail.tags.length}
                  </CardTitle>
                </CardHeader>
                <CardContent className="flex flex-wrap gap-1">
                  {detail.tags.length > 0 ? (
                    detail.tags.map((t) => (
                      <Badge
                        key={t.tag}
                        variant="outline"
                        className="font-mono"
                      >
                        {t.tag}: {t.version}
                      </Badge>
                    ))
                  ) : (
                    <span className="text-xs text-muted-foreground">
                      No tags assigned
                    </span>
                  )}
                </CardContent>
              </Card>
            </div>

            {actionError && (
              <p
                role="alert"
                className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
              >
                {actionError}
              </p>
            )}

            <Tabs
              value={activeSubtab}
              onValueChange={onChangeSubtab}
              className="min-w-0"
            >
              <TabsList
                variant="line"
                className="w-full justify-start border-b pb-1"
              >
                <TabsTrigger value="assets">
                  <HardDriveIcon />
                  Files & Checksums ({currentVer?.assets.length ?? 0})
                </TabsTrigger>
                <TabsTrigger value="metadata">
                  <FileCodeIcon />
                  Metadata & Dependencies
                </TabsTrigger>
                <TabsTrigger value="versions">
                  <TagIcon />
                  Versions & Tags ({detail.versions.length})
                </TabsTrigger>
                <TabsTrigger value="raw">
                  <FileJsonIcon />
                  Raw Metadata
                </TabsTrigger>
              </TabsList>

              <TabsContent value="assets" className="mt-4 grid gap-4">
                {!currentVer || currentVer.assets.length === 0 ? (
                  <Card>
                    <CardContent className="py-8 text-center text-sm text-muted-foreground">
                      No files attached to v{activeVersion}.
                    </CardContent>
                  </Card>
                ) : (
                  <div className="grid gap-3">
                    {currentVer.assets.map((asset) => (
                      <Card key={asset.filename} size="sm">
                        <CardHeader className="border-b">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div className="flex flex-wrap items-center gap-2">
                              <PackageIcon className="size-4 text-muted-foreground" />
                              <CardTitle className="font-mono text-sm">
                                {asset.filename}
                              </CardTitle>
                              <Badge variant="outline" className="font-mono">
                                {formatBytes(asset.size)}
                              </Badge>
                              {asset.storage_kind === "xet" && (
                                <Badge variant="success">Xet CDC</Badge>
                              )}
                            </div>
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              asChild
                            >
                              <a
                                href={asset.download_path}
                                download={asset.filename}
                              >
                                <DownloadIcon />
                                Download
                              </a>
                            </Button>
                          </div>
                          <CardDescription className="font-mono text-xs">
                            {asset.media_type} · {asset.download_path}
                          </CardDescription>
                        </CardHeader>
                        <CardContent className="grid gap-2 text-xs">
                          <div className="flex items-center justify-between gap-2 rounded-md border bg-muted/25 px-2.5 py-1.5 font-mono">
                            <span className="truncate">
                              <strong className="text-muted-foreground">
                                SHA-256:{" "}
                              </strong>
                              {asset.digest}
                            </span>
                            <CopyButton
                              value={asset.digest}
                              size="icon-xs"
                              variant="ghost"
                              label="Copy SHA-256"
                            />
                          </div>
                          {asset.sha512_sri && (
                            <div className="flex items-center justify-between gap-2 rounded-md border bg-muted/25 px-2.5 py-1.5 font-mono">
                              <span className="truncate">
                                <strong className="text-muted-foreground">
                                  Integrity (SRI):{" "}
                                </strong>
                                {asset.sha512_sri}
                              </span>
                              <CopyButton
                                value={asset.sha512_sri}
                                size="icon-xs"
                                variant="ghost"
                                label="Copy SRI"
                              />
                            </div>
                          )}
                          <div className="flex flex-wrap gap-4 font-mono text-muted-foreground">
                            {asset.sha1 && <span>SHA-1: {asset.sha1}</span>}
                            {asset.md5 && <span>MD5: {asset.md5}</span>}
                          </div>
                          {asset.xet_recipe && (
                            <div className="rounded-md border border-success/40 bg-success/10 px-3 py-2 font-mono text-xs text-foreground">
                              Xet Recipe v{asset.xet_recipe.version}:{" "}
                              {asset.xet_recipe.chunk_count.toLocaleString()}{" "}
                              CDC chunks · {asset.xet_recipe.unique_xorbs}{" "}
                              unique XORBs ·{" "}
                              {formatBytes(asset.xet_recipe.packed_bytes)}{" "}
                              packed
                            </div>
                          )}
                        </CardContent>
                      </Card>
                    ))}
                  </div>
                )}
              </TabsContent>

              <TabsContent value="metadata" className="mt-4 grid gap-4">
                <Card>
                  <CardHeader className="border-b">
                    <CardTitle className="text-sm">Package Metadata</CardTitle>
                  </CardHeader>
                  <CardContent className="grid gap-3 text-sm sm:grid-cols-2">
                    <div>
                      <div className="text-xs font-semibold text-muted-foreground">
                        Author / Publisher
                      </div>
                      <div className="mt-1 font-mono text-xs">
                        {currentVer?.record.author ||
                          currentVer?.record.published_by ||
                          "Unspecified"}
                      </div>
                    </div>
                    <div>
                      <div className="text-xs font-semibold text-muted-foreground">
                        License
                      </div>
                      <div className="mt-1 font-mono text-xs">
                        {currentVer?.record.license ?? "Unspecified"}
                      </div>
                    </div>
                    <div>
                      <div className="text-xs font-semibold text-muted-foreground">
                        Homepage
                      </div>
                      <div className="mt-1 font-mono text-xs break-all">
                        {currentVer?.record.homepage ?? "None"}
                      </div>
                    </div>
                    <div>
                      <div className="text-xs font-semibold text-muted-foreground">
                        Publication ID
                      </div>
                      <div className="mt-1 font-mono text-xs">
                        {currentVer?.record.publication_id ?? "-"}
                      </div>
                    </div>
                    {typeof meta.requires_python === "string" && (
                      <div>
                        <div className="text-xs font-semibold text-muted-foreground">
                          Requires Python
                        </div>
                        <div className="mt-1 font-mono text-xs">
                          {meta.requires_python}
                        </div>
                      </div>
                    )}
                  </CardContent>
                </Card>

                <Card>
                  <CardHeader className="border-b">
                    <CardTitle className="text-sm">
                      Declared Dependencies ({depsEntries.length})
                    </CardTitle>
                  </CardHeader>
                  <CardContent className="p-0">
                    {depsEntries.length === 0 ? (
                      <p className="m-0 p-6 text-center text-xs text-muted-foreground">
                        No dependencies declared for v{activeVersion}.
                      </p>
                    ) : (
                      <Table>
                        <TableBody>
                          {depsEntries.map(([name, spec]) => (
                            <TableRow key={`${name}-${spec}`}>
                              <TableCell className="w-1/3 font-mono text-xs font-semibold">
                                {name}
                              </TableCell>
                              <TableCell className="font-mono text-xs text-muted-foreground">
                                {spec}
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    )}
                  </CardContent>
                </Card>

                {currentVer?.record.description && (
                  <Card>
                    <CardHeader className="border-b">
                      <CardTitle className="text-sm">
                        Description / README
                      </CardTitle>
                    </CardHeader>
                    <CardContent>
                      <pre className="m-0 max-h-80 overflow-auto text-xs leading-relaxed whitespace-pre-wrap text-foreground">
                        {currentVer.record.description}
                      </pre>
                    </CardContent>
                  </Card>
                )}
              </TabsContent>

              <TabsContent value="versions" className="mt-4 grid gap-4">
                {owner && (
                  <Card size="sm">
                    <CardHeader>
                      <CardTitle className="text-sm">
                        Tags, Dist-Tags & Yank Policy
                      </CardTitle>
                      <CardDescription>
                        Promote a version tag with optimistic CAS or mark a
                        version as yanked/deprecated for resolvers.
                      </CardDescription>
                    </CardHeader>
                    <CardContent className="grid gap-4">
                      <form
                        onSubmit={(e) => assignTag(e, activeVersion)}
                        className="grid items-end gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1fr)_auto]"
                      >
                        <div className="grid gap-1.5">
                          <Label htmlFor="pkg-tag-name">Tag / Channel</Label>
                          <Input
                            id="pkg-tag-name"
                            value={tagName}
                            onChange={(e) => setTagName(e.target.value)}
                            disabled={actionBusy}
                          />
                        </div>
                        <div className="grid gap-1.5">
                          <Label htmlFor="pkg-tag-ver">Target version</Label>
                          <Input
                            id="pkg-tag-ver"
                            placeholder={activeVersion}
                            value={tagTargetVersion}
                            onChange={(e) =>
                              setTagTargetVersion(e.target.value)
                            }
                            disabled={actionBusy}
                          />
                        </div>
                        <Button
                          type="submit"
                          disabled={actionBusy || !tagName.trim()}
                        >
                          Set Tag (rev {currentTagRevision})
                        </Button>
                      </form>

                      {currentVer &&
                        currentVer.record.deleted_at_ms === null && (
                          <div className="flex flex-wrap items-center gap-2 border-t pt-3">
                            <Input
                              value={yankReason}
                              onChange={(e) => setYankReason(e.target.value)}
                              placeholder="Optional yank / deprecation reason..."
                              className="max-w-sm"
                              disabled={actionBusy}
                            />
                            <Button
                              type="button"
                              size="sm"
                              variant="outline"
                              disabled={actionBusy}
                              onClick={() =>
                                toggleYank(
                                  currentVer.record.version,
                                  !currentVer.record.yanked,
                                )
                              }
                            >
                              <AlertTriangleIcon />
                              {currentVer.record.yanked
                                ? `Unyank v${currentVer.record.version}`
                                : `Yank v${currentVer.record.version}`}
                            </Button>
                          </div>
                        )}
                    </CardContent>
                  </Card>
                )}

                <Card className="gap-0 py-0">
                  <Table>
                    <TableHeader>
                      <TableRow>
                        <TableHead>Version</TableHead>
                        <TableHead>Tags</TableHead>
                        <TableHead>Files</TableHead>
                        <TableHead>Published</TableHead>
                        <TableHead className="text-right">Actions</TableHead>
                      </TableRow>
                    </TableHeader>
                    <TableBody>
                      {detail.versions.map((ver) => {
                        const isDeleted = ver.record.deleted_at_ms !== null;
                        return (
                          <TableRow key={ver.record.version}>
                            <TableCell className="font-mono text-xs">
                              <div className="flex items-center gap-1.5">
                                <button
                                  type="button"
                                  className="font-semibold underline-offset-2 hover:underline"
                                  onClick={() =>
                                    onSelectVersion(
                                      ver.record.version,
                                      "assets",
                                    )
                                  }
                                >
                                  v{ver.record.version}
                                </button>
                                {ver.record.yanked && (
                                  <Badge variant="warning">Yanked</Badge>
                                )}
                                {isDeleted && (
                                  <Badge variant="destructive">Deleted</Badge>
                                )}
                              </div>
                            </TableCell>
                            <TableCell>
                              <div className="flex flex-wrap gap-1">
                                {ver.tags.map((t) => (
                                  <Badge
                                    key={t.tag}
                                    variant="secondary"
                                    className="font-mono"
                                  >
                                    {t.tag}
                                  </Badge>
                                ))}
                              </div>
                            </TableCell>
                            <TableCell className="font-mono text-xs text-muted-foreground">
                              {ver.assets.length} files (
                              {shortDigest(
                                ver.assets[0]?.digest ?? "sha256:0",
                                8,
                              )}
                              )
                            </TableCell>
                            <TableCell className="text-xs text-muted-foreground">
                              <RelativeTime value={ver.record.created_at_ms} />
                            </TableCell>
                            <TableCell className="text-right">
                              <div className="inline-flex items-center gap-1">
                                {owner && !isDeleted && (
                                  <>
                                    <Button
                                      type="button"
                                      size="xs"
                                      variant="outline"
                                      onClick={() =>
                                        setTagTargetVersion(ver.record.version)
                                      }
                                    >
                                      Tag
                                    </Button>
                                    <Button
                                      type="button"
                                      size="xs"
                                      variant="ghost"
                                      disabled={actionBusy}
                                      onClick={() =>
                                        softDeleteVersion(ver.record.version)
                                      }
                                    >
                                      <Trash2Icon />
                                    </Button>
                                  </>
                                )}
                                {owner && isDeleted && (
                                  <Button
                                    type="button"
                                    size="xs"
                                    variant="outline"
                                    disabled={actionBusy}
                                    onClick={() =>
                                      restoreVersion(ver.record.version)
                                    }
                                  >
                                    <RotateCcwIcon />
                                    Restore
                                  </Button>
                                )}
                              </div>
                            </TableCell>
                          </TableRow>
                        );
                      })}
                    </TableBody>
                  </Table>
                </Card>

                {detail.tag_history.length > 0 && (
                  <Card>
                    <CardHeader className="border-b">
                      <CardTitle className="text-sm">
                        Tag Audit History
                      </CardTitle>
                    </CardHeader>
                    <CardContent className="p-0">
                      <Table>
                        <TableBody>
                          {detail.tag_history.map((item) => (
                            <TableRow key={item.id}>
                              <TableCell className="font-mono text-xs font-semibold">
                                {item.tag}
                              </TableCell>
                              <TableCell className="font-mono text-xs text-muted-foreground">
                                {item.previous_version ?? "none"} →{" "}
                                {item.new_version ?? "deleted"}
                              </TableCell>
                              <TableCell className="text-xs text-muted-foreground">
                                <RelativeTime value={item.created_at_ms} />
                              </TableCell>
                            </TableRow>
                          ))}
                        </TableBody>
                      </Table>
                    </CardContent>
                  </Card>
                )}
              </TabsContent>

              <TabsContent value="raw" className="mt-4">
                <Card>
                  <CardHeader className="border-b">
                    <div className="flex items-center justify-between gap-2">
                      <CardTitle className="text-sm">
                        Version Metadata JSON (v{activeVersion})
                      </CardTitle>
                      <CopyButton
                        value={JSON.stringify(meta, null, 2)}
                        label="Copy JSON"
                        size="xs"
                      />
                    </div>
                  </CardHeader>
                  <CardContent>
                    <pre className="m-0 max-h-96 overflow-auto rounded-lg border bg-muted/30 p-3 font-mono text-xs leading-relaxed">
                      {JSON.stringify(meta, null, 2)}
                    </pre>
                  </CardContent>
                </Card>
              </TabsContent>
            </Tabs>
          </div>
        );
      }}
    </Result>
  );
}
