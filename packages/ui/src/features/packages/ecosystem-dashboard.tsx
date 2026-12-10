import { useMemo, useState } from "react";
import {
  ArrowRightIcon,
  ChevronRightIcon,
  GlobeIcon,
  KeyRoundIcon,
  LockIcon,
  PlusIcon,
  SearchIcon,
  TerminalIcon,
  UsersIcon,
} from "lucide-react";
import { RelativeTime } from "@/components/discussion/time";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardFooter,
  CardHeader,
  CardTitle,
} from "@/components/ui/card";
import { Input } from "@/components/ui/input";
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
import { cn } from "@/lib/utils";
import {
  ECOSYSTEM_LIST,
  ecosystemEndpointDisplay,
  registryHostFromLocation,
  shortDigest,
  visibilityLabel,
  type PackageEcosystem,
  type PackagesRouteParams,
  type RegistryRecord,
  type RegistrySampleItem,
  type RegistryUsageSummary,
  type RegistryVisibility,
} from "./api";
import { CopyButton } from "./copy-button";
import { EcosystemIcon, ecosystemProfile } from "./ecosystem-meta";

const ELLIPSIS = "overflow-hidden text-ellipsis whitespace-nowrap";

function VisibilityPill({ visibility }: { visibility: RegistryVisibility }) {
  const Icon =
    visibility === "public"
      ? GlobeIcon
      : visibility === "internal"
        ? UsersIcon
        : LockIcon;
  return (
    <Badge
      variant={visibility === "public" ? "secondary" : "outline"}
      className="gap-1 whitespace-nowrap font-normal"
    >
      <Icon className="size-3" />
      <span>{visibilityLabel(visibility)}</span>
    </Badge>
  );
}

function emptyStats(): RegistryUsageSummary {
  return {
    package_count: 0,
    version_count: 0,
    asset_count: 0,
    total_size_bytes: 0,
    latest_updated_at_ms: null,
    sample_items: [],
  };
}

function formatSampleRef(ecosystem: string, reference: string | null) {
  if (!reference) return null;
  if (ecosystem === "oci" && reference.startsWith("sha256:")) {
    return shortDigest(reference, 8);
  }
  return ecosystem === "oci" ? reference : `v${reference}`;
}

interface EcosystemBucket {
  id: PackageEcosystem;
  registries: RegistryRecord[];
  packageCount: number;
  versionCount: number;
  totalBytes: number;
  latestUpdatedMs: number | null;
  previewItems: {
    registrySlug: string;
    item: RegistrySampleItem;
  }[];
}

export function EcosystemDashboard({
  organization,
  registries,
  stats = {},
  owner,
  onNavigate,
  onOpenCreate,
  onOpenIntegrate,
}: {
  organization: Organization;
  registries: RegistryRecord[];
  stats?: Record<string, RegistryUsageSummary>;
  owner: boolean;
  onNavigate: (params: PackagesRouteParams) => void;
  onOpenCreate: (ecosystem?: PackageEcosystem) => void;
  onOpenIntegrate: (registry: RegistryRecord) => void;
}) {
  const [search, setSearch] = useState("");
  const [typeFilter, setTypeFilter] = useState<PackageEcosystem | "all">("all");
  const host = registryHostFromLocation();

  const { buckets, totalPackages, totalBytes, activeEcosystemCount } =
    useMemo(() => {
      const grouped = new Map<PackageEcosystem, RegistryRecord[]>();
      for (const eco of ECOSYSTEM_LIST) {
        grouped.set(eco.id, []);
      }
      for (const reg of registries) {
        const key = (
          ECOSYSTEM_LIST.some((e) => e.id === reg.ecosystem)
            ? reg.ecosystem
            : "generic"
        ) as PackageEcosystem;
        grouped.get(key)?.push(reg);
      }

      let allPkgs = 0;
      let allBytes = 0;
      let activeTypes = 0;

      const list: EcosystemBucket[] = ECOSYSTEM_LIST.map((eco) => {
        const regs = grouped.get(eco.id) ?? [];
        if (regs.length > 0) activeTypes += 1;

        let packageCount = 0;
        let versionCount = 0;
        let bytes = 0;
        let latestMs: number | null = null;
        const preview: { registrySlug: string; item: RegistrySampleItem }[] =
          [];

        for (const reg of regs) {
          const s = stats[reg.id] ?? emptyStats();
          packageCount += s.package_count;
          versionCount += s.version_count;
          bytes += s.total_size_bytes;
          const updatedCandidate = s.latest_updated_at_ms ?? reg.updated_at_ms;
          if (latestMs === null || updatedCandidate > latestMs) {
            latestMs = updatedCandidate;
          }
          for (const item of s.sample_items) {
            preview.push({ registrySlug: reg.slug, item });
          }
        }

        preview.sort((a, b) => b.item.updated_at_ms - a.item.updated_at_ms);
        allPkgs += packageCount;
        allBytes += bytes;

        return {
          id: eco.id,
          registries: regs,
          packageCount,
          versionCount,
          totalBytes: bytes,
          latestUpdatedMs: latestMs,
          previewItems: preview.slice(0, 3),
        };
      });

      list.sort((a, b) => {
        if (a.registries.length > 0 && b.registries.length === 0) return -1;
        if (a.registries.length === 0 && b.registries.length > 0) return 1;
        if (a.packageCount !== b.packageCount) {
          return b.packageCount - a.packageCount;
        }
        return (b.latestUpdatedMs ?? 0) - (a.latestUpdatedMs ?? 0);
      });

      return {
        buckets: list,
        totalPackages: allPkgs,
        totalBytes: allBytes,
        activeEcosystemCount: activeTypes,
      };
    }, [registries, stats]);

  const needle = search.trim().toLowerCase();

  const filteredBuckets = useMemo(() => {
    if (!needle) return buckets;
    return buckets.filter((bucket) => {
      const profile = ecosystemProfile(bucket.id);
      if (
        profile.name.toLowerCase().includes(needle) ||
        profile.shortLabel.toLowerCase().includes(needle) ||
        profile.protocolBadge.toLowerCase().includes(needle)
      ) {
        return true;
      }
      return bucket.registries.some((reg) => {
        if (
          reg.display_name.toLowerCase().includes(needle) ||
          reg.slug.toLowerCase().includes(needle)
        ) {
          return true;
        }
        const s = stats[reg.id];
        return s?.sample_items.some((item) =>
          item.name.toLowerCase().includes(needle),
        );
      });
    });
  }, [buckets, needle, stats]);

  const activeBuckets = useMemo(
    () => filteredBuckets.filter((b) => b.registries.length > 0),
    [filteredBuckets],
  );
  const availableBuckets = useMemo(
    () => filteredBuckets.filter((b) => b.registries.length === 0),
    [filteredBuckets],
  );

  const activeTypeList = useMemo(
    () => buckets.filter((b) => b.registries.length > 0).map((b) => b.id),
    [buckets],
  );

  const tableRegistries = useMemo(() => {
    return registries
      .filter((reg) => {
        if (typeFilter !== "all" && reg.ecosystem !== typeFilter) return false;
        if (!needle) return true;
        const s = stats[reg.id];
        return (
          reg.display_name.toLowerCase().includes(needle) ||
          reg.slug.toLowerCase().includes(needle) ||
          reg.ecosystem.toLowerCase().includes(needle) ||
          Boolean(
            s?.sample_items.some((item) =>
              item.name.toLowerCase().includes(needle),
            ),
          )
        );
      })
      .sort((a, b) => {
        const aTime = stats[a.id]?.latest_updated_at_ms ?? a.updated_at_ms;
        const bTime = stats[b.id]?.latest_updated_at_ms ?? b.updated_at_ms;
        return bTime - aTime;
      });
  }, [registries, typeFilter, needle, stats]);

  function openSampleItem(
    ecosystem: PackageEcosystem,
    registrySlug: string,
    item: RegistrySampleItem,
  ) {
    if (ecosystem === "oci") {
      onNavigate({
        ecosystem,
        registry: registrySlug,
        image: item.name,
        ref: item.reference ?? "latest",
      });
    } else {
      onNavigate({
        ecosystem,
        registry: registrySlug,
        pkg: item.name,
        ver: item.reference ?? undefined,
      });
    }
  }

  return (
    <div className="grid gap-7">
      <div className="grid grid-cols-2 gap-3 sm:grid-cols-4">
        <div className="rounded-xl border bg-card px-4 py-3">
          <div className="text-xs text-muted-foreground">Registries</div>
          <div className="mt-1 text-xl font-semibold tabular-nums">
            {registries.length}
          </div>
        </div>
        <div className="rounded-xl border bg-card px-4 py-3">
          <div className="text-xs text-muted-foreground">Active Ecosystems</div>
          <div className="mt-1 text-xl font-semibold tabular-nums">
            {activeEcosystemCount}
            <span className="text-sm font-normal text-muted-foreground">
              {" "}
              / {ECOSYSTEM_LIST.length}
            </span>
          </div>
        </div>
        <div className="rounded-xl border bg-card px-4 py-3">
          <div className="text-xs text-muted-foreground">
            Published Packages
          </div>
          <div className="mt-1 text-xl font-semibold tabular-nums">
            {totalPackages}
          </div>
        </div>
        <div className="rounded-xl border bg-card px-4 py-3">
          <div className="text-xs text-muted-foreground">
            Stored Footprint (Xet)
          </div>
          <div className="mt-1 text-xl font-semibold tabular-nums">
            {formatBytes(totalBytes)}
          </div>
        </div>
      </div>

      <div className="flex flex-wrap items-center justify-between gap-3">
        <div className="relative min-w-60 flex-1 sm:max-w-md">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Filter ecosystems, registry slugs, or packages..."
            className="pl-8"
          />
        </div>
        <div className="text-xs text-muted-foreground">
          Click an ecosystem card to browse and manage its registries
        </div>
      </div>

      {filteredBuckets.length === 0 ? (
        <div className="rounded-xl border border-dashed p-8 text-center text-sm text-muted-foreground">
          No ecosystems or registries match “{search}”.
        </div>
      ) : (
        <>
          {activeBuckets.length > 0 && (
            <section
              aria-labelledby="configured-ecosystems"
              className="grid gap-3"
            >
              <div className="flex items-baseline justify-between gap-2">
                <h3
                  id="configured-ecosystems"
                  className="m-0 text-sm font-semibold text-foreground"
                >
                  Configured Ecosystems
                </h3>
                <span className="text-xs text-muted-foreground tabular-nums">
                  {activeBuckets.length} active
                </span>
              </div>
              <div className="grid gap-4 sm:grid-cols-2 lg:grid-cols-3">
                {activeBuckets.map((bucket) => {
                  const profile = ecosystemProfile(bucket.id);
                  return (
                    <Card
                      key={bucket.id}
                      className="flex h-full flex-col justify-between gap-4 transition-colors duration-150 hover:border-foreground/30"
                    >
                      <CardHeader className="gap-3">
                        <div className="flex items-start justify-between gap-3">
                          <div className="flex min-w-0 flex-1 items-center gap-3">
                            <span
                              className={cn(
                                "flex size-10 shrink-0 items-center justify-center rounded-lg border",
                                profile.accentTileClass,
                              )}
                            >
                              <EcosystemIcon
                                ecosystem={bucket.id}
                                className="size-6"
                              />
                            </span>
                            <div className="min-w-0 flex-1">
                              <CardTitle className={cn("text-base", ELLIPSIS)}>
                                <button
                                  type="button"
                                  onClick={() =>
                                    onNavigate({ ecosystem: bucket.id })
                                  }
                                  className="max-w-full text-left hover:underline"
                                >
                                  {profile.name}
                                </button>
                              </CardTitle>
                              <CardDescription
                                className={cn("mt-0.5 text-xs", ELLIPSIS)}
                              >
                                {profile.protocolBadge}
                              </CardDescription>
                            </div>
                          </div>
                          <Badge
                            variant="outline"
                            className={cn(
                              "shrink-0 font-mono text-[11px]",
                              profile.accentBadgeClass,
                            )}
                          >
                            {bucket.registries.length}{" "}
                            {bucket.registries.length === 1
                              ? "registry"
                              : "registries"}
                          </Badge>
                        </div>
                      </CardHeader>

                      <CardContent className="grid flex-1 content-start gap-3">
                        <div className="grid grid-cols-3 gap-2 rounded-lg border bg-muted/30 px-3 py-2">
                          <div>
                            <div className="text-[11px] text-muted-foreground">
                              {profile.itemLabelPlural}
                            </div>
                            <div className="font-mono text-sm font-semibold tabular-nums">
                              {bucket.packageCount}
                            </div>
                          </div>
                          <div>
                            <div className="text-[11px] text-muted-foreground">
                              {profile.versionLabelPlural}
                            </div>
                            <div className="font-mono text-sm font-semibold tabular-nums">
                              {bucket.versionCount}
                            </div>
                          </div>
                          <div>
                            <div className="text-[11px] text-muted-foreground">
                              Storage
                            </div>
                            <div className="font-mono text-sm font-semibold tabular-nums">
                              {formatBytes(bucket.totalBytes)}
                            </div>
                          </div>
                        </div>

                        {bucket.previewItems.length > 0 ? (
                          <div className="grid gap-1">
                            <div className="text-[11px] font-medium text-muted-foreground">
                              Recent {profile.itemLabelPlural.toLowerCase()}
                            </div>
                            <ul className="m-0 grid list-none gap-1 p-0">
                              {bucket.previewItems.map(
                                ({ registrySlug, item }) => {
                                  const refLabel = formatSampleRef(
                                    bucket.id,
                                    item.reference,
                                  );
                                  return (
                                    <li key={`${registrySlug}:${item.name}`}>
                                      <button
                                        type="button"
                                        onClick={() =>
                                          openSampleItem(
                                            bucket.id,
                                            registrySlug,
                                            item,
                                          )
                                        }
                                        className="flex w-full items-center justify-between gap-2 rounded-md px-2 py-1 text-left text-xs transition-colors hover:bg-muted/70"
                                      >
                                        <span
                                          className={cn(
                                            "min-w-0 flex-1 font-mono font-medium text-foreground",
                                            ELLIPSIS,
                                          )}
                                        >
                                          {item.name}
                                        </span>
                                        <span className="flex shrink-0 items-center gap-1.5">
                                          {refLabel && (
                                            <Badge
                                              variant="secondary"
                                              className="font-mono text-[10px]"
                                            >
                                              {refLabel}
                                            </Badge>
                                          )}
                                          <span className="font-mono text-[11px] text-muted-foreground tabular-nums">
                                            {formatBytes(item.size_bytes)}
                                          </span>
                                        </span>
                                      </button>
                                    </li>
                                  );
                                },
                              )}
                            </ul>
                          </div>
                        ) : (
                          <div className="grid gap-1">
                            <div className="text-[11px] font-medium text-muted-foreground">
                              Registries
                            </div>
                            <ul className="m-0 grid list-none gap-1 p-0">
                              {bucket.registries.slice(0, 3).map((reg) => (
                                <li key={reg.id}>
                                  <button
                                    type="button"
                                    onClick={() =>
                                      onNavigate({
                                        ecosystem: bucket.id,
                                        registry: reg.slug,
                                      })
                                    }
                                    className="flex w-full items-center justify-between gap-2 rounded-md px-2 py-1 text-left text-xs transition-colors hover:bg-muted/70"
                                  >
                                    <span
                                      className={cn(
                                        "min-w-0 flex-1 font-medium text-foreground",
                                        ELLIPSIS,
                                      )}
                                    >
                                      {reg.display_name || reg.slug}
                                    </span>
                                    <span className="shrink-0 font-mono text-[11px] text-muted-foreground">
                                      Ready · empty
                                    </span>
                                  </button>
                                </li>
                              ))}
                            </ul>
                          </div>
                        )}
                      </CardContent>

                      <CardFooter className="border-t pt-4">
                        <Button
                          type="button"
                          size="sm"
                          variant="outline"
                          className="w-full justify-between"
                          onClick={() => onNavigate({ ecosystem: bucket.id })}
                        >
                          <span>Manage {profile.shortLabel}</span>
                          <ArrowRightIcon className="size-3.5" />
                        </Button>
                      </CardFooter>
                    </Card>
                  );
                })}
              </div>
            </section>
          )}

          {availableBuckets.length > 0 && (
            <section
              aria-labelledby="available-ecosystems"
              className="grid gap-3"
            >
              <div className="flex items-baseline justify-between gap-2">
                <h3
                  id="available-ecosystems"
                  className="m-0 text-sm font-semibold text-foreground"
                >
                  {activeBuckets.length > 0
                    ? "Enable Another Ecosystem"
                    : "Choose a Package Ecosystem"}
                </h3>
                <span className="text-xs text-muted-foreground">
                  Pre-configured protocol adapters with Xet storage
                </span>
              </div>
              <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                {availableBuckets.map((bucket) => {
                  const profile = ecosystemProfile(bucket.id);
                  return (
                    <div
                      key={bucket.id}
                      className="flex items-center justify-between gap-3 rounded-xl border border-dashed bg-muted/20 px-4 py-3 transition-colors hover:bg-muted/35"
                    >
                      <div className="flex min-w-0 flex-1 items-center gap-3">
                        <span
                          className={cn(
                            "flex size-9 shrink-0 items-center justify-center rounded-lg border",
                            profile.accentTileClass,
                          )}
                        >
                          <EcosystemIcon
                            ecosystem={bucket.id}
                            className="size-5"
                          />
                        </span>
                        <div className="min-w-0 flex-1">
                          <div
                            className={cn(
                              "text-sm font-semibold text-foreground",
                              ELLIPSIS,
                            )}
                          >
                            {profile.name}
                          </div>
                          <div
                            className={cn(
                              "text-xs text-muted-foreground",
                              ELLIPSIS,
                            )}
                          >
                            {profile.protocolBadge}
                          </div>
                        </div>
                      </div>
                      {owner ? (
                        <Button
                          type="button"
                          size="xs"
                          variant="outline"
                          className="shrink-0"
                          onClick={() => onOpenCreate(bucket.id)}
                        >
                          <PlusIcon />
                          Create
                        </Button>
                      ) : (
                        <Button
                          type="button"
                          size="xs"
                          variant="ghost"
                          className="shrink-0"
                          onClick={() => onNavigate({ ecosystem: bucket.id })}
                        >
                          Guide
                        </Button>
                      )}
                    </div>
                  );
                })}
              </div>
            </section>
          )}
        </>
      )}

      {registries.length > 0 && (
        <section aria-labelledby="all-org-registries" className="grid gap-3">
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="flex items-baseline gap-2">
              <h3
                id="all-org-registries"
                className="m-0 text-sm font-semibold text-foreground"
              >
                All Organization Registries
              </h3>
              <span className="text-xs text-muted-foreground tabular-nums">
                {tableRegistries.length} of {registries.length}
              </span>
            </div>

            {activeTypeList.length > 1 && (
              <div className="flex flex-wrap items-center gap-1">
                <Button
                  type="button"
                  size="xs"
                  variant={typeFilter === "all" ? "secondary" : "ghost"}
                  onClick={() => setTypeFilter("all")}
                >
                  All
                </Button>
                {activeTypeList.map((ecoId) => {
                  const prof = ecosystemProfile(ecoId);
                  return (
                    <Button
                      key={ecoId}
                      type="button"
                      size="xs"
                      variant={typeFilter === ecoId ? "secondary" : "ghost"}
                      onClick={() => setTypeFilter(ecoId)}
                    >
                      <EcosystemIcon ecosystem={ecoId} className="size-3.5" />
                      <span>{prof.shortLabel}</span>
                    </Button>
                  );
                })}
              </div>
            )}
          </div>

          <Card className="gap-0 overflow-hidden py-0">
            <Table>
              <TableHeader>
                <TableRow>
                  <TableHead>Registry</TableHead>
                  <TableHead>Type</TableHead>
                  <TableHead>Visibility</TableHead>
                  <TableHead className="text-right">Packages</TableHead>
                  <TableHead className="text-right">Storage</TableHead>
                  <TableHead>Activity</TableHead>
                  <TableHead className="text-right">Actions</TableHead>
                </TableRow>
              </TableHeader>
              <TableBody>
                {tableRegistries.length === 0 ? (
                  <TableRow>
                    <TableCell
                      colSpan={7}
                      className="py-8 text-center text-sm text-muted-foreground"
                    >
                      No registries match the current filter.
                    </TableCell>
                  </TableRow>
                ) : (
                  tableRegistries.map((reg) => {
                    const profile = ecosystemProfile(reg.ecosystem);
                    const s = stats[reg.id] ?? emptyStats();
                    const endpoint = ecosystemEndpointDisplay(
                      reg.ecosystem,
                      host,
                      organization.handle,
                      reg.slug,
                    );
                    const latestTs =
                      s.latest_updated_at_ms ?? reg.updated_at_ms;
                    return (
                      <TableRow key={reg.id}>
                        <TableCell className="max-w-md">
                          <div className="flex min-w-0 items-center gap-3">
                            <span
                              className={cn(
                                "flex size-8 shrink-0 items-center justify-center rounded-md border",
                                profile.accentTileClass,
                              )}
                            >
                              <EcosystemIcon
                                ecosystem={reg.ecosystem}
                                className="size-4.5"
                              />
                            </span>
                            <div className="min-w-0 flex-1">
                              <button
                                type="button"
                                onClick={() =>
                                  onNavigate({
                                    ecosystem: profile.id,
                                    registry: reg.slug,
                                  })
                                }
                                className={cn(
                                  "block max-w-full text-left text-sm font-semibold text-foreground hover:underline",
                                  ELLIPSIS,
                                )}
                              >
                                {reg.display_name || reg.slug}
                              </button>
                              <div
                                className={cn(
                                  "font-mono text-xs text-muted-foreground",
                                  ELLIPSIS,
                                )}
                              >
                                {endpoint}
                              </div>
                            </div>
                          </div>
                        </TableCell>
                        <TableCell>
                          <Badge
                            variant="outline"
                            className={cn(
                              "font-mono text-[11px]",
                              profile.accentBadgeClass,
                            )}
                          >
                            {profile.shortLabel}
                          </Badge>
                        </TableCell>
                        <TableCell>
                          <VisibilityPill visibility={reg.visibility} />
                        </TableCell>
                        <TableCell className="text-right font-mono text-xs tabular-nums whitespace-nowrap">
                          {s.package_count}{" "}
                          {s.package_count === 1
                            ? profile.itemLabel.toLowerCase()
                            : profile.itemLabelPlural.toLowerCase()}
                        </TableCell>
                        <TableCell className="text-right font-mono text-xs tabular-nums whitespace-nowrap">
                          {formatBytes(s.total_size_bytes)}
                        </TableCell>
                        <TableCell className="text-xs text-muted-foreground whitespace-nowrap">
                          <RelativeTime value={latestTs} />
                        </TableCell>
                        <TableCell className="text-right whitespace-nowrap">
                          <div className="inline-flex items-center gap-1">
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              onClick={() => onOpenIntegrate(reg)}
                            >
                              <TerminalIcon />
                              CLI
                            </Button>
                            <Button
                              type="button"
                              size="xs"
                              variant="ghost"
                              onClick={() =>
                                onNavigate({
                                  ecosystem: profile.id,
                                  registry: reg.slug,
                                  view: "tokens",
                                })
                              }
                            >
                              <KeyRoundIcon />
                              Tokens
                            </Button>
                            <Button
                              type="button"
                              size="xs"
                              variant="outline"
                              onClick={() =>
                                onNavigate({
                                  ecosystem: profile.id,
                                  registry: reg.slug,
                                })
                              }
                            >
                              Open
                              <ChevronRightIcon />
                            </Button>
                          </div>
                        </TableCell>
                      </TableRow>
                    );
                  })
                )}
              </TableBody>
            </Table>
          </Card>
        </section>
      )}
    </div>
  );
}

export function EcosystemDetailView({
  organization,
  ecosystem,
  registries,
  stats = {},
  owner,
  onNavigate,
  onOpenCreate,
  onOpenIntegrate,
}: {
  organization: Organization;
  ecosystem: PackageEcosystem;
  registries: RegistryRecord[];
  stats?: Record<string, RegistryUsageSummary>;
  owner: boolean;
  onNavigate: (params: PackagesRouteParams) => void;
  onOpenCreate: (ecosystem?: PackageEcosystem) => void;
  onOpenIntegrate: (registry: RegistryRecord) => void;
}) {
  const profile = ecosystemProfile(ecosystem);
  const host = registryHostFromLocation();
  const matching = registries.filter((reg) => reg.ecosystem === ecosystem);

  function openSampleItem(registrySlug: string, item: RegistrySampleItem) {
    if (ecosystem === "oci") {
      onNavigate({
        ecosystem,
        registry: registrySlug,
        image: item.name,
        ref: item.reference ?? "latest",
      });
    } else {
      onNavigate({
        ecosystem,
        registry: registrySlug,
        pkg: item.name,
        ver: item.reference ?? undefined,
      });
    }
  }

  return (
    <div className="grid gap-6">
      <div className="flex flex-wrap items-center justify-between gap-3 rounded-xl border bg-card px-4 py-3">
        <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm">
          <button
            type="button"
            onClick={() => onNavigate({})}
            className="font-medium text-muted-foreground hover:text-foreground hover:underline"
          >
            Packages
          </button>
          <ChevronRightIcon className="size-4 text-muted-foreground" />
          <span className="flex items-center gap-2 font-semibold text-foreground">
            <span
              className={cn(
                "flex size-7 items-center justify-center rounded-md border",
                profile.accentTileClass,
              )}
            >
              <EcosystemIcon ecosystem={ecosystem} className="size-4" />
            </span>
            <span>{profile.name}</span>
          </span>
          <Badge
            variant="outline"
            className={cn("font-mono text-[11px]", profile.accentBadgeClass)}
          >
            {profile.protocolBadge}
          </Badge>
        </div>
        {owner && (
          <Button
            type="button"
            size="sm"
            onClick={() => onOpenCreate(ecosystem)}
          >
            <PlusIcon />
            New {profile.shortLabel} Registry
          </Button>
        )}
      </div>

      <div className="grid gap-3 rounded-xl border bg-muted/25 p-4 md:grid-cols-[minmax(0,1.2fr)_minmax(0,1fr)]">
        <div className="grid gap-2">
          <div className="text-sm font-semibold text-foreground">
            {profile.shortLabel} Registry Capabilities
          </div>
          <ul className="m-0 grid list-disc gap-1 pl-4 text-xs text-muted-foreground">
            {profile.highlights.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
        <div className="grid content-start gap-1.5">
          <span className="text-xs font-medium text-muted-foreground">
            Canonical Endpoint Format
          </span>
          <div className="flex items-center gap-2 rounded-lg border bg-background px-3 py-2 font-mono text-xs">
            <span className={cn("min-w-0 flex-1", ELLIPSIS)}>
              {ecosystemEndpointDisplay(
                ecosystem,
                host,
                organization.handle,
                "<registry>",
              )}
            </span>
          </div>
        </div>
      </div>

      {matching.length === 0 ? (
        <Card className="border-dashed">
          <CardHeader>
            <CardTitle className="flex items-center gap-2.5 text-base">
              <span
                className={cn(
                  "flex size-8 items-center justify-center rounded-lg border",
                  profile.accentTileClass,
                )}
              >
                <EcosystemIcon ecosystem={ecosystem} className="size-4.5" />
              </span>
              <span>No {profile.shortLabel} registries yet</span>
            </CardTitle>
            <CardDescription>
              Create an isolated {profile.name} registry under{" "}
              <span className="font-mono">{organization.handle}</span> with
              scoped tokens, role visibility controls, and Xet deduplicated
              storage.
            </CardDescription>
          </CardHeader>
          {owner && (
            <CardContent>
              <Button type="button" onClick={() => onOpenCreate(ecosystem)}>
                <PlusIcon />
                Create {profile.shortLabel} Registry
              </Button>
            </CardContent>
          )}
        </Card>
      ) : (
        <div className="grid gap-4 lg:grid-cols-2">
          {matching.map((reg) => {
            const s = stats[reg.id] ?? emptyStats();
            const endpoint = ecosystemEndpointDisplay(
              reg.ecosystem,
              host,
              organization.handle,
              reg.slug,
            );
            return (
              <Card
                key={reg.id}
                className="flex flex-col justify-between gap-4"
              >
                <CardHeader className="gap-2">
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="min-w-0 flex-1">
                      <CardTitle className={cn("text-base", ELLIPSIS)}>
                        <button
                          type="button"
                          onClick={() =>
                            onNavigate({ ecosystem, registry: reg.slug })
                          }
                          className="max-w-full text-left hover:underline"
                        >
                          {reg.display_name || reg.slug}
                        </button>
                      </CardTitle>
                      <div className="mt-1 flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
                        <span className="font-mono">{reg.slug}</span>
                        {s.latest_updated_at_ms !== null && (
                          <>
                            <span>·</span>
                            <span>
                              Active{" "}
                              <RelativeTime value={s.latest_updated_at_ms} />
                            </span>
                          </>
                        )}
                      </div>
                    </div>
                    <VisibilityPill visibility={reg.visibility} />
                  </div>
                  {reg.description && (
                    <CardDescription className="line-clamp-2">
                      {reg.description}
                    </CardDescription>
                  )}
                </CardHeader>

                <CardContent className="grid flex-1 content-start gap-4">
                  <div className="flex items-center gap-2 rounded-lg border bg-muted/30 px-3 py-1.5 font-mono text-xs">
                    <span className={cn("min-w-0 flex-1", ELLIPSIS)}>
                      {endpoint}
                    </span>
                    <CopyButton value={endpoint} label="Copy" size="xs" />
                  </div>

                  <div className="grid grid-cols-3 gap-2 rounded-lg border px-3 py-2.5">
                    <div>
                      <div className="text-[11px] text-muted-foreground">
                        {profile.itemLabelPlural}
                      </div>
                      <div className="font-mono text-sm font-semibold tabular-nums">
                        {s.package_count}
                      </div>
                    </div>
                    <div>
                      <div className="text-[11px] text-muted-foreground">
                        {profile.versionLabelPlural}
                      </div>
                      <div className="font-mono text-sm font-semibold tabular-nums">
                        {s.version_count}
                      </div>
                    </div>
                    <div>
                      <div className="text-[11px] text-muted-foreground">
                        Storage
                      </div>
                      <div className="font-mono text-sm font-semibold tabular-nums">
                        {formatBytes(s.total_size_bytes)}
                      </div>
                    </div>
                  </div>

                  {s.sample_items.length > 0 ? (
                    <div className="grid gap-1.5">
                      <div className="text-xs font-medium text-muted-foreground">
                        Recent {profile.itemLabelPlural.toLowerCase()}
                      </div>
                      <div className="divide-y rounded-lg border">
                        {s.sample_items.map((item) => {
                          const refLabel = formatSampleRef(
                            ecosystem,
                            item.reference,
                          );
                          return (
                            <button
                              key={item.name}
                              type="button"
                              onClick={() => openSampleItem(reg.slug, item)}
                              className="flex w-full items-center justify-between gap-2 px-3 py-1.5 text-left text-xs transition-colors hover:bg-muted/50"
                            >
                              <span
                                className={cn(
                                  "min-w-0 flex-1 font-mono font-medium",
                                  ELLIPSIS,
                                )}
                              >
                                {item.name}
                              </span>
                              <span className="flex shrink-0 items-center gap-2">
                                {refLabel && (
                                  <Badge
                                    variant="secondary"
                                    className="font-mono text-[10px]"
                                  >
                                    {refLabel}
                                  </Badge>
                                )}
                                <span className="font-mono text-muted-foreground tabular-nums">
                                  {formatBytes(item.size_bytes)}
                                </span>
                              </span>
                            </button>
                          );
                        })}
                      </div>
                    </div>
                  ) : (
                    <div className="rounded-lg border border-dashed px-3 py-3 text-xs text-muted-foreground">
                      No {profile.itemLabelPlural.toLowerCase()} published yet.
                      Open the registry or view CLI setup snippets to publish.
                    </div>
                  )}
                </CardContent>

                <CardFooter className="flex flex-wrap items-center justify-between gap-2 border-t pt-4">
                  <div className="flex items-center gap-1.5">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      onClick={() => onOpenIntegrate(reg)}
                    >
                      <TerminalIcon />
                      Setup CLI
                    </Button>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      onClick={() =>
                        onNavigate({
                          ecosystem,
                          registry: reg.slug,
                          view: "tokens",
                        })
                      }
                    >
                      <KeyRoundIcon />
                      Tokens & Policy
                    </Button>
                  </div>
                  <Button
                    type="button"
                    size="sm"
                    onClick={() =>
                      onNavigate({ ecosystem, registry: reg.slug })
                    }
                  >
                    Open {profile.itemLabelPlural}
                    <ArrowRightIcon className="size-3.5" />
                  </Button>
                </CardFooter>
              </Card>
            );
          })}
        </div>
      )}
    </div>
  );
}
