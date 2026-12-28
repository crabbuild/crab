import { useEffect, useState } from "react";
import {
  CheckIcon,
  ChevronRightIcon,
  ContainerIcon,
  HistoryIcon,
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
import { cn } from "@/lib/utils";
import {
  ECOSYSTEM_LIST,
  buildIntegrationSnippets,
  ecosystemEndpointDisplay,
  ecosystemInfo,
  isHelmChart,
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
import { DeletedVersions } from "./deleted-versions";
import { EcosystemDashboard } from "./ecosystem-dashboard";
import { EcosystemIcon, ecosystemProfile } from "./ecosystem-meta";
import { CommandBlock, IntegrationDialog } from "./integration-dialog";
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
  return `${url}&after=${encodeURIComponent(shown.at(-1)?.image ?? "")}`;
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
        data: shown && { ...shown.reply, summaries: shown.entries },
        error: shown ? undefined : list.error,
        retry: () => setRev((value) => value + 1),
      }}
      timingLabel="Container images"
    >
      {({ summaries }) => {
        if (!search && !filter && summaries.length === 0) {
          return (
            <Card>
              <CardHeader className="border-b">
                <CardTitle className="flex items-center gap-2 text-base">
                  <ContainerIcon className="size-4 text-muted-foreground" />
                  <span>Push your first container image</span>
                </CardTitle>
                <CardDescription>
                  Set CRAB_PKG_TOKEN to a write token in your environment. Run
                  these commands from the directory with your Dockerfile.
                </CardDescription>
              </CardHeader>
              <CardContent className="grid grid-cols-1 gap-4">
                <CommandBlock
                  title="1. Sign in to the registry"
                  code={quickSnippets.dockerLogin}
                />
                <CommandBlock
                  title="2. Build and push the image"
                  code={quickSnippets.dockerBuildPush}
                />
                <div>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={onOpenIntegrate}
                  >
                    <TerminalIcon />
                    More setup options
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
                  aria-label="Search images"
                  placeholder="Search images..."
                  className="pl-8"
                />
              </div>
              <div className="text-xs text-muted-foreground">
                {summaries.length}
                {list.more ? "+" : ""} images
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
  // A registry opens from its own read, so links work however long the list is.
  const registryState = useRequest<RegistryRecord>(
    route.registry
      ? `${registriesUrl}/${encodeURIComponent(route.registry)}`
      : null,
    undefined,
    undefined,
    { revision: rev },
  );

  // A direct link opens without waiting for siblings. Large ecosystems
  // use the searchable directory instead of downloading every route.
  const currentEcosystem = registryState.data?.ecosystem;
  const siblings = useRequest<RegistriesResponse>(
    currentEcosystem
      ? `${registriesUrl}?limit=7&routes_only=true&ecosystem=${encodeURIComponent(currentEcosystem)}`
      : null,
  );
  const routes = siblings.data?.items ?? [];

  const [createOpen, setCreateOpen] = useState(false);
  const [integrateTarget, setIntegrateTarget] = useState<RegistryRecord | null>(
    null,
  );
  const [ecosystem, setEcosystem] = useState<PackageEcosystem>("oci");
  const [slug, setSlug] = useState("containers");
  const [displayName, setDisplayName] = useState(
    `${organization.name} Containers`,
  );
  const [description, setDescription] = useState("");
  const [creation, setCreation] = useState<{ body: string; id: string }>();
  const [visibility, setVisibility] = useState<RegistryVisibility>("private");
  const [createBusy, setCreateBusy] = useState(false);
  const [createError, setCreateError] = useState<string>();

  function selectCreateEcosystem(nextEco: PackageEcosystem) {
    const info = ecosystemInfo(nextEco);
    setEcosystem(nextEco);
    setSlug(info.defaultSlug);
    setDisplayName(`${organization.name} ${info.shortLabel}`);
    setDescription("");
  }

  function openCreateDialog(preferred?: PackageEcosystem) {
    selectCreateEcosystem(preferred ?? route.ecosystem ?? "oci");
    setCreation(undefined);
    setVisibility("private");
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
    if (!/^[a-z0-9_](?:[a-z0-9_-]{0,62}[a-z0-9_])?$/.test(trimmedSlug)) {
      setCreateError(
        "Use up to 64 letters, digits, underscores or hyphens. A hyphen cannot start or end the slug.",
      );
      return;
    }
    const payload = {
      slug: trimmedSlug,
      ecosystem,
      display_name: displayName.trim() || trimmedSlug,
      description: description.trim(),
      visibility,
    };
    // Retry an interrupted reservation with the same ID and exact intent.
    const body = JSON.stringify(payload);
    const request =
      creation?.body === body ? creation : { body, id: crypto.randomUUID() };
    setCreation(request);
    setCreateBusy(true);
    setCreateError(undefined);
    try {
      const created = await mutatePackage<RegistryRecord>(
        csrf,
        registriesUrl,
        "POST",
        { ...payload, request_id: request.id },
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
    <div className="grid min-w-0 grid-cols-1 gap-5 max-sm:px-2">
      {!route.registry && (
        <header className="flex flex-wrap items-center justify-between gap-3 border-b pb-5">
          <div>
            <h2 className="m-0 text-xl font-semibold">Package registries</h2>
            <p className="mt-1 mb-0 text-sm text-muted-foreground wrap-anywhere">
              Publish, install and manage packages for {organization.name}.
            </p>
          </div>
          {owner && (
            <Button onClick={() => openCreateDialog(route.ecosystem)}>
              <PlusIcon /> New registry
            </Button>
          )}
        </header>
      )}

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
              id: NonNullable<PackagesRouteParams["view"]>;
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
                id: "deleted",
                label: "Recently deleted",
                icon: <HistoryIcon className="size-3.5" />,
              },
              {
                id: "settings",
                label: "Settings & Policy",
                icon: <SettingsIcon className="size-3.5" />,
              },
            ];

            const view =
              !owner && (route.view === "tokens" || route.view === "deleted")
                ? "catalog"
                : route.view;
            const canWrite =
              owner &&
              !activeRegistry.writes_paused &&
              !activeRegistry.short_lived_writers;
            const manageTokens = owner
              ? () => {
                  setIntegrateTarget(null);
                  go({
                    ecosystem: activeProfile.id,
                    registry: activeRegistry.slug,
                    view: "tokens",
                  });
                }
              : undefined;
            return (
              <div
                key={activeRegistry.id}
                className="grid min-w-0 grid-cols-1 gap-5"
              >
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
                    <Button
                      variant="outline"
                      size="sm"
                      onClick={() => go({ ecosystem: activeProfile.id })}
                    >
                      Switch registry
                    </Button>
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

                <div className="grid min-w-0 grid-cols-1 gap-4 rounded-xl border bg-card p-4 sm:px-5">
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
                          <h3 className="m-0 wrap-anywhere text-base font-semibold">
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
                          {activeRegistry.short_lived_writers && (
                            <Badge variant="secondary">Token writes only</Badge>
                          )}
                          {activeRegistry.writes_paused && (
                            <Badge variant="secondary">Writes paused</Badge>
                          )}
                        </div>
                        {activeRegistry.description && (
                          <p className="mt-1 mb-0 text-xs text-muted-foreground wrap-anywhere">
                            {activeRegistry.description}
                          </p>
                        )}
                      </div>
                    </div>

                    <div className="flex min-w-0 flex-wrap items-center gap-2">
                      <div className="flex min-w-0 max-w-full items-center gap-1.5 rounded-lg border bg-muted/30 px-2.5 py-1 font-mono text-xs">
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
                    {workspaceTabs
                      .filter(
                        (tab) =>
                          owner ||
                          tab.id === "catalog" ||
                          tab.id === "settings",
                      )
                      .map((tab) => (
                        <Button
                          key={tab.id}
                          type="button"
                          size="sm"
                          aria-current={view === tab.id ? "page" : undefined}
                          variant={view === tab.id ? "secondary" : "ghost"}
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
                  visibility={
                    integrateTarget?.visibility ?? activeRegistry.visibility
                  }
                  onManageTokens={manageTokens}
                />

                {view === "deleted" ? (
                  <DeletedVersions
                    registry={activeRegistry}
                    csrf={csrf}
                    onRestored={(name, version) =>
                      go({
                        ecosystem: activeProfile.id,
                        registry: activeRegistry.slug,
                        ...(isOci
                          ? { image: name, ref: version }
                          : { pkg: name, ver: version }),
                      })
                    }
                  />
                ) : view === "tokens" || view === "settings" ? (
                  <RegistrySettings
                    registry={activeRegistry}
                    csrf={csrf}
                    owner={owner}
                    key={view}
                    section={view}
                    onUpdated={() => setRev((v) => v + 1)}
                    onRetired={() => {
                      setRev((v) => v + 1);
                      go({ ecosystem: activeProfile.id });
                    }}
                  />
                ) : isOci ? (
                  route.image ? (
                    <LayerInspector
                      key={route.image}
                      registry={activeRegistry}
                      image={route.image}
                      reference={route.ref ?? "latest"}
                      csrf={csrf}
                      canWrite={canWrite}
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
                      onManageTokens={manageTokens}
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
                    key={route.pkg}
                    registry={activeRegistry}
                    packageName={route.pkg}
                    selectedVersion={route.ver}
                    csrf={csrf}
                    canWrite={canWrite}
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
                    onManageTokens={manageTokens}
                  />
                ) : (
                  <PackageCatalog
                    key={activeRegistry.id}
                    organization={organization}
                    registry={activeRegistry}
                    canWrite={canWrite}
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
        <>
          <EcosystemDashboard
            key={route.ecosystem ?? "all"}
            organization={organization}
            ecosystem={route.ecosystem}
            registriesUrl={registriesUrl}
            owner={owner}
            onOpenCreate={openCreateDialog}
            onOpenIntegrate={setIntegrateTarget}
          />
          {integrateTarget && (
            <IntegrationDialog
              open
              onOpenChange={(open) => {
                if (!open) setIntegrateTarget(null);
              }}
              ecosystem={integrateTarget.ecosystem}
              owner={organization.handle}
              registrySlug={integrateTarget.slug}
              visibility={integrateTarget.visibility}
              onManageTokens={
                owner
                  ? () => {
                      const target = integrateTarget;
                      setIntegrateTarget(null);
                      go({
                        ecosystem: ecosystemProfile(target.ecosystem).id,
                        registry: target.slug,
                        view: "tokens",
                      });
                    }
                  : undefined
              }
            />
          )}
        </>
      )}

      <Dialog
        open={createOpen}
        onOpenChange={(open) => {
          if (!createBusy) setCreateOpen(open);
        }}
      >
        <DialogContent className="max-h-[92dvh] grid-cols-1 overflow-y-auto sm:max-w-xl">
          <DialogHeader>
            <DialogTitle>New package registry</DialogTitle>
            <DialogDescription>
              Endpoint{" "}
              <code className="break-all text-xs">
                {ecosystemEndpointDisplay(
                  ecosystem,
                  registryHostFromLocation(),
                  organization.handle,
                  slug.trim().toLowerCase() ||
                    ecosystemInfo(ecosystem).defaultSlug,
                )}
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
            <fieldset className="grid min-w-0 gap-2">
              <legend className="mb-2 text-sm font-medium">
                Package ecosystem
              </legend>
              <div className="grid grid-cols-2 gap-2 sm:grid-cols-4">
                {ECOSYSTEM_LIST.map((item) => {
                  const prof = ecosystemProfile(item.id);
                  return (
                    <button
                      key={item.id}
                      type="button"
                      aria-pressed={ecosystem === item.id}
                      disabled={createBusy}
                      onClick={() => selectCreateEcosystem(item.id)}
                      className={cn(
                        "rounded-lg border p-2.5 text-left transition-colors",
                        ecosystem === item.id
                          ? "border-foreground bg-muted/50"
                          : "border-border bg-card hover:bg-muted/25",
                      )}
                    >
                      <span className="flex items-center gap-1.5 text-xs font-semibold">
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
                        {item.shortLabel}
                        {ecosystem === item.id && (
                          <CheckIcon
                            aria-hidden="true"
                            className="ml-auto size-3.5"
                          />
                        )}
                      </span>
                    </button>
                  );
                })}
              </div>
              <p
                aria-live="polite"
                className="m-0 text-xs text-muted-foreground"
              >
                {ecosystemInfo(ecosystem).description}
              </p>
            </fieldset>
            <div className="grid gap-4 sm:grid-cols-2">
              <div className="grid gap-1.5">
                <Label htmlFor="create-reg-slug">Registry slug</Label>
                <Input
                  id="create-reg-slug"
                  value={slug}
                  onChange={(e) => setSlug(e.target.value)}
                  maxLength={64}
                  required
                  placeholder={ecosystemInfo(ecosystem).defaultSlug}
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
                    disabled={createBusy}
                    aria-pressed={visibility === v}
                    onClick={() => setVisibility(v)}
                  >
                    {visibilityLabel(v)}
                  </Button>
                ))}
              </div>
            </div>
            <p className="m-0 text-xs text-muted-foreground">
              {ecosystemProfile(ecosystem).visibilityDetails[visibility]}
            </p>
            <DialogFooter
              showCloseButton
              className="sticky -bottom-4 flex-row-reverse justify-start bg-popover sm:flex-row sm:justify-end"
            >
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
