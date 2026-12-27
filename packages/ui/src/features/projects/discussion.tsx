import { IssuePath, SubIssue, type Tree } from "@/features/issues/hierarchy";
import type { Issue } from "@/features/issues/model";
import { Progress } from "@/components/ui/progress";
import { CreateSubIssue } from "@/components/discussion/conversation/comment-actions";
import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  ArrowDownIcon,
  ArrowUpIcon,
  FolderKanbanIcon,
  PlusIcon,
  ListTreeIcon,
  SettingsIcon,
} from "lucide-react";
import { ProjectIcon } from "@primer/octicons-react";
import { endpoint, useRequest, type Repository } from "@/lib/api";
import { Result } from "@/components/request/result";
import { Link } from "@/components/navigation/link";
import { Button } from "@/components/ui/button";
import { Badge } from "@/components/ui/badge";
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
} from "@/components/ui/dialog";
import { FieldSelect } from "@/components/ui/field-select";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { Tabs, TabsList, TabsTrigger, TabsContent } from "@/components/ui/tabs";
import { useProjectCommands, CommandError } from "./commands";
import { WorkPicker } from "./item";
import {
  blankItem,
  priorities,
  projectHref,
  type Work,
  type Project,
  type Item,
  type Listing,
  type Subject,
} from "./model";
export function DiscussionProjects({
  repo,
  path,
}: {
  repo: Repository;
  path: string;
}) {
  const resource = useRequest<{
    items: { project: Project; item: Item }[];
    can_manage: boolean;
  }>(endpoint(repo, `${path}/projects`));
  const [open, setOpen] = useState(false);
  const commands = useProjectCommands();
  useEffect(() => {
    if (commands.generation) resource.retry();
  }, [commands.generation, resource.retry]);
  const subject: Subject = {
    kind: path.startsWith("issues/") ? "issue" : "pull",
    number: Number(path.split("/")[1]),
  };
  return (
    <section className="discussion-projects metadata-section">
      <header>
        {resource.data?.can_manage && !repo.archived ? (
          <Button
            size="lg"
            variant="ghost"
            className="w-full justify-between"
            aria-label="Add to a project"
            onClick={() => setOpen(true)}
          >
            <span className="inline-flex items-center gap-2">
              <ProjectIcon
                className="text-muted-foreground"
                aria-hidden="true"
              />
              Projects
            </span>
            <SettingsIcon data-icon="inline-end" />
          </Button>
        ) : (
          <strong className="inline-flex items-center gap-2">
            <ProjectIcon
              size={16}
              className="shrink-0 text-muted-foreground"
              aria-hidden="true"
            />
            Projects
          </strong>
        )}
      </header>
      <Result state={resource} timingLabel="Discussion projects">
        {(data) =>
          data.items.length ? (
            <ul>
              {data.items.map(({ project, item }) => (
                <li key={project.id}>
                  <Link href={projectHref(repo, project.id)}>
                    <FolderKanbanIcon />
                    {project.definition.name}
                  </Link>
                  <Badge variant="secondary">{item.status}</Badge>
                  {subject.kind === "issue" && (
                    <dl className="grid w-full min-w-0 grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-1 text-xs [overflow-wrap:anywhere]">
                      {[
                        ["Priority", priorities[item.priority]],
                        ["Start", item.start],
                        ["Due", item.end],
                        ...project.definition.fields.map((field) => [
                          field.name,
                          item.values[field.id],
                        ]),
                      ].map(
                        ([name, value], index) =>
                          value && (
                            <div key={index} className="contents">
                              <dt className="text-muted-foreground">{name}</dt>
                              <dd>{value}</dd>
                            </div>
                          ),
                      )}
                    </dl>
                  )}
                </li>
              ))}
            </ul>
          ) : (
            <p className="muted">Not in a project</p>
          )
        }
      </Result>
      {open && (
        <AddMembership
          repo={repo}
          subject={subject}
          onClose={() => setOpen(false)}
        />
      )}
    </section>
  );
}
function AddMembership({
  repo,
  subject,
  onClose,
}: {
  repo: Repository;
  subject: Subject;
  onClose: () => void;
}) {
  const [after, setAfter] = useState<string>();
  const [selected, setSelected] = useState<string>("");
  const projects = useRequest<Listing>(endpoint(repo, "projects", { after }));
  const commands = useProjectCommands();
  const project = projects.data?.items.find((p) => p.id === selected);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !commands.locked) onClose();
      }}
    >
      <DialogContent
        onEscapeKeyDown={(e) => {
          if (commands.locked) e.preventDefault();
        }}
        onInteractOutside={(e) => {
          if (commands.locked) e.preventDefault();
        }}
      >
        <DialogHeader>
          <DialogTitle>Add to a project</DialogTitle>
          <DialogDescription>
            The project will track the current issue or pull request.
          </DialogDescription>
        </DialogHeader>
        <form
          className="flex flex-col gap-5"
          onSubmit={async (e) => {
            e.preventDefault();
            if (!project) return;
            const result = await commands.submit(repo, {
              kind: "item",
              project: project.id,
              version: 0,
              item: { ...blankItem(project.definition.statuses[0]), subject },
            });
            if (result?.outcome === "applied") onClose();
          }}
        >
          <Result state={projects}>
            {(data) => (
              <>
                <FieldGroup>
                  <Field>
                    <FieldLabel htmlFor="discussion-project">
                      Project
                    </FieldLabel>
                    <FieldSelect
                      label="Project"
                      id="discussion-project"
                      value={selected || "none"}
                      onValueChange={(value) =>
                        setSelected(value === "none" ? "" : value)
                      }
                      disabled={commands.locked}
                      options={{
                        none: "Choose a project",
                        ...Object.fromEntries(
                          data.items.map((project) => [
                            project.id,
                            project.definition.name,
                          ]),
                        ),
                      }}
                    />
                  </Field>
                </FieldGroup>
                {data.next && (
                  <Button
                    type="button"
                    variant="outline"
                    disabled={commands.locked}
                    onClick={() => {
                      setSelected("");
                      setAfter(data.next!);
                    }}
                  >
                    More projects
                  </Button>
                )}
                {after && (
                  <Button
                    type="button"
                    variant="ghost"
                    onClick={() => {
                      setSelected("");
                      setAfter(undefined);
                    }}
                  >
                    First page
                  </Button>
                )}
                {!data.items.length && (
                  <p className="muted">
                    Create a project from the Projects tab first.
                  </p>
                )}
              </>
            )}
          </Result>
          <CommandError />
          <DialogFooter>
            <Button disabled={!project || commands.locked} type="submit">
              Add to project
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

export function SubIssues({
  repo,
  issue,
  refresh,
  readOnly,
  children,
}: {
  readOnly?: boolean;
  children?: ReactNode;
  repo: Repository;
  issue: Issue;
  refresh: number;
}) {
  const { number } = issue;
  const resource = useRequest<{ hierarchy: Tree; can_manage: boolean }>(
    repo.public_read_only
      ? null
      : endpoint(repo, `issues/${number}/hierarchy`, { limit: "100" }),
    repo.id,
    undefined,
    { revision: refresh },
  );
  const [editor, setEditor] = useState<{
    mode: "parent" | "child";
    source?: { title: string; body: string };
  }>();
  function fromComment(text: string, href: string) {
    const title = Array.from(text.trim().split(/\r?\n/, 1)[0])
      .slice(0, 256)
      .join("");
    const normalized = text.trim().replace(/\r\n?/g, "\n");
    const quote = Array.from(normalized).slice(0, 2048).join("");
    const body = `[Original comment](${href})\n\n${quote.replace(/^/gm, "> ")}${quote.length < normalized.length ? "…" : ""}`;
    setEditor({ mode: "child", source: { title, body } });
  }
  const commands = useProjectCommands();
  const list = useRef<HTMLUListElement>(null);
  const [quickTitle, setQuickTitle] = useState("");
  const submitted = useRef<number | null>(null);
  useEffect(() => {
    if (commands.locked || submitted.current === null) return;
    // A recovered command can succeed after the original request timed out.
    // Clear only the submitted title, and keep it on rejection or cancellation.
    if (commands.generation !== submitted.current) setQuickTitle("");
    submitted.current = null;
  }, [commands.locked, commands.generation]);
  const restoreFocus = useRef<{
    child: number;
    position: "before" | "after";
  } | null>(null);
  useEffect(() => {
    if (commands.generation) resource.retry();
  }, [commands.generation, resource.retry]);
  useEffect(() => {
    const previous = restoreFocus.current;
    if (!resource.data || !previous) return;
    restoreFocus.current = null;
    if (document.activeElement !== document.body) return;
    const row = list.current?.querySelector(
      `[data-sub-issue="${previous.child}"]`,
    );
    const target =
      row?.querySelector<HTMLButtonElement>(
        `button[data-position="${previous.position}"]:enabled`,
      ) ?? row?.querySelector<HTMLAnchorElement>("a");
    target?.focus();
  }, [resource.data]);
  async function move(
    child: number,
    sibling: number,
    position: "before" | "after",
    orderToken: string,
  ) {
    restoreFocus.current = { child, position };
    const outcome = await commands.submit(repo, {
      kind: "reorder_sub_issue",
      parent: number,
      child,
      sibling,
      position,
      order_token: orderToken,
    });
    if (outcome?.outcome === "rejected") resource.retry();
  }
  const headerTree = resource.data?.hierarchy;
  const canManage = resource.data?.can_manage && !repo.archived && !readOnly;
  if (repo.public_read_only) return <>{children}</>;
  const hierarchy = (
    <section className="project-sub-issues">
      <header>
        <div>
          <ListTreeIcon />
          <h2>Issue hierarchy</h2>
          {headerTree && headerTree.progress.total > 0 && (
            <div className="flex items-center gap-2 text-xs tabular-nums text-muted-foreground">
              <Progress
                className="w-16 bg-border [&>div]:bg-done"
                max={headerTree.progress.total}
                value={headerTree.progress.closed}
                aria-label="Closed sub-issues"
              />
              {headerTree.progress.closed}/{headerTree.progress.total} closed
            </div>
          )}
        </div>
        {canManage && (
          <Button
            variant="outline"
            size="sm"
            onClick={() => setEditor({ mode: "child" })}
            disabled={commands.locked}
          >
            <PlusIcon data-icon="inline-start" />
            Add sub-issue
          </Button>
        )}
      </header>
      <Result state={resource} timingLabel="Sub-issues">
        {({ hierarchy: tree }) => (
          <>
            {tree.parent || tree.children.length ? (
              <nav key={refresh} aria-label="Issue hierarchy">
                <IssuePath repo={repo} issue={issue} tree={tree} />
                <ul ref={list} aria-label="Sub-issues">
                  {tree.children.map((work, index) => {
                    const child = work.subject.number;
                    const order = tree.order_token;
                    return (
                      <SubIssue
                        key={child}
                        parent={number}
                        work={work}
                        repo={repo}
                        tree={tree}
                        index={index}
                      >
                        {canManage &&
                          order &&
                          tree.children.length > 1 &&
                          (["before", "after"] as const).map((position) => {
                            const before = position === "before";
                            const sibling =
                              tree.children[index + (before ? -1 : 1)];
                            return (
                              <Button
                                key={position}
                                type="button"
                                size="icon-sm"
                                variant="ghost"
                                data-position={position}
                                aria-label={`Move #${child} ${before ? "up" : "down"}`}
                                disabled={!sibling}
                                aria-disabled={commands.locked || !sibling}
                                onClick={() => {
                                  if (sibling && !commands.locked)
                                    void move(
                                      child,
                                      sibling.subject.number,
                                      position,
                                      order,
                                    );
                                }}
                              >
                                {before ? <ArrowUpIcon /> : <ArrowDownIcon />}
                              </Button>
                            );
                          })}
                      </SubIssue>
                    );
                  })}
                </ul>
              </nav>
            ) : (
              <p className="px-4 py-3 text-sm text-muted-foreground">
                No parent or sub-issues.
              </p>
            )}
            {canManage && (
              <div className="flex flex-wrap items-center gap-1 border-t p-2">
                <form
                  className="mr-auto flex min-w-0 flex-1 basis-60 items-center gap-2"
                  onSubmit={async (event) => {
                    event.preventDefault();
                    if (!quickTitle.trim() || commands.locked) return;
                    submitted.current = commands.generation;
                    const result = await commands.submit(repo, {
                      kind: "sub_issue",
                      parent: number,
                      title: quickTitle.trim(),
                      body: "",
                    });
                    if (result?.outcome === "applied") setQuickTitle("");
                    if (result) submitted.current = null;
                  }}
                >
                  <Input
                    className="h-8"
                    aria-label="New sub-issue title"
                    placeholder="Add a sub-issue by title"
                    value={quickTitle}
                    maxLength={256}
                    onChange={(event) => setQuickTitle(event.target.value)}
                    disabled={commands.locked}
                  />
                  <Button
                    type="submit"
                    variant="outline"
                    size="sm"
                    disabled={commands.locked || !quickTitle.trim()}
                  >
                    Create
                  </Button>
                </form>
                <Button
                  size="sm"
                  variant="ghost"
                  onClick={() => setEditor({ mode: "parent" })}
                  disabled={commands.locked}
                >
                  {tree.parent ? "Change parent" : "Set parent"}
                </Button>
                {tree.parent && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={commands.locked}
                    onClick={() =>
                      void commands.submit(repo, {
                        kind: "parent",
                        child: number,
                        parent: null,
                        version: tree.version,
                      })
                    }
                  >
                    Remove parent
                  </Button>
                )}
              </div>
            )}
            {editor && (
              <HierarchyEditor
                repo={repo}
                number={number}
                tree={tree}
                {...editor}
                onClose={() => setEditor(undefined)}
              />
            )}
          </>
        )}
      </Result>
    </section>
  );
  // Reuse the hierarchy grant and command recovery for comment conversions.
  // Conversation drafts stay mounted while the hierarchy refreshes.
  return (
    <>
      {hierarchy}
      <CreateSubIssue.Provider
        value={canManage && !commands.locked ? fromComment : undefined}
      >
        {children}
      </CreateSubIssue.Provider>
    </>
  );
}
function HierarchyEditor({
  repo,
  number,
  tree,
  mode,
  source,
  onClose,
}: {
  repo: Repository;
  number: number;
  tree: Tree;
  mode: "parent" | "child";
  source?: { title: string; body: string };
  onClose: () => void;
}) {
  const [work, setWork] = useState<Work>();
  const [title, setTitle] = useState(source?.title ?? "");
  const [body, setBody] = useState(source?.body ?? "");
  const commands = useProjectCommands();
  const selected = useRequest<{ hierarchy: Tree; can_manage: boolean }>(
    work && mode === "child"
      ? endpoint(repo, `issues/${work.subject.number}/hierarchy`)
      : null,
    repo.id,
  );
  async function link() {
    if (!work) return;
    const child = mode === "child" ? work.subject.number : number;
    const parent = mode === "child" ? number : work.subject.number;
    const version =
      mode === "child" ? selected.data?.hierarchy.version : tree.version;
    if (version === undefined) return;
    const result = await commands.submit(repo, {
      kind: "parent",
      child,
      parent,
      version,
    });
    if (result?.outcome === "applied") onClose();
  }
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !commands.locked) onClose();
      }}
    >
      <DialogContent
        className="project-item-dialog"
        onEscapeKeyDown={(e) => {
          if (commands.locked) e.preventDefault();
        }}
        onInteractOutside={(e) => {
          if (commands.locked) e.preventDefault();
        }}
      >
        <DialogHeader>
          <DialogTitle>
            {mode === "child" ? "Add a sub-issue" : "Set parent issue"}
          </DialogTitle>
          <DialogDescription>
            Connect work under issue #{number}. Each issue has one parent.
          </DialogDescription>
        </DialogHeader>
        <Tabs defaultValue={mode === "child" ? "new" : "existing"}>
          {mode === "child" && (
            <TabsList>
              <TabsTrigger value="new">Create an issue</TabsTrigger>
              <TabsTrigger value="existing">Existing issue</TabsTrigger>
            </TabsList>
          )}
          <TabsContent value="new">
            <form
              className="flex flex-col gap-5"
              onSubmit={async (e) => {
                e.preventDefault();
                const result = await commands.submit(repo, {
                  kind: "sub_issue",
                  parent: number,
                  title: title.trim(),
                  body,
                });
                if (result?.outcome === "applied") onClose();
              }}
            >
              <FieldGroup>
                <Field>
                  <FieldLabel htmlFor="sub-issue-title">Title</FieldLabel>
                  <Input
                    id="sub-issue-title"
                    value={title}
                    onChange={(e) => setTitle(e.target.value)}
                    maxLength={256}
                    required
                    disabled={commands.locked}
                  />
                </Field>
                <Field>
                  <FieldLabel htmlFor="sub-issue-description">
                    Description
                  </FieldLabel>
                  <Textarea
                    id="sub-issue-description"
                    value={body}
                    onChange={(e) => setBody(e.target.value)}
                    maxLength={16384}
                    disabled={commands.locked}
                  />
                </Field>
              </FieldGroup>
              <CommandError />
              <DialogFooter>
                <Button
                  type="submit"
                  disabled={commands.locked || !title.trim()}
                >
                  Create sub-issue
                </Button>
              </DialogFooter>
            </form>
          </TabsContent>
          <TabsContent value="existing">
            {!work ? (
              <WorkPicker
                repo={repo}
                kind="issue"
                excludeIssue={number}
                onSelect={setWork}
              />
            ) : (
              <div className="flex flex-col gap-4">
                <p>
                  Selected{" "}
                  <strong>
                    #{work.subject.number} {work.title}
                  </strong>
                </p>
                {mode === "child" && (
                  <Result state={selected}>
                    {(data) => (
                      <p className="muted">
                        {data.hierarchy.parent
                          ? `This issue is currently under #${data.hierarchy.parent.subject.number}. Saving will move it under #${number}.`
                          : "This issue has no parent."}
                      </p>
                    )}
                  </Result>
                )}
                <Button
                  variant="outline"
                  disabled={commands.locked}
                  onClick={() => setWork(undefined)}
                >
                  Choose another issue
                </Button>
                <CommandError />
                <Button
                  disabled={
                    commands.locked || (mode === "child" && !selected.data)
                  }
                  onClick={() => void link()}
                >
                  {mode === "child"
                    ? "Save sub-issue relationship"
                    : "Save parent"}
                </Button>
              </div>
            )}
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  );
}
