import { useState } from "react";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { endpoint, useRequest, type Repository, type Commit } from "@/lib/api";
import { short } from "@/lib/format";
import type { Page, PullRequest } from "../model";

export type Range = { from: string; to: string };

export function CommitRange({
  repo,
  pull,
  base,
  previous,
  onCompare,
}: {
  repo: Repository;
  pull: PullRequest;
  base: string;
  previous?: string;
  onCompare: (selection?: Range) => void;
}) {
  const source = pull.head_repository ?? repo;
  const [cursor, setCursor] = useState<string>();
  const [earlier, setEarlier] = useState<Commit[]>([]);
  const page = useRequest<Page<Commit, string>>(
    endpoint(source, "commits", {
      rev: pull.head_oid,
      base: pull.base_oid,
      upstream: pull.head_repository ? repo.id : undefined,
      limit: "50",
      cursor,
    }),
    source.id,
  );
  const commits = [...earlier, ...(page.data?.items ?? [])];
  const labels = new Map<string, string>();
  labels.set(base, "PR merge base");
  labels.set(pull.head_oid, "Current head");
  if (previous) labels.set(previous, "Previous visit");
  if (pull.original_head_oid && !labels.has(pull.original_head_oid))
    labels.set(pull.original_head_oid, "Original head");
  for (const commit of commits)
    if (!labels.has(commit.oid))
      labels.set(commit.oid, commit.message.split("\n")[0].slice(0, 80));
  const options = Array.from(labels, ([value, label]) => ({
    value,
    label: short(value) + " · " + label,
  }));
  const [start, setStart] = useState(base);
  const [to, setTo] = useState(pull.head_oid);
  const parent = commits.find((c) => c.oid === to)?.parents[0];
  const from = start === "parent" ? parent : start;
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-2 text-sm">
      <FieldSelect
        className="w-full sm:w-64"
        label="Compare from"
        value={start}
        options={[
          {
            value: "parent",
            label: "Selected commit’s first parent",
            disabled: !parent,
          },
          ...options,
        ]}
        onValueChange={(value) => {
          setStart(value);
          onCompare();
        }}
      />
      <span className="text-muted-foreground">to</span>
      <FieldSelect
        className="w-full sm:w-64"
        label="Compare to"
        value={to}
        options={options}
        onValueChange={(value) => {
          setTo(value);
          onCompare();
        }}
      />
      <Button
        size="sm"
        variant="outline"
        disabled={!from || from === to}
        onClick={() => from && onCompare({ from, to })}
      >
        Compare
      </Button>
      {page.loading && <span role="status">Loading commits…</span>}
      {page.data?.next && (
        <Button
          variant="ghost"
          size="sm"
          onClick={() => {
            setEarlier(commits);
            setCursor(page.data?.next ?? undefined);
          }}
        >
          Load older commits
        </Button>
      )}
      {page.error && (
        <span role="alert">
          {page.error}{" "}
          <Button variant="outline" size="sm" onClick={page.retry}>
            Retry commits
          </Button>
        </span>
      )}
      {!from && !page.loading && (
        <span role="status">
          Select a commit with a parent, or choose a starting revision.
        </span>
      )}
      {from === to && (
        <span role="status">Choose two different revisions.</span>
      )}
    </div>
  );
}
