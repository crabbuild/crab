import { useItemTitle } from "@/features/repository/open-items";
import { Input } from "@/components/ui/input";
import { EditHistory } from "@/components/discussion/conversation/edit-history";
import {
  ConversationLockControl,
  useConversationLock,
} from "@/components/discussion/conversation/lock";
import { SubIssues } from "@/features/projects/discussion";
import { Author } from "@/components/discussion/author";
import { Reactions } from "@/components/discussion/reactions";
import { repoHref } from "@/lib/repository-route";
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";

import { endpoint, useRequest, type Repository } from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { ConflictReview, useMutation } from "@/components/discussion/mutations";

import { DiscussionMetadata } from "@/components/discussion/metadata";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { useReturnFocus } from "@/components/discussion/hooks";

import type { AgentCapabilities } from "@/lib/contracts";
import type { Issue, IssueTransfer } from "./model";
import { timestamp } from "@/components/discussion/time";
import { IssueSummary } from "./summary";
import { Comments } from "./comments";
import { PinIssue } from "./pins";
import { IssueDependencies } from "./dependencies";
import { IssueTypeControl } from "./type";
import { IssueMove } from "./move-issue";

export function IssueDetail({
  repo,
  number,
  csrf,
}: {
  repo: Repository;
  number: number;
  csrf: string;
}) {
  const conversationLock = useConversationLock();
  const resource = useRequest<Issue | IssueTransfer>(
    endpoint(repo, `issues/${number}`),
  );
  const capabilities = useRequest<AgentCapabilities>(
    repo.agent_enabled && !repo.archived
      ? endpoint(repo, "agents/capabilities")
      : null,
    repo.id,
  );
  const [issue, setIssue] = useState<Issue>();
  const [editing, setEditing] = useState(false);
  const [hierarchyRefresh, setHierarchyRefresh] = useState(0);
  const [metadataEpoch, setMetadataEpoch] = useState(0);
  const mutation = useMutation(csrf, repo);
  const editTrigger = useReturnFocus<HTMLButtonElement>(editing);
  // A delayed state/edit response must not replace a newer metadata refresh.
  const accept = useCallback((incoming: Issue) => {
    setIssue((old) => (old && old.version > incoming.version ? old : incoming));
  }, []);
  const response = resource.data;
  const loaded = response && !("transfer" in response) ? response : undefined;
  useItemTitle(
    resource.unavailable || !loaded ? undefined : (issue ?? loaded).title,
  );
  const transfer =
    response && "transfer" in response ? response.transfer : null;
  const destination =
    transfer?.state === "ready"
      ? repoHref(transfer.repository, {
          view: "issues",
          issue: String(transfer.number),
          repository_id: transfer.repository.id,
        })
      : undefined;
  useEffect(() => {
    if (loaded) accept(loaded);
  }, [loaded, accept]);
  useEffect(() => {
    if (destination)
      window.location.replace(destination + window.location.hash);
  }, [destination]);
  const refresh = resource.retry;
  useEffect(() => {
    if (transfer?.state !== "pending" || resource.loading) return;
    const timer = window.setTimeout(refresh, 1500);
    return () => window.clearTimeout(timer);
  }, [refresh, resource.loading, transfer?.state]);
  const sections = [
    [
      "Description",
      ".discussion-main > .discussion-card, .discussion-main > .discussion-compose",
    ],
    ...(!repo.public_read_only ? [["Hierarchy", ".project-sub-issues"]] : []),
    ["Activity", ".issue-comments"],
    ["Details", ".discussion-detail-metadata"],
  ];
  const back = (
    <Link
      href={repoHref(repo, { view: "issues" })}
      onClick={(event) => {
        if (
          history.state?.issueOrigin !== repo.id ||
          event.button ||
          event.ctrlKey ||
          event.metaKey ||
          event.shiftKey ||
          event.altKey
        )
          return;
        event.preventDefault();
        history.back();
      }}
    >
      ← Back to issues
    </Link>
  );
  if (transfer) {
    return (
      <section className="issues-page issue-detail">
        {back}
        <p className="notice" role="status">
          {transfer.state === "ready"
            ? "Opening the transferred issue…"
            : transfer.state === "pending"
              ? "This issue is being transferred."
              : "This issue was transferred to a repository you can’t access."}
        </p>
        {transfer.state === "pending" && (
          <Button
            variant="outline"
            onClick={resource.retry}
            aria-busy={resource.loading}
          >
            Refresh
          </Button>
        )}
      </section>
    );
  }
  const current = issue ?? loaded;
  if (!current || resource.unavailable)
    return <Result state={resource}>{() => null}</Result>;
  const canEdit = current.can_edit && !repo.archived && !repo.public_read_only;
  async function saveTasks(body: string) {
    if (!current || !canEdit || resource.loading || mutation.pending) return;
    const updated = await mutation.run<Issue>(
      endpoint(repo, `issues/${number}`),
      "PATCH",
      { version: current.version, body },
    );
    if (updated) accept(updated);
  }
  return (
    <section className="issues-page issue-detail">
      {back}
      <div className="issue-title-row">
        <h2>
          {current.title} <span className="muted">#{current.number}</span>
        </h2>
        <div className="discussion-actions">
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              mutation.reset();
              resource.retry();
              conversationLock?.refresh();
              setHierarchyRefresh((epoch) => epoch + 1);
            }}
            aria-busy={resource.loading}
          >
            Refresh
          </Button>
          {canEdit && (
            <Button
              variant="outline"
              ref={editTrigger}
              size="sm"
              disabled={mutation.pending || editing}
              onClick={() => setEditing(true)}
            >
              Edit issue
            </Button>
          )}
        </div>
      </div>
      <IssueSummary current={current} />
      {resource.error && (
        <p className="notice error" role="alert">
          {resource.error}
        </p>
      )}
      <ConversationLockControl
        repo={repo}
        target={`issues/${number}`}
        csrf={csrf}
        onChanged={() => setMetadataEpoch((value) => value + 1)}
      />
      <nav
        aria-label="Issue sections"
        className="sticky top-0 z-10 mb-4 flex min-w-0 items-center gap-1 overflow-x-auto border-b bg-background py-1"
      >
        <span
          className="mr-auto hidden min-w-0 truncate pr-4 text-sm font-medium lg:block"
          aria-hidden="true"
        >
          <span className="text-muted-foreground">#{current.number}</span>{" "}
          {current.title}
        </span>
        {sections.map(([label, selector]) => (
          <Button
            key={label}
            size="xs"
            variant="ghost"
            onClick={(event) => {
              const section = event.currentTarget
                .closest(".issue-detail")
                ?.querySelector<HTMLElement>(selector);
              if (!section) return;
              section.tabIndex = -1;
              section.focus({ preventScroll: true });
              section.scrollIntoView({ block: "start" });
            }}
          >
            {label}
          </Button>
        ))}
      </nav>
      <div className="discussion-detail-layout [&_.discussion-main>*]:scroll-mt-14 [&>aside]:scroll-mt-14">
        <div className="discussion-main">
          {editing ? (
            <EditIssue
              key={current.number}
              issue={current}
              repo={repo}
              csrf={csrf}
              onCancel={() => setEditing(false)}
              onReviewed={accept}
              onSaved={(issue) => {
                accept(issue);
                setEditing(false);
              }}
            />
          ) : (
            <article className="discussion-card panel">
              <header>
                <strong>
                  <Author author={current.author} />
                </strong>
                <time dateTime={new Date(current.created_at).toISOString()}>
                  {timestamp(current.created_at)}
                </time>
                {current.has_edit_history && (
                  <EditHistory
                    repo={repo}
                    csrf={csrf}
                    target={`issues/${number}`}
                  />
                )}
              </header>
              <DiscussionMarkdown
                tasks={{
                  save: canEdit ? saveTasks : undefined,
                  pending:
                    mutation.pending || resource.loading || mutation.conflict,
                }}
              >
                {current.body}
              </DiscussionMarkdown>
              <Failure message={mutation.error} />
              {mutation.conflict && (
                <p role="status">Refresh this issue before updating tasks.</p>
              )}
              <Reactions
                repo={repo}
                target={`issues/${number}`}
                summary={current.reactions}
                csrf={csrf}
              />
            </article>
          )}
          <SubIssues repo={repo} issue={current} refresh={hierarchyRefresh}>
            <Comments
              repo={repo}
              issue={current}
              version={`${current.version}:${metadataEpoch}`}
              csrf={csrf}
              disabled={editing || mutation.pending}
              refreshing={resource.loading}
              onChanged={resource.retry}
            />
          </SubIssues>
        </div>
        <DiscussionMetadata
          repo={repo}
          assignees={current.assignees}
          labels={current.labels}
          canAssign={current.can_assign && !repo.archived}
          canLabel={current.can_label && !repo.archived}
          version={current.version}
          path={`issues/${number}`}
          csrf={csrf}
          onSaved={() => {
            resource.retry();
            setMetadataEpoch((value) => value + 1);
          }}
        >
          {!repo.archived &&
          current.issue_types?.length &&
          current.issue_type_version !== undefined ? (
            <section className="metadata-section">
              <IssueTypeControl
                key={`${current.issue_type_version}:${current.issue_type?.id ?? ""}:${current.issue_types.map((type) => type.id).join(",")}`}
                repo={repo}
                csrf={csrf}
                number={number}
                version={current.issue_type_version}
                type={current.issue_type}
                types={current.issue_types}
                refresh={resource.retry}
              />
            </section>
          ) : null}
          {!repo.public_read_only && (
            <IssueDependencies
              repo={repo}
              csrf={csrf}
              issue={number}
              blocked={current.blocked}
              title={current.title}
              state={current.state}
              onChanged={() => {
                setMetadataEpoch((value) => value + 1);
                resource.retry();
              }}
            />
          )}
          {(!repo.public_read_only ||
            (current.can_transfer && !repo.archived)) && (
            <section
              className="metadata-section pull-sidebar-actions"
              aria-label="Issue actions"
            >
              {!repo.public_read_only && (
                <PinIssue
                  repo={repo}
                  csrf={csrf}
                  number={number}
                  onChanged={() => {
                    // Pinning changes the conversation, not the issue record. A source
                    // refresh would activate unrelated close/reopen focus recovery.
                    setMetadataEpoch((value) => value + 1);
                  }}
                />
              )}
              {capabilities.data?.model_execution &&
                ["ask", "develop"].map((mode) =>
                  mode === "ask" ||
                  capabilities.data?.profiles.some(
                    (p) => p.model_execution && p.tools.includes("edit_files"),
                  ) ? (
                    <Button key={mode} asChild variant="outline" size="sm">
                      <Link
                        href={repoHref(repo, {
                          view: "agents",
                          from_issue: String(number),
                          issue_version: String(current.version),
                          mode,
                        })}
                      >
                        {mode === "ask"
                          ? "Ask Crab Agent"
                          : "Implement with Agent"}
                      </Link>
                    </Button>
                  ) : null,
                )}
              {current.can_transfer && !repo.archived && (
                <IssueMove
                  repo={repo}
                  csrf={csrf}
                  issue={current}
                  onAccepted={() => {
                    setIssue(undefined);
                    resource.retry();
                  }}
                />
              )}
            </section>
          )}
        </DiscussionMetadata>
      </div>
    </section>
  );
}

function EditIssue({
  issue,
  repo,
  csrf,
  onCancel,
  onSaved,
  onReviewed,
}: {
  issue: Issue;
  repo: Repository;
  csrf: string;
  onCancel: () => void;
  onSaved: (issue: Issue) => void;
  onReviewed: (issue: Issue) => void;
}) {
  const [title, setTitle] = useState(issue.title);
  const [body, setBody] = useState(issue.body);
  const mutation = useMutation(csrf, repo);
  // The edit retains the version at which the draft began, even if the parent refreshes.
  const version = useRef(issue.version);
  const save = useReturnFocus<HTMLButtonElement>(mutation.conflict);
  return (
    <form
      className="discussion-compose panel"
      onSubmit={async (event) => {
        event.preventDefault();
        if (mutation.conflict) return;
        const updated = await mutation.run<Issue>(
          endpoint(repo, `issues/${issue.number}`),
          "PATCH",
          { version: version.current, title, body },
        );
        if (updated) onSaved(updated);
      }}
    >
      <label htmlFor="edit-issue-title">Title</label>
      <Input
        id="edit-issue-title"
        autoFocus
        value={title}
        onChange={(event) => setTitle(event.target.value)}
        disabled={mutation.pending}
        maxLength={256}
        required
      />
      <Editor
        id="edit-issue-description"
        label="Description"
        value={body}
        onChange={setBody}
        disabled={mutation.pending}
      />
      {mutation.conflict ? (
        <ConflictReview<Issue>
          url={endpoint(repo, `issues/${issue.number}`)}
          onResolve={(latest, choice) => {
            // Only explicit review advances the draft's version; background refresh cannot.
            version.current = latest.version;
            if (choice === "saved") {
              setTitle(latest.title);
              setBody(latest.body);
            }
            onReviewed(latest);
            mutation.reset();
          }}
        />
      ) : (
        <Failure message={mutation.error} />
      )}
      <div className="discussion-actions">
        <Button
          ref={save}
          type="submit"
          variant="default"
          disabled={mutation.pending || mutation.conflict || !title.trim()}
        >
          Save changes
        </Button>
        <Button
          variant="outline"
          type="button"
          disabled={mutation.pending}
          onClick={onCancel}
        >
          Cancel edit
        </Button>
      </div>
    </form>
  );
}
