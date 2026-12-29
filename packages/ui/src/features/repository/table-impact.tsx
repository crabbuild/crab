import { useState } from "react";
import { FileSearchIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import {
  encodePath,
  endpoint,
  type Entry,
  type Page,
  type Repository,
} from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";

type Repo = Pick<Repository, "owner" | "name">;
type Impact = { path: string; label: string };

export function binding(
  path: string,
  text: string,
  table: string,
  names: Set<string>,
) {
  // Projection wildcards can consume the field without naming it. Avoid
  // treating arithmetic and count(*) as column dependencies.
  const wildcard = /(?:\bselect\s+(?:(?:all|distinct)\s+)?|[.,]\s*)\*/i;
  function references(sql: string) {
    const tokens = new Set(sql.toLowerCase().match(/[\p{L}\p{N}_]+/gu));
    return [...names].filter((name) => tokens.has(name.toLowerCase()));
  }
  if (/\.dashboard\.json$/i.test(path)) {
    const file: unknown = JSON.parse(text);
    if (
      !file ||
      typeof file !== "object" ||
      !("inputs" in file) ||
      !Array.isArray(file.inputs)
    )
      throw new Error("Invalid dashboard");
    if (!file.inputs.some((i) => i?.table === table)) return;
    const panels =
      "panels" in file && Array.isArray(file.panels)
        ? file.panels.flatMap((panel) =>
            typeof panel?.name === "string" &&
            typeof panel.sql === "string" &&
            (references(panel.sql).length || wildcard.test(panel.sql))
              ? [panel.name]
              : [],
          )
        : [];
    return panels.length
      ? "Dashboard uses this table · Possible panels · " + panels.join(", ")
      : "Dashboard uses this table";
  }
  // Standalone SQL files have no input bindings. Treat token matches as
  // review hints, including matches in comments and quoted strings.
  const hits = references(text);
  if (hits.length) return "Possible reference · " + hits.join(", ");
  if (wildcard.test(text)) return "Possible wildcard reference";
  if (text.toLowerCase().includes(table.toLowerCase()))
    return "Possible table reference";
}

export function ImpactScan({
  repo,
  commit,
  table,
  names,
}: {
  repo: Repo;
  commit: string;
  table: string;
  names: Set<string>;
}) {
  const capture = useRequestLifetime({ route: true });
  const [pending, setPending] = useState(false);
  const [report, setReport] = useState<{
    items: Impact[];
    scanned: number;
    partial: boolean;
  }>();
  const [error, setError] = useState("");
  async function inspect() {
    const lifetime = capture();
    setPending(true);
    setError("");
    setReport(undefined);
    try {
      const tree = await lifetime.fetch(
        endpoint(repo, "tree", {
          rev: commit,
          path_hex: encodePath("queries"),
          limit: "100",
        }),
      );
      if (!tree.ok)
        throw new Error(
          tree.status === 404
            ? "No accessible queries folder at this revision."
            : "Could not read the team library.",
        );
      const list: Page<Entry> = await lifetime.read(() => tree.json());
      if (list.commit !== commit)
        throw new Error("The library revision changed.");
      const files = list.items.filter(
        (e) =>
          e.kind === "Blob" &&
          /^queries\/[^/]+\.(sql|dashboard\.json)$/i.test(e.path) &&
          encodePath(e.path) === e.path_hex,
      );
      let partial = !!list.next || files.length > 20;
      const items: Impact[] = [];
      let scanned = 0;
      for (const file of files.slice(0, 20)) {
        if (file.size != null && file.size > 65536) {
          partial = true;
          continue;
        }
        const res = await lifetime.fetch(
          endpoint(repo, "file-preview", {
            rev: commit,
            path_hex: file.path_hex,
          }),
        );
        if (!res.ok) {
          partial = true;
          continue;
        }
        const data: FilePreview = await lifetime.read(() => res.json());
        if (
          data.commit !== commit ||
          data.oid !== file.oid ||
          data.preview.state !== "inline"
        ) {
          partial = true;
          continue;
        }
        try {
          const label = binding(file.path, data.preview.text, table, names);
          if (label) items.push({ path: file.path, label });
          scanned++;
        } catch {
          partial = true;
        }
      }
      setReport({ items, scanned, partial });
    } catch (e) {
      if (lifetime.current())
        setError(
          e instanceof Error
            ? e.message
            : "Unable to inspect the team library.",
        );
    } finally {
      if (lifetime.current()) setPending(false);
    }
  }
  return (
    <div className="min-w-0">
      <Button
        variant="outline"
        size="sm"
        onClick={() => void inspect()}
        disabled={pending}
      >
        <FileSearchIcon />
        {pending ? "Checking library…" : "Check impact"}
      </Button>
      {error && (
        <p role="alert" className="mt-2 text-xs">
          {error}
        </p>
      )}
      {report && (
        <div className="mt-3 space-y-2 text-xs">
          <div role="status" className="text-muted-foreground">
            {report.items.length}{" "}
            {report.items.length === 1 ? "match" : "matches"} in{" "}
            {report.scanned} shared {report.scanned === 1 ? "file" : "files"} at{" "}
            {commit.slice(0, 7)}.{" "}
            {report.partial
              ? "Partial scan. Some files were skipped or outside the first 20."
              : ""}{" "}
            SQL matches are suggestions only.
          </div>
          {report.items.map((m) => (
            <Link
              key={m.path}
              className="flex flex-wrap justify-between gap-2 wrap-anywhere rounded-md border bg-background p-3 hover:underline"
              href={repoHref(repo, {
                view: "code",
                kind: "Blob",
                rev: commit,
                path: encodePath(m.path),
              })}
            >
              <span className="font-medium wrap-anywhere">{m.path}</span>
              <span className="text-muted-foreground">{m.label}</span>
            </Link>
          ))}
        </div>
      )}
    </div>
  );
}
