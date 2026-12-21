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

export function useFilters(repo: Parameters<typeof repoHref>[0]) {
  const query = new URL(useLocation(), window.location.origin).searchParams;
  const values = {
    workflow: query.get("workflow") || undefined,
    event: query.get("event") || undefined,
    status: query.get("status") || undefined,
    branch: query.get("branch") || undefined,
    q: query.get("q") || undefined,
  };
  const href = (patch: Partial<typeof values> & { before?: string } = {}) =>
    repoHref(repo, { view: "actions", ...values, ...patch });
  const before = query.get("before") || undefined;
  return {
    values,
    // Only propagate known filters. Shared run links omit the viewer's search.
    run: (id: string, attempt?: number, job?: string, cursor?: number) =>
      repoHref(repo, {
        view: "actions",
        run: id,
        ...values,
        before,
        attempt: attempt?.toString(),
        job,
        cursor: cursor?.toString(),
      }),
    back: href({ before }),
    href,
    active: Object.values(values).some(Boolean),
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
  options: Record<string, string>;
  change: (v: string) => void;
}) {
  return (
    <DropdownMenu modal={false}>
      <DropdownMenuTrigger asChild>
        <Button variant={value ? "secondary" : "outline"} aria-label={label}>
          {options[value] ?? options[""]}
          <ChevronDown data-icon="inline-end" />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="min-w-44">
        <DropdownMenuRadioGroup value={value} onValueChange={change}>
          {Object.entries(options).map(([id, name]) => (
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
            event: event || undefined,
            status: status || undefined,
            branch: field("branch"),
            q: field("q"),
          }),
        );
      }}
    >
      <InputGroup className="min-w-40 flex-1 basis-52 bg-background">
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
        options={{
          "": "All events",
          push: "Push",
          pull_request: "Pull request",
          merge_group: "Merge queue",
          workflow_dispatch: "Manual dispatch",
        }}
      />
      <FilterMenu
        label="Filter by status"
        value={status}
        change={setStatus}
        options={{
          "": "All statuses",
          pending: "Pending",
          queued: "Queued",
          executing: "In progress",
          success: "Success",
          failure: "Failure",
          cancelled: "Cancelled",
          cancelling: "Cancelling",
          timed_out: "Timed out",
          invalid_workflow: "Invalid workflow",
          check_limit: "Check limit",
        }}
      />
      <Button variant="secondary" type="submit">
        <ListFilter data-icon="inline-start" />
        Filter
      </Button>
      {active && (
        <Button
          size="sm"
          variant="ghost"
          type="button"
          onClick={() => navigate(clear)}
        >
          <X data-icon="inline-start" />
          Clear filters
        </Button>
      )}
    </form>
  );
}
