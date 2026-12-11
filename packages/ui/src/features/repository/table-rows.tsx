import { lazy, Suspense, useEffect, useState } from "react";
import { Button } from "@/components/ui/button";
import { endpoint, type Repository } from "@/lib/api";
import { icebergColumns } from "./files/previews/data/iceberg";
import type { IcebergColumn } from "./files/previews/data/iceberg";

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
  schema: unknown;
};

type State =
  | { bytes: Uint8Array; columns: IcebergColumn[] }
  | { error: string };

export function TableRows({ repo, commit, namespace, table, schema }: Props) {
  const [attempt, setAttempt] = useState(0);
  const [result, setResult] = useState<State>();
  const url = endpoint(repo, "tables/rows", { rev: commit, namespace, table });

  useEffect(() => {
    if (!attempt) return;
    const abort = new AbortController();
    void (async () => {
      try {
        const columns = icebergColumns(schema);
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
        if (!abort.signal.aborted) setResult({ bytes, columns });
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
  }, [attempt, repo.id, schema, url]);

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
            Preview rows and run read-only SQL at this Git revision.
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
            iceberg={result.columns}
            name={`${namespace}.${table}`}
            size={result.bytes.byteLength}
            url={url}
          />
        </Suspense>
      )}
    </section>
  );
}
