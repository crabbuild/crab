import { ReportIssue } from "@/features/issues/source";
import { useCallback, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  Copy,
  Download,
  FileArchive,
  Package,
  RefreshCw,
  Search,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Result } from "@/components/request/result";
import { endpoint, request, useRequest, type Repository } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";
import { date, formatBytes } from "@/lib/format";
import { useCopy } from "./run-menu";

export interface Artifact {
  id: string;
  name: string;
  bytes: number;
  sha256: string;
  expires_ms: number;
}
type Run = {
  id: string;
  attempt: number;
  commit: string;
  path: string;
  revision?: { title: string };
  execution_enabled: boolean;
  status: string;
};
type Row = { run: Run; artifact: Artifact };
type Inventory = { items: Row[]; next: string | null };

export function useArtifactDownload(repo: Repository, scope: string) {
  const [downloading, setDownloading] = useState<string>();
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope,
    reset: () => {
      setDownloading(undefined);
      setError(undefined);
    },
  });
  async function download(id: string, artifact: Artifact, attempt: number) {
    const lifetime = capture();
    setDownloading(artifact.id);
    setError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(repo, `actions/runs/${id}/artifacts/${artifact.id}`, {
          attempt: String(attempt),
        }),
      );
      if (
        !response.ok ||
        response.headers.get("content-type") !== "application/zip"
      )
        throw new Error();
      const body = await response.blob();
      if (!lifetime.current()) return;
      if (body.size !== artifact.bytes) throw new Error();
      const link = document.createElement("a");
      link.href = URL.createObjectURL(body);
      link.download = artifact.name + ".zip";
      link.click();
      window.setTimeout(() => URL.revokeObjectURL(link.href), 0);
    } catch {
      if (lifetime.current())
        setError(
          `Could not download ${artifact.name}. Refresh the run to check access and expiration.`,
        );
    } finally {
      if (lifetime.current()) setDownloading(undefined);
    }
  }
  return { download, downloading, error };
}

export function Artifacts({
  repo,
  before,
}: {
  repo: Repository;
  before?: string;
}) {
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState("recent");
  const { copy, feedback } = useCopy();
  const url = endpoint(repo, "actions/runs", { limit: "5", before });
  const { download, downloading, error } = useArtifactDownload(repo, url);
  // Read only this bounded page of current attempts. Never fetch archive bytes
  // or poll the entire run history to calculate repository-wide totals.
  const inventory = useRequest<Inventory>(
    url,
    repo.id,
    useCallback<typeof request<Inventory>>(
      async (url, ...args) => {
        const { data, timing } = await request<{
          runs: Run[];
          next: string | null;
        }>(url, ...args);
        const rows = await Promise.all(
          data.runs.map(async (run) => {
            if (!run.execution_enabled || run.status === "pending") return [];
            const detail = await request<{ artifacts?: Artifact[] }>(
              endpoint(repo, "actions/runs/" + run.id, {
                attempt: String(run.attempt),
              }),
              ...args,
            );
            return (detail.data.artifacts ?? []).map((artifact) => ({
              artifact,
              run,
            }));
          }),
        );
        return { data: { items: rows.flat(), next: data.next }, timing };
      },
      [repo],
    ),
  );
  const href = (before?: string) =>
    repoHref(repo, { view: "actions", storage: "artifacts", before });
  return (
    <section
      aria-label="Workflow artifacts"
      className="grid min-w-0 grid-cols-1 gap-3"
    >
      <div className="flex items-center justify-between">
        <h2 className="flex items-center gap-2 text-lg font-semibold">
          <Package className="size-5" />
          Artifacts
        </h2>
        <Button size="sm" variant="ghost" onClick={inventory.retry}>
          <RefreshCw />
          Refresh
        </Button>
      </div>
      <p className="text-sm text-muted-foreground">
        Latest attempt of each run · Five runs per page
      </p>
      <Result state={inventory}>
        {({ items, next }) => {
          const filter = query.trim().toLowerCase();
          const rows = items.filter(({ artifact, run }) =>
            [artifact.name, run.path, run.commit, run.revision?.title].some(
              (v) => v?.toLowerCase().includes(filter),
            ),
          );
          if (sort !== "recent")
            rows.sort(({ artifact: a }, { artifact: b }) =>
              sort === "size" ? b.bytes - a.bytes : a.expires_ms - b.expires_ms,
            );
          return (
            <>
              <div className="flex flex-wrap items-center gap-2">
                <InputGroup className="min-w-40 flex-1">
                  <InputGroupAddon>
                    <Search />
                  </InputGroupAddon>
                  <InputGroupInput
                    aria-label="Search artifacts on this page"
                    placeholder="Filter artifacts on this page"
                    value={query}
                    onChange={(e) => setQuery(e.target.value)}
                  />
                </InputGroup>
                <FieldSelect
                  label="Sort artifacts"
                  value={sort}
                  onValueChange={setSort}
                  options={{
                    recent: "Run order",
                    size: "Largest first",
                    expires: "Expiring first",
                  }}
                />
              </div>
              {error && (
                <p role="alert" className="text-sm text-destructive">
                  {error}
                </p>
              )}
              <div className="overflow-hidden rounded-lg border">
                <div className="flex items-center justify-between gap-2 bg-muted/40 px-4 py-3 text-sm font-medium">
                  <span>
                    {rows.length} {rows.length === 1 ? "artifact" : "artifacts"}{" "}
                    ·{" "}
                    {formatBytes(
                      rows.reduce((n, r) => n + r.artifact.bytes, 0),
                    )}
                  </span>
                  {feedback && <span role="status">{feedback}</span>}
                </div>
                {!rows.length && (
                  <p className="border-t p-6 text-center text-sm text-muted-foreground">
                    {filter
                      ? "No matching artifacts on this page."
                      : "No available artifacts on this page."}
                  </p>
                )}
                {rows.map(({ artifact: a, run }) => (
                  <div
                    key={run.id + a.id}
                    className="flex flex-wrap items-center justify-between gap-3 border-t px-4 py-3"
                  >
                    <div className="flex min-w-0 flex-1 basis-52 items-start gap-3">
                      <FileArchive className="mt-1 size-5 shrink-0 text-muted-foreground" />
                      <div className="grid min-w-0 gap-1">
                        <strong className="text-sm wrap-anywhere">
                          {a.name}.zip
                        </strong>
                        <Link
                          className="text-xs wrap-anywhere"
                          href={repoHref(repo, {
                            view: "actions",
                            run: run.id,
                            attempt: String(run.attempt),
                            storage: "artifacts",
                            before,
                          })}
                        >
                          {run.revision?.title || run.path} ·{" "}
                          {run.commit.slice(0, 8)}
                        </Link>
                        <span className="text-xs text-muted-foreground">
                          {formatBytes(a.bytes)} · Expires{" "}
                          {date(a.expires_ms / 1000)}
                        </span>
                      </div>
                    </div>
                    <div className="flex items-center gap-2">
                      <ReportIssue
                        run={run.id}
                        attempt={run.attempt}
                        artifact={a}
                      />
                      <Button
                        size="icon-sm"
                        variant="ghost"
                        title="Copy SHA-256"
                        aria-label={"Copy SHA-256 for " + a.name}
                        onClick={() => copy(a.sha256, "SHA-256 copied")}
                      >
                        <Copy />
                      </Button>
                      <Button
                        size="sm"
                        variant="outline"
                        aria-label={"Download " + a.name + ".zip"}
                        disabled={!!downloading}
                        onClick={() => download(run.id, a, run.attempt)}
                      >
                        <Download />
                        {downloading === a.id ? "Downloading…" : "Download"}
                      </Button>
                    </div>
                  </div>
                ))}
              </div>
              <nav
                aria-label="Artifact pages"
                className="flex justify-center gap-2"
              >
                {before && (
                  <Button asChild variant="outline" size="sm">
                    <Link href={href()}>
                      <ArrowLeft />
                      Latest runs
                    </Link>
                  </Button>
                )}
                {next && (
                  <Button asChild variant="outline" size="sm">
                    <Link href={href(next)}>
                      Older runs
                      <ArrowRight />
                    </Link>
                  </Button>
                )}
              </nav>
            </>
          );
        }}
      </Result>
    </section>
  );
}
