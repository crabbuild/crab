import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergRun, IcebergQueryInput } from "@/lib/contracts";
import { formatBytes } from "@/lib/format";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { QueryResults } from "./files/previews/data/workbench";
import type { TableData } from "./files/previews/model";
import { resultData } from "./table-query";

function sources(run: IcebergRun): IcebergQueryInput[] {
  if (!run.inputs) return [];
  try {
    const inputs: unknown = JSON.parse(run.inputs);
    if (
      Array.isArray(inputs) &&
      inputs.every((i) => i?.uuid && Number.isSafeInteger(i.scan?.read_bytes))
    )
      return inputs;
  } catch {
    // Keep the receipt visible if its stored scan profile cannot be decoded.
  }
  return [];
}

export function QueryHistory({
  repo,
  submitted,
}: {
  repo: Repository;
  submitted?: string;
}) {
  const [open, setOpen] = useState(false);
  const [selected, setSelected] = useState<string>();
  const [view, setView] = useState<"table" | "chart">("table");
  const [data, setData] = useState<TableData>();
  const [error, setError] = useState<string>();
  const pending = useRef<AbortController | null>(null);
  function clearResult() {
    pending.current?.abort();
    pending.current = null;
    setSelected(undefined);
    setData(undefined);
    setView("table");
    setError(undefined);
  }
  const capture = useRequestLifetime({ scope: repo.id, reset: clearResult });
  useEffect(() => () => pending.current?.abort(), []);
  async function toggleResult(run: IcebergRun) {
    clearResult();
    if (selected === run.id) return;
    setSelected(run.id);
    const abort = new AbortController();
    pending.current = abort;
    const lifetime = capture(() => !abort.signal.aborted);
    try {
      const value = await resultData(repo, run, lifetime, abort.signal);
      if (lifetime.current()) setData(value);
    } catch (reason) {
      if (lifetime.current())
        setError(
          reason instanceof Error
            ? reason.message
            : "Unable to retrieve result.",
        );
    }
  }
  useEffect(() => {
    if (submitted) {
      setOpen(true);
      clearResult();
    }
  }, [submitted]);
  const history = useRequest<IcebergRun[]>(
    open ? endpoint(repo, "tables/queries") : null,
    repo.id,
    undefined,
    { revision: submitted },
  );
  return (
    <details
      className="border-b p-3 text-xs"
      open={open}
      onToggle={(e) => {
        setOpen(e.currentTarget.open);
        if (!e.currentTarget.open) clearResult();
      }}
    >
      <summary className="cursor-pointer font-medium">
        Query history · This repository
      </summary>
      {open && (
        <>
          <div className="my-2 flex flex-wrap items-center gap-2">
            <p className="mr-auto text-muted-foreground">
              Your runs from the last 24 repository submissions. Background
              results up to 64 KiB stay available until the run leaves history.
            </p>
            <Button
              size="xs"
              variant="outline"
              disabled={history.loading}
              onClick={() => {
                clearResult();
                history.retry();
              }}
            >
              Refresh history
            </Button>
          </div>
          <Result state={history}>
            {(runs) => {
              if (!runs.length)
                return <p>No runs retained for this account.</p>;
              const entries = runs.map((run) => ({
                run,
                inputs: sources(run),
              }));
              const scans = entries.flatMap((item) => item.inputs);
              const bytes = scans.reduce(
                (sum, input) => sum + input.scan.read_bytes,
                0,
              );
              const failures = runs.filter(
                (r) =>
                  r.state === "failed" ||
                  r.state === "interrupted" ||
                  r.state === "result_too_large",
              ).length;
              return (
                <>
                  <div className="flex flex-wrap gap-4 rounded-md bg-muted p-3 font-medium">
                    <span>{runs.length} runs</span>
                    <span>{failures} unsuccessful</span>
                    <span>{formatBytes(bytes)} reported scans</span>
                    <span>
                      {formatBytes(
                        runs.reduce(
                          (sum, r) =>
                            sum +
                            (r.background && r.state === "completed"
                              ? r.result_bytes
                              : 0),
                          0,
                        ),
                      )}{" "}
                      retained results
                    </span>
                  </div>
                  <ol className="mt-2 max-h-96 divide-y overflow-auto">
                    {entries.map(({ run, inputs }) => (
                      <li key={run.id} className="space-y-2 py-2">
                        <div className="flex flex-wrap items-center gap-3">
                          <time>
                            {new Date(run.started_ms).toLocaleString()}
                          </time>
                          <code title={run.id}>{run.id.slice(-8)}</code>
                          {run.commit && (
                            <Link
                              className="font-mono underline"
                              title={run.commit}
                              href={repoHref(repo, {
                                view: "commit",
                                rev: run.commit,
                              })}
                            >
                              {run.commit.slice(0, 10)}
                            </Link>
                          )}
                          <strong>{run.state.replaceAll("_", " ")}</strong>
                          {run.background && <span>Background</span>}
                          {run.finished_ms !== null && (
                            <span>{run.finished_ms - run.started_ms} ms</span>
                          )}
                          {run.background && run.state === "completed" && (
                            <Button
                              variant="outline"
                              size="xs"
                              className="ml-auto"
                              onClick={() => void toggleResult(run)}
                            >
                              {selected === run.id
                                ? "Close result"
                                : "View result"}
                            </Button>
                          )}
                        </div>
                        {run.state === "result_too_large" && (
                          <p>
                            Reduce the output or run interactively for up to 4
                            MiB.
                          </p>
                        )}
                        {inputs.map(
                          ({ uuid, alias, schema, snapshot, scan }) => (
                            <div
                              className="break-all font-mono text-muted-foreground"
                              key={alias}
                            >
                              {alias} · {uuid} · schema {schema} · snapshot{" "}
                              {snapshot ?? "none"} ·{" "}
                              {formatBytes(scan.read_bytes)} read
                            </div>
                          ),
                        )}
                        {selected === run.id &&
                          (error ? (
                            <p role="alert">{error}</p>
                          ) : (
                            <QueryResults
                              data={data}
                              shortName={run.id}
                              view={view}
                              setView={setView}
                              stats={
                                <span role="status">
                                  {data
                                    ? `${data.rows.length} rows`
                                    : "Loading result…"}
                                </span>
                              }
                            />
                          ))}
                      </li>
                    ))}
                  </ol>
                </>
              );
            }}
          </Result>
        </>
      )}
    </details>
  );
}
