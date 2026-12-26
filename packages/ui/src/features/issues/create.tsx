import {
  recordStep,
  useWalkthrough,
} from "@/features/home/playground-progress";
import { repoHref } from "@/lib/repository-route";
import { type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { navigate, type Repository } from "@/lib/api";
import { Link } from "@/components/navigation/link";
import { CreationForm } from "@/components/discussion/create/form";
import {
  selection,
  type MetadataDraft,
} from "@/components/discussion/create/metadata";
import { useCreateSubmission } from "@/components/discussion/create/submission";
import type { Issue } from "./model";
import { CreationRecoveryNotice } from "@/components/discussion/create/recovery-notice";
import type { IssueTemplate } from "./templates";
import type { Draft } from "@/components/discussion/create/storage";
import type { MilestoneChoice } from "@/features/milestones/choices";
import {
  FinishIssueCreation,
  IssueCreationSettings,
  type IssueSettings,
} from "./creation-settings";
import {
  formMarkdown,
  initialAnswers,
  missingFields,
  TemplateFields,
  type Answer,
} from "./template-fields";

export function NewIssue({
  repo,
  csrf,
  template: initialTemplate,
  chooser,
  provenance,
  initialMilestone,
}: {
  repo: Repository;
  csrf: string;
  template?: IssueTemplate;
  chooser?: string;
  provenance?: ReactNode;
  initialMilestone?: MilestoneChoice;
}) {
  const run = useWalkthrough();
  const guided =
    run?.id === repo.id &&
    new URLSearchParams(location.search).get("playground") === "1" &&
    !initialTemplate;
  const initialFields =
    initialTemplate?.content.format === "form"
      ? initialTemplate.content.fields
      : [];
  const creation = useCreateSubmission<
    Issue | { number: number; transferred: true }
  >({
    repo,
    kind: "issues",
    csrf,
    initial: {
      title:
        initialTemplate?.title ??
        (guided ? "Harbour recorded the most sightings" : ""),
      body:
        initialTemplate?.content.format === "markdown"
          ? initialTemplate.content.body
          : guided
            ? "The full-day survey shows 20 sightings at Harbour, 18 at Reef and 10 at Lagoon. Can we add Lagoon to our morning field notes?"
            : "",
      metadata: {
        labels: initialTemplate?.labels ?? [],
        assignees: initialTemplate?.assignees ?? [],
        milestone: initialMilestone ?? null,
      },
      issue: {
        template: initialTemplate ?? null,
        answers: initialAnswers(initialFields),
        settings: { type: null, projects: [] },
      },
    },
    onCreated: (issue) => {
      if (guided && run && !("transferred" in issue && issue.transferred))
        recordStep(run, "issue", issue.number);
      if (
        !creation.draft.issue?.settings.type &&
        !creation.draft.issue?.settings.projects.length
      )
        navigate(
          repoHref(repo, { view: "issues", issue: String(issue.number) }),
          guided,
        );
    },
  });
  const { title, body, metadata } = creation.draft;
  const issueDraft = creation.draft.issue!;
  const { template, answers, settings } = issueDraft;
  const fields =
    template?.content.format === "form" ? template.content.fields : undefined;
  const missing = fields
    ? [...(title.trim() ? [] : ["Title"]), ...missingFields(fields, answers)]
    : [];
  const setAnswer = (draft: Draft, index: number, answer: Answer): Draft => ({
    ...draft,
    issue: {
      ...draft.issue!,
      answers: draft.issue!.answers.map((value, position) =>
        position === index ? answer : value,
      ),
    },
  });
  const setTitle = (title: string) =>
    creation.updateDraft((current) => ({ ...current, title }));
  const setBody = (body: string) =>
    creation.updateDraft((current) => ({ ...current, body }));
  const setMetadata = (metadata: MetadataDraft) =>
    creation.updateDraft((current) => ({ ...current, metadata }));
  const setSettings = (settings: IssueSettings) =>
    creation.updateDraft((current) => ({
      ...current,
      issue: { ...current.issue!, settings },
    }));
  if (creation.completed)
    return (
      <FinishIssueCreation
        repo={repo}
        csrf={csrf}
        issue={{ ...creation.completed, title }}
        settings={settings}
        recovered={creation.recoveredCompletion}
        onDone={() => {
          creation.clear();
          navigate(
            repoHref(repo, {
              view: "issues",
              issue: String(creation.completed!.number),
            }),
            guided,
          );
        }}
      />
    );
  return (
    <section className="issues-page">
      <Link href={chooser ?? repoHref(repo, { view: "issues" })}>
        {chooser ? "← Back to issue templates" : "← Back to issues"}
      </Link>
      <h2 className="mt-4">{template?.name ?? "New issue"}</h2>
      {provenance}
      <CreationRecoveryNotice recovery={creation} />
      <CreationForm
        attachmentDraft={creation.attachments}
        repo={repo}
        title={title}
        body={body}
        onTitle={setTitle}
        onBody={setBody}
        descriptionFields={
          fields && (
            <TemplateFields
              fields={fields}
              answers={answers}
              onAnswer={(index, answer) =>
                creation.updateDraft((current) =>
                  setAnswer(current, index, answer),
                )
              }
              attachmentDraft={(index) =>
                creation.attachmentDraft((current, text) =>
                  setAnswer(current, index, text),
                )
              }
              disabled={creation.locked}
            />
          )
        }
        metadata={metadata}
        metadataFields={
          <IssueCreationSettings
            repo={repo}
            value={settings}
            onChange={setSettings}
            disabled={creation.locked}
          />
        }
        onMetadata={setMetadata}
        disabled={creation.locked}
        error={creation.error}
        recovering={creation.recovering}
        rejected={creation.rejected}
        onReview={creation.review}
        onSubmit={(event) => {
          event.preventDefault();
          if (!creation.recovering && missing.length) return;
          const input = {
            title,
            body: fields ? formMarkdown(fields, answers) : body,
            metadata: selection(metadata),
            template_grant: template?.grant ?? undefined,
          };
          void creation.submit(input);
        }}
      >
        {missing.length > 0 && !creation.recovering && (
          <p className="issue-form-missing" role="status">
            Complete {missing.join(", ")} to create this issue.
          </p>
        )}
        <Button variant="outline" asChild>
          <Link href={repoHref(repo, { view: "issues" })}>Cancel</Link>
        </Button>
        <Button
          type="submit"
          disabled={
            creation.pending ||
            creation.rejected ||
            !title.trim() ||
            missing.length > 0
          }
        >
          {creation.pending
            ? "Creating issue…"
            : creation.recovering
              ? "Retry original submission"
              : "Create issue"}
        </Button>
      </CreationForm>
    </section>
  );
}
