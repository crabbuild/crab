import { useState } from "react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { BookmarkIcon, LinkIcon, TrashIcon } from "@primer/octicons-react";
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
}: {
  view: StudioView;
  params: Record<string, string | undefined>;
}) {
  const key = JSON.stringify([
    "crab:dataset-views",
    view.account,
    view.repo.id,
  ]);
  const href = pinned(view, params);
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
      <CopyLink key={href} href={href} label="Copy view" />
      <Popover
        onOpenChange={(open) => {
          if (open) {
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
          align="end"
          className="max-h-(--radix-popover-content-available-height) max-w-[calc(100vw-2rem)] gap-2 overflow-auto p-3"
        >
          <p className="m-0 text-sm font-medium">Saved in this browser</p>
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
                  className="break-all text-sm hover:underline"
                  href={v.href}
                >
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
