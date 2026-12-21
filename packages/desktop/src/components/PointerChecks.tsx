import { type Dispatch, type SetStateAction, useEffect, useRef, useState } from "react";
import type { ReviewPointer } from "../../services/terminal-worktrees";
import { call } from "../ipc";
import { formatBytes } from "../lib/format";
import type { OpenRepo } from "../state";
import { Button } from "./ui/button";

export function pointerKey(file: ReviewPointer) {
  return [file.kind, file.hash, file.size].join(":");
}

function failure(error: unknown) {
  const code = (error as { data?: { code?: string } })?.data?.code ?? "";
  if (["not_found", "CRAB-E0021", "CRAB-E0030", "CRAB-E0086", "CRAB-E0102"].includes(code)) return "Missing content";
  if (["integrity", "corruption", "CRAB-E0020", "CRAB-E0080", "CRAB-E0082", "CRAB-E0083", "CRAB-E0084", "CRAB-E0101"].includes(code)) return "Integrity failure";
  return "Unverified · refresh or check storage access";
}

// Results are scoped to captured object identities, never to a mutable path.
// Closing or refreshing the review cancels the current transfer.
export function PointerChecks({ repo, pointers, incomplete, results, setResults }: {
  repo: OpenRepo; pointers: ReviewPointer[]; incomplete: boolean;
  results: Record<string, string>; setResults: Dispatch<SetStateAction<Record<string, string>>>;
}) {
  const unique = new Map(pointers.map(file => [pointerKey(file), file]));
  const bytes = [...unique.values()].reduce((total, file) => total + file.size, 0);
  const active = useRef<AbortController | null>(null);
  const [busy, setBusy] = useState(false);
  const verified = Object.values(results).filter(status => status === "Available · verified").length;
  useEffect(() => () => active.current?.abort(), []);
  async function verify() {
    if (active.current) return active.current.abort();
    const control = active.current = new AbortController();
    setBusy(true);
    setResults({});
    try {
      for (const [key, file] of unique) {
        if (control.signal.aborted) break;
        const status = await call<{ verified: boolean }>("verify_pointer", {
          repo_id: repo.repo_id, native_session_id: repo.native_session_id, ...file,
        }, control.signal).then(result => result.verified ? "Available · verified" : "Unverified", failure);
        if (!control.signal.aborted) setResults(previous => ({ ...previous, [key]: status }));
      }
    } finally {
      active.current = null;
      setBusy(false);
    }
  }
  return <details className="w-full">
    <summary className="cursor-pointer py-1">Verify large files · {unique.size} {unique.size === 1 ? "object" : "objects"} · {formatBytes(bytes)}
      {Object.keys(results).length > 0 && <span className={verified < unique.size ? "text-warning" : ""}> · {verified}/{unique.size} verified</span>}
    </summary>
    <div className="flex items-center gap-2">
      <Button size="xs" variant="outline" onClick={verify}>{busy ? "Cancel verification" : "Verify content"}</Button>
      <span>May download {formatBytes(bytes)} before cache reuse and compression. Working files stay unchanged.</span>
    </div>
    {incomplete && <p className="text-warning">Partial coverage. Only listed pointers are checked.</p>}
    {pointers.map(file => {
      const status = results[pointerKey(file)];
      return <div key={file.path + ":" + file.rev} className="flex flex-wrap gap-2 py-1">
        <code className="break-all" title={file.hash}>{file.path}</code>
        <span>{file.rev?.slice(0, 8) ?? "Working"} · {file.kind === "lfs" ? "LFS" : "Crab/Xet"} · {formatBytes(file.size)}</span>
        <span className={status && status !== "Available · verified" ? "text-warning" : ""}>{status ?? "Pointer only"}</span>
      </div>;
    })}
  </details>;
}
