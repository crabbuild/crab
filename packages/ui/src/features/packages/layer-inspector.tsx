import { useEffect, useMemo, useState } from "react";
import {
  ArrowLeftIcon,
  BoxesIcon,
  CpuIcon,
  FileJsonIcon,
  HistoryIcon,
  LayersIcon,
  RotateCcwIcon,
  ShieldCheckIcon,
  TagIcon,
  TerminalIcon,
  Trash2Icon,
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
  buildIntegrationSnippets,
  formatPlatform,
  isHelmChart,
  mutatePackage,
  normalizeDockerInstruction,
  registryHostFromLocation,
  shortDigest,
  summarizeXetLayers,
  visibilityLabel,
  type InspectLayerView,
  type InspectResponse,
  type RegistryRecord,
  type VersionsResponse,
} from "./api";
import { VersionActionDialog, type VersionAction } from "./deleted-versions";
import { CopyButton } from "./copy-button";
import { IntegrationDialog } from "./integration-dialog";

const LAYER_SEGMENT_COLORS = [
  "bg-info/80",
  "bg-success/80",
  "bg-warning/80",
  "bg-done/80",
  "bg-foreground/75",
];

function LayerBarSegment({
  layer,
  totalBytes,
  selected,
  onSelect,
}: {
  layer: InspectLayerView;
  totalBytes: number;
  selected: boolean;
  onSelect: () => void;
}) {
  const pct = totalBytes > 0 ? (layer.size / totalBytes) * 100 : 0;
  const color =
    layer.storage_kind === "xet"
      ? "bg-success"
      : LAYER_SEGMENT_COLORS[layer.index % LAYER_SEGMENT_COLORS.length];
  return (
    <button
      type="button"
      onClick={onSelect}
      title={`Layer #${layer.index} · ${formatBytes(layer.size)} (${layer.storage_kind === "xet" ? "Xet CDC" : "Whole"})`}
      style={{ flexGrow: Math.max(layer.size, 1024), minWidth: "8px" }}
      className={`h-4 rounded-xs transition-all ${color} ${
        selected
          ? "ring-2 ring-foreground ring-offset-1 ring-offset-background"
          : "opacity-85 hover:opacity-100"
      }`}
      aria-label={`Layer ${layer.index}, ${formatBytes(layer.size)}, ${pct.toFixed(1)}%`}
    />
  );
}

export function LayerInspector({
  registry,
  image,
  reference,
  csrf,
  canWrite,
  initialSubtab = "layers",
  onBack,
  onSelectReference,
  onChangeSubtab,
  onManageTokens,
}: {
  registry: RegistryRecord;
  image: string;
  reference: string;
  csrf: string;
  canWrite: boolean;
  initialSubtab?: string;
  onBack: () => void;
  onSelectReference: (nextRef: string, subtab?: string) => void;
  onChangeSubtab: (subtab: string) => void;
  onManageTokens?: () => void;
}) {
  const [rev, setRev] = useState(0);
  const [selectedLayerIdx, setSelectedLayerIdx] = useState(0);
  const [envFilter, setEnvFilter] = useState("");
  const [integrateOpen, setIntegrateOpen] = useState(false);
  const [parentIndexRef, setParentIndexRef] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string>();
  const [target, setTarget] = useState<VersionAction>();
  const [actionBusy, setActionBusy] = useState(false);

  const [aliasDigest, setAliasDigest] = useState("");
  const [aliasTag, setAliasTag] = useState("");

  const activeSubtab = [
    "layers",
    "config",
    "versions",
    "referrers",
    "raw",
  ].includes(initialSubtab)
    ? initialSubtab
    : "layers";

  const inspectUrl = `/api/package-registries/${encodeURIComponent(registry.id)}/inspect?image=${encodeURIComponent(image)}&reference=${encodeURIComponent(reference)}&include_deleted=true`;
  const inspectState = useRequest<InspectResponse>(
    inspectUrl,
    undefined,
    undefined,
    { revision: rev },
  );

  const versionsUrl = `/api/package-registries/${encodeURIComponent(registry.id)}/versions?image=${encodeURIComponent(image)}&limit=50`;
  const [cursors, setCursors] = useState<string[]>([]);
  const cursor = cursors.at(-1);
  const versionsState = useRequest<VersionsResponse>(
    activeSubtab !== "versions"
      ? null
      : cursor
        ? `${versionsUrl}&cursor=${encodeURIComponent(cursor)}`
        : versionsUrl,
    undefined,
    undefined,
    { revision: rev },
  );

  useEffect(() => {
    setSelectedLayerIdx(0);
    setActionError(undefined);
  }, [image, reference]);

  const host = registryHostFromLocation();
  const snippets = buildIntegrationSnippets({
    host,
    owner: registry.owner,
    registrySlug: registry.slug,
    image,
    reference,
  });
  const helmChart = isHelmChart(inspectState.data?.manifest);
  const pullCommand = helmChart ? snippets.helmPull : snippets.dockerPull;

  const currentTagRevision = useMemo(() => {
    const trimmed = aliasTag.trim();
    if (!trimmed || !versionsState.data) return 0;
    for (const item of versionsState.data.items) {
      const found = item.tags.find((t) => t.tag === trimmed);
      if (found) return found.revision;
    }
    return 0;
  }, [aliasTag, versionsState.data]);

  async function assignAlias(event: React.FormEvent) {
    event.preventDefault();
    const targetDigest = aliasDigest.trim();
    const tag = aliasTag.trim();
    if (!targetDigest || !tag) return;
    setActionBusy(true);
    setActionError(undefined);
    try {
      await mutatePackage(
        csrf,
        `/api/package-registries/${encodeURIComponent(registry.id)}/aliases`,
        "PUT",
        {
          image,
          tag,
          target_digest: targetDigest,
          expected_revision: currentTagRevision,
        },
      );
      setAliasTag("");
      setRev((v) => v + 1);
    } catch (error) {
      setActionError(
        error instanceof Error ? error.message : "Failed to assign tag alias",
      );
    } finally {
      setActionBusy(false);
    }
  }

  return (
    <div className="grid min-w-0 grid-cols-1 gap-5">
      {canWrite && target && (
        <VersionActionDialog
          registry={registry}
          csrf={csrf}
          target={target}
          onClose={() => setTarget(undefined)}
          onChanged={() => {
            // Deletion unassigns the tag in the URL. The digest still opens the deleted manifest.
            if (
              target.action === "delete" &&
              target.version === inspectState.data?.manifest.digest &&
              reference !== target.version
            ) {
              onSelectReference(target.version);
            }
            setRev((value) => value + 1);
          }}
        />
      )}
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
              Images
            </Button>
            <span>/</span>
            <span className="font-mono">
              {registry.owner}/{registry.slug}
            </span>
            <Badge variant="outline">
              {visibilityLabel(registry.visibility)}
            </Badge>
          </div>
          <div className="flex flex-wrap items-center gap-2">
            <h2 className="m-0 font-mono text-lg font-semibold wrap-anywhere">
              {image}
            </h2>
            <Badge variant="secondary" className="font-mono">
              {reference.startsWith("sha256:")
                ? shortDigest(reference)
                : `:${reference}`}
            </Badge>
          </div>
          {inspectState.data?.manifest.deleted_at_ms === null && (
            <div className="flex flex-wrap items-center gap-2 font-mono text-xs text-muted-foreground">
              <span className="truncate">{pullCommand}</span>
              <CopyButton value={pullCommand} label="Copy pull" size="xs" />
            </div>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          {parentIndexRef && (
            <Button
              type="button"
              size="sm"
              variant="outline"
              onClick={() => {
                const backTo = parentIndexRef;
                setParentIndexRef(null);
                onSelectReference(backTo);
              }}
            >
              <BoxesIcon />
              Back to index (
              {parentIndexRef.startsWith("sha256:")
                ? shortDigest(parentIndexRef)
                : `:${parentIndexRef}`}
              )
            </Button>
          )}
          <Button
            type="button"
            size="sm"
            variant="default"
            disabled={inspectState.data?.manifest.deleted_at_ms !== null}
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
        owner={registry.owner}
        registrySlug={registry.slug}
        image={image}
        reference={reference}
        helmChart={helmChart}
        onManageTokens={onManageTokens}
      />

      <Result state={inspectState} timingLabel="Image inspection">
        {(data) => {
          const xetSummary = summarizeXetLayers(data.layers);
          const selectedLayer =
            data.layers[selectedLayerIdx] ?? data.layers[0] ?? null;
          const filteredEnv = (data.config?.env ?? []).filter((entry) =>
            entry.toLowerCase().includes(envFilter.trim().toLowerCase()),
          );
          const labels = Object.entries(data.config?.labels ?? {});

          return (
            <div className="grid gap-5">
              {data.manifest.deleted_at_ms !== null && (
                <div
                  role="status"
                  className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-warning/40 bg-warning/10 px-4 py-2.5 text-sm"
                >
                  <span>
                    This manifest version was soft-deleted and is hidden from
                    pulls until restored.
                  </span>
                  {canWrite && (
                    <Button
                      type="button"
                      size="xs"
                      variant="outline"
                      disabled={actionBusy}
                      onClick={() =>
                        setTarget({
                          name: image,
                          version: data.manifest.digest,
                          action: "restore",
                        })
                      }
                    >
                      <RotateCcwIcon />
                      Restore
                    </Button>
                  )}
                </div>
              )}

              <div className="grid gap-3 sm:grid-cols-2 lg:grid-cols-4">
                <Card size="sm">
                  <CardHeader>
                    <CardDescription>Image Footprint</CardDescription>
                    <CardTitle className="font-mono text-xl">
                      {formatBytes(xetSummary.totalBytes)}
                    </CardTitle>
                  </CardHeader>
                  <CardContent className="flex flex-wrap items-center gap-1.5 text-xs text-muted-foreground">
                    <CpuIcon className="size-3.5" />
                    <span>
                      {data.config
                        ? formatPlatform(
                            data.config.os,
                            data.config.architecture,
                            data.config.variant,
                          )
                        : "Artifact manifest"}
                    </span>
                    <span>· {data.layers.length} layers</span>
                  </CardContent>
                </Card>

                <Card size="sm">
                  <CardHeader>
                    <CardDescription>Xet Chunk Engine</CardDescription>
                    <CardTitle className="text-xl">
                      {xetSummary.xetLayers > 0
                        ? `${xetSummary.totalChunks.toLocaleString()} chunks`
                        : "Whole blobs"}
                    </CardTitle>
                  </CardHeader>
                  <CardContent className="text-xs text-muted-foreground">
                    {xetSummary.xetLayers > 0 ? (
                      <span>
                        {xetSummary.xetLayers} Xet layers ·{" "}
                        {xetSummary.uniqueXorbs} XORBs ·{" "}
                        {xetSummary.dedupRatioLabel}
                      </span>
                    ) : (
                      <span>
                        {xetSummary.wholeLayers} whole layers (below 16 MiB Xet
                        CDC threshold)
                      </span>
                    )}
                  </CardContent>
                </Card>

                <Card size="sm">
                  <CardHeader>
                    <CardDescription>Tags on Digest</CardDescription>
                    <CardTitle className="text-xl">
                      {data.tags.length}
                    </CardTitle>
                  </CardHeader>
                  <CardContent className="flex flex-wrap gap-1">
                    {data.tags.length > 0 ? (
                      data.tags.map((t) => (
                        <Badge
                          key={t.tag}
                          variant="outline"
                          className="font-mono"
                        >
                          {t.tag}
                        </Badge>
                      ))
                    ) : (
                      <span className="text-xs text-muted-foreground">
                        Untagged digest
                      </span>
                    )}
                  </CardContent>
                </Card>

                <Card size="sm">
                  <CardHeader>
                    <CardDescription>OCI 1.1 Referrers</CardDescription>
                    <CardTitle className="text-xl">
                      {data.referrers.length}
                    </CardTitle>
                  </CardHeader>
                  <CardContent className="flex items-center gap-1.5 text-xs text-muted-foreground">
                    <ShieldCheckIcon className="size-3.5" />
                    <span>
                      {data.referrers.length > 0
                        ? "SBOM / signatures attached"
                        : "No attached artifacts yet"}
                    </span>
                  </CardContent>
                </Card>
              </div>

              {data.is_index && data.platforms.length > 0 && (
                <Card size="sm">
                  <CardHeader>
                    <CardTitle className="flex items-center gap-2 text-sm">
                      <BoxesIcon className="size-4 text-muted-foreground" />
                      <span>
                        Multi-Architecture Image Index ({data.platforms.length}{" "}
                        platforms)
                      </span>
                    </CardTitle>
                    <CardDescription>
                      Currently inspecting layers & config for{" "}
                      <code className="text-xs">
                        {shortDigest(data.target_manifest.digest)}
                      </code>
                      . Select another platform manifest to inspect its layers:
                    </CardDescription>
                  </CardHeader>
                  <CardContent className="flex flex-wrap gap-2">
                    {data.platforms.map((plat) => {
                      const active =
                        plat.digest === data.target_manifest.digest;
                      return (
                        <Button
                          key={plat.digest}
                          type="button"
                          size="sm"
                          variant={active ? "default" : "outline"}
                          disabled={!plat.present}
                          onClick={() => {
                            setParentIndexRef(reference);
                            onSelectReference(plat.digest, activeSubtab);
                          }}
                        >
                          <span className="font-mono">
                            {formatPlatform(
                              plat.os,
                              plat.architecture,
                              plat.variant,
                            )}
                          </span>
                          <span className="text-xs opacity-75">
                            {shortDigest(plat.digest, 8)}
                          </span>
                        </Button>
                      );
                    })}
                  </CardContent>
                </Card>
              )}

              <Tabs
                value={activeSubtab}
                onValueChange={onChangeSubtab}
                className="min-w-0"
              >
                <TabsList
                  variant="line"
                  className="max-w-full justify-start overflow-x-auto border-b pb-1"
                >
                  <TabsTrigger value="layers">
                    <LayersIcon />
                    Layers & History ({data.layers.length})
                  </TabsTrigger>
                  <TabsTrigger value="config">Configuration</TabsTrigger>
                  <TabsTrigger value="versions">
                    <TagIcon />
                    Versions & Tags
                  </TabsTrigger>
                  <TabsTrigger value="referrers">
                    <ShieldCheckIcon />
                    Referrers ({data.referrers.length})
                  </TabsTrigger>
                  <TabsTrigger value="raw">
                    <FileJsonIcon />
                    Raw Manifest
                  </TabsTrigger>
                </TabsList>

                <TabsContent value="layers" className="mt-4 grid gap-4">
                  {data.layers.length === 0 ? (
                    <Card>
                      <CardContent className="py-8 text-center text-sm text-muted-foreground">
                        This manifest does not contain filesystem layers.
                      </CardContent>
                    </Card>
                  ) : (
                    <>
                      <Card size="sm">
                        <CardHeader className="pb-1">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <CardTitle className="text-sm">
                              Layer Composition
                            </CardTitle>
                            <div className="flex items-center gap-3 text-xs text-muted-foreground">
                              <span className="inline-flex items-center gap-1">
                                <span className="size-2.5 rounded-xs bg-success" />
                                Xet CDC
                              </span>
                              <span className="inline-flex items-center gap-1">
                                <span className="size-2.5 rounded-xs bg-info/80" />
                                Whole Blob
                              </span>
                            </div>
                          </div>
                        </CardHeader>
                        <CardContent>
                          <div className="flex w-full gap-1 rounded-md border bg-muted/40 p-1.5">
                            {data.layers.map((layer) => (
                              <LayerBarSegment
                                key={`${layer.index}-${layer.digest}`}
                                layer={layer}
                                totalBytes={xetSummary.totalBytes}
                                selected={selectedLayer?.index === layer.index}
                                onSelect={() =>
                                  setSelectedLayerIdx(layer.index)
                                }
                              />
                            ))}
                          </div>
                        </CardContent>
                      </Card>

                      <div className="grid items-start gap-4 lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
                        <Card className="gap-0 py-0">
                          <div className="border-b px-4 py-3 text-xs font-semibold tracking-wide text-muted-foreground uppercase">
                            Ordered Layers ({data.layers.length})
                          </div>
                          <div className="divide-y">
                            {data.layers.map((layer) => {
                              const instr = normalizeDockerInstruction(
                                layer.created_by,
                              );
                              const active =
                                selectedLayer?.index === layer.index;
                              return (
                                <button
                                  key={`${layer.index}-${layer.digest}`}
                                  type="button"
                                  onClick={() =>
                                    setSelectedLayerIdx(layer.index)
                                  }
                                  className={`grid w-full gap-1.5 px-4 py-3 text-left transition-colors ${
                                    active ? "bg-muted/70" : "hover:bg-muted/35"
                                  }`}
                                >
                                  <div className="flex flex-wrap items-center justify-between gap-2">
                                    <div className="flex items-center gap-2">
                                      <span className="font-mono text-xs text-muted-foreground">
                                        #{layer.index}
                                      </span>
                                      <Badge
                                        variant={
                                          instr.kind === "COPY" ||
                                          instr.kind === "ADD"
                                            ? "info"
                                            : "outline"
                                        }
                                        className="font-mono"
                                      >
                                        {instr.kind}
                                      </Badge>
                                      {layer.storage_kind === "xet" && (
                                        <Badge variant="success">Xet CDC</Badge>
                                      )}
                                    </div>
                                    <span className="font-mono text-xs font-medium">
                                      {formatBytes(layer.size)}
                                    </span>
                                  </div>
                                  <div className="truncate font-mono text-xs text-foreground">
                                    {instr.command}
                                  </div>
                                  <div className="flex flex-wrap items-center justify-between gap-2 text-xs text-muted-foreground">
                                    <span className="font-mono">
                                      {shortDigest(layer.digest)}
                                    </span>
                                    {layer.xet_recipe && (
                                      <span>
                                        {layer.xet_recipe.chunk_count.toLocaleString()}{" "}
                                        chunks · {layer.xet_recipe.unique_xorbs}{" "}
                                        XORBs
                                      </span>
                                    )}
                                  </div>
                                </button>
                              );
                            })}
                          </div>
                        </Card>

                        {selectedLayer && (
                          <Card>
                            <CardHeader className="border-b">
                              <div className="flex flex-wrap items-center justify-between gap-2">
                                <CardTitle className="text-sm">
                                  Layer #{selectedLayer.index} Details
                                </CardTitle>
                                <Badge
                                  variant={
                                    selectedLayer.storage_kind === "xet"
                                      ? "success"
                                      : "outline"
                                  }
                                >
                                  {selectedLayer.storage_kind === "xet"
                                    ? "Xet Chunked"
                                    : "Whole Object"}
                                </Badge>
                              </div>
                              <CardDescription className="font-mono text-xs">
                                {selectedLayer.media_type}
                              </CardDescription>
                            </CardHeader>
                            <CardContent className="grid gap-4 text-xs">
                              <div className="grid gap-1">
                                <span className="font-semibold text-muted-foreground">
                                  Compressed Blob Digest
                                </span>
                                <div className="flex items-center gap-2 rounded-md border bg-muted/30 px-2.5 py-1.5 font-mono">
                                  <span className="min-w-0 flex-1 break-all">
                                    {selectedLayer.digest}
                                  </span>
                                  <CopyButton
                                    value={selectedLayer.digest}
                                    size="icon-xs"
                                    label="Copy digest"
                                  />
                                </div>
                              </div>

                              {selectedLayer.diff_id && (
                                <div className="grid gap-1">
                                  <span className="font-semibold text-muted-foreground">
                                    Uncompressed RootFS DiffID
                                  </span>
                                  <div className="flex items-center gap-2 rounded-md border bg-muted/30 px-2.5 py-1.5 font-mono">
                                    <span className="min-w-0 flex-1 break-all">
                                      {selectedLayer.diff_id}
                                    </span>
                                    <CopyButton
                                      value={selectedLayer.diff_id}
                                      size="icon-xs"
                                      label="Copy DiffID"
                                    />
                                  </div>
                                </div>
                              )}

                              <div className="grid gap-1">
                                <span className="font-semibold text-muted-foreground">
                                  Dockerfile Instruction
                                </span>
                                <pre className="m-0 overflow-x-auto rounded-md border bg-muted/30 p-2.5 font-mono text-xs whitespace-pre-wrap">
                                  {selectedLayer.created_by ??
                                    "No build history instruction recorded"}
                                </pre>
                              </div>

                              {selectedLayer.xet_recipe && (
                                <div className="grid gap-2 rounded-lg border border-success/40 bg-success/10 p-3">
                                  <div className="font-semibold text-foreground">
                                    Xet Content-Defined Chunking Recipe (v
                                    {selectedLayer.xet_recipe.version})
                                  </div>
                                  <dl className="m-0 grid grid-cols-2 gap-2">
                                    <div>
                                      <dt className="text-muted-foreground">
                                        CDC Chunks
                                      </dt>
                                      <dd className="m-0 font-mono font-semibold">
                                        {selectedLayer.xet_recipe.chunk_count.toLocaleString()}
                                      </dd>
                                    </div>
                                    <div>
                                      <dt className="text-muted-foreground">
                                        Unique XORBs
                                      </dt>
                                      <dd className="m-0 font-mono font-semibold">
                                        {selectedLayer.xet_recipe.unique_xorbs}
                                      </dd>
                                    </div>
                                    <div>
                                      <dt className="text-muted-foreground">
                                        Packed XORB Size
                                      </dt>
                                      <dd className="m-0 font-mono font-semibold">
                                        {formatBytes(
                                          selectedLayer.xet_recipe.packed_bytes,
                                        )}
                                      </dd>
                                    </div>
                                    <div>
                                      <dt className="text-muted-foreground">
                                        Term Spans
                                      </dt>
                                      <dd className="m-0 font-mono font-semibold">
                                        {selectedLayer.xet_recipe.term_count}
                                      </dd>
                                    </div>
                                  </dl>
                                </div>
                              )}

                              {Object.keys(selectedLayer.annotations).length >
                                0 && (
                                <div className="grid gap-1">
                                  <span className="font-semibold text-muted-foreground">
                                    Annotations
                                  </span>
                                  <div className="rounded-md border p-2 font-mono">
                                    {Object.entries(
                                      selectedLayer.annotations,
                                    ).map(([k, v]) => (
                                      <div key={k} className="break-all">
                                        <span className="text-muted-foreground">
                                          {k}:{" "}
                                        </span>
                                        {v}
                                      </div>
                                    ))}
                                  </div>
                                </div>
                              )}
                            </CardContent>
                          </Card>
                        )}
                      </div>

                      {data.config && data.config.history.length > 0 && (
                        <Card>
                          <CardHeader className="border-b">
                            <CardTitle className="flex items-center gap-2 text-sm">
                              <HistoryIcon className="size-4 text-muted-foreground" />
                              <span>
                                Complete Dockerfile Build History (
                                {data.config.history.length} steps)
                              </span>
                            </CardTitle>
                          </CardHeader>
                          <CardContent className="p-0">
                            <div className="divide-y">
                              {data.config.history.map((step) => {
                                const instr = normalizeDockerInstruction(
                                  step.created_by,
                                );
                                const matchedLayer = step.matched_layer_digest
                                  ? data.layers.find(
                                      (l) =>
                                        l.digest === step.matched_layer_digest,
                                    )
                                  : undefined;
                                return (
                                  <div
                                    key={step.index}
                                    className="flex flex-wrap items-center justify-between gap-2 px-4 py-2.5 text-xs"
                                  >
                                    <div className="flex min-w-0 flex-1 items-center gap-2">
                                      <span className="w-6 shrink-0 font-mono text-muted-foreground">
                                        #{step.index + 1}
                                      </span>
                                      <Badge
                                        variant={
                                          step.empty_layer
                                            ? "outline"
                                            : "secondary"
                                        }
                                        className="font-mono"
                                      >
                                        {instr.kind}
                                      </Badge>
                                      <span className="min-w-0 flex-1 truncate font-mono">
                                        {instr.command}
                                      </span>
                                    </div>
                                    {matchedLayer ? (
                                      <Button
                                        type="button"
                                        size="xs"
                                        variant="ghost"
                                        onClick={() =>
                                          setSelectedLayerIdx(
                                            matchedLayer.index,
                                          )
                                        }
                                      >
                                        Layer #{matchedLayer.index} ·{" "}
                                        {formatBytes(matchedLayer.size)}
                                      </Button>
                                    ) : (
                                      <span className="text-muted-foreground">
                                        Metadata only (0 B)
                                      </span>
                                    )}
                                  </div>
                                );
                              })}
                            </div>
                          </CardContent>
                        </Card>
                      )}
                    </>
                  )}
                </TabsContent>

                <TabsContent value="config" className="mt-4 grid gap-4">
                  {!data.config ? (
                    <Card>
                      <CardContent className="py-8 text-center text-sm text-muted-foreground">
                        No OCI image configuration JSON attached to this
                        manifest.
                      </CardContent>
                    </Card>
                  ) : (
                    <>
                      <Card>
                        <CardHeader className="border-b">
                          <CardTitle className="text-sm">
                            Runtime Configuration
                          </CardTitle>
                          <CardDescription className="font-mono text-xs">
                            Config digest: {data.config.digest} (
                            {formatBytes(data.config.size)})
                          </CardDescription>
                        </CardHeader>
                        <CardContent className="grid gap-4 text-sm sm:grid-cols-2">
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              Entrypoint
                            </div>
                            <div className="mt-1 font-mono text-xs">
                              {data.config.entrypoint.length > 0
                                ? JSON.stringify(data.config.entrypoint)
                                : "None"}
                            </div>
                          </div>
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              Cmd
                            </div>
                            <div className="mt-1 font-mono text-xs">
                              {data.config.cmd.length > 0
                                ? JSON.stringify(data.config.cmd)
                                : "None"}
                            </div>
                          </div>
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              Working Directory
                            </div>
                            <div className="mt-1 font-mono text-xs">
                              {data.config.working_dir ?? "/"}
                            </div>
                          </div>
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              User
                            </div>
                            <div className="mt-1 font-mono text-xs">
                              {data.config.user ?? "default (root)"}
                            </div>
                          </div>
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              Exposed Ports
                            </div>
                            <div className="mt-1 flex flex-wrap gap-1">
                              {data.config.exposed_ports.length > 0 ? (
                                data.config.exposed_ports.map((p) => (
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
                                  None
                                </span>
                              )}
                            </div>
                          </div>
                          <div>
                            <div className="text-xs font-semibold text-muted-foreground">
                              Author / Created
                            </div>
                            <div className="mt-1 font-mono text-xs">
                              {data.config.author || "Unspecified"}
                              {data.config.created
                                ? ` · ${data.config.created}`
                                : ""}
                            </div>
                          </div>
                        </CardContent>
                      </Card>

                      <Card>
                        <CardHeader className="border-b">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <CardTitle className="text-sm">
                              Environment Variables ({data.config.env.length})
                            </CardTitle>
                            <Input
                              value={envFilter}
                              onChange={(e) => setEnvFilter(e.target.value)}
                              placeholder="Filter env vars..."
                              className="h-8 w-56"
                            />
                          </div>
                        </CardHeader>
                        <CardContent className="p-0">
                          {filteredEnv.length === 0 ? (
                            <p className="m-0 p-6 text-center text-xs text-muted-foreground">
                              No matching environment variables.
                            </p>
                          ) : (
                            <Table>
                              <TableBody>
                                {filteredEnv.map((entry) => {
                                  const eq = entry.indexOf("=");
                                  const key =
                                    eq >= 0 ? entry.slice(0, eq) : entry;
                                  const val =
                                    eq >= 0 ? entry.slice(eq + 1) : "";
                                  return (
                                    <TableRow key={entry}>
                                      <TableCell className="w-1/3 font-mono text-xs font-semibold">
                                        {key}
                                      </TableCell>
                                      <TableCell className="font-mono text-xs break-all text-muted-foreground">
                                        {val}
                                      </TableCell>
                                    </TableRow>
                                  );
                                })}
                              </TableBody>
                            </Table>
                          )}
                        </CardContent>
                      </Card>

                      {labels.length > 0 && (
                        <Card>
                          <CardHeader className="border-b">
                            <CardTitle className="text-sm">
                              OCI Labels ({labels.length})
                            </CardTitle>
                          </CardHeader>
                          <CardContent className="p-0">
                            <Table>
                              <TableBody>
                                {labels.map(([k, v]) => (
                                  <TableRow key={k}>
                                    <TableCell className="w-1/3 font-mono text-xs font-semibold">
                                      {k}
                                    </TableCell>
                                    <TableCell className="font-mono text-xs break-all text-muted-foreground">
                                      {v}
                                    </TableCell>
                                  </TableRow>
                                ))}
                              </TableBody>
                            </Table>
                          </CardContent>
                        </Card>
                      )}
                    </>
                  )}
                </TabsContent>

                <TabsContent value="versions" className="mt-4 grid gap-4">
                  {actionError && (
                    <p
                      role="alert"
                      className="m-0 rounded-lg border border-destructive-border bg-destructive-muted px-3 py-2 text-sm text-destructive-muted-foreground"
                    >
                      {actionError}
                    </p>
                  )}

                  {canWrite && (
                    <Card size="sm">
                      <CardHeader>
                        <CardTitle className="text-sm">
                          Move or create a tag
                        </CardTitle>
                        <CardDescription>
                          To move a tag, open the page containing it. If someone
                          else changes the tag first, refresh and try again.
                        </CardDescription>
                      </CardHeader>
                      <CardContent>
                        <form
                          onSubmit={assignAlias}
                          className="grid items-end gap-3 sm:grid-cols-[minmax(0,1fr)_minmax(0,1.4fr)_auto]"
                        >
                          <div className="grid gap-1.5">
                            <Label htmlFor="alias-tag">Tag name</Label>
                            <Input
                              id="alias-tag"
                              placeholder="e.g. latest or prod"
                              value={aliasTag}
                              onChange={(e) => setAliasTag(e.target.value)}
                              disabled={actionBusy}
                            />
                          </div>
                          <div className="grid gap-1.5">
                            <Label htmlFor="alias-digest">Target digest</Label>
                            <Input
                              id="alias-digest"
                              placeholder={data.manifest.digest}
                              value={aliasDigest}
                              onChange={(e) => setAliasDigest(e.target.value)}
                              className="font-mono text-xs"
                              disabled={actionBusy}
                            />
                          </div>
                          <Button
                            type="submit"
                            disabled={
                              actionBusy ||
                              !versionsState.data ||
                              !aliasTag.trim() ||
                              !aliasDigest.trim()
                            }
                          >
                            Apply Tag (rev {currentTagRevision})
                          </Button>
                        </form>
                      </CardContent>
                    </Card>
                  )}

                  <Card>
                    <CardHeader className="border-b">
                      <CardTitle className="text-sm">
                        Published Manifests
                      </CardTitle>
                    </CardHeader>
                    <CardContent className="p-0">
                      <Result state={versionsState} timingLabel="Versions">
                        {({ items }) =>
                          items.length === 0 ? (
                            <p className="m-0 p-6 text-center text-sm text-muted-foreground">
                              No manifests found.
                            </p>
                          ) : (
                            <Table>
                              <TableHeader>
                                <TableRow>
                                  <TableHead>Digest</TableHead>
                                  <TableHead>Tags</TableHead>
                                  <TableHead>Media Type</TableHead>
                                  <TableHead>Published</TableHead>
                                  <TableHead className="text-right">
                                    Actions
                                  </TableHead>
                                </TableRow>
                              </TableHeader>
                              <TableBody>
                                {items.map((ver) => {
                                  const isDeleted =
                                    ver.manifest.deleted_at_ms !== null;
                                  return (
                                    <TableRow key={ver.manifest.digest}>
                                      <TableCell className="font-mono text-xs">
                                        <div className="flex items-center gap-1.5">
                                          <button
                                            type="button"
                                            className="underline-offset-2 hover:underline"
                                            onClick={() =>
                                              onSelectReference(
                                                ver.manifest.digest,
                                                "layers",
                                              )
                                            }
                                          >
                                            {shortDigest(ver.manifest.digest)}
                                          </button>
                                          <CopyButton
                                            value={ver.manifest.digest}
                                            size="icon-xs"
                                            variant="ghost"
                                            label="Copy digest"
                                          />
                                          {isDeleted && (
                                            <Badge variant="warning">
                                              Deleted
                                            </Badge>
                                          )}
                                        </div>
                                      </TableCell>
                                      <TableCell>
                                        <div className="flex flex-wrap gap-1">
                                          {ver.tags.length > 0 ? (
                                            ver.tags.map((t) => (
                                              <button
                                                key={t.tag}
                                                type="button"
                                                onClick={() =>
                                                  onSelectReference(
                                                    t.tag,
                                                    "layers",
                                                  )
                                                }
                                              >
                                                <Badge
                                                  variant="secondary"
                                                  className="font-mono"
                                                >
                                                  {t.tag}
                                                </Badge>
                                              </button>
                                            ))
                                          ) : (
                                            <span className="text-xs text-muted-foreground">
                                              untagged
                                            </span>
                                          )}
                                        </div>
                                      </TableCell>
                                      <TableCell className="max-w-52 truncate font-mono text-xs text-muted-foreground">
                                        {ver.manifest.media_type}
                                      </TableCell>
                                      <TableCell className="text-xs text-muted-foreground">
                                        <RelativeTime
                                          value={ver.manifest.created_at_ms}
                                        />
                                      </TableCell>
                                      <TableCell className="text-right">
                                        <div className="inline-flex items-center gap-1">
                                          {canWrite && !isDeleted && (
                                            <>
                                              <Button
                                                type="button"
                                                size="xs"
                                                variant="outline"
                                                onClick={() =>
                                                  setAliasDigest(
                                                    ver.manifest.digest,
                                                  )
                                                }
                                              >
                                                Retag
                                              </Button>
                                              <Button
                                                type="button"
                                                size="xs"
                                                variant="ghost"
                                                disabled={actionBusy}
                                                aria-label={`Delete manifest ${ver.manifest.digest}`}
                                                onClick={() =>
                                                  setTarget({
                                                    name: image,
                                                    version:
                                                      ver.manifest.digest,
                                                    action: "delete",
                                                  })
                                                }
                                              >
                                                <Trash2Icon />
                                              </Button>
                                            </>
                                          )}
                                          {canWrite && isDeleted && (
                                            <Button
                                              type="button"
                                              size="xs"
                                              variant="outline"
                                              disabled={actionBusy}
                                              onClick={() =>
                                                setTarget({
                                                  name: image,
                                                  version: ver.manifest.digest,
                                                  action: "restore",
                                                })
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
                          )
                        }
                      </Result>
                      {(cursor || versionsState.data?.next_digest) && (
                        <div className="flex items-center justify-between gap-2 border-t p-3">
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={!cursor || versionsState.loading}
                            onClick={() => setCursors(cursors.slice(0, -1))}
                          >
                            Previous
                          </Button>
                          <span className="text-xs text-muted-foreground">
                            Page {cursors.length + 1}
                          </span>
                          <Button
                            size="sm"
                            variant="outline"
                            disabled={
                              !versionsState.data?.next_digest ||
                              versionsState.loading
                            }
                            onClick={() => {
                              const next = versionsState.data?.next_digest;
                              if (next) setCursors([...cursors, next]);
                            }}
                          >
                            Next
                          </Button>
                        </div>
                      )}
                    </CardContent>
                  </Card>

                  {data.tag_history.length > 0 && (
                    <Card>
                      <CardHeader className="border-b">
                        <CardTitle className="text-sm">
                          Tag Audit History
                        </CardTitle>
                      </CardHeader>
                      <CardContent className="p-0">
                        <Table>
                          <TableHeader>
                            <TableRow>
                              <TableHead>Tag</TableHead>
                              <TableHead>Transition</TableHead>
                              <TableHead>Actor</TableHead>
                              <TableHead>When</TableHead>
                            </TableRow>
                          </TableHeader>
                          <TableBody>
                            {data.tag_history.map((item) => (
                              <TableRow key={item.id}>
                                <TableCell className="font-mono text-xs font-semibold">
                                  {item.tag}
                                </TableCell>
                                <TableCell className="font-mono text-xs text-muted-foreground">
                                  {item.previous_digest
                                    ? shortDigest(item.previous_digest, 8)
                                    : "none"}{" "}
                                  →{" "}
                                  {item.new_digest
                                    ? shortDigest(item.new_digest, 8)
                                    : "deleted"}
                                </TableCell>
                                <TableCell className="max-w-44 truncate font-mono text-xs text-muted-foreground">
                                  {item.actor}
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

                <TabsContent value="referrers" className="mt-4">
                  <Card>
                    <CardHeader className="border-b">
                      <CardTitle className="text-sm">
                        OCI 1.1 Referrers & Supply-Chain Artifacts
                      </CardTitle>
                      <CardDescription>
                        Attach SPDX/CycloneDX SBOMs or Cosign signatures with{" "}
                        <code className="text-xs">oras attach</code>.
                      </CardDescription>
                    </CardHeader>
                    <CardContent className="p-0">
                      {data.referrers.length === 0 ? (
                        <p className="m-0 p-6 text-center text-sm text-muted-foreground">
                          No referrer manifests reference{" "}
                          <code className="text-xs">
                            {shortDigest(data.manifest.digest)}
                          </code>
                          .
                        </p>
                      ) : (
                        <Table>
                          <TableHeader>
                            <TableRow>
                              <TableHead>Artifact Type</TableHead>
                              <TableHead>Digest</TableHead>
                              <TableHead>Size</TableHead>
                              <TableHead className="text-right">
                                Action
                              </TableHead>
                            </TableRow>
                          </TableHeader>
                          <TableBody>
                            {data.referrers.map((r) => (
                              <TableRow key={r.digest}>
                                <TableCell className="font-mono text-xs">
                                  {r.artifact_type ?? r.media_type}
                                </TableCell>
                                <TableCell className="font-mono text-xs">
                                  {shortDigest(r.digest)}
                                </TableCell>
                                <TableCell className="font-mono text-xs">
                                  {formatBytes(r.size)}
                                </TableCell>
                                <TableCell className="text-right">
                                  <Button
                                    type="button"
                                    size="xs"
                                    variant="outline"
                                    onClick={() =>
                                      onSelectReference(r.digest, "raw")
                                    }
                                  >
                                    Inspect
                                  </Button>
                                </TableCell>
                              </TableRow>
                            ))}
                          </TableBody>
                        </Table>
                      )}
                    </CardContent>
                  </Card>
                </TabsContent>

                <TabsContent value="raw" className="mt-4 grid gap-4">
                  <Card>
                    <CardHeader className="border-b">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <div>
                          <CardTitle className="text-sm">
                            {data.is_index
                              ? "Image Index Manifest"
                              : "OCI Image Manifest"}
                          </CardTitle>
                          <CardDescription className="font-mono text-xs">
                            {data.manifest.digest}
                          </CardDescription>
                        </div>
                        <CopyButton
                          value={JSON.stringify(data.raw_manifest, null, 2)}
                          label="Copy JSON"
                          size="xs"
                        />
                      </div>
                    </CardHeader>
                    <CardContent>
                      <pre className="m-0 max-h-[420px] overflow-auto rounded-lg border bg-muted/30 p-3 font-mono text-xs leading-relaxed">
                        {JSON.stringify(data.raw_manifest, null, 2)}
                      </pre>
                    </CardContent>
                  </Card>

                  {data.is_index &&
                    data.target_manifest.digest !== data.manifest.digest && (
                      <Card>
                        <CardHeader className="border-b">
                          <div className="flex flex-wrap items-center justify-between gap-2">
                            <div>
                              <CardTitle className="text-sm">
                                Resolved Platform Image Manifest
                              </CardTitle>
                              <CardDescription className="font-mono text-xs">
                                {data.target_manifest.digest}
                              </CardDescription>
                            </div>
                            <CopyButton
                              value={JSON.stringify(
                                data.raw_target_manifest,
                                null,
                                2,
                              )}
                              label="Copy JSON"
                              size="xs"
                            />
                          </div>
                        </CardHeader>
                        <CardContent>
                          <pre className="m-0 max-h-[420px] overflow-auto rounded-lg border bg-muted/30 p-3 font-mono text-xs leading-relaxed">
                            {JSON.stringify(data.raw_target_manifest, null, 2)}
                          </pre>
                        </CardContent>
                      </Card>
                    )}
                </TabsContent>
              </Tabs>
            </div>
          );
        }}
      </Result>
    </div>
  );
}
