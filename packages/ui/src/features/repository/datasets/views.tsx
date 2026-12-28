import { Label } from "@/components/ui/label";
import { useState } from "react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import { chartLabels, aggregateLabels } from "./chart-data";
import type { ChartParams } from "../files/previews/data/sql-chart";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  BookmarkIcon,
  GraphIcon,
  LinkIcon,
  TrashIcon,
  StarIcon,
  StarFillIcon,
  KebabHorizontalIcon,
} from "@primer/octicons-react";
import type { Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

export type StudioView = {
  repo: Repository;
  account: string | null;
  rev: string;
  config: string;
  split: string;
};

export function pinned(
  view: StudioView,
  params: Record<string, string | undefined>,
) {
  const { repo, rev, config, split } = view;
  return repoHref(repo, {
    view: "datasets",
    repository_id: repo.id,
    rev,
    config,
    split,
    ...params,
  });
}

type Saved = {
  name: string;
  href: string;
  favorite?: boolean;
  folder?: string;
};

function load(key: string): Saved[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? "[]");
    if (Array.isArray(value))
      return value.filter(
        (x: unknown): x is Saved =>
          !!x &&
          typeof x === "object" &&
          "name" in x &&
          typeof x.name === "string" &&
          "href" in x &&
          typeof x.href === "string" &&
          (!("folder" in x) || typeof x.folder === "string") &&
          x.href.startsWith("/") &&
          new URL(x.href, location.origin).origin === location.origin,
      );
  } catch {
    // Restricted storage must leave sharing available.
  }
  return [];
}

export function CopyLink({ href, label }: { href: string; label: string }) {
  const [status, setStatus] = useState("");
  return (
    <>
      <Button
        type="button"
        size="sm"
        variant="outline"
        onClick={async () => {
          try {
            await navigator.clipboard.writeText(
              new URL(href, location.origin).href,
            );
            setStatus("Copied");
          } catch {
            setStatus("Select link");
          }
        }}
      >
        <LinkIcon />
        {label}
      </Button>
      {status === "Select link" ? (
        <Input
          aria-label="Pinned link"
          className="order-last"
          readOnly
          onFocus={(e) => e.target.select()}
          value={new URL(href, location.origin).href}
        />
      ) : (
        <span role="status" className="order-last text-xs empty:sr-only">
          {status}
        </span>
      )}
    </>
  );
}

export function ViewTools({
  view,
  params,
  chart,
}: {
  chart?: Omit<ChartParams, "sql"> & { sql?: string; scan?: string };
  view: StudioView;
  params: Record<string, string | undefined>;
}) {
  const key = JSON.stringify([
    "crab:dataset-views",
    view.account,
    view.repo.id,
  ]);
  const [draft, setDraft] = useState(false);
  const edited =
    chart?.sql !== undefined &&
    (chart.sql !== params.sql ||
      (params.engine === "server" && chart.scan !== params.scan));
  const includeChart = chart && !(edited && draft);
  const href = pinned(view, includeChart ? { ...params, ...chart } : params);
  const preview = chart && (
    <>
      {edited && (
        <Label className="flex items-center gap-2 text-xs">
          <Checkbox
            checked={draft}
            onCheckedChange={(checked) => setDraft(checked === true)}
          />
          Use edited draft instead of the chart’s SQL
        </Label>
      )}
      {includeChart && (
        <div className="grid gap-1 rounded-md bg-muted px-3 py-2 text-xs wrap-anywhere">
          <strong className="flex items-center gap-1.5 text-sm">
            <GraphIcon />
            {chartLabels[chart.chart]}
          </strong>
          <span>
            {[
              chart.x === "__row__" ? "Source row" : chart.x,
              chart.y,
              chart.group,
              chart.aggregate && aggregateLabels[chart.aggregate],
            ]
              .filter((value) => value && value !== "__none__")
              .join(" · ")}
          </span>
          {chart.sort && (
            <span>
              Sort by {chart.sort} {chart.desc ? "↓" : "↑"}
            </span>
          )}
          {chart.search && (
            <span>
              Search included ·{" "}
              <strong className="whitespace-pre-wrap">{chart.search}</strong>
            </span>
          )}
        </div>
      )}
      {edited && (
        <pre className="m-0 max-h-24 overflow-auto whitespace-pre-wrap break-all rounded-md border p-2 text-xs">
          {includeChart ? chart.sql : params.sql}
        </pre>
      )}
      <p className="m-0 text-xs text-muted-foreground">
        {chart.sql === undefined
          ? "Opens this page of rows with its filters, order and chart settings."
          : includeChart
            ? "The link includes SQL and chart settings. Run the query to see results."
            : "Includes the edited SQL draft only."}
        {params.criteria && (
          <span className="block">
            Filter values are included in this link.
          </span>
        )}
        {includeChart && chart.scan === "full" && (
          <strong className="block">Full split scan selected.</strong>
        )}
      </p>
    </>
  );

  const [views, setViews] = useState<Saved[]>([]);
  const [message, setMessage] = useState("");
  const [filter, setFilter] = useState("");
  const [editing, setEditing] = useState<string>();
  const [action, setAction] = useState<
    "rename" | "duplicate" | "update" | "delete"
  >();
  const visible = views
    .filter((v) =>
      [v.name, v.folder]
        .join(" ")
        .toLocaleLowerCase()
        .includes(filter.trim().toLocaleLowerCase()),
    )
    .sort(
      (a, b) =>
        Number(!!b.favorite) - Number(!!a.favorite) ||
        (a.folder ?? "").localeCompare(b.folder ?? ""),
    );
  function save(next: Saved[]) {
    try {
      localStorage.setItem(key, JSON.stringify(next));
      setViews(next);
      setFilter("");
      setEditing(undefined);
      setAction(undefined);
      setMessage("Saved views updated.");
    } catch {
      setMessage("Browser storage unavailable. Copy the link instead.");
    }
  }
  function manage(event: React.FormEvent<HTMLFormElement>, v: Saved) {
    event.preventDefault();
    const existing = load(key);
    const prior = existing.find((x) => x.name === v.name);
    if (!prior || prior.href !== v.href) {
      setMessage("This view changed. Reopen Views to refresh.");
      return;
    }
    if (action === "delete") return save(existing.filter((x) => x !== prior));
    if (action === "update")
      return save(existing.map((x) => (x === prior ? { ...x, href } : x)));
    const form = new FormData(event.currentTarget);
    const name = String(form.get("name")).trim();
    const folder = String(form.get("folder")).trim();
    if (
      !name ||
      existing.some(
        (x) => x.name === name && (action === "duplicate" || x !== prior),
      )
    ) {
      setMessage("Choose a unique view name.");
      return;
    }
    const next = { ...prior, name, folder };
    save(
      action === "duplicate"
        ? [next, ...existing]
        : existing.map((x) => (x === prior ? next : x)),
    );
  }
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-1.5">
      {chart ? (
        <Popover
          onOpenChange={(open) => {
            if (open) setDraft(false);
          }}
        >
          <PopoverTrigger asChild>
            <Button type="button" size="sm" variant="outline">
              <LinkIcon /> Copy view
            </Button>
          </PopoverTrigger>
          <PopoverContent
            aria-label="Share pinned view"
            collisionPadding={16}
            align="start"
            className="max-h-(--radix-popover-content-available-height) max-w-[calc(100vw-2rem)] gap-2 overflow-auto p-3"
          >
            <p className="m-0 text-sm font-medium">Share pinned view</p>
            {preview}
            <div className="flex flex-wrap items-center gap-2">
              <CopyLink key={href} href={href} label="Copy link" />
            </div>
          </PopoverContent>
        </Popover>
      ) : (
        <CopyLink key={href} href={href} label="Copy view" />
      )}
      <Popover
        onOpenChange={(open) => {
          if (open) {
            setDraft(false);
            setViews(load(key));
            setFilter("");
            setEditing(undefined);
            setAction(undefined);
            setMessage("");
          }
        }}
      >
        <PopoverTrigger asChild>
          <Button size="sm" variant="outline">
            <BookmarkIcon />
            Views
          </Button>
        </PopoverTrigger>
        <PopoverContent
          aria-label="Saved views"
          collisionPadding={16}
          align={chart ? "start" : "end"}
          className="w-96 max-h-(--radix-popover-content-available-height) max-w-[calc(100vw-2rem)] gap-2 overflow-auto p-3"
        >
          <p className="m-0 text-sm font-medium">Saved in this browser</p>
          {preview}
          <form
            className="flex gap-2"
            onSubmit={(e) => {
              e.preventDefault();
              const name = String(
                new FormData(e.currentTarget).get("name") ?? "",
              ).trim();
              const existing = load(key);
              if (!name || existing.some((v) => v.name === name)) {
                setMessage("Choose a unique view name.");
                return;
              }
              save([{ name, href }, ...existing]);
              e.currentTarget.reset();
            }}
          >
            <Input
              aria-label="View name"
              placeholder="View name"
              name="name"
              required
              maxLength={80}
            />
            <Button type="submit">Save view</Button>
          </form>
          <p role="status" className="m-0 text-xs empty:sr-only">
            {message}
          </p>
          {!!views.length && (
            <Input
              aria-label="Search saved views"
              type="search"
              placeholder="Search views or folders"
              value={filter}
              onChange={(e) => setFilter(e.target.value)}
            />
          )}
          {views.length > 0 && !visible.length && (
            <p className="text-xs">No matching views.</p>
          )}
          <ul className="max-h-72 divide-y overflow-auto empty:hidden">
            {visible.map((v) => {
              const label = v.favorite ? "Unfavorite" : "Favorite";
              const open = editing === v.name;
              const url = new URL(v.href, location.origin);
              return (
                <li key={v.name} className="py-1.5">
                  <div className="flex items-center gap-1">
                    <Button
                      variant="ghost"
                      size="icon-sm"
                      aria-label={label + " " + v.name}
                      title={label}
                      onClick={() =>
                        save(
                          load(key).map((x) =>
                            x.name === v.name
                              ? { ...x, favorite: !x.favorite }
                              : x,
                          ),
                        )
                      }
                    >
                      {v.favorite ? (
                        <StarFillIcon className="text-amber-600 dark:text-amber-400" />
                      ) : (
                        <StarIcon />
                      )}
                    </Button>
                    <Link
                      className="min-w-0 flex-1 text-sm hover:underline wrap-anywhere"
                      href={v.href}
                    >
                      <span className="flex items-center gap-1.5 font-medium">
                        {url.searchParams.has("chart") && (
                          <GraphIcon aria-label="Chart" className="shrink-0" />
                        )}
                        {v.name}
                      </span>
                      <span
                        aria-hidden="true"
                        className="block truncate text-xs text-muted-foreground"
                      >
                        {[
                          v.folder,
                          url.searchParams.get("engine") === "server"
                            ? "Server SQL"
                            : url.searchParams.has("sql")
                              ? "Browser SQL"
                              : "Rows",
                          url.searchParams.get("split"),
                        ]
                          .filter(Boolean)
                          .join(" · ")}
                      </span>
                    </Link>
                    <Button
                      size="icon-sm"
                      variant="ghost"
                      title="Manage view"
                      aria-label={"Manage " + v.name}
                      aria-expanded={open}
                      onClick={() => {
                        setEditing(open ? undefined : v.name);
                        setAction(undefined);
                        setMessage("");
                      }}
                    >
                      <KebabHorizontalIcon />
                    </Button>
                  </div>
                  {open && (
                    <div className="mt-1 rounded-md border bg-muted/40 p-2">
                      {!action ? (
                        <div className="flex flex-wrap gap-1">
                          {(
                            ["rename", "duplicate", "update", "delete"] as const
                          ).map((option) => (
                            <Button
                              key={option}
                              variant="ghost"
                              size="xs"
                              aria-label={
                                option === "delete"
                                  ? "Delete " + v.name
                                  : undefined
                              }
                              onClick={() => setAction(option)}
                            >
                              {
                                {
                                  rename: "Rename / move",
                                  duplicate: "Duplicate",
                                  update: "Update",
                                  delete: <TrashIcon />,
                                }[option]
                              }
                            </Button>
                          ))}
                        </div>
                      ) : (
                        <form
                          className="grid gap-2 text-xs"
                          onSubmit={(event) => manage(event, v)}
                        >
                          {action === "update" ? (
                            "Replace this link with the current view?"
                          ) : action === "delete" ? (
                            "Delete this saved view?"
                          ) : (
                            <>
                              <Input
                                name="name"
                                aria-label="New view name"
                                maxLength={80}
                                required
                                defaultValue={
                                  action === "duplicate"
                                    ? v.name + " copy"
                                    : v.name
                                }
                              />
                              <Input
                                name="folder"
                                aria-label="Folder"
                                placeholder="Folder (optional)"
                                maxLength={60}
                                defaultValue={v.folder}
                              />
                            </>
                          )}
                          <div className="flex gap-2">
                            <Button
                              type="submit"
                              size="sm"
                              variant={
                                action === "delete" ? "destructive" : "default"
                              }
                            >
                              {action === "delete"
                                ? "Confirm delete"
                                : action === "update"
                                  ? "Update view"
                                  : action === "duplicate"
                                    ? "Create copy"
                                    : "Save changes"}
                            </Button>
                            <Button
                              size="sm"
                              variant="ghost"
                              onClick={() => setAction(undefined)}
                            >
                              Cancel
                            </Button>
                          </div>
                        </form>
                      )}
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        </PopoverContent>
      </Popover>
    </div>
  );
}
