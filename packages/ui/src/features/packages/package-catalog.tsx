import { useEffect, useState } from "react";
import {
  PackageIcon,
  SearchIcon,
  TerminalIcon,
  UploadIcon,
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
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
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
import type { Organization } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import {
  buildEcosystemSnippets,
  buildInstallCommand,
  ecosystemInfo,
  registryHostFromLocation,
  type PackageSummary,
  type PackagesListResponse,
  type RegistryRecord,
} from "./api";
import { CopyButton } from "./copy-button";
import { EcosystemIcon, ecosystemProfile } from "./ecosystem-meta";
import { ListError, usePagedList } from "./paged-list";

/** The page of packages after those shown. */
function packagesAfter(url: string, shown: PackageSummary[]) {
  return `${url}&skip=${shown.length}`;
}

function packagePage(reply: PackagesListResponse) {
  return { entries: reply.packages, more: reply.more };
}

export function PackageCatalog({
  organization,
  registry,
  owner,
  csrf,
  onSelectPackage,
  onOpenIntegrate,
}: {
  organization: Organization;
  registry: RegistryRecord;
  owner: boolean;
  csrf: string;
  onSelectPackage: (pkg: string, ver?: string) => void;
  onOpenIntegrate: () => void;
}) {
  const [rev, setRev] = useState(0);
  const [filter, setFilter] = useState("");
  const [uploadOpen, setUploadOpen] = useState(false);
  const [upPkg, setUpPkg] = useState("release-bundle");
  const [upVer, setUpVer] = useState("1.0.0");
  const [upSummary, setUpSummary] = useState("");
  const [upTag, setUpTag] = useState("latest");
  const [upFile, setUpFile] = useState<File | null>(null);
  const [upBusy, setUpBusy] = useState(false);
  const [upError, setUpError] = useState<string>();

  // The registry searches every package, so typing waits for a pause.
  const [search, setSearch] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setSearch(filter.trim()), 250);
    return () => clearTimeout(timer);
  }, [filter]);
  const list = usePagedList(
    `/api/package-registries/${encodeURIComponent(registry.id)}/packages?q=${encodeURIComponent(search)}`,
    rev,
    packagesAfter,
    packagePage,
  );
  // While a search reads, the results before it stay, so the search box
  // keeps its focus.
  const [shown, setShown] = useState<{
    reply: PackagesListResponse;
    entries: PackageSummary[];
  }>();
  if (list.reply && list.reply !== shown?.reply)
    setShown({ reply: list.reply, entries: list.entries });
  // Offsets shift when a package publishes between pages, which can list a
  // package twice.
  const listed = (shown?.entries ?? []).filter(
    (item, index, all) =>
      all.findIndex((other) => other.package === item.package) === index,
  );

  const host = registryHostFromLocation();
  const eco = ecosystemInfo(registry.ecosystem);
  const profile = ecosystemProfile(registry.ecosystem);
  const snippets = buildEcosystemSnippets({
    ecosystem: registry.ecosystem,
    host,
    owner: organization.handle,
    registrySlug: registry.slug,
  });

  function openUploadDialog() {
    setUpPkg(
      registry.ecosystem === "maven"
        ? `com.${organization.handle}:sdk-core`
        : "release-bundle",
    );
    setUploadOpen(true);
  }

  async function submitUpload(event: React.FormEvent) {
    event.preventDefault();
    if (!upFile || !upPkg.trim() || !upVer.trim()) return;
    setUpBusy(true);
    setUpError(undefined);
    try {
      const params = new URLSearchParams({
        package: upPkg.trim(),
        version: upVer.trim(),
        filename: upFile.name,
      });
      if (upSummary.trim()) params.set("summary", upSummary.trim());
      if (upTag.trim()) params.set("tag", upTag.trim());
      const resp = await fetch(
        `/api/package-registries/${encodeURIComponent(registry.id)}/packages/upload?${params.toString()}`,
        {
          method: "PUT",
          headers: {
            "X-CSRF-Token": csrf,
          },
          body: upFile,
        },
      );
      if (!resp.ok) {
        const txt = await resp.text();
        let msg = `Upload failed (${resp.status})`;
        try {
          const parsed = JSON.parse(txt) as { error?: { message?: string } };
          if (parsed?.error?.message) msg = parsed.error.message;
        } catch {
          // ignore
        }
        throw new Error(msg);
      }
      setUploadOpen(false);
      setUpFile(null);
      setRev((v) => v + 1);
    } catch (error) {
      setUpError(error instanceof Error ? error.message : "Upload failed");
    } finally {
      setUpBusy(false);
    }
  }

  return (
    <>
      <Result
        state={{
          loading: !shown && !list.error,
          data: shown && { ...shown.reply, packages: listed },
          error: shown ? undefined : list.error,
          retry: () => setRev((value) => value + 1),
        }}
        timingLabel={`${eco.shortLabel} packages`}
      >
        {({ packages, total }) => {
          if (!search && total === 0) {
            const firstTab = snippets.tabs[0];
            return (
              <Card>
                <CardHeader className="border-b">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div>
                      <CardTitle className="flex items-center gap-2 text-base">
                        <PackageIcon className="size-4 text-muted-foreground" />
                        <span>Publish your first {eco.shortLabel} package</span>
                      </CardTitle>
                      <CardDescription>
                        Endpoint:{" "}
                        <code className="text-xs">{snippets.endpointUrl}</code>
                      </CardDescription>
                    </div>
                    {owner && profile.supportsBrowserUpload && (
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={openUploadDialog}
                      >
                        <UploadIcon />
                        Upload {profile.itemLabel}
                      </Button>
                    )}
                  </div>
                </CardHeader>
                <CardContent className="grid gap-4">
                  {firstTab?.blocks.map((block) => (
                    <div key={block.title} className="grid gap-1.5">
                      <span className="text-xs font-semibold text-muted-foreground">
                        {block.title}
                      </span>
                      <div className="flex items-start gap-2 rounded-lg border bg-muted/30 px-3 py-2 font-mono text-xs">
                        <pre className="m-0 min-w-0 flex-1 overflow-x-auto">
                          {block.code}
                        </pre>
                        <CopyButton value={block.code} label="Copy" size="xs" />
                      </div>
                    </div>
                  ))}
                  <div>
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={onOpenIntegrate}
                    >
                      <TerminalIcon />
                      View All {eco.shortLabel} Setup & CI Snippets
                    </Button>
                  </div>
                </CardContent>
              </Card>
            );
          }

          return (
            <div className="grid gap-4">
              <div className="flex flex-wrap items-center justify-between gap-3">
                <div className="relative min-w-60 flex-1 sm:max-w-md">
                  <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
                  <Input
                    value={filter}
                    onChange={(e) => setFilter(e.target.value)}
                    placeholder={`Search ${eco.shortLabel} ${profile.itemLabelPlural.toLowerCase()}...`}
                    className="pl-8"
                  />
                </div>
                <div className="flex items-center gap-3">
                  <span className="text-xs text-muted-foreground tabular-nums">
                    {packages.length} of {total}{" "}
                    {profile.itemLabelPlural.toLowerCase()}
                  </span>
                  {owner && profile.supportsBrowserUpload && (
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={openUploadDialog}
                    >
                      <UploadIcon />
                      Upload {profile.itemLabel}
                    </Button>
                  )}
                </div>
              </div>

              <Card className="gap-0 py-0">
                <Table>
                  <TableHeader>
                    <TableRow>
                      <TableHead>{profile.itemLabel}</TableHead>
                      <TableHead>
                        {registry.ecosystem === "npm"
                          ? "Latest Dist-Tag"
                          : "Latest Version"}
                      </TableHead>
                      <TableHead>
                        {registry.ecosystem === "npm" ? "Dist-Tags" : "Tags"}
                      </TableHead>
                      <TableHead>License</TableHead>
                      <TableHead>{profile.assetLabelPlural} / Size</TableHead>
                      <TableHead>Updated</TableHead>
                      <TableHead className="text-right">Install</TableHead>
                    </TableRow>
                  </TableHeader>
                  <TableBody>
                    {packages.length === 0 && (
                      <TableRow>
                        <TableCell
                          colSpan={7}
                          className="py-8 text-center text-sm text-muted-foreground"
                        >
                          No {profile.itemLabelPlural.toLowerCase()} match “
                          {search}”.
                        </TableCell>
                      </TableRow>
                    )}
                    {packages.map((item) => {
                      const installCmd = buildInstallCommand({
                        ecosystem: registry.ecosystem,
                        host,
                        owner: organization.handle,
                        registrySlug: registry.slug,
                        packageName: item.package,
                        displayName: item.display_name,
                        version: item.latest_version,
                      });
                      const isMavenCoord =
                        registry.ecosystem === "maven" &&
                        item.package.includes(":");
                      const [mavenGroup, mavenArtifact] = isMavenCoord
                        ? item.package.split(":", 2)
                        : [null, item.display_name || item.package];
                      return (
                        <TableRow key={item.package}>
                          <TableCell>
                            <button
                              type="button"
                              onClick={() =>
                                onSelectPackage(
                                  item.package,
                                  item.latest_version ?? undefined,
                                )
                              }
                              className="flex items-center gap-2 text-left font-mono text-sm font-semibold text-foreground hover:underline"
                            >
                              <span
                                className={`flex size-6 shrink-0 items-center justify-center rounded border ${profile.accentTileClass}`}
                              >
                                <EcosystemIcon
                                  ecosystem={registry.ecosystem}
                                  className="size-3.5"
                                />
                              </span>
                              <span>
                                {mavenGroup ? (
                                  <>
                                    <span className="font-normal text-muted-foreground">
                                      {mavenGroup}:
                                    </span>
                                    <span>{mavenArtifact}</span>
                                  </>
                                ) : (
                                  item.display_name || item.package
                                )}
                              </span>
                            </button>
                            {item.summary && (
                              <div className="mt-0.5 line-clamp-1 max-w-md pl-8 text-xs text-muted-foreground">
                                {item.summary}
                              </div>
                            )}
                          </TableCell>
                          <TableCell className="font-mono text-xs">
                            {item.latest_version ? (
                              <Badge variant="secondary">
                                v{item.latest_version}
                              </Badge>
                            ) : (
                              "-"
                            )}
                          </TableCell>
                          <TableCell>
                            <div className="flex max-w-48 flex-wrap gap-1">
                              {item.tags.slice(0, 3).map((t) => (
                                <Badge
                                  key={t.tag}
                                  variant="outline"
                                  className="font-mono"
                                >
                                  {t.tag}
                                </Badge>
                              ))}
                              {item.tags.length === 0 && (
                                <span className="text-xs text-muted-foreground">
                                  -
                                </span>
                              )}
                            </div>
                          </TableCell>
                          <TableCell className="text-xs text-muted-foreground">
                            {item.license ?? "-"}
                          </TableCell>
                          <TableCell className="font-mono text-xs tabular-nums">
                            {item.asset_count} files ·{" "}
                            {formatBytes(item.total_size_bytes)}
                          </TableCell>
                          <TableCell className="text-xs text-muted-foreground">
                            <RelativeTime value={item.updated_at_ms} />
                          </TableCell>
                          <TableCell className="text-right">
                            <div className="inline-flex items-center gap-1">
                              <CopyButton
                                value={installCmd}
                                size="icon-xs"
                                variant="ghost"
                                label="Copy install command"
                              />
                              <Button
                                type="button"
                                size="xs"
                                variant="outline"
                                onClick={() =>
                                  onSelectPackage(
                                    item.package,
                                    item.latest_version ?? undefined,
                                  )
                                }
                              >
                                Inspect
                              </Button>
                            </div>
                          </TableCell>
                        </TableRow>
                      );
                    })}
                  </TableBody>
                </Table>
              </Card>
              {list.error && <ListError message={list.error} />}
              {list.more && (
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  className="justify-self-start"
                  disabled={list.pending}
                  onClick={list.showMore}
                >
                  {list.pending
                    ? `Loading ${profile.itemLabelPlural.toLowerCase()}…`
                    : `Show more ${profile.itemLabelPlural.toLowerCase()}`}
                </Button>
              )}
            </div>
          );
        }}
      </Result>

      <Dialog open={uploadOpen} onOpenChange={setUploadOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Upload Artifact to {registry.slug}</DialogTitle>
            <DialogDescription>
              Files ≥ 16 MiB are automatically chunked and deduplicated via Xet.
            </DialogDescription>
          </DialogHeader>
          <form onSubmit={submitUpload} className="grid gap-4">
            {upError && (
              <p
                role="alert"
                className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
              >
                {upError}
              </p>
            )}
            <div className="grid gap-1.5">
              <Label htmlFor="up-pkg">Package coordinate</Label>
              <Input
                id="up-pkg"
                value={upPkg}
                onChange={(e) => setUpPkg(e.target.value)}
                disabled={upBusy}
              />
            </div>
            <div className="grid grid-cols-2 gap-3">
              <div className="grid gap-1.5">
                <Label htmlFor="up-ver">Version</Label>
                <Input
                  id="up-ver"
                  value={upVer}
                  onChange={(e) => setUpVer(e.target.value)}
                  disabled={upBusy}
                />
              </div>
              <div className="grid gap-1.5">
                <Label htmlFor="up-tag">Tag (optional)</Label>
                <Input
                  id="up-tag"
                  value={upTag}
                  onChange={(e) => setUpTag(e.target.value)}
                  disabled={upBusy}
                />
              </div>
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="up-sum">Summary</Label>
              <Input
                id="up-sum"
                value={upSummary}
                onChange={(e) => setUpSummary(e.target.value)}
                placeholder="Release artifact description"
                disabled={upBusy}
              />
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="up-file">
                File (max 64 MiB in browser; 256 MiB via CLI)
              </Label>
              <Input
                id="up-file"
                type="file"
                onChange={(e) => setUpFile(e.target.files?.[0] ?? null)}
                disabled={upBusy}
              />
            </div>
            <DialogFooter showCloseButton>
              <Button
                type="submit"
                disabled={upBusy || !upFile || !upPkg.trim() || !upVer.trim()}
              >
                {upBusy ? "Uploading..." : "Upload Artifact"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}
