import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest } from "@/lib/api";
import type {
  DatasetJob,
  DatasetJobRequest,
  SearchSpec,
} from "@/lib/contracts";
import { useRef, useState } from "react";
import type { DatasetRow } from "./chart-data";
import { preparationPoll } from "./preparation";
import { pinned, type StudioView } from "./views";

export type SearchIndex = {
  spec: string;
  search: SearchSpec;
  rows: number;
  mode: "exact";
};
type Results = {
  rows: (DatasetRow & { distance: number })[];
  spec: string;
  commit: string;
};

export function Similar({
  view,
  current,
  csrf,
}: {
  view: StudioView;
  current: DatasetRow;
  csrf: string;
}) {
  const { repo, rev, config, split } = view;
  const [open, setOpen] = useState(false);
  const [job, setJob] = useState<string>();
  const [results, setResults] = useState<Results>();
  const mutation = useMutation(csrf, repo);
  const selector = { rev, config, split };
  const task = useRequest<DatasetJob>(
    job ? endpoint(repo, `datasets/jobs/${job}`) : null,
    repo.id,
    undefined,
    {
      interval: (job) => preparationPoll({ state: "pending", job }),
    },
  );
  const index = useRequest<SearchIndex | null>(
    open ? endpoint(repo, "datasets/search-index", selector) : null,
    repo.id,
    undefined,
    {
      revision: task.data?.state === "ready" ? task.data.id : undefined,
    },
  );
  const intent = useRef<{ key: string; id: string } | null>(null);
  const vector = Object.entries(current.row).find(
    ([, v]) =>
      Array.isArray(v) && v.length > 0 && v.every((n) => typeof n === "number"),
  );
  const running =
    job &&
    (!task.data || ["queued", "running", "retrying"].includes(task.data.state));
  const binding = index.data;
  const spec = binding?.search;
  async function prepare(form: FormData) {
    const search: SearchSpec = {
      field: String(form.get("field")),
      dimension: Number(form.get("dimension")),
      metric: String(form.get("metric")),
      model: String(form.get("model")),
      revision: String(form.get("revision")),
      columns: String(form.get("columns"))
        .split(",")
        .map((c) => c.trim())
        .filter(Boolean),
    };
    const key = JSON.stringify(search);
    if (intent.current?.key !== key)
      intent.current = { key, id: crypto.randomUUID() };
    const request: DatasetJobRequest = {
      operation: "prepare_search",
      ...selector,
      search,
      request_id: intent.current.id,
    };
    const result = await mutation.run<DatasetJob>(
      endpoint(repo, "datasets/jobs"),
      "POST",
      request,
    );
    if (result) {
      intent.current = null;
      setResults(undefined);
      setJob(result.id);
      task.retry();
    }
  }
  async function retrieve() {
    if (!binding) return;
    setResults(undefined);
    const found = await mutation.run<Results>(
      endpoint(repo, "datasets/retrieve"),
      "POST",
      {
        ...selector,
        spec: binding.spec,
        query: { row_idx: current.row_idx },
        k: 10,
      },
    );
    if (found?.commit === rev && found.spec === binding.spec) setResults(found);
  }
  return (
    <details
      onToggle={(event) => setOpen(event.currentTarget.open)}
      className="space-y-2 text-sm"
    >
      <summary className="cursor-pointer font-medium">Find similar</summary>
      {open && (
        <>
          {index.loading && <p role="status">Checking search index…</p>}
          {index.data === null && (
            <p>No vector index prepared for this split.</p>
          )}
          {binding && spec && (
            <>
              <p className="break-words text-xs text-muted-foreground">
                {spec.field} · {spec.model} @ {spec.revision} · {spec.dimension}{" "}
                dimensions · {binding.rows.toLocaleString()} rows
              </p>
              <Button size="sm" disabled={mutation.pending} onClick={retrieve}>
                Find nearest rows
              </Button>
              {results?.spec === binding.spec && (
                <div className="space-y-1">
                  <p>
                    Exact ·{" "}
                    {spec.metric === "dot"
                      ? "negative dot product"
                      : spec.metric === "l2"
                        ? "squared L2 distance"
                        : "cosine distance"}
                  </p>
                  {results.rows.length === 0 && <p>No other rows match.</p>}
                  {results.rows.map((hit) => (
                    <Link
                      key={hit.row_idx}
                      href={pinned(view, { row: String(hit.row_idx + 1) })}
                      className="block truncate text-primary underline"
                    >
                      Row {hit.row_idx + 1} · {hit.distance.toPrecision(5)}{" "}
                      {Object.values(hit.row).join(" ")}
                    </Link>
                  ))}
                </div>
              )}
            </>
          )}
          {repo.access === "write" && !repo.archived && !running && (
            <details>
              <summary className="cursor-pointer">
                {binding ? "Prepare another index" : "Prepare vector search"}
              </summary>
              <form
                className="mt-2 grid gap-2"
                onSubmit={(e) => {
                  e.preventDefault();
                  void prepare(new FormData(e.currentTarget));
                }}
              >
                <label>
                  Vector column
                  <Input
                    required
                    name="field"
                    defaultValue={vector?.[0] ?? spec?.field}
                  />
                </label>
                <label>
                  Dimensions
                  <Input
                    type="number"
                    required
                    min={1}
                    max={4096}
                    name="dimension"
                    defaultValue={
                      Array.isArray(vector?.[1])
                        ? vector[1].length
                        : spec?.dimension
                    }
                  />
                </label>
                <label>
                  Embedding model
                  <Input required name="model" defaultValue={spec?.model} />
                </label>
                <label>
                  Model revision
                  <Input
                    required
                    name="revision"
                    defaultValue={spec?.revision}
                  />
                </label>
                <label>
                  Distance
                  <select
                    name="metric"
                    className="ml-2 border rounded p-1"
                    defaultValue={spec?.metric}
                  >
                    <option value="l2">Squared L2</option>
                    <option value="cosine">Cosine</option>
                    <option value="dot">Negative dot product</option>
                  </select>
                </label>
                <label>
                  Display columns, comma-separated
                  <Input
                    name="columns"
                    defaultValue={spec?.columns.join(", ")}
                  />
                </label>
                <p className="text-xs">
                  Uses existing float32 vectors. Up to 16,384 rows and 16 MiB of
                  indexed data.
                </p>
                <Button type="submit" size="sm" disabled={mutation.pending}>
                  Prepare search index
                </Button>
              </form>
            </details>
          )}
          {running && (
            <Button
              size="sm"
              variant="outline"
              disabled={mutation.pending}
              onClick={async () => {
                if (
                  await mutation.run<DatasetJob>(
                    endpoint(repo, `datasets/jobs/${job}/cancel`),
                    "POST",
                    { request_id: crypto.randomUUID() },
                  )
                )
                  task.retry();
              }}
            >
              Cancel preparation
            </Button>
          )}
          {task.data && (
            <p role="status">
              Search index {task.data.state} {task.data.message}
            </p>
          )}
          {(index.error || task.error || mutation.error) && (
            <p role="alert">{mutation.error ?? task.error ?? index.error}</p>
          )}
        </>
      )}
    </details>
  );
}
