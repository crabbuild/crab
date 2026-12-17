import { useEffect, useState } from "react";
import {
  ChevronRightIcon,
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
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "@/components/ui/select";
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
import { cn } from "@/lib/utils";
import {
  ECOSYSTEM_LIST,
  buildIntegrationSnippets,
  ecosystemEndpointDisplay,
  ecosystemInfo,
  isHelmChart,
  loadRegistries,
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
import { EcosystemDashboard, EcosystemDetailView } from "./ecosystem-dashboard";
import { EcosystemIcon, ecosystemProfile } from "./ecosystem-meta";
import { IntegrationDialog } from "./integration-dialog";
import { LayerInspector } from "./layer-inspector";
import { PackageCatalog } from "./package-catalog";
import { PackageInspector } from "./package-inspector";
import { ListError, usePagedList } from "./paged-list";
import { RegistrySettings } from "./registry-settings";

function defaultImageReference(summary: ImageSummary) {
  if (summary.tags.length > 0) return summary.tags[0].tag;
  return summary.latest_manifest?.digest ?? "latest";
}

/** The page of images after those shown. */
function imagesAfter(url: string, shown: ImageSummary[]) {
  return `${url}&skip=${shown.length}`;
}

function imagePage(reply: ImagesResponse) {
  return { entries: reply.summaries, more: reply.more };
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
  const [rev, setRev] = useState(0);
  // The registry searches every image, so typing waits for a pause.
  const [search, setSearch] = useState("");
  useEffect(() => {
    const timer = setTimeout(() => setSearch(filter.trim()), 250);
    return () => clearTimeout(timer);
  }, [filter]);
  const list = usePagedList(
    `/api/package-registries/${encodeURIComponent(registry.id)}/images?q=${encodeURIComponent(search)}`,
    rev,
    imagesAfter,
    imagePage,
  );
  // While a search reads, the results before it stay, so the search box
  // keeps its focus.
  const [shown, setShown] = useState<{
    reply: ImagesResponse;
    entries: ImageSummary[];
  }>();
  if (list.reply && list.reply !== shown?.reply)
    setShown({ reply: list.reply, entries: list.entries });
  // Offsets shift when an image is pushed between pages, which can list an
  // image twice.
  const listed = (shown?.entries ?? []).filter(
    (item, index, all) =>
      all.findIndex((other) => other.image === item.image) === index,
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
    <Result
      state={{
        loading: !shown && !list.error,
        data: shown && { ...shown.reply, summaries: listed },
        error: shown ? undefined : list.error,
        retry: () => setRev((value) => value + 1),
      }}
      timingLabel="Container images"
    >
      {({ summaries, total }) => {
        if (!search && total === 0) {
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
                  placeholder="Search images..."
                  className="pl-8"
                />
              </div>
              <div className="text-xs text-muted-foreground">
                {summaries.length} of {total} images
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
                  {summaries.length === 0 && (
                    <TableRow>
                      <TableCell
                        colSpan={7}
                        className="py-8 text-center text-sm text-muted-foreground"
                      >
                        No images match “{search}”.
                      </TableCell>
                    </TableRow>
                  )}
                  {summaries.map((item) => {
                    const defaultRef = defaultImageReference(item);
                    const pull = buildIntegrationSnippets({
                      host,
                      owner: organization.handle,
                      registrySlug: registry.slug,
                      image: item.image,
                      reference: defaultRef,
                    });
                    const pullCmd = isHelmChart(item.latest_manifest)
                      ? pull.helmPull
                      : pull.dockerPull;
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
                {list.pending ? "Loading images…" : "Show more images"}
              </Button>
            )}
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
  const registriesUrl = `/api/owners/${encodeURIComponent(organization.handle)}/package-registries`;
  // The overview reads every registry's record and usage. Load it once an
  // overview shows, then keep it; a registry page alone reads only the catalog.
  const [overviewShown, setOverviewShown] = useState(!route.registry);
  if (!route.registry && !overviewShown) setOverviewShown(true);
  const registriesState = useRequest<RegistriesResponse>(
    overviewShown ? `${registriesUrl}?limit=100` : null,
    undefined,
    loadRegistries,
    { revision: rev },
  );
  const routesState = useRequest<RegistriesResponse>(
    overviewShown ? null : `${registriesUrl}?limit=100&routes_only=true`,
    undefined,
    loadRegistries,
    { revision: rev },
  );
  const routes =
    (overviewShown ? registriesState : routesState).data?.items ?? [];
  // A registry opens from its own read, so links work however long the list is.
  const registryState = useRequest<RegistryRecord>(
    route.registry
      ? `${registriesUrl}/${encodeURIComponent(route.registry)}`
      : null,
    undefined,
    undefined,
    { revision: rev },
  );

  const [createOpen, setCreateOpen] = useState(false);
  const [integrateTarget, setIntegrateTarget] = useState<RegistryRecord | null>(
    null,
  );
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

  function openCreateDialog(preferred?: PackageEcosystem) {
    selectCreateEcosystem(preferred ?? route.ecosystem ?? "oci");
    setCreateOpen(true);
  }

  function go(next: PackagesRouteParams) {
    navigate(packagesHref(organization, next));
  }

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
        registriesUrl,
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
        go({
          ecosystem: created.ecosystem as PackageEcosystem,
          registry: created.slug,
        });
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
            Multi-ecosystem registries (OCI, PyPI, npm, Cargo, Maven, NuGet,
            RubyGems, Generic) scoped to{" "}
            <span className="font-mono">{organization.handle}</span> with Xet
            chunk deduplication.
          </p>
        </div>
        {owner && (
          <Button
            type="button"
            size="sm"
            onClick={() => openCreateDialog(route.ecosystem)}
          >
            <PlusIcon />
            New Package Registry
          </Button>
        )}
      </div>

      {route.registry ? (
        <Result state={registryState} timingLabel="Package registry">
          {(activeRegistry) => {
            const host = registryHostFromLocation();
            const isOci = activeRegistry.ecosystem === "oci";
            const activeProfile = ecosystemProfile(activeRegistry.ecosystem);
            // Named by slug: display names would read each registry's Cell.
            const sameEcosystemSiblings = routes.filter(
              (r) => r.ecosystem === activeRegistry.ecosystem,
            );
            const endpointLabel = ecosystemEndpointDisplay(
              activeRegistry.ecosystem,
              host,
              organization.handle,
              activeRegistry.slug,
            );
            const workspaceTabs: {
              id: "catalog" | "tokens" | "settings";
              label: string;
              icon: React.ReactNode;
            }[] = [
              {
                id: "catalog",
                label: activeProfile.itemLabelPlural,
                icon: isOci ? (
                  <LayersIcon className="size-3.5" />
                ) : (
                  <PackageIcon className="size-3.5" />
                ),
              },
              {
                id: "tokens",
                label: "Access Tokens",
                icon: <KeyRoundIcon className="size-3.5" />,
              },
              {
                id: "settings",
                label: "Settings & Policy",
                icon: <SettingsIcon className="size-3.5" />,
              },
            ];

            return (
              <div className="grid gap-5">
                <div className="flex flex-wrap items-center justify-between gap-2 text-sm">
                  <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => go({})}
                      className="font-medium text-muted-foreground hover:text-foreground hover:underline"
                    >
                      Packages
                    </button>
                    <ChevronRightIcon className="size-4 text-muted-foreground" />
                    <button
                      type="button"
                      onClick={() => go({ ecosystem: activeProfile.id })}
                      className="font-medium text-muted-foreground hover:text-foreground hover:underline"
                    >
                      {activeProfile.name}
                    </button>
                    <ChevronRightIcon className="size-4 text-muted-foreground" />
                    <span className="overflow-hidden text-ellipsis whitespace-nowrap font-semibold text-foreground">
                      {activeRegistry.display_name || activeRegistry.slug}
                    </span>
                  </div>

                  {/* Past a few registries, a row of buttons would bury the header. */}
                  {sameEcosystemSiblings.length > 6 && (
                    <Select
                      value={activeRegistry.slug}
                      onValueChange={(slug) =>
                        go({
                          ecosystem: activeProfile.id,
                          registry: slug,
                          view: route.view,
                        })
                      }
                    >
                      <SelectTrigger
                        size="sm"
                        className="max-w-64"
                        aria-label={`Switch ${activeProfile.name} registry`}
                      >
                        <SelectValue />
                      </SelectTrigger>
                      <SelectContent position="popper" align="end">
                        {sameEcosystemSiblings.map((sibling) => (
                          <SelectItem
                            key={sibling.registry_id}
                            value={sibling.slug}
                          >
                            {sibling.slug}
                          </SelectItem>
                        ))}
                      </SelectContent>
                    </Select>
                  )}
                  {sameEcosystemSiblings.length > 1 &&
                    sameEcosystemSiblings.length <= 6 && (
                      <div className="flex flex-wrap items-center gap-1">
                        {sameEcosystemSiblings.map((sibling) => (
                          <Button
                            key={sibling.registry_id}
                            type="button"
                            size="xs"
                            variant={
                              sibling.registry_id === activeRegistry.id
                                ? "secondary"
                                : "ghost"
                            }
                            onClick={() =>
                              go({
                                ecosystem: activeProfile.id,
                                registry: sibling.slug,
                                view: route.view,
                              })
                            }
                          >
                            {sibling.slug}
                          </Button>
                        ))}
                      </div>
                    )}
                </div>

                <div className="grid gap-4 rounded-xl border bg-card px-5 py-4">
                  <div className="flex flex-wrap items-start justify-between gap-4">
                    <div className="flex min-w-0 items-start gap-3">
                      <span
                        className={cn(
                          "flex size-10 shrink-0 items-center justify-center rounded-lg border",
                          activeProfile.accentTileClass,
                        )}
                      >
                        <EcosystemIcon
                          ecosystem={activeRegistry.ecosystem}
                          className="size-6"
                        />
                      </span>
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-2">
                          <h3 className="m-0 text-base font-semibold">
                            {activeRegistry.display_name || activeRegistry.slug}
                          </h3>
                          <Badge
                            variant="outline"
                            className={cn(
                              "font-mono text-[11px]",
                              activeProfile.accentBadgeClass,
                            )}
                          >
                            {activeProfile.protocolBadge}
                          </Badge>
                          <Badge variant="outline" className="font-mono">
                            {visibilityLabel(activeRegistry.visibility)}
                          </Badge>
                        </div>
                        {activeRegistry.description && (
                          <p className="mt-1 mb-0 text-xs text-muted-foreground">
                            {activeRegistry.description}
                          </p>
                        )}
                      </div>
                    </div>

                    <div className="flex flex-wrap items-center gap-2">
                      <div className="flex max-w-full items-center gap-1.5 rounded-lg border bg-muted/30 px-2.5 py-1 font-mono text-xs">
                        <span className="max-w-72 overflow-hidden text-ellipsis whitespace-nowrap">
                          {endpointLabel}
                        </span>
                        <CopyButton
                          value={endpointLabel}
                          size="icon-xs"
                          variant="ghost"
                          label="Copy endpoint"
                        />
                      </div>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={() => setIntegrateTarget(activeRegistry)}
                      >
                        <TerminalIcon />
                        CLI & CI Setup
                      </Button>
                    </div>
                  </div>

                  <div className="flex flex-wrap items-center gap-1 border-t pt-3">
                    {workspaceTabs.map((tab) => (
                      <Button
                        key={tab.id}
                        type="button"
                        size="sm"
                        variant={route.view === tab.id ? "secondary" : "ghost"}
                        onClick={() =>
                          go({
                            ecosystem: activeProfile.id,
                            registry: activeRegistry.slug,
                            view: tab.id,
                          })
                        }
                      >
                        {tab.icon}
                        <span>{tab.label}</span>
                      </Button>
                    ))}
                  </div>
                </div>

                <IntegrationDialog
                  open={integrateTarget !== null}
                  onOpenChange={(open) => {
                    if (!open) setIntegrateTarget(null);
                  }}
                  ecosystem={
                    integrateTarget?.ecosystem ?? activeRegistry.ecosystem
                  }
                  owner={organization.handle}
                  registrySlug={integrateTarget?.slug ?? activeRegistry.slug}
                  image={route.image}
                  reference={route.ref ?? "latest"}
                  packageName={route.pkg}
                  version={route.ver}
                  onManageTokens={() => {
                    setIntegrateTarget(null);
                    go({
                      ecosystem: activeProfile.id,
                      registry: activeRegistry.slug,
                      view: "tokens",
                    });
                  }}
                />

                {route.view === "tokens" || route.view === "settings" ? (
                  <RegistrySettings
                    registry={activeRegistry}
                    csrf={csrf}
                    owner={owner}
                    section={route.view === "tokens" ? "tokens" : "settings"}
                    onUpdated={() => setRev((v) => v + 1)}
                    onRetired={() => {
                      setRev((v) => v + 1);
                      go({ ecosystem: activeProfile.id });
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
                      onBack={() =>
                        go({
                          ecosystem: "oci",
                          registry: activeRegistry.slug,
                        })
                      }
                      onSelectReference={(nextRef, subtab) =>
                        go({
                          ecosystem: "oci",
                          registry: activeRegistry.slug,
                          image: route.image,
                          ref: nextRef,
                          subtab: subtab ?? route.subtab,
                        })
                      }
                      onChangeSubtab={(subtab) =>
                        go({
                          ecosystem: "oci",
                          registry: activeRegistry.slug,
                          image: route.image,
                          ref: route.ref,
                          subtab,
                        })
                      }
                      onManageTokens={() =>
                        go({
                          ecosystem: "oci",
                          registry: activeRegistry.slug,
                          view: "tokens",
                        })
                      }
                    />
                  ) : (
                    <ImageCatalog
                      key={activeRegistry.id}
                      organization={organization}
                      registry={activeRegistry}
                      onSelectImage={(image, ref) =>
                        go({
                          ecosystem: "oci",
                          registry: activeRegistry.slug,
                          image,
                          ref,
                        })
                      }
                      onOpenIntegrate={() => setIntegrateTarget(activeRegistry)}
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
                    onBack={() =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                      })
                    }
                    onSelectVersion={(ver, subtab) =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                        pkg: route.pkg,
                        ver,
                        subtab: subtab ?? route.subtab,
                      })
                    }
                    onChangeSubtab={(subtab) =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                        pkg: route.pkg,
                        ver: route.ver,
                        subtab,
                      })
                    }
                    onManageTokens={() =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                        view: "tokens",
                      })
                    }
                  />
                ) : (
                  <PackageCatalog
                    key={activeRegistry.id}
                    organization={organization}
                    registry={activeRegistry}
                    owner={owner}
                    csrf={csrf}
                    onSelectPackage={(pkg, ver) =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                        pkg,
                        ver,
                      })
                    }
                    onOpenIntegrate={() => setIntegrateTarget(activeRegistry)}
                  />
                )}
              </div>
            );
          }}
        </Result>
      ) : (
        <Result state={registriesState} timingLabel="Package registries">
          {({ registries, stats }) => (
            <>
              {route.ecosystem ? (
                <EcosystemDetailView
                  organization={organization}
                  ecosystem={route.ecosystem}
                  registries={registries}
                  stats={stats}
                  owner={owner}
                  onNavigate={go}
                  onOpenCreate={openCreateDialog}
                  onOpenIntegrate={(reg) => setIntegrateTarget(reg)}
                />
              ) : (
                <EcosystemDashboard
                  organization={organization}
                  registries={registries}
                  stats={stats}
                  owner={owner}
                  onNavigate={go}
                  onOpenCreate={openCreateDialog}
                  onOpenIntegrate={(reg) => setIntegrateTarget(reg)}
                />
              )}

              {integrateTarget && (
                <IntegrationDialog
                  open
                  onOpenChange={(open) => {
                    if (!open) setIntegrateTarget(null);
                  }}
                  ecosystem={integrateTarget.ecosystem}
                  owner={organization.handle}
                  registrySlug={integrateTarget.slug}
                  onManageTokens={() => {
                    const target = integrateTarget;
                    setIntegrateTarget(null);
                    go({
                      ecosystem: ecosystemProfile(target.ecosystem).id,
                      registry: target.slug,
                      view: "tokens",
                    });
                  }}
                />
              )}
            </>
          )}
        </Result>
      )}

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
                {ECOSYSTEM_LIST.map((item) => {
                  const prof = ecosystemProfile(item.id);
                  return (
                    <button
                      key={item.id}
                      type="button"
                      onClick={() => selectCreateEcosystem(item.id)}
                      className={cn(
                        "rounded-lg border p-2.5 text-left transition-colors",
                        ecosystem === item.id
                          ? "border-foreground bg-muted/50"
                          : "border-border bg-card hover:bg-muted/25",
                      )}
                    >
                      <div className="flex items-center justify-between gap-2">
                        <span className="flex items-center gap-2 text-xs font-semibold">
                          <span
                            className={cn(
                              "flex size-5 shrink-0 items-center justify-center rounded border",
                              prof.accentTileClass,
                            )}
                          >
                            <EcosystemIcon
                              ecosystem={item.id}
                              className="size-3"
                            />
                          </span>
                          <span>{item.shortLabel}</span>
                        </span>
                        <Badge
                          variant={
                            ecosystem === item.id ? "default" : "outline"
                          }
                          className="font-mono"
                        >
                          {item.id}
                        </Badge>
                      </div>
                      <div className="mt-1.5 line-clamp-2 text-[11px] text-muted-foreground">
                        {item.description}
                      </div>
                    </button>
                  );
                })}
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
