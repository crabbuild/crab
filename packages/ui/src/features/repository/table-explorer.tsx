import { useState } from "react";
import {
  ArrowUpIcon,
  ChevronRightIcon,
  FolderIcon,
  Table2Icon,
} from "lucide-react";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { Spinner } from "@/components/ui/spinner";
import type { Repository } from "@/lib/api";
import type { IcebergBrowserView } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { useTableCatalog } from "./table-read";

export function CatalogTree({
  repo,
  commit,
  view,
  namespace,
  cursor,
  close,
}: {
  repo: Repository;
  commit: string;
  view: IcebergBrowserView;
  namespace?: string;
  cursor?: string;
  close: () => void;
}) {
  // Reuse the displayed page. A direct table link has no siblings until
  // the reader explicitly asks for them.
  const [folder, setFolder] = useState<{ name?: string; cursor?: string }>();
  const name = folder ? folder.name : namespace;
  const request = useTableCatalog(
    repo,
    folder ? { rev: commit, namespace: name, cursor: folder.cursor } : null,
  );
  const page = folder ? request.data : view.table ? undefined : view;
  const parent = name?.split(".").slice(0, -1).join(".") || undefined;
  const more = page?.next_cursor;
  return (
    <nav
      aria-label="Explore namespaces"
      className="min-w-0 space-y-1 border-t pt-3"
    >
      <div className="flex items-center gap-1 text-xs font-medium text-muted-foreground">
        {name && (
          <Button
            size="icon-xs"
            variant="ghost"
            aria-label="Parent namespace"
            title="Parent namespace"
            onClick={() => setFolder({ name: parent })}
          >
            <ArrowUpIcon />
          </Button>
        )}
        <span className="truncate" title={name}>
          {name || "Namespaces"}
        </span>
      </div>
      {!folder && view.table ? (
        <Button
          size="sm"
          variant="outline"
          className="w-full"
          onClick={() => setFolder({ name })}
        >
          <FolderIcon />
          Browse namespace
        </Button>
      ) : request.loading && folder ? (
        <p role="status" className="flex items-center gap-2 p-2 text-xs">
          <Spinner />
          Loading names…
        </p>
      ) : !page?.connection || page.commit !== commit ? (
        <div role="alert" className="text-xs wrap-anywhere">
          {request.error ?? "The catalog changed. Refresh Tables."}
          <Button size="xs" variant="outline" onClick={request.retry}>
            Retry
          </Button>
        </div>
      ) : (
        <>
          {page.namespaces.map((n) => (
            <Button
              key={n}
              variant="ghost"
              size="sm"
              className="w-full justify-start font-normal"
              onClick={() => setFolder({ name: n })}
              aria-label={"Explore " + n}
            >
              <FolderIcon className="text-muted-foreground" />
              <span className="truncate">{n.split(".").at(-1)}</span>
              <ChevronRightIcon className="ml-auto text-muted-foreground" />
            </Button>
          ))}
          {page.tables.map((table) => (
            <Link
              key={table}
              aria-label={"Open " + name + "." + table}
              title={table}
              href={repoHref(repo, {
                view: "tables",
                rev: commit,
                namespace: name,
                table,
              })}
              onClick={close}
              className="flex items-center gap-2 rounded-md px-2 py-2 text-foreground hover:bg-muted"
            >
              <Table2Icon className="size-4 shrink-0 text-info" />
              <span className="truncate">{table}</span>
            </Link>
          ))}
          {!page.tables.length && !page.namespaces.length && (
            <p className="p-2 text-xs text-muted-foreground">
              No entries here.
            </p>
          )}
          <div className="flex flex-wrap gap-1">
            {(folder ? folder.cursor : cursor) && (
              <Button
                variant="ghost"
                size="xs"
                onClick={() => setFolder({ name })}
              >
                First page
              </Button>
            )}
            {more && (
              <Button
                variant="outline"
                size="xs"
                onClick={() => setFolder({ name, cursor: more })}
              >
                More entries
                <ChevronRightIcon />
              </Button>
            )}
          </div>
        </>
      )}
    </nav>
  );
}
