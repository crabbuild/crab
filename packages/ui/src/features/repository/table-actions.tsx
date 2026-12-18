import { ChevronDownIcon, PlusIcon } from "lucide-react";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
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

const actions = {
  restore_snapshot: "Restore snapshot",
  create_namespace: "Create namespace",
  create_table: "Create table",
  rename_table: "Rename table",
  drop_table: "Drop table",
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
    <div className="flex flex-wrap gap-2">
      {table ? (
        <DropdownMenu>
          <DropdownMenuTrigger asChild>
            <Button size="sm" variant="outline">
              Table actions <ChevronDownIcon />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end" className="w-44">
            <DropdownMenuItem onSelect={() => setAction("rename_table")}>
              Rename table
            </DropdownMenuItem>
            {!!props.snapshots?.length && (
              <DropdownMenuItem onSelect={() => setAction("restore_snapshot")}>
                Restore snapshot
              </DropdownMenuItem>
            )}
            <DropdownMenuItem
              variant="destructive"
              onSelect={() => setAction("drop_table")}
            >
              Drop table
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      ) : (
        <>
          <Button
            size="sm"
            variant={namespace ? "outline" : "default"}
            onClick={() => setAction("create_namespace")}
          >
            <PlusIcon />
            Create namespace
          </Button>
          {namespace && (
            <Button size="sm" onClick={() => setAction("create_table")}>
              <PlusIcon />
              Create table
            </Button>
          )}
        </>
      )}
      {action && (
        <TableCommand
          {...props}
          action={action}
          onClose={() => setAction(undefined)}
        />
      )}
    </div>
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
      <DialogContent className="max-h-[85dvh] overflow-auto sm:max-w-xl">
        <DialogHeader>
          <DialogTitle>{actions[action]}</DialogTitle>
          <DialogDescription>
            {restoring ? (
              <>
                Make a retained snapshot current on <strong>{branch}</strong>.
                This creates a Git commit. The current schema, retention
                settings and other snapshots stay in place.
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
            ) : (
              <>
                Commit this change to <strong>{branch}</strong>.
              </>
            )}
          </DialogDescription>
        </DialogHeader>
        <form onSubmit={(event) => void submit(event)} className="space-y-4">
          <fieldset disabled={mutation.pending} className="space-y-4">
            {restoring && (
              <label className="block space-y-1">
                <span>Snapshot to restore</span>
                <select
                  className="w-full rounded-md border bg-background p-2 text-sm"
                  required
                  value={snapshot}
                  onChange={(event) => setSnapshot(event.currentTarget.value)}
                >
                  <option value="">Choose a snapshot</option>
                  {snapshots?.map((item) => (
                    <option key={item.id} value={item.id}>
                      {new Date(item.timestamp_ms).toLocaleString()} ·{" "}
                      {item.operation} · {item.id}
                    </option>
                  ))}
                </select>
              </label>
            )}
            <label className="block space-y-1">
              <span>
                {confirmName
                  ? `Type ${table} to confirm`
                  : action === "create_namespace"
                    ? "Namespace name"
                    : "Table name"}
              </span>
              <Input
                required
                autoComplete="off"
                pattern={confirmName ? table : "[a-z0-9]([a-z0-9_]*[a-z0-9])?"}
                maxLength={250}
                value={name}
                onChange={(event) => setName(event.currentTarget.value)}
              />
            </label>
            {!confirmName && (
              <p className="text-xs text-muted-foreground">
                Use lowercase letters, numbers and underscores. Start and end
                with a letter or number.
              </p>
            )}
            {action === "create_table" && (
              <div className="space-y-2">
                <h3 className="font-medium">Columns</h3>
                {columns.map((column, index) => (
                  <div
                    key={column.id}
                    className="grid grid-cols-2 items-end gap-2 sm:grid-cols-[minmax(0,1fr)_8rem_auto_auto]"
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
                        className="h-9 w-full rounded-md border bg-background px-2"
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
                    <label className="flex h-9 items-center gap-1.5">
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
                      size="sm"
                      variant="ghost"
                      disabled={columns.length === 1}
                      aria-label={`Remove column ${index + 1}`}
                      onClick={() =>
                        setColumns((current) =>
                          current.filter(({ id }) => id !== column.id),
                        )
                      }
                    >
                      Remove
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
                  Add column
                </Button>
              </div>
            )}
          </fieldset>
          {mutation.error && (
            <p role="alert" className="text-destructive">
              {mutation.error}
            </p>
          )}
          <DialogFooter>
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
              {mutation.pending ? "Committing…" : actions[action]}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
