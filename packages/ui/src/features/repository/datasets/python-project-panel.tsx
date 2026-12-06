import { Button } from "@/components/ui/button";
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
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Input } from "@/components/ui/input";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import {
  FileIcon,
  KebabHorizontalIcon,
  PlusIcon,
  XIcon,
} from "@primer/octicons-react";
import { useId, useState } from "react";
import {
  dependencyFrom,
  isPythonPath,
  type Dependency,
  type PythonProject,
} from "./python-project";

export function PythonProjectPanel({
  project,
  changeProject,
  changeDependencies,
  versions,
  busy,
  dependencyError,
}: {
  project: PythonProject;
  changeProject: (project: PythonProject) => void;
  changeDependencies: (dependencies: Dependency[]) => void;
  versions: Record<string, string>;
  busy: boolean;
  dependencyError: string;
}) {
  return (
    <Tabs defaultValue="files" className="min-w-0 gap-0">
      <TabsList
        variant="line"
        aria-label="Python project"
        className="h-auto w-full justify-start border-b px-2 py-1"
      >
        <TabsTrigger value="files">Files</TabsTrigger>
        <TabsTrigger value="dependencies">Dependencies</TabsTrigger>
      </TabsList>
      <TabsContent value="files">
        <FileList project={project} change={changeProject} />
      </TabsContent>
      <TabsContent value="dependencies">
        <DependencyList
          entries={project.dependencies}
          versions={versions}
          busy={busy}
          error={dependencyError}
          change={changeDependencies}
        />
      </TabsContent>
    </Tabs>
  );
}

function FileList({
  project,
  change,
}: {
  project: PythonProject;
  change: (project: PythonProject) => void;
}) {
  const [action, setAction] = useState<"new" | "rename" | "delete">();
  const [path, setPath] = useState("");
  const id = useId();
  const target = path.trim();
  const duplicate = project.files.some(
    (file) =>
      file.path === target &&
      (action === "new" || file.path !== project.active),
  );
  const valid = isPythonPath(target) && !duplicate;

  function open(next: NonNullable<typeof action>) {
    setPath(next === "new" ? "" : project.active);
    setAction(next);
  }

  function apply() {
    const { active, files } = project;
    if (action === "delete" && files.length > 1) {
      const remaining = files.filter((file) => file.path !== active);
      const index = files.findIndex((file) => file.path === active);
      change({
        ...project,
        files: remaining,
        active: remaining[Math.min(index, remaining.length - 1)].path,
      });
    } else if (valid && action === "new") {
      change({
        ...project,
        active: target,
        files: [...files, { path: target, source: "" }],
      });
    } else if (valid && action === "rename") {
      change({
        ...project,
        active: target,
        files: files.map((file) =>
          file.path === active ? { ...file, path: target } : file,
        ),
      });
    } else return;
    setAction(undefined);
  }

  return (
    <>
      <div className="flex items-center justify-end gap-0.5 px-2 py-1">
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="New Python file"
          title="New Python file"
          onClick={() => open("new")}
        >
          <PlusIcon />
        </Button>
        <DropdownMenu modal={false}>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="File actions"
              title="File actions"
            >
              <KebabHorizontalIcon />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent align="end">
            <DropdownMenuItem onSelect={() => open("rename")}>
              Rename file
            </DropdownMenuItem>
            <DropdownMenuItem
              variant="destructive"
              disabled={project.files.length === 1}
              onSelect={() => open("delete")}
            >
              Delete file
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <ul aria-label="Project files" className="px-2 pb-2">
        {project.files.map(({ path: file }) => (
          <li key={file}>
            <button
              type="button"
              onClick={() => change({ ...project, active: file })}
              aria-pressed={file === project.active}
              className={cn(
                "flex w-full items-start gap-2 rounded-sm px-2 py-1.5 text-left font-mono text-xs [overflow-wrap:anywhere] focus-visible:outline-ring hover:bg-muted",
                file === project.active && "bg-muted font-medium",
              )}
            >
              <FileIcon className="size-4 shrink-0 text-muted-foreground" />
              <span>{file}</span>
            </button>
          </li>
        ))}
      </ul>
      <Dialog
        open={!!action}
        onOpenChange={(open) => {
          if (!open) setAction(undefined);
        }}
      >
        <DialogContent>
          <DialogHeader>
            <DialogTitle>
              {action === "delete"
                ? "Delete Python file"
                : action === "rename"
                  ? "Rename Python file"
                  : "New Python file"}
            </DialogTitle>
            <DialogDescription>
              {action === "delete"
                ? "Remove " + project.active + " from this browser project."
                : "Enter a Python path such as helpers.py or analysis/totals.py."}
            </DialogDescription>
          </DialogHeader>
          <form
            className="space-y-3"
            onSubmit={(event) => {
              event.preventDefault();
              apply();
            }}
          >
            {action !== "delete" && (
              <div className="space-y-1.5">
                <label htmlFor={id} className="text-sm font-medium">
                  File path
                </label>
                <Input
                  id={id}
                  value={path}
                  maxLength={160}
                  onChange={(event) => setPath(event.target.value)}
                  spellCheck={false}
                />
                {duplicate && (
                  <p role="alert" className="text-xs text-destructive">
                    A file already uses this path.
                  </p>
                )}
              </div>
            )}
            <DialogFooter>
              <Button
                type="button"
                variant="outline"
                onClick={() => setAction(undefined)}
              >
                Cancel
              </Button>
              <Button
                type="submit"
                variant={action === "delete" ? "destructive" : "default"}
                disabled={action !== "delete" && !valid}
              >
                {action === "delete"
                  ? "Delete file"
                  : action === "rename"
                    ? "Rename file"
                    : "Create file"}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
    </>
  );
}

function DependencyList({
  entries,
  versions,
  busy,
  error,
  change,
}: {
  entries: Dependency[];
  versions: Record<string, string>;
  busy: boolean;
  error: string;
  change: (entries: Dependency[]) => void;
}) {
  const [value, setValue] = useState("");
  const id = useId();
  const candidate = dependencyFrom(value);
  const updating = entries.some(({ name }) => name === candidate?.name);
  return (
    <div className="space-y-3 px-2 py-3">
      <form
        className="space-y-1.5"
        onSubmit={(event) => {
          event.preventDefault();
          if (busy || !candidate) return;
          change([
            ...entries.filter(({ name }) => name !== candidate.name),
            candidate,
          ]);
        }}
      >
        <label htmlFor={id} className="text-xs font-medium">
          Package requirement
        </label>
        <Input
          id={id}
          value={value}
          maxLength={160}
          placeholder="pandas or pandas==3.0.2"
          onChange={(event) => setValue(event.target.value)}
          disabled={busy}
          spellCheck={false}
        />
        <Button size="sm" type="submit" disabled={busy || !candidate}>
          {updating ? "Update package" : "Install package"}
        </Button>
      </form>
      {error && (
        <p
          role="alert"
          className="max-h-40 overflow-auto text-xs text-destructive [overflow-wrap:anywhere]"
        >
          {error}
        </p>
      )}
      {entries.length ? (
        <ul
          aria-label="Project dependencies"
          className="max-h-60 divide-y overflow-auto"
        >
          {entries.map(({ name, requirement }) => (
            <li
              key={name}
              className="flex items-center justify-between gap-1 py-1.5"
            >
              <div className="min-w-0 text-xs [overflow-wrap:anywhere]">
                <code>{requirement}</code>
                <p className="text-muted-foreground">
                  {versions[name]
                    ? "Installed " + versions[name]
                    : "Saved requirement"}
                </p>
              </div>
              <Button
                variant="ghost"
                size="icon-sm"
                disabled={busy}
                aria-label={"Remove " + name}
                onClick={() =>
                  change(entries.filter((item) => item.name !== name))
                }
              >
                <XIcon />
              </Button>
            </li>
          ))}
        </ul>
      ) : (
        <p className="text-xs text-muted-foreground">
          Use compatible PyPI or Pyodide packages in your project.
        </p>
      )}
    </div>
  );
}
