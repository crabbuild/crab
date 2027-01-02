import {
  ArrowLeftIcon,
  IssueOpenedIcon,
  MilestoneIcon,
  PeopleIcon,
  TableIcon,
  TagIcon,
} from "@primer/octicons-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import { Editor } from "@/components/discussion/editor";
import {
  DiscussionCodeTheme,
  DiscussionCsrf,
  DiscussionRepository,
} from "@/components/discussion/repository-context";
import {
  MetadataMultiPicker,
  MilestoneDraftPicker,
  selection,
  type MetadataDraft,
} from "@/components/discussion/create/metadata";
import { useCreateSubmission } from "@/components/discussion/create/submission";
import { CreationRecoveryNotice } from "@/components/discussion/create/recovery-notice";
import { Link } from "@/components/navigation/link";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import {
  FinishIssueCreation,
  IssueTypePicker,
  type IssueSettings,
} from "./creation-settings";
import type { Issue } from "./model";
import { useProjectCommands } from "@/features/projects/commands";
import type { Project } from "@/features/projects/model";
import {
  endpoint,
  navigate,
  useRequest,
  type Repository,
  type RepositoryLabel,
} from "@/lib/api";
import type { CodeThemes } from "@/lib/code-theme";
import type { RepositoryAssignee } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";

const emptyMetadata: MetadataDraft = {
  labels: [],
  assignees: [],
  milestone: null,
};

const emptySettings: IssueSettings = {
  type: null,
  projects: [],
};

export function CreateIssueModal({
  repo,
  csrf,
  codeTheme,
  onChangeRepository,
  initialBody,
  onClose,
}: {
  repo: Repository;
  csrf: string;
  codeTheme: { theme: "light" | "dark"; codeThemes: CodeThemes };
  onChangeRepository?: () => void;
  initialBody?: string;
  onClose: () => void;
}) {
  const titleId = useId();
  const bodyId = useId();
  const createMoreId = useId();
  const titleRef = useRef<HTMLInputElement>(null);

  const [createMore, setCreateMore] = useState(false);
  const [lastCreated, setLastCreated] = useState<{
    number: number;
    title: string;
    href: string;
  }>();

  // Focus when the reset enables the title. A later frame can steal
  // keystrokes from the description of the new draft.
  useLayoutEffect(() => {
    if (lastCreated) titleRef.current?.focus();
  }, [lastCreated]);

  const permissions = useRequest<{ can_manage: boolean }>(
    endpoint(repo, "assignees"),
  );
  const commands = useProjectCommands();

  const creation = useCreateSubmission<
    Issue | { number: number; transferred: true }
  >({
    repo,
    kind: "issues",
    csrf,
    initial: {
      title: "",
      body: initialBody ?? "",
      metadata: emptyMetadata,
      issue: { template: null, answers: [], settings: emptySettings },
    },
    onCreated: (issue) => {
      if (!settings.type && !settings.projects.length) completeCreated(issue);
    },
  });
  const { title, body, metadata } = creation.draft;
  const issueDraft = creation.draft.issue!;
  const { settings } = issueDraft;
  const setTitle = (title: string) =>
    creation.updateDraft((draft) => ({ ...draft, title }));
  const setBody = (body: string) =>
    creation.updateDraft((draft) => ({ ...draft, body }));
  const setMetadata = (metadata: MetadataDraft) =>
    creation.updateDraft((draft) => ({ ...draft, metadata }));
  const setSettings = (settings: IssueSettings) =>
    creation.updateDraft((draft) => ({
      ...draft,
      issue: { ...draft.issue!, settings },
    }));

  function completeCreated(issue: { number: number; title?: string }) {
    const href = repoHref(repo, {
      view: "issues",
      issue: String(issue.number),
    });
    if (createMore) {
      if (!creation.reset()) return;
      setLastCreated({
        number: issue.number,
        title: issue.title ?? title.trim(),
        href,
      });
    } else {
      creation.clear();
      onClose();
      navigate(href);
    }
  }

  const canManage = permissions.data?.can_manage === true;
  const fullFormHref = repoHref(repo, {
    view: "issues",
    issue: "new",
    repository_id: repo.id,
    template: issueDraft.template?.file ?? "blank",
  });

  return (
    <DiscussionRepository.Provider value={repo}>
      <DiscussionCsrf.Provider value={csrf}>
        <DiscussionCodeTheme.Provider value={codeTheme}>
          <Dialog
            open
            onOpenChange={(next) => {
              if (!next && !creation.pending) onClose();
            }}
          >
            <DialogContent
              className="flex max-h-[calc(100dvh-2rem)] flex-col gap-0 overflow-hidden p-0 sm:max-w-3xl"
              onEscapeKeyDown={(event) => {
                if (creation.pending) event.preventDefault();
              }}
              onInteractOutside={(event) => {
                if (creation.pending) event.preventDefault();
              }}
            >
              <DialogHeader className="flex-row items-center gap-2 border-b px-4 py-3 pr-11 text-left">
                {onChangeRepository && (
                  <Button
                    type="button"
                    variant="ghost"
                    size="icon-sm"
                    aria-label="Change repository"
                    title="Change repository"
                    disabled={creation.pending || creation.locked}
                    onClick={onChangeRepository}
                  >
                    <ArrowLeftIcon aria-hidden="true" />
                  </Button>
                )}
                <DialogTitle className="min-w-0 flex-1 truncate text-sm font-semibold">
                  Create new issue in {repo.owner}/{repo.name}
                </DialogTitle>
                <DialogDescription className="sr-only">
                  Create a new issue in {repo.owner}/{repo.name}.
                </DialogDescription>
              </DialogHeader>

              <div className="shrink-0 border-b px-5">
                <CreationRecoveryNotice
                  recovery={creation}
                  className="my-1.5"
                />
                {(creation.completed || issueDraft.template) &&
                  creation.storageError && (
                    <p role="alert" className="mb-3 text-sm text-destructive">
                      {creation.storageError}
                    </p>
                  )}
              </div>
              {creation.completed ? (
                <div className="overflow-y-auto px-5 py-4">
                  <FinishIssueCreation
                    repo={repo}
                    csrf={csrf}
                    issue={{ ...creation.completed, title }}
                    settings={settings}
                    recovered={creation.recoveredCompletion}
                    onDone={() => completeCreated(creation.completed!)}
                  />
                </div>
              ) : issueDraft.template ? (
                <div className="overflow-y-auto px-5 py-4">
                  <p>
                    This saved issue uses a template. Open the full form to
                    retain its fields and original submission.
                  </p>
                  <Button asChild variant="outline" className="mt-3">
                    <Link href={fullFormHref} onClick={onClose}>
                      Open full form
                    </Link>
                  </Button>
                </div>
              ) : (
                <form
                  className="flex min-h-0 flex-1 flex-col"
                  aria-label="Create new issue"
                  onKeyDown={(event) => {
                    if (
                      (event.metaKey || event.ctrlKey) &&
                      event.key === "Enter" &&
                      !creation.pending &&
                      !creation.rejected &&
                      title.trim()
                    ) {
                      event.preventDefault();
                      event.currentTarget.requestSubmit();
                    }
                  }}
                  onSubmit={(event) => {
                    event.preventDefault();
                    void creation.submit({
                      title,
                      body,
                      metadata: selection(metadata),
                    });
                  }}
                >
                  <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-5 py-4">
                    {lastCreated && (
                      <div
                        role="status"
                        className="flex flex-wrap items-center justify-between gap-2 rounded-md border border-border bg-muted/40 px-3 py-2 text-xs"
                      >
                        <span className="min-w-0 truncate text-foreground">
                          Created #{lastCreated.number}: {lastCreated.title}
                        </span>
                        <Link
                          href={lastCreated.href}
                          onClick={onClose}
                          className="shrink-0 font-medium"
                        >
                          View issue
                        </Link>
                      </div>
                    )}

                    <FieldGroup className="gap-4">
                      <Field>
                        <FieldLabel htmlFor={titleId}>
                          Add a title{" "}
                          <span className="text-destructive" aria-hidden="true">
                            *
                          </span>
                        </FieldLabel>
                        <Input
                          ref={titleRef}
                          id={titleId}
                          autoFocus
                          required
                          maxLength={256}
                          value={title}
                          onChange={(event) => setTitle(event.target.value)}
                          disabled={creation.locked}
                          placeholder="Title"
                        />
                      </Field>

                      <Field>
                        <FieldLabel htmlFor={bodyId}>
                          Add a description
                        </FieldLabel>
                        {initialBody &&
                          !body.includes(initialBody.trim()) &&
                          !creation.locked && (
                            <Button
                              size="sm"
                              variant="outline"
                              onClick={() =>
                                setBody(body + "\n\n" + initialBody)
                              }
                            >
                              Insert source link
                            </Button>
                          )}
                        <Editor
                          attachmentDraft={creation.attachments}
                          id={bodyId}
                          label="Add a description"
                          value={body}
                          onChange={setBody}
                          disabled={creation.locked}
                        />
                      </Field>
                    </FieldGroup>

                    {creation.error && (
                      <Alert variant="destructive">
                        <AlertDescription>
                          <p className="m-0">{creation.error}</p>
                          {creation.recovering && (
                            <p className="m-0 mt-1">
                              The original title, description and metadata are
                              retained. Retry the original submission to recover
                              a possible completed creation.
                            </p>
                          )}
                          {creation.rejected && (
                            <div className="mt-2 flex flex-col gap-2">
                              <p className="m-0">
                                This submission was rejected. Review your
                                selections before creating a new submission.
                              </p>
                              <Button
                                type="button"
                                variant="outline"
                                size="sm"
                                className="w-fit"
                                onClick={creation.review}
                              >
                                Review inputs
                              </Button>
                            </div>
                          )}
                        </AlertDescription>
                      </Alert>
                    )}
                  </div>

                  {canManage && (
                    <div
                      className="flex flex-wrap items-center gap-2 border-t px-5 py-2.5"
                      aria-label="Issue fields"
                    >
                      <MetadataMultiPicker<RepositoryAssignee>
                        repo={repo}
                        kind="assignees"
                        title="Assign people"
                        label="Assignees"
                        align="start"
                        chosen={metadata.assignees}
                        disabled={creation.locked}
                        limit={10}
                        choiceName={(person) =>
                          person.profile?.handle ?? person.name
                        }
                        searchText={(person) =>
                          `${person.name} ${person.profile?.handle ?? ""}`
                        }
                        onChange={(assignees) =>
                          setMetadata({ ...metadata, assignees })
                        }
                        render={(person) => (
                          <>
                            <span className="block">
                              {person.profile?.handle ?? person.name}
                            </span>
                            {person.profile && (
                              <span className="block text-muted-foreground">
                                {person.name}
                              </span>
                            )}
                          </>
                        )}
                        trigger={
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label="Choose assignees"
                            disabled={creation.locked}
                          >
                            <PeopleIcon
                              data-icon="inline-start"
                              aria-hidden="true"
                            />
                            <span>Assignee</span>
                            {metadata.assignees.length > 0 && (
                              <Badge
                                variant="secondary"
                                className="h-4 px-1 text-[11px]"
                              >
                                {metadata.assignees.length}
                              </Badge>
                            )}
                          </Button>
                        }
                      />

                      <MetadataMultiPicker<RepositoryLabel>
                        repo={repo}
                        kind="labels"
                        title="Apply labels"
                        label="Labels"
                        align="start"
                        chosen={metadata.labels}
                        disabled={creation.locked}
                        limit={20}
                        choiceName={(label) => label.name}
                        searchText={(label) =>
                          `${label.name} ${label.description ?? ""}`
                        }
                        onChange={(labels) =>
                          setMetadata({ ...metadata, labels })
                        }
                        render={(label) => (
                          <span className="flex flex-col gap-0.5">
                            <span className="inline-flex items-center gap-1.5">
                              <span
                                className="size-2.5 shrink-0 rounded-full"
                                style={{ backgroundColor: `#${label.color}` }}
                                aria-hidden="true"
                              />
                              <span>{label.name}</span>
                            </span>
                            {label.description && (
                              <span className="block text-xs text-muted-foreground">
                                {label.description}
                              </span>
                            )}
                          </span>
                        )}
                        trigger={
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label="Choose labels"
                            disabled={creation.locked}
                          >
                            <TagIcon
                              data-icon="inline-start"
                              aria-hidden="true"
                            />
                            <span>Label</span>
                            {metadata.labels.length > 0 && (
                              <Badge
                                variant="secondary"
                                className="h-4 px-1 text-[11px]"
                              >
                                {metadata.labels.length}
                              </Badge>
                            )}
                          </Button>
                        }
                      />

                      <IssueTypePicker
                        repo={repo}
                        value={settings.type}
                        align="start"
                        disabled={creation.locked}
                        onChange={(type) => setSettings({ ...settings, type })}
                        trigger={
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label="Choose issue type"
                            disabled={creation.locked}
                          >
                            <IssueOpenedIcon
                              data-icon="inline-start"
                              aria-hidden="true"
                            />
                            <span className="max-w-36 truncate">
                              {settings.type?.title ?? "Issue type"}
                            </span>
                          </Button>
                        }
                      />

                      <MetadataMultiPicker<Project>
                        repo={repo}
                        kind="projects"
                        title="Add to projects"
                        label="Projects"
                        align="start"
                        chosen={settings.projects}
                        limit={20}
                        disabled={
                          creation.locked ||
                          repo.access !== "write" ||
                          commands.locked ||
                          commands.storageBlocked
                        }
                        choiceName={(project) => project.definition.name}
                        selectable={(project) => !project.archived}
                        searchText={(project) =>
                          `${project.definition.name} ${project.definition.description}`
                        }
                        onChange={(projects) =>
                          setSettings({ ...settings, projects })
                        }
                        render={(project) => (
                          <span className="block break-words">
                            {project.definition.name}
                            {project.archived && (
                              <span className="block text-muted-foreground">
                                Archived
                              </span>
                            )}
                          </span>
                        )}
                        trigger={
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label="Choose projects"
                            disabled={
                              creation.locked ||
                              repo.access !== "write" ||
                              commands.locked ||
                              commands.storageBlocked
                            }
                          >
                            <TableIcon
                              data-icon="inline-start"
                              aria-hidden="true"
                            />
                            <span>Project</span>
                            {settings.projects.length > 0 && (
                              <Badge
                                variant="secondary"
                                className="h-4 px-1 text-[11px]"
                              >
                                {settings.projects.length}
                              </Badge>
                            )}
                          </Button>
                        }
                      />

                      <MilestoneDraftPicker
                        repo={repo}
                        chosen={metadata.milestone}
                        align="start"
                        disabled={creation.locked}
                        onChange={(milestone) =>
                          setMetadata({ ...metadata, milestone })
                        }
                        trigger={
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            aria-label="Choose milestone"
                            disabled={creation.locked}
                          >
                            <MilestoneIcon
                              data-icon="inline-start"
                              aria-hidden="true"
                            />
                            <span className="max-w-36 truncate">
                              {metadata.milestone?.title ?? "Milestone"}
                            </span>
                          </Button>
                        }
                      />
                    </div>
                  )}

                  <div className="flex flex-wrap items-center justify-between gap-3 border-t bg-muted/20 px-5 py-3">
                    <Link
                      href={fullFormHref}
                      onClick={onClose}
                      className="text-xs text-muted-foreground hover:text-foreground"
                    >
                      Open full form
                    </Link>
                    <div className="flex flex-wrap items-center gap-3">
                      <label
                        htmlFor={createMoreId}
                        className="inline-flex cursor-pointer items-center gap-2 text-xs text-foreground select-none"
                      >
                        <Checkbox
                          id={createMoreId}
                          checked={createMore}
                          disabled={creation.pending}
                          onCheckedChange={(checked) =>
                            setCreateMore(checked === true)
                          }
                        />
                        <span>Create more</span>
                      </label>
                      <Button
                        type="button"
                        variant="outline"
                        disabled={creation.pending}
                        onClick={onClose}
                      >
                        Cancel
                      </Button>
                      <Button
                        type="submit"
                        disabled={
                          creation.pending || creation.rejected || !title.trim()
                        }
                      >
                        {creation.pending ? (
                          "Creating…"
                        ) : creation.recovering ? (
                          "Retry original submission"
                        ) : (
                          <>
                            Create
                            <kbd className="ml-1 hidden rounded border border-current/25 px-1 font-mono text-[10px] leading-tight sm:inline">
                              ⌘↵
                            </kbd>
                          </>
                        )}
                      </Button>
                    </div>
                  </div>
                </form>
              )}
            </DialogContent>
          </Dialog>
        </DiscussionCodeTheme.Provider>
      </DiscussionCsrf.Provider>
    </DiscussionRepository.Provider>
  );
}
