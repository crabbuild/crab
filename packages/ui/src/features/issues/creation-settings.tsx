import {
  useRequestLifetime,
  isStaleRequest,
  type RequestLifetime,
} from "@/lib/request-lifetime";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { IssueOpenedIcon, TableIcon } from "@primer/octicons-react";
import { SettingsIcon, XIcon } from "lucide-react";
import { endpoint, request, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Alert, AlertDescription } from "@/components/ui/alert";
import { Spinner } from "@/components/ui/spinner";
import { Input } from "@/components/ui/input";
import {
  Field,
  FieldLabel,
  FieldLegend,
  FieldSet,
} from "@/components/ui/field";
import { RadioGroup, RadioGroupItem } from "@/components/ui/radio-group";
import {
  Popover,
  PopoverContent,
  PopoverHeader,
  PopoverTitle,
  PopoverTrigger,
} from "@/components/ui/popover";
import { Separator } from "@/components/ui/separator";
import { MetadataMultiPicker } from "@/components/discussion/create/metadata";
import { useMutation } from "@/components/discussion/mutations";
import { useProjectCommands } from "@/features/projects/commands";
import { blankItem, type Project } from "@/features/projects/model";
import type { Issue, IssueTransfer } from "./model";

export interface IssueTypeChoice {
  id: string;
  title: string;
  description: string;
}
export interface IssueSettings {
  type: IssueTypeChoice | null;
  projects: Project[];
}

export function IssueTypePicker({
  repo,
  value,
  onChange,
  disabled,
  icon,
  trigger,
  align = "end",
}: {
  repo: Repository;
  value: IssueTypeChoice | null;
  onChange: (type: IssueTypeChoice | null) => void;
  disabled: boolean;
  icon?: ReactNode;
  trigger?: ReactNode;
  align?: "start" | "center" | "end";
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const input = useRef<HTMLInputElement>(null);
  const types = useRequest<{ items: IssueTypeChoice[] }>(
    open ? endpoint(repo, "discussion-search/issue-types") : null,
  );
  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (next) setQuery("");
      }}
    >
      <PopoverTrigger asChild>
        {trigger ?? (
          <Button
            variant="ghost"
            size="lg"
            className="w-full justify-between"
            aria-label="Choose issue type"
            disabled={disabled}
          >
            <span className="inline-flex items-center gap-2">
              {icon}
              Issue type
            </span>
            <SettingsIcon data-icon="inline-end" />
          </Button>
        )}
      </PopoverTrigger>
      {open && (
        <PopoverContent
          align={align}
          className="block max-h-[var(--radix-popover-content-available-height)] w-80 max-w-[calc(100vw-2rem)] overflow-y-auto p-0"
          aria-label="Choose issue type"
          onOpenAutoFocus={(event) => {
            event.preventDefault();
            input.current?.focus();
          }}
        >
          <PopoverHeader className="flex-row items-center justify-between p-3">
            <PopoverTitle>Choose issue type</PopoverTitle>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Close issue type picker"
              onClick={() => setOpen(false)}
            >
              <XIcon />
            </Button>
          </PopoverHeader>
          <Separator />
          <Field className="p-3">
            <FieldLabel htmlFor="creation-type-filter" className="sr-only">
              Filter issue types
            </FieldLabel>
            <Input
              id="creation-type-filter"
              ref={input}
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Filter issue types"
            />
          </Field>
          <Result state={types} timingLabel="Issue types">
            {(data) => (
              <FieldSet className="gap-0 px-3 pb-3" disabled={disabled}>
                <FieldLegend className="sr-only">Issue type</FieldLegend>
                <RadioGroup
                  aria-label="Issue type selection"
                  value={value?.id ?? "none"}
                  onValueChange={(id) =>
                    onChange(data.items.find((item) => item.id === id) ?? null)
                  }
                >
                  <FieldLabel className="cursor-pointer rounded-md p-2 hover:bg-accent">
                    <RadioGroupItem value="none" />
                    No type
                  </FieldLabel>
                  {data.items
                    .filter((item) =>
                      `${item.title} ${item.description}`
                        .toLocaleLowerCase()
                        .includes(query.toLocaleLowerCase()),
                    )
                    .map((item) => (
                      <FieldLabel
                        key={item.id}
                        className="cursor-pointer rounded-md p-2 hover:bg-accent"
                      >
                        <RadioGroupItem
                          value={item.id}
                          aria-label={item.title}
                        />
                        <span className="min-w-0 break-words">
                          {item.title}
                          {item.description && (
                            <span className="block text-muted-foreground">
                              {item.description}
                            </span>
                          )}
                        </span>
                      </FieldLabel>
                    ))}
                </RadioGroup>
                {!data.items.length && (
                  <p className="p-2 text-muted-foreground">
                    No enabled issue types. Issue types are managed in
                    organization settings.
                  </p>
                )}
              </FieldSet>
            )}
          </Result>
          <Separator />
          <div className="flex justify-end p-3">
            <Button size="sm" variant="outline" onClick={() => setOpen(false)}>
              Done
            </Button>
          </div>
        </PopoverContent>
      )}
    </Popover>
  );
}

export function IssueCreationSettings({
  repo,
  value,
  onChange,
  disabled,
}: {
  repo: Repository;
  value: IssueSettings;
  onChange: (value: IssueSettings) => void;
  disabled: boolean;
}) {
  const commands = useProjectCommands();
  return (
    <>
      <section>
        <header>
          <MetadataMultiPicker<Project>
            repo={repo}
            kind="projects"
            title="Add to projects"
            label="Projects"
            icon={
              <TableIcon className="text-muted-foreground" aria-hidden="true" />
            }
            chosen={value.projects}
            limit={20}
            disabled={
              disabled ||
              repo.access !== "write" ||
              commands.locked ||
              commands.storageBlocked
            }
            choiceName={(project) => project.definition.name}
            selectable={(project) => !project.archived}
            searchText={(project) =>
              `${project.definition.name} ${project.definition.description}`
            }
            render={(project) => (
              <span className="block break-words">
                {project.definition.name}
                {project.archived && (
                  <span className="block text-muted-foreground">Archived</span>
                )}
              </span>
            )}
            onChange={(projects) => onChange({ ...value, projects })}
          />
        </header>
        {value.projects.length ? (
          <ul className="creation-projects">
            {value.projects.map((project) => (
              <li key={project.id}>{project.definition.name}</li>
            ))}
          </ul>
        ) : (
          <p className="muted">No projects</p>
        )}
        {repo.access !== "write" && (
          <p className="muted">Write access is required to add projects.</p>
        )}
      </section>
      <section>
        <header>
          <IssueTypePicker
            repo={repo}
            value={value.type}
            onChange={(type) => onChange({ ...value, type })}
            disabled={disabled}
            icon={
              <IssueOpenedIcon
                className="text-muted-foreground"
                aria-hidden="true"
              />
            }
          />
        </header>
        <p className={value.type ? undefined : "muted"}>
          {value.type?.title ?? "No type"}
        </p>
      </section>
    </>
  );
}

export function FinishIssueCreation({
  repo,
  csrf,
  issue,
  settings,
  recovered,
  onDone,
}: {
  repo: Repository;
  csrf: string;
  issue: Pick<Issue, "number" | "title" | "issue_type_version"> & {
    transferred?: boolean;
  };
  settings: IssueSettings;
  recovered: boolean;
  onDone: () => void;
}) {
  const mutation = useMutation(csrf, repo);
  const commands = useProjectCommands();
  const [transferred, setTransferred] = useState(Boolean(issue.transferred));
  const [pending, setPending] = useState(!recovered && !issue.transferred);
  const [error, setError] = useState<string | undefined>(
    issue.transferred
      ? "The issue was transferred. Its remaining type and project selections are retained for export; they will not be applied to a moved or replacement target."
      : recovered
        ? "The issue was created. Review and finish the retained issue type and project selections; creation will not be repeated."
        : undefined,
  );
  const busy = useRef<RequestLifetime | null>(null);
  const active = useRef(true);
  const lifetime = useRef<AbortController | null>(null);
  const typeSaved = useRef(false);
  const projectsSaved = useRef(new Set<string>());
  const href = repoHref(repo, { view: "issues", issue: String(issue.number) });
  const capture = useRequestLifetime({
    scope: `${repo.id}:${issue.number}`,
    route: true,
    reset: () => {
      busy.current = null;
      setPending(false);
    },
  });
  async function finish() {
    const controller = lifetime.current;
    if (
      busy.current?.current() ||
      transferred ||
      !controller ||
      controller.signal.aborted
    )
      return;
    const operation = capture(
      () => active.current && !controller.signal.aborted,
    );
    if (!operation.current()) return;
    busy.current = operation;
    setPending(true);
    setError(undefined);
    try {
      const signal = AbortSignal.any([
        controller.signal,
        AbortSignal.timeout(35_000),
      ]);
      const latest = await request<Issue | IssueTransfer>(
        endpoint(repo, `issues/${issue.number}`),
        signal,
        repo.id,
        undefined,
        undefined,
        operation.current,
      );
      if (!operation.current()) return;
      if ("transfer" in latest.data) {
        setTransferred(true);
        setError(
          "The issue was transferred. Remaining selections are retained for export and will not be applied to another repository.",
        );
        return;
      }
      if (latest.data.number !== issue.number) {
        setError(
          "The original created issue could not be confirmed. Remaining selections are retained; no new settings were sent.",
        );
        return;
      }
      if (settings.type && !typeSaved.current) {
        if (latest.data.issue_type?.id === settings.type.id)
          typeSaved.current = true;
        else if (latest.data.issue_type_version !== issue.issue_type_version) {
          setError(
            "The issue type changed after creation. Review the created issue before replacing its current type.",
          );
          return;
        }
      }
      if (settings.type && !typeSaved.current) {
        if (issue.issue_type_version === undefined) {
          setError(
            "The issue type is unavailable. Open the issue to review its settings.",
          );
          return;
        }
        const saved = await mutation.run(
          endpoint(repo, `issues/${issue.number}/type`),
          "PUT",
          {
            expected_version: issue.issue_type_version,
            type_id: settings.type.id,
          },
        );
        if (!operation.current()) return;
        if (!saved) {
          setError(
            "The issue was created, but its issue type could not be saved.",
          );
          return;
        }
        typeSaved.current = true;
      }
      const membershipSignal = AbortSignal.any([
        controller.signal,
        AbortSignal.timeout(35_000),
      ]);
      const memberships = settings.projects.length
        ? await request<{ items: Array<{ project: { id: string } }> }>(
            endpoint(repo, `issues/${issue.number}/projects`),
            membershipSignal,
            repo.id,
            undefined,
            undefined,
            operation.current,
          )
        : undefined;
      for (const project of settings.projects) {
        if (!operation.current()) return;
        if (
          projectsSaved.current.has(project.id) ||
          memberships?.data.items.some((item) => item.project.id === project.id)
        )
          continue;
        // Use the existing Project journal and recovery controls. A lost reply
        // must recover that command before another membership is submitted.
        const outcome = await commands.submit(repo, {
          kind: "item",
          project: project.id,
          version: 0,
          item: {
            ...blankItem(project.definition.statuses[0]),
            subject: { kind: "issue", number: issue.number },
          },
        });
        if (!operation.current()) return;
        if (outcome?.outcome !== "applied") {
          setError(
            outcome?.outcome === "rejected"
              ? outcome.reason
              : "The issue was created, but a project was not added. Resolve any pending Project submission, then retry.",
          );
          return;
        }
        projectsSaved.current.add(project.id);
      }
      // The caller owns clearing the exact recovery record and navigation;
      // the modal can start another draft after these settings are confirmed.
      if (operation.current()) onDone();
    } catch (cause) {
      if (!isStaleRequest(cause) && operation.current())
        setError(
          cause instanceof Error
            ? cause.message
            : "The remaining issue settings could not be confirmed.",
        );
    } finally {
      if (busy.current === operation) busy.current = null;
      if (operation.current()) setPending(false);
    }
  }
  useEffect(() => {
    const controller = new AbortController();
    lifetime.current = controller;
    active.current = true;
    // Defer startup so StrictMode can cancel its provisional setup. Retrying
    // finishes this created issue; it never repeats the creation command.
    queueMicrotask(() => {
      if (!controller.signal.aborted && !recovered && !issue.transferred)
        void finish();
    });
    return () => {
      active.current = false;
      controller.abort();
    };
  }, []);
  return (
    <section className="issues-page max-w-3xl">
      <h2>Issue #{issue.number} created</h2>
      <p className="muted mt-2">{issue.title}</p>
      {pending ? (
        <p role="status" className="mt-4 flex items-center gap-2">
          <Spinner />
          Saving issue type and projects…
        </p>
      ) : (
        <Alert variant="destructive" className="mt-4">
          <AlertDescription>
            <p>{error}</p>
            {mutation.error && <p>{mutation.error}</p>}
          </AlertDescription>
        </Alert>
      )}
      <div className="mt-4 flex flex-wrap gap-2">
        {!pending && !transferred && (
          <Button onClick={() => void finish()}>
            Retry remaining settings
          </Button>
        )}
        <Button variant="outline" asChild>
          <Link href={href}>View created issue</Link>
        </Button>
        {!pending && (
          <Button
            variant="ghost"
            onClick={() => {
              try {
                onDone();
              } catch (cause) {
                setError(
                  cause instanceof Error
                    ? cause.message
                    : "The remaining settings could not be discarded.",
                );
              }
            }}
          >
            Discard remaining settings
          </Button>
        )}
      </div>
    </section>
  );
}
