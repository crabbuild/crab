import {
  ChevronDownIcon,
  Columns3Icon,
  GitCompareArrowsIcon,
  GitPullRequestIcon,
  EllipsisIcon,
  FolderPlusIcon,
  PencilIcon,
  PlusIcon,
  RotateCcwIcon,
  Table2Icon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import { useId, useRef, useState, type FormEvent } from "react";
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
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Field, FieldLabel, FieldSet } from "@/components/ui/field";
import { FieldSelect } from "@/components/ui/field-select";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { useTableWrite } from "./table-write";
import { type Refs, type Repository } from "@/lib/api";
import { repoHref } from "@/lib/repository-route";
import { TablePull } from "./table-pull";
import { SchemaEditor } from "./table-schema-editor";
import { useTableCatalog } from "./table-read";
import type { IcebergSnapshot, IcebergTableView } from "@/lib/contracts";
import { cn } from "@/lib/utils";

const actions = {
  restore_snapshot: ["Restore snapshot", RotateCcwIcon],
  create_namespace: ["Create namespace", FolderPlusIcon],
  create_table: ["Create table", Table2Icon],
  rename_table: ["Rename table", PencilIcon],
  drop_table: ["Drop table", Trash2Icon],
} as const;

type Action = keyof typeof actions;
type Column = { id: number; name: string; type: string; required: boolean };

const types = [
  "string",
  "boolean",
  "int",
  "long",
  "float",
  "double",
  "date",
  "timestamp",
  "timestamptz",
  "binary",
  "uuid",
].map((value) => ({ value, label: value }));

type Props = {
  repo: Repository;
  csrf: string;
  reference: string;
  expectedHead: string;
  namespace?: string;
  table?: string;
  detail?: IcebergTableView;
  refs: Refs;
  onRefresh: () => void;
  onComplete: (namespace?: string, table?: string) => void;
};

export function TableActions(props: Props) {
  const { namespace, table } = props;
  const [pull, setPull] = useState(false);
  const branches = props.refs.refs
    .filter(
      (branch) =>
        branch.name.startsWith("refs/heads/") &&
        branch.name !== props.reference &&
        branch.oid !== props.expectedHead,
    )
    .sort(
      (a, b) =>
        Number(b.name === props.refs.head?.name) -
        Number(a.name === props.refs.head?.name),
    );
  const [editing, setEditing] = useState(false);
  const [action, setAction] = useState<Action>();
  return (
    <>
      {table ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button
              variant="outline"
              aria-label="Table actions"
              className="max-sm:size-8 max-sm:p-0"
            >
              <EllipsisIcon className="sm:hidden" />
              <span className="hidden sm:inline">Table actions</span>
              <ChevronDownIcon className="hidden sm:block" />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-56">
            {!!props.detail?.schema && (
              <DropdownMenuItem onSelect={() => setEditing(true)}>
                <Columns3Icon />
                Edit schema
              </DropdownMenuItem>
            )}
            <DropdownMenuItem onSelect={() => setAction("rename_table")}>
              <PencilIcon />
              Rename table
            </DropdownMenuItem>
            {props.detail &&
              props.detail.snapshot_count >
                Number(!!props.detail.current_snapshot) && (
                <DropdownMenuItem
                  onSelect={() => setAction("restore_snapshot")}
                >
                  <RotateCcwIcon />
                  Restore snapshot
                </DropdownMenuItem>
              )}
            {branches.length > 0 && props.detail && (
              <DropdownMenuItem onSelect={() => setPull(true)}>
                <GitPullRequestIcon />
                Data pull request
              </DropdownMenuItem>
            )}
            <DropdownMenuSeparator />
            <DropdownMenuItem
              variant="destructive"
              onSelect={() => setAction("drop_table")}
            >
              <Trash2Icon /> Drop table
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : (
        <div className="flex flex-wrap gap-2 max-lg:ml-auto max-sm:w-full max-sm:[&_button]:grow max-sm:[&_button]:px-2">
          <Button
            variant={namespace ? "outline" : "default"}
            onClick={() => setAction("create_namespace")}
          >
            <FolderPlusIcon
              data-icon="inline-start"
              className="max-sm:hidden"
            />
            Create namespace
          </Button>
          {namespace && (
            <Button onClick={() => setAction("create_table")}>
              <PlusIcon data-icon="inline-start" />
              Create table
            </Button>
          )}
        </div>
      )}
      {pull && table && namespace && props.detail && branches.length > 0 && (
        <TablePull
          {...props}
          detail={props.detail}
          table={table}
          namespace={namespace}
          branches={branches}
          onClose={() => setPull(false)}
        />
      )}
      {editing && table && namespace && props.detail && (
        <SchemaEditor
          {...props}
          detail={props.detail}
          table={table}
          namespace={namespace}
          types={types}
          onClose={() => setEditing(false)}
          onComplete={() => {
            setEditing(false);
            props.onComplete(namespace, table);
          }}
        />
      )}
      {action && (
        <TableCommand
          {...props}
          action={action}
          onClose={() => setAction(undefined)}
        />
      )}
    </>
  );
}

function TableCommand({
  repo,
  csrf,
  reference,
  expectedHead,
  detail,
  namespace,
  table,
  action,
  onClose,
  onRefresh,
  onComplete,
}: Props & { action: Action; onClose: () => void }) {
  const mutation = useTableWrite(repo, csrf);
  const [title, Icon] = actions[action];
  const { uncertain } = mutation;
  const [name, setName] = useState(
    action === "rename_table" ? (table ?? "") : "",
  );
  const [columns, setColumns] = useState<Column[]>([
    { id: 1, name: "", type: "string", required: false },
  ]);
  const nextColumn = useRef(2);
  const attempt = useRef<{ payload: string; id: string } | null>(null);
  const dropping = action === "drop_table";
  const restoring = action === "restore_snapshot";
  const confirmName = dropping || restoring;
  const snapshotId = useId();
  const [snapshot, setSnapshot] = useState("");
  const [offset, setOffset] = useState(0);
  const older = useTableCatalog(
    repo,
    restoring && offset
      ? { rev: expectedHead, namespace, table, snapshot_offset: String(offset) }
      : null,
  );
  const pageSize = detail?.snapshots.length ?? 0;
  const snapshots = (offset ? older.data?.table : detail)?.snapshots.filter(
    (item) => item.id !== detail?.current_snapshot,
  );
  const current = detail?.snapshots
    .concat(detail.snapshot_context)
    .find((item) => item.id === detail.current_snapshot);
  const target = snapshots?.find((item) => item.id === snapshot);
  const branch = reference.replace(/^refs\/heads\//, "");

  function updateColumn(id: number, update: Partial<Column>) {
    setColumns((current) =>
      current.map((column) =>
        column.id === id ? { ...column, ...update } : column,
      ),
    );
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const newNamespace = namespace ? `${namespace}.${name}` : name;
    const change =
      action === "create_namespace"
        ? { kind: action, namespace: newNamespace }
        : action === "create_table"
          ? {
              kind: action,
              namespace,
              name,
              schema: { type: "struct", fields: columns },
            }
          : action === "rename_table"
            ? { kind: action, namespace, name: table, destination: name }
            : restoring
              ? { kind: action, namespace, name: table, snapshot }
              : { kind: action, namespace, name: table };
    const input = { reference, expected_head: expectedHead, change };
    const payload = JSON.stringify(input);
    if (attempt.current?.payload !== payload) {
      attempt.current = { payload, id: crypto.randomUUID() };
    }
    const result = await mutation.submit({
      ...input,
      request_id: attempt.current.id,
    });
    if (!result?.committed) return;
    onClose();
    onComplete(
      action === "create_namespace" ? newNamespace : namespace,
      action === "create_table" || action === "rename_table"
        ? name
        : restoring
          ? table
          : undefined,
    );
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !mutation.pending) onClose();
      }}
    >
      <DialogContent
        className={cn(
          "max-h-[90dvh] grid-cols-1 gap-5 overflow-auto wrap-anywhere sm:p-6",
          action === "create_table" ? "sm:max-w-xl" : "sm:max-w-lg",
        )}
      >
        <DialogHeader className="gap-2">
          <DialogTitle className="flex items-center gap-2 pr-6 text-lg font-semibold">
            <Icon
              className={
                dropping
                  ? "size-5 text-destructive"
                  : "size-5 text-muted-foreground"
              }
            />
            {title}
          </DialogTitle>
          <DialogDescription className="m-0">
            {restoring ? (
              <>
                Restore{" "}
                <strong>
                  {namespace}.{table}
                </strong>{" "}
                on <strong>{branch}</strong> in a new commit. The schema,
                retention settings and other snapshots stay in place.
              </>
            ) : dropping ? (
              <>
                Remove{" "}
                <strong>
                  {namespace}.{table}
                </strong>{" "}
                from <strong>{branch}</strong>. Earlier Git revisions retain the
                table.
              </>
            ) : action === "rename_table" ? (
              <>
                Rename{" "}
                <strong>
                  {namespace}.{table}
                </strong>{" "}
                in a new commit on <strong>{branch}</strong>.
              </>
            ) : (
              <>
                Create {action === "create_table" ? "a table" : "a namespace"}{" "}
                {namespace && (
                  <>
                    in <strong>{namespace}</strong>{" "}
                  </>
                )}
                on <strong>{branch}</strong> in a new commit.
              </>
            )}
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={(event) => void submit(event)} className="space-y-4">
          <FieldSet
            disabled={mutation.pending || uncertain}
            className="min-w-0"
          >
            {restoring && (
              <Field className="gap-1.5">
                <FieldLabel htmlFor={snapshotId}>
                  Snapshot to restore
                </FieldLabel>
                <FieldSelect
                  id={snapshotId}
                  required
                  disabled={mutation.pending}
                  value={snapshot}
                  onValueChange={setSnapshot}
                  options={[
                    { value: "", label: "Choose a snapshot", disabled: true },
                    ...(snapshots ?? []).map((item) => ({
                      value: item.id,
                      label: item.id + " · " + item.operation,
                    })),
                  ]}
                />
                {detail && detail.snapshot_count > pageSize && (
                  <div className="flex items-center justify-between gap-2 text-xs">
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={!offset || older.loading}
                      onClick={() => {
                        setSnapshot("");
                        setOffset(offset - pageSize);
                      }}
                    >
                      Newer
                    </Button>
                    {offset + 1}–
                    {Math.min(offset + pageSize, detail.snapshot_count)} of{" "}
                    {detail.snapshot_count}
                    <Button
                      type="button"
                      size="sm"
                      variant="outline"
                      disabled={
                        offset + pageSize >= detail.snapshot_count ||
                        older.loading
                      }
                      onClick={() => {
                        setSnapshot("");
                        setOffset(offset + pageSize);
                      }}
                    >
                      Older
                    </Button>
                  </div>
                )}
                {offset > 0 && older.error && (
                  <p role="alert">
                    Could not load these snapshots.{" "}
                    <Button
                      size="sm"
                      variant="link"
                      type="button"
                      onClick={older.retry}
                    >
                      Retry
                    </Button>
                  </p>
                )}
                {target && (
                  <span className="block text-xs text-muted-foreground">
                    {new Date(target.timestamp_ms).toLocaleString()}
                  </span>
                )}
                {target && (
                  <RollbackPreview
                    current={current}
                    target={target}
                    href={repoHref(repo, {
                      view: "tables",
                      rev: expectedHead,
                      namespace,
                      table,
                      panel: "compare",
                      from_commit: expectedHead,
                      to_commit: expectedHead,
                      to_snapshot: target.id,
                    })}
                  />
                )}
              </Field>
            )}
            <Label className="block space-y-1.5">
              <span className="block font-medium">
                {confirmName
                  ? `Type ${table} to confirm`
                  : action === "create_namespace"
                    ? "Namespace name"
                    : action === "rename_table"
                      ? "New table name"
                      : "Table name"}
              </span>
              <Input
                className="h-9"
                required
                autoComplete="off"
                pattern={confirmName ? table : "[a-z0-9]([a-z0-9_]*[a-z0-9])?"}
                maxLength={250}
                value={name}
                onChange={(event) => setName(event.currentTarget.value)}
              />
            </Label>
            {!confirmName && (
              <p className="-mt-2 text-xs text-muted-foreground">
                Use lowercase letters and numbers. Underscores are allowed
                between them.
              </p>
            )}
            {action === "create_table" && (
              <div className="space-y-2 border-t pt-4">
                <h3 className="mt-0 text-sm font-semibold">
                  Columns{" "}
                  <span className="ml-1 text-xs font-normal text-muted-foreground">
                    {columns.length}
                  </span>
                </h3>
                {columns.map((column, index) => (
                  <div
                    key={column.id}
                    className="grid grid-cols-2 items-center gap-x-3 gap-y-1 max-sm:rounded-md max-sm:border max-sm:bg-muted/50 max-sm:p-2 sm:grid-cols-[minmax(0,1fr)_8rem_auto_auto]"
                  >
                    <Label className="block min-w-0">
                      <span className="sr-only">Column {index + 1} name</span>
                      <Input
                        required
                        value={column.name}
                        placeholder="Column name"
                        onChange={(event) =>
                          updateColumn(column.id, {
                            name: event.currentTarget.value,
                          })
                        }
                      />
                    </Label>
                    <FieldSelect
                      className="w-full"
                      label={`Column ${index + 1} type`}
                      value={column.type}
                      disabled={mutation.pending}
                      onValueChange={(type) =>
                        updateColumn(column.id, { type })
                      }
                      options={types}
                    />
                    <Label className="flex h-8 items-center gap-1.5">
                      <Checkbox
                        checked={column.required}
                        onCheckedChange={(value) =>
                          updateColumn(column.id, { required: value === true })
                        }
                      />
                      Required
                    </Label>
                    <Button
                      type="button"
                      size="icon"
                      variant="ghost"
                      className="justify-self-end text-muted-foreground hover:text-destructive"
                      disabled={columns.length === 1}
                      aria-label={`Remove column ${index + 1}`}
                      onClick={() =>
                        setColumns((current) =>
                          current.filter(({ id }) => id !== column.id),
                        )
                      }
                    >
                      <XIcon />
                    </Button>
                  </div>
                ))}
                <Button
                  type="button"
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    const id = nextColumn.current++;
                    setColumns((current) => [
                      ...current,
                      { id, name: "", type: "string", required: false },
                    ]);
                  }}
                >
                  <PlusIcon data-icon="inline-start" /> Add column
                </Button>
              </div>
            )}
          </FieldSet>
          {mutation.error && (
            <p role="alert" className="text-destructive">
              {mutation.error}
              {uncertain && (
                <span className="mt-1 block text-muted-foreground">
                  Write unconfirmed. Retry the original write here or recover it
                  from the Tables header.
                </span>
              )}
            </p>
          )}
          <DialogFooter className="sm:-mx-6 sm:-mb-6 sm:px-6">
            {mutation.status === 409 && (
              <Button
                type="button"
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
              type="button"
              variant="outline"
              disabled={mutation.pending}
              onClick={onClose}
            >
              Cancel
            </Button>
            <Button
              type="submit"
              variant={dropping ? "destructive" : "default"}
              disabled={
                mutation.pending ||
                (confirmName && name !== table) ||
                (restoring && !target)
              }
            >
              {mutation.pending ? "Committing…" : title}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function RollbackPreview({
  current,
  target,
  href,
}: {
  current?: IcebergSnapshot;
  target: IcebergSnapshot;
  href: string;
}) {
  const metrics = [
    ["total-records", "Physical records"],
    ["total-data-files", "Data files"],
    ["total-delete-files", "Delete files"],
  ];
  return (
    <section
      aria-label="Rollback preview"
      className="mt-2 space-y-3 rounded-lg border bg-muted/30 p-3 text-sm"
    >
      <h3 className="m-0 font-semibold">Rollback preview</h3>
      <p className="text-xs text-muted-foreground">
        Current <code>{current?.id ?? "—"}</code> → <code>{target.id}</code>
      </p>
      <dl className="space-y-2">
        {metrics.map(([key, label]) => {
          const before = current?.totals[key],
            after = target.totals[key];
          const delta =
            before && after ? BigInt(after) - BigInt(before) : undefined;
          return (
            <div
              key={key}
              className="flex flex-wrap items-baseline justify-between gap-x-2 text-xs"
            >
              <dt>{label}</dt>
              <dd className="tabular-nums">
                {before ? BigInt(before).toLocaleString() : "—"} →{" "}
                {after ? BigInt(after).toLocaleString() : "—"}{" "}
                {delta !== undefined && (
                  <strong>
                    ({delta > 0n ? "+" : ""}
                    {delta.toLocaleString()})
                  </strong>
                )}
              </dd>
            </div>
          );
        })}
      </dl>
      <p className="text-xs text-muted-foreground">
        Totals come from snapshot summaries. A dash means no total was reported.
      </p>
      {current && (
        <a
          href={href}
          target="_blank"
          rel="noreferrer"
          className="inline-flex items-center gap-1 text-xs font-medium hover:underline"
        >
          <GitCompareArrowsIcon className="size-4" />
          Compare rows in a new tab
        </a>
      )}
    </section>
  );
}
