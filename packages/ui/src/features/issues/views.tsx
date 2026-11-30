import { useEffect, useRef, useState } from "react";
import { BookmarkIcon, PlusIcon, Trash2Icon } from "lucide-react";
import { Link } from "@/components/navigation/link";
import { Result } from "@/components/request/result";
import { useMutation } from "@/components/discussion/mutations";
import {
  discussionFilters,
  discussionQuery,
  discussionSortOptions,
} from "@/components/discussion/list";
import { Button } from "@/components/ui/button";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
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
  function create(base: Collection) {
    if (base.items.length >= 24) return;
    const filters = discussionFilters(url);
    mutation.reset();
    setEditor({
      base,
      value: {
        id: crypto.randomUUID(),
        name: "",
        query: discussionQuery(url, "issues"),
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
      create(resource.data);
    }
  }, [resource.data, url.search]);
  async function update(base: Collection, items: View[]) {
    const result = await mutation.run<Collection>(path, "PUT", {
      version: base.version,
      items,
    });
    if (result) {
      setSaved(result);
      setEditor(undefined);
      if (url.searchParams.get("new") === "1")
        navigate(repoHref(repo, { view: "issue-views" }));
    }
  }
  if (!account)
    return (
      <section className="issues-page">
        <h2>Views</h2>
        <p className="muted">Sign in to save personal issue searches.</p>
      </section>
    );
  return (
    <section className="issues-page">
      <div className="issues-heading">
        <div>
          <h2>Views</h2>
          <p className="mt-2 mb-0 text-sm text-muted-foreground">
            Your saved issue searches for this repository. Only you can see
            them.
          </p>
        </div>
        <Button
          disabled={
            !collection || mutation.pending || collection.items.length >= 24
          }
          onClick={() => collection && create(collection)}
        >
          <PlusIcon data-icon="inline-start" />
          New view
        </Button>
      </div>
      {collection?.items.length === 24 && (
        <p role="status" className="notice">
          You have 24 views. Delete a view before saving another.
        </p>
      )}
      {mutation.error && (
        <div className="notice error" role="alert">
          <p>{mutation.error}</p>
          {mutation.conflict && (
            <Button
              variant="outline"
              onClick={() => {
                setSaved(undefined);
                setEditor(undefined);
                mutation.reset();
                resource.retry();
              }}
            >
              Discard draft and reload views
            </Button>
          )}
        </div>
      )}
      {editor && (
        <form
          className="panel mb-5 grid gap-4"
          aria-label={
            editor.base.items.some((v) => v.id === editor.value.id)
              ? "Edit view"
              : "New view"
          }
          onSubmit={(event) => {
            event.preventDefault();
            const view = {
              ...editor.value,
              name: editor.value.name.trim(),
              query: editor.value.query.trim(),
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
            );
          }}
        >
          <label className="grid gap-2 text-sm font-medium">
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
          <label className="grid gap-2 text-sm font-medium">
            Issue filters
            <Input
              required
              maxLength={256}
              value={editor.value.query}
              disabled={mutation.pending}
              placeholder="is:issue is:open label:bug"
              onChange={(event) =>
                setEditor({
                  ...editor,
                  value: { ...editor.value, query: event.target.value },
                })
              }
            />
          </label>
          <p className="m-0 text-xs text-muted-foreground">
            Use the same search filters as Issues, including author:@me, labels,
            and milestones.
          </p>
          <div className="flex flex-wrap gap-4">
            <label className="grid gap-2 text-sm font-medium">
              Sort by
              <FieldSelect
                label="Sort by"
                value={editor.value.sort}
                disabled={mutation.pending}
                options={discussionSortOptions}
                onValueChange={(sort) =>
                  setEditor({ ...editor, value: { ...editor.value, sort } })
                }
              />
            </label>
            <label className="grid gap-2 text-sm font-medium">
              Order
              <FieldSelect
                label="Order"
                value={editor.value.direction}
                disabled={mutation.pending}
                options={[
                  { value: "desc", label: "Descending" },
                  { value: "asc", label: "Ascending" },
                ]}
                onValueChange={(direction) =>
                  setEditor({
                    ...editor,
                    value: { ...editor.value, direction },
                  })
                }
              />
            </label>
          </div>
          <div className="flex gap-2">
            <Button
              type="submit"
              disabled={
                mutation.pending ||
                mutation.conflict ||
                !editor.value.name.trim() ||
                !editor.value.query.trim()
              }
            >
              Save view
            </Button>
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
          </div>
        </form>
      )}
      <Result
        state={{ ...resource, data: collection }}
        timingLabel="Issue views"
      >
        {(data) =>
          data.items.length ? (
            <ul
              className="m-0 list-none divide-y rounded-md border p-0"
              aria-label="Saved issue views"
            >
              {data.items.map((view) => (
                <li
                  key={view.id}
                  className="flex flex-wrap items-center justify-between gap-3 p-4"
                >
                  <div className="min-w-0 flex-1">
                    <Link
                      className="inline-flex max-w-full items-center gap-2 font-semibold"
                      href={repoHref(repo, {
                        view: "issues",
                        q: view.query,
                        sort: view.sort,
                        direction: view.direction,
                      })}
                    >
                      <BookmarkIcon
                        className="size-4 shrink-0"
                        aria-hidden="true"
                      />
                      <span className="min-w-0 break-words">{view.name}</span>
                    </Link>
                    <p className="mt-1 mb-0 break-words text-sm text-muted-foreground">
                      {view.query}
                    </p>
                  </div>
                  <div className="flex gap-2">
                    <Button
                      variant="outline"
                      size="sm"
                      aria-label={`Edit view ${view.name}`}
                      disabled={mutation.pending}
                      onClick={() => {
                        mutation.reset();
                        setEditor({ base: data, value: { ...view } });
                      }}
                    >
                      Edit
                    </Button>
                    <Button
                      variant="ghost"
                      size="sm"
                      aria-label={`Delete view ${view.name}`}
                      disabled={mutation.pending || mutation.conflict}
                      onClick={() =>
                        void update(
                          data,
                          data.items.filter((item) => item.id !== view.id),
                        )
                      }
                    >
                      <Trash2Icon data-icon="inline-start" />
                      Delete
                    </Button>
                  </div>
                </li>
              ))}
            </ul>
          ) : (
            <div className="panel py-10 text-center">
              <BookmarkIcon
                className="mx-auto mb-3 size-5 text-muted-foreground"
                aria-hidden="true"
              />
              <h3>No views yet</h3>
              <p className="text-sm text-muted-foreground">
                Create a view here, or choose Save view after filtering your
                issues.
              </p>
            </div>
          )
        }
      </Result>
    </section>
  );
}
