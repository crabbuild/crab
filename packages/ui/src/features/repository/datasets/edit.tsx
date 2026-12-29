import { exactJson } from "@/lib/exact-json";
import { Disclosure } from "@/components/ui/collapsible";
import { FieldSelect } from "@/components/ui/field-select";
import { Label } from "@/components/ui/label";
import { useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { endpoint, useRequest } from "@/lib/api";
import type { FilePreview } from "@/lib/contracts";
import { repoHref } from "@/lib/repository-route";
import { useRequestLifetime } from "@/lib/request-lifetime";
import { useFileCommands } from "../files/commands";
import { storedContent } from "../files/content";
import type { DatasetRow } from "./chart-data";
import { editCells, type CellEdit } from "./cell";
import type { StudioView } from "./views";

export type EditTarget = { branch: string; path_hex: string };

export function EditRow({
  view,
  target,
  current,
  staged,
  setStaged,
  classes,
}: {
  staged: CellEdit[];
  setStaged: (changes: CellEdit[]) => void;
  classes?: Record<string, string[]>;
  view: StudioView;
  target: EditTarget;
  current: DatasetRow;
}) {
  const { repo, rev } = view;
  const { path_hex, branch } = target;
  const [open, setOpen] = useState(false);
  const source = useRequest<FilePreview>(
    open ? endpoint(repo, "file-preview", { rev, path_hex }) : null,
    repo.id,
  );
  const commands = useFileCommands();
  const capture = useRequestLifetime({ scope: repo.id + rev, route: true });
  const fields = Object.keys(current.row).filter(
    (field) =>
      current.row[field] === null || typeof current.row[field] !== "object",
  );
  const [preferred, setField] = useState<string>();
  const field =
    preferred !== undefined && fields.includes(preferred)
      ? preferred
      : fields[0];
  const row = current.row_idx;
  const selected = staged.find((e) => e.row === row && e.field === field);
  const [draft, setDraft] = useState<CellEdit>();
  const expected = current.row[field];
  const initial = selected?.input ?? exactJson(expected);
  const input =
    draft?.row === row && draft.field === field ? draft.input : initial;
  const dirty = !!fields.length && input.trim() !== initial;
  const [newBranch, setBranch] = useState("");
  const [error, setError] = useState("");
  if (!fields.length && !staged.length) return null;
  const data = source.data;
  function validate(changes: CellEdit[]) {
    if (data?.preview.state !== "inline") return;
    try {
      const content = editCells(data.preview.text, changes, classes);
      setError("");
      return content;
    } catch (err) {
      setError(
        err instanceof SyntaxError
          ? "Enter a valid JSON value. Quote strings."
          : err instanceof Error
            ? err.message
            : "Unable to edit this field.",
      );
    }
  }
  const change = { row, field, expected, input: input?.trim() };
  function stage() {
    const changes = [...staged.filter((e) => e !== selected), change];
    if (validate(changes) === undefined) return;
    setStaged(changes);
    setDraft(undefined);
  }
  return (
    <Disclosure
      className="text-sm"
      onOpenChange={setOpen}
      summaryClassName="font-medium"
      summary={
        staged.length
          ? "Edit cells · " + staged.length + " staged"
          : "Edit a cell on a new branch"
      }
    >
      {open &&
        (source.loading ? (
          "Checking source…"
        ) : data?.commit === rev &&
          data.preview.state === "inline" &&
          /^100(644|755)$/.test(data.mode) &&
          !storedContent(data.classification) ? (
          <form
            className="mt-2 grid gap-2"
            onSubmit={async (event) => {
              event.preventDefault();
              if (
                commands.locked ||
                data.preview.state !== "inline" ||
                !newBranch.trim()
              )
                return;
              if (staged.length && dirty) return;
              const changes = staged.length ? staged : [change];
              const content = validate(changes);
              if (content === undefined) return;
              const message =
                changes.length === 1
                  ? "Edit " +
                    view.split +
                    " row " +
                    (changes[0].row + 1) +
                    " in Data Studio"
                  : "Edit " +
                    changes.length +
                    " cells in " +
                    view.split +
                    " in Data Studio";
              const lifetime = capture();
              const result = await commands.text(
                repo,
                "PATCH",
                {
                  branch,
                  expected_head: rev,
                  new_branch: newBranch.trim(),
                  expected_blob: data.oid,
                  path_hex,
                  content,
                  message,
                },
                lifetime.current,
              );
              if (lifetime.current() && result)
                window.location.assign(
                  repoHref(repo, {
                    view: "pulls",
                    pull: "new",
                    base: branch,
                    head: result.branch,
                    title: message,
                  }),
                );
            }}
          >
            <p className="text-xs text-muted-foreground">
              Stage changes across rows on this page, then review them together.
              Leaving the table clears staged changes.
            </p>
            {!!fields.length && (
              <>
                <Label className="grid gap-1.5">
                  Field
                  <FieldSelect
                    label="Field"
                    className="w-full"
                    value={String(fields.indexOf(field))}
                    onValueChange={(next) => {
                      setField(fields[Number(next)]);
                      setDraft(undefined);
                      setError("");
                    }}
                    options={fields.map((value, i) => ({
                      value: String(i),
                      label: value || '""',
                    }))}
                  />
                </Label>
                <Label className="grid gap-1.5">
                  JSON value
                  <Input
                    required
                    value={input}
                    onChange={(e) => {
                      setDraft({ row, field, expected, input: e.target.value });
                      setError("");
                    }}
                  />
                </Label>
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={stage}
                  disabled={!dirty || commands.locked}
                >
                  {selected ? "Update staged change" : "Stage change"}
                </Button>
              </>
            )}
            {staged.length > 0 && (
              <section
                aria-label="Staged changes"
                className="min-w-0 rounded-md border p-2"
              >
                <p role="status" className="font-medium">
                  {staged.length} staged
                </p>
                <ul className="max-h-60 divide-y overflow-y-auto text-xs">
                  {staged.map((edit, i) => (
                    <li key={i} className="grid gap-1 py-2 break-all">
                      <span>
                        Row {edit.row + 1} · {edit.field || '""'}
                      </span>
                      <del className="font-mono text-destructive">
                        <span className="sr-only">Before </span>
                        {exactJson(edit.expected)}
                      </del>
                      <ins className="font-mono text-success">
                        <span className="sr-only">After </span>
                        {edit.input}
                      </ins>
                      <Button
                        type="button"
                        size="xs"
                        variant="outline"
                        disabled={commands.locked}
                        aria-label={
                          "Remove row " + (edit.row + 1) + " " + edit.field
                        }
                        onClick={() => {
                          if (edit === selected) setDraft(undefined);
                          setStaged(staged.filter((item) => item !== edit));
                          setError("");
                        }}
                      >
                        Remove
                      </Button>
                    </li>
                  ))}
                </ul>
                {dirty && (
                  <p>
                    Stage the current value or restore it before committing.
                  </p>
                )}
              </section>
            )}
            <Label className="grid gap-1.5">
              New branch
              <Input
                value={newBranch}
                onChange={(e) => setBranch(e.target.value)}
                required
              />
            </Label>
            {(error || commands.error) && (
              <p role="alert">{error || commands.error}</p>
            )}
            <Button
              type="submit"
              size="sm"
              disabled={
                commands.locked ||
                !newBranch.trim() ||
                (staged.length ? dirty : !dirty)
              }
            >
              Commit and review
            </Button>
          </form>
        ) : (
          <p>
            Editing requires an inline UTF-8 JSON Lines file stored directly in
            Git.
          </p>
        ))}
    </Disclosure>
  );
}
