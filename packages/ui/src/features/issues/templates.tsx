import { RequestIdentity } from "@/lib/request-lifetime";
import { useContext, useState } from "react";
import { readRecord, recordKey } from "@/components/discussion/create/storage";
import { Disclosure } from "@/components/ui/collapsible";
import { Button } from "@/components/ui/button";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import {
  endpoint,
  useRequest,
  type Repository,
  type RepositoryLabel,
} from "@/lib/api";
import type { RepositoryAssignee } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import type { TemplateGrant } from "@/components/discussion/create/submission";
import { NewIssue } from "./create";
import type { FormField } from "./template-fields";
import type { MilestoneDetail } from "@/features/milestones/model";

export interface IssueTemplate {
  file: string;
  name: string;
  description: string;
  title: string;
  content:
    | { format: "markdown"; body: string }
    | { format: "form"; fields: FormField[] };
  labels: RepositoryLabel[];
  assignees: RepositoryAssignee[];
  grant: TemplateGrant | null;
}

interface Catalog {
  items: IssueTemplate[];
  contact_links: Array<{ name: string; about: string; url: string }>;
  unavailable: string[];
  truncated: boolean;
  blank_allowed: boolean;
  blank_maintainers_only: boolean;
  source?: Pick<Repository, "owner" | "name"> | null;
}

export function IssueTemplatePicker({
  repo,
  csrf,
  selected,
  initialMilestone,
}: {
  repo: Repository;
  csrf: string;
  selected: string | null;
  initialMilestone: string | null;
}) {
  const account = useContext(RequestIdentity);
  const [recovery] = useState(() => {
    if (!account) return null;
    try {
      return readRecord(recordKey(account, repo.id, "issues"), account);
    } catch {
      return null;
    }
  });
  const resource = useRequest<Catalog>(
    recovery ? null : endpoint(repo, "issues/templates"),
  );
  const milestone = useRequest<MilestoneDetail>(
    !recovery && initialMilestone !== null
      ? endpoint(repo, `milestones/${encodeURIComponent(initialMilestone)}`)
      : null,
  );
  const permissions = useRequest<{ can_manage: boolean }>(
    !recovery && initialMilestone !== null ? endpoint(repo, "assignees") : null,
  );
  const context = {
    view: "issues",
    issue: "new",
    initial_milestone: initialMilestone ?? undefined,
  };
  const chooser = repoHref(repo, context);
  const templateHref = (template: string) =>
    repoHref(repo, { ...context, template });
  // Current initialization reads cannot replace an account's captured form or
  // hide an uncertain command. POST still rechecks native authority and intent.
  if (recovery?.draft.issue)
    return (
      <NewIssue
        repo={repo}
        csrf={csrf}
        template={recovery.draft.issue.template ?? undefined}
        initialMilestone={recovery.draft.metadata.milestone ?? undefined}
        provenance={
          <p className="muted mt-2">
            Restored{" "}
            {recovery.draft.issue.template
              ? `saved template: ${recovery.draft.issue.template.name}`
              : "saved blank issue"}
            . Template content and initial selections come from this draft; the
            server checks current permissions when submitting.
          </p>
        }
      />
    );
  return (
    <Result state={resource} timingLabel="Issue templates">
      {(catalog) => {
        const template = catalog.items.find((item) => item.file === selected);
        const showChooser =
          catalog.items.length > 0 ||
          catalog.contact_links.length > 0 ||
          catalog.unavailable.length > 0 ||
          catalog.truncated ||
          !catalog.blank_allowed;
        const provenance = catalog.source && (
          <p className="muted mt-2">
            Templates from{" "}
            <Link
              className="underline underline-offset-2"
              href={repoHref(catalog.source)}
            >
              {catalog.source.name}
            </Link>
          </p>
        );
        if (
          template ||
          (catalog.blank_allowed &&
            (selected === "blank" || (!selected && !showChooser)))
        ) {
          const form = (
            <NewIssue
              key={`${template?.file ?? "blank"}:${initialMilestone ?? ""}`}
              repo={repo}
              csrf={csrf}
              template={template}
              chooser={showChooser ? chooser : undefined}
              provenance={provenance}
              initialMilestone={milestone.data?.milestone}
            />
          );
          // Resolve the milestone before initializing the draft; failed reads must
          // never turn a milestone-scoped creation into an unassigned issue.
          return initialMilestone !== null ? (
            <Result state={milestone} timingLabel="Initial milestone">
              {() => (
                <Result state={permissions} timingLabel="Creation permissions">
                  {({ can_manage }) =>
                    can_manage ? (
                      form
                    ) : (
                      <div className="notice error" role="alert">
                        <p>
                          Triage access is required to create an issue in this
                          milestone.
                        </p>
                        <Link
                          href={repoHref(repo, {
                            view: "issues",
                            issue: "new",
                            template: selected ?? undefined,
                          })}
                        >
                          Create an issue without a milestone
                        </Link>
                      </div>
                    )
                  }
                </Result>
              )}
            </Result>
          ) : (
            form
          );
        }
        return (
          <section className="issues-page max-w-3xl">
            <Link href={repoHref(repo, { view: "issues" })}>
              ← Back to issues
            </Link>
            <h2 className="mt-4">Choose how to open an issue</h2>
            {provenance}
            {selected && (
              <p className="notice" role="status">
                That issue template is unavailable. Choose an option below.
              </p>
            )}
            <ul className="mt-4 overflow-hidden rounded-lg border divide-y">
              {catalog.items.map((item) => (
                <li
                  key={item.file}
                  className="flex flex-wrap items-center justify-between gap-3 p-4"
                >
                  <div className="min-w-0 flex-1">
                    <h3 className="text-base font-semibold break-words">
                      {item.name}
                    </h3>
                    {item.description && (
                      <p className="muted break-words">{item.description}</p>
                    )}
                  </div>
                  <Button variant="outline" asChild>
                    <Link
                      aria-label={`Use ${item.name}`}
                      href={templateHref(item.file)}
                    >
                      Use template
                    </Link>
                  </Button>
                </li>
              ))}
              {catalog.contact_links.map((contact, index) => (
                <li
                  key={`${contact.url}:${index}`}
                  className="flex flex-wrap items-center justify-between gap-3 p-4"
                >
                  <div className="min-w-0 flex-1">
                    <h3 className="text-base font-semibold break-words">
                      {contact.name}
                    </h3>
                    <p className="muted break-words">{contact.about}</p>
                  </div>
                  <Button variant="outline" asChild>
                    <a
                      href={contact.url}
                      rel="noreferrer"
                      target="_blank"
                      aria-label={`Open ${contact.name} in a new tab`}
                    >
                      Open link ↗
                    </a>
                  </Button>
                </li>
              ))}
              {catalog.blank_allowed && (
                <li className="flex flex-wrap items-center justify-between gap-3 p-4">
                  <div>
                    <h3 className="text-base font-semibold">Blank issue</h3>
                    {catalog.blank_maintainers_only && (
                      <p className="muted">Maintainers only</p>
                    )}
                  </div>
                  <Button variant="outline" asChild>
                    <Link href={templateHref("blank")}>Open blank issue</Link>
                  </Button>
                </li>
              )}
            </ul>
            {!catalog.items.length && !catalog.blank_allowed && (
              <p className="notice">No issue templates are available.</p>
            )}
            {catalog.unavailable.length > 0 && (
              <Disclosure
                className="notice mt-4"
                summary={
                  <>
                    {catalog.unavailable.length}template files could not be
                    loaded
                  </>
                }
              >
                <ul className="mt-2 list-disc pl-5">
                  {catalog.unavailable.map((file) => (
                    <li key={file}>{file}</li>
                  ))}
                </ul>
              </Disclosure>
            )}
            {catalog.truncated && (
              <p className="muted mt-2">
                The template source exceeds the issue template listing limit.
              </p>
            )}
          </section>
        );
      }}
    </Result>
  );
}
