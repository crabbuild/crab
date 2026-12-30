import {
  LaptopIcon,
  PlayIcon,
  RefreshCwIcon,
  ServerIcon,
  DownloadIcon,
} from "lucide-react";
import { lazy, Suspense, useContext, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { DataTable } from "./files/previews/data/explorer";
import type { Execution } from "./table-query";

const Workbench = lazy(() =>
  import("./files/previews/data/workbench").then(({ DataWorkbench }) => ({
    default: DataWorkbench,
  })),
);

type Props = {
  repo: Repository;
  commit: string;
  namespace: string;
  table: string;
  snapshot?: string;
};

type State = { bytes: Uint8Array } | { error: string };

export type TableSource = Props & {
  current: string | null;
  csrf: string;
};

export function dataInput({
  namespace,
  table,
  snapshot,
  current,
}: TableSource) {
  return {
    alias: "data",
    namespace: namespace.split("."),
    table,
    snapshot: snapshot ?? null,
    current,
  };
}

export function TableRows(props: TableSource & { canCompute: boolean }) {
  const identity = useContext(RequestIdentity);
  const scope = identity
    ? JSON.stringify([
        identity,
        props.repo.id,
        props.commit,
        props.namespace,
        props.table,
        props.snapshot,
      ])
    : undefined;
  return (
    <div className="space-y-4">
      {props.canCompute && (
        <ServerPreview
          {...props}
          layoutKey={scope && "crab:grid:preview:" + scope}
        />
      )}
      <LocalRows {...props} layoutKey={scope && "crab:grid:local:" + scope} />
    </div>
  );
}

function ServerPreview(props: TableSource & { layoutKey?: string }) {
  const [result, setResult] = useState<Execution>();
  const [error, setError] = useState<string>();
  const [loading, setLoading] = useState(false);
  const controller = useRef<AbortController | null>(null);
  const capture = useRequestLifetime();
  useEffect(() => () => controller.current?.abort(), []);
  function cancel() {
    controller.current?.abort();
    controller.current = null;
    setLoading(false);
  }
  async function preview() {
    if (controller.current) return;
    const abort = new AbortController();
    controller.current = abort;
    const lifetime = capture(() => !abort.signal.aborted);
    setLoading(true);
    setResult(undefined);
    setError(undefined);
    try {
      const { runQuery } = await import("./table-query");
      const reply = await runQuery(
        props.repo,
        props.csrf,
        props.commit,
        [dataInput(props)],
        "SELECT * FROM data LIMIT 100",
        abort.signal,
        lifetime,
        false,
      );
      if (lifetime.current() && reply.sql !== undefined) setResult(reply);
    } catch (reason) {
      if (lifetime.current())
        setError(
          reason instanceof Error ? reason.message : "Unable to preview rows.",
        );
    } finally {
      if (controller.current === abort) {
        controller.current = null;
        setLoading(false);
      }
    }
  }
  return (
    <section
      className="min-w-0 overflow-hidden rounded-lg border"
      aria-label="Server preview"
    >
      <div className="flex flex-col gap-3 p-4 sm:flex-row sm:items-center">
        <div className="flex grow flex-col gap-1">
          <h3 className="m-0 flex items-center gap-2 font-semibold">
            <ServerIcon className="size-4 text-muted-foreground" />
            Server preview
          </h3>
          <p className="m-0 text-muted-foreground">
            View up to 100 rows. This read-only query may scan more rows.
          </p>
        </div>
        {loading ? (
          <Button variant="outline" onClick={cancel}>
            Cancel preview
          </Button>
        ) : (
          <Button onClick={() => void preview()}>
            {result ? (
              <RefreshCwIcon data-icon="inline-start" />
            ) : (
              <PlayIcon data-icon="inline-start" />
            )}
            {result ? "Refresh preview" : "Preview on server"}
          </Button>
        )}
      </div>
      {loading && (
        <p role="status" className="px-4 pb-4">
          Loading sample…
        </p>
      )}
      {error && (
        <p role="alert" className="px-4 pb-4 wrap-anywhere text-destructive">
          {error}
        </p>
      )}
      {result && (
        <div className="border-t">
          <DataTable
            tableTools
            layoutKey={props.layoutKey}
            data={result.data}
            name="Sample rows"
          />
        </div>
      )}
    </section>
  );
}

function LocalRows({
  repo,
  commit,
  namespace,
  table,
  snapshot,
  layoutKey,
}: Props & { layoutKey?: string }) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<State>();
  const url = endpoint(repo, "tables/rows", {
    rev: commit,
    namespace,
    table,
    snapshot,
  });

  useEffect(() => {
    if (!attempt) return;
    const abort = new AbortController();
    void (async () => {
      try {
        const response = await fetch(url, {
          headers: { "X-Crab-Repository-Id": repo.id },
          signal: abort.signal,
        });
        if (!response.ok) {
          const payload = (await response.json().catch(() => null)) as {
            error?: { message?: string };
          } | null;
          throw new Error(
            payload?.error?.message ??
              `Snapshot rows could not be loaded (${response.status}).`,
          );
        }
        const bytes = new Uint8Array(await response.arrayBuffer());
        if (!abort.signal.aborted) setResult({ bytes });
      } catch (error) {
        if (!abort.signal.aborted)
          setResult({
            error:
              error instanceof Error
                ? error.message
                : "Snapshot rows could not be loaded.",
          });
      }
    })();
    return () => abort.abort();
  }, [attempt, repo.id, url]);

  const start = () => {
    setResult(undefined);
    setAttempt((count) => count + 1);
  };
  return (
    <section
      className="min-w-0 space-y-3 rounded-lg border p-4"
      aria-label="Rows and SQL"
    >
      <div className="flex flex-col gap-3 sm:flex-row sm:items-center">
        <div className="flex grow flex-col gap-1">
          <h3 className="m-0 flex items-center gap-2 font-semibold">
            <LaptopIcon className="size-4 text-muted-foreground" />
            Local preview and SQL
          </h3>
          <p className="m-0 text-muted-foreground">
            Query with DuckDB in this browser. Downloads the full snapshot,
            including deleted rows still in the files.
          </p>
        </div>
        {!attempt && (
          <Button variant="outline" onClick={start}>
            <DownloadIcon data-icon="inline-start" />
            Open rows and SQL
          </Button>
        )}
        {attempt > 0 && !result && (
          <Button variant="outline" onClick={() => setAttempt(0)}>
            Cancel
          </Button>
        )}
      </div>
      {attempt > 0 && !result && (
        <p role="status" className="text-sm text-muted-foreground">
          Loading snapshot files…
        </p>
      )}
      {result && "error" in result && (
        <div className="space-y-2">
          <p role="alert" className="text-sm wrap-anywhere text-destructive">
            {result.error}
          </p>
          <Button size="sm" variant="outline" onClick={start}>
            Retry
          </Button>
        </div>
      )}
      {result && "bytes" in result && (
        <Suspense
          fallback={
            <p role="status" className="text-sm text-muted-foreground">
              Starting SQL workbench…
            </p>
          }
        >
          <Workbench
            layoutKey={layoutKey}
            bytes={result.bytes}
            format="iceberg"
            name={`${namespace}.${table}`}
            size={result.bytes.byteLength}
            url={url}
          />
        </Suspense>
      )}
    </section>
  );
}

export function topLevelColumns(schema: unknown) {
  if (
    typeof schema !== "object" ||
    schema === null ||
    !("fields" in schema) ||
    !Array.isArray(schema.fields)
  )
    return [];
  return (schema.fields as unknown[]).flatMap((field) => {
    if (
      typeof field !== "object" ||
      field === null ||
      !("name" in field) ||
      typeof field.name !== "string" ||
      !("type" in field)
    )
      return [];
    const type =
      typeof field.type === "string"
        ? field.type
        : typeof field.type === "object" &&
            field.type !== null &&
            "type" in field.type &&
            typeof field.type.type === "string"
          ? field.type.type
          : "—";
    return [
      {
        id:
          "id" in field && typeof field.id === "number" ? field.id : undefined,
        doc:
          "doc" in field && typeof field.doc === "string"
            ? field.doc
            : undefined,
        name: field.name,
        type,
        required: "required" in field && field.required === true,
      },
    ];
  });
}
