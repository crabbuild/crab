import { DatePicker } from "@/components/ui/date-picker";
import { Field, FieldLabel, FieldGroup } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { SlidersHorizontal } from "lucide-react";
import { Button } from "@/components/ui/button";
import {
  InputGroup,
  InputGroupInput,
  InputGroupAddon,
} from "@/components/ui/input-group";
import { useState } from "react";
import { Search, GitBranch, ChevronDown, ListFilter, X } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuTrigger,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
} from "@/components/ui/dropdown-menu";
import { navigate, useLocation } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

export const events = new Map(
  Object.entries({
    "": "All events",
    push: "Push",
    pull_request: "Pull request",
    merge_group: "Merge queue",
    schedule: "Schedule",
    workflow_dispatch: "Manual dispatch",
  }),
);
const statuses = new Map(
  Object.entries({
    "": "All statuses",
    pending: "Pending",
    queued: "Queued",
    executing: "In progress",
    success: "Success",
    failure: "Failure",
    cancelled: "Cancelled",
    cancelling: "Cancelling",
    skipped: "Skipped",
    timed_out: "Timed out",
    invalid_workflow: "Invalid workflow",
    check_limit: "Check limit",
  }),
);

export function useFilters(repo: Parameters<typeof repoHref>[0]) {
  const query = new URL(useLocation(), window.location.origin).searchParams;
  function day(key: string) {
    const value = query.get(key);
    return value &&
      /^\d{4}-\d{2}-\d{2}$/.test(value) &&
      Number.isFinite(Date.parse(value)) &&
      new Date(value).toISOString().startsWith(value)
      ? value
      : undefined;
  }
  const values = {
    actor: query.get("actor") || undefined,
    from: day("from"),
    to: day("to"),
    workflow: query.get("workflow") || undefined,
    event: query.get("event") || undefined,
    status: query.get("status") || undefined,
    branch: query.get("branch") || undefined,
    q: query.get("q") || undefined,
  };
  const href = (patch: Partial<typeof values> & { before?: string } = {}) =>
    repoHref(repo, { view: "actions", ...values, ...patch });
  const tab = query.get("storage");
  const storage = tab === "artifacts" || tab === "caches" ? tab : undefined;
  const before = query.get("before") || undefined;
  return {
    values,
    storage,
    // Only propagate known filters. Shared run links omit the viewer's search.
    run: (id: string, attempt?: number, job?: string, cursor?: number) =>
      repoHref(repo, {
        view: "actions",
        run: id,
        storage,
        ...values,
        before,
        attempt: attempt?.toString(),
        job,
        cursor: cursor?.toString(),
      }),
    back: storage
      ? repoHref(repo, { view: "actions", storage, before })
      : href({ before }),
    href,
    active: Object.values(values).some(Boolean),
    narrowed: Object.entries(values).some(
      ([key, value]) => key !== "workflow" && value,
    ),
    clear: repoHref(repo, { view: "actions" }),
  };
}

function FilterMenu({
  label,
  value,
  options,
  change,
}: {
  label: string;
  value: string;
  options: Map<string, string>;
  change: (v: string) => void;
}) {
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button
          variant={value ? "secondary" : "outline"}
          className="max-sm:flex-1"
          aria-label={label}
        >
          {options.get(value) ?? options.get("")}
          <ChevronDown data-icon="inline-end" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        <DropdownMenuRadioGroup value={value} onValueChange={change}>
          {Array.from(options).map(([id, name]) => (
            <DropdownMenuRadioItem key={id} value={id}>
              {name}
            </DropdownMenuRadioItem>
          ))}
        </DropdownMenuRadioGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}

export function RunFilters({
  filters,
}: {
  filters: ReturnType<typeof useFilters>;
}) {
  return <FilterForm filters={filters} key={filters.href()} />;
}

function FilterForm({ filters }: { filters: ReturnType<typeof useFilters> }) {
  const { values, href, active, clear } = filters;
  const [event, setEvent] = useState(values.event ?? "");
  const [status, setStatus] = useState(values.status ?? "");
  const [from, setFrom] = useState<string | null>(values.from ?? null);
  const [to, setTo] = useState<string | null>(values.to ?? null);
  const [actor, setActor] = useState(values.actor ?? "");
  const [more, setMore] = useState(Boolean(values.actor || from || to));
  const applied = [
    ["workflow", "Workflow", values.workflow?.split("/").at(-1)],
    ["q", "Search", values.q],
    ["branch", "Branch", values.branch],
    [
      "event",
      "Event",
      values.event && (events.get(values.event) ?? values.event),
    ],
    [
      "status",
      "Status",
      values.status && (statuses.get(values.status) ?? values.status),
    ],
    ["actor", "Actor", values.actor && "@" + values.actor],
    ["from", "From", values.from],
    ["to", "Through", values.to],
  ] as const;
  return (
    <form
      aria-label="Filter workflow runs"
      className="flex min-w-0 flex-wrap items-center gap-2 rounded-t-lg border border-b-0 bg-muted/40 px-3 py-2.5"
      onSubmit={(e) => {
        e.preventDefault();
        const data = new FormData(e.currentTarget);
        const field = (name: string) =>
          String(data.get(name) ?? "").trim() || undefined;
        navigate(
          href({
            actor: actor.trim().replace(/^@+/, "") || undefined,
            from: from ?? undefined,
            to: to ?? undefined,
            event: event || undefined,
            status: status || undefined,
            branch: field("branch"),
            q: field("q"),
          }),
        );
      }}
    >
      <InputGroup className="min-w-40 flex-1 basis-full bg-background sm:basis-52">
        <InputGroupInput
          type="search"
          aria-label="Search workflow runs"
          name="q"
          defaultValue={values.q}
          maxLength={120}
          placeholder="Search runs"
        />
        <InputGroupAddon>
          <Search />
        </InputGroupAddon>
      </InputGroup>
      <InputGroup className="max-w-full flex-1 basis-32 bg-background lg:w-36 lg:flex-none">
        <InputGroupInput
          name="branch"
          aria-label="Filter by branch"
          defaultValue={values.branch}
          placeholder="Branch"
        />
        <InputGroupAddon>
          <GitBranch />
        </InputGroupAddon>
      </InputGroup>
      <FilterMenu
        label="Filter by event"
        value={event}
        change={setEvent}
        options={events}
      />
      <FilterMenu
        label="Filter by status"
        value={status}
        change={setStatus}
        options={statuses}
      />
      <Button
        variant={more ? "secondary" : "outline"}
        type="button"
        size="icon"
        title="Actor and date filters"
        aria-label="Actor and date filters"
        aria-expanded={more}
        aria-controls="run-extra-filters"
        onClick={() => setMore(!more)}
      >
        <SlidersHorizontal />
      </Button>
      <Button variant="secondary" className="max-sm:grow" type="submit">
        <ListFilter data-icon="inline-start" />
        Filter
      </Button>
      {more && (
        <FieldGroup
          id="run-extra-filters"
          className="grid w-full grid-cols-1 gap-3 border-t pt-3 sm:grid-cols-3"
        >
          <Field className="min-w-0 gap-1.5">
            <FieldLabel htmlFor="run-actor">Actor</FieldLabel>
            <Input
              id="run-actor"
              placeholder="@username"
              value={actor}
              maxLength={120}
              onChange={(e) => setActor(e.target.value)}
            />
          </Field>
          <Field className="min-w-0 gap-1.5">
            <FieldLabel htmlFor="run-from">From (UTC)</FieldLabel>
            <DatePicker
              label="From"
              id="run-from"
              value={from}
              max={to ?? undefined}
              onValueChange={setFrom}
            />
          </Field>
          <Field className="min-w-0 gap-1.5">
            <FieldLabel htmlFor="run-to">Through (UTC)</FieldLabel>
            <DatePicker
              label="Through"
              id="run-to"
              value={to}
              min={from ?? undefined}
              onValueChange={setTo}
            />
          </Field>
        </FieldGroup>
      )}
      {active && (
        <div
          role="group"
          aria-label="Applied filters"
          className="flex w-full min-w-0 flex-wrap items-center gap-1.5 border-t pt-2"
        >
          {applied.map(
            ([key, label, value]) =>
              value && (
                <Button
                  key={key}
                  size="xs"
                  variant="outline"
                  className="max-w-full"
                  aria-label={
                    "Remove " + label.toLowerCase() + " filter: " + value
                  }
                  onClick={() => navigate(href({ [key]: undefined }))}
                >
                  <span className="text-muted-foreground">{label}</span>
                  <span className="truncate">{value}</span>
                  <X data-icon="inline-end" />
                </Button>
              ),
          )}
          <Button
            size="sm"
            variant="ghost"
            className="ml-auto"
            onClick={() => navigate(clear)}
          >
            <X data-icon="inline-start" />
            Clear filters
          </Button>
        </div>
      )}
    </form>
  );
}
