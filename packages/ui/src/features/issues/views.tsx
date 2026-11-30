import { useEffect, useRef, useState } from "react";
import {
  BookmarkIcon,
  LockKeyholeIcon,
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
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "@/components/ui/dialog";
import {
  endpoint,
  navigate,
  privateRequest,
  useRequest,
  type Repository,
} from "@/lib/api";
import { repoHref } from "@/lib/repository-route";

type View = {
  id: string;
  name: string;
  query: string;
  sort: string;
  direction: string;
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
  const path = endpoint(repo, "issue-views");
  const resource = useRequest<Collection>(
    account ? path : null,
    repo.id,
    privateRequest<Collection>,
  );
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
  const changed =
    selected &&
    (selected.query !== query ||
      selected.sort !== filters.sort ||
      selected.direction !== filters.direction);
  const unapplied = draft.trim() !== query;
  const atLimit = !selected && (collection?.items.length ?? 0) >= 24;
  function href(values: Record<string, string | undefined>) {
    return repoHref(repo, {
      view: "issue-views",
      saved: selected?.id,
      ...values,
    });
  }
  function viewHref(view?: View) {
    return repoHref(repo, {
      view: "issue-views",
      saved: view?.id,
      q: view?.query,
      sort: view?.sort,
      direction: view?.direction,
    });
  }
  function begin(base: Collection) {
    if (!selected && base.items.length >= 24) return;
    mutation.reset();
    // Capture exactly the applied search and collection version. Retrying a lost
    // response must send the same identifier and write, rather than duplicate it.
    setEditor({
      base,
      value: {
        id: selected?.id ?? crypto.randomUUID(),
        name: selected?.name ?? "",
        query,
        sort: filters.sort,
        direction: filters.direction,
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
        {account ? (
          <Result
            state={{ ...resource, data: collection }}
            timingLabel="Issue views"
          >
            {(data) => (
              <div className="my-5 flex min-w-0 flex-wrap items-center gap-3 rounded-lg border bg-muted/30 p-3">
                <div className="grid min-w-0 flex-1 gap-1.5 sm:max-w-sm">
                  <span className="text-xs font-medium text-muted-foreground">
                    Saved view
                  </span>
                  <FieldSelect
                    className="w-full"
                    label="Saved view"
                    value={selected?.id ?? "unsaved"}
                    disabled={mutation.pending}
                    options={[
                      { value: "unsaved", label: "Unsaved view" },
                      ...data.items.map((item) => ({
                        value: item.id,
                        label: item.name,
                      })),
                    ]}
                    onValueChange={(id) => {
                      mutation.reset();
                      navigate(
                        viewHref(data.items.find((item) => item.id === id)),
                      );
                    }}
                  />
                </div>
                <span className="inline-flex items-center gap-1.5 text-xs text-muted-foreground">
                  <LockKeyholeIcon className="size-3.5" aria-hidden="true" />
                  Only you
                </span>
                {changed && (
                  <span className="text-xs text-muted-foreground" role="status">
                    Unsaved changes
                  </span>
                )}
                {!data.items.length && (
                  <span className="text-xs text-muted-foreground">
                    No saved views yet
                  </span>
                )}
                {selected && (
                  <Button
                    className="sm:ml-auto"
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
                  Save these applied filters and sort order. Only you can see
                  this view.
                </DialogDescription>
              </DialogHeader>
              <label className="grid min-w-0 gap-2 text-sm font-medium">
                View name
                <Input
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
              </label>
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
