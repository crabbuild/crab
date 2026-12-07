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
import { FileTree, useFileTree, useFileTreeSearch } from "@pierre/trees/react";
import {
  FileDirectoryIcon,
  KebabHorizontalIcon,
  PackageIcon,
  PlusIcon,
  SearchIcon,
} from "@primer/octicons-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import {
  fileTreeNavigationCSS,
  hideTreeSearchCSS,
} from "../tree/navigation-style";
import {
  PythonDependencies,
  type DependencyUpdate,
} from "./python-dependencies";
import {
  closeProjectTab,
  isPythonPath,
  openProjectFile,
  pyprojectPath,
  type Dependency,
  type PythonProject,
} from "./python-project";

export function PythonProjectPanel({
  project,
  changeProject,
  changeDependencies,
  versions,
  dependencies,
  dependencyError,
  busy,
  dependencyUpdate,
}: {
  project: PythonProject;
  changeProject: (project: PythonProject) => void;
  changeDependencies: (dependencies: Dependency[]) => void;
  versions: Record<string, string>;
  dependencies: Dependency[];
  dependencyError?: string;
  busy: boolean;
  dependencyUpdate?: DependencyUpdate;
}) {
  return (
    <Tabs defaultValue="files" className="h-full min-h-0 min-w-0 gap-0">
      <TabsList
        variant="line"
        aria-label="Python project"
        className="w-full shrink-0 justify-start gap-0.5 border-b px-0.5 py-1 group-data-[orientation=horizontal]/tabs:h-(--python-tab-height)"
      >
        <TabsTrigger value="files" className="flex-none gap-1 px-0.5 text-xs">
          <FileDirectoryIcon aria-hidden="true" className="size-3" />
          <span className="truncate">Files</span>
        </TabsTrigger>
        <TabsTrigger
          value="dependencies"
          title="Dependencies"
          className="min-w-0 flex-initial justify-start gap-1 px-0 text-xs"
        >
          <PackageIcon aria-hidden="true" className="size-3" />
          <span className="truncate text-left">Dependencies</span>
        </TabsTrigger>
      </TabsList>
      <TabsContent
        value="files"
        forceMount
        className="min-h-0 data-[state=inactive]:hidden"
      >
        <FileList project={project} change={changeProject} />
      </TabsContent>
      <TabsContent value="dependencies" className="min-h-0 overflow-auto">
        {dependencyError && (
          <p role="alert" className="px-3 pt-3 text-xs text-destructive">
            {dependencyError}
          </p>
        )}
        <PythonDependencies
          entries={dependencies}
          versions={versions}
          busy={busy || !!dependencyError}
          resolved={project.resolved}
          update={dependencyUpdate}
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
  const [query, setQuery] = useState<string | null>(null);
  const filterInput = useRef<HTMLInputElement>(null);
  const filterButton = useRef<HTMLButtonElement>(null);
  const id = useId();
  const current = useRef({ project, change });
  current.current = { project, change };
  const paths = project.files.map(({ path }) => path);
  const previousPaths = useRef(paths);
  const syncingSelection = useRef(false);
  const { model } = useFileTree({
    paths,
    initialExpansion: "closed",
    flattenEmptyDirectories: false,
    search: true,
    fileTreeSearchMode: "hide-non-matches",
    searchBlurBehavior: "retain",
    itemHeight: matchMedia("(pointer: coarse)").matches ? 44 : 32,
    density: "default",
    icons: "complete",
    unsafeCSS: fileTreeNavigationCSS + hideTreeSearchCSS,
    onSelectionChange(selected) {
      if (syncingSelection.current) return;
      const file = selected.at(-1);
      if (!file) return;
      const { project, change } = current.current;
      const next = openProjectFile(project, file);
      if (next !== project) {
        setQuery(null);
        change(next);
      }
    },
  });

  const { matchingPaths } = useFileTreeSearch(model);
  const searching = query !== null;
  useLayoutEffect(() => {
    if (searching) filterInput.current?.focus();
  }, [searching]);
  useLayoutEffect(() => {
    model.setSearch(query?.trim() || null);
  }, [model, query]);

  useLayoutEffect(() => {
    syncingSelection.current = true;
    const { active } = project;
    if (
      paths.length !== previousPaths.current.length ||
      paths.some((path, index) => path !== previousPaths.current[index])
    ) {
      const expanded = model
        .getVisibleRows(0, model.getVisibleCount())
        .filter((row) => row.kind === "directory" && row.isExpanded)
        .map(({ path }) => path);
      model.resetPaths(paths, { initialExpandedPaths: expanded });
      previousPaths.current = paths;
    }
    const selected = model.getSelectedPaths();
    if (!active || selected.length !== 1 || selected[0] !== active) {
      for (const path of selected) {
        if (path !== active) model.getItem(path)?.deselect();
      }
      if (active) {
        for (
          let end = active.lastIndexOf("/");
          end >= 0;
          end = active.lastIndexOf("/", end - 1)
        ) {
          const directory = model.getItem(active.slice(0, end + 1));
          if (directory && "expand" in directory) directory.expand();
        }
        model.getItem(active)?.select();
        model.scrollToPath(active, { offset: "nearest" });
      }
    }
    syncingSelection.current = false;
  });
  const target = path.trim();
  const duplicate = project.files.some(
    (file) =>
      (action === "new" || file.path !== project.active) &&
      (file.path === target ||
        file.path.startsWith(`${target}/`) ||
        target.startsWith(`${file.path}/`)),
  );
  const valid = isPythonPath(target) && !duplicate;

  function open(next: NonNullable<typeof action>) {
    setPath(next === "new" ? "" : (project.active ?? ""));
    setAction(next);
  }

  function apply() {
    const { active, files } = project;
    if (action === "delete" && active && files.length > 1) {
      change({
        ...closeProjectTab(project, active),
        files: files.filter((file) => file.path !== active),
      });
    } else if (valid && action === "new") {
      change(
        openProjectFile(
          {
            ...project,
            files: [...files, { path: target, source: "" }],
          },
          target,
        ),
      );
    } else if (valid && action === "rename" && active) {
      change({
        ...project,
        active: target,
        tabs: project.tabs.map((tab) => (tab === active ? target : tab)),
        files: files.map((file) =>
          file.path === active ? { ...file, path: target } : file,
        ),
      });
    } else return;
    setAction(undefined);
  }

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex shrink-0 items-center justify-end gap-0.5 px-2 py-1">
        <Button
          ref={filterButton}
          variant="ghost"
          size="icon-sm"
          aria-label="Find Python files"
          title="Find Python files"
          aria-expanded={searching}
          onClick={() => setQuery(searching ? null : "")}
        >
          <SearchIcon />
        </Button>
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
              disabled={!project.active || project.active === pyprojectPath}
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
      {searching && (
        <div className="shrink-0 px-2 pb-1.5">
          <Input
            ref={filterInput}
            aria-label="Find Python files"
            placeholder="Find Python files"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                setQuery(null);
                filterButton.current?.focus();
              }
            }}
          />
        </div>
      )}
      {query?.trim() && matchingPaths.length === 0 && (
        <p role="status" className="px-3 py-2 text-xs text-muted-foreground">
          No matching files.
        </p>
      )}
      <FileTree
        model={model}
        className="repository-tree"
        style={{ flex: 1, height: 0, minHeight: 0 }}
        role="region"
        aria-label="Python project files"
      />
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
                ? `Remove ${project.active} from this draft. Commit the project to publish the change.`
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
    </div>
  );
}
