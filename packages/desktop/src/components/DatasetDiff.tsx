import { useEffect, useRef, useState } from "react";
import { call, type DiffVersion } from "../ipc";
import { datasetChanges, type DatasetPair } from "../lib/dataset-diff";
import type { OpenRepo } from "../state";
import { Button } from "./ui/button";

interface Props {
  repo: OpenRepo;
  path: string;
  oldPath?: string | null;
  before: DiffVersion;
  after: DiffVersion;
}

export function DatasetDiff(props: Props) {
  if (!props.repo.native_session_id || !/\.(parquet|safetensors|npy|npz|json)$/i.test(props.path)) return null;
  // Changing the comparison also cancels pending range reads on both sides.
  return <Comparison key={JSON.stringify([props.repo.native_session_id, props.path, props.oldPath, props.before, props.after])} {...props} />;
}

function Comparison({ repo, path, oldPath, before, after }: Props) {
  const [rows, setRows] = useState<ReturnType<typeof datasetChanges>>();
  const [message, setMessage] = useState("");
  const [limit, setLimit] = useState(100);
  const job = useRef<AbortController>();
  useEffect(() => () => job.current?.abort(), []);

  async function compare() {
    if (job.current || rows) {
      job.current?.abort();
      job.current = undefined;
      setRows(undefined);
      setMessage("");
      return;
    }
    const controller = new AbortController();
    job.current = controller;
    setMessage("Reading metadata…");
    setLimit(100);
    try {
      const result = await call<DatasetPair>("file_diff", {
        repo_id: repo.repo_id, native_session_id: repo.native_session_id,
        path, old_path: oldPath ?? undefined, before, after, semantic: true,
      }, controller.signal);
      if (controller.signal.aborted) return;
      if (result.kind !== "dataset") throw new Error("Dataset comparison unavailable on this runtime.");
      const changes = datasetChanges(result);
      setRows(changes);
      setMessage(changes.length ? changes.length + " changed fields" : "No metadata changes");
    } catch (error) {
      if (!controller.signal.aborted) setMessage(String(error));
    } finally {
      if (job.current === controller) job.current = undefined;
    }
  }

  return <section className="border-b px-3 py-2 text-xs">
    <div className="flex flex-wrap items-center gap-2">
      <Button size="compact" variant="outline" onClick={() => void compare()}>{rows ? "Hide metadata" : job.current ? "Cancel" : "Compare metadata"}</Button>
      <span role="status" className="break-all text-muted-foreground">{message}</span>
    </div>
    {rows && <p className="mt-2 text-muted-foreground">Schema and metadata only. Row values and tensor weights can differ even when metadata matches.</p>}
    {rows && rows.length > 0 && <div className="mt-2 max-h-72 overflow-auto">
      <table className="w-full table-fixed text-left">
        <thead className="sticky top-0 bg-card"><tr><th>Field</th><th>Before</th><th>After</th></tr></thead>
        <tbody>{rows.slice(0, limit).map(row => <tr key={row.key} className="border-t break-all align-top">
          <td className="py-1 pr-2">{row.key}</td><td className="py-1 pr-2 text-destructive">{row.before ?? "—"}</td>
          <td className="py-1 text-success">{row.after ?? "—"}</td>
        </tr>)}</tbody>
      </table>
      {rows.length > limit && <Button size="compact" variant="ghost" onClick={() => setLimit(limit + 100)}>Show more</Button>}
    </div>}
  </section>;
}
