import { useState } from "react";
import {
  ActivityIcon,
  BellIcon,
  BellRingIcon,
  ChevronRightIcon,
  GitCommitHorizontalIcon,
  RefreshCwIcon,
  XIcon,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import type { IcebergControls } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { readTableMetadata } from "./table-read";
import { TableOperations } from "./table-operations";

type Monitors = [string, IcebergControls][];
const states = ["Alerts", "Pending", "Passed"] as const;

export function TableMonitors({ repo }: { repo: Repository }) {
  const [open, setOpen] = useState(false);
  const [watch, setWatch] = useState(false);
  const [dismissed, setDismissed] = useState(new Map<string, number>());
  const [filter, setFilter] = useState("All");
  const [search, setSearch] = useState("");
  const state = useRequest<Monitors>(
    open || watch ? endpoint(repo, "tables/monitors") : null,
    repo.id,
    readTableMetadata<Monitors>,
    { revision: repo.id, interval: () => 60_000 },
  );
  const monitors = (state.data ?? [])
    .flatMap(([id, view]) => {
      const { rule, owner } = view.policy;
      if (!rule) return [];
      const check = view.history[0];
      const status: (typeof states)[number] = !check
        ? "Pending"
        : check.alerts.length
          ? "Alerts"
          : "Passed";
      return [
        {
          id,
          rule,
          owner,
          check,
          status,
          running: (view.running_until_ms ?? 0) > Date.now(),
          name: rule.namespace + "." + rule.table,
        },
      ];
    })
    .sort(
      (a, b) =>
        states.indexOf(a.status) - states.indexOf(b.status) ||
        a.name.localeCompare(b.name),
    );
  const alerts = monitors.filter(
    (m) => m.status === "Alerts" && dismissed.get(m.id) !== m.check.checked_ms,
  );
  const matches = monitors.filter(({ name, owner, rule }) =>
    [name, owner, rule.column, rule.reference]
      .join(" ")
      .toLowerCase()
      .includes(search.trim().toLowerCase()),
  );
  const visible = matches.filter(
    (m) => filter === "All" || m.status === filter,
  );
  return (
    <>
      {repo.can_admin && (
        <TableOperations repo={repo} showQuality={() => setOpen(true)} />
      )}
      <Dialog open={open} onOpenChange={setOpen}>
        <DialogTrigger asChild>
          <Button
            variant="outline"
            title="Quality dashboard"
            aria-label="Quality dashboard"
          >
            <ActivityIcon />
            <span className="max-sm:hidden">Quality</span>
          </Button>
        </DialogTrigger>
        <DialogContent className="max-h-[88dvh] grid-cols-1 overflow-auto sm:max-w-2xl sm:p-6">
          <DialogHeader>
            <DialogTitle>Quality dashboard</DialogTitle>
            <DialogDescription>
              Scheduled checks across {repo.name}.
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              variant={watch ? "secondary" : "outline"}
              aria-pressed={watch}
              onClick={() => setWatch(!watch)}
            >
              {watch ? <BellRingIcon /> : <BellIcon />} Watch alerts
            </Button>
            <span className="mr-auto text-xs text-muted-foreground max-sm:order-last max-sm:basis-full">
              Check every minute while Tables is open.
            </span>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Refresh monitors"
              title="Refresh monitors"
              disabled={state.loading}
              onClick={state.retry}
            >
              <RefreshCwIcon />
            </Button>
          </div>
          <Result state={state}>
            {() =>
              monitors.length ? (
                <>
                  <Input
                    type="search"
                    aria-label="Search monitors"
                    placeholder="Search by table, field, owner or branch"
                    value={search}
                    onChange={(e) => setSearch(e.target.value)}
                  />
                  <div
                    className="flex flex-wrap gap-1"
                    role="group"
                    aria-label="Monitor status"
                  >
                    {["All", ...states].map((s) => (
                      <Button
                        key={s}
                        size="sm"
                        variant={filter === s ? "secondary" : "ghost"}
                        aria-pressed={filter === s}
                        onClick={() => setFilter(s)}
                      >
                        {s}{" "}
                        {s === "All"
                          ? matches.length
                          : matches.filter((m) => m.status === s).length}
                      </Button>
                    ))}
                  </div>
                  <div className="space-y-2">
                    {!visible.length && (
                      <p role="status">No monitors match these filters.</p>
                    )}
                    {visible.map(
                      ({ id, rule, name, owner, check, status, running }) => {
                        const href = (rev: string) =>
                          repoHref(repo, {
                            view: "tables",
                            rev,
                            namespace: rule.namespace,
                            table: rule.table,
                          });
                        return (
                          <article
                            key={id}
                            className="space-y-2 rounded-lg border p-3 text-xs wrap-anywhere"
                          >
                            <Link
                              className="flex items-center gap-2 text-sm hover:underline"
                              onClick={() => setOpen(false)}
                              href={href(rule.reference)}
                            >
                              <Badge
                                variant={
                                  status === "Alerts"
                                    ? "warning"
                                    : status === "Passed"
                                      ? "success"
                                      : "secondary"
                                }
                              >
                                {status}
                              </Badge>
                              <strong className="flex-1 font-medium">
                                {name}
                              </strong>
                              <ChevronRightIcon className="size-4 shrink-0 text-muted-foreground" />
                            </Link>
                            <p className="text-muted-foreground">
                              {rule.reference.slice(11)} · {rule.column} ·{" "}
                              {owner || "Unassigned"} · Every {rule.hours}h
                            </p>
                            {check?.alerts.map((alert, i) => (
                              <p key={i} className="font-medium">
                                {alert}
                              </p>
                            ))}
                            <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-muted-foreground">
                              <span className="mr-auto">
                                {running
                                  ? "Check in progress"
                                  : check
                                    ? "Checked " +
                                      new Date(
                                        check.checked_ms,
                                      ).toLocaleString()
                                    : "Waiting for the first check"}
                              </span>
                              {check?.commit && (
                                <Link
                                  href={href(check.commit)}
                                  onClick={() => setOpen(false)}
                                  aria-label={
                                    "Open checked revision of " + name
                                  }
                                  title={check.commit}
                                  className="inline-flex items-center gap-1 font-mono hover:underline"
                                >
                                  <GitCommitHorizontalIcon className="size-4" />
                                  {check.commit.slice(0, 8)}
                                </Link>
                              )}
                            </div>
                          </article>
                        );
                      },
                    )}
                  </div>
                </>
              ) : (
                <p className="rounded-lg border p-4 text-muted-foreground">
                  No scheduled checks visible. Repository admins can schedule
                  checks from a table’s controls.
                </p>
              )
            }
          </Result>
        </DialogContent>
      </Dialog>
      {watch && !open && (state.error || alerts.length > 0) && (
        <div
          role="status"
          className="order-last flex basis-full items-center gap-2 rounded-lg border bg-muted/40 p-2 text-sm"
        >
          <BellRingIcon className="size-4 shrink-0" />
          <span className="mr-auto">
            {state.error
              ? "Quality updates paused"
              : alerts.length +
                (alerts.length === 1
                  ? " table has alerts"
                  : " tables have alerts")}
          </span>
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              setFilter(state.error ? "All" : "Alerts");
              setSearch("");
              setOpen(true);
            }}
          >
            {state.error ? "Details" : "View alerts"}
          </Button>
          {!state.error && (
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Dismiss alerts"
              onClick={() =>
                setDismissed(
                  new Map(monitors.map((m) => [m.id, m.check?.checked_ms])),
                )
              }
            >
              <XIcon />
            </Button>
          )}
        </div>
      )}
    </>
  );
}
