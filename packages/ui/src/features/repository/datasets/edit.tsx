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
import { editCell } from "./cell";
import type { StudioView } from "./views";

export type EditTarget = { branch: string; path_hex: string };

export function EditRow({
  view,
  target,
  current,
}: {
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
  const [field, setField] = useState(fields[0]);
  const [newBranch, setBranch] = useState("");
  const [error, setError] = useState("");
  if (!fields.length) return null;
  const data = source.data;
  return (
    <details
      className="text-sm"
      onToggle={(e) => setOpen(e.currentTarget.open)}
    >
      <summary className="cursor-pointer font-medium">
        Edit a cell on a new branch
      </summary>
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
              const raw = String(
                new FormData(event.currentTarget).get("value"),
              );
              let content;
              try {
                content = editCell(
                  data.preview.text,
                  current.row_idx,
                  field,
                  current.row[field],
                  raw,
                );
                setError("");
              } catch (err) {
                setError(
                  err instanceof SyntaxError
                    ? "Enter a valid JSON value. Quote strings."
                    : err instanceof Error
                      ? err.message
                      : "Unable to edit this field.",
                );
                return;
              }
              const message =
                "Edit " +
                view.split +
                " row " +
                (current.row_idx + 1) +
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
            <label>
              Field
              <select
                className="block w-full rounded-md border p-2"
                value={field}
                onChange={(e) => setField(e.target.value)}
              >
                {fields.map((f) => (
                  <option key={f}>{f}</option>
                ))}
              </select>
            </label>
            <label>
              JSON value
              <Input
                key={field}
                name="value"
                required
                defaultValue={JSON.stringify(current.row[field])}
              />
            </label>
            <label>
              New branch
              <Input
                value={newBranch}
                onChange={(e) => setBranch(e.target.value)}
                required
              />
            </label>
            {(error || commands.error) && (
              <p role="alert">{error || commands.error}</p>
            )}
            <Button
              type="submit"
              size="sm"
              disabled={commands.locked || !newBranch.trim()}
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
    </details>
  );
}
