import { ReportIssue } from "@/features/issues/source";
import { Artifacts, useArtifactDownload, type Artifact } from "./artifacts";
import { Caches } from "./caches";
import { Skipped } from "./skipped";
import { Database } from "lucide-react";
import { Badge } from "@/components/ui/badge";
import {
  Empty,
  EmptyMedia,
  EmptyHeader,
  EmptyTitle,
  EmptyDescription,
} from "@/components/ui/empty";
import {
  RepositoryWorkspace,
  WorkspaceItem,
} from "@/components/navigation/workspace";
import { AttemptMenu, RunMenu, useCopy } from "./run-menu";
import { FieldSelect } from "@/components/ui/field-select";
import { Field, FieldLabel, FieldSet } from "@/components/ui/field";
import { Disclosure } from "@/components/ui/collapsible";
import { RelativeTime } from "@/components/discussion/time";
import type { ActorSummary } from "@/lib/contracts";
import { UserAvatar } from "@/components/ui/user-avatar";
import { ProfilePhoto } from "../profile/photo";
import { encodePath } from "@/lib/api";
import { Avatar, AvatarFallback } from "@/components/ui/avatar";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import {
  duration,
  JobGraph,
  StatusIcon,
  type Job,
  type Timings,
} from "./graph";
import { parseWorkflowYaml, workflowDefinitionToJobs } from "./workflow-yaml";
import { RunFilters, useFilters } from "./filters";
import { InputFields, enteredInputs, type DispatchForm } from "./inputs";
import { Logs } from "./logs";
import {
  confirmedRun,
  dispatchJournal,
  fitsDispatchLimit,
  retainedRerun,
  recoveredRun,
  type Submission,
} from "./dispatch";
import { useContext, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowLeft,
  ArrowRight,
  ChevronDown,
  GitPullRequest,
  GitMerge,
  MousePointer2,
  LayoutDashboard,
  RotateCw,
  RotateCcw,
  Ban,
  History as HistoryIcon,
  CalendarDays,
  Expand,
  Shrink,
  Link2,
  FileArchive,
  RefreshCw,
  List,
  Clock,
  CircleAlert,
  FileCode2,
  Play,
  Package,
  GitBranch,
  GitCommitHorizontal,
  Network,
  Workflow,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import {
  endpoint,
  navigate,
  useLocation,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import { date, formatBytes } from "@/lib/format";
import { RequestIdentity, useRequestLifetime } from "@/lib/request-lifetime";
import { repoHref } from "@/lib/repository-route";

interface Props {
  repo: Repository;
  csrf: string;
}
interface WorkflowFile {
  path: string;
  diagnostic: string | null;
}
interface Discovery {
  dispatch_forms: Record<string, DispatchForm>;
  workflows: WorkflowFile[];
  diagnostic: string | null;
  commit: string | null;
}
interface Source {
  path: string;
  reference: string;
  commit: string;
  queued_ms: number;
}
type Actor = { profile: ActorSummary; rgb?: string | null } | null;
interface CommitInfo {
  job_lines?: number[];
  title: string;
  author: string;
}
interface Summary extends Source {
  revision?: CommitInfo;
  actor?: Actor;
  finished_ms?: number;
  attempt?: number;
  id: string;
  trigger:
    | "push"
    | "merge_group"
    | "pull_request"
    | "workflow_dispatch"
    | "schedule";
  status: string;
  execution_enabled: boolean;
}
interface History {
  runs: Summary[];
  next: string | null;
}
interface Detail {
  revision?: CommitInfo;
  actor?: Actor;
  timings?: Timings;
  source?: "retained" | "expired";
  run: Source & {
    key: { run: string; attempt: number };
    source_expires_ms: number;
    schedule?: string;
    push: { previous: string | null } | null;
    pull?: {
      number: number;
      activity?: string | { merge_group: { publication: { prefix: string } } };
      base_oid: string;
      head_ref: string;
      head_oid: string;
    };
  };
  status: string;
  jobs?: Job[];
  artifacts?: Artifact[];
  executor_jobs?: string[];
  waiting_for?: string | null;
  waiting_jobs?: Record<string, string>;
  superseded_by?: string | null;
  reused_jobs?: Record<string, number>;
  finished_ms?: number;
  execution_enabled: boolean;
}
interface Preview {
  times?: string[];
  commit: string;
  matched: boolean;
  plan_digest: string | null;
  jobs: Job[];
}
function active(status: string) {
  return ["queued", "executing", "pending", "cancelling"].includes(status);
}

function Status({ status }: { status: string }) {
  return (
    <span className="inline-flex items-center gap-1.5 text-xs font-medium capitalize">
      <StatusIcon state={status} />
      {status === "executing" ? "In progress" : status.replaceAll("_", " ")}
    </span>
  );
}

function Author({ author, actor }: { author?: string; actor?: Actor }) {
  if (actor) {
    const { profile, rgb } = actor;
    return (
      <span
        className="inline-flex min-w-0 max-w-full items-center gap-1.5"
        title={profile.name + " · Run account"}
      >
        {rgb ? (
          <span className="size-6 shrink-0">
            <ProfilePhoto name={profile.name} rgb={rgb} />
          </span>
        ) : (
          <UserAvatar name={profile.handle} avatar={profile.avatar} size={24} />
        )}
        <bdi className="max-w-36 truncate font-medium text-foreground">
          @{profile.handle}
        </bdi>
      </span>
    );
  }
  if (!author) return null;
  const initials = author
    .split(/\s+/)
    .slice(0, 2)
    .map((part) => Array.from(part)[0])
    .join("")
    .toUpperCase();
  return (
    <span
      title={author}
      className="inline-flex min-w-0 max-w-full items-center gap-1.5"
    >
      <Avatar aria-hidden size="sm" className="size-5">
        <AvatarFallback className="bg-info/10 text-[10px] font-semibold text-info">
          {initials}
        </AvatarFallback>
      </Avatar>
      <bdi className="max-w-40 truncate font-medium">{author}</bdi>
    </span>
  );
}

function Elapsed({ start, end }: { start: number; end?: number }) {
  if (!end || end < start) return null;
  const elapsed = duration({ started_ms: start, finished_ms: end });
  return (
    <span
      className="inline-flex items-center gap-1 text-xs tabular-nums text-muted-foreground"
      title="Time from queue to completion"
    >
      <Clock size={13} aria-hidden /> {elapsed}
    </span>
  );
}

function Revision({
  source,
  author,
  actor,
  compact,
}: {
  compact?: boolean;
  source: Source;
  author?: string;
  actor?: Actor;
}) {
  return (
    <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
      <Author author={author} actor={actor} />
      {actor && author && (
        <span
          className="max-w-full overflow-hidden text-ellipsis whitespace-nowrap"
          title={"Git author: " + author}
        >
          Commit by <bdi>{author}</bdi>
        </span>
      )}
      <span className="inline-flex min-w-0 max-w-full items-center gap-1 rounded-full bg-info/10 px-2 py-0.5 font-mono text-info">
        <GitBranch size={14} aria-hidden="true" />
        <span className="truncate">
          {source.reference.replace(/^refs\/heads\//, "")}
        </span>
      </span>
      <span
        className="inline-flex items-center gap-1 font-mono"
        title={source.commit}
      >
        <GitCommitHorizontal size={14} aria-hidden="true" />
        {source.commit.slice(0, 8)}
      </span>
      {!compact && <RelativeTime value={source.queued_ms} />}
    </div>
  );
}

function headers(repo: Repository, csrf: string) {
  return {
    "X-CSRF-Token": csrf,
    "X-Crab-Repository-Id": repo.id,
    "Content-Type": "application/json",
  };
}

function WorkflowForm({
  repo,
  csrf,
  path,
  commit: defaultCommit,
  form: defaultForm,
  submission,
  change,
  onPreview,
}: Props & {
  path: string;
  commit: string;
  form?: DispatchForm;
  submission?: Submission;
  change: ReturnType<typeof dispatchJournal>["change"];
  onPreview?: (plan: Preview, event: string) => void;
}) {
  const [ref, setRef] = useState(submission?.body.ref ?? "");
  const refs = useRequest<Refs>(
    !submission && defaultForm ? endpoint(repo, "refs") : null,
    repo.id,
  );
  const selected = useRequest<Discovery>(
    ref && !submission ? endpoint(repo, "actions/workflows", { ref }) : null,
    repo.id,
  );
  const form = ref ? selected.data?.dispatch_forms[path] : defaultForm;
  const specs = form && "inputs" in form ? form.inputs : undefined;
  const commit =
    submission?.body.expected_commit ??
    (ref ? selected.data?.commit : defaultCommit);
  const [edits, setEdits] = useState(new Map<string, string>());
  const [event, setEvent] = useState(
    submission || (defaultForm && "inputs" in defaultForm)
      ? "workflow_dispatch"
      : "push",
  );
  const [branch, setBranch] = useState("");
  const [tag, setTag] = useState("");
  const [activity, setActivity] = useState("opened");
  const [paths, setPaths] = useState("");
  const manual = event === "workflow_dispatch";
  const [pending, setPending] = useState<"plan" | "dispatch">();
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => setPending(undefined),
  });
  function resetPreview() {
    setPreview(undefined);
    setError(undefined);
  }
  function clear(request: Submission) {
    try {
      change(request, "remove");
      setError(undefined);
      return true;
    } catch {
      setError(
        "Could not clear the saved request. Reload this tab and check run history.",
      );
      return false;
    }
  }
  async function submit(action: "plan" | "dispatch") {
    let body;
    let request: Submission | undefined;
    if (submission) {
      if (action !== "dispatch") return;
      request = submission;
      body = submission.body;
    } else if (manual) {
      if (!specs || !commit || (ref && (selected.loading || selected.error)))
        return;
      const values = enteredInputs(specs, edits);
      if ("error" in values) {
        setError(values.error);
        return;
      }
      if (action === "plan") {
        body = { event, inputs: values.inputs };
      } else {
        if (!crypto.randomUUID) {
          setError("Use HTTPS or localhost to submit a workflow.");
          return;
        }
        body = {
          submission_id: crypto.randomUUID(),
          expected_commit: commit,
          ...(ref ? { ref } : {}),
          inputs: values.inputs,
        };
        if (!fitsDispatchLimit(body)) {
          setError(
            "Reduce the inputs. The complete request must fit in 16 KiB.",
          );
          return;
        }
        request = { path, body };
      }
    } else if (event === "tag") {
      if (action !== "plan") return;
      if (!tag.trim()) {
        setError("Enter a tag name.");
        return;
      }
      body = { event, tag };
    } else if (event === "schedule") {
      if (action !== "plan") return;
      body = { event };
    } else {
      if (action !== "plan") return;
      if (!branch.trim()) {
        setError("Enter a branch name.");
        return;
      }
      // Spaces can be part of a Git filename. Ignore only blank lines.
      const names =
        event === "merge_group" ? [] : paths.split("\n").filter(Boolean);
      if (names.length > 300) {
        setError("A preview accepts up to 300 changed paths.");
        return;
      }
      const changed_paths = names.length ? names : undefined;
      body =
        event === "push"
          ? { event, branch, changed_paths }
          : event === "merge_group"
            ? { event, base: branch }
            : { event, base: branch, activity, changed_paths };
    }
    const lifetime = capture();
    if (request) {
      try {
        change(request, submission ? "retry" : "save");
      } catch {
        setError(
          "No request sent. Check browser storage and reload before trying again.",
        );
        return;
      }
    }
    setPending(action);
    setPreview(undefined);
    setError(undefined);
    try {
      const file = encodeURIComponent(path.slice(".github/workflows/".length));
      const response = await lifetime.fetch(
        endpoint(repo, `actions/workflows/${file}/${action}`, {
          ref: action === "plan" && manual && ref ? ref : undefined,
        }),
        {
          method: "POST",
          headers: headers(repo, csrf),
          body: JSON.stringify(body),
        },
      );
      if (response.status === 422) {
        const issue: {
          path: string;
          line?: number;
          reason: string;
          remediation: string;
        } = await lifetime.read(() => response.json());
        if (request && !submission && !clear(request)) return;
        setError(
          `${issue.path}${issue.line ? " line " + issue.line : ""} — ${issue.reason}. ${issue.remediation}`,
        );
        return;
      }
      if (!response.ok) {
        if (!request) throw new Error();
        // A rejection on retry does not resolve the original lost response.
        if (!submission && response.status === 409 && !clear(request)) return;
        setError(
          response.status === 409
            ? submission
              ? "The workflow or branch changed. Check run history before forgetting this request."
              : "The workflow or branch changed. Refresh before dispatching."
            : response.status === 429
              ? "The server is busy or the workflow queue is full. Try again later."
              : `Could not confirm submission (HTTP ${response.status}). Check run history before retrying.`,
        );
        return;
      }
      if (action === "plan") {
        const plan: Preview = await lifetime.read(() => response.json());
        if (plan.commit !== (manual ? commit : defaultCommit)) {
          setError("The branch moved. Refresh to preview its latest commit.");
          return;
        }
        setPreview(plan);
        onPreview?.(plan, event);
        return;
      }
      if (!request || response.status !== 202) throw new Error();
      const result: unknown = await lifetime.read(() => response.json());
      const run = confirmedRun(result, repo.id, request);
      if (!run) throw new Error();
      if (clear(request)) navigate(repoHref(repo, { view: "actions", run }));
    } catch {
      if (lifetime.current())
        setError(
          action === "plan"
            ? "Could not preview this workflow. No run was submitted."
            : "Submission unconfirmed. Retry this request to recover the same run.",
        );
    } finally {
      if (lifetime.current()) setPending(undefined);
    }
  }
  return (
    <div className="grid min-w-0 gap-4 p-4">
      <FieldSet
        className="min-w-0 gap-3.5 text-sm"
        disabled={!!submission || !!pending}
        onChange={resetPreview}
      >
        <Field className="gap-1.5">
          <FieldLabel htmlFor="workflow-event">Workflow event</FieldLabel>
          <FieldSelect
            id="workflow-event"
            className="w-full"
            value={event}
            onValueChange={(v) => {
              if (v) {
                resetPreview();
                setEvent(v);
              }
            }}
            options={{
              ...(submission || (defaultForm && "inputs" in defaultForm)
                ? { workflow_dispatch: "Manual dispatch" }
                : {}),
              push: "Push preview",
              tag: "Tag push preview",
              pull_request: "Pull request preview",
              merge_group: "Merge queue preview",
              schedule: "Schedule preview",
            }}
          />
        </Field>
        {manual && !submission && (
          <Field className="gap-1.5">
            <FieldLabel htmlFor="workflow-branch">Use workflow from</FieldLabel>
            <FieldSelect
              label="Use workflow from branch"
              id="workflow-branch"
              className="w-full"
              value={ref || "default"}
              onValueChange={(v) => {
                if (!v) return;
                resetPreview();
                setRef(v === "default" ? "" : v);
                setEdits(new Map());
              }}
              options={[
                {
                  value: "default",
                  label: (
                    <span className="flex items-center gap-1.5">
                      <GitBranch aria-hidden />
                      {refs.data?.head?.name.replace(/^refs\/heads\//, "") ??
                        "Default branch"}{" "}
                      (default)
                    </span>
                  ),
                },
                ...(refs.data?.refs ?? [])
                  .filter(
                    (r) =>
                      r.name.startsWith("refs/heads/") &&
                      r.name !== refs.data?.head?.name,
                  )
                  .map((r) => ({
                    value: r.name,
                    label: (
                      <span className="flex min-w-0 items-center gap-1.5">
                        <GitBranch aria-hidden />
                        <span className="truncate">{r.name.slice(11)}</span>
                      </span>
                    ),
                  })),
              ]}
            />
            {refs.error && (
              <span className="text-xs text-destructive">
                Branch list unavailable. Refresh to retry.
              </span>
            )}
          </Field>
        )}
        <p className="text-xs leading-5 text-muted-foreground">
          {submission
            ? "Submitted " + (submission.body.ref ?? "on the default branch")
            : manual
              ? "Workflow revision"
              : "Default branch revision"}{" "}
          <code>{(manual ? commit : defaultCommit)?.slice(0, 8)}</code>.{" "}
          {manual
            ? "Execution requires an approved runner. Keep secrets out of inputs."
            : "Preview only. This event cannot start a run here."}
        </p>
        {submission ? (
          <label className="grid gap-1">
            Workflow inputs (JSON)
            <Textarea
              className="font-mono"
              readOnly
              value={JSON.stringify(submission.body.inputs)}
            />
          </label>
        ) : manual ? (
          selected.loading && ref ? (
            <p role="status">Loading workflow…</p>
          ) : specs && commit && !(ref && selected.error) ? (
            <InputFields
              specs={specs}
              edits={edits}
              change={(next) => {
                resetPreview();
                setEdits(next);
              }}
            />
          ) : (
            <p role="alert">
              Cannot load a dispatchable workflow on this branch. Choose another
              branch.
            </p>
          )
        ) : event === "tag" ? (
          <label className="grid gap-1">
            Pushed tag
            <Input
              value={tag}
              placeholder="v1.0.0"
              spellCheck={false}
              onChange={(e) => {
                resetPreview();
                setTag(e.target.value);
              }}
            />
          </label>
        ) : event === "schedule" ? null : (
          <>
            {form && "invalid" in form && (
              <p role="alert" className="text-destructive">
                Manual dispatch unavailable. {form.invalid}. Check the workflow
                definition.
              </p>
            )}
            <label className="grid gap-1">
              {event === "push" ? "Pushed branch" : "Base branch"}
              <Input
                value={branch}
                placeholder="main"
                spellCheck={false}
                onChange={(e) => setBranch(e.target.value)}
              />
            </label>
            {event === "pull_request" && (
              <Field className="gap-1.5">
                <FieldLabel htmlFor="workflow-activity">
                  Pull request activity
                </FieldLabel>
                <FieldSelect
                  id="workflow-activity"
                  className="w-full"
                  value={activity}
                  options={{
                    opened: "Opened",
                    reopened: "Reopened",
                    synchronize: "New commits",
                  }}
                  onValueChange={(v) => {
                    if (v) {
                      resetPreview();
                      setActivity(v);
                    }
                  }}
                />
              </Field>
            )}
            {event !== "merge_group" && (
              <label className="grid gap-1">
                Changed paths
                <Textarea
                  value={paths}
                  className="font-mono"
                  spellCheck={false}
                  placeholder="src/main.rs"
                  onChange={(e) => setPaths(e.target.value)}
                />
                <span className="text-xs text-muted-foreground">
                  For path filters, list every changed file, one per line.
                </span>
              </label>
            )}
          </>
        )}
      </FieldSet>
      {submission && !pending && !error && (
        <p role="status" className="text-sm">
          Submission unconfirmed. Retry uses the original commit and inputs.
          Check run history before starting a new run.
        </p>
      )}
      {error && (
        <p role="alert" className="text-sm text-destructive">
          {error}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        {manual && (
          <Button
            disabled={
              !!pending ||
              (!submission &&
                (!specs ||
                  !commit ||
                  !!(ref && (selected.loading || selected.error))))
            }
            onClick={() => submit("dispatch")}
          >
            {pending === "dispatch"
              ? "Submitting…"
              : submission
                ? "Retry submission"
                : "Run workflow"}
          </Button>
        )}
        {submission ? (
          <Button
            variant="outline"
            disabled={!!pending}
            onClick={() => {
              if (
                window.confirm(
                  "Forget this request? This does not cancel a run. Submitting again may start a duplicate.",
                )
              )
                clear(submission);
            }}
          >
            Forget submission
          </Button>
        ) : (
          <Button
            variant="outline"
            disabled={
              !!pending ||
              (manual &&
                (!specs ||
                  !commit ||
                  !!(ref && (selected.loading || selected.error))))
            }
            onClick={() => submit("plan")}
          >
            {pending === "plan" ? "Planning…" : "Preview jobs"}
          </Button>
        )}
      </div>
      {preview && (
        <section
          aria-label="Job preview"
          className="grid min-w-0 gap-2 border-t pt-3 text-xs"
        >
          <p role="status">
            {preview.matched
              ? "Preview only. No run was submitted."
              : "This event does not match the workflow. Check the trigger and filters."}
          </p>
          {preview.times && preview.times.length > 0 && (
            <div className="grid gap-1">
              Schedule (UTC)
              {preview.times.map((line, index) => (
                <code className="wrap-anywhere" key={index}>
                  {line}
                </code>
              ))}
            </div>
          )}
          {preview.matched && (
            <ul className="grid gap-2">
              {preview.jobs.map((job) => (
                <li key={job.id} className="grid gap-0.5 wrap-anywhere">
                  <strong>{job.id}</strong>
                  <span className="text-muted-foreground">{job.runner}</span>
                  {job.needs.length > 0 && (
                    <span>Needs {job.needs.join(", ")}</span>
                  )}
                </li>
              ))}
            </ul>
          )}
          {preview.plan_digest && (
            <Disclosure summary="Plan digest">
              <code className="mt-1 block break-all select-all">
                {preview.plan_digest}
              </code>
            </Disclosure>
          )}
        </section>
      )}
    </div>
  );
}

function MissingSubmission({
  repo,
  id,
  forget,
}: {
  repo: Repository;
  id: string;
  forget: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => setBusy(false),
  });
  async function check() {
    const lifetime = capture();
    setBusy(true);
    setError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(repo, `actions/submissions/${id}`),
        { cache: "no-store" },
      );
      if (response.status === 404) {
        setError(
          "No receipt yet. The run may still be starting. Check again before submitting another run.",
        );
        return;
      }
      if (!response.ok) throw new Error();
      const run = recoveredRun(
        await lifetime.read(() => response.json()),
        repo.id,
        id,
      );
      if (!run) throw new Error();
      forget();
      navigate(repoHref(repo, { view: "actions", run }));
    } catch {
      if (lifetime.current())
        setError(
          "Could not verify this submission. Check your access and try again.",
        );
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }
  return (
    <div className="grid min-w-0 gap-2 rounded-lg border p-3 text-sm">
      <p>
        A workflow submission is unconfirmed. Check its status before starting a
        new run.
      </p>
      <code className="break-all text-xs text-muted-foreground">{id}</code>
      {error && (
        <p role="alert" className="text-destructive">
          {error}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <Button size="sm" disabled={busy} onClick={check}>
          {busy ? "Checking…" : "Check submission"}
        </Button>
        <Button
          size="sm"
          variant="outline"
          disabled={busy}
          onClick={() => {
            if (
              !window.confirm(
                "Forget this submission ID? A run may still start. This cannot cancel it.",
              )
            )
              return;
            try {
              forget();
            } catch {
              setError("Could not remove this ID. Check browser storage.");
            }
          }}
        >
          Forget ID
        </Button>
      </div>
    </div>
  );
}

function Overview({ repo, csrf, before }: Props & { before?: string }) {
  const files = useRequest<Discovery>(
    endpoint(repo, "actions/workflows"),
    repo.id,
  );
  const filters = useFilters(repo);
  const [find, setFind] = useState("");
  const history = useRequest<History>(
    filters.storage
      ? null
      : endpoint(repo, "actions/runs", { before, ...filters.values }),
    repo.id,
    undefined,
    {
      interval: (data) =>
        data.runs.some((r) => active(r.status)) ? 10000 : null,
    },
  );
  const account = useContext(RequestIdentity);
  const journal = dispatchJournal(account, repo.id);
  function readReceipts() {
    try {
      return journal.receipts();
    } catch {
      return null;
    }
  }
  const [receipts, setReceipts] = useState(readReceipts);
  useEffect(() => {
    function refresh(event: StorageEvent) {
      if (!event.key || event.key.startsWith("crab.actions.receipt."))
        setReceipts(readReceipts());
    }
    window.addEventListener("storage", refresh);
    return () => window.removeEventListener("storage", refresh);
  }, [account, repo.id]);
  const [records, setRecords] = useState(() => {
    try {
      return journal.read();
    } catch {
      return null;
    }
  });
  const change: typeof journal.change = (request, operation) => {
    const next = journal.change(request, operation);
    if (operation === "remove") setReceipts(readReceipts());
    setRecords(next);
    return next;
  };
  const writer = repo.access === "write" && !repo.archived;
  const saved = new Map(
    (writer && records ? records : []).map((entry) => [entry.path, entry]),
  );
  const discovery = files.loading || files.error ? undefined : files.data;
  const workflows = new Map(
    (discovery?.diagnostic ? [] : discovery?.workflows)?.map((w) => [
      w.path,
      w.diagnostic,
    ]),
  );
  // Recovery uses the captured revision even if discovery fails or the file disappears.
  for (const path of saved.keys()) workflows.set(path, null);
  const selectedPath = filters.values.workflow;
  const visiblePaths = [...workflows.keys()].filter(
    (path) =>
      path
        .split("/")
        .at(-1)
        ?.toLowerCase()
        .includes(find.trim().toLowerCase()) || saved.has(path),
  );
  const selected =
    selectedPath && workflows.has(selectedPath) ? selectedPath : undefined;
  const submission = selected ? saved.get(selected) : undefined;
  const form = selected ? discovery?.dispatch_forms[selected] : undefined;
  const commit = submission?.body.expected_commit ?? discovery?.commit;
  const manual = !!(form && "inputs" in form);
  const [inlinePreview, setInlinePreview] = useState<{
    path: string;
    plan: Preview;
    event: string;
    selectedJob?: string;
  }>();
  const [definitionOpen, setDefinitionOpen] = useState(true);
  const [definitionState, setDefinitionState] = useState<{
    key: string;
    text: string;
    selectedJob?: string;
  }>();
  const [visualizing, setVisualizing] = useState(false);
  const [visualizeError, setVisualizeError] = useState<string>();
  const captureVisualize = useRequestLifetime({
    scope: repo.id,
    route: true,
    reset: () => setVisualizing(false),
  });
  const definitionKey =
    selected && commit && !workflows.get(selected)
      ? `${repo.id}:${commit}:${selected}`
      : undefined;

  useEffect(() => {
    if (!definitionKey || !selected || !commit) return;
    const controller = new AbortController();
    fetch(
      endpoint(repo, "blob", {
        rev: commit,
        path_hex: encodePath(selected),
      }),
      { signal: controller.signal },
    )
      .then((response) => (response.ok ? response.text() : ""))
      .then((text) => {
        if (!controller.signal.aborted && text.trim()) {
          setDefinitionState({ key: definitionKey, text });
        }
      })
      .catch(() => {
        // Leave fallback plan preview available if blob fetch fails.
      });
    return () => controller.abort();
  }, [definitionKey, repo, commit, selected]);

  const parsedDefinition = useMemo(() => {
    if (!selected || !definitionKey || definitionState?.key !== definitionKey) {
      return null;
    }
    const def = parseWorkflowYaml(definitionState.text, selected);
    if (!def) return null;
    return { def, ...workflowDefinitionToJobs(def, selected) };
  }, [definitionKey, definitionState, selected]);

  async function visualizeSelected() {
    if (parsedDefinition) {
      setInlinePreview(undefined);
      setVisualizeError(undefined);
      setDefinitionOpen((open) => !open);
      return;
    }
    if (!selected || !commit) return;
    const filename = selected.split("/").at(-1);
    if (!filename) return;
    const event = manual ? "workflow_dispatch" : "push";
    const body = manual
      ? { event: "workflow_dispatch", inputs: {} }
      : { event: "push", branch: "main" };
    const lifetime = captureVisualize();
    setVisualizing(true);
    setVisualizeError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(
          repo,
          `actions/workflows/${encodeURIComponent(filename)}/plan`,
        ),
        {
          method: "POST",
          headers: headers(repo, csrf),
          body: JSON.stringify(body),
        },
      );
      if (!lifetime.current()) return;
      if (response.status === 422) {
        const detail = await lifetime.read(() => response.json());
        if (!lifetime.current()) return;
        setVisualizeError(
          [detail?.reason, detail?.remediation].filter(Boolean).join(" ") ||
            "This workflow cannot be previewed with default event settings. Try Preview workflow options.",
        );
        return;
      }
      if (!response.ok) {
        setVisualizeError(
          `Could not load workflow graph (HTTP ${response.status}).`,
        );
        return;
      }
      const plan: Preview = await lifetime.read(() => response.json());
      if (!lifetime.current()) return;
      setInlinePreview({
        path: selected,
        plan,
        event,
        selectedJob: plan.jobs[0]?.id,
      });
    } catch {
      if (lifetime.current()) {
        setVisualizeError("Could not load workflow graph.");
      }
    } finally {
      if (lifetime.current()) setVisualizing(false);
    }
  }
  const activePreview =
    selected && inlinePreview?.path === selected ? inlinePreview : undefined;
  const activeDefinition =
    parsedDefinition && definitionOpen && !activePreview
      ? parsedDefinition
      : undefined;
  const definitionSelectedJob = activeDefinition
    ? (activeDefinition.jobs.find(
        (j) => j.id === definitionState?.selectedJob,
      ) ?? activeDefinition.jobs[0])
    : undefined;
  return (
    <RepositoryWorkspace
      label="Actions navigation"
      current={
        filters.storage === "artifacts"
          ? "Artifacts"
          : filters.storage === "caches"
            ? "Caches"
            : (selectedPath?.split("/").at(-1) ?? "All workflows")
      }
      navigation={
        <>
          <div className="discussion-sidebar-group">
            <WorkspaceItem
              icon={<List size={16} aria-hidden />}
              label="All workflows"
              href={filters.href({ workflow: undefined })}
              active={!selectedPath && !filters.storage}
            />
          </div>
          {!!workflows.size && (
            <div
              role="group"
              aria-label="Workflow files"
              className="discussion-sidebar-group"
            >
              <div className="discussion-sidebar-label col-span-full px-4 pb-1">
                <h2 className="flex items-center justify-between text-xs font-medium text-muted-foreground">
                  Workflows<Badge variant="secondary">{workflows.size}</Badge>
                </h2>
                {(workflows.size > 6 || find) && (
                  <Input
                    className="mt-2"
                    type="search"
                    aria-label="Find a workflow file"
                    placeholder="Find a workflow…"
                    value={find}
                    onChange={(e) => setFind(e.target.value)}
                  />
                )}
                {find && !visiblePaths.length && (
                  <p className="pt-2 text-xs text-muted-foreground">
                    No matching workflow files.
                  </p>
                )}
              </div>
              {visiblePaths.map((path) => {
                const name = path.split("/").at(-1) ?? path;
                return (
                  <WorkspaceItem
                    key={path}
                    label={name}
                    description={saved.has(path) ? "Unconfirmed" : undefined}
                    active={selected === path}
                    icon={<FileCode2 size={16} aria-hidden />}
                    onSelect={() =>
                      navigate(
                        filters.href({
                          workflow: selected === path ? undefined : path,
                        }),
                      )
                    }
                  >
                    <span className="flex min-w-0 flex-wrap gap-1 items-center">
                      <span className="truncate" title={path}>
                        {name}
                      </span>
                      {saved.has(path) && (
                        <span className="text-xs text-info">Unconfirmed</span>
                      )}
                    </span>
                  </WorkspaceItem>
                );
              })}
            </div>
          )}
          <div
            role="group"
            aria-label="Workflow storage"
            className="discussion-sidebar-group"
          >
            {(
              [
                ["artifacts", "Artifacts", Package],
                ["caches", "Caches", Database],
              ] as const
            ).map(([key, title, Icon]) => (
              <WorkspaceItem
                key={key}
                label={title}
                active={filters.storage === key}
                icon={<Icon size={16} aria-hidden />}
                href={repoHref(repo, { view: "actions", storage: key })}
              />
            ))}
          </div>
        </>
      }
    >
      <div className="actions-page grid min-w-0 grid-cols-1 gap-4">
        <h1 className="sr-only">Actions</h1>
        {writer &&
          receipts?.map((id) =>
            records?.some((entry) => entry.body.submission_id === id) ? null : (
              <MissingSubmission
                key={id}
                repo={repo}
                id={id}
                forget={() => {
                  journal.forget(id);
                  setReceipts(readReceipts());
                }}
              />
            ),
          )}
        {writer && (!records || !receipts) && (
          <p role="alert" className="text-sm">
            Could not read saved submissions. Check browser storage and run
            history before dispatching again.
          </p>
        )}
        <Result state={files}>
          {(data) =>
            data.diagnostic ? (
              <p role="alert" className="p-3">
                {data.diagnostic.replaceAll("_", " ")}
              </p>
            ) : !data.workflows.length && !saved.size ? (
              <p className="p-3 text-sm">
                Add a YAML workflow to <code>.github/workflows</code> on the
                default branch.
              </p>
            ) : null
          }
        </Result>
        {filters.storage === "artifacts" ? (
          <Artifacts repo={repo} before={before} />
        ) : filters.storage === "caches" ? (
          <Caches repo={repo} csrf={csrf} before={before} />
        ) : (
          <section className="grid min-w-0 gap-3">
            <div className="flex min-h-8 items-center justify-between gap-2">
              <h2 className="text-2xl max-sm:text-xl font-semibold tracking-tight wrap-anywhere">
                {selectedPath
                  ? "Runs for " + selectedPath.split("/").at(-1)
                  : "Workflow runs"}
              </h2>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => {
                  history.retry();
                  files.retry();
                }}
              >
                <RefreshCw data-icon="inline-start" /> Refresh
              </Button>
            </div>
            {selected &&
              (workflows.get(selected) ? (
                <p role="alert">
                  {workflows.get(selected)?.replaceAll("_", " ")}
                </p>
              ) : writer && commit ? (
                <div className="flex min-w-0 flex-wrap items-center justify-between gap-2 rounded-lg border border-info/25 bg-info/5 px-3 py-2.5 text-sm">
                  <span className="inline-flex min-w-0 items-center gap-2">
                    <Play
                      size={15}
                      className="shrink-0 text-info"
                      aria-hidden
                    />
                    {submission ? (
                      "Check the last submission before running again."
                    ) : manual ? (
                      "This workflow supports manual dispatch."
                    ) : form && "invalid" in form ? (
                      <span role="alert">{form.invalid}</span>
                    ) : (
                      "Preview which jobs run for an event."
                    )}
                  </span>
                  <div className="flex flex-wrap items-center gap-2">
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={visualizing}
                      onClick={visualizeSelected}
                    >
                      <Network data-icon="inline-start" size={14} />
                      {visualizing
                        ? "Loading graph…"
                        : activeDefinition
                          ? "Hide graph"
                          : "Visualize workflow"}
                    </Button>
                    <Popover key={selected} defaultOpen={!!submission}>
                      <PopoverTrigger asChild>
                        <Button
                          size="sm"
                          variant="outline"
                          aria-label={
                            submission
                              ? "Review saved submission"
                              : manual
                                ? "Run workflow options"
                                : "Preview workflow options"
                          }
                        >
                          {submission
                            ? "Review saved submission"
                            : manual
                              ? "Run workflow"
                              : "Preview workflow"}{" "}
                          <ChevronDown size={14} />
                        </Button>
                      </PopoverTrigger>
                      <PopoverContent
                        aria-label="Workflow options"
                        align="end"
                        collisionPadding={12}
                        className="max-h-[min(76vh,var(--radix-popover-content-available-height))] w-[min(23rem,calc(100vw-24px))] overflow-y-auto p-0 shadow-xl"
                      >
                        <WorkflowForm
                          repo={repo}
                          csrf={csrf}
                          path={selected}
                          commit={commit}
                          form={form}
                          submission={submission}
                          change={change}
                          onPreview={(plan, event) => {
                            setVisualizeError(undefined);
                            setInlinePreview({
                              path: selected,
                              plan,
                              event,
                              selectedJob: plan.jobs[0]?.id,
                            });
                          }}
                        />
                      </PopoverContent>
                    </Popover>
                  </div>
                </div>
              ) : (
                <p className="text-sm text-muted-foreground">
                  Dispatch requires write access to an active repository.
                </p>
              ))}
            {selected && visualizeError && (
              <p
                role="alert"
                className="rounded-lg border border-destructive/30 bg-destructive/5 px-3 py-2 text-xs text-destructive"
              >
                {visualizeError}
              </p>
            )}
            {activeDefinition &&
              definitionSelectedJob &&
              selected &&
              commit && (
                <JobGraph
                  jobs={activeDefinition.jobs}
                  selected={definitionSelectedJob}
                  select={(jobId) =>
                    setDefinitionState((prev) =>
                      prev ? { ...prev, selectedJob: jobId } : prev,
                    )
                  }
                  workflowPath={selected}
                  workflowTitle={activeDefinition.def.name}
                  triggers={activeDefinition.def.triggers}
                  jobMeta={activeDefinition.jobMeta}
                  totalSteps={activeDefinition.totalSteps}
                  workflowHref={repoHref(repo, {
                    rev: commit,
                    path: encodePath(selected),
                    kind: "Blob",
                  })}
                  mode="definition"
                />
              )}
            {activePreview && (
              <div className="grid min-w-0 gap-2">
                {parsedDefinition && (
                  <div className="flex items-center justify-between text-xs text-muted-foreground">
                    <span>
                      Showing simulated event plan ({activePreview.event}).
                    </span>
                    <Button
                      type="button"
                      variant="ghost"
                      size="xs"
                      onClick={() => {
                        setInlinePreview(undefined);
                        setDefinitionOpen(true);
                      }}
                    >
                      Show workflow definition
                    </Button>
                  </div>
                )}
                {activePreview.plan.matched &&
                activePreview.plan.jobs.length > 0 ? (
                  <JobGraph
                    jobs={activePreview.plan.jobs}
                    selected={
                      activePreview.plan.jobs.find(
                        (j) => j.id === activePreview.selectedJob,
                      ) ?? activePreview.plan.jobs[0]
                    }
                    select={(jobId) =>
                      setInlinePreview((prev) =>
                        prev ? { ...prev, selectedJob: jobId } : prev,
                      )
                    }
                    workflowPath={activePreview.path}
                    trigger={activePreview.event}
                    mode="preview"
                  />
                ) : (
                  <p
                    role="status"
                    className="rounded-lg border bg-muted/40 px-3 py-2 text-xs text-muted-foreground"
                  >
                    This event ({activePreview.event}) does not match{" "}
                    {activePreview.path.split("/").at(-1)}. Open{" "}
                    <strong>Preview workflow</strong> to pick another event or
                    branch.
                  </p>
                )}
              </div>
            )}
            {!before && !filters.narrowed && (
              <Skipped repo={repo} workflow={selectedPath} />
            )}
            <div className="min-w-0">
              <RunFilters filters={filters} />
              <Result state={history}>
                {(data) => (
                  <>
                    {data.runs.length ? (
                      <ol className="divide-y rounded-b-lg border">
                        {data.runs.map((r) => {
                          const event = {
                            push: ["Push", GitBranch],
                            pull_request: ["Pull request", GitPullRequest],
                            merge_group: ["Merge queue", GitMerge],
                            schedule: ["Schedule", Clock],
                            workflow_dispatch: [
                              "Manual dispatch",
                              MousePointer2,
                            ],
                          } as const;
                          const [trigger, Icon] = event[r.trigger] ?? [
                            r.trigger,
                            Workflow,
                          ];
                          return (
                            <li
                              key={r.id}
                              className="flex min-w-0 items-center gap-1 pr-2 last:rounded-b-lg focus-within:bg-muted hover:bg-muted"
                            >
                              <Link
                                className="action-row-link flex min-w-0 flex-1 flex-wrap items-center justify-between gap-x-4 gap-y-2 px-4 py-3.5"
                                href={filters.run(r.id)}
                              >
                                <div className="flex min-w-0 flex-1 basis-72 items-start gap-3 text-foreground">
                                  <StatusIcon state={r.status} size={19} />
                                  <div className="grid min-w-0 gap-1.5">
                                    <strong
                                      className="action-row-title line-clamp-2 text-sm wrap-anywhere sm:line-clamp-1"
                                      title={r.revision?.title}
                                    >
                                      {r.revision?.title ||
                                        r.path.split("/").at(-1)}
                                    </strong>
                                    <div className="flex min-w-0 flex-wrap items-center gap-x-2 gap-y-1 text-xs text-muted-foreground">
                                      {r.revision?.title && (
                                        <>
                                          <span className="max-w-52 overflow-hidden text-ellipsis whitespace-nowrap">
                                            {r.path.split("/").at(-1)}
                                          </span>
                                          <span aria-hidden>·</span>
                                        </>
                                      )}
                                      <span className="inline-flex items-center gap-1">
                                        <Icon
                                          className="size-3.5"
                                          aria-hidden
                                        />
                                        {trigger}
                                      </span>
                                      {r.attempt && r.attempt > 1 && (
                                        <Badge variant="outline">
                                          <HistoryIcon />
                                          Attempt {r.attempt}
                                        </Badge>
                                      )}
                                    </div>
                                    <Revision
                                      actor={r.actor}
                                      source={r}
                                      author={r.revision?.author}
                                      compact
                                    />
                                  </div>
                                </div>
                                <div className="flex flex-wrap items-center gap-x-3 gap-y-1 pl-8 text-xs text-muted-foreground sm:grid sm:justify-items-end sm:pl-0">
                                  <span className="inline-flex items-center gap-1.5">
                                    <CalendarDays
                                      className="size-3.5"
                                      aria-hidden
                                    />
                                    <RelativeTime value={r.queued_ms} />
                                  </span>
                                  <Elapsed
                                    start={r.queued_ms}
                                    end={r.finished_ms}
                                  />
                                  <span
                                    className={
                                      r.finished_ms
                                        ? "sr-only"
                                        : "font-medium text-foreground"
                                    }
                                  >
                                    {r.status === "executing"
                                      ? "In progress"
                                      : r.status.replaceAll("_", " ")}
                                  </span>
                                  {!r.execution_enabled && active(r.status) && (
                                    <span>No approved executor</span>
                                  )}
                                </div>
                              </Link>
                              <RunMenu repo={repo} run={r.id} source={r} />
                            </li>
                          );
                        })}
                      </ol>
                    ) : (
                      <Empty className="rounded-t-none border border-solid py-12">
                        <EmptyHeader>
                          <EmptyMedia variant="icon">
                            <Workflow />
                          </EmptyMedia>
                          <EmptyTitle>
                            {filters.active
                              ? "No matching runs on this page."
                              : "No workflow runs on this page."}
                          </EmptyTitle>
                          <EmptyDescription>
                            {data.next
                              ? "Older runs may match these filters."
                              : filters.active
                                ? "Try a different branch, event or status."
                                : "Runs will appear here when a workflow starts."}
                          </EmptyDescription>
                        </EmptyHeader>
                      </Empty>
                    )}
                    {(before || data.next) && (
                      <nav
                        className="mt-4 flex justify-center gap-2"
                        aria-label="Run history"
                      >
                        {before && (
                          <Button asChild variant="outline" size="sm">
                            <Link href={filters.href()}>
                              <ArrowLeft data-icon="inline-start" />
                              Latest runs
                            </Link>
                          </Button>
                        )}
                        {data.next && (
                          <Button asChild variant="outline" size="sm">
                            <Link href={filters.href({ before: data.next })}>
                              Older runs <ArrowRight data-icon="inline-end" />
                            </Link>
                          </Button>
                        )}
                      </nav>
                    )}
                  </>
                )}
              </Result>
            </div>
          </section>
        )}
      </div>
    </RepositoryWorkspace>
  );
}

function Run({ repo, csrf, id }: Props & { id: string }) {
  const filters = useFilters(repo);
  const location = new URL(useLocation(), window.location.origin);
  const job = location.searchParams.get("job");
  const requested = Number(location.searchParams.get("attempt"));
  const historical =
    Number.isInteger(requested) && requested > 0 && requested <= 4294967295
      ? requested
      : undefined;
  const cursor = Number(location.searchParams.get("cursor"));
  const match = location.hash.match(/^#L([1-9]\d*)$/);
  const line = match ? Number(match[1]) : undefined;
  const invalid =
    (location.searchParams.has("attempt") && !historical) ||
    !Number.isSafeInteger(cursor) ||
    cursor < 0 ||
    (line !== undefined &&
      (!job || !historical || !Number.isSafeInteger(line)));
  const title = useRef<HTMLHeadingElement>(null);
  const summary = useRef<HTMLElement>(null);
  const [expanded, expand] = useState(false);
  const { copy, feedback } = useCopy();
  function selectJob(name: string) {
    navigate(filters.run(id, historical, name));
    requestAnimationFrame(() => title.current?.focus());
  }
  function showSummary() {
    expand(false);
    requestAnimationFrame(() => summary.current?.focus());
  }
  const account = useContext(RequestIdentity);
  const {
    download,
    downloading,
    error: downloadError,
  } = useArtifactDownload(repo, JSON.stringify([repo.id, id, historical, job]));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const capture = useRequestLifetime({
    scope: JSON.stringify([repo.id, id, historical]),
    reset: () => {
      setBusy(false);
      setError(undefined);

      expand(false);
    },
  });
  const detail = useRequest<Detail>(
    invalid
      ? null
      : endpoint(repo, `actions/runs/${id}`, {
          attempt: historical?.toString(),
        }),
    repo.id,
    undefined,
    { interval: (d) => (active(d.status) ? 3000 : null) },
  );
  useEffect(() => {
    if (job && !line) title.current?.focus();
  }, [job, line, detail.data?.run.key.attempt]);
  if (invalid)
    return (
      <p className="discussion-workspace-main" role="alert">
        Invalid run link.{" "}
        <Link href={filters.run(id)}>View the latest attempt</Link>
      </p>
    );
  function showAttempt(attempt?: number) {
    navigate(filters.run(id, attempt));
    setError(undefined);
  }
  async function rerun(
    attempt: number,
    scope: Parameters<typeof retainedRerun>[4] = "all",
  ) {
    const lifetime = capture();
    setBusy(true);
    setError(undefined);
    let request;
    try {
      request = retainedRerun(account, repo.id, id, attempt, scope);
    } catch {
      setError(
        "Could not save the rerun request. Check browser storage before retrying.",
      );
      setBusy(false);
      return;
    }
    try {
      const response = await lifetime.fetch(
        endpoint(repo, `actions/runs/${id}/rerun`),
        {
          method: "POST",
          headers: headers(repo, csrf),
          body: JSON.stringify(request.body),
        },
      );
      if (!lifetime.current()) return;
      if (response.status === 409) {
        setError(
          "Cannot rerun this attempt. Check the latest attempt, source retention and executor approval. A newer push or pull request event can also replace this run.",
        );
      } else if (response.status === 403) {
        setError("Write access is required to rerun this workflow.");
      } else if (response.status === 429) {
        setError("The workflow queue is full. Try again after a job finishes.");
      } else if (response.status !== 202) {
        throw new Error();
      } else {
        request.confirm(await response.json());
        if (!lifetime.current()) return;
        if (job) navigate(filters.run(id));
      }
      // Always reload the authoritative attempt. A competing writer can win
      // even when our request reports a conflict.
      detail.retry();
    } catch {
      if (lifetime.current()) {
        setError(
          "Rerun unconfirmed. Check the latest attempt before retrying.",
        );
        detail.retry();
      }
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }
  async function cancel(attempt: number) {
    const lifetime = capture();
    setBusy(true);
    setError(undefined);
    try {
      const response = await lifetime.fetch(
        endpoint(repo, `actions/runs/${id}/cancel`, {
          attempt: String(attempt),
        }),
        { method: "POST", headers: headers(repo, csrf) },
      );
      if (!response.ok) throw new Error();
      detail.retry();
    } catch {
      if (lifetime.current())
        setError(
          "Cancellation unconfirmed. Refresh to check the current run state.",
        );
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }
  const runData = detail.data;
  const selected = job
    ? runData?.jobs?.find((j) => j.id === job)
    : runData?.jobs?.[0];
  const focused = expanded && !!selected;
  return (
    <RepositoryWorkspace
      label="Run navigation"
      current={selected?.id ?? "Summary"}
      focused={focused}
      navigation={
        <>
          {runData && (
            <div className="discussion-sidebar-group">
              <WorkspaceItem
                label="Summary"
                icon={<LayoutDashboard size={16} aria-hidden />}
                onSelect={showSummary}
              />
            </div>
          )}
          {!!runData?.jobs?.length && (
            <div
              className="discussion-sidebar-group"
              role="group"
              aria-label="Jobs"
            >
              <h2 className="discussion-sidebar-label col-span-full flex items-center justify-between px-4 pb-1 text-xs font-medium text-muted-foreground">
                Jobs <Badge variant="secondary">{runData.jobs.length}</Badge>
              </h2>
              {runData.jobs.map((j, i) => {
                const state = runData.executor_jobs?.includes(j.id)
                  ? "executing"
                  : j.state;
                return (
                  <WorkspaceItem
                    label={"View job " + j.id}
                    key={j.id}
                    icon={<StatusIcon state={state} />}
                    description={state.replaceAll("_", " ")}
                    active={selected?.id === j.id}
                    onSelect={() => selectJob(j.id)}
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <span className="grid min-w-0 flex-1 gap-0.5">
                        <span className="truncate" title={j.id}>
                          {j.id}
                        </span>
                        {!!j.needs.length && (
                          <span className="truncate text-xs font-normal text-muted-foreground">
                            Needs {j.needs.join(", ")}
                          </span>
                        )}
                      </span>
                      {runData.timings?.[i]?.finished_ms != null && (
                        <span className="shrink-0 text-xs font-normal tabular-nums text-muted-foreground">
                          {duration(runData.timings[i])}
                        </span>
                      )}
                    </span>
                  </WorkspaceItem>
                );
              })}
            </div>
          )}
          {runData && (
            <div className="discussion-sidebar-group">
              <WorkspaceItem
                label="Workflow file"
                href={repoHref(repo, {
                  rev: runData.run.commit,
                  path: encodePath(runData.run.path),
                  kind: "Blob",
                })}
                icon={<FileCode2 size={16} aria-hidden />}
              />
              <WorkspaceItem
                label="View commit"
                href={repoHref(repo, {
                  view: "commit",
                  rev: runData.run.commit,
                })}
                icon={<GitCommitHorizontal size={16} aria-hidden />}
              />
            </div>
          )}
        </>
      }
    >
      <div className="actions-page grid min-w-0 grid-cols-1 gap-4">
        <Link
          className="inline-flex w-fit items-center gap-1.5 text-sm font-medium"
          href={filters.back}
        >
          <ArrowLeft className="size-4" aria-hidden />
          {filters.storage === "artifacts"
            ? "All artifacts"
            : filters.storage === "caches"
              ? "All caches"
              : "All workflow runs"}
        </Link>
        <Result state={detail}>
          {(data) => {
            const attempt = data.run.key.attempt;
            const status =
              data.executor_jobs?.length && data.status === "queued"
                ? "executing"
                : data.status;
            const pinned = selected
              ? repoHref(repo, {
                  view: "actions",
                  run: id,
                  attempt: String(attempt),
                  job: selected.id,
                })
              : "";
            const failedJobs =
              data.jobs?.filter((j) =>
                ["failure", "timed_out", "invalid_workflow"].includes(j.state),
              ) ?? [];
            const write = repo.access === "write";
            // The check limit ends a run before its plan reaches an attempt.
            const rerunnable =
              write &&
              !repo.archived &&
              historical === undefined &&
              !active(data.status) &&
              data.status !== "check_limit";
            const retained =
              data.source === "retained" &&
              data.run.source_expires_ms > Date.now();
            const origin = selected
              ? data.reused_jobs?.[selected.id]
              : undefined;
            const holder = selected && data.waiting_jobs?.[selected.id];
            const pull = data.run.pull;
            const failureSource = pull
              ? typeof pull.activity === "string" &&
                pull.head_ref?.startsWith("refs/heads/")
                ? {
                    from_branch: pull.head_ref,
                    at: pull.head_oid,
                    failed_pull: String(pull.number),
                    review_base: pull.base_oid,
                    tested: data.run.commit,
                  }
                : undefined
              : data.run.reference.startsWith("refs/heads/")
                ? { from_branch: data.run.reference, at: data.run.commit }
                : undefined;
            return (
              <div className="grid min-w-0 grid-cols-1 gap-5">
                <header className="flex min-w-0 flex-wrap items-start justify-between gap-4 border-b pb-5">
                  <div className="grid min-w-0 flex-1 basis-96 gap-2.5">
                    <h1 className="flex min-w-0 items-start gap-2.5 text-xl font-semibold tracking-tight sm:text-2xl">
                      <span className="mt-1 inline-flex">
                        <StatusIcon state={status} size={23} />
                      </span>
                      <span className="min-w-0 wrap-anywhere">
                        {data.revision?.title || data.run.path}
                      </span>
                    </h1>
                    <div className="flex min-w-0 flex-wrap items-center gap-x-3 gap-y-2">
                      <span className="text-xs text-muted-foreground">
                        {data.run.pull ? (
                          <>
                            <Link
                              className="underline"
                              href={repoHref(repo, {
                                view: "pulls",
                                pull: String(data.run.pull.number),
                              })}
                            >
                              Pull request #{data.run.pull.number}
                            </Link>
                            {typeof data.run.pull.activity === "object" ? (
                              <>
                                {" · Queue candidate on "}
                                <code
                                  title={
                                    data.run.pull.activity.merge_group
                                      .publication.prefix
                                  }
                                >
                                  {data.run.pull.activity.merge_group.publication.prefix.slice(
                                    0,
                                    8,
                                  )}
                                </code>
                              </>
                            ) : (
                              <>
                                {" · Merge of base "}
                                <code title={data.run.pull.base_oid}>
                                  {data.run.pull.base_oid.slice(0, 8)}
                                </code>
                              </>
                            )}
                            {" and head "}
                            <code title={data.run.pull.head_oid}>
                              {data.run.pull.head_oid.slice(0, 8)}
                            </code>
                          </>
                        ) : data.run.schedule ? (
                          <>
                            Schedule · <code>{data.run.schedule}</code> UTC
                          </>
                        ) : data.run.push ? (
                          "Push"
                        ) : (
                          "Manual dispatch"
                        )}
                      </span>
                      <Revision
                        actor={data.actor}
                        source={data.run}
                        author={data.revision?.author}
                      />
                    </div>
                  </div>
                  <div className="flex min-w-0 flex-wrap items-center gap-2">
                    <AttemptMenu
                      attempt={attempt}
                      disabled={busy || !!downloading}
                      select={showAttempt}
                    />
                    {historical !== undefined && (
                      <Button
                        variant="link"
                        size="xs"
                        className="px-0"
                        disabled={busy || !!downloading}
                        onClick={() => showAttempt()}
                      >
                        Latest attempt
                        <ArrowRight data-icon="inline-end" />
                      </Button>
                    )}

                    {rerunnable &&
                      (retained ? (
                        <div className="flex flex-wrap gap-2">
                          {data.status === "failure" &&
                            data.jobs?.some((j) => j.state === "failure") && (
                              <Button
                                disabled={busy || !!downloading}
                                onClick={() => rerun(attempt, "failed")}
                              >
                                <RotateCcw data-icon="inline-start" />
                                Re-run failed jobs
                              </Button>
                            )}
                          <Button
                            disabled={busy || !!downloading}
                            variant="outline"
                            onClick={() => rerun(attempt)}
                          >
                            <RotateCw data-icon="inline-start" />
                            Re-run jobs
                          </Button>
                        </div>
                      ) : (
                        <span className="text-sm text-muted-foreground">
                          Source expired
                        </span>
                      ))}
                    {write &&
                      !repo.archived &&
                      historical === undefined &&
                      active(data.status) &&
                      data.status !== "cancelling" && (
                        <Button
                          disabled={busy}
                          variant="outline"
                          onClick={() => cancel(attempt)}
                        >
                          <Ban data-icon="inline-start" />
                          Cancel run
                        </Button>
                      )}
                    <ReportIssue run={id} attempt={attempt} />
                    <RunMenu
                      repo={repo}
                      run={id}
                      source={data.run}
                      attempt={historical}
                    />
                  </div>
                </header>
                {error && <p role="alert">{error}</p>}
                {data.status === "check_limit" && (
                  <p role="alert" className="rounded-md bg-muted p-3 text-sm">
                    This commit already has 100 checks. No jobs started. Push a
                    new commit to run the workflow.
                  </p>
                )}
                {data.waiting_for && (
                  <p className="rounded-md bg-muted p-3 text-sm">
                    Waiting for{" "}
                    <Link href={filters.run(data.waiting_for)}>
                      another run
                    </Link>{" "}
                    in the same concurrency group.
                  </p>
                )}
                {data.superseded_by && (
                  <p className="rounded-md bg-muted p-3 text-sm">
                    Replaced by{" "}
                    <Link href={filters.run(data.superseded_by)}>
                      a newer run
                    </Link>{" "}
                    in the same concurrency group.
                  </p>
                )}
                {!data.execution_enabled && data.status === "queued" && (
                  <p className="rounded-md bg-muted p-3 text-sm">
                    No executor was approved for this commit and plan. This run
                    cannot start.
                  </p>
                )}
                <div className="grid min-w-0 grid-cols-1 gap-5">
                  {!focused && (
                    <>
                      <section
                        aria-label="Run summary"
                        ref={summary}
                        tabIndex={-1}
                        className="grid min-w-0 scroll-mt-24 gap-2"
                      >
                        <h2 className="sr-only">Summary</h2>
                        <dl className="grid grid-cols-2 gap-4 rounded-lg border px-4 py-3.5 text-sm lg:grid-cols-[1fr_1.7fr_1fr_1fr_1fr]">
                          <div className="grid gap-1">
                            <dt className="text-xs text-muted-foreground">
                              Status
                            </dt>
                            <dd>
                              <Status status={status} />
                            </dd>
                          </div>
                          <div className="grid min-w-0 gap-1">
                            <dt className="text-xs text-muted-foreground">
                              Workflow
                            </dt>
                            <dd className="truncate">
                              <Link
                                href={repoHref(repo, {
                                  view: "actions",
                                  workflow: data.run.path,
                                })}
                              >
                                {data.run.path}
                              </Link>
                            </dd>
                          </div>
                          <div className="grid gap-1">
                            <dt className="text-xs text-muted-foreground">
                              Duration
                            </dt>
                            <dd>
                              {data.finished_ms ? (
                                <Elapsed
                                  start={data.run.queued_ms}
                                  end={data.finished_ms}
                                />
                              ) : active(status) ? (
                                "In progress"
                              ) : (
                                "—"
                              )}
                            </dd>
                          </div>
                          <div className="grid gap-1">
                            <dt className="text-xs text-muted-foreground">
                              Jobs passed
                            </dt>
                            <dd>
                              {data.jobs
                                ? data.jobs.filter((j) => j.state === "success")
                                    .length +
                                  " / " +
                                  data.jobs.length
                                : "—"}
                            </dd>
                          </div>
                          <div className="grid gap-1">
                            <dt className="text-xs text-muted-foreground">
                              Artifacts
                            </dt>
                            <dd>{data.artifacts?.length ?? 0}</dd>
                          </div>
                        </dl>
                      </section>
                      {data.jobs && selected && (
                        <JobGraph
                          jobs={data.jobs}
                          timings={data.timings}
                          selected={selected}
                          executing={data.executor_jobs}
                          select={selectJob}
                          workflowPath={data.run.path}
                          trigger={
                            data.run.pull
                              ? typeof data.run.pull.activity === "object"
                                ? "merge_group"
                                : "pull_request"
                              : data.run.schedule
                                ? "schedule"
                                : data.run.push
                                  ? "push"
                                  : "workflow_dispatch"
                          }
                          waitingJobs={data.waiting_jobs}
                          reusedJobs={data.reused_jobs}
                          onFocusJob={(name) => {
                            selectJob(name);
                            expand(true);
                          }}
                        />
                      )}
                      {!!failedJobs.length && (
                        <section
                          aria-label="Annotations"
                          className="grid min-w-0 gap-2"
                        >
                          <h2 className="flex items-center gap-2 font-semibold">
                            <CircleAlert className="size-4" aria-hidden />
                            Annotations
                            <Badge variant="destructive">
                              {failedJobs.length}{" "}
                              {failedJobs.length === 1 ? "error" : "errors"}
                            </Badge>
                          </h2>
                          <ul className="divide-y overflow-hidden rounded-lg border">
                            {failedJobs.map((j) => {
                              const workflow = j.workflow ?? data.run.path;
                              const line =
                                data.revision?.job_lines?.[
                                  data.jobs?.indexOf(j) ?? -1
                                ];
                              return (
                                <li
                                  key={j.id}
                                  className="flex min-w-0 flex-wrap items-center gap-2 border-l-3 border-l-destructive px-4 py-3 text-sm"
                                >
                                  <CircleAlert
                                    aria-hidden
                                    size={17}
                                    className="text-destructive"
                                  />
                                  <strong className="wrap-anywhere">
                                    {j.id}
                                  </strong>
                                  <span>
                                    {j.state === "timed_out"
                                      ? "Job timed out"
                                      : j.state === "invalid_workflow"
                                        ? "Invalid workflow"
                                        : "Job failed"}
                                  </span>
                                  {!!line && (
                                    <Link
                                      className="min-w-0 truncate font-mono text-xs"
                                      href={
                                        repoHref(repo, {
                                          rev: data.run.commit,
                                          path: encodePath(workflow),
                                          kind: "Blob",
                                        }) +
                                        "#L" +
                                        line
                                      }
                                    >
                                      {workflow}:{line}
                                    </Link>
                                  )}
                                  <Button
                                    size="sm"
                                    variant="link"
                                    className="ml-auto"
                                    onClick={() => selectJob(j.id)}
                                  >
                                    {write && data.execution_enabled
                                      ? "View logs"
                                      : "View job"}
                                    <ArrowRight data-icon="inline-end" />
                                  </Button>
                                </li>
                              );
                            })}
                          </ul>
                        </section>
                      )}
                      {!!data.artifacts?.length && (
                        <section
                          className="grid min-w-0 gap-2"
                          aria-label="Artifacts"
                        >
                          <h2 className="flex items-center gap-2 font-semibold">
                            <Package size={17} aria-hidden />
                            Artifacts
                          </h2>
                          {downloadError && (
                            <p role="alert" className="wrap-anywhere text-sm">
                              {downloadError}
                            </p>
                          )}
                          <ul className="divide-y rounded-md border">
                            {data.artifacts.map((artifact) => (
                              <li
                                key={artifact.id}
                                className="grid min-w-0 grid-cols-1 gap-1 px-4 py-3 text-sm"
                              >
                                <div className="flex flex-wrap items-center justify-between gap-2">
                                  <Button
                                    variant="link"
                                    disabled={!!downloading}
                                    className="h-auto min-w-0 justify-start gap-2 p-0 text-left whitespace-normal"
                                    onClick={() =>
                                      download(id, artifact, attempt)
                                    }
                                  >
                                    <FileArchive
                                      className="size-4 shrink-0"
                                      aria-hidden
                                    />
                                    <span className="wrap-anywhere">
                                      {downloading === artifact.id
                                        ? "Downloading "
                                        : "Download "}
                                      {artifact.name}.zip
                                    </span>
                                  </Button>
                                  <ReportIssue
                                    run={id}
                                    attempt={attempt}
                                    artifact={artifact}
                                  />
                                  <span className="text-xs text-muted-foreground">
                                    {formatBytes(artifact.bytes)} · Expires{" "}
                                    {date(artifact.expires_ms / 1000)}
                                  </span>
                                </div>
                                <code className="wrap-anywhere text-xs text-muted-foreground">
                                  sha256:{artifact.sha256}
                                </code>
                              </li>
                            ))}
                          </ul>
                        </section>
                      )}
                    </>
                  )}
                  {job && !selected && (
                    <p role="alert">
                      This job is unavailable on this attempt.{" "}
                      <Button
                        variant="link"
                        size="sm"
                        onClick={() => navigate(filters.run(id, historical))}
                      >
                        Show all jobs
                      </Button>
                    </p>
                  )}
                  {selected && (
                    <section
                      aria-label="Job output"
                      className="grid min-w-0 grid-cols-1 gap-3"
                    >
                      <div className="flex min-w-0 flex-wrap items-center justify-between gap-2">
                        <h2
                          tabIndex={-1}
                          ref={title}
                          className="flex min-w-0 scroll-mt-24 items-center gap-2 font-semibold"
                        >
                          <StatusIcon
                            state={
                              data.executor_jobs?.includes(selected.id)
                                ? "executing"
                                : selected.state
                            }
                          />
                          <span className="min-w-0 wrap-anywhere">
                            {selected.id} · {selected.runner}
                          </span>
                        </h2>
                        <div className="flex flex-wrap items-center gap-1">
                          {feedback && (
                            <span
                              role="status"
                              className="text-xs text-muted-foreground"
                            >
                              {feedback}
                            </span>
                          )}
                          <Button
                            size="sm"
                            variant="ghost"
                            onClick={() =>
                              copy(
                                new URL(pinned, window.location.origin).href,
                                "Job link copied",
                              )
                            }
                          >
                            <Link2 data-icon="inline-start" />
                            Copy job link
                          </Button>
                          {rerunnable &&
                            retained &&
                            ["success", "failure"].includes(data.status) &&
                            ["success", "failure"].includes(selected.state) && (
                              <Popover>
                                <PopoverTrigger asChild>
                                  <Button
                                    variant="outline"
                                    size="sm"
                                    disabled={busy || !!downloading}
                                  >
                                    <RotateCw />
                                    Re-run job
                                    <ChevronDown />
                                  </Button>
                                </PopoverTrigger>
                                <PopoverContent
                                  align="end"
                                  className="grid gap-3 text-sm"
                                >
                                  <strong className="wrap-anywhere">
                                    Re-run {selected.id}?
                                  </strong>
                                  <p className="text-muted-foreground">
                                    This runs the selected job and its
                                    dependents at the original commit. Other
                                    jobs keep their results.
                                  </p>
                                  <Button
                                    disabled={busy || !!downloading}
                                    onClick={() =>
                                      rerun(attempt, { job: selected.id })
                                    }
                                  >
                                    Re-run job and dependents
                                  </Button>
                                </PopoverContent>
                              </Popover>
                            )}
                          <Button
                            size="sm"
                            variant="outline"
                            aria-pressed={focused}
                            onClick={() => {
                              if (focused) return showSummary();
                              expand(true);
                              requestAnimationFrame(() =>
                                title.current?.focus(),
                              );
                            }}
                          >
                            {focused ? (
                              <Shrink data-icon="inline-start" />
                            ) : (
                              <Expand data-icon="inline-start" />
                            )}
                            {focused ? "Show summary" : "Focus job"}
                          </Button>
                        </div>
                      </div>
                      {origin && (
                        <p className="text-sm text-muted-foreground">
                          Reused from attempt {origin}
                        </p>
                      )}
                      {holder && (
                        <p className="text-sm text-muted-foreground">
                          Waiting for{" "}
                          {holder === id ? (
                            "another job of this run"
                          ) : (
                            <Link href={filters.run(holder)}>another run</Link>
                          )}{" "}
                          in the same concurrency group.
                        </p>
                      )}
                      {!write ? (
                        <p>Viewing job logs requires write access.</p>
                      ) : !data.execution_enabled ? (
                        <p>Execution was disabled for this run.</p>
                      ) : (
                        <Logs
                          failureSource={
                            data.status === "failure" &&
                            selected.state === "failure" &&
                            !origin
                              ? failureSource
                              : undefined
                          }
                          commit={data.run.commit}
                          key={JSON.stringify([
                            attempt,
                            selected.id,
                            cursor,
                            line,
                          ])}
                          pinned={pinned}
                          expanded={focused}
                          initialCursor={job ? cursor : 0}
                          selectedLine={job && historical ? line : undefined}
                          pageLink={(n, pin) =>
                            filters.run(
                              id,
                              pin ? attempt : historical,
                              selected.id,
                              n,
                            )
                          }
                          attempt={origin ?? attempt}
                          repo={repo}
                          id={id}
                          job={selected.id}
                          live={
                            active(data.status) &&
                            data.executor_jobs?.includes(selected.id) === true
                          }
                        />
                      )}
                    </section>
                  )}
                </div>
              </div>
            );
          }}
        </Result>
      </div>
    </RepositoryWorkspace>
  );
}

export default function Actions({
  repo,
  csrf,
  run,
  before,
}: Props & { run?: string; before?: string }) {
  return run ? (
    <Run key={run} repo={repo} csrf={csrf} id={run} />
  ) : (
    <Overview repo={repo} csrf={csrf} before={before} />
  );
}
