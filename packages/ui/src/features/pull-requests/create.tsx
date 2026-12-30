import {
  isSamplePull,
  recordStep,
  useWalkthrough,
} from "@/features/home/playground-progress";
import { FieldSelect } from "@/components/ui/field-select";
import { RecoveryDetails } from "@/components/request/recovery-panel";
import { Result } from "@/components/request/result";
import { CreationForm } from "@/components/discussion/create/form";
import {
  selection,
  type MetadataDraft,
} from "@/components/discussion/create/metadata";
import type {
  ComparisonLink,
  Draft,
} from "@/components/discussion/create/storage";
import { useCreateSubmission } from "@/components/discussion/create/submission";
import {
  DropdownMenu,
  DropdownMenuTrigger,
  DropdownMenuContent,
  DropdownMenuLabel,
  DropdownMenuGroup,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
} from "@/components/ui/dropdown-menu";
import { Field, FieldLabel } from "@/components/ui/field";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  ArrowLeftRightIcon,
  ChevronDownIcon,
  FilesIcon,
  GitPullRequestDraftIcon,
  GitPullRequestIcon,
} from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import {
  ChangeComparison,
  usePullComparison,
} from "@/features/repository/diff";
import {
  endpoint,
  navigate,
  useRequest,
  type Refs,
  type Repository,
} from "@/lib/api";
import { short } from "@/lib/format";
import { ChangeBreakdown } from "@/features/repository/diff/breakdown";
import type { CodeThemes } from "@/lib/code-theme";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import {
  ArrowLeftIcon,
  GitBranchIcon,
  GitMergeIcon,
} from "@primer/octicons-react";
import { useEffect, useRef } from "react";

import type { PullRequest } from "./model";
import { CreationRecoveryNotice } from "@/components/discussion/create/recovery-notice";
import { branch } from "./presentation";
import { HeadForkPicker } from "./head-fork-picker";
import { PullTemplatePicker, type PullTemplates } from "./templates";

type Comparison = Pick<
  NonNullable<Draft["pull"]>,
  "sourceRepository" | "base" | "fork" | "heads"
>;

function branchTitle(head: string) {
  const words = branch(head).split("/").pop()?.replace(/[-_]+/g, " ").trim();
  if (!words) return;
  const title = words[0].toUpperCase() + words.slice(1);
  return title.length <= 256 ? title : undefined;
}

export function NewPull({
  repo,
  refs,
  url,
  csrf,
  theme,
  codeThemes,
  fork,
}: {
  repo: Repository;
  refs: Refs;
  url: URL;
  csrf: string;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  fork?: { repo: Repository; refs: Refs; requestedHead?: string };
}) {
  const branches = refs.refs.filter((ref) =>
    ref.name.startsWith("refs/heads/"),
  );
  const route = repositoryRoute(url);
  const stackBase =
    !fork && !route?.base ? url.searchParams.get("stack_base") : null;
  const requestedBase = stackBase || route?.base;
  const initialBase = requestedBase
    ? (branches.find(
        (ref) =>
          ref.name === requestedBase ||
          (!stackBase && branch(ref.name) === requestedBase),
      )?.name ?? "")
    : (refs.head?.name ?? branches[0]?.name ?? "");
  // A stacked comparison has a known base only. Wait for an explicit
  // source instead of comparing the default branch back into this PR.
  const initialHead = stackBase
    ? ""
    : (fork?.requestedHead ??
      route?.head ??
      (fork
        ? (fork.refs.head?.name ??
          fork.refs.refs.find((ref) => ref.name.startsWith("refs/heads/"))
            ?.name ??
          "")
        : (branches.find((ref) => ref.name !== initialBase)?.name ??
          initialBase)));
  const link: ComparisonLink | undefined = fork
    ? {
        source: fork.repo.id,
        head: fork.requestedHead && branch(fork.requestedHead),
      }
    : stackBase
      ? { base: stackBase }
      : route?.base && route.head
        ? { base: branch(route.base), head: branch(route.head) }
        : undefined;
  // The history entry keeps branches that were picked only to compare. Reload and
  // Back show them again, and the link still opens on its own branches.
  const picked: Comparison | undefined = history.state?.comparison;
  const run = useWalkthrough();
  const creation = useCreateSubmission<PullRequest>({
    repo,
    kind: "pulls",
    csrf,
    initial: {
      title: (url.searchParams.get("title") ?? "").slice(0, 256),
      body: "",
      metadata: { labels: [], assignees: [], milestone: null },
      pull: {
        link,
        sourceRepository: fork?.repo.id ?? repo.id,
        origin: fork
          ? { id: fork.repo.id, owner: fork.repo.owner, name: fork.repo.name }
          : undefined,
        base: initialBase,
        fork: null,
        heads: {
          [fork?.repo.id ?? repo.id]: initialHead,
        },
        description: url.searchParams.get("body"),
        draft: false,
        ...picked,
      },
    },
    onCreated: (created) => {
      const sample = run?.id === repo.id && isSamplePull(created);
      if (sample && run) recordStep(run, "pull", created.number);
      navigate(
        repoHref(repo, {
          view: "pulls",
          pull: String(created.number),
          stack: stackBase && created.base_ref === stackBase ? "1" : undefined,
        }),
        sample,
      );
    },
  });
  const { title, metadata } = creation.draft;
  const pullDraft = creation.draft.pull!;
  const { draft, heads: selectedHeads } = pullDraft;
  const base = creation.attempt?.base_ref ?? pullDraft.base;
  const selectedFork = pullDraft.fork ?? undefined;
  const description = pullDraft.description ?? undefined;
  const patchPull = (
    update:
      | Partial<typeof pullDraft>
      | ((value: typeof pullDraft) => Partial<typeof pullDraft>),
  ) =>
    creation.updateDraft(
      (current) => {
        const pull = current.pull!;
        const patch = typeof update === "function" ? update(pull) : update;
        return { ...current, pull: { ...pull, ...patch } };
      },
      { startsDraft: false },
    );
  const compare = (change: Partial<Comparison>) => {
    const { sourceRepository, base, fork, heads } = { ...pullDraft, ...change };
    const comparison: Comparison = { sourceRepository, base, fork, heads };
    patchPull({ ...comparison, expected: undefined });
    history.replaceState({ ...history.state, comparison }, "");
  };
  const setTitle = (title: string) =>
    creation.updateDraft((current) => ({ ...current, title }));
  const setDescription = (body: string, options?: { startsDraft: boolean }) =>
    creation.updateDraft(
      (current) => ({
        ...current,
        body,
        pull: { ...current.pull!, description: body },
      }),
      options,
    );
  const setDraft = (draft: boolean) =>
    creation.updateDraft((current) => ({
      ...current,
      pull: { ...current.pull!, draft },
    }));
  const setMetadata = (metadata: MetadataDraft) =>
    creation.updateDraft((current) => ({ ...current, metadata }));
  const forkRefs = useRequest<Refs>(
    selectedFork ? endpoint(selectedFork, "refs") : null,
    selectedFork?.id,
  );
  const headRepo = selectedFork ?? fork?.repo ?? repo;
  const isFork = headRepo.id !== repo.id;
  const headRefs = selectedFork ? forkRefs.data : (fork?.refs ?? refs);
  const headBranches =
    headRefs?.refs.filter((ref) => ref.name.startsWith("refs/heads/")) ?? [];
  const selectedHead =
    selectedHeads[headRepo.id] ??
    (selectedFork ? undefined : (fork?.requestedHead ?? route?.head));
  const head =
    creation.attempt?.head_ref ??
    (selectedHead !== undefined
      ? (headBranches.find(
          (ref) =>
            ref.name === selectedHead || branch(ref.name) === selectedHead,
        )?.name ?? "")
      : isFork
        ? (headRefs?.head?.name ?? headBranches[0]?.name ?? "")
        : (branches.find((ref) => ref.name !== initialBase)?.name ??
          initialBase));
  useEffect(() => {
    if (
      !creation.locked &&
      selectedFork &&
      headRefs &&
      selectedHeads[headRepo.id] === undefined
    )
      patchPull((current) =>
        current.heads[headRepo.id] === undefined
          ? { heads: { ...current.heads, [headRepo.id]: head } }
          : {},
      );
  }, [selectedFork?.id, headRefs, creation.locked, head]);
  const contextMatches = pullDraft.sourceRepository === headRepo.id;
  const canCreate =
    contextMatches &&
    (!isFork ||
      ((selectedFork !== undefined || fork?.repo.access === "write") &&
        !repo.public_read_only &&
        !repo.archived));
  const comparable = Boolean(base && head && (isFork || base !== head));
  const comparison = usePullComparison(
    headRepo,
    base,
    comparable ? head : "",
    isFork ? repo.id : undefined,
  );
  const preview = comparison.data;
  const latestExpected = preview && {
    base_oid: preview.base_tip,
    head_oid: preview.commit,
  };
  const comparisonChanged = Boolean(
    latestExpected &&
    pullDraft.expected &&
    (latestExpected.base_oid !== pullDraft.expected.base_oid ||
      latestExpected.head_oid !== pullDraft.expected.head_oid),
  );
  const canSubmit = Boolean(
    preview && preview.base !== preview.commit && !comparisonChanged,
  );
  useEffect(() => {
    if (!creation.locked && latestExpected && !pullDraft.expected)
      patchPull((current) =>
        current.expected ? {} : { expected: latestExpected },
      );
  }, [preview?.base_tip, preview?.commit, creation.locked, pullDraft.expected]);
  const openComparison = useRequest<{ pull_number: number | null }>(
    canCreate && comparable
      ? endpoint(repo, "pulls/open-comparison", {
          base_ref: base,
          head_ref: head,
          head_repository: isFork ? headRepo.id : undefined,
        })
      : null,
    repo.id,
  );
  const existingPull =
    creation.recovering || creation.pending
      ? undefined
      : (creation.existingPull ??
        openComparison.data?.pull_number ??
        undefined);
  const requestedTemplate = url.searchParams.get("template");
  const templates = useRequest<PullTemplates>(
    canCreate && comparable ? endpoint(repo, "pulls/templates") : null,
    repo.id,
  );
  const initialTemplate = requestedTemplate
    ? templates.data?.items.find((item) => item.file === requestedTemplate)
    : templates.data?.default;
  const body = description ?? initialTemplate?.body ?? "";
  const awaitingDescription = description === undefined && templates.loading;
  useEffect(() => {
    if (!creation.locked && description === undefined && templates.data)
      setDescription(initialTemplate?.body ?? "", { startsDraft: false });
  }, [templates.data, description, creation.locked]);
  const attempt = creation.attempt;
  const diff = useRef<HTMLDivElement>(null);
  const compose = useRef<HTMLHeadingElement>(null);
  const showForm =
    (canCreate || creation.locked) &&
    (!isFork || canSubmit || comparisonChanged || creation.locked);
  const hasDiff = preview && preview.changes.length > 0;
  const ModeIcon = draft ? GitPullRequestDraftIcon : GitPullRequestIcon;
  return (
    <section className="pulls-page pull-compose">
      {fork ? (
        <Link href={repoHref(headRepo)}>← Back to fork</Link>
      ) : (
        <Link href={repoHref(repo, { view: "pulls" })}>← Back to pulls</Link>
      )}
      {comparisonChanged && !creation.locked && (
        <div className="notice" role="status">
          <p>
            The comparison changed since this draft was saved. Review the
            current diff before choosing these new commits.
          </p>
          <Button
            type="button"
            variant="outline"
            onClick={() => {
              if (latestExpected) patchPull({ expected: latestExpected });
            }}
          >
            Use reviewed comparison
          </Button>
        </div>
      )}
      {!contextMatches && (
        <p className="notice error" role="alert">
          The draft belongs to a different head repository. Export it or reopen
          the original comparison before submitting.
        </p>
      )}
      <div className="mt-4 mb-3 flex flex-wrap items-center gap-3">
        <h2 className="font-semibold tracking-tight">
          {attempt
            ? "Saved comparison"
            : fork
              ? "Compare with upstream"
              : "Compare changes"}
        </h2>
        {!attempt &&
          !fork &&
          repo.organization_id &&
          !repo.forked_from &&
          !repo.public_read_only && (
            <HeadForkPicker
              repo={repo}
              selected={selectedFork}
              disabled={creation.locked}
              onSelect={(fork) =>
                compare({
                  fork: fork ?? null,
                  sourceRepository: fork?.id ?? repo.id,
                })
              }
            />
          )}
      </div>
      <CreationRecoveryNotice recovery={creation} />
      {attempt ? (
        <div className="grid gap-3 rounded-lg border bg-muted/30 px-4 py-3 text-sm">
          <div
            className="flex flex-wrap items-center gap-x-3 gap-y-2"
            role="status"
          >
            <span className="flex min-w-0 items-center gap-1.5">
              <GitBranchIcon
                aria-hidden="true"
                className="shrink-0 text-muted-foreground"
              />
              <span className="text-muted-foreground">Base</span>
              <code className="font-medium wrap-anywhere">
                {branch(attempt.base_ref ?? "")}
              </code>
            </span>
            <ArrowLeftIcon
              aria-hidden="true"
              className="hidden shrink-0 text-muted-foreground sm:block"
            />
            <span className="flex min-w-0 items-center gap-1.5">
              <span className="text-muted-foreground">Head</span>
              <code className="font-medium wrap-anywhere">
                {branch(attempt.head_ref ?? "")}
              </code>
            </span>
          </div>
          <div className="border-t pt-1">
            <RecoveryDetails
              label="Comparison details"
              values={[
                ["Base ref", attempt.base_ref ?? ""],
                ["Head ref", attempt.head_ref ?? ""],
                ["Head repository ID", attempt.head_repository ?? repo.id],
                ...(attempt.expected
                  ? ([
                      ["Base commit", attempt.expected.base_oid],
                      ["Head commit", attempt.expected.head_oid],
                    ] as const)
                  : []),
              ]}
            />
          </div>
        </div>
      ) : (
        <div className="panel mb-5">
          <div className="compare-picker">
            <GitMergeIcon size={20} />
            <Field orientation="horizontal" className="w-auto gap-2">
              <FieldLabel htmlFor="pull-base">
                {isFork ? "Upstream branch" : "base:"}
              </FieldLabel>
              <FieldSelect
                id="pull-base"
                disabled={creation.locked}
                value={base}
                onValueChange={(base) => compare({ base })}
                options={[
                  ...(!base ? [{ value: "", label: "Choose a branch" }] : []),
                  ...branches.map((ref) => ({
                    value: ref.name,
                    label: (
                      <>
                        {isFork && `${repo.name}:`}
                        {branch(ref.name)}
                      </>
                    ),
                  })),
                ]}
              />
              {preview && (
                <code className="oid" title={preview.base_tip}>
                  {short(preview.base_tip)}
                </code>
              )}
            </Field>
            {isFork ? (
              <ArrowLeftIcon aria-hidden="true" />
            ) : (
              <Button
                variant="outline"
                size="icon-sm"
                aria-label="Swap base and compare branches"
                title="Swap base and compare branches"
                disabled={creation.locked || !comparable}
                onClick={() =>
                  compare({
                    base: head,
                    heads: { ...selectedHeads, [headRepo.id]: base },
                  })
                }
              >
                <ArrowLeftRightIcon />
              </Button>
            )}
            <Field orientation="horizontal" className="w-auto gap-2">
              <FieldLabel htmlFor={isFork ? "fork-compare-head" : "pull-head"}>
                {isFork ? "Fork branch" : "compare:"}
              </FieldLabel>
              <FieldSelect
                id={isFork ? "fork-compare-head" : "pull-head"}
                disabled={creation.locked || !headRefs}
                value={head}
                onValueChange={(head) =>
                  compare({ heads: { ...selectedHeads, [headRepo.id]: head } })
                }
                options={[
                  ...(!head ? [{ value: "", label: "Choose a branch" }] : []),
                  ...headBranches.map((ref) => ({
                    value: ref.name,
                    label: (
                      <>
                        {isFork && `${headRepo.name}:`}
                        {branch(ref.name)}
                      </>
                    ),
                  })),
                ]}
              />
              {preview && (
                <code className="oid" title={preview.commit}>
                  {short(preview.commit)}
                </code>
              )}
            </Field>
          </div>
          {preview && preview.base !== preview.commit && (
            <div className="flex flex-wrap items-center justify-between gap-2 border-t px-4 py-2 text-sm">
              <div className="flex flex-wrap items-center gap-2" role="status">
                <FilesIcon
                  aria-hidden="true"
                  className="size-4 text-muted-foreground"
                />
                <strong>
                  {preview.changes.length}{" "}
                  {preview.changes.length === 1 ? "file" : "files"} changed
                </strong>
                <ChangeBreakdown changes={preview.changes} />
              </div>
              {hasDiff && (
                <Button
                  variant="outline"
                  size="sm"
                  onClick={() => {
                    diff.current?.focus({ preventScroll: true });
                    diff.current?.scrollIntoView({ block: "start" });
                  }}
                >
                  Review diff <ArrowDownIcon />
                </Button>
              )}
            </div>
          )}
        </div>
      )}
      {selectedFork && !headRefs ? (
        <Result state={forkRefs} timingLabel="Fork references">
          {() => null}
        </Result>
      ) : !creation.locked && !isFork && branches.length < 2 ? (
        <div className="notice">
          <h3>Two branches are required</h3>
          <p>Push another branch before creating a pull request.</p>
        </div>
      ) : stackBase && base && selectedHead === "" ? (
        <div className="notice" role="status">
          <h3>Choose a branch to compare</h3>
          <p>
            Select the branch that builds on <code>{branch(base)}</code>.
          </p>
        </div>
      ) : !base || !head ? (
        <div className="notice" role="status">
          <h3>A branch in this comparison is unavailable</h3>
          <p>Choose an available base and head branch to continue.</p>
        </div>
      ) : !comparable ? (
        <div className="notice">
          <h3>Choose branches with different commits</h3>
          <p>The head branch currently has no commit difference to review.</p>
        </div>
      ) : (
        <>
          {preview && preview.base === preview.commit && (
            <p className="notice" role="status">
              The head branch has no commits to propose.
            </p>
          )}
          {existingPull && (
            <div className="notice flex flex-wrap items-center gap-2">
              {!creation.existingPull && (
                <p role="status">
                  A pull request is already open for these branches.
                </p>
              )}
              <Button asChild variant="outline" size="sm">
                <Link
                  href={repoHref(repo, {
                    view: "pulls",
                    pull: String(existingPull),
                    stack: stackBase === base ? "1" : undefined,
                    repository_id: repo.id,
                  })}
                >
                  View pull request #{existingPull}
                </Link>
              </Button>
              {!creation.locked && (
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  onClick={openComparison.retry}
                >
                  Check again
                </Button>
              )}
            </div>
          )}
          {showForm && (
            <>
              <div className="flex flex-wrap items-center justify-between gap-2">
                <h3
                  ref={compose}
                  tabIndex={-1}
                  className="m-0 scroll-mt-6 font-semibold"
                >
                  {creation.recovering
                    ? "Review saved submission"
                    : isFork
                      ? `Open a pull request in ${repo.name}`
                      : "Open a pull request"}
                </h3>
                {!creation.locked && (
                  <DropdownMenu>
                    <DropdownMenuTrigger asChild>
                      <Button
                        variant="outline"
                        aria-label="Choose pull request mode"
                        aria-description={draft ? "Draft" : "Ready for review"}
                      >
                        <ModeIcon
                          className={
                            draft ? "text-muted-foreground" : "text-success"
                          }
                        />
                        {draft ? "Draft" : "Ready for review"}
                        <ChevronDownIcon />
                      </Button>
                    </DropdownMenuTrigger>
                    <DropdownMenuContent align="end">
                      <DropdownMenuLabel>Pull request mode</DropdownMenuLabel>
                      <DropdownMenuGroup>
                        <DropdownMenuRadioGroup
                          value={draft ? "draft" : "ready"}
                          onValueChange={(value) => setDraft(value === "draft")}
                        >
                          <DropdownMenuRadioItem value="ready">
                            Create pull request
                          </DropdownMenuRadioItem>
                          <DropdownMenuRadioItem value="draft">
                            Create draft pull request
                          </DropdownMenuRadioItem>
                        </DropdownMenuRadioGroup>
                      </DropdownMenuGroup>
                    </DropdownMenuContent>
                  </DropdownMenu>
                )}
              </div>
              <CreationForm
                attachmentDraft={creation.attachments}
                repo={repo}
                title={title}
                suggestedTitle={
                  canSubmit && !existingPull ? branchTitle(head) : undefined
                }
                body={body}
                onTitle={setTitle}
                onBody={setDescription}
                descriptionBefore={
                  awaitingDescription ? (
                    <p className="muted text-sm" role="status">
                      Loading pull request templates…
                    </p>
                  ) : templates.error ? (
                    <div className="flex flex-wrap items-center gap-2 text-sm">
                      <p className="muted">
                        Pull request templates are unavailable.
                      </p>
                      <Button
                        type="button"
                        size="sm"
                        variant="outline"
                        onClick={templates.retry}
                        disabled={creation.locked}
                      >
                        Retry templates
                      </Button>
                    </div>
                  ) : (
                    templates.data && (
                      <PullTemplatePicker
                        catalog={templates.data}
                        initialTemplate={initialTemplate}
                        missingTemplate={Boolean(
                          requestedTemplate && !initialTemplate,
                        )}
                        body={body}
                        onApply={setDescription}
                        disabled={creation.locked}
                      />
                    )
                  )
                }
                descriptionHint={
                  <>
                    Use <code>Fixes #123</code> to close a repository issue when
                    this pull request merges into the default branch.
                  </>
                }
                metadata={metadata}
                onMetadata={setMetadata}
                disabled={creation.locked}
                error={creation.error}
                recovering={creation.recovering}
                rejected={creation.rejected}
                onReview={() => {
                  creation.review();
                  comparison.retry();
                  openComparison.retry();
                }}
                onSubmit={(event) => {
                  event.preventDefault();
                  if (
                    (!canSubmit || awaitingDescription || existingPull) &&
                    !creation.recovering
                  )
                    return;
                  setDescription(body);
                  const input = {
                    title,
                    body,
                    draft,
                    base_ref: base,
                    head_ref: head,
                    head_repository: isFork ? headRepo.id : undefined,
                    expected: pullDraft.expected ?? latestExpected,
                    metadata: selection(metadata),
                  };
                  void creation.submit(input);
                }}
              >
                <Button
                  type="submit"
                  className={
                    !draft && !creation.locked ? "pull-review-cta" : undefined
                  }
                  disabled={
                    creation.pending ||
                    creation.rejected ||
                    !title.trim() ||
                    awaitingDescription ||
                    Boolean(existingPull) ||
                    (!canSubmit && !creation.recovering)
                  }
                >
                  {creation.pending
                    ? "Creating…"
                    : creation.recovering
                      ? "Retry original submission"
                      : draft
                        ? "Create draft pull request"
                        : "Create pull request"}
                </Button>
              </CreationForm>
            </>
          )}
          {isFork && !canCreate && (
            <p className="notice" role="status">
              {repo.archived
                ? "The upstream repository is archived."
                : repo.public_read_only
                  ? "Repository access is required to open a pull request."
                  : "Write access to the fork is required to open a pull request."}
            </p>
          )}
          <div
            ref={diff}
            tabIndex={-1}
            className="scroll-mt-4 rounded-lg"
            role="group"
            aria-label="Proposed changes"
          >
            <ChangeComparison
              reviewControls={
                showForm &&
                !attempt &&
                hasDiff && (
                  <Button
                    size="sm"
                    variant="outline"
                    onClick={() => {
                      compose.current?.focus({ preventScroll: true });
                      compose.current?.scrollIntoView({ block: "start" });
                    }}
                  >
                    <ArrowUpIcon />
                    Back to form
                  </Button>
                )
              }
              state={comparison}
              repo={headRepo}
              theme={theme}
              codeThemes={codeThemes}
            />
          </div>
        </>
      )}
    </section>
  );
}
