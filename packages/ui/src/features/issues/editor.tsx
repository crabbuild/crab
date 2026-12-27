import { useState, type DragEvent } from "react";
import { GripVertical, Undo2, Pencil } from "lucide-react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { useMutation } from "@/components/discussion/mutations";
import { endpoint, request, type Repository } from "@/lib/api";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { useProjectCommands } from "@/features/projects/commands";
import type { Command } from "@/features/projects/model";
import type { Issue, IssueListItem } from "./model";
import type { Tree } from "./hierarchy";
import { planOrder, type Placement } from "./ordering";

type Parent = Extract<Command, { kind: "parent" }>;
type Reorder = {
  kind: "order";
  child: number;
  parent: number;
  placement: Placement;
  expected: number[];
};
type Rename = { kind: "rename"; child: number; title: string; version: number };
type StateChange = {
  kind: "state";
  child: number;
  version: number;
  state: Issue["state"];
  reason?: "completed" | "not_planned";
};
type Undo = Parent | Reorder | Rename | StateChange;
type Target = { number: number; mode: "inside" | "before" | "after" };

export function useIssueEditor(
  repo: Repository,
  csrf: string,
  scope: string,
  refresh: () => void,
) {
  const [editor, setEditor] = useState<{
    number: number;
    mode: "move" | "rename";
  }>();
  const [undo, setUndo] = useState<Undo>();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string>();
  const [drag, setDrag] = useState<IssueListItem>();
  const [target, setTarget] = useState<Target>();
  const commands = useProjectCommands();
  const mutation = useMutation(csrf, repo);
  function endDrag() {
    setDrag(undefined);
    setTarget(undefined);
  }
  function cancel() {
    setEditor(undefined);
    mutation.reset();
    setMessage(undefined);
    endDrag();
  }
  const capture = useRequestLifetime({
    scope,
    reset: () => {
      cancel();
      setBusy(false);
      setUndo(undefined);
    },
  });
  const locked = busy || commands.locked || mutation.pending;
  async function apply(change: Undo, inverse?: Undo) {
    if (locked) return;
    const lifetime = capture();
    setBusy(true);
    setMessage(undefined);
    mutation.reset();
    try {
      const { child } = change;
      let version: number;
      if (change.kind === "rename" || change.kind === "state") {
        const result = await mutation.run<Issue>(
          endpoint(repo, "issues/" + child),
          "PATCH",
          change.kind === "rename"
            ? { version: change.version, title: change.title }
            : {
                version: change.version,
                state: change.state,
                state_reason: change.reason,
              },
        );
        if (!result || !lifetime.current()) return;
        version = result.version;
      } else {
        let command: Command;
        if (change.kind === "order") {
          const { parent, placement, expected } = change;
          const { data } = await request<{
            hierarchy: Tree;
            can_manage: boolean;
          }>(
            endpoint(repo, "issues/" + parent + "/hierarchy", { limit: "100" }),
            AbortSignal.timeout(15000),
            repo.id,
            undefined,
            undefined,
            lifetime.current,
          );
          lifetime.check();
          const ids = data.hierarchy.children.map((c) => c.subject.number);
          const token = data.hierarchy.order_token;
          if (
            !data.can_manage ||
            !token ||
            (expected.length &&
              (ids.length !== expected.length ||
                expected.some((id, i) => ids[i] !== id)))
          )
            throw new Error(
              "The branch changed. Refresh before moving issues.",
            );
          const plan = planOrder(ids, child, placement);
          if (!plan) return;
          if (!expected.length)
            inverse = {
              kind: "order",
              child,
              parent,
              placement: plan.inverse,
              expected: plan.expected,
            };
          command = {
            kind: "reorder_sub_issue",
            parent,
            child,
            ...placement,
            order_token: token,
          };
        } else command = change;
        const result = await commands.submit(repo, command);
        if (!lifetime.current() || result?.outcome !== "applied") {
          if (lifetime.current() && result?.outcome === "rejected")
            setMessage(result.reason);
          return;
        }
        version = result.version;
      }
      cancel();
      setUndo(
        inverse && inverse.kind !== "order" ? { ...inverse, version } : inverse,
      );
      setMessage(inverse ? "Updated #" + child : "Undid change to #" + child);
      refresh();
    } catch (error) {
      if (lifetime.current())
        setMessage(
          error instanceof Error
            ? error.message
            : "Could not update this issue.",
        );
    } finally {
      if (lifetime.current()) setBusy(false);
    }
  }
  function move(item: IssueListItem, parent: number | null) {
    const edge = item.hierarchy;
    if (!edge || parent === edge.parent || parent === item.number) return;
    const prior: Parent = {
      kind: "parent",
      child: item.number,
      parent: edge.parent,
      version: edge.version,
    };
    void apply(
      { ...prior, parent },
      { ...prior, restore_priority: edge.priority },
    );
  }
  function reorder(item: IssueListItem, placement: Placement) {
    const parent = item.hierarchy?.parent;
    if (parent)
      void apply({
        kind: "order",
        child: item.number,
        parent,
        placement,
        expected: [],
      });
  }
  function row(
    item: IssueListItem,
    items: IssueListItem[],
    organizing: boolean,
  ) {
    const id = item.number;
    const parent = item.hierarchy?.parent;
    const editing = editor?.number === id;
    const siblings = parent
      ? items.filter((i) => i.hierarchy?.parent === parent)
      : [];
    const index = siblings.indexOf(item);
    const previous = siblings[index - 1],
      next = siblings[index + 1];
    function drop(event: DragEvent, save: boolean) {
      if (!drag || drag.number === id || locked) return;
      const box = event.currentTarget.getBoundingClientRect();
      const y = (event.clientY - box.top) / box.height;
      const sibling = parent && drag.hierarchy?.parent === parent;
      const mode =
        sibling && y < 0.28
          ? "before"
          : sibling && y > 0.72
            ? "after"
            : "inside";
      if (mode === "inside" && drag.hierarchy?.parent === id) return;
      event.preventDefault();
      if (!save) {
        setTarget({ number: id, mode });
        return;
      }
      endDrag();
      if (mode === "inside") move(drag, id);
      else reorder(drag, { sibling: id, position: mode });
    }
    const handle = organizing && (
      <Button
        size="icon-sm"
        variant="ghost"
        className="cursor-grab text-muted-foreground"
        aria-label={"Move issue #" + id}
        title="Drag or click to move"
        disabled={locked || !!editor}
        draggable={!locked && !editor}
        onDragStart={(event) => {
          event.dataTransfer.effectAllowed = "move";
          event.dataTransfer.setData("text/plain", "#" + id);
          setDrag(item);
        }}
        onDragEnd={endDrag}
        onClick={() => setEditor({ number: id, mode: "move" })}
      >
        <GripVertical />
      </Button>
    );
    const rename = item.can_edit && (
      <Button
        size="icon-sm"
        variant="ghost"
        title="Edit title"
        aria-label={"Edit title of #" + id}
        disabled={locked || !!editor}
        onClick={() => setEditor({ number: id, mode: "rename" })}
      >
        <Pencil />
      </Button>
    );
    const closed = item.state === "closed";
    const state = (
      <Button
        variant="outline"
        size="xs"
        disabled={locked || !!editor}
        aria-label={(closed ? "Reopen" : "Close") + " issue #" + id}
        onClick={() => {
          const prior: StateChange = {
            kind: "state",
            child: id,
            version: item.version,
            state: item.state,
            reason:
              closed && item.state_reason === "not_planned"
                ? "not_planned"
                : closed
                  ? "completed"
                  : undefined,
          };
          void apply(
            {
              ...prior,
              state: closed ? "open" : "closed",
              reason: closed ? undefined : "completed",
            },
            prior,
          );
        }}
      >
        {closed ? "Reopen" : "Close"}
      </Button>
    );
    const field = editing && (
      <form
        className="inline-flex max-w-full flex-wrap items-center gap-1 align-middle"
        onKeyDown={(event) => {
          if (event.key === "Escape" && !busy) cancel();
        }}
        onSubmit={(event) => {
          event.preventDefault();
          const value = String(
            new FormData(event.currentTarget).get("value"),
          ).trim();
          if (editor.mode === "move") move(item, Number(value));
          else if (value && value !== item.title) {
            const old: Rename = {
              kind: "rename",
              child: id,
              version: item.version,
              title: item.title,
            };
            void apply({ ...old, title: value }, old);
          } else if (value) cancel();
        }}
      >
        {editor.mode === "rename" ? (
          <Input
            autoFocus
            name="value"
            aria-label={"Title of #" + id}
            required
            className="min-w-32 flex-1"
            defaultValue={item.title}
          />
        ) : (
          <>
            {previous && (
              <Button
                size="xs"
                variant="outline"
                disabled={locked}
                onClick={() =>
                  reorder(item, {
                    sibling: previous.number,
                    position: "before",
                  })
                }
              >
                Move up
              </Button>
            )}
            {next && (
              <Button
                size="xs"
                variant="outline"
                disabled={locked}
                onClick={() =>
                  reorder(item, { sibling: next.number, position: "after" })
                }
              >
                Move down
              </Button>
            )}
            {parent && (
              <Button
                size="xs"
                variant="outline"
                disabled={locked}
                onClick={() => move(item, null)}
              >
                Make root
              </Button>
            )}
            <Input
              name="value"
              type="number"
              min="1"
              required
              autoFocus
              aria-label="New parent number"
              placeholder="Parent #"
              className="w-28"
            />
          </>
        )}
        <Button size="xs" type="submit" disabled={locked}>
          {editor.mode === "rename" ? "Save" : "Move"}
        </Button>
        <Button size="xs" variant="ghost" disabled={busy} onClick={cancel}>
          Cancel
        </Button>
      </form>
    );
    return {
      handle,
      rename,
      state,
      field,
      dropProps: organizing
        ? {
            "data-drop": target?.number === id ? target.mode : undefined,
            onDragOver: (e: DragEvent) => drop(e, false),
            onDrop: (e: DragEvent) => drop(e, true),
          }
        : undefined,
    };
  }
  const feedback = mutation.error || message;
  const status = (drag || feedback || undo || busy) && (
    <div
      role="status"
      className="flex flex-wrap items-center gap-2 border-b bg-muted/40 px-4 py-2 text-xs"
    >
      {drag ? (
        <>
          <span>
            {target
              ? "Move #" +
                drag.number +
                " " +
                (target.mode === "inside" ? "under" : target.mode) +
                " #" +
                target.number
              : "Drop on an issue to nest it, or on a sibling’s edge to reorder."}
          </span>
          {drag.hierarchy?.parent && (
            <span
              className="rounded border border-dashed px-4 py-2"
              onDragOver={(event) => {
                event.preventDefault();
                setTarget(undefined);
              }}
              onDrop={(event) => {
                event.preventDefault();
                move(drag, null);
                endDrag();
              }}
            >
              Drop to make root
            </span>
          )}
        </>
      ) : busy ? (
        "Saving…"
      ) : (
        <>
          {feedback}
          {undo && (
            <Button
              variant="outline"
              size="xs"
              disabled={locked || !!editor}
              onClick={() => void apply(undo)}
            >
              <Undo2 />
              Undo
            </Button>
          )}
          {(mutation.conflict || message?.includes("changed")) && (
            <Button
              variant="outline"
              size="xs"
              onClick={() => {
                cancel();
                refresh();
              }}
            >
              Refresh
            </Button>
          )}
        </>
      )}
    </div>
  );
  return { row, status, cancel, locked, editing: !!editor || busy };
}
