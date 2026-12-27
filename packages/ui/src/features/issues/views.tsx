import { useIssueWorkspace, type Layout } from "./table";
import { useEffect, useId, useRef, useState } from "react";
import {
  BookmarkIcon,
  BugIcon,
  CalendarIcon,
  CircleDotIcon,
  ClipboardListIcon,
  FlagIcon,
  FlameIcon,
  GitPullRequestIcon,
  InboxIcon,
  LayersIcon,
  LightbulbIcon,
  ListChecksIcon,
  RocketIcon,
  StarIcon,
  TargetIcon,
  ZapIcon,
  LockKeyholeIcon,
  UsersIcon,
  PlusIcon,
  Trash2Icon,
} from "lucide-react";
import { Result } from "@/components/request/result";
import { useMutation } from "@/components/discussion/mutations";
import {
  discussionFilters,
  discussionQuery,
} from "@/components/discussion/list";
import { DiscussionResults } from "@/components/discussion/results";
import { DiscussionSearch } from "@/components/discussion/search";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Badge } from "@/components/ui/badge";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import {
  Popover,
  PopoverContent,
  PopoverTrigger,
} from "@/components/ui/popover";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import { endpoint, navigate, useRequest, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

const viewIcons = {
  bookmark: { label: "Bookmark", Icon: BookmarkIcon },
  bug: { label: "Bug", Icon: BugIcon },
  "circle-dot": { label: "Issue", Icon: CircleDotIcon },
  "clipboard-list": { label: "Triage", Icon: ClipboardListIcon },
  "list-checks": { label: "Checklist", Icon: ListChecksIcon },
  inbox: { label: "Inbox", Icon: InboxIcon },
  flag: { label: "Flag", Icon: FlagIcon },
  star: { label: "Star", Icon: StarIcon },
  target: { label: "Target", Icon: TargetIcon },
  rocket: { label: "Rocket", Icon: RocketIcon },
  lightbulb: { label: "Idea", Icon: LightbulbIcon },
  flame: { label: "Urgent", Icon: FlameIcon },
  zap: { label: "Quick wins", Icon: ZapIcon },
  calendar: { label: "Calendar", Icon: CalendarIcon },
  "git-pull-request": { label: "Pull request", Icon: GitPullRequestIcon },
  layers: { label: "Project", Icon: LayersIcon },
} as const;
type ViewIcon = keyof typeof viewIcons;

function ViewIconPicker({
  id,
  value,
  disabled,
  onChange,
}: {
  id: string;
  value: ViewIcon;
  disabled: boolean;
  onChange: (icon: ViewIcon) => void;
}) {
  const [open, setOpen] = useState(false);
  const { Icon, label } = viewIcons[value];
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button
          id={id}
          type="button"
          size="icon"
          variant="outline"
          disabled={disabled}
          aria-label={`Choose view icon: ${label}`}
        >
          <Icon aria-hidden="true" />
        </Button>
      </PopoverTrigger>
      <PopoverContent
        align="start"
        className="w-64"
        aria-label="Choose a view icon"
      >
        <p className="m-0 text-sm font-medium">Choose a Lucide icon</p>
        <ToggleGroup
          type="single"
          value={value}
          disabled={disabled}
          className="grid w-full grid-cols-4"
          aria-label="View icon"
          onValueChange={(value) => {
            if (!value) return;
            onChange(value as ViewIcon);
            setOpen(false);
          }}
        >
          {Object.entries(viewIcons).map(([key, { Icon, label }]) => (
            <ToggleGroupItem
              key={key}
              value={key}
              className="size-10"
              aria-label={`${label} icon`}
              title={label}
            >
              <Icon aria-hidden="true" />
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      </PopoverContent>
    </Popover>
  );
}

type View = {
  id: string;
  name: string;
  icon: ViewIcon;
  query: string;
  sort: string;
  direction: string;
  layout?: Layout;
};
type Collection = { version: number; items: View[] };
type Editor = { base: Collection; value: View };

export function IssueViews({
  repo,
  csrf,
  account,
  url,
}: {
  repo: Repository;
  csrf: string;
  account: string | null;
  url: URL;
}) {
  const id = useId();
  const shared = url.searchParams.get("scope") === "repository";
  const scope = shared ? "repository" : undefined;
  const editable =
    !shared ||
    (!repo.archived &&
      !repo.public_read_only &&
      (repo.can_admin || repo.can_maintain));
  const path = endpoint(repo, shared ? "issue-views/shared" : "issue-views");
  const resource = useRequest<Collection>(account ? path : null, repo.id);
  const mutation = useMutation(csrf, repo);
  const [saved, setSaved] = useState<Collection>();
  const [editor, setEditor] = useState<Editor>();
  const initial = useRef(false);
  const collection = saved ?? resource.data;
  const filters = discussionFilters(url);
  const query = discussionQuery(url, "issues");
  const [draft, setDraft] = useState(query);
  const selected = collection?.items.find(
    (item) => item.id === url.searchParams.get("saved"),
  );
  const workspace = useIssueWorkspace(selected);
  const changed =
    selected &&
    (selected.query !== query ||
      selected.sort !== filters.sort ||
      selected.direction !== filters.direction ||
      (selected.layout &&
        JSON.stringify(selected.layout) !== JSON.stringify(workspace.value)));
  const unapplied = draft.trim() !== query;
  const atLimit = !selected && (collection?.items.length ?? 0) >= 24;
  function href(values: Record<string, string | undefined>) {
    return repoHref(repo, {
      view: "issue-views",
      scope,
      saved: selected?.id,
      ...values,
    });
  }
  function viewHref(view?: View) {
    return repoHref(repo, {
      view: "issue-views",
      scope,
      saved: view?.id,
      q: view?.query,
      sort: view?.sort,
      direction: view?.direction,
    });
  }
  function begin(base: Collection) {
    if (!editable || (!selected && base.items.length >= 24)) return;
    mutation.reset();
    // Capture exactly the applied search and collection version. Retrying a lost
    // response must send the same identifier and write, rather than duplicate it.
    setEditor({
      base,
      value: {
        id: selected?.id ?? crypto.randomUUID(),
        name: selected?.name ?? "",
        icon: selected?.icon ?? "bookmark",
        query,
        sort: filters.sort,
        direction: filters.direction,
        layout: workspace.value,
      },
    });
  }
  useEffect(() => {
    if (
      !initial.current &&
      resource.data &&
      url.searchParams.get("new") === "1"
    ) {
      initial.current = true;
      begin(resource.data);
    }
  }, [resource.data, url.search]);
  async function update(base: Collection, items: View[], view?: View) {
    const result = await mutation.run<Collection>(path, "PUT", {
      version: base.version,
      items,
    });
    if (result) {
      setSaved(result);
      setEditor(undefined);
      navigate(viewHref(view));
    }
  }
  function discard() {
    setSaved(undefined);
    setEditor(undefined);
    mutation.reset();
    resource.retry();
  }
  const failure = mutation.error && (
    <div className="notice error" role="alert">
      <p>{mutation.error}</p>
      {mutation.conflict && (
        <Button variant="outline" onClick={discard}>
          Discard draft and reload views
        </Button>
      )}
    </div>
  );
  return (
    <section className="issues-page">
      <Dialog
        open={!!editor}
        onOpenChange={(open) => {
          if (!open && !mutation.pending) {
            setEditor(undefined);
            mutation.reset();
          }
        }}
      >
        <div className="issues-heading">
          <div>
            <h2>Views</h2>
            <p className="mt-2 mb-0 text-sm text-muted-foreground">
              Filter your issues, preview the results, then save a view for
              later.
            </p>
          </div>
          <div className="flex shrink-0 flex-wrap gap-2">
            <Button
              variant="outline"
              disabled={mutation.pending}
              onClick={() => {
                mutation.reset();
                navigate(viewHref());
              }}
            >
              <PlusIcon data-icon="inline-start" />
              New view
            </Button>
            <DialogTrigger asChild>
              <Button
                disabled={
                  !account ||
                  !editable ||
                  !collection ||
                  mutation.pending ||
                  mutation.conflict ||
                  unapplied ||
                  atLimit
                }
                onClick={() => collection && begin(collection)}
              >
                <BookmarkIcon data-icon="inline-start" />
                Save view
              </Button>
            </DialogTrigger>
          </div>
        </div>
        {account && !repo.public_read_only && (
          <ToggleGroup
            type="single"
            aria-label="View visibility"
            className="discussion-segments mt-4"
            spacing={0}
            value={shared ? "repository" : "personal"}
            disabled={mutation.pending}
            onValueChange={(value) => {
              if (!value) return;
              // Crossing the visibility boundary starts a clean draft. A
              // private query should never be published by switching tabs.
              navigate(
                repoHref(repo, {
                  view: "issue-views",
                  scope: value === "repository" ? value : undefined,
                }),
              );
            }}
          >
            <ToggleGroupItem value="personal">
              <LockKeyholeIcon />
              Personal
            </ToggleGroupItem>
            <ToggleGroupItem value="repository">
              <UsersIcon />
              Repository
            </ToggleGroupItem>
          </ToggleGroup>
        )}
        {shared && !editable && (
          <p className="mt-2 text-xs text-muted-foreground">
            {repo.archived
              ? "Archived repository views are read-only."
              : "Maintainers can save and delete repository views."}
          </p>
        )}
        {account ? (
          <Result
            state={{ ...resource, data: collection }}
            timingLabel="Issue views"
          >
            {(data) => (
              <div className="my-5 grid min-w-0 grid-cols-[minmax(0,1fr)_auto] items-center gap-x-3 gap-y-2 rounded-lg border p-3 sm:grid-cols-[auto_minmax(0,24rem)_auto_minmax(0,1fr)]">
                <label htmlFor={`${id}-saved`} className="text-sm font-medium">
                  Saved view
                </label>
                <FieldSelect
                  id={`${id}-saved`}
                  className="col-span-2 row-start-2 w-full sm:col-span-1 sm:col-start-2 sm:row-start-1"
                  label="Saved view"
                  value={selected?.id ?? "unsaved"}
                  disabled={mutation.pending}
                  options={[
                    {
                      value: "unsaved",
                      label: (
                        <span className="inline-flex min-w-0 items-center gap-2">
                          <BookmarkIcon aria-hidden="true" />
                          <span className="truncate">Unsaved view</span>
                        </span>
                      ),
                    },
                    ...data.items.map((item) => {
                      const Icon = viewIcons[item.icon].Icon;
                      return {
                        value: item.id,
                        label: (
                          <span className="inline-flex min-w-0 items-center gap-2">
                            <Icon aria-hidden="true" />
                            <span className="truncate">{item.name}</span>
                          </span>
                        ),
                      };
                    }),
                  ]}
                  onValueChange={(id) => {
                    mutation.reset();
                    navigate(
                      viewHref(data.items.find((item) => item.id === id)),
                    );
                  }}
                />
                <Badge
                  variant="secondary"
                  className="col-start-2 row-start-1 justify-self-end sm:col-start-3 sm:justify-self-start"
                >
                  {shared ? (
                    <>
                      <UsersIcon data-icon="inline-start" /> Members
                    </>
                  ) : (
                    <>
                      <LockKeyholeIcon data-icon="inline-start" /> Only you
                    </>
                  )}
                </Badge>
                {changed && (
                  <span
                    className="col-span-2 text-xs text-muted-foreground sm:col-span-4"
                    role="status"
                  >
                    Unsaved changes
                  </span>
                )}
                {!data.items.length && (
                  <span className="col-span-2 text-xs text-muted-foreground sm:col-span-4">
                    No saved views yet
                  </span>
                )}
                {selected && editable && (
                  <Button
                    className="col-span-2 justify-self-start sm:col-span-1 sm:col-start-4 sm:row-start-1 sm:justify-self-end"
                    variant="ghost"
                    size="sm"
                    aria-label={`Delete view ${selected.name}`}
                    disabled={mutation.pending || mutation.conflict}
                    onClick={() =>
                      void update(
                        data,
                        data.items.filter((item) => item.id !== selected.id),
                      )
                    }
                  >
                    <Trash2Icon data-icon="inline-start" />
                    Delete view
                  </Button>
                )}
              </div>
            )}
          </Result>
        ) : (
          <p className="notice">Sign in to save personal issue searches.</p>
        )}
        {atLimit && (
          <p role="status" className="notice">
            You have 24 views. Delete a view before saving another.
          </p>
        )}
        {!editor && failure}
        <DiscussionSearch
          repo={repo}
          label="Search issues"
          placeholder="Filter issues to build your view"
          value={query}
          onDraftChange={setDraft}
          onSearch={(q) =>
            navigate(href({ ...filters, q: q || "is:issue is:open" }))
          }
        />
        {unapplied && (
          <p className="mb-4 text-xs text-muted-foreground" role="status">
            Press Enter or choose Search to apply your filters before saving.
          </p>
        )}
        <DiscussionResults
          repo={repo}
          csrf={csrf}
          url={url}
          view="issues"
          workspace={workspace}
          href={href}
        />
        {editor && (
          <DialogContent showCloseButton={!mutation.pending}>
            <form
              className="grid min-w-0 gap-4"
              onSubmit={(event) => {
                event.preventDefault();
                const view = {
                  ...editor.value,
                  name: editor.value.name.trim(),
                };
                const exists = editor.base.items.some(
                  (item) => item.id === view.id,
                );
                void update(
                  editor.base,
                  exists
                    ? editor.base.items.map((item) =>
                        item.id === view.id ? view : item,
                      )
                    : [...editor.base.items, view],
                  view,
                );
              }}
            >
              <DialogHeader>
                <DialogTitle>
                  {selected ? "Save changes to view" : "Save a view"}
                </DialogTitle>
                <DialogDescription>
                  {shared
                    ? "All repository members can see these filters and sort order. Maintainers can edit this view."
                    : "Save these applied filters and sort order. Only you can see this view."}
                </DialogDescription>
              </DialogHeader>
              <FieldGroup className="grid grid-cols-[auto_minmax(0,1fr)] items-start gap-3">
                <Field className="w-auto">
                  <FieldLabel htmlFor={`${id}-icon`}>Icon</FieldLabel>
                  <ViewIconPicker
                    id={`${id}-icon`}
                    value={editor.value.icon}
                    disabled={mutation.pending}
                    onChange={(icon) =>
                      setEditor({ ...editor, value: { ...editor.value, icon } })
                    }
                  />
                </Field>
                <Field className="min-w-0">
                  <FieldLabel htmlFor={`${id}-name`}>View name</FieldLabel>
                  <Input
                    id={`${id}-name`}
                    autoFocus
                    required
                    maxLength={80}
                    value={editor.value.name}
                    disabled={mutation.pending}
                    placeholder="For example, Bugs to triage"
                    onChange={(event) =>
                      setEditor({
                        ...editor,
                        value: { ...editor.value, name: event.target.value },
                      })
                    }
                  />
                </Field>
              </FieldGroup>
              <div className="min-w-0 rounded-md border bg-muted/30 p-3 text-xs text-muted-foreground">
                <p className="mb-2 font-medium">Applied filters</p>
                <p className="m-0 font-mono wrap-anywhere">
                  {editor.value.query}
                </p>
                <p className="mt-2 mb-0">
                  Sort: {editor.value.sort} ·{" "}
                  {editor.value.direction === "asc"
                    ? "Ascending"
                    : "Descending"}
                </p>
                {editor.value.layout && (
                  <p className="mt-1 capitalize">
                    {editor.value.layout.mode} layout ·{" "}
                    {editor.value.layout.group === "None"
                      ? editor.value.layout.mode === "board"
                        ? "Group by state"
                        : "Default order"
                      : "Group by " + editor.value.layout.group}
                  </p>
                )}
              </div>
              {failure}
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={mutation.pending}
                  onClick={() => {
                    setEditor(undefined);
                    mutation.reset();
                  }}
                >
                  Cancel
                </Button>
                <Button
                  type="submit"
                  disabled={
                    mutation.pending ||
                    mutation.conflict ||
                    !editor.value.name.trim()
                  }
                >
                  Save view
                </Button>
              </DialogFooter>
            </form>
          </DialogContent>
        )}
      </Dialog>
    </section>
  );
}
