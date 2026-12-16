import { lazy, Suspense, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";

const ServerSQL = lazy(() => import("./table-workbench"));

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

export function TableRows(
  props: Props & {
    canCompute: boolean;
    reference: string;
    current: string | null;
    schema: ReturnType<typeof topLevelColumns>;
    csrf: string;
    other?: string;
  },
) {
  return (
    <div className="space-y-3">
      {props.canCompute ? (
        <Suspense fallback={<p role="status">Loading SQL workbench…</p>}>
          <ServerSQL {...props} />
        </Suspense>
      ) : (
        <p className="text-sm text-muted-foreground">
          Server SQL requires a signed-in account with compute access. Contact a
          repository administrator.
        </p>
      )}
      <LocalRows {...props} />
    </div>
  );
}

function LocalRows({ repo, commit, namespace, table, snapshot }: Props) {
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
      className="min-w-0 space-y-3 rounded-md border p-4"
      aria-labelledby="iceberg-rows"
    >
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div>
          <h2 id="iceberg-rows" className="text-sm font-semibold">
            Rows and SQL
          </h2>
          <p className="text-sm text-muted-foreground">
            Local preview downloads the complete snapshot, including physically
            stored deleted rows, to run DuckDB in this browser.
          </p>
        </div>
        {!attempt && (
          <Button size="sm" onClick={start}>
            Open rows and SQL
          </Button>
        )}
        {attempt > 0 && !result && (
          <Button size="sm" variant="outline" onClick={() => setAttempt(0)}>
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
          <p role="alert" className="text-sm text-destructive">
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
        name: field.name,
        type,
        required: "required" in field && field.required === true,
      },
    ];
  });
}
