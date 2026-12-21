import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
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
  return {
    values,
    href,
    active: Object.values(values).some(Boolean),
    clear: repoHref(repo, { view: "actions" }),
  };
}

export function RunFilters({
  filters,
}: {
  filters: ReturnType<typeof useFilters>;
}) {
  const { values, href, active, clear } = filters;
  return (
    <form
      aria-label="Filter workflow runs"
      key={href()}
      className="flex min-w-0 flex-wrap items-center gap-2"
      onSubmit={(e) => {
        e.preventDefault();
        const data = new FormData(e.currentTarget);
        const field = (name: string) =>
          String(data.get(name) ?? "").trim() || undefined;
        navigate(
          href({
            event: field("event"),
            status: field("status"),
            branch: field("branch"),
            q: field("q"),
          }),
        );
      }}
    >
      <Input
        type="search"
        aria-label="Search workflow runs"
        name="q"
        defaultValue={values.q}
        maxLength={120}
        placeholder="Workflow, title or commit"
        className="min-w-36 flex-1"
      />
      <Input
        name="branch"
        aria-label="Filter by branch"
        defaultValue={values.branch}
        placeholder="Branch"
        className="w-36 max-w-full"
      />
      <select
        aria-label="Filter by event"
        name="event"
        defaultValue={values.event}
        className="h-8 rounded-md border bg-background px-2 text-sm"
      >
        <option value="">All events</option>
        <option value="push">Push events</option>
        <option value="pull_request">Pull requests</option>
        <option value="merge_group">Merge queue events</option>
        <option value="workflow_dispatch">Manual runs</option>
      </select>
      <select
        aria-label="Filter by status"
        name="status"
        defaultValue={values.status}
        className="h-8 rounded-md border bg-background px-2 text-sm"
      >
        <option value="">All statuses</option>
        {[
          "pending",
          "queued",
          "executing",
          "success",
          "failure",
          "cancelled",
          "cancelling",
          "timed_out",
          "invalid_workflow",
          "check_limit",
        ].map((s) => (
          <option key={s} value={s}>
            {s === "executing"
              ? "In progress"
              : s[0].toUpperCase() + s.slice(1).replaceAll("_", " ")}
          </option>
        ))}
      </select>
      <Button size="sm" variant="outline" type="submit">
        Filter
      </Button>
      {active && (
        <Button
          size="sm"
          variant="ghost"
          type="button"
          onClick={() => navigate(clear)}
        >
          Clear filters
        </Button>
      )}
    </form>
  );
}
