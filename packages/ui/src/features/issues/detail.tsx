import { useItemTitle } from "@/features/repository/open-items";
import { Input } from "@/components/ui/input";
import { EditHistory } from "@/components/discussion/conversation/edit-history";
import {
  ConversationLockControl,
  useConversationLock,
} from "@/components/discussion/conversation/lock";
import { SubIssues } from "@/features/projects/discussion";
import { Author } from "@/components/discussion/author";
import { BlockedBadge } from "@/components/discussion/blocked-badge";
import { IssueTypeBadge } from "@/components/discussion/issue-type-badge";
import { Reactions } from "@/components/discussion/reactions";
import { repoHref } from "@/lib/repository-route";
import { useCallback, useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";

import { CircleSlashIcon } from "lucide-react";
import { IssueClosedIcon, IssueOpenedIcon } from "@primer/octicons-react";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { ConflictReview, useMutation } from "@/components/discussion/mutations";

import { DiscussionMetadata } from "@/components/discussion/metadata";
import { DiscussionMarkdown } from "@/components/discussion/markdown";
import { Editor } from "@/components/discussion/editor";
import { Failure } from "@/components/discussion/failure";
import { useReturnFocus } from "@/components/discussion/hooks";

import type { Issue, IssueTransfer } from "./model";
import { timestamp } from "@/components/discussion/time";
import { Comments } from "./comments";
import { PinIssue } from "./pins";
import { IssueDependencies } from "./dependencies";
import { IssueTypeControl } from "./type";
import { IssueMove } from "./move-issue";

function IssueBadge({ issue }: { issue: Issue }) {
  const { state, state_reason: reason } = issue;
  const notPlanned = state === "closed" && reason === "not_planned";
  return (
    <span
      className={`issue-state ${notPlanned ? "not-planned" : state}`}
      aria-live="polite"
    >
      {state === "open" ? (
        <IssueOpenedIcon />
      ) : notPlanned ? (
        <CircleSlashIcon className="size-4" />
      ) : (
        <IssueClosedIcon />
      )}
      {state === "open"
        ? "Open"
        : notPlanned
          ? "Closed as not planned"
          : "Closed"}
    </span>
  );
}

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
  if (transfer) {
    return (
      <section className="issues-page issue-detail">
        <Link href={repoHref(repo, { view: "issues" })}>← Back to issues</Link>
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
  if (!current) return <Result state={resource}>{() => null}</Result>;
  return (
    <section className="issues-page issue-detail">
      <Link href={repoHref(repo, { view: "issues" })}>← Back to issues</Link>
      <div className="issue-title-row">
        <h2>
          {current.title} <span className="muted">#{current.number}</span>
        </h2>
        <div className="discussion-actions">
          <Button
            variant="outline"
            size="sm"
            onClick={() => {
              resource.retry();
              conversationLock?.refresh();
              setHierarchyRefresh((epoch) => epoch + 1);
            }}
            aria-busy={resource.loading}
          >
            Refresh
          </Button>
          {current.can_edit && !repo.archived && (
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
      <p className="issue-meta">
        <IssueBadge issue={current} />
        {current.blocked && <BlockedBadge />}
        {current.issue_type && <IssueTypeBadge type={current.issue_type} />}
        <span className="muted">
          <Author author={current.author} /> opened this issue{" "}
          {timestamp(current.created_at)}
        </span>
      </p>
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
      <div className="discussion-detail-layout">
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
              <DiscussionMarkdown>{current.body}</DiscussionMarkdown>
              <Reactions
                repo={repo}
                target={`issues/${number}`}
                summary={current.reactions}
                csrf={csrf}
              />
            </article>
          )}
          {!repo.public_read_only && (
            <SubIssues repo={repo} issue={current} refresh={hierarchyRefresh} />
          )}
          <Comments
            repo={repo}
            issue={current}
            version={`${current.version}:${metadataEpoch}`}
            csrf={csrf}
            disabled={editing}
            refreshing={resource.loading}
            onChanged={resource.retry}
          />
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
