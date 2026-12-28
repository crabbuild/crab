import { useState } from "react";
import {
  CalendarClockIcon,
  CircleAlertIcon,
  RefreshCwIcon,
  ShieldCheckIcon,
} from "lucide-react";
import { useMutation } from "@/components/discussion/mutations";
import { Result } from "@/components/request/result";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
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
  IcebergControls,
  IcebergPolicy,
  IcebergRule,
} from "@/lib/contracts";
import type { TableSource } from "./table-rows";

type Props = TableSource & {
  id: string;
  initialAlerts: number;
  cols: string[];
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
  const [visited, setVisited] = useState(false);
  const [open, setOpen] = useState(false);
  const [tab, setTab] = useState("checks");
  const url = endpoint(repo, "tables/controls", { id });
  const state = useRequest<IcebergControls>(
    visited ? url : null,
    repo.id,
    undefined,
    {
      interval: (view) =>
        open &&
        tab === "checks" &&
        view.next_ms != null &&
        (view.running_until_ms != null || view.next_ms <= Date.now())
          ? 15_000
          : null,
    },
  );
  const latest = state.data?.history?.[0];
  const alerts = !state.data
    ? props.initialAlerts
    : latest && latest.revision === state.data?.revision
      ? latest.alerts.length
      : 0;
  return (
    <Dialog
      open={open}
      onOpenChange={(visible) => {
        setOpen(visible);
        if (visible) {
          setTab("checks");
          if (visited) state.retry();
          else setVisited(true);
        }
      }}
    >
      <DialogTrigger asChild>
        <Button
          size="sm"
          variant="outline"
          title="Quality & access"
          className="max-sm:size-9 max-sm:p-0"
        >
          {alerts ? (
            <CircleAlertIcon className="text-warning" />
          ) : (
            <ShieldCheckIcon className="text-info" />
          )}
          <span className="max-sm:sr-only">Quality & access</span>
          {alerts > 0 && (
            <Badge variant="warning" className="max-sm:sr-only">
              {alerts} {alerts === 1 ? "alert" : "alerts"}
            </Badge>
          )}
        </Button>
      </DialogTrigger>
      <DialogContent className="max-h-[94dvh] grid-cols-1 gap-3 overflow-y-auto sm:max-w-xl">
        <DialogHeader>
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
            return (
              <Tabs
                value={tab}
                onValueChange={setTab}
                className="min-w-0 gap-4 text-sm"
              >
                <TabsList className="w-full" aria-label="Table policies">
                  <TabsTrigger value="checks">Checks</TabsTrigger>
                  <TabsTrigger value="policy">
                    {admin ? "Settings" : "Access"}
                  </TabsTrigger>
                  {admin && <TabsTrigger value="audit">Audit</TabsTrigger>}
                </TabsList>
                <TabsContent value="checks" className="space-y-4">
                  <section className="space-y-2 rounded-lg border bg-muted/40 p-4">
                    <div className="flex items-center gap-2">
                      <CalendarClockIcon className="size-4 text-info" />
                      <strong className="mr-auto font-medium">
                        {rule
                          ? view.running_until_ms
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
                    ) : admin ? (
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
                        {policy.share_results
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
                      {view.history.map((check) => (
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
                              <Badge variant="secondary">Previous policy</Badge>
                            )}
                            <span className="text-xs text-muted-foreground">
                              {new Date(check.checked_ms).toLocaleString()}
                            </span>
                            {check.commit && (
                              <code
                                className="ml-auto text-xs"
                                title={check.commit}
                              >
                                {check.commit.slice(0, 8)}
                              </code>
                            )}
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
                      ))}
                    </div>
                  )}
                </TabsContent>
                <TabsContent value="policy">
                  {admin ? (
                    <Settings
                      {...props}
                      url={url}
                      view={view}
                      refresh={() => {
                        state.retry();
                        setTab("checks");
                      }}
                    />
                  ) : (
                    <Policy policy={policy} />
                  )}
                </TabsContent>
                {admin && (
                  <TabsContent value="audit" className="space-y-3">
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

function Settings({
  view,
  repo,
  csrf,
  cols,
  refs,
  reference,
  commit,
  namespace,
  table,
  url,
  refresh,
}: Props & { view: IcebergControls; url: string; refresh: () => void }) {
  const { policy } = view;
  const rule = policy.rule;
  const mutation = useMutation(csrf, repo);
  const branches = refs.refs
    .filter((r) => r.name.startsWith("refs/heads/"))
    .map((r) => r.name);
  const [owner, setOwner] = useState(policy.owner);
  const [classification, setClassification] = useState(
    policy.classification || "internal",
  );
  const [restricted, setRestricted] = useState(policy.admin_sql_only);
  const [share, setShare] = useState(policy.share_results);
  const [enabled, setEnabled] = useState(!!rule);
  const [branch, setBranch] = useState(
    rule?.reference ??
      (branches.includes(reference) ? reference : (branches[0] ?? "")),
  );
  const [column, setColumn] = useState(rule?.column ?? cols[0] ?? "");
  const [hours, setHours] = useState(String(rule?.hours ?? 24));
  const [rows, setRows] = useState(String(rule?.min_rows ?? 1));
  const [nulls, setNulls] = useState(String(rule?.max_null_percent ?? 0));
  const [unique, setUnique] = useState(rule?.unique ?? false);
  const invalid =
    enabled && (!branches.includes(branch) || !cols.includes(column));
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
      revision: view.revision,
      policy: next,
      rev: enabled ? branch : commit,
      namespace,
      table,
    });
    if (saved) refresh();
  }
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (!invalid && !mutation.pending) void save();
      }}
    >
      <FieldSet className="min-w-0 gap-3" disabled={mutation.pending}>
        <div className="grid min-w-0 grid-cols-2 gap-3">
          <Field>
            <FieldLabel htmlFor="steward">Table owner</FieldLabel>
            <Input
              id="steward"
              value={owner}
              maxLength={128}
              placeholder="Team or person"
              onChange={(event) => setOwner(event.target.value)}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="classification">Classification</FieldLabel>
            <FieldSelect
              id="classification"
              value={classification}
              onValueChange={setClassification}
              options={classifications}
            />
          </Field>
        </div>
        <div className="space-y-2">
          <Label>
            <Checkbox
              checked={share}
              onCheckedChange={(v) => setShare(v === true)}
            />
            Share check history with SQL users
          </Label>
          <Label>
            <Checkbox
              checked={restricted}
              onCheckedChange={(v) => setRestricted(v === true)}
            />
            Admin-only SQL and row comparisons
          </Label>
          <p className="text-xs text-muted-foreground">
            Applies to new server runs. Git, S3, downloads and saved results
            stay unchanged. Classification is a label.
          </p>
        </div>
        <div className="space-y-2 border-t pt-4">
          <Label>
            <Checkbox
              checked={enabled}
              onCheckedChange={(v) => setEnabled(v === true)}
            />
            Schedule server checks
          </Label>
          <p className="text-xs text-muted-foreground">
            Saving an active schedule starts a full SQL scan under your account.
            See alerts in Checks.
          </p>
        </div>
        {enabled && (
          <>
            <div className="grid min-w-0 grid-cols-2 gap-3">
              <Field className="min-w-0">
                <FieldLabel htmlFor="monitor-branch">Branch</FieldLabel>
                <FieldSelect
                  id="monitor-branch"
                  value={branch}
                  onValueChange={setBranch}
                  options={branches.map((value) => ({
                    value,
                    label: value.slice(11),
                  }))}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="interval">Frequency</FieldLabel>
                <FieldSelect
                  id="interval"
                  value={hours}
                  onValueChange={setHours}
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
                  onChange={(e) => setRows(e.target.value)}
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
                  onChange={(e) => setNulls(e.target.value)}
                />
              </Field>
              <Field className="col-span-2 min-w-0">
                <FieldLabel htmlFor="monitor-column">Column</FieldLabel>
                <FieldSelect
                  id="monitor-column"
                  value={column}
                  onValueChange={setColumn}
                  options={cols.map((value) => ({ value, label: value }))}
                />
              </Field>
            </div>
            <Label>
              <Checkbox
                checked={unique}
                onCheckedChange={(v) => setUnique(v === true)}
              />
              Require unique non-null values
            </Label>
            {invalid && (
              <p role="alert">
                Choose an available branch and column, or disable checks.
              </p>
            )}
          </>
        )}
        {mutation.error && (
          <p role="alert" className="text-destructive">
            {mutation.error}
          </p>
        )}
        <Button
          type="submit"
          disabled={invalid || mutation.pending}
          className="ml-auto max-sm:w-full"
        >
          {mutation.pending ? "Saving…" : "Save settings"}
        </Button>
      </FieldSet>
    </form>
  );
}
