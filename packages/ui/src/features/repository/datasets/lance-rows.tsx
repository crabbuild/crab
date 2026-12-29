import { createContext, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Textarea } from "@/components/ui/textarea";
import { endpoint, requestExactIntegers, useRequest } from "@/lib/api";
import { exactJson, parseExactJson } from "@/lib/exact-json";
import type { DatasetRow } from "./chart-data";
import type { StudioView } from "./views";

export type Change =
  | { op: "append"; values: string }
  | { op: "update"; row_idx: number; values: string }
  | { op: "delete"; row_idx: number };
export type Action =
  | { op: "append" }
  | { op: "update" | "delete"; row_idx: number };
export type Difference = { row_idx?: number; before?: string; after?: string };
type Column = { name: string; type?: string };
type Row = DatasetRow["row"];

export const RowActions = createContext<((action: Action) => void) | null>(
  null,
);

function fields(text: string): Row {
  const row = parseExactJson(text);
  if (!row || typeof row !== "object" || Array.isArray(row))
    throw new Error("Invalid row");
  return row as Row;
}

function CellValue({ value }: { value: unknown }) {
  const text = exactJson(value);
  if (text.length <= 72) return <>{text}</>;
  return (
    <details>
      <summary className="cursor-pointer font-sans text-xs font-medium">
        {Array.isArray(value)
          ? value.length.toLocaleString() + " values"
          : "Full value"}
      </summary>
      {text}
    </details>
  );
}

export function RowDiff({ diff }: { diff: Difference[] }) {
  return (
    <section aria-label="Row changes" className="min-w-0 space-y-3">
      {diff.map(({ row_idx, before, after }, i) => {
        const prev = before ? fields(before) : undefined;
        const next = after ? fields(after) : undefined;
        const names = Object.keys(next ?? prev ?? {}).filter(
          (name) =>
            !prev || !next || exactJson(prev[name]) !== exactJson(next[name]),
        );
        return (
          <article key={i} className="overflow-hidden rounded-lg border">
            <h4 className="flex items-center gap-2 bg-muted/40 px-3 py-2 text-xs font-medium">
              {row_idx === undefined ? (
                <span className="text-success">+ Append row</span>
              ) : next ? (
                <span className="text-info">
                  Update row {(row_idx + 1).toLocaleString()}
                </span>
              ) : (
                <span className="text-destructive">
                  − Delete row {(row_idx + 1).toLocaleString()}
                </span>
              )}
              {prev && next && (
                <span className="ml-auto text-muted-foreground">
                  {names.length} {names.length === 1 ? "field" : "fields"}{" "}
                  changed
                </span>
              )}
            </h4>
            <table className="w-full table-fixed border-t text-left text-xs">
              <thead className="text-muted-foreground">
                <tr>
                  <th className="w-1/4 p-2">Column</th>
                  <th className="p-2">Before</th>
                  <th className="p-2">After</th>
                </tr>
              </thead>
              <tbody>
                {names.map((name) => (
                  <tr className="border-t align-top" key={name}>
                    <th scope="row" className="p-2 font-medium break-all">
                      {name}
                    </th>
                    <td className="bg-destructive/5 p-2 font-mono break-all whitespace-pre-wrap">
                      {prev ? <CellValue value={prev[name]} /> : "—"}
                    </td>
                    <td className="bg-success/5 p-2 font-mono break-all whitespace-pre-wrap">
                      {next ? <CellValue value={next[name]} /> : "—"}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </article>
        );
      })}
    </section>
  );
}

function Cells({
  columns,
  row,
  onSave,
  action,
}: {
  columns: Column[];
  row?: Row;
  onSave: (change: Change) => void;
  action: Action;
}) {
  const [error, setError] = useState("");
  const [nulls, setNulls] = useState(
    () =>
      new Set(columns.filter((c) => row?.[c.name] === null).map((c) => c.name)),
  );
  const deleting = action.op === "delete";
  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        if (action.op === "delete") {
          onSave({ op: "delete", row_idx: action.row_idx });
          return;
        }
        const form = new FormData(e.currentTarget);
        // Only submit changed fields. Lance supplies every untouched value from
        // the pinned row, including hidden columns and full precision IDs.
        const entries: [string, unknown][] = [];
        for (const [i, { name, type }] of columns.entries()) {
          const text = String(form.get(String(i)) ?? "");
          let value: unknown = null;
          if (!nulls.has(name)) {
            try {
              value =
                type?.includes("Utf8") && !type.includes("List")
                  ? text
                  : parseExactJson(text);
              if (
                value === null ||
                (typeof value === "number" && !Number.isFinite(value))
              )
                throw new Error();
            } catch {
              setError(
                "Enter a valid " +
                  (type ?? "JSON value") +
                  " for " +
                  name +
                  " or select NULL.",
              );
              return;
            }
          }
          if (!row || exactJson(row[name]) !== exactJson(value))
            entries.push([name, value]);
        }
        if (!entries.length) {
          setError("Change a value before adding this update.");
          return;
        }
        onSave({ ...action, values: exactJson(Object.fromEntries(entries)) });
      }}
    >
      <div className="grid gap-3">
        {columns.map(({ name, type }, i) => {
          const value = row?.[name];
          const text =
            value == null
              ? ""
              : typeof value === "string" && type?.includes("Utf8")
                ? value
                : exactJson(value);
          const isNull = nulls.has(name);
          return (
            <div key={name} className="min-w-0 space-y-1">
              <div className="flex items-center gap-2 text-xs">
                <strong className="break-all">{name}</strong>
                <span
                  className="min-w-0 truncate text-muted-foreground"
                  title={type}
                >
                  {type}
                </span>
                {!deleting && (
                  <label className="ml-auto flex items-center gap-1">
                    <input
                      type="checkbox"
                      aria-label={name + " is null"}
                      checked={isNull}
                      onChange={() =>
                        setNulls((prev) => {
                          const next = new Set(prev);
                          if (isNull) next.delete(name);
                          else next.add(name);
                          return next;
                        })
                      }
                    />
                    NULL
                  </label>
                )}
              </div>
              {deleting ? (
                <div className="font-mono break-all whitespace-pre-wrap">
                  <CellValue value={value} />
                </div>
              ) : type?.includes("List") || type?.includes("Utf8") ? (
                <Textarea
                  className="min-h-10 max-h-32 font-mono text-sm"
                  aria-label={name}
                  name={String(i)}
                  defaultValue={text}
                  rows={type.includes("List") ? 2 : 1}
                  disabled={isNull}
                  placeholder={type.includes("List") ? "[0.1, 0.2, …]" : "Text"}
                />
              ) : (
                <Input
                  aria-label={name}
                  name={String(i)}
                  defaultValue={text}
                  disabled={isNull}
                  placeholder={
                    type === "Boolean"
                      ? "true or false"
                      : (type ?? "JSON value")
                  }
                />
              )}
            </div>
          );
        })}
      </div>
      {error && (
        <p role="alert" className="notice">
          {error}
        </p>
      )}
      <div className="flex justify-end">
        <Button type="submit">
          {deleting
            ? "Queue deletion"
            : action.op === "append"
              ? "Add to draft"
              : "Queue update"}
        </Button>
      </div>
    </form>
  );
}

export function RowForm({
  action,
  view,
  columns,
  onSave,
}: {
  action: Action;
  view: StudioView;
  columns: Column[];
  onSave: (change: Change) => void;
}) {
  const { repo, rev, config, split } = view;
  type Page = {
    commit: string;
    config: string;
    split: string;
    rows: DatasetRow[];
  };
  const state = useRequest<Page>(
    action.op === "append"
      ? null
      : endpoint(repo, "datasets/rows", {
          rev,
          config,
          split,
          offset: String(action.row_idx),
          length: "1",
        }),
    repo.id,
    requestExactIntegers<Page>,
  );
  if (action.op === "append")
    return <Cells columns={columns} action={action} onSave={onSave} />;
  if (state.loading) return <p role="status">Reading row…</p>;
  const page = state.data;
  const source = page?.rows?.[0];
  if (
    !source ||
    source.row_idx !== action.row_idx ||
    page?.commit !== rev ||
    page.config !== config ||
    page.split !== split ||
    columns.some((c) => !Object.hasOwn(source.row, c.name))
  )
    return (
      <p role="alert" className="notice">
        {state.error ?? "This row could not be loaded at the selected commit."}
      </p>
    );
  return (
    <Cells columns={columns} row={source.row} action={action} onSave={onSave} />
  );
}
