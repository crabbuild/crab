import { useState } from "react";
import {
  CalendarClockIcon,
  GitCommitHorizontalIcon,
  CircleAlertIcon,
  RefreshCwIcon,
  ShieldCheckIcon,
} from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import { Link } from "@/components/navigation/link";
import { repoHref } from "@/lib/repository-route";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Disclosure } from "@/components/ui/collapsible";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Field, FieldLabel, FieldSet } from "@/components/ui/field";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { endpoint, useRequest, type Refs } from "@/lib/api";
import type {
  IcebergBrowserView,
  IcebergControls,
  IcebergPolicy,
  IcebergRule,
} from "@/lib/contracts";
import { RuleTest } from "./table-rule-test";
import { topLevelColumns, type TableSource } from "./table-rows";

type Props = TableSource & {
  id: string;
  initialAlerts: number;
  refs: Refs;
  reference: string;
};
const classifications: Record<string, string> = {
  internal: "Internal",
  confidential: "Confidential",
  restricted: "Restricted",
};
const intervals: Record<string, string> = {
  1: "Hourly",
  24: "Daily",
  168: "Weekly",
};
function summary(rule: IcebergRule) {
  return (
    <span className="wrap-anywhere">
      {intervals[rule.hours]} · {rule.reference.slice(11)} · {rule.column} · ≥{" "}
      {rule.min_rows.toLocaleString()} rows · ≤ {rule.max_null_percent}% nulls
      {rule.unique && " · Unique"}
    </span>
  );
}

export function TableControls(props: Props) {
  const { repo, id, table } = props;
  const [draft, setDraft] = useState<Draft>();
  const [lastAlerts, setLastAlerts] = useState<number>();
  const mutation = useMutation(props.csrf, repo);
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState("checks");
  const url = endpoint(repo, "tables/controls", { id });
  const state = useRequest<IcebergControls>(
    open ? url : null,
    repo.id,
    undefined,
    {
      revision: id,
      interval: (view) => {
        if (tab !== "checks" || view.next_ms == null) return null;
        return view.running_until_ms
          ? 15_000
          : Math.max(15_000, view.next_ms - Date.now());
      },
    },
  );
  function selectTab(value: string) {
    setTab(value);
    if (value === "checks") state.retry();
  }
  const latest = state.data?.history?.[0];
  const alerts = !state.data
    ? (lastAlerts ?? props.initialAlerts)
    : latest && latest.revision === state.data?.revision
      ? latest.alerts.length
      : 0;
  return (
    <Dialog
      open={open}
      onOpenChange={(visible) => {
        if (mutation.pending) return;
        setOpen(visible);
        if (visible) setTab(draft ? "policy" : "checks");
        else if (state.data) setLastAlerts(alerts);
      }}
    >
      <DialogTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          title="Quality & access"
          className="relative max-sm:size-9 max-sm:p-0"
        >
          {alerts ? (
            <CircleAlertIcon className="text-warning" />
          ) : (
            <ShieldCheckIcon className="text-info" />
          )}
          <span className="max-sm:sr-only">Quality & access</span>
          {draft && (
            <>
              <Badge variant="secondary" className="max-sm:sr-only">
                Draft
              </Badge>
              <span className="absolute -top-0.5 -right-0.5 size-2 rounded-full bg-info sm:hidden" />
            </>
          )}
          {alerts > 0 && (
            <Badge variant="warning" className="max-sm:sr-only">
              {alerts} {alerts === 1 ? "alert" : "alerts"}
            </Badge>
          )}
        </Button>
      </DialogTrigger>
      <DialogContent className="flex max-h-[94dvh] flex-col gap-3 overflow-hidden sm:max-w-xl [&_p]:my-0">
        <DialogHeader className="gap-1 pr-6">
          <DialogTitle>Quality & access</DialogTitle>
          <DialogDescription className="wrap-anywhere">
            {props.namespace}.{table} · All revisions
          </DialogDescription>
        </DialogHeader>
        <Result state={state} timingLabel="Table policies">
          {(view) => {
            const policy = view.policy;
            const rule = policy.rule;
            const admin = repo.can_admin;
            const editable = admin && repo.access === "write" && !repo.archived;
            return (
              <Tabs
                value={tab}
                onValueChange={selectTab}
                className="min-h-0 min-w-0 gap-3 text-sm [&_[data-slot=tabs-content]]:flex-auto"
              >
                <TabsList
                  className="w-full shrink-0"
                  aria-label="Table policies"
                >
                  <TabsTrigger disabled={mutation.pending} value="checks">
                    Checks
                  </TabsTrigger>
                  <TabsTrigger value="policy">
                    {editable ? "Settings" : "Access"}
                  </TabsTrigger>
                  {admin && (
                    <TabsTrigger disabled={mutation.pending} value="audit">
                      Audit
                    </TabsTrigger>
                  )}
                </TabsList>
                <TabsContent
                  value="checks"
                  className="space-y-4 overflow-y-auto"
                >
                  <section className="space-y-2 rounded-lg border bg-muted/40 p-4">
                    <div className="flex items-center gap-2">
                      <CalendarClockIcon className="size-4 text-info" />
                      <strong className="mr-auto font-medium">
                        {rule
                          ? view.running_until_ms &&
                            view.running_until_ms > Date.now()
                            ? "Running"
                            : view.next_ms && view.next_ms <= Date.now()
                              ? "Queued"
                              : "Scheduled"
                          : admin || policy.share_results
                            ? "Monitoring off"
                            : "Admin access only"}
                      </strong>
                      <Button
                        size="icon-sm"
                        variant="outline"
                        aria-label="Refresh checks"
                        onClick={state.retry}
                      >
                        <RefreshCwIcon />
                      </Button>
                    </div>
                    {rule ? (
                      <>
                        <p>{summary(rule)}</p>
                        {view.next_ms != null && !view.running_until_ms && (
                          <p className="text-xs text-muted-foreground">
                            Next check due{" "}
                            {new Date(view.next_ms).toLocaleString()}
                          </p>
                        )}
                      </>
                    ) : editable ? (
                      <>
                        <p>
                          Check row count, missing values and uniqueness on a
                          schedule.
                        </p>
                        <Button size="sm" onClick={() => setTab("policy")}>
                          Set up monitoring
                        </Button>
                      </>
                    ) : (
                      <p>
                        {admin || policy.share_results
                          ? "No active schedule."
                          : "Only administrators can see check results."}
                      </p>
                    )}
                  </section>
                  {(admin || policy.share_results) && (
                    <div className="space-y-2">
                      <h3 className="mt-0 mb-2 font-semibold">Recent checks</h3>
                      {!view.history.length && (
                        <p className="text-muted-foreground">
                          No completed runs yet.
                        </p>
                      )}
                      {view.history.map((check) => {
                        const checkedRule =
                          check.revision === view.revision
                            ? rule
                            : view.audit.find(
                                (event) => event.revision === check.revision,
                              )?.policy.rule;
                        return (
                          <div
                            key={check.checked_ms}
                            className="space-y-2 rounded-lg border p-3"
                          >
                            <div className="flex flex-wrap items-center gap-2">
                              <Badge
                                variant={
                                  check.alerts.length ? "warning" : "success"
                                }
                              >
                                {check.alerts.length ? "Attention" : "Passed"}
                              </Badge>
                              {check.revision !== view.revision && (
                                <Badge variant="secondary">
                                  Previous policy
                                </Badge>
                              )}
                              <span className="text-xs text-muted-foreground">
                                {new Date(check.checked_ms).toLocaleString()}
                              </span>
                              {check.commit &&
                                (checkedRule ? (
                                  <Link
                                    onClick={() => setOpen(false)}
                                    className="ml-auto inline-flex items-center gap-1 text-xs underline underline-offset-2"
                                    aria-label={`Open checked revision ${check.commit.slice(0, 8)}`}
                                    href={repoHref(repo, {
                                      view: "tables",
                                      rev: check.commit,
                                      namespace: checkedRule.namespace,
                                      table: checkedRule.table,
                                    })}
                                  >
                                    <GitCommitHorizontalIcon className="size-4" />
                                    <code>{check.commit.slice(0, 8)}</code>
                                  </Link>
                                ) : (
                                  <code
                                    className="ml-auto text-xs"
                                    title={check.commit}
                                  >
                                    {check.commit.slice(0, 8)}
                                  </code>
                                ))}
                            </div>
                            {check.alerts.map((message) => (
                              <p
                                className="flex items-start gap-2 wrap-anywhere"
                                key={message}
                              >
                                <CircleAlertIcon className="mt-0.5 size-4 shrink-0 text-warning" />
                                {message}
                              </p>
                            ))}
                            {check.rows !== null && (
                              <p className="text-xs tabular-nums text-muted-foreground">
                                {BigInt(check.rows).toLocaleString()} rows ·{" "}
                                {BigInt(check.nulls ?? "0").toLocaleString()}{" "}
                                nulls
                                {check.duplicates !== null &&
                                  " · " +
                                    BigInt(check.duplicates).toLocaleString() +
                                    " duplicates"}
                              </p>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </TabsContent>
                <TabsContent
                  value="policy"
                  className="flex min-h-0 flex-col overflow-y-auto data-[state=inactive]:hidden"
                >
                  {editable ? (
                    <Settings
                      {...props}
                      url={url}
                      view={view}
                      mutation={mutation}
                      revalidate={state.retry}
                      draft={draft}
                      change={setDraft}
                      refresh={(saved) => {
                        setDraft(undefined);
                        mutation.reset();
                        state.retry();
                        if (saved) setTab("checks");
                      }}
                    />
                  ) : (
                    <Policy policy={policy} />
                  )}
                </TabsContent>
                {admin && (
                  <TabsContent
                    value="audit"
                    className="space-y-3 overflow-y-auto"
                  >
                    <h3 className="mt-0 mb-2 font-semibold">Policy changes</h3>
                    {!view.audit.length && (
                      <p className="text-muted-foreground">
                        No edits recorded.
                      </p>
                    )}
                    {view.audit.map((event) => (
                      <div
                        className="space-y-2 rounded-lg border p-3"
                        key={event.revision}
                      >
                        <div className="flex flex-wrap justify-between gap-1">
                          <strong className="wrap-anywhere">
                            {event.actor}
                          </strong>
                          <span className="text-xs text-muted-foreground">
                            {new Date(event.at_ms).toLocaleString()}
                          </span>
                        </div>
                        <Policy policy={event.policy} />
                        <p className="text-xs text-muted-foreground">
                          {event.policy.rule
                            ? summary(event.policy.rule)
                            : "Monitoring off"}
                        </p>
                      </div>
                    ))}
                  </TabsContent>
                )}
              </Tabs>
            );
          }}
        </Result>
      </DialogContent>
    </Dialog>
  );
}

function Policy({ policy }: { policy: IcebergPolicy }) {
  return (
    <div className="space-y-1 wrap-anywhere">
      <p>
        New SQL runs ·{" "}
        {policy.admin_sql_only ? "Admins only" : "Repository SQL users"}
      </p>
      <p>Owner · {policy.owner || "Unassigned"}</p>
      <p>
        Classification · {classifications[policy.classification] ?? "Unset"}
      </p>
      <p>
        Check results ·{" "}
        {policy.share_results ? "SQL users and admins" : "Admins only"}
      </p>
    </div>
  );
}

// Keep the revision the editor actually read, even if Checks refreshes in another tab.
type Draft = {
  revision: string;
  owner: string;
  classification: string;
  restricted: boolean;
  share: boolean;
  enabled: boolean;
  branch: string;
  namespace: string;
  table: string;
  column: string;
  hours: string;
  rows: string;
  nulls: string;
  unique: boolean;
};
function Settings(
  props: Props & {
    view: IcebergControls;
    url: string;
    draft?: Draft;
    mutation: ReturnType<typeof useMutation>;
    change: (draft: Draft) => void;
    refresh: (saved: boolean) => void;
    revalidate: () => void;
  },
) {
  const { view, repo, refs, reference, mutation, url, refresh, id } = props;
  const { policy } = view;
  const rule = policy.rule;
  const branches = refs.refs
    .filter((r) => r.name.startsWith("refs/heads/"))
    .map((r) => r.name);
  const form = props.draft ?? {
    revision: view.revision,
    owner: policy.owner,
    classification: policy.classification || "internal",
    restricted: policy.admin_sql_only,
    share: policy.share_results,
    enabled: !!rule,
    branch: rule?.reference ?? (branches.includes(reference) ? reference : ""),
    namespace: rule?.namespace ?? props.namespace,
    table: rule?.table ?? props.table,
    column: rule?.column ?? "",
    hours: String(rule?.hours ?? 24),
    rows: String(rule?.min_rows ?? 1),
    nulls: String(rule?.max_null_percent ?? 0),
    unique: rule?.unique ?? false,
  };
  function edit(changes: Partial<Draft>) {
    if (mutation.error) mutation.reset();
    props.change({ ...form, ...changes });
  }
  const {
    owner,
    classification,
    share,
    restricted,
    enabled,
    branch,
    namespace,
    table,
    column,
    hours,
    rows,
    nulls,
    unique,
  } = form;
  const resolved = useRequest<IcebergBrowserView>(
    enabled && branches.includes(branch)
      ? endpoint(repo, "tables", { rev: branch, namespace, table })
      : null,
    repo.id,
  );
  const target = resolved.data;
  const detail = target?.table;
  const matched =
    detail?.uuid === id && detail.name === namespace + "." + table;
  const cols = matched ? topLevelColumns(detail.schema).map((c) => c.name) : [];
  const valid =
    rows !== "" &&
    nulls !== "" &&
    Number.isSafeInteger(Number(rows)) &&
    Number(rows) >= 0 &&
    Number(nulls) >= 0 &&
    Number(nulls) <= 100;
  const stale = form.revision !== view.revision;
  const invalid =
    stale ||
    mutation.status === 409 ||
    (enabled && (!target?.commit || !cols.includes(column) || !valid));
  async function save() {
    const next: IcebergPolicy = {
      owner: owner.trim(),
      classification,
      share_results: share,
      admin_sql_only: restricted,
      rule: enabled
        ? {
            namespace,
            table,
            column,
            reference: branch,
            hours: Number(hours),
            min_rows: Number(rows),
            max_null_percent: Number(nulls),
            unique,
          }
        : null,
    };
    const saved = await mutation.run<boolean>(url, "PUT", {
      revision: form.revision,
      policy: next,
      rev: enabled ? branch : props.commit,
      namespace: enabled ? namespace : props.namespace,
      table: enabled ? table : props.table,
    });
    if (saved) refresh(true);
    else props.revalidate();
  }
  return (
    <form
      className="flex min-h-0 flex-col gap-1.5"
      onSubmit={(event) => {
        event.preventDefault();
        if (!invalid && !mutation.pending) void save();
      }}
    >
      <div className="-mx-1 overflow-y-auto overscroll-contain p-1">
        <FieldSet className="min-w-0 gap-2.5" disabled={mutation.pending}>
          <div className="grid min-w-0 grid-cols-2 gap-3">
            <Field>
              <FieldLabel htmlFor="steward">Table owner</FieldLabel>
              <Input
                id="steward"
                value={owner}
                maxLength={128}
                placeholder="Team or person"
                onChange={(e) => edit({ owner: e.target.value })}
              />
            </Field>
            <Field>
              <FieldLabel htmlFor="classification">Classification</FieldLabel>
              <FieldSelect
                id="classification"
                value={classification}
                onValueChange={(classification) => edit({ classification })}
                options={classifications}
              />
            </Field>
          </div>
          <div className="space-y-2">
            <Label>
              <Checkbox
                checked={share}
                onCheckedChange={(v) => edit({ share: v === true })}
              />
              Share check history with SQL users
            </Label>
            <Label>
              <Checkbox
                checked={restricted}
                onCheckedChange={(v) => edit({ restricted: v === true })}
              />
              Admin-only SQL and row comparisons
            </Label>
            <p className="text-xs text-muted-foreground">
              Applies to new server runs. Git, S3, downloads and saved results
              stay unchanged. Classification is a label.
            </p>
          </div>
          <div className="space-y-1 border-t pt-3">
            <Label>
              <Checkbox
                checked={enabled}
                onCheckedChange={(v) => edit({ enabled: v === true })}
              />
              Schedule server checks
            </Label>
            <p className="text-xs text-muted-foreground">
              Saving a schedule queues a full SQL scan under your account.
            </p>
          </div>
          {enabled && (
            <>
              <div className="grid min-w-0 grid-cols-2 gap-3">
                <Field className="min-w-0">
                  <FieldLabel htmlFor="monitor-branch">Branch</FieldLabel>
                  <FieldSelect
                    id="monitor-branch"
                    value={branches.includes(branch) ? branch : ""}
                    onValueChange={(branch) => edit({ branch })}
                    options={[
                      { value: "", label: "Select branch" },
                      ...branches.map((value) => ({
                        value,
                        label: value.slice(11),
                      })),
                    ]}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="interval">Frequency</FieldLabel>
                  <FieldSelect
                    id="interval"
                    value={hours}
                    onValueChange={(hours) => edit({ hours })}
                    options={intervals}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="row-floor">Minimum rows</FieldLabel>
                  <Input
                    required
                    id="row-floor"
                    type="number"
                    min={0}
                    max={Number.MAX_SAFE_INTEGER}
                    value={rows}
                    onChange={(e) => edit({ rows: e.target.value })}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="null-cap">Max nulls (%)</FieldLabel>
                  <Input
                    required
                    id="null-cap"
                    type="number"
                    min={0}
                    max={100}
                    step="any"
                    value={nulls}
                    onChange={(e) => edit({ nulls: e.target.value })}
                  />
                </Field>
                <Field className="col-span-2 min-w-0">
                  <FieldLabel htmlFor="monitor-column">Column</FieldLabel>
                  <FieldSelect
                    id="monitor-column"
                    value={cols.includes(column) ? column : ""}
                    disabled={!cols.length}
                    onValueChange={(column) => edit({ column })}
                    options={[
                      {
                        value: "",
                        label: resolved.loading
                          ? "Checking branch…"
                          : "Select column",
                      },
                      ...cols.map((value) => ({ value, label: value })),
                    ]}
                  />
                </Field>
              </div>
              <Label>
                <Checkbox
                  checked={unique}
                  onCheckedChange={(v) => edit({ unique: v === true })}
                />
                Require unique non-null values
              </Label>
              {(namespace !== props.namespace || table !== props.table) && (
                <div className="space-y-1 text-xs wrap-anywhere">
                  <p>
                    Scheduled table · {namespace}.{table}
                  </p>
                  <Button
                    type="button"
                    size="sm"
                    variant="outline"
                    onClick={() =>
                      edit({ namespace: props.namespace, table: props.table })
                    }
                  >
                    Use open table name
                  </Button>
                </div>
              )}
              {!branches.includes(branch) ? (
                <p className="text-xs text-muted-foreground">
                  {branch ? "The scheduled branch is unavailable. " : ""}Choose
                  a branch to load its columns.
                </p>
              ) : resolved.loading ? (
                <p role="status">Checking branch…</p>
              ) : !matched || !target?.commit || !cols.includes(column) ? (
                <div className="flex items-center justify-between gap-2 text-xs wrap-anywhere">
                  {!matched || !target?.commit ? (
                    <span role="alert">
                      {resolved.error ??
                        "This branch does not contain the same table."}
                    </span>
                  ) : column && !cols.includes(column) ? (
                    <span role="alert">
                      Column “{column}” is missing on this branch. Choose
                      another column.
                    </span>
                  ) : (
                    <span className="text-muted-foreground">
                      Branch head · <code>{target.commit.slice(0, 8)}</code>
                    </span>
                  )}
                  <Button
                    type="button"
                    variant="ghost"
                    size="sm"
                    onClick={resolved.retry}
                  >
                    <RefreshCwIcon />
                    Refresh branch
                  </Button>
                </div>
              ) : null}
              {target?.commit &&
                matched &&
                cols.includes(column) &&
                !mutation.pending && (
                  <RuleTest
                    key={JSON.stringify([
                      branch,
                      namespace,
                      table,
                      target.commit,
                      column,
                      unique,
                    ])}
                    id={id}
                    refresh={resolved.retry}
                    source={{
                      repo,
                      csrf: props.csrf,
                      namespace,
                      table,
                      commit: target.commit,
                      current: detail.current_snapshot,
                    }}
                    column={column}
                    unique={unique}
                    minRows={Number(rows)}
                    maxNullPercent={Number(nulls)}
                    valid={valid}
                  />
                )}
            </>
          )}
          {stale && (
            <div className="space-y-2 rounded-lg border bg-muted/40 p-3">
              <p role="alert" className="flex items-start gap-2">
                <CircleAlertIcon className="mt-0.5 size-4 shrink-0 text-warning" />
                Settings changed while you were editing. Your draft is
                preserved.
              </p>
              <Disclosure
                summary="Review saved settings"
                summaryClassName="font-medium"
              >
                <div className="space-y-1 border-t pt-2 text-xs">
                  <Policy policy={policy} />
                  {rule ? summary(rule) : "Monitoring off"}
                </div>
              </Disclosure>
            </div>
          )}
          {!stale && mutation.error && (
            <p role="alert" className="text-destructive">
              {mutation.error}
            </p>
          )}
        </FieldSet>
      </div>
      <div className="flex shrink-0 flex-wrap justify-end gap-2 border-t pt-3">
        {(props.draft || stale) && (
          <Button
            type="button"
            variant="outline"
            disabled={mutation.pending}
            onClick={() => refresh(false)}
          >
            {stale ? "Discard draft and reload" : "Discard draft"}
          </Button>
        )}
        <Button
          type="submit"
          disabled={invalid || mutation.pending}
          className="max-sm:grow"
        >
          {mutation.pending ? "Saving…" : "Save settings"}
        </Button>
      </div>
    </form>
  );
}
