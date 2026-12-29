import { useState } from "react";
import {
  CheckCircle2Icon,
  Columns3Icon,
  GitCommitHorizontalIcon,
  PlusIcon,
  XIcon,
} from "lucide-react";
import { useTableWrite } from "./table-write";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Checkbox } from "@/components/ui/checkbox";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { endpoint, type Repository } from "@/lib/api";
import type { IcebergTableView } from "@/lib/contracts";
import { short } from "@/lib/format";

type Column = { id: number; path: string; type: string; required: boolean };
type Choice = { value: string; label: string };
type Type =
  | string
  | {
      type: string;
      fields?: { id: number; name: string; type: Type; required: boolean }[];
      element?: Type;
      value?: Type;
      "element-id"?: number;
      "value-id"?: number;
    };

function choices(schema: unknown) {
  const columns: Column[] = [];
  const parents: Choice[] = [{ value: "root", label: "Top level" }];
  function walk(type: Type | undefined, path: string, id?: number) {
    if (!type || typeof type === "string") return;
    if (type.type === "list")
      return walk(type.element, path + "[]", type["element-id"]);
    if (type.type === "map")
      return walk(type.value, path + ".value", type["value-id"]);
    if (!Array.isArray(type.fields)) return;
    if (id !== undefined) parents.push({ value: String(id), label: path });
    for (const field of type.fields) {
      if (!Number.isInteger(field.id)) continue;
      const name = path ? path + "." + field.name : field.name;
      columns.push({
        id: field.id,
        path: name,
        type: typeof field.type === "string" ? field.type : field.type.type,
        required: field.required,
      });
      walk(field.type, name, field.id);
    }
  }
  walk(schema as Type, "");
  return { columns, parents };
}

const actions = {
  add: "Add column",
  rename: "Rename column",
  promote: "Widen type",
  relax: "Make optional",
  drop: "Drop column",
};
type Op = keyof typeof actions;
type Edit = { patch: object; summary: string; risk?: string };
type Props = {
  repo: Repository;
  csrf: string;
  reference: string;
  expectedHead: string;
  namespace: string;
  table: string;
  detail: IcebergTableView;
  types: Choice[];
  onClose: () => void;
  onRefresh: () => void;
  onComplete: () => void;
};

export function SchemaEditor({
  repo,
  csrf,
  reference,
  expectedHead,
  namespace,
  table,
  detail,
  types,
  onClose,
  onRefresh,
  onComplete,
}: Props) {
  const mutation = useTableWrite(repo, csrf);
  const [edits, setEdits] = useState<Edit[]>([]);
  const [op, setOp] = useState<Op>("add");
  const [selected, setSelected] = useState("");
  const [name, setName] = useState("");
  const [dataType, setDataType] = useState("string");
  const [parent, setParent] = useState("root");
  const [required, setRequired] = useState(false);
  const [literal, setLiteral] = useState("");
  const [review, setReview] = useState<{ schema: number; id: string }>();
  const { columns, parents } = choices(detail.schema);
  const wider: Record<string, string> = { int: "long", float: "double" };
  const eligible = columns.filter((column) =>
    op === "relax"
      ? column.required
      : op === "promote"
        ? !!wider[column.type]
        : true,
  );
  const field = eligible.find((column) => String(column.id) === selected);
  const adding = op === "add";
  const named = adding || op === "rename";
  function reset() {
    setName("");
    setRequired(false);
    setLiteral("");
    setSelected("");
    mutation.reset();
  }
  function add() {
    const column = name.trim();
    const id = field?.id;
    const location = parents.find((item) => item.value === parent)?.label;
    const subject = field?.path + " · #" + id;
    const edit: Edit = adding
      ? {
          patch: {
            op,
            parent: parent === "root" ? null : Number(parent),
            name: column,
            data_type: dataType,
            required,
            default: literal || null,
          },
          summary:
            "Add " +
            (parent === "root" ? "" : location + ".") +
            column +
            " · " +
            dataType +
            (required ? " required" : " optional") +
            (literal ? " · default " + literal : ""),
          risk: required
            ? "Update every writer to supply the new field."
            : undefined,
        }
      : op === "rename"
        ? {
            patch: { op, id, name: column },
            summary: subject + " → " + column,
            risk: "Update queries that use the previous name.",
          }
        : op === "promote"
          ? {
              patch: { op, id, data_type: wider[field?.type ?? ""] },
              summary:
                subject +
                " · " +
                field?.type +
                " → " +
                wider[field?.type ?? ""],
              risk: "Check readers that expect the narrower type.",
            }
          : {
              patch: { op, id },
              summary: actions[op] + " · " + subject,
              risk:
                op === "drop"
                  ? "Queries using this field can fail. Adding its name again creates a new ID."
                  : "Readers must handle null values.",
            };
    setEdits([...edits, edit]);
    reset();
  }
  async function send() {
    const input = {
      request_id: review?.id ?? crypto.randomUUID(),
      reference,
      expected_head: expectedHead,
      preview: !review,
      change: {
        kind: "evolve_schema",
        namespace,
        name: table,
        patches: edits.map((edit) => edit.patch),
      },
    };
    const result = review
      ? await mutation.submit(input)
      : await mutation.run<{ committed: boolean; schema_id: number }>(
          endpoint(repo, "tables"),
          "POST",
          input,
        );
    if (review && result?.committed) onComplete();
    else if (
      !review &&
      result?.committed === false &&
      Number.isInteger(result.schema_id)
    )
      setReview({ schema: result.schema_id, id: crypto.randomUUID() });
  }
  const { uncertain } = mutation;
  const dirty = !!(selected || name || literal || required);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !mutation.pending) onClose();
      }}
    >
      <DialogContent className="max-h-[92dvh] grid-cols-1 gap-4 overflow-auto wrap-anywhere sm:max-w-xl sm:p-6">
        <DialogHeader>
          <DialogTitle className="flex items-center gap-2 pr-6">
            <Columns3Icon className="size-5 text-muted-foreground" />
            {review ? "Review schema changes" : "Edit schema"}
          </DialogTitle>
          <DialogDescription>
            {namespace}.{table} on <strong>{reference.slice(11)}</strong> ·{" "}
            {short(expectedHead)}
          </DialogDescription>
        </DialogHeader>
        {review ? (
          <section
            role="status"
            className="space-y-2 rounded-lg border bg-muted/40 p-4 text-sm"
          >
            <h3 className="m-0 flex items-center gap-2 font-semibold">
              <CheckCircle2Icon className="size-4 text-success" />
              Schema {detail.schema_id} → {review.schema}
            </h3>
            <p>
              Server validation passed. One Git commit updates the schema.
              Existing files and snapshots stay in place.
            </p>
          </section>
        ) : (
          <section className="space-y-3 rounded-lg border bg-muted/30 p-3 sm:p-4">
            <div className="grid min-w-0 gap-3 sm:grid-cols-2">
              <Label className="grid gap-1.5">
                Change
                <FieldSelect
                  label="Change"
                  className="w-full bg-background"
                  value={op}
                  options={actions}
                  disabled={mutation.pending}
                  onValueChange={(value) => {
                    setOp(value as Op);
                    reset();
                  }}
                />
              </Label>
              {adding ? (
                <Label className="grid gap-1.5">
                  Location
                  <FieldSelect
                    label="Location"
                    value={parent}
                    className="w-full bg-background"
                    options={parents}
                    disabled={mutation.pending}
                    onValueChange={setParent}
                  />
                </Label>
              ) : (
                <Label className="grid min-w-0 gap-1.5">
                  Column
                  <FieldSelect
                    label="Column"
                    className="w-full bg-background"
                    value={selected}
                    disabled={mutation.pending || !eligible.length}
                    options={[
                      {
                        value: "",
                        label: eligible.length
                          ? "Choose a column"
                          : "No eligible columns",
                        disabled: true,
                      },
                      ...eligible.map((column) => ({
                        value: String(column.id),
                        label:
                          column.path + " · " + column.type + " #" + column.id,
                      })),
                    ]}
                    onValueChange={setSelected}
                  />
                </Label>
              )}
              {named && (
                <Label className="grid gap-1.5">
                  Column name
                  <Input
                    className="bg-background"
                    value={name}
                    disabled={mutation.pending}
                    onChange={(event) => setName(event.target.value)}
                    placeholder="Column name"
                  />
                </Label>
              )}
              {adding && (
                <Label className="grid gap-1.5">
                  Type
                  <FieldSelect
                    label="Type"
                    className="w-full bg-background"
                    value={dataType}
                    options={types}
                    disabled={mutation.pending}
                    onValueChange={setDataType}
                  />
                </Label>
              )}
            </div>
            {adding && detail.format_version >= 3 && (
              <div className="flex flex-wrap items-center gap-3">
                <Label className="flex gap-2">
                  <Checkbox
                    checked={required}
                    disabled={mutation.pending}
                    onCheckedChange={(value) => setRequired(value === true)}
                  />
                  Required
                </Label>
                <Input
                  aria-label="Default value"
                  className="min-w-36 flex-1 bg-background"
                  placeholder={
                    required ? "JSON default required" : "Optional JSON default"
                  }
                  disabled={mutation.pending}
                  value={literal}
                  onChange={(event) => setLiteral(event.target.value)}
                />
              </div>
            )}
            <div className="flex flex-wrap items-center justify-between gap-2">
              <p className="flex-1 text-xs text-muted-foreground">
                {adding
                  ? "New columns get fresh field IDs."
                  : op === "promote" && field
                    ? "Widen to " + wider[field.type]
                    : "Matches by field ID, including nested columns."}
              </p>
              <Button
                variant="outline"
                size="sm"
                disabled={
                  mutation.pending ||
                  edits.length >= 64 ||
                  (named && !name.trim()) ||
                  (!adding && !field) ||
                  (required && !literal.trim())
                }
                onClick={add}
              >
                <PlusIcon />
                Stage change
              </Button>
            </div>
          </section>
        )}
        {edits.length > 0 && (
          <section className="space-y-2 text-sm">
            <h3 className="m-0 flex items-center gap-2 font-medium">
              Staged changes <Badge variant="secondary">{edits.length}</Badge>
            </h3>
            <ol className="divide-y rounded-lg border">
              {edits.map(({ summary, risk }, index) => (
                <li className="flex items-start gap-2 p-3" key={index}>
                  <div className="min-w-0 flex-1">
                    <p className="font-medium">{summary}</p>
                    {risk && (
                      <p className="mt-1 text-xs text-muted-foreground">
                        {risk}
                      </p>
                    )}
                  </div>
                  {!review && (
                    <Button
                      size="icon"
                      variant="ghost"
                      disabled={mutation.pending}
                      aria-label={"Remove change " + (index + 1)}
                      onClick={() => {
                        mutation.reset();
                        setEdits(edits.filter((_, i) => i !== index));
                      }}
                    >
                      <XIcon />
                    </Button>
                  )}
                </li>
              ))}
            </ol>
          </section>
        )}
        {mutation.error && (
          <p role="alert" className="text-sm text-destructive">
            {mutation.error}
          </p>
        )}
        {uncertain && (
          <p className="text-sm">
            Write unconfirmed. Retry this exact request to recover the result.
          </p>
        )}
        <DialogFooter className="sm:-mx-6 sm:-mb-6 sm:px-6">
          {mutation.status === 409 && (
            <Button
              variant="outline"
              onClick={() => {
                onClose();
                onRefresh();
              }}
            >
              Refresh branch
            </Button>
          )}
          <Button
            variant="outline"
            disabled={mutation.pending}
            onClick={() => {
              if (review && !uncertain) {
                setReview(undefined);
                mutation.reset();
              } else onClose();
            }}
          >
            {uncertain ? "Close" : review ? "Back" : "Cancel"}
          </Button>
          <Button
            disabled={mutation.pending || !edits.length || dirty}
            onClick={() => void send()}
          >
            {review && <GitCommitHorizontalIcon />}
            {mutation.pending
              ? review
                ? "Committing…"
                : "Checking…"
              : review
                ? "Commit schema"
                : "Preview changes"}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
