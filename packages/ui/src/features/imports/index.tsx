import { useRequestLifetime, isStaleRequest } from "@/lib/request-lifetime";
import {
  InputGroup,
  InputGroupAddon,
  InputGroupButton,
  InputGroupInput,
} from "@/components/ui/input-group";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Input } from "@/components/ui/input";
import { Spinner } from "@/components/ui/spinner";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { Checkbox } from "@/components/ui/checkbox";
import { FieldSelect } from "@/components/ui/field-select";
import {
  Field,
  FieldContent,
  FieldDescription,
  FieldLabel,
  FieldLegend,
  FieldSeparator,
  FieldSet,
} from "@/components/ui/field";
import {
  useEffect,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from "react";

import {
  AlertIcon,
  CheckCircleFillIcon,
  EyeClosedIcon,
  EyeIcon,
  GitPullRequestIcon,
  KeyIcon,
  RepoCloneIcon,
  RepoForkedIcon,
  RepoIcon,
  SyncIcon,
  XIcon,
} from "@primer/octicons-react";
import {
  RequestFailure,
  cancelGitImport,
  gitImportStatus,
  navigate,
  resumeGitImport,
  startGitImport,
  startRepositoryFork,
  useRequest,
  type GitImportJob,
  type Repository,
  type RepositoryVisibility,
} from "@/lib/api";
import { VisibilityFieldSet } from "@/features/repository/destination-fields";
import { isGitHubRepository, parseGitRepository } from "./source";
import {
  readImportIntent,
  readAbandonedImportIntent,
  archiveAbandonedImport,
  discardAbandonedImport,
  clearImportIntent,
  saveImportIntent,
  type ImportIntent,
} from "./recovery";
import { Link } from "@/components/navigation/link";
import { OrganizationChoices } from "@/features/organizations/choices";
import {
  display,
  RepositoryPropertyFields,
  needsExplicitPropertyValues,
  type PropertyDefinition,
  type PropertyOverrides,
} from "@/features/organizations/property-fields";

interface ImportedRepository {
  owner: string;
  name: string;
}

export interface ImportDraft {
  source: string;
  name: string;
  nameEdited: boolean;
  includeIssuesAndPulls: boolean;
  description: string;
}

const visibilityLabels = { private: "Private", public: "Public" } as const;

export function GitImport({
  account,
  csrf,
  defaultOwner = "",
  personal = false,
  organization,
  fork,
  onImported,
  standalone = false,
  requestedJob,
  destinationPicker,
  initialDraft,
}: {
  account: string;
  csrf: string;
  standalone?: boolean;
  requestedJob?: string;
  destinationPicker?: (locked: boolean, draft: ImportDraft) => ReactNode;
  initialDraft?: ImportDraft;
  defaultOwner?: string;
  personal?: boolean;
  organization?: {
    id: string;
    name: string;
    canStart?: boolean;
  };
  fork?: Pick<
    Repository,
    | "id"
    | "owner"
    | "name"
    | "visibility"
    | "can_fork_to_organization"
    | "can_fork_to_other_organizations"
  >;
  onImported: (repository: ImportedRepository) => void;
}) {
  const lifetime = useRef(new AbortController());
  useEffect(() => {
    const controller = new AbortController();
    lifetime.current = controller;
    return () => controller.abort();
  }, [account]);
  const organizationId = organization?.id;
  const canStart = organization?.canStart !== false;
  const storageKey = fork
    ? `crab:fork:${account}:${fork.id}`
    : organizationId
      ? `crab:git-import:${account}:${organizationId}`
      : personal
        ? `crab:git-import:personal:${account}`
        : `crab:git-import:${account}`;
  const intentKey = `${storageKey}:intent`;
  const [loadedIntent] = useState(() => {
    try {
      return {
        value: readImportIntent(intentKey, account, fork?.id),
        abandoned: readAbandonedImportIntent(intentKey, account, fork?.id),
        error: undefined as string | undefined,
      };
    } catch (cause) {
      return {
        value: null,
        abandoned: null,
        error:
          cause instanceof Error
            ? cause.message
            : "Import recovery storage is unavailable.",
      };
    }
  });
  const [frozen, setFrozen] = useState<ImportIntent | null>(loadedIntent.value);
  const [abandoned, setAbandoned] = useState<ImportIntent | null>(
    loadedIntent.abandoned,
  );
  const [savedJob] = useState(() => {
    if (requestedJob) return requestedJob;
    try {
      return (
        sessionStorage.getItem(storageKey) ??
        loadedIntent.value?.body.request_id ??
        ""
      );
    } catch {
      return "";
    }
  });
  const [savedDestination, savedId] =
    fork && savedJob.includes(":")
      ? savedJob.split(":", 2)
      : [organizationId, savedJob];
  const [jobId, setJobId] = useState(savedId);
  const defaultForkDestination = fork?.can_fork_to_organization
    ? organizationId
    : undefined;
  const [forkDestination, setForkDestination] = useState(
    (loadedIntent.value
      ? loadedIntent.value.organization
      : fork && savedId
        ? savedDestination
        : defaultForkDestination) ?? "personal",
  );
  const jobOrganization = fork
    ? forkDestination === "personal"
      ? undefined
      : forkDestination
    : organizationId;
  const organizationPage = jobOrganization
    ? `/-/organizations/${encodeURIComponent(jobOrganization)}?tab=repositories`
    : undefined;
  const [choosingOrganization, setChoosingOrganization] = useState(false);
  const [chosenOrganization, setChosenOrganization] = useState<{
    id: string;
    name: string;
  }>();
  const externalDestination =
    fork && jobOrganization && jobOrganization !== organizationId
      ? jobOrganization
      : undefined;
  const [open, setOpen] = useState(standalone || !!jobId);
  const externalOrganization = useRequest<{ organization: { name: string } }>(
    open &&
      externalDestination &&
      chosenOrganization?.id !== externalDestination
      ? `/api/organizations/${encodeURIComponent(externalDestination)}`
      : null,
  );
  const externalName =
    chosenOrganization?.id === externalDestination
      ? chosenOrganization?.name
      : externalOrganization.data?.organization.name;
  const destinationName = externalDestination
    ? externalName
    : organization?.name;
  const personalDestination = useRequest<{
    owner: string;
    visibilities: RepositoryVisibility[];
  }>(personal && open ? "/api/repos/creation" : null);
  const organizationDestination = useRequest<{
    properties: PropertyDefinition[];
    visibilities: RepositoryVisibility[];
  }>(
    jobOrganization && open
      ? `/api/organizations/${encodeURIComponent(jobOrganization)}/repositories/creation`
      : null,
  );
  const definitions = organizationDestination.data?.properties ?? [];
  const draft = !savedId && !loadedIntent.error ? initialDraft : undefined;
  const [source, setSource] = useState(
    loadedIntent.value?.kind === "git"
      ? loadedIntent.value.body.source
      : (draft?.source ?? ""),
  );
  const [owner, setOwner] = useState(
    loadedIntent.value?.kind === "git"
      ? (loadedIntent.value.body.owner ?? defaultOwner)
      : defaultOwner,
  );
  const defaultName = fork
    ? jobOrganization && jobOrganization === organizationId
      ? `${fork.name}-fork`
      : fork.name
    : "";
  const [name, setName] = useState(
    loadedIntent.value?.body.name ?? draft?.name ?? defaultName,
  );
  const [description, setDescription] = useState(
    loadedIntent.value?.body.description ?? draft?.description ?? "",
  );
  const [defaultBranchOnly, setDefaultBranchOnly] = useState(
    loadedIntent.value?.kind === "fork"
      ? loadedIntent.value.body.default_branch_only
      : true,
  );
  const [includeIssuesAndPulls, setIncludeIssuesAndPulls] = useState(
    loadedIntent.value?.kind === "git"
      ? !!loadedIntent.value.body.include_issues_and_pulls
      : !!draft?.includeIssuesAndPulls,
  );
  const [mirror, setMirror] = useState(
    loadedIntent.value?.kind === "git" && !!loadedIntent.value.body.mirror,
  );
  const [visibility, setVisibility] = useState<RepositoryVisibility>(
    loadedIntent.value?.kind === "git"
      ? loadedIntent.value.body.visibility
      : "private",
  );
  const [properties, setProperties] = useState<PropertyOverrides>(
    loadedIntent.value?.body.properties ?? {},
  );
  const incomplete = needsExplicitPropertyValues(definitions, properties);
  const [token, setToken] = useState("");
  const [showToken, setShowToken] = useState(false);
  const [nameEdited, setNameEdited] = useState(draft?.nameEdited ?? false);
  const [job, setJob] = useState<GitImportJob>();
  const github = job?.github;
  const importingHistory =
    job?.state === "succeeded" &&
    (github?.state === "queued" || github?.state === "running");
  const forkJob = Boolean(fork || job?.fork_source);
  const operation = forkJob ? "fork" : "import";
  const visibilities: RepositoryVisibility[] = job
    ? [job.visibility]
    : organization
      ? (organizationDestination.data?.visibilities ?? [])
      : (personalDestination.data?.visibilities ?? ["private"]);
  const selectedVisibility = visibilities.includes(visibility)
    ? visibility
    : visibilities[0];
  const [error, setError] = useState<string | undefined>(loadedIntent.error);
  const [notice, setNotice] = useState<string>();
  const [submitting, setSubmitting] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [statusCheck, setStatusCheck] = useState(0);
  const notifiedJob = useRef<string | undefined>(undefined);
  const captureOwner = useRequestLifetime({
    scope: intentKey,
    route: true,
    reset: () => {
      setSubmitting(false);
      setCancelling(false);
      setToken("");
      setShowToken(false);
    },
  });

  function remember(id: string) {
    if (id)
      sessionStorage.setItem(
        storageKey,
        fork ? `${forkDestination}:${id}` : id,
      );
    else sessionStorage.removeItem(storageKey);
    setJobId(id);
  }

  useEffect(() => {
    if (
      !jobId ||
      submitting ||
      cancelling ||
      (job &&
        job.state !== "queued" &&
        job.state !== "running" &&
        !importingHistory)
    )
      return;
    const controller = new AbortController();
    const requestOwner = captureOwner(() => !controller.signal.aborted);
    const timer = window.setTimeout(
      () => {
        void gitImportStatus(
          requestOwner,
          jobId,
          controller.signal,
          jobOrganization,
        )
          .then((next) => {
            if (!requestOwner.current()) return;
            setError(undefined);
            requestOwner.check();
            setJob(next);
          })
          .catch((failure: unknown) => {
            if (
              !controller.signal.aborted &&
              !isStaleRequest(failure) &&
              requestOwner.current()
            ) {
              setError(
                failure instanceof TypeError
                  ? `Could not reach Crab to check ${operation} status. Try again when the connection returns.`
                  : failure instanceof Error
                    ? failure.message
                    : `Could not check ${operation} progress.`,
              );
              // Keep polling after a transient network failure; a single failed
              // status request must not strand an otherwise healthy import.
              setJob((current) => (current ? { ...current } : current));
            }
          });
      },
      importingHistory ? 5_000 : job ? 1_500 : 0,
    );
    return () => {
      controller.abort();
      window.clearTimeout(timer);
    };
  }, [
    cancelling,
    importingHistory,
    job,
    jobId,
    operation,
    jobOrganization,
    statusCheck,
    submitting,
  ]);

  useEffect(() => {
    if (
      job?.state === "succeeded" &&
      job.repository &&
      (!job.github || job.github.state === "succeeded") &&
      notifiedJob.current !== job.id
    ) {
      notifiedJob.current = job.id;
      try {
        clearImportIntent(intentKey, account, job.id, fork?.id);
        const selected = sessionStorage.getItem(storageKey);
        if (
          selected === job.id ||
          selected === `${jobOrganization ?? "personal"}:${job.id}`
        )
          sessionStorage.removeItem(storageKey);
      } catch {
        // The catalog can still open the imported repository.
      }
      if (!job.github) onImported(job.repository);
    }
  }, [job, onImported, storageKey]);

  function clearForm(original: ImportIntent | null = null) {
    if (requestedJob) {
      if (standalone)
        navigate(
          organizationId
            ? `/-/repositories/import?${new URLSearchParams({ organization: organizationId })}`
            : "/-/repositories/import",
        );
      else if (organizationPage) navigate(organizationPage);
    }
    setFrozen(null);
    setSource(original?.kind === "git" ? original.body.source : "");
    setOwner(
      original?.kind === "git"
        ? (original.body.owner ?? defaultOwner)
        : defaultOwner,
    );
    setName(original?.body.name ?? defaultName);
    setDescription(original?.body.description ?? "");
    setDefaultBranchOnly(
      original?.kind === "fork" ? original.body.default_branch_only : true,
    );
    setIncludeIssuesAndPulls(
      original?.kind === "git" && !!original.body.include_issues_and_pulls,
    );
    setMirror(original?.kind === "git" && !!original.body.mirror);
    setVisibility(
      original?.kind === "git" ? original.body.visibility : "private",
    );
    setProperties(structuredClone(original?.body.properties ?? {}));
    setToken("");
    setShowToken(false);
    setNameEdited(false);
    setJob(undefined);
    setError(undefined);
    setNotice(undefined);
    setSubmitting(false);
  }

  function reset() {
    if (!canStart) {
      if (organizationPage) navigate(organizationPage);
      else setOpen(false);
      return;
    }
    let original: ImportIntent | null = null;
    try {
      if (job?.state === "abandoned") {
        original = archiveAbandonedImport(
          intentKey,
          account,
          job,
          jobOrganization,
          fork?.id,
        );
        setAbandoned(original);
      } else if (job?.state === "succeeded") {
        clearImportIntent(intentKey, account, job.id, fork?.id);
      } else {
        throw new Error(
          "The original import must be recovered or authoritatively abandoned before reviewing a new import.",
        );
      }
      remember("");
    } catch (cause) {
      setError(
        cause instanceof Error
          ? cause.message
          : "The saved import record could not be checkpointed. Allow site storage, then retry.",
      );
      return;
    }
    clearForm(original);
  }

  const canCancel =
    canStart &&
    !!job &&
    job.state !== "succeeded" &&
    job.state !== "abandoned" &&
    !job.recovery;

  async function cancelImport() {
    if (!canCancel || !job || cancelling) return;
    const requestOwner = captureOwner();
    setCancelling(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const cancelled = await cancelGitImport(
        requestOwner,
        job.id,
        csrf,
        lifetime.current.signal,
        jobOrganization,
      );
      requestOwner.check();
      if (
        cancelled.state !== "abandoned" ||
        cancelled.resumable ||
        cancelled.id !== job.id
      ) {
        setJob(cancelled);
        return;
      }
      clearImportIntent(intentKey, account, cancelled.id, fork?.id);
      remember("");
      clearForm();
      setNotice(
        cancelled.message ||
          "Import cancelled; temporary artifacts cleaned up.",
      );
    } catch (failure) {
      if (isStaleRequest(failure) || !requestOwner.current()) return;
      setError(
        failure instanceof Error
          ? failure.message
          : `Could not cancel ${operation}`,
      );
      if (failure instanceof RequestFailure && failure.status === 409) {
        setStatusCheck((value) => value + 1);
      }
    } finally {
      if (requestOwner.current()) setCancelling(false);
    }
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const requestOwner = captureOwner();
    setNotice(undefined);
    if (job?.resumable) {
      if (!canStart || cancelling) return;
      setSubmitting(true);
      setError(undefined);
      try {
        const resumed = await resumeGitImport(
          requestOwner,
          job.id,
          token || undefined,
          csrf,
          lifetime.current.signal,
          jobOrganization,
        );
        requestOwner.check();
        setJob(resumed);
      } catch (failure) {
        if (isStaleRequest(failure) || !requestOwner.current()) return;
        setError(
          failure instanceof Error
            ? failure.message
            : `Could not resume ${operation}`,
        );
      } finally {
        if (requestOwner.current()) {
          setToken("");
          setShowToken(false);
          setSubmitting(false);
        }
      }
      return;
    }
    if (job || !canStart) return;
    if (frozen) {
      setSubmitting(true);
      try {
        saveImportIntent(intentKey, frozen);
        remember(frozen.body.request_id);
        const next =
          frozen.kind === "fork"
            ? await startRepositoryFork(
                requestOwner,
                frozen.source,
                frozen.body,
                csrf,
                lifetime.current.signal,
              )
            : await startGitImport(
                requestOwner,
                { ...frozen.body, token: token || undefined },
                csrf,
                lifetime.current.signal,
                frozen.organization,
              );
        requestOwner.check();
        setJob(next);
        setError(undefined);
      } catch (cause) {
        if (isStaleRequest(cause) || !requestOwner.current()) return;
        setError(
          cause instanceof Error
            ? cause.message
            : "The original import could not be recovered.",
        );
      } finally {
        if (requestOwner.current()) {
          setToken("");
          setShowToken(false);
          setSubmitting(false);
        }
      }
      return;
    }
    if (jobId) {
      setError(
        "The saved import identity still needs a confirmed status. Check its status before starting another import.",
      );
      return;
    }
    if (loadedIntent.error) {
      setError(loadedIntent.error);
      return;
    }
    if (jobOrganization && (!organizationDestination.data || incomplete))
      return;
    if (!fork && !selectedVisibility) return;
    const sourceValue = source.trim();
    const parsedName = parseGitRepository(sourceValue);
    const repositoryName = name.trim() || parsedName;
    if (!fork && (!sourceValue || !parseGitRepository(sourceValue))) {
      setError(
        "Enter a Git source URL or GitHub owner/name without embedded credentials or query parameters.",
      );
      return;
    }
    const destination = personal
      ? personalDestination.data?.owner
      : owner.trim();
    if ((!fork && !organizationId && !destination) || !repositoryName) {
      setError("Choose the Crab owner and repository name.");
      return;
    }
    setSubmitting(true);
    setError(undefined);
    setJob(undefined);
    const fields = {
      source: sourceValue,
      owner: organizationId ? undefined : destination,
      name: repositoryName.trim(),
      description: description.trim() || undefined,
      visibility: selectedVisibility ?? "private",
      ...(!fork && includeIssuesAndPulls && isGitHubRepository(sourceValue)
        ? { include_issues_and_pulls: true }
        : {}),
      ...(!fork && mirror ? { mirror: true } : {}),
      ...(jobOrganization && Object.keys(properties).length
        ? { properties }
        : {}),
    };
    const forkOptions = {
      destination: jobOrganization
        ? ("organization" as const)
        : ("personal" as const),
      ...(externalDestination ? { organization: externalDestination } : {}),
      default_branch_only: defaultBranchOnly,
    };
    const request_id = crypto.randomUUID();
    const captured: ImportIntent = fork
      ? {
          format: 1,
          account,
          kind: "fork",
          organization: jobOrganization,
          source: { id: fork.id, owner: fork.owner, name: fork.name },
          body: {
            request_id,
            name: fields.name,
            description: fields.description,
            ...forkOptions,
            ...(fields.properties ? { properties: fields.properties } : {}),
          },
        }
      : {
          format: 1,
          account,
          kind: "git",
          organization: organizationId,
          body: { ...fields, request_id },
        };
    try {
      // Neither provider credentials nor CSRF tokens enter this checkpoint.
      // Unknown outcomes retain its UUID and routing across reloads.
      saveImportIntent(intentKey, captured);
      setFrozen(captured);
      remember(request_id);
      const next =
        captured.kind === "fork"
          ? await startRepositoryFork(
              requestOwner,
              captured.source,
              captured.body,
              csrf,
              lifetime.current.signal,
            )
          : await startGitImport(
              requestOwner,
              { ...captured.body, token: token || undefined },
              csrf,
              lifetime.current.signal,
              captured.organization,
            );
      requestOwner.check();
      setJob(next);
    } catch (failure) {
      if (isStaleRequest(failure) || !requestOwner.current()) return;
      if (
        failure instanceof RequestFailure &&
        (failure.status === 400 ||
          failure.status === 403 ||
          failure.status === 422)
      ) {
        try {
          clearImportIntent(intentKey, account, request_id, fork?.id);
          remember("");
          setFrozen(null);
        } catch {
          // Retain the recovery checkpoint if browser storage fails.
        }
      }
      setError(
        failure instanceof Error
          ? failure.message
          : `Could not start ${operation}`,
      );
    } finally {
      if (requestOwner.current()) {
        setToken("");
        setShowToken(false);
        setSubmitting(false);
      }
    }
  }

  let unreadable: string | null = null;
  if (loadedIntent.error) {
    try {
      unreadable = sessionStorage.getItem(intentKey);
    } catch {
      /* Retain the error until browser storage can be read again. */
    }
  }
  const launcher = canStart ? (
    <Button
      variant="outline"
      size={fork ? "sm" : "default"}
      aria-label={fork ? "Fork repository" : undefined}
      onClick={() => setOpen(true)}
    >
      {fork ? (
        <RepoForkedIcon data-icon="inline-start" />
      ) : (
        <GitPullRequestIcon data-icon="inline-start" />
      )}
      {fork ? "Fork" : "Import from Git"}
    </Button>
  ) : null;
  const Title = fork ? DialogTitle : "h2";
  const RecoveryTitle = standalone ? "h2" : "h3";
  const Description = fork ? DialogDescription : "p";

  const running =
    job?.state === "queued" ||
    job?.state === "running" ||
    (!!jobId && !job && !error);
  const importedHref = job?.repository
    ? `/${encodeURIComponent(job.repository.owner)}/${encodeURIComponent(job.repository.name)}`
    : undefined;
  const fixedDestination =
    !!job || !!frozen || running || submitting || cancelling;
  const savedProperties = definitions.flatMap(({ id, name }) => {
    const value = job?.properties?.[id];
    return value === undefined ? [] : [{ id, name, value }];
  });
  const actions = (
    <div className="git-import-actions">
      {((jobId && !job && error) ||
        job?.resumable ||
        job?.recovery ||
        job?.state === "abandoned") && (
        <Button
          type="button"
          variant="outline"
          disabled={cancelling}
          onClick={() => {
            setJob(undefined);
            setError(undefined);
            setStatusCheck((value) => value + 1);
          }}
        >
          Check {operation} status
        </Button>
      )}
      {((!job && canStart) || running || (job?.resumable && canStart)) && (
        <Button
          type="submit"
          disabled={
            running ||
            submitting ||
            cancelling ||
            (!!jobId && !job && !frozen) ||
            (!!jobOrganization &&
              !job &&
              (!organizationDestination.data || incomplete)) ||
            (personal && !job && !personalDestination.data) ||
            (!forkJob && !selectedVisibility)
          }
        >
          {submitting || running
            ? forkJob
              ? "Creating fork…"
              : "Importing…"
            : job?.resumable
              ? forkJob
                ? "Resume fork"
                : job.state === "succeeded"
                  ? "Resume GitHub history"
                  : "Resume import"
              : frozen
                ? "Retry original import submission"
                : forkJob
                  ? "Create fork"
                  : "Start import"}
        </Button>
      )}
      {canCancel && (
        <Button
          type="button"
          variant="outline"
          onClick={() => void cancelImport()}
          disabled={cancelling}
        >
          {cancelling
            ? forkJob
              ? "Cancelling fork…"
              : "Cancelling import…"
            : forkJob
              ? "Cancel fork"
              : "Cancel import"}
        </Button>
      )}
      {(job?.state === "succeeded" ||
        job?.state === "abandoned" ||
        !canStart) &&
        !running && (
          <Button
            variant="outline"
            type="button"
            onClick={reset}
            disabled={submitting || cancelling}
          >
            {!canStart
              ? "Back to repositories"
              : job?.state === "abandoned"
                ? "Review a new import"
                : fork
                  ? "Start another fork"
                  : "Start another import"}
          </Button>
        )}
    </div>
  );
  const exportSubmission = frozen && (
    <Button asChild variant="ghost" className="w-fit">
      <a
        download="crab-import-recovery.json"
        href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(frozen))}`}
      >
        Export import submission
      </a>
    </Button>
  );
  const form = (
    <section
      className={standalone || fork ? "min-w-0" : "panel git-import"}
      aria-labelledby={
        standalone ? "import-repository-title" : "git-import-title"
      }
    >
      {!standalone && (
        <header className="flex flex-wrap items-start justify-between gap-3 border-b px-4 py-4 sm:px-6">
          <div>
            <Title id="git-import-title">
              {forkJob ? "Fork repository" : "Import from Git"}
            </Title>
            <Description className="mt-1 text-sm text-muted-foreground">
              {forkJob
                ? fork?.visibility === "public" || job?.visibility === "public"
                  ? "The fork is public and links to the source repository."
                  : "The fork stays private and keeps a link to the source repository."
                : "Copy branches, tags, and Git LFS files into your object storage."}
            </Description>
          </div>
          {!fork && (
            <Button
              variant="outline"
              aria-label="Close Git import"
              onClick={() => {
                setOpen(false);
                setToken("");
                setShowToken(false);
              }}
            >
              <XIcon data-icon="inline-start" />
              Close
            </Button>
          )}
        </header>
      )}
      <form
        className={
          standalone
            ? "@container mt-6 grid gap-5"
            : "@container grid gap-5 p-4 sm:p-6"
        }
        onSubmit={submit}
      >
        {frozen && !job && (
          <section
            aria-labelledby="git-import-recovery-title"
            className="grid gap-3 rounded-lg border bg-muted/30 p-3 text-sm"
          >
            <div>
              <RecoveryTitle
                id="git-import-recovery-title"
                className="m-0 text-base font-semibold"
              >
                Original import saved
              </RecoveryTitle>
              <p className="mt-1 text-muted-foreground">
                Check its status or retry the same request. Re-enter the source
                token if required.
              </p>
            </div>
            {error && (
              <Alert variant="destructive">
                <AlertIcon aria-hidden="true" />
                <AlertDescription className="wrap-anywhere">
                  {error}
                </AlertDescription>
              </Alert>
            )}
            <div className="flex flex-wrap items-center gap-2">
              {actions}
              {exportSubmission}
            </div>
          </section>
        )}
        {!forkJob && (
          <>
            <FieldSet>
              <FieldLegend>Source repository</FieldLegend>
              <Field>
                <FieldLabel htmlFor="git-import-source">
                  Git source <span aria-hidden="true">*</span>
                </FieldLabel>
                <InputGroup className="has-[:read-only]:bg-muted/40">
                  <InputGroupAddon align="inline-start">
                    <RepoCloneIcon aria-hidden="true" />
                  </InputGroupAddon>
                  <InputGroupInput
                    id="git-import-source"
                    required
                    value={job?.source ?? source}
                    onChange={(event) => {
                      const value = event.target.value;
                      setSource(value);
                      const parsedName = parseGitRepository(value);
                      if (!nameEdited && parsedName) setName(parsedName);
                    }}
                    placeholder="https://github.com/owner/repository.git"
                    autoComplete="url"
                    readOnly={fixedDestination}
                    aria-describedby="git-import-source-help"
                  />
                </InputGroup>
                <FieldDescription id="git-import-source-help">
                  Enter an HTTPS or SSH Git clone URL, or a GitHub{" "}
                  <code>owner/name</code>.
                </FieldDescription>
              </Field>
              {(!job || job.resumable) && (
                <Field>
                  <FieldLabel htmlFor="git-import-source-token">
                    Source token (optional, HTTPS private repos)
                  </FieldLabel>
                  <InputGroup>
                    <InputGroupAddon align="inline-start">
                      <KeyIcon aria-hidden="true" />
                    </InputGroupAddon>
                    <InputGroupInput
                      id="git-import-source-token"
                      type={showToken ? "text" : "password"}
                      value={token}
                      onChange={(event) => setToken(event.target.value)}
                      placeholder="Personal access token"
                      autoComplete="new-password"
                      disabled={running || submitting || cancelling}
                      aria-describedby="git-import-token-help"
                    />
                    <InputGroupAddon align="inline-end">
                      <InputGroupButton
                        type="button"
                        size="icon-xs"
                        aria-label={
                          showToken ? "Hide source token" : "Show source token"
                        }
                        aria-pressed={showToken}
                        disabled={running || submitting || cancelling}
                        onClick={() => setShowToken((value) => !value)}
                      >
                        {showToken ? (
                          <EyeClosedIcon aria-hidden="true" />
                        ) : (
                          <EyeIcon aria-hidden="true" />
                        )}
                      </InputGroupButton>
                    </InputGroupAddon>
                  </InputGroup>
                  <FieldDescription id="git-import-token-help">
                    {frozen || job?.resumable
                      ? "Re-enter a token if the source requires one."
                      : "Crab keeps the token on the server only for read-only mirror sync."}
                  </FieldDescription>
                </Field>
              )}
            </FieldSet>
            <FieldSeparator />
          </>
        )}
        <FieldSet>
          {!forkJob && <FieldLegend>Destination repository</FieldLegend>}
          <div className="grid items-end gap-3 @md:grid-cols-[fit-content(40%)_auto_minmax(0,1fr)] @md:gap-2">
            {fork && (
              <Field>
                <FieldLabel htmlFor="fork-owner">Owner</FieldLabel>
                <FieldSelect
                  id="fork-owner"
                  label="Fork owner"
                  value={forkDestination}
                  disabled={fixedDestination || !!jobId}
                  options={{
                    personal: "Personal",
                    ...(organization &&
                    (fork.can_fork_to_organization ||
                      jobOrganization === organization.id)
                      ? { [organization.id]: organization.name }
                      : {}),
                    ...(externalDestination
                      ? {
                          [externalDestination]:
                            externalName ?? "Other organization",
                        }
                      : {}),
                  }}
                  onValueChange={(value) => {
                    setForkDestination(value);
                    setChoosingOrganization(false);
                    setProperties({});
                    if (!nameEdited)
                      setName(
                        value === organizationId
                          ? `${fork.name}-fork`
                          : fork.name,
                      );
                  }}
                />
                {fork.can_fork_to_other_organizations &&
                  !fixedDestination &&
                  !jobId && (
                    <Button
                      type="button"
                      variant="outline"
                      size="sm"
                      className="self-start"
                      aria-expanded={choosingOrganization}
                      onClick={() => setChoosingOrganization((value) => !value)}
                    >
                      Choose another organization
                    </Button>
                  )}
                {choosingOrganization && !fixedDestination && !jobId && (
                  <OrganizationChoices
                    eligible={(entry) =>
                      (fork.visibility === "public"
                        ? entry.can_create_public
                        : entry.can_create_private) &&
                      entry.organization.id !== organizationId
                    }
                    select={({ organization: selected }) => {
                      setChosenOrganization(selected);
                      setForkDestination(selected.id);
                      setProperties({});
                      if (!nameEdited) setName(fork.name);
                      setChoosingOrganization(false);
                    }}
                  />
                )}
              </Field>
            )}
            {standalone && destinationPicker
              ? destinationPicker(fixedDestination || !!jobId, {
                  source,
                  name,
                  nameEdited,
                  includeIssuesAndPulls,
                  description,
                })
              : !forkJob && (
                  <Field>
                    <FieldLabel htmlFor="git-import-owner">
                      {organization
                        ? "Organization"
                        : personal
                          ? "Personal namespace"
                          : "Crab owner"}
                    </FieldLabel>
                    <Input
                      id="git-import-owner"
                      required
                      value={
                        organization?.name ??
                        job?.owner ??
                        (personal
                          ? (personalDestination.data?.owner ?? "")
                          : owner)
                      }
                      onChange={(event) => setOwner(event.target.value)}
                      placeholder={
                        personalDestination.loading
                          ? "Loading namespace…"
                          : undefined
                      }
                      autoComplete="organization"
                      disabled={!!organization || personal || fixedDestination}
                    />
                  </Field>
                )}
            <span
              className="hidden pb-1 text-xl leading-6 text-muted-foreground @md:block"
              aria-hidden="true"
            >
              /
            </span>
            <Field className="min-w-0">
              <FieldLabel htmlFor="import-repository-name">
                Repository name <span aria-hidden="true">*</span>
              </FieldLabel>
              <Input
                id="import-repository-name"
                required
                value={job?.name ?? name}
                onChange={(event) => {
                  setNameEdited(true);
                  setName(event.target.value);
                }}
                placeholder="repository"
                autoComplete="off"
                disabled={fixedDestination}
                aria-describedby={
                  !forkJob && !job ? "git-import-name-help" : undefined
                }
              />
            </Field>
          </div>
          {!forkJob && !job && (
            <FieldDescription id="git-import-name-help">
              Filled from the Git source until you edit it.
            </FieldDescription>
          )}
          {!job && (
            <Field>
              <FieldLabel htmlFor="git-import-description">
                Description (optional)
              </FieldLabel>
              <Input
                id="git-import-description"
                value={description}
                onChange={(event) => setDescription(event.target.value)}
                placeholder="Short description"
                disabled={fixedDestination}
              />
            </Field>
          )}
        </FieldSet>
        {!forkJob && <FieldSeparator />}
        {!forkJob &&
          (standalone ? (
            <VisibilityFieldSet
              idPrefix="import-repository"
              visibilities={visibilities}
              value={selectedVisibility}
              disabled={fixedDestination || !!jobId || !selectedVisibility}
              onChange={setVisibility}
            />
          ) : (
            <Field>
              <FieldLabel htmlFor="git-import-visibility">
                Visibility
              </FieldLabel>
              <FieldSelect
                id="git-import-visibility"
                label="Visibility"
                aria-describedby="git-import-visibility-help"
                value={selectedVisibility}
                disabled={fixedDestination || !!jobId || !selectedVisibility}
                options={visibilities.map((value) => ({
                  value,
                  label: visibilityLabels[value],
                }))}
                onValueChange={(value) => {
                  setVisibility(value === "public" ? "public" : "private");
                }}
              />
              <FieldDescription id="git-import-visibility-help">
                {selectedVisibility === "public"
                  ? "Anyone can view the imported code and commit history once setup finishes."
                  : "Only people with access can view the imported repository."}
              </FieldDescription>
            </Field>
          ))}
        {!forkJob && (
          <FieldSet>
            <FieldLegend variant="label">Import options</FieldLegend>
            {isGitHubRepository(job?.source ?? source) && (
              <Field orientation="horizontal" className="rounded-md border p-3">
                <Checkbox
                  id="git-import-github"
                  aria-describedby="git-import-github-help"
                  checked={job ? !!github : includeIssuesAndPulls}
                  disabled={fixedDestination}
                  onCheckedChange={(checked) =>
                    setIncludeIssuesAndPulls(checked === true)
                  }
                />
                <FieldContent>
                  <FieldLabel htmlFor="git-import-github">
                    Import GitHub issues and pull requests
                  </FieldLabel>
                  <FieldDescription id="git-import-github-help">
                    Open the repository as soon as Git is ready. Crab copies
                    issues, pull requests, labels, assignees, comments and
                    submitted reviews once in the background. GitHub approvals
                    do not count toward Crab merge requirements.
                    {selectedVisibility === "public" &&
                      " Imported issues and pull requests will be public."}
                  </FieldDescription>
                </FieldContent>
              </Field>
            )}
            <div className="rounded-md border p-3">
              <Field orientation="horizontal">
                <Checkbox
                  id="git-import-mirror"
                  aria-describedby="git-import-mirror-help"
                  checked={job ? (job.mirror ?? false) : mirror}
                  disabled={fixedDestination}
                  onCheckedChange={(checked) => setMirror(checked === true)}
                />
                <FieldContent>
                  <FieldLabel htmlFor="git-import-mirror" className="gap-1.5">
                    <SyncIcon
                      aria-hidden="true"
                      className="text-muted-foreground"
                    />
                    Keep as a read-only mirror
                  </FieldLabel>
                  <FieldDescription id="git-import-mirror-help">
                    Syncs branches and tags every 15 minutes. Pushes and browser
                    edits are blocked.
                  </FieldDescription>
                </FieldContent>
              </Field>
            </div>
          </FieldSet>
        )}
        {forkJob && (
          <Field orientation="horizontal">
            <Checkbox
              id="fork-default-branch-only"
              aria-describedby="fork-default-branch-only-help"
              checked={
                job ? (job.default_branch_only ?? false) : defaultBranchOnly
              }
              disabled={fixedDestination}
              onCheckedChange={(checked) =>
                setDefaultBranchOnly(checked === true)
              }
            />
            <FieldContent>
              <FieldLabel htmlFor="fork-default-branch-only">
                Copy only the default branch
              </FieldLabel>
              <FieldDescription id="fork-default-branch-only-help">
                Clear this option to copy all branches and tags.
              </FieldDescription>
            </FieldContent>
          </Field>
        )}
        {!job && (
          <RepositoryPropertyFields
            definitions={definitions}
            values={properties}
            onChange={setProperties}
            disabled={fixedDestination}
          />
        )}
        {savedProperties.length > 0 && (
          <dl className="grid gap-2 rounded-md border p-3 text-sm wrap-anywhere">
            {savedProperties.map(({ id, name, value }) => (
              <div key={id} className="grid gap-0.5">
                <dt className="font-medium">{name}</dt>
                <dd>{display(value)}</dd>
              </div>
            ))}
          </dl>
        )}
        {personalDestination.error && !job && (
          <div className="git-import-feedback error" role="alert">
            <span>{personalDestination.error}</span>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={personalDestination.retry}
            >
              Retry namespace lookup
            </Button>
          </div>
        )}
        {organizationDestination.error && !job && (
          <div className="git-import-feedback error" role="alert">
            <span>{organizationDestination.error}</span>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={organizationDestination.retry}
            >
              Reload destination settings
            </Button>
          </div>
        )}
        {job && exportSubmission}
        {abandoned && (
          <div className="git-import-feedback" role="status">
            <span>
              The abandoned original is retained locally. Its server job and
              data were not deleted.
            </span>
            <code>{abandoned.body.request_id}</code>
            <a
              href={
                abandoned.organization
                  ? `/-/organizations/${encodeURIComponent(abandoned.organization)}?tab=repositories&import=${encodeURIComponent(abandoned.body.request_id)}`
                  : `/api/imports/git/${encodeURIComponent(abandoned.body.request_id)}`
              }
              target="_blank"
              rel="noreferrer"
            >
              {abandoned.organization
                ? "Original import status"
                : "Original import status (JSON evidence)"}
            </a>
            <Button asChild variant="ghost">
              <a
                download="crab-abandoned-import.json"
                href={`data:application/json;charset=utf-8,${encodeURIComponent(JSON.stringify(abandoned))}`}
              >
                Export abandoned submission
              </a>
            </Button>
            <Button
              type="button"
              variant="ghost"
              onClick={() => {
                try {
                  discardAbandonedImport(
                    intentKey,
                    account,
                    abandoned,
                    fork?.id,
                  );
                  setAbandoned(null);
                } catch (cause) {
                  setError(
                    cause instanceof Error
                      ? cause.message
                      : "The retained local copy could not be discarded.",
                  );
                }
              }}
            >
              Discard abandoned local copy
            </Button>
          </div>
        )}
        {unreadable !== null && (
          <Button asChild variant="ghost">
            <a
              download="crab-unrecognized-import.json"
              href={`data:application/json;charset=utf-8,${encodeURIComponent(unreadable)}`}
            >
              Export unrecognized import record
            </a>
          </Button>
        )}
        {error && (!frozen || job) && (
          <div className="git-import-feedback error" role="alert">
            <AlertIcon aria-hidden="true" />
            <span className="wrap-anywhere">{error}</span>
          </div>
        )}
        {notice && !job && !error && (
          <div className="git-import-feedback" role="status">
            <CheckCircleFillIcon aria-hidden="true" />
            <span className="wrap-anywhere">{notice}</span>
          </div>
        )}
        {!!jobId && !job && !error && (
          <div className="git-import-feedback" role="status">
            <Spinner /> Checking {operation} progress…
          </div>
        )}
        {job && (
          <div
            className={`git-import-feedback git-import-${job.state}`}
            role="status"
            aria-live="polite"
          >
            {running ? (
              <Spinner />
            ) : job.state === "succeeded" ? (
              <CheckCircleFillIcon aria-hidden="true" />
            ) : (
              <AlertIcon aria-hidden="true" />
            )}
            <span>{job.message}</span>
            {github && job.state === "succeeded" && (
              <span>
                {importingHistory
                  ? "Importing GitHub history"
                  : github.state === "succeeded"
                    ? "GitHub import complete"
                    : "GitHub import paused"}
                {" · "}
                {github.issues} issues, {github.pulls} pull requests,{" "}
                {github.labels} labels, {github.assignments} assignments,{" "}
                {github.comments} comments, {github.reviews} reviews.{" "}
                {importingHistory &&
                  github.stage === "reviews" &&
                  `Checked ${github.reviewed_pulls} of ${github.pulls} pull requests for reviews. `}
                {github.skipped > 0 && `${github.skipped} items skipped. `}
                {github.message}
              </span>
            )}
            {job.recovery && (
              <span>
                This job needs offline operator inspection. Keep its original
                submission and status link; source tokens must be re-entered.
              </span>
            )}
            <code>
              {jobOrganization ? (destinationName ?? job.owner) : job.owner}/
              {job.name}
            </code>
            {github && importedHref && (
              <Link
                href={`/-/repositories/import?${new URLSearchParams({ ...(jobOrganization ? { organization: jobOrganization } : {}), import: job.id })}`}
                className="git-import-result"
              >
                Import status link
              </Link>
            )}
            {jobOrganization && organizationPage && !importedHref && (
              <Link
                href={
                  standalone
                    ? `/-/repositories/import?${new URLSearchParams({ organization: jobOrganization!, import: job.id })}`
                    : `${organizationPage}&import=${encodeURIComponent(job.id)}`
                }
                className="git-import-result"
              >
                {forkJob ? "Fork status link" : "Import status link"}
              </Link>
            )}
            {importedHref && (
              <Link href={importedHref} className="git-import-result">
                <RepoIcon aria-hidden="true" /> Open repository
              </Link>
            )}
          </div>
        )}
        {(!frozen || job) && <div className="border-t pt-4">{actions}</div>}
      </form>
    </section>
  );
  return standalone ? (
    form
  ) : fork ? (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) setToken("");
        setShowToken(false);
      }}
    >
      <DialogTrigger asChild>{launcher}</DialogTrigger>
      <DialogContent className="max-h-[90dvh] overflow-y-auto p-0 sm:max-w-2xl">
        {form}
      </DialogContent>
    </Dialog>
  ) : open ? (
    form
  ) : (
    launcher
  );
}
