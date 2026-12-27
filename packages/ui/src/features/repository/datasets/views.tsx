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

type Saved = { name: string; href: string };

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
  chart?: ChartParams;
  view: StudioView;
  params: Record<string, string | undefined>;
}) {
  const key = JSON.stringify([
    "crab:dataset-views",
    view.account,
    view.repo.id,
  ]);
  const [draft, setDraft] = useState(false);
  const edited = chart && chart.sql !== params.sql;
  const includeChart = chart && !(edited && draft);
  const href = pinned(view, includeChart ? { ...params, ...chart } : params);
  const preview = chart && (
    <>
      {edited && (
        <label className="flex items-center gap-2 text-xs">
          <Checkbox
            checked={draft}
            onCheckedChange={(checked) => setDraft(checked === true)}
          />
          Use edited draft instead of the chart’s SQL
        </label>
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
        {includeChart
          ? "The link includes SQL and chart settings. Run the query to see results."
          : "Includes the edited SQL draft only."}
      </p>
    </>
  );

  const [views, setViews] = useState<Saved[]>([]);
  const [message, setMessage] = useState("");
  function save(next: Saved[]) {
    try {
      localStorage.setItem(key, JSON.stringify(next));
      setViews(next);
      setMessage("Saved views updated.");
    } catch {
      setMessage("Browser storage unavailable. Copy the link instead.");
    }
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
          className="max-h-(--radix-popover-content-available-height) max-w-[calc(100vw-2rem)] gap-2 overflow-auto p-3"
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
          <ul className="max-h-60 divide-y overflow-auto empty:hidden">
            {views.map((v) => (
              <li
                key={v.name}
                className="flex items-center justify-between gap-1"
              >
                <Link
                  className="flex min-w-0 items-center gap-1.5 break-all text-sm hover:underline"
                  href={v.href}
                >
                  {new URL(v.href, location.origin).searchParams.has(
                    "chart",
                  ) && <GraphIcon aria-label="Chart" className="shrink-0" />}
                  {v.name}
                </Link>
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label={`Delete ${v.name}`}
                  onClick={() =>
                    save(load(key).filter((x) => x.name !== v.name))
                  }
                >
                  <TrashIcon />
                </Button>
              </li>
            ))}
          </ul>
        </PopoverContent>
      </Popover>
    </div>
  );
}
