import { useEffect, useState } from "react";
import {
  ChevronDownIcon,
  ChevronLeftIcon,
  ChevronRightIcon,
  GlobeIcon,
  LayersIcon,
  LockIcon,
  PackageIcon,
  PlusIcon,
  SearchIcon,
  TerminalIcon,
  UsersIcon,
} from "lucide-react";
import { RelativeTime } from "@/components/discussion/time";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useRequest } from "@/lib/api";
import type { Organization } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import { cn } from "@/lib/utils";
import {
  ECOSYSTEM_LIST,
  ecosystemEndpointDisplay,
  packagesHref,
  registryHostFromLocation,
  registryPageUrl,
  shortDigest,
  visibilityLabel,
  type PackageEcosystem,
  type RegistriesResponse,
  type RegistryRecord,
  type RegistryUsageSummary,
} from "./api";
import { CopyButton } from "./copy-button";
import { EcosystemIcon, ecosystemProfile } from "./ecosystem-meta";

function RegistryUsage({
  organization,
  registry,
}: {
  organization: Organization;
  registry: RegistryRecord;
}) {
  const state = useRequest<RegistryUsageSummary>(
    `/api/package-registries/${registry.id}/usage`,
  );
  const profile = ecosystemProfile(registry.ecosystem);
  return (
    <Result state={state} timingLabel="Registry usage">
      {(usage) => (
        <div className="grid min-w-0 gap-3 rounded-md bg-muted/40 p-3 text-sm">
          <dl className="m-0 grid grid-cols-2 gap-3 sm:grid-cols-4">
            {[
              [profile.itemLabelPlural, usage.package_count.toLocaleString()],
              [
                profile.versionLabelPlural,
                usage.version_count.toLocaleString(),
              ],
              [profile.assetLabelPlural, usage.asset_count.toLocaleString()],
              ["Logical size", formatBytes(usage.total_size_bytes)],
            ].map(([name, value]) => (
              <div key={name}>
                <dt className="text-xs text-muted-foreground">{name}</dt>
                <dd className="m-0 text-base font-semibold tabular-nums">
                  {value}
                </dd>
              </div>
            ))}
          </dl>
          {usage.sample_items.length === 0 ? (
            <p className="m-0 text-muted-foreground">
              No packages published yet. Open CLI &amp; CI setup to publish the
              first one.
            </p>
          ) : (
            <div className="grid min-w-0 gap-2 border-t pt-3">
              <h4 className="m-0 text-xs font-medium text-muted-foreground">
                Recently updated
              </h4>
              {usage.sample_items.map((item) => {
                const ref = item.reference ?? undefined;
                const coordinate =
                  profile.id === "oci"
                    ? { image: item.name, ref }
                    : { pkg: item.name, ver: ref };
                return (
                  <div
                    key={item.name}
                    className="flex min-w-0 flex-wrap items-baseline gap-x-3 gap-y-1 text-xs"
                  >
                    <Link
                      href={packagesHref(organization, {
                        ecosystem: profile.id,
                        registry: registry.slug,
                        ...coordinate,
                      })}
                      className="wrap-anywhere font-mono text-sm"
                    >
                      {item.name}
                    </Link>
                    {ref && (
                      <span className="max-w-full truncate font-mono">
                        {ref.startsWith("sha256:") ? shortDigest(ref) : ref}
                      </span>
                    )}
                    <span className="ml-auto text-muted-foreground">
                      {formatBytes(item.size_bytes)}
                    </span>
                    <RelativeTime value={item.updated_at_ms} />
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}
    </Result>
  );
}

function RegistryRow({
  organization,
  registry,
  onOpenIntegrate,
}: {
  organization: Organization;
  registry: RegistryRecord;
  onOpenIntegrate: (registry: RegistryRecord) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const profile = ecosystemProfile(registry.ecosystem);
  const Visibility = {
    private: LockIcon,
    internal: UsersIcon,
    public: GlobeIcon,
  }[registry.visibility];
  const endpoint = ecosystemEndpointDisplay(
    profile.id,
    registryHostFromLocation(),
    registry.owner,
    registry.slug,
  );
  return (
    <li className="grid min-w-0 gap-3 p-4">
      <div className="flex min-w-0 flex-wrap items-center gap-3">
        <div className="flex min-w-0 flex-1 basis-64 items-start gap-3">
          <span
            className={cn(
              "flex size-10 shrink-0 items-center justify-center rounded-lg border",
              profile.accentTileClass,
            )}
          >
            <EcosystemIcon ecosystem={profile.id} className="size-6" />
          </span>
          <div className="grid min-w-0 gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <Link
                className="wrap-anywhere text-base font-semibold"
                href={packagesHref(organization, {
                  ecosystem: profile.id,
                  registry: registry.slug,
                })}
              >
                {registry.display_name || registry.slug}
              </Link>
              <Badge variant="outline" className="gap-1 font-normal">
                <Visibility className="size-3" />
                {visibilityLabel(registry.visibility)}
              </Badge>
            </div>
            <div className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
              <span>{profile.shortLabel}</span>·
              <code className="wrap-anywhere">
                {registry.owner}/{registry.slug}
              </code>
              <CopyButton
                size="icon-xs"
                variant="ghost"
                label={`Copy endpoint for ${registry.slug}`}
                value={endpoint}
              />
            </div>
            {registry.description && (
              <p
                dir="auto"
                className="m-0 line-clamp-2 wrap-anywhere text-sm text-muted-foreground"
              >
                {registry.description}
              </p>
            )}
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="ghost"
            aria-expanded={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            Activity{" "}
            <ChevronDownIcon className={cn(expanded && "rotate-180")} />
          </Button>
          <Button
            size="sm"
            variant="outline"
            onClick={() => onOpenIntegrate(registry)}
          >
            <TerminalIcon /> CLI &amp; CI setup
          </Button>
        </div>
      </div>
      {expanded && (
        <RegistryUsage registry={registry} organization={organization} />
      )}
    </li>
  );
}

export function EcosystemDashboard({
  organization,
  ecosystem,
  owner,
  onOpenCreate,
  onOpenIntegrate,
  registriesUrl,
}: {
  organization: Organization;
  ecosystem?: PackageEcosystem;
  owner: boolean;
  onOpenCreate: (ecosystem?: PackageEcosystem) => void;
  onOpenIntegrate: (registry: RegistryRecord) => void;
  registriesUrl: string;
}) {
  const [filter, setFilter] = useState("");
  const [prefix, setPrefix] = useState("");
  const [cursors, setCursors] = useState<string[]>([]);
  useEffect(() => {
    const next = filter.trim().toLowerCase();
    if (next === prefix) return;
    const timer = setTimeout(() => {
      setPrefix(next);
      setCursors([]);
    }, 250);
    return () => clearTimeout(timer);
  }, [filter, prefix]);
  const invalid = !/^[a-z0-9_-]*$/.test(prefix);
  const state = useRequest<RegistriesResponse>(
    invalid
      ? null
      : registryPageUrl(registriesUrl, ecosystem, prefix, cursors.at(-1)),
  );
  const profile = ecosystem && ecosystemProfile(ecosystem);
  return (
    <div className="grid min-w-0 items-start gap-5 md:grid-cols-[13rem_minmax(0,1fr)]">
      <nav
        aria-label="Registry ecosystems"
        className="flex flex-wrap gap-1 md:grid"
      >
        <Button
          asChild
          className="justify-start gap-2"
          variant={ecosystem ? "ghost" : "secondary"}
        >
          <Link
            aria-current={!ecosystem ? "page" : undefined}
            href={packagesHref(organization)}
          >
            <LayersIcon /> All registries
          </Link>
        </Button>
        {ECOSYSTEM_LIST.map((eco) => (
          <Button
            asChild
            key={eco.id}
            className="justify-start gap-2"
            variant={eco.id === ecosystem ? "secondary" : "ghost"}
          >
            <Link
              aria-current={eco.id === ecosystem ? "page" : undefined}
              href={packagesHref(organization, { ecosystem: eco.id })}
            >
              <EcosystemIcon ecosystem={eco.id} className="size-4" />
              {eco.id === "oci" ? "OCI & Helm" : eco.shortLabel}
            </Link>
          </Button>
        ))}
      </nav>
      <section aria-label="Package registries" className="grid min-w-0 gap-3">
        <div className="flex min-w-0 flex-wrap items-center justify-between gap-3">
          <h3 className="m-0 text-base font-semibold">
            {profile ? profile.name : "All registries"}
          </h3>
          <div className="relative w-full sm:max-w-xs">
            <SearchIcon className="pointer-events-none absolute top-2 left-2.5 size-4 text-muted-foreground" />
            <Input
              type="search"
              className="pl-8"
              placeholder="Filter by slug prefix…"
              aria-label="Filter by slug prefix"
              value={filter}
              maxLength={64}
              onChange={(e) => setFilter(e.target.value)}
            />
          </div>
        </div>
        {invalid ? (
          <p role="alert" className="text-sm">
            Use letters, digits, hyphens or underscores.
          </p>
        ) : (
          <Result state={state} timingLabel="Package registries">
            {({ registries, next_slug }) => (
              <>
                {registries.length > 0 ? (
                  <ul className="m-0 grid min-w-0 list-none divide-y rounded-lg border bg-card p-0">
                    {registries.map((registry) => (
                      <RegistryRow
                        key={registry.id}
                        organization={organization}
                        registry={registry}
                        onOpenIntegrate={onOpenIntegrate}
                      />
                    ))}
                  </ul>
                ) : (
                  <div className="grid justify-items-center gap-3 rounded-lg border border-dashed px-4 py-12 text-center">
                    {profile ? (
                      <EcosystemIcon
                        ecosystem={profile.id}
                        className="size-9"
                      />
                    ) : (
                      <PackageIcon className="size-9 text-muted-foreground" />
                    )}
                    <p className="m-0 font-medium">
                      {prefix || cursors.length
                        ? "No matching registries"
                        : `No ${profile ? profile.shortLabel + " " : ""}registries yet`}
                    </p>
                    {prefix ? (
                      <Button variant="outline" onClick={() => setFilter("")}>
                        Clear filter
                      </Button>
                    ) : (
                      !cursors.length &&
                      (owner ? (
                        <Button
                          variant="outline"
                          onClick={() => onOpenCreate(ecosystem)}
                        >
                          <PlusIcon /> Create {profile?.shortLabel} registry
                        </Button>
                      ) : (
                        <p className="m-0 text-sm text-muted-foreground">
                          An organization owner can create a registry here.
                        </p>
                      ))
                    )}
                  </div>
                )}
                {(cursors.length > 0 || next_slug) && (
                  <div className="flex items-center justify-between gap-2">
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={!cursors.length}
                      onClick={() => setCursors(cursors.slice(0, -1))}
                    >
                      <ChevronLeftIcon /> Previous
                    </Button>
                    <span
                      role="status"
                      className="text-xs text-muted-foreground"
                    >
                      Page {cursors.length + 1}
                    </span>
                    <Button
                      variant="outline"
                      size="sm"
                      disabled={!next_slug}
                      onClick={() =>
                        next_slug && setCursors([...cursors, next_slug])
                      }
                    >
                      Next <ChevronRightIcon />
                    </Button>
                  </div>
                )}
              </>
            )}
          </Result>
        )}
      </section>
    </div>
  );
}
