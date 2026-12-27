import {
  ChevronDownIcon,
  EllipsisIcon,
  FolderPlusIcon,
  PencilIcon,
  PlusIcon,
  RotateCcwIcon,
  Table2Icon,
  Trash2Icon,
  XIcon,
} from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useRef, useState, type FormEvent } from "react";
import { useMutation } from "@/components/discussion/mutations";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { endpoint, type Repository } from "@/lib/api";
import type { IcebergSnapshot } from "@/lib/contracts";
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
];

type Props = {
  repo: Repository;
  csrf: string;
  reference: string;
  expectedHead: string;
  namespace?: string;
  table?: string;
  snapshots?: IcebergSnapshot[];
  onRefresh: () => void;
  onComplete: (namespace?: string, table?: string) => void;
};

export function TableActions(props: Props) {
  const { namespace, table } = props;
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
          <DropdownMenuContent align="end" className="w-48">
            <DropdownMenuItem onSelect={() => setAction("rename_table")}>
              <PencilIcon />
              Rename table
            </DropdownMenuItem>
            {!!props.snapshots?.length && (
              <DropdownMenuItem onSelect={() => setAction("restore_snapshot")}>
                <RotateCcwIcon />
                Restore snapshot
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
  snapshots,
  namespace,
  table,
  action,
  onClose,
  onRefresh,
  onComplete,
}: Props & { action: Action; onClose: () => void }) {
  const mutation = useMutation(csrf, repo);
  const [title, Icon] = actions[action];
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
  const [snapshot, setSnapshot] = useState("");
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
    const result = await mutation.run<{ committed: boolean }>(
      endpoint(repo, "tables"),
      "POST",
      { ...input, request_id: attempt.current.id },
    );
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
          <fieldset disabled={mutation.pending} className="min-w-0 space-y-4">
            {restoring && (
              <label className="block space-y-1.5">
                <span className="block font-medium">Snapshot to restore</span>
                <select
                  className="h-9 w-full rounded-md border border-input bg-background px-2 text-sm"
                  required
                  value={snapshot}
                  onChange={(event) => setSnapshot(event.currentTarget.value)}
                >
                  <option value="">Choose a snapshot</option>
                  {snapshots?.map((item) => (
                    <option key={item.id} value={item.id}>
                      {item.id} · {item.operation}
                    </option>
                  ))}
                </select>
                {target && (
                  <span className="block text-xs text-muted-foreground">
                    {new Date(target.timestamp_ms).toLocaleString()}
                  </span>
                )}
              </label>
            )}
            <label className="block space-y-1.5">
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
            </label>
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
                    <label className="space-y-1">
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
                    </label>
                    <label className="space-y-1">
                      <span className="sr-only">Column {index + 1} type</span>
                      <select
                        className="h-8 w-full rounded-md border border-input bg-background px-2"
                        value={column.type}
                        onChange={(event) =>
                          updateColumn(column.id, {
                            type: event.currentTarget.value,
                          })
                        }
                      >
                        {types.map((type) => (
                          <option key={type}>{type}</option>
                        ))}
                      </select>
                    </label>
                    <label className="flex h-8 items-center gap-1.5">
                      <input
                        type="checkbox"
                        checked={column.required}
                        onChange={(event) =>
                          updateColumn(column.id, {
                            required: event.currentTarget.checked,
                          })
                        }
                      />
                      Required
                    </label>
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
          </fieldset>
          {mutation.error && (
            <p role="alert" className="text-destructive">
              {mutation.error}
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
                (restoring && !snapshot)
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
