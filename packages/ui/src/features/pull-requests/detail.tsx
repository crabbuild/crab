import { PullCommands } from "./commands";
import { useItemTitle } from "@/features/repository/open-items";
import {
  ConversationLockControl,
  ConversationLockStatus,
  useConversationLock,
} from "@/components/discussion/conversation/lock";
import { mergeMethod } from "./merge-methods";
import { useRef, useCallback, useEffect, useState } from "react";
import { OverlayVisibility } from "@/components/ui/use-overlay-state";
import { useSubmission } from "@/components/discussion/hooks";
import { Author } from "@/components/discussion/author";
import { RelativeTime } from "@/components/discussion/time";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { PullChecks } from "./candidate-checks";
import { waitingForChecks } from "./required-checks";
import { ChangeBase } from "./change-base";
import { useBranchPreview } from "./branch-update";
import { EditPullRequest } from "./edit";
import type { CodeThemes } from "@/lib/code-theme";
import { DiscussionMetadata } from "@/components/discussion/metadata";
import { repoHref, repositoryRoute } from "@/lib/repository-route";
import { Link } from "@/components/navigation/link";
import { Result, RequestWidget } from "@/components/request/result";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import {
  ChangeComparison,
  usePullComparison,
} from "@/features/repository/diff";
import { short } from "@/lib/format";
import {
  CheckIcon,
  ChecklistIcon,
  CommentIcon,
  CopyIcon,
  FileDiffIcon,
  GitCommitIcon,
  GitPullRequestClosedIcon,
  GitPullRequestIcon,
  LinkIcon,
} from "@primer/octicons-react";
import { Layers, PanelRightCloseIcon, PanelRightOpenIcon } from "lucide-react";
import { StackSwitcher } from "./stack-switcher";
import { PullStack, usePullStack } from "./stack-tree";

import { PullActionBar } from "./action-bar";

import { PullDatasets } from "../repository/datasets/comparison";
import { PullCommits } from "./commits";
import { PullCodeOwners } from "./codeowners";
import { PullConversation } from "./conversation";
import { useCommentSubmission } from "@/components/discussion/conversation/compose";
import type { PullRequest } from "./model";
import { branch, pullIcons, pullStatus } from "./presentation";
import { PullReadinessControl } from "./readiness";
import { ReviewChanges, type ReviewDraft } from "./reviews/form";
import { PendingComments, usePendingReview } from "./reviews/pending";
import { Reviewers } from "./reviews/reviewers";
import { PullReviewThreads } from "./reviews/threads";
import { LinkedReviewThread } from "./reviews/thread-card";
import { SuggestionCommit, useSuggestionBatch } from "./reviews/suggestion";

const pullBadgeVariants = {
  open: "success",
  closed: "destructive",
  merged: "info",
  draft: "secondary",
} as const;

function PullBadge({ pull }: { pull: PullRequest }) {
  const status = pullStatus(pull);
  const Icon = pullIcons[status];
  return (
    <Badge
      variant={pullBadgeVariants[status]}
      aria-live="polite"
      className="pull-state h-6 px-2.5"
    >
      <Icon aria-hidden="true" />
      {status[0].toUpperCase() + status.slice(1)}
    </Badge>
  );
}

function PublicPullFiles({
  repo,
  pull,
  theme,
  codeThemes,
  onFilesCount,
}: {
  repo: Repository;
  pull: PullRequest;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
  onFilesCount?: (count: number) => void;
}) {
  const comparison = usePullComparison(repo, pull.base_oid, pull.head_oid);
  return (
    <ChangeComparison
      state={comparison}
      repo={repo}
      theme={theme}
      codeThemes={codeThemes}
      fullScreen
      onCount={onFilesCount}
    />
  );
}

export function PullDetail({
  repo,
  number,
  url,
  csrf,
  account,
  theme,
  codeThemes,
}: {
  repo: Repository;
  number: number;
  url: URL;
  csrf: string;
  account: string | null;
  theme: "light" | "dark";
  codeThemes: CodeThemes;
}) {
  const conversationLock = useConversationLock();
  const reviewButton = useRef<HTMLButtonElement>(null);
  const [reviewDraft, setReviewDraft] = useState<ReviewDraft>();
  const [mergeJumpTick, setMergeJumpTick] = useState(0);
  const [inspecting, setInspecting] = useState(false);
  const [reviewProgress, setReviewProgress] = useState<string>();
  const [filesCount, setFilesCount] = useState<number>();
  const [commitsCount, setCommitsCount] = useState<string>();
  const [showDescriptionPanel, setShowDescriptionPanel] = useState(false);
  const [copiedLink, setCopiedLink] = useState(false);
  const [copiedBranch, setCopiedBranch] = useState(false);
  const mode = url.searchParams.get("stack");
  const stackMode = mode === "1" || mode === "compact" ? mode : undefined;
  const reviewSubmission = useSubmission();
  useEffect(() => {
    setFilesCount(undefined);
    setCommitsCount(undefined);
    setShowDescriptionPanel(false);
  }, [repo.id, number]);
  // Draft and submission identity outlive tab changes and metadata refreshes.
  const comment = useCommentSubmission(repo, `pulls/${number}`, csrf);
  const path = endpoint(repo, `pulls/${number}`);
  const publicReader = repo.public_read_only === true;
  const route = repositoryRoute(url);
  const requestedTab = route?.pullTab;
  const tab =
    requestedTab === "commits" ||
    requestedTab === "files" ||
    (requestedTab === "checks" && !publicReader)
      ? requestedTab
      : "conversation";
  const pull = useRequest<PullRequest>(
    path,
    repo.id,
    undefined,
    !repo.archived &&
      !publicReader &&
      (tab === "conversation" || tab === "checks")
      ? {
          interval: (data) =>
            data.state !== "open"
              ? null
              : data.merge_pending ||
                  waitingForChecks(data.merge_requirements.checks)
                ? 5_000
                : tab === "checks"
                  ? 10_000
                  : 15_000,
        }
      : undefined,
  );
  const [current, setCurrent] = useState<PullRequest>();
  const [epoch, setEpoch] = useState(0);
  const accept = useCallback((incoming: PullRequest) => {
    setCurrent((old) =>
      old && old.version > incoming.version ? old : incoming,
    );
  }, []);
  useEffect(() => {
    if (pull.unavailable) setCurrent(undefined);
    else if (pull.data) accept(pull.data);
  }, [pull.data, pull.unavailable, accept]);
  function refresh() {
    pull.retry();
    conversationLock?.refresh();
    setEpoch((value) => value + 1);
  }
  const data = pull.unavailable ? undefined : (current ?? pull.data);
  const canShowStack = data?.state === "open" && !!data.head_ref;
  const stack = usePullStack(
    repo,
    stackMode && canShowStack ? data : undefined,
  );
  const comparison = {
    ...useBranchPreview(repo, publicReader ? undefined : data),
    stackParent: stack.parent,
  };
  useItemTitle(data?.title);
  const suggestions = useSuggestionBatch(repo, number, data, csrf, account);
  const thread = Number(url.searchParams.get("thread"));
  const reply = Number(url.searchParams.get("reply"));
  const unresolvedOnly = url.searchParams.get("threads") === "unresolved";
  const linkedThread =
    !publicReader &&
    tab === "files" &&
    Number.isSafeInteger(thread) &&
    thread > 0;
  const pendingReview = usePendingReview(
    repo,
    number,
    csrf,
    !publicReader && tab === "files" && !linkedThread,
  );
  const [visitedConversation, setVisitedConversation] = useState(
    tab === "conversation",
  );
  useEffect(() => {
    if (tab === "conversation") setVisitedConversation(true);
  }, [tab]);
  const requestedCheck = Number(url.searchParams.get("check"));
  const selectedCheck =
    Number.isSafeInteger(requestedCheck) && requestedCheck > 0
      ? requestedCheck
      : undefined;
  const requestedCheckBefore = Number(url.searchParams.get("check_before"));
  const checkBefore =
    Number.isSafeInteger(requestedCheckBefore) && requestedCheckBefore > 0
      ? requestedCheckBefore
      : undefined;
  if (!data)
    return (
      <section className="pulls-page pull-detail">
        <Result state={pull}>{() => null}</Result>
      </section>
    );
  const reviewRevision = `${data.version}:${data.head_oid}`;
  const checksCount = data.merge_requirements.checks.length;
  const canShowDescriptionDrawer =
    !inspecting &&
    tab === "files" &&
    !publicReader &&
    !linkedThread &&
    data.branches_available;
  async function copyText(value: string, setFlag: (next: boolean) => void) {
    try {
      await navigator.clipboard?.writeText(value);
      setFlag(true);
      window.setTimeout(() => setFlag(false), 2000);
    } catch {
      // Clipboard may be unavailable outside secure contexts.
    }
  }
  const reviewers = !publicReader && (
    <Reviewers
      repo={repo}
      pull={number}
      csrf={csrf}
      onSaved={refresh}
      revision={`${reviewRevision}:${data.merge_requirements.approvals}:${data.merge_requirements.changes_requested}:${data.can_manage}:${epoch}`}
    />
  );
  const jumpToMerge = () => setMergeJumpTick((value) => value + 1);
  const showStack =
    stackMode === "1" ||
    (stackMode === "compact" &&
      !stack.nodes.length &&
      !!(stack.state.error || stack.state.data));
  function toggleStack() {
    const next = new URL(url);
    if (!showStack) next.searchParams.set("stack", "1");
    else if (stack.nodes.length) next.searchParams.set("stack", "compact");
    else next.searchParams.delete("stack");
    navigate(next.pathname + next.search + next.hash, true);
  }
  const pullRoute = { view: "pulls", pull: String(number), stack: stackMode };
  const reviewDisabled =
    pull.loading ||
    Boolean(pull.error) ||
    conversationLock?.lock?.can_post === false;
  const reviewAction =
    tab === "files" &&
    !inspecting &&
    !publicReader &&
    (reviewDraft?.attempt ||
      (data.branches_available && data.state === "open" && !repo.archived)) ? (
      <ReviewChanges
        triggerRef={reviewButton}
        progress={reviewProgress}
        repo={repo}
        pull={data}
        csrf={csrf}
        refresh={refresh}
        disabled={reviewDisabled}
        draft={reviewDraft}
        onDraft={setReviewDraft}
        submission={reviewSubmission}
        pendingReview={pendingReview}
      />
    ) : null;
  return (
    <section
      className={
        tab === "files"
          ? "pulls-page pull-detail pull-detail-wide"
          : "pulls-page pull-detail"
      }
    >
      <RequestWidget timing={pull.timing} label="Pull request">
        <>
          {pull.error && (
            <Alert variant="destructive">
              <AlertDescription>
                <p>{pull.error}</p>
                <Button variant="outline" onClick={refresh}>
                  Reload pull request
                </Button>
              </AlertDescription>
            </Alert>
          )}
          <div className="pull-header-shell">
            <header className="pull-title">
              <div className="pull-title-row">
                <PullBadge pull={data} />
                <h2>
                  {data.title} <span className="muted">#{data.number}</span>
                </h2>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  className="pull-context-copy"
                  aria-label="Copy pull request link"
                  title={copiedLink ? "Link copied" : "Copy pull request link"}
                  onClick={() =>
                    void copyText(window.location.href, setCopiedLink)
                  }
                >
                  {copiedLink ? (
                    <CheckIcon aria-hidden="true" />
                  ) : (
                    <CopyIcon aria-hidden="true" />
                  )}
                </Button>
                <EditPullRequest
                  repo={repo}
                  pull={data}
                  csrf={csrf}
                  accept={accept}
                  compact
                />
              </div>
              <div className="pull-summary">
                {stack.nodes.length > 0 ? (
                  <StackSwitcher
                    repo={repo}
                    nodes={stack.nodes}
                    current={number}
                    partial={!!stack.state.data?.partial}
                    tab={tab}
                  />
                ) : (
                  canShowStack &&
                  stackMode &&
                  stack.state.loading && (
                    <span
                      role="status"
                      className="inline-flex h-7 w-44 items-center gap-2 text-xs"
                    >
                      <Layers className="size-4" aria-hidden="true" /> Loading
                      stack…
                    </span>
                  )
                )}
                {data.merge ? (
                  <span>
                    <strong>
                      <Author author={data.merge.author} />
                    </strong>{" "}
                    {mergeMethod(data.merge.method).completion}{" "}
                    <code>{short(data.merge.commit_oid)}</code> on{" "}
                    <code>{branch(data.base_ref)}</code>{" "}
                    <RelativeTime value={data.merged_at} />
                  </span>
                ) : (
                  <span>
                    <strong>
                      <Author author={data.author} />
                    </strong>{" "}
                    opened <RelativeTime value={data.created_at} /> · merging{" "}
                    {!data.head_ref ? (
                      "from an unavailable source branch"
                    ) : data.head_repository ? (
                      <>
                        <Link
                          href={repoHref(data.head_repository, {
                            rev: data.head_ref,
                          })}
                        >
                          <code>
                            {data.head_repository.owner}/
                            {data.head_repository.name}:{branch(data.head_ref)}
                          </code>
                        </Link>
                      </>
                    ) : (
                      <code>{branch(data.head_ref)}</code>
                    )}{" "}
                    into <code>{branch(data.base_ref)}</code>
                  </span>
                )}
                {!data.merge && data.head_ref && (
                  <span className="inline-flex items-center gap-1 text-xs">
                    <GitCommitIcon
                      size={14}
                      className="shrink-0"
                      aria-hidden="true"
                    />
                    <code title={data.head_oid}>{short(data.head_oid)}</code>
                  </span>
                )}
                {data.head_ref && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    className="pull-copy-branch"
                    aria-label="Copy head branch name"
                    title={
                      copiedBranch
                        ? "Copied branch name"
                        : `Copy ${branch(data.head_ref)}`
                    }
                    onClick={() =>
                      void copyText(branch(data.head_ref), setCopiedBranch)
                    }
                  >
                    {copiedBranch ? (
                      <CheckIcon aria-hidden="true" />
                    ) : (
                      <CopyIcon aria-hidden="true" />
                    )}
                  </Button>
                )}
                <div className="pull-branch-actions">
                  {!publicReader && (
                    <PullCommands
                      repo={repo}
                      route={pullRoute}
                      stack={showStack}
                      onStack={canShowStack ? toggleStack : undefined}
                      onReview={
                        reviewAction &&
                        (reviewDraft?.attempt ||
                          (!reviewDisabled &&
                            pendingReview.ready &&
                            !pendingReview.pending))
                          ? () => reviewButton.current?.click()
                          : undefined
                      }
                      onMerge={jumpToMerge}
                    />
                  )}
                  {data.can_change_base && !repo.archived && (
                    <ChangeBase
                      repo={repo}
                      pull={data}
                      csrf={csrf}
                      theme={theme}
                      codeThemes={codeThemes}
                      refresh={refresh}
                    />
                  )}
                  {canShowStack && (
                    <Button
                      variant="outline"
                      size="sm"
                      aria-expanded={showStack}
                      onClick={toggleStack}
                    >
                      <Layers data-icon="inline-start" />
                      {showStack ? "Hide stack" : "View stack"}
                    </Button>
                  )}
                </div>
              </div>
              {canShowStack && stackMode && (
                <div hidden={!showStack}>
                  <PullStack
                    tab={tab}
                    stack={stack}
                    repo={repo}
                    pull={data}
                    comparison={comparison}
                    onMerge={tab === "conversation" ? jumpToMerge : undefined}
                    refresh={pull.retry}
                  />
                </div>
              )}
            </header>
            <ConversationLockStatus />
            <nav className="pull-tabs" aria-label="Pull request">
              <Link
                className={tab === "conversation" ? "active" : ""}
                aria-current={tab === "conversation" ? "page" : undefined}
                href={repoHref(repo, pullRoute)}
              >
                <CommentIcon aria-hidden="true" /> Conversation
              </Link>
              <Link
                className={tab === "commits" ? "active" : ""}
                aria-current={tab === "commits" ? "page" : undefined}
                href={repoHref(repo, {
                  ...pullRoute,
                  pull_tab: "commits",
                })}
              >
                <GitCommitIcon aria-hidden="true" /> Commits
                {commitsCount !== undefined && (
                  <span className="pull-tab-count" aria-hidden="true">
                    {commitsCount}
                  </span>
                )}
              </Link>
              {!publicReader && (
                <Link
                  className={tab === "checks" ? "active" : ""}
                  aria-current={tab === "checks" ? "page" : undefined}
                  href={repoHref(repo, {
                    ...pullRoute,
                    pull_tab: "checks",
                  })}
                >
                  <ChecklistIcon aria-hidden="true" /> Checks
                  {checksCount > 0 && (
                    <span className="pull-tab-count" aria-hidden="true">
                      {checksCount}
                    </span>
                  )}
                </Link>
              )}
              <Link
                className={tab === "files" ? "active" : ""}
                aria-current={tab === "files" ? "page" : undefined}
                href={repoHref(repo, {
                  ...pullRoute,
                  pull_tab: "files",
                })}
              >
                <FileDiffIcon aria-hidden="true" /> Files changed
                {filesCount !== undefined && (
                  <span className="pull-tab-count" aria-hidden="true">
                    {filesCount}
                  </span>
                )}
              </Link>
            </nav>
          </div>
          {!publicReader && (
            <PullActionBar
              pull={data}
              repo={repo}
              comparison={comparison}
              tab={tab}
              onJumpToMerge={jumpToMerge}
            >
              {canShowDescriptionDrawer &&
                repo.agent_review_context &&
                data.state === "open" &&
                !data.head_repository &&
                data.head_ref &&
                data.head_oid &&
                data.base_oid && (
                  <Button asChild size="sm" variant="outline">
                    <Link
                      href={repoHref(repo, {
                        view: "agents",
                        from_comparison: String(data.number),
                        from_branch: data.head_ref,
                        at: data.head_oid,
                        review_base: data.base_oid,
                      })}
                    >
                      Ask about changes
                    </Link>
                  </Button>
                )}
              {canShowDescriptionDrawer && (
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  aria-pressed={showDescriptionPanel}
                  aria-label="Toggle pull request description panel"
                  onClick={() => setShowDescriptionPanel((open) => !open)}
                >
                  {showDescriptionPanel ? (
                    <PanelRightCloseIcon aria-hidden="true" />
                  ) : (
                    <PanelRightOpenIcon aria-hidden="true" />
                  )}
                  <span>Description</span>
                </Button>
              )}
              {inspecting && tab === "files" && (
                <Badge variant="secondary">Read-only comparison</Badge>
              )}
              {reviewAction}
            </PullActionBar>
          )}
          {tab !== "checks" && data.branches_available && (
            <PullDatasets
              csrf={csrf}
              key={data.base_oid + data.head_oid}
              before={{ repo, rev: data.base_oid }}
              after={{ repo: data.head_repository ?? repo, rev: data.head_oid }}
            />
          )}
          {tab !== "checks" && !data.branches_available && (
            <div className="notice error">
              {publicReader
                ? "The source comparison is unavailable in this public view."
                : "One of this pull request’s branches no longer exists. The original commit IDs remain recorded, but the live comparison is unavailable."}
            </div>
          )}
          {tab === "checks" ? (
            <PullChecks
              key={`${repo.id}:${number}`}
              repo={repo}
              pull={data}
              csrf={csrf}
              selected={selectedCheck}
              before={checkBefore}
              showCandidate={url.searchParams.get("candidate") === "1"}
              onMerged={(merged) => {
                setCurrent(merged);
                refresh();
              }}
            />
          ) : tab === "commits" ? (
            data.branches_available || data.merge ? (
              <PullCommits
                repo={repo}
                pull={data}
                url={url}
                selected={route?.pullCommit}
                theme={theme}
                codeThemes={codeThemes}
                onCount={setCommitsCount}
              />
            ) : null
          ) : linkedThread ? (
            <LinkedReviewThread
              key={`${thread}:${reply}`}
              repo={repo}
              pull={data}
              csrf={csrf}
              number={thread}
              refresh={refresh}
              suggestions={suggestions}
              reply={
                Number.isSafeInteger(reply) && reply > 0 ? reply : undefined
              }
            />
          ) : tab === "files" && publicReader ? (
            data.branches_available && (
              <PublicPullFiles
                repo={repo}
                pull={data}
                theme={theme}
                codeThemes={codeThemes}
                onFilesCount={setFilesCount}
              />
            )
          ) : tab === "files" ? (
            (() => {
              const pendingComments = (
                <PendingComments
                  repo={repo}
                  review={pendingReview}
                  head={data.head_oid}
                  canEdit={data.branches_available && data.state === "open"}
                  canDiscard={!repo.archived}
                  busy={!!reviewDraft?.attempt}
                />
              );
              return (
                <>
                  {data.branches_available && (
                    <div className="pull-files-notice">
                      <PullCodeOwners repo={repo} pull={data} />
                    </div>
                  )}
                  {data.branches_available ? (
                    <PullReviewThreads
                      key={unresolvedOnly ? "unresolved" : "all"}
                      unresolvedOnly={unresolvedOnly}
                      repo={repo}
                      pull={data}
                      csrf={csrf}
                      theme={theme}
                      codeThemes={codeThemes}
                      refresh={refresh}
                      pendingReview={pendingReview}
                      submittingReview={!!reviewDraft?.attempt}
                      suggestions={suggestions}
                      pendingComments={pendingComments}
                      onFilesCount={setFilesCount}
                      onProgress={setReviewProgress}
                      onInspect={setInspecting}
                      showDescriptionPanel={showDescriptionPanel}
                      onCloseDescriptionPanel={() =>
                        setShowDescriptionPanel(false)
                      }
                    />
                  ) : (
                    <div className="pull-files-notice">
                      {pendingComments}
                      <SuggestionCommit
                        suggestions={suggestions}
                        branch={branch(data.head_ref)}
                        onSaved={refresh}
                      />
                    </div>
                  )}
                </>
              );
            })()
          ) : null}
          {/* Keep drafts and pending writes mounted; hide portals with their panel. */}
          {(tab === "conversation" || visitedConversation) && (
            <OverlayVisibility value={tab === "conversation"}>
              <div hidden={tab !== "conversation"}>
                <div className="discussion-detail-layout">
                  <PullConversation
                    comparison={comparison}
                    comment={comment}
                    active={tab === "conversation"}
                    refreshing={pull.loading || Boolean(pull.error)}
                    revision={String(epoch)}
                    reviewRevision={reviewRevision}
                    repo={repo}
                    pull={data}
                    csrf={csrf}
                    refresh={refresh}
                    suggestions={suggestions}
                    mergeJumpTick={mergeJumpTick}
                  />
                  <DiscussionMetadata
                    repo={repo}
                    assignees={data.assignees}
                    labels={data.labels}
                    canAssign={data.can_assign && !repo.archived}
                    canLabel={data.can_label && !repo.archived}
                    version={data.version}
                    path={`pulls/${number}`}
                    csrf={csrf}
                    onSaved={refresh}
                    allowIssueClosure={data.state !== "merged"}
                    reviewers={reviewers}
                  >
                    {!publicReader && (
                      <section
                        className="metadata-section pull-sidebar-actions"
                        aria-label="Pull request actions"
                      >
                        {data.can_manage &&
                          data.state === "open" &&
                          !data.draft &&
                          !data.merge_pending &&
                          !repo.archived && (
                            <PullReadinessControl
                              variant="sidebar"
                              repo={repo}
                              pull={data}
                              csrf={csrf}
                              onSaved={refresh}
                            />
                          )}
                        {data.can_manage &&
                          data.state !== "merged" &&
                          !repo.archived && (
                            <Button
                              type="button"
                              variant="ghost"
                              size="lg"
                              className={
                                data.state === "open"
                                  ? "pull-sidebar-action pull-sidebar-action-danger"
                                  : "pull-sidebar-action"
                              }
                              disabled={
                                pull.loading ||
                                (data.state === "closed" &&
                                  !data.branches_available) ||
                                comment.pending ||
                                Boolean(comment.intent) ||
                                comment.conflict
                              }
                              onClick={() =>
                                void comment
                                  .submitState(
                                    {
                                      version: data.version,
                                      state:
                                        data.state === "open"
                                          ? "closed"
                                          : "open",
                                    },
                                    "omit",
                                  )
                                  .then((saved) => {
                                    if (saved?.stateChanged) refresh();
                                  })
                              }
                            >
                              {data.state === "open" ? (
                                <GitPullRequestClosedIcon aria-hidden="true" />
                              ) : (
                                <GitPullRequestIcon aria-hidden="true" />
                              )}
                              {data.state === "open"
                                ? "Close pull request"
                                : "Reopen pull request"}
                            </Button>
                          )}
                        <ConversationLockControl
                          variant="sidebar"
                          repo={repo}
                          target={`pulls/${number}`}
                          csrf={csrf}
                          onChanged={() => setEpoch((value) => value + 1)}
                        />
                        <Button
                          type="button"
                          variant="ghost"
                          size="lg"
                          className="pull-sidebar-action"
                          onClick={() =>
                            void copyText(window.location.href, setCopiedLink)
                          }
                        >
                          {copiedLink ? (
                            <CheckIcon aria-hidden="true" />
                          ) : (
                            <LinkIcon aria-hidden="true" />
                          )}
                          {copiedLink
                            ? "Link copied"
                            : "Copy pull request link"}
                        </Button>
                      </section>
                    )}
                  </DiscussionMetadata>
                </div>
              </div>
            </OverlayVisibility>
          )}
        </>
      </RequestWidget>
    </section>
  );
}
