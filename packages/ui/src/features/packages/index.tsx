import { useEffect, useMemo, useState } from "react";
import {
  BoxIcon,
  ContainerIcon,
  KeyRoundIcon,
  LayersIcon,
  PackageIcon,
  PlusIcon,
  SearchIcon,
  SettingsIcon,
  TerminalIcon,
} from "lucide-react";
import { Result } from "@/components/request/result";
import { RelativeTime } from "@/components/discussion/time";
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
import { navigate, useRequest } from "@/lib/api";
import type { Organization } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import {
  ECOSYSTEM_LIST,
  buildIntegrationSnippets,
  ecosystemInfo,
  mutatePackage,
  packagesHref,
  parsePackagesRouteState,
  registryHostFromLocation,
  shortDigest,
  visibilityLabel,
  type ImageSummary,
  type ImagesResponse,
  type PackageEcosystem,
  type PackagesRouteParams,
  type RegistriesResponse,
  type RegistryRecord,
  type RegistryVisibility,
} from "./api";
import { CopyButton } from "./copy-button";
import { IntegrationDialog } from "./integration-dialog";
import { LayerInspector } from "./layer-inspector";
import { PackageCatalog } from "./package-catalog";
import { PackageInspector } from "./package-inspector";
import { RegistrySettings } from "./registry-settings";

function defaultImageReference(summary: ImageSummary) {
  if (summary.tags.length > 0) return summary.tags[0].tag;
  return summary.latest_manifest?.digest ?? "latest";
}

function ImageCatalog({
  organization,
  registry,
  onSelectImage,
  onOpenIntegrate,
}: {
  organization: Organization;
  registry: RegistryRecord;
  onSelectImage: (image: string, ref: string) => void;
  onOpenIntegrate: () => void;
}) {
  const [filter, setFilter] = useState("");
  const imagesState = useRequest<ImagesResponse>(
    `/api/package-registries/${encodeURIComponent(registry.id)}/images`,
  );
  const host = registryHostFromLocation();
  const quickSnippets = buildIntegrationSnippets({
    host,
    owner: organization.handle,
    registrySlug: registry.slug,
    image: "service",
    reference: "latest",
  });

  return (
    <Result state={imagesState} timingLabel="Container images">
      {({ summaries }) => {
        const needle = filter.trim().toLowerCase();
        const filtered = summaries.filter((item) => {
          if (!needle) return true;
          if (item.image.toLowerCase().includes(needle)) return true;
          return item.tags.some((t) => t.tag.toLowerCase().includes(needle));
        });

        if (summaries.length === 0) {
          return (
            <Card>
              <CardHeader className="border-b">
                <CardTitle className="flex items-center gap-2 text-base">
                  <ContainerIcon className="size-4 text-muted-foreground" />
                  <span>Push your first container image</span>
                </CardTitle>
                <CardDescription>
                  This organization registry is live at{" "}
                  <code className="text-xs">
                    {host}/{organization.handle}/{registry.slug}
                  </code>{" "}
                  with Xet chunk-level deduplication enabled automatically for
                  layers ≥ 16 MiB.
                </CardDescription>
              </CardHeader>
              <CardContent className="grid gap-4">
                <div className="grid gap-1.5">
                  <span className="text-xs font-semibold text-muted-foreground">
                    1. Login with a scoped crab_pkg_ token
                  </span>
                  <div className="flex items-center gap-2 rounded-lg border bg-muted/30 px-3 py-2 font-mono text-xs">
                    <span className="min-w-0 flex-1 overflow-x-auto">
                      {quickSnippets.dockerLogin}
                    </span>
                    <CopyButton
                      value={quickSnippets.dockerLogin}
                      label="Copy"
                      size="xs"
                    />
                  </div>
                </div>
                <div className="grid gap-1.5">
                  <span className="text-xs font-semibold text-muted-foreground">
                    2. Build & Push your image
                  </span>
                  <div className="flex items-start gap-2 rounded-lg border bg-muted/30 px-3 py-2 font-mono text-xs">
                    <pre className="m-0 min-w-0 flex-1 overflow-x-auto">
                      {quickSnippets.dockerBuildPush}
                    </pre>
                    <CopyButton
                      value={quickSnippets.dockerBuildPush}
                      label="Copy"
                      size="xs"
                    />
                  </div>
                </div>
                <div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={onOpenIntegrate}
                  >
                    <TerminalIcon />
                    View CI / Kubernetes / Skopeo Setup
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
                  placeholder="Filter images or tags..."
                  className="pl-8"
                />
              </div>
              <div className="text-xs text-muted-foreground">
                {filtered.length} of {summaries.length} images
              </div>
            </div>

            <Card className="gap-0 py-0">
              <Table>
                <TableHeader>
                  <TableRow>
                    <TableHead>Image Repository</TableHead>
                    <TableHead>Tags</TableHead>
                    <TableHead>Platforms</TableHead>
                    <TableHead>Dedup Size</TableHead>
                    <TableHead>Manifests</TableHead>
                    <TableHead>Updated</TableHead>
                    <TableHead className="text-right">Pull</TableHead>
                  </TableRow>
                </TableHeader>
                <TableBody>
                  {filtered.map((item) => {
                    const defaultRef = defaultImageReference(item);
                    const pullCmd = `docker pull ${host}/${organization.handle}/${registry.slug}/${item.image}${defaultRef.startsWith("sha256:") ? `@${defaultRef}` : `:${defaultRef}`}`;
                    return (
                      <TableRow key={item.image}>
                        <TableCell>
                          <button
                            type="button"
                            onClick={() =>
                              onSelectImage(item.image, defaultRef)
                            }
                            className="flex items-center gap-2 text-left font-mono text-sm font-semibold text-foreground hover:underline"
                          >
                            <LayersIcon className="size-4 shrink-0 text-muted-foreground" />
                            <span>{item.image}</span>
                          </button>
                          {item.latest_manifest && (
                            <div className="mt-0.5 pl-6 font-mono text-xs text-muted-foreground">
                              {shortDigest(item.latest_manifest.digest)}
                            </div>
                          )}
                        </TableCell>
                        <TableCell>
                          <div className="flex max-w-60 flex-wrap gap-1">
                            {item.tags.slice(0, 4).map((t) => (
                              <button
                                key={t.tag}
                                type="button"
                                onClick={() => onSelectImage(item.image, t.tag)}
                              >
                                <Badge
                                  variant="secondary"
                                  className="font-mono"
                                >
                                  {t.tag}
                                </Badge>
                              </button>
                            ))}
                            {item.tag_count > 4 && (
                              <Badge variant="outline">
                                +{item.tag_count - 4}
                              </Badge>
                            )}
                            {item.tag_count === 0 && (
                              <span className="text-xs text-muted-foreground">
                                untagged
                              </span>
                            )}
                          </div>
                        </TableCell>
                        <TableCell>
                          <div className="flex flex-wrap gap-1">
                            {item.platforms.length > 0 ? (
                              item.platforms.map((p) => (
                                <Badge
                                  key={p}
                                  variant="outline"
                                  className="font-mono"
                                >
                                  {p}
                                </Badge>
                              ))
                            ) : (
                              <span className="text-xs text-muted-foreground">
                                single-arch
                              </span>
                            )}
                          </div>
                        </TableCell>
                        <TableCell className="font-mono text-xs">
                          {formatBytes(item.total_size_bytes)}
                        </TableCell>
                        <TableCell className="font-mono text-xs">
                          {item.manifest_count}
                        </TableCell>
                        <TableCell className="text-xs text-muted-foreground">
                          <RelativeTime value={item.updated_at_ms} />
                        </TableCell>
                        <TableCell className="text-right">
                          <div className="inline-flex items-center gap-1">
                            <CopyButton
                              value={pullCmd}
                              size="icon-xs"
                              variant="ghost"
                              label="Copy pull command"
                            />
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              onClick={() =>
                                onSelectImage(item.image, defaultRef)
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
          </div>
        );
      }}
    </Result>
  );
}

export function OrganizationPackages({
  organization,
  owner,
  url,
  csrf,
}: {
  organization: Organization;
  owner: boolean;
  url: URL;
  csrf: string;
}) {
  const [rev, setRev] = useState(0);
  const route = parsePackagesRouteState(url);
  const registriesState = useRequest<RegistriesResponse>(
    `/api/owners/${encodeURIComponent(organization.handle)}/package-registries?limit=50`,
    undefined,
    undefined,
    { revision: rev },
  );

  const [createOpen, setCreateOpen] = useState(false);
  const [integrateOpen, setIntegrateOpen] = useState(false);
  const [ecosystem, setEcosystem] = useState<PackageEcosystem>("oci");
  const [slug, setSlug] = useState("containers");
  const [displayName, setDisplayName] = useState(
    `${organization.name} Containers`,
  );
  const [description, setDescription] = useState(
    "Organization package registry powered by Xet chunk deduplication",
  );
  const [visibility, setVisibility] = useState<RegistryVisibility>("private");
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string>();

  function selectCreateEcosystem(nextEco: PackageEcosystem) {
    const info = ecosystemInfo(nextEco);
    setEcosystem(nextEco);
    setSlug(info.defaultSlug);
    setDisplayName(`${organization.name} ${info.shortLabel}`);
    setDescription(info.description);
  }

  function go(next: PackagesRouteParams) {
    navigate(packagesHref(organization, next));
  }

  const activeRegistry = useMemo(() => {
    const list = registriesState.data?.registries ?? [];
    if (list.length === 0) return null;
    if (route.registry) {
      const matched = list.find((r) => r.slug === route.registry);
      if (matched) return matched;
    }
    return list[0];
  }, [registriesState.data, route.registry]);

  useEffect(() => {
    if (!createOpen) return;
    setCreateError(undefined);
  }, [createOpen]);

  async function createRegistry(event: React.FormEvent) {
    event.preventDefault();
    const trimmedSlug = slug.trim().toLowerCase();
    if (!trimmedSlug) return;
    setCreateBusy(true);
    setCreateError(undefined);
    try {
      const created = await mutatePackage<RegistryRecord>(
        csrf,
        `/api/owners/${encodeURIComponent(organization.handle)}/package-registries`,
        "POST",
        {
          slug: trimmedSlug,
          ecosystem,
          display_name: displayName.trim() || trimmedSlug,
          description: description.trim(),
          visibility,
        },
      );
      setCreateOpen(false);
      setRev((v) => v + 1);
      if (created) {
        go({ registry: created.slug });
      }
    } catch (error) {
      setCreateError(
        error instanceof Error ? error.message : "Failed to create registry",
      );
    } finally {
      setCreateBusy(false);
    }
  }

  return (
    <div className="grid gap-6">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <h2 className="m-0 text-lg font-semibold">Organization Packages</h2>
          <p className="mt-1 mb-0 text-sm text-muted-foreground">
            Multi-ecosystem registries (OCI, PyPI, npm, Cargo, Maven, Generic)
            scoped to <span className="font-mono">{organization.handle}</span>{" "}
            with Xet chunk deduplication.
          </p>
        </div>
        {owner && (
          <Button type="button" size="sm" onClick={() => setCreateOpen(true)}>
            <PlusIcon />
            New Package Registry
          </Button>
        )}
      </div>

      <Result state={registriesState} timingLabel="Package registries">
        {({ registries }) => {
          if (registries.length === 0 || !activeRegistry) {
            return (
              <Card>
                <CardHeader>
                  <CardTitle className="flex items-center gap-2 text-base">
                    <BoxIcon className="size-4 text-muted-foreground" />
                    <span>No package registries yet</span>
                  </CardTitle>
                  <CardDescription>
                    Create an organization-level registry for Docker/OCI images,
                    Python (PyPI), JavaScript (npm), Rust (Cargo), Java (Maven),
                    or generic binary artifacts with scoped{" "}
                    <code className="text-xs">crab_pkg_</code> tokens and Xet
                    deduplication.
                  </CardDescription>
                </CardHeader>
                {owner && (
                  <CardContent>
                    <Button type="button" onClick={() => setCreateOpen(true)}>
                      <PlusIcon />
                      Create Organization Registry
                    </Button>
                  </CardContent>
                )}
              </Card>
            );
          }

          const host = registryHostFromLocation();
          const isOci = activeRegistry.ecosystem === "oci";
          const endpointLabel = isOci
            ? `${host}/${organization.handle}/${activeRegistry.slug}`
            : `${host}/pkg/${organization.handle}/${activeRegistry.slug}/${activeRegistry.ecosystem}`;

          return (
            <div className="grid gap-5">
              <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card px-4 py-3">
                <div className="flex flex-wrap items-center gap-2">
                  {registries.map((reg) => {
                    const eco = ecosystemInfo(reg.ecosystem);
                    return (
                      <Button
                        key={reg.id}
                        type="button"
                        size="sm"
                        variant={
                          reg.id === activeRegistry.id ? "secondary" : "ghost"
                        }
                        onClick={() =>
                          go({
                            registry: reg.slug,
                            view:
                              route.view === "settings"
                                ? "settings"
                                : "catalog",
                          })
                        }
                      >
                        {reg.ecosystem === "oci" ? (
                          <ContainerIcon />
                        ) : (
                          <PackageIcon />
                        )}
                        <span>{reg.display_name || reg.slug}</span>
                        <Badge variant="secondary" className="font-mono">
                          {eco.shortLabel}
                        </Badge>
                        <Badge variant="outline" className="font-mono">
                          {visibilityLabel(reg.visibility)}
                        </Badge>
                      </Button>
                    );
                  })}
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <span className="hidden font-mono text-xs text-muted-foreground md:inline">
                    {endpointLabel}
                  </span>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() => setIntegrateOpen(true)}
                  >
                    <TerminalIcon />
                    Integrate
                  </Button>
                  <Button
                    type="button"
                    size="sm"
                    variant={route.view === "settings" ? "default" : "outline"}
                    onClick={() =>
                      go({
                        registry: activeRegistry.slug,
                        view:
                          route.view === "settings" ? "catalog" : "settings",
                      })
                    }
                  >
                    {route.view === "settings" ? (
                      <>
                        <LayersIcon />
                        {isOci ? "Images" : "Packages"}
                      </>
                    ) : (
                      <>
                        <KeyRoundIcon className="mr-0.5" />
                        <SettingsIcon />
                        Tokens & Settings
                      </>
                    )}
                  </Button>
                </div>
              </div>

              <IntegrationDialog
                open={integrateOpen}
                onOpenChange={setIntegrateOpen}
                ecosystem={activeRegistry.ecosystem}
                owner={organization.handle}
                registrySlug={activeRegistry.slug}
                image={route.image}
                reference={route.ref ?? "latest"}
                packageName={route.pkg}
                version={route.ver}
                onManageTokens={() =>
                  go({ registry: activeRegistry.slug, view: "settings" })
                }
              />

              {route.view === "settings" ? (
                <RegistrySettings
                  registry={activeRegistry}
                  csrf={csrf}
                  owner={owner}
                  onUpdated={() => setRev((v) => v + 1)}
                  onRetired={() => {
                    setRev((v) => v + 1);
                    go({});
                  }}
                />
              ) : isOci ? (
                route.image ? (
                  <LayerInspector
                    registry={activeRegistry}
                    image={route.image}
                    reference={route.ref ?? "latest"}
                    csrf={csrf}
                    owner={owner}
                    initialSubtab={route.subtab}
                    onBack={() => go({ registry: activeRegistry.slug })}
                    onSelectReference={(nextRef, subtab) =>
                      go({
                        registry: activeRegistry.slug,
                        image: route.image,
                        ref: nextRef,
                        subtab: subtab ?? route.subtab,
                      })
                    }
                    onChangeSubtab={(subtab) =>
                      go({
                        registry: activeRegistry.slug,
                        image: route.image,
                        ref: route.ref,
                        subtab,
                      })
                    }
                    onManageTokens={() =>
                      go({ registry: activeRegistry.slug, view: "settings" })
                    }
                  />
                ) : (
                  <ImageCatalog
                    organization={organization}
                    registry={activeRegistry}
                    onSelectImage={(image, ref) =>
                      go({ registry: activeRegistry.slug, image, ref })
                    }
                    onOpenIntegrate={() => setIntegrateOpen(true)}
                  />
                )
              ) : route.pkg ? (
                <PackageInspector
                  registry={activeRegistry}
                  packageName={route.pkg}
                  selectedVersion={route.ver}
                  csrf={csrf}
                  owner={owner}
                  initialSubtab={route.subtab}
                  onBack={() => go({ registry: activeRegistry.slug })}
                  onSelectVersion={(ver, subtab) =>
                    go({
                      registry: activeRegistry.slug,
                      pkg: route.pkg,
                      ver,
                      subtab: subtab ?? route.subtab,
                    })
                  }
                  onChangeSubtab={(subtab) =>
                    go({
                      registry: activeRegistry.slug,
                      pkg: route.pkg,
                      ver: route.ver,
                      subtab,
                    })
                  }
                  onManageTokens={() =>
                    go({ registry: activeRegistry.slug, view: "settings" })
                  }
                />
              ) : (
                <PackageCatalog
                  organization={organization}
                  registry={activeRegistry}
                  owner={owner}
                  csrf={csrf}
                  onSelectPackage={(pkg, ver) =>
                    go({ registry: activeRegistry.slug, pkg, ver })
                  }
                  onOpenIntegrate={() => setIntegrateOpen(true)}
                />
              )}
            </div>
          );
        }}
      </Result>

      <Dialog open={createOpen} onOpenChange={setCreateOpen}>
        <DialogContent className="max-h-[88vh] overflow-y-auto sm:max-w-lg">
          <DialogHeader>
            <DialogTitle>New Organization Package Registry</DialogTitle>
            <DialogDescription>
              Endpoint:{" "}
              <code className="text-xs">
                {ecosystem === "oci"
                  ? `${registryHostFromLocation()}/${organization.handle}/${slug.trim() || "containers"}/<image>`
                  : `${registryHostFromLocation()}/pkg/${organization.handle}/${slug.trim() || ecosystem}/${ecosystem}`}
              </code>
            </DialogDescription>
          </DialogHeader>
          <form onSubmit={createRegistry} className="grid gap-4">
            {createError && (
              <p
                role="alert"
                className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
              >
                {createError}
              </p>
            )}
            <div className="grid gap-1.5">
              <Label>Package Ecosystem</Label>
              <div className="grid grid-cols-2 gap-2">
                {ECOSYSTEM_LIST.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    onClick={() => selectCreateEcosystem(item.id)}
                    className={`rounded-lg border p-2.5 text-left transition-colors ${
                      ecosystem === item.id
                        ? "border-foreground bg-muted/50"
                        : "border-border bg-card hover:bg-muted/25"
                    }`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold">
                        {item.shortLabel}
                      </span>
                      <Badge
                        variant={ecosystem === item.id ? "default" : "outline"}
                        className="font-mono"
                      >
                        {item.id}
                      </Badge>
                    </div>
                    <div className="mt-1 line-clamp-2 text-[11px] text-muted-foreground">
                      {item.description}
                    </div>
                  </button>
                ))}
              </div>
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="create-reg-slug">Registry slug</Label>
              <Input
                id="create-reg-slug"
                value={slug}
                onChange={(e) => setSlug(e.target.value)}
                placeholder="containers"
                disabled={createBusy}
              />
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="create-reg-name">Display name</Label>
              <Input
                id="create-reg-name"
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
                disabled={createBusy}
              />
            </div>
            <div className="grid gap-1.5">
              <Label htmlFor="create-reg-desc">Description</Label>
              <Input
                id="create-reg-desc"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                disabled={createBusy}
              />
            </div>
            <div className="grid gap-1.5">
              <Label>Visibility</Label>
              <div className="flex flex-wrap gap-2">
                {(
                  ["private", "internal", "public"] as RegistryVisibility[]
                ).map((v) => (
                  <Button
                    key={v}
                    type="button"
                    size="sm"
                    variant={visibility === v ? "default" : "outline"}
                    onClick={() => setVisibility(v)}
                  >
                    {visibilityLabel(v)}
                  </Button>
                ))}
              </div>
            </div>
            <DialogFooter showCloseButton>
              <Button
                type="submit"
                disabled={createBusy || slug.trim().length === 0}
              >
                {createBusy ? "Creating..." : "Create Registry"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </div>
  );
}
