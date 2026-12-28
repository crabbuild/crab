import { Label } from "@/components/ui/label";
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
import { displayHex } from "@/lib/api";
import type { GitStatusEntry } from "@pierre/trees";
import { FileTree, useFileTree, useFileTreeSearch } from "@pierre/trees/react";
import {
  CopyIcon,
  FileAddedIcon,
  FileDirectoryIcon,
  FoldIcon,
  KebabHorizontalIcon,
  PackageIcon,
  PencilIcon,
  SearchIcon,
  TrashIcon,
  XIcon,
} from "@primer/octicons-react";
import { useId, useLayoutEffect, useMemo, useRef, useState } from "react";
import type { ProjectEdit } from "../files/journal";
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
  projectFolder,
  pyprojectPath,
  type Dependency,
  type PythonProject,
} from "./python-project";

export function PythonProjectPanel({
  project,
  edits,
  changeProject,
  changeDependencies,
  versions,
  resolved,
  dependencies,
  dependencyError,
  busy,
  dependencyUpdate,
}: {
  project: PythonProject;
  edits: ProjectEdit[];
  changeProject: (project: PythonProject) => void;
  changeDependencies: (dependencies: Dependency[]) => void;
  versions: Record<string, string>;
  resolved: Record<string, string>;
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
        className="w-full shrink-0 gap-2 border-b bg-muted/30 px-2 py-1 group-data-[orientation=horizontal]/tabs:h-(--python-tab-height) pointer-coarse:group-data-[orientation=horizontal]/tabs:min-h-11"
      >
        <TabsTrigger value="files" className="min-w-0 gap-1 px-1 text-xs">
          <span className="flex min-w-0 items-center gap-1">
            <FileDirectoryIcon aria-hidden="true" className="size-3" />
            <span className="truncate">Files</span>
          </span>
        </TabsTrigger>
        <TabsTrigger
          value="dependencies"
          title="Dependencies"
          className="min-w-0 flex-[1.4] gap-1 px-1 text-xs"
        >
          <span className="flex min-w-0 items-center gap-1">
            <PackageIcon aria-hidden="true" className="size-3" />
            <span className="truncate text-left">Dependencies</span>
          </span>
        </TabsTrigger>
      </TabsList>
      <TabsContent
        value="files"
        forceMount
        className="min-h-0 data-[state=inactive]:hidden"
      >
        <FileList project={project} edits={edits} change={changeProject} />
      </TabsContent>
      <TabsContent
        value="dependencies"
        forceMount
        className="min-h-0 data-[state=inactive]:hidden"
      >
        <PythonDependencies
          entries={dependencies}
          versions={versions}
          busy={busy || !!dependencyError}
          resolved={resolved}
          update={dependencyUpdate}
          change={changeDependencies}
          error={dependencyError}
          openManifest={() =>
            changeProject(openProjectFile(project, pyprojectPath))
          }
        />
      </TabsContent>
    </Tabs>
  );
}

function FileList({
  project,
  edits,
  change,
}: {
  project: PythonProject;
  edits: ProjectEdit[];
  change: (project: PythonProject) => void;
}) {
  const [action, setAction] = useState<"new" | "rename" | "delete">();
  const [path, setPath] = useState("");
  const [query, setQuery] = useState<string | null>(null);
  const [copyResult, setCopyResult] = useState("");
  const filterInput = useRef<HTMLInputElement>(null);
  const filterButton = useRef<HTMLButtonElement>(null);
  const id = useId();
  const current = useRef({ project, change });
  current.current = { project, change };
  const paths = project.files.map(({ path }) => path);
  const gitStatus = useMemo<GitStatusEntry[]>(
    () =>
      edits.flatMap((edit) =>
        edit.content === undefined
          ? []
          : [
              {
                path: displayHex(edit.path_hex).slice(projectFolder.length + 1),
                status: edit.expected_blob ? "modified" : "added",
              },
            ],
      ),
    [edits],
  );
  const previousPaths = useRef(paths);
  const syncingSelection = useRef(false);
  const { model } = useFileTree({
    paths,
    gitStatus,
    initialExpansion: "closed",
    stickyFolders: true,
    flattenEmptyDirectories: false,
    search: true,
    fileTreeSearchMode: "hide-non-matches",
    searchBlurBehavior: "retain",
    itemHeight: matchMedia("(pointer: coarse)").matches ? 44 : 32,
    density: "default",
    icons: "complete",
    labels: {
      gitStatusTitles: {
        added: "Added to draft",
        modified: "Modified in draft",
      },
    },
    unsafeCSS:
      fileTreeNavigationCSS +
      hideTreeSearchCSS +
      `
      [data-item-git-status] > [data-item-section="content"] {
        color: var(--trees-fg);
      }
    `,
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
  useLayoutEffect(() => setCopyResult(""), [project.active]);
  useLayoutEffect(() => {
    model.setSearch(query?.trim() || null);
  }, [model, query]);
  useLayoutEffect(() => model.setGitStatus(gitStatus), [gitStatus, model]);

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
        reveal(active);
        model.getItem(active)?.select();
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

  function reveal(file: string) {
    const segments = file.split("/");
    let directoryPath = "";
    for (const segment of segments.slice(0, -1)) {
      directoryPath += `${segment}/`;
      const directory = model.getItem(directoryPath);
      if (directory && "expand" in directory) directory.expand();
    }
    model.scrollToPath(file, { offset: "nearest" });
  }

  function collapseFolders() {
    const folders = model
      .getVisibleRows(0, model.getVisibleCount())
      .filter((row) => row.kind === "directory" && row.isExpanded);
    for (const { path } of folders.reverse()) {
      const folder = model.getItem(path);
      if (folder && "collapse" in folder) folder.collapse();
    }
  }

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
      <div className="flex min-h-9 shrink-0 items-center gap-0.5 border-b px-2">
        <h3 className="mr-auto min-w-0 truncate pl-1 text-xs font-semibold">
          Explorer
        </h3>
        <Button
          ref={filterButton}
          variant="ghost"
          size="icon-sm"
          className="pointer-coarse:size-11"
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
          className="pointer-coarse:size-11"
          aria-label="New Python file"
          title="New Python file"
          onClick={() => open("new")}
        >
          <FileAddedIcon />
        </Button>
        <Button
          variant="ghost"
          size="icon-sm"
          className="pointer-coarse:size-11"
          aria-label="Collapse folders"
          title="Collapse folders"
          disabled={searching || !paths.some((path) => path.includes("/"))}
          onClick={collapseFolders}
        >
          <FoldIcon />
        </Button>
        <DropdownMenu modal={false}>
          <DropdownMenuTrigger asChild>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="File actions"
              title="File actions"
              className="pointer-coarse:size-11"
            >
              <KebabHorizontalIcon />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            collisionPadding={8}
            className="w-max max-w-[calc(100vw-1rem)] whitespace-nowrap"
          >
            <DropdownMenuItem
              disabled={!project.active}
              onSelect={() => {
                if (project.active) {
                  setQuery(null);
                  model.setSearch(null);
                  reveal(project.active);
                }
              }}
            >
              <SearchIcon /> Reveal active file
            </DropdownMenuItem>
            <DropdownMenuItem
              disabled={!project.active}
              onSelect={async () => {
                if (!project.active) return;
                try {
                  await navigator.clipboard.writeText(
                    `${projectFolder}/${project.active}`,
                  );
                  setCopyResult("Repository path copied.");
                } catch {
                  setCopyResult("Could not copy the repository path.");
                }
              }}
            >
              <CopyIcon /> Copy repository path
            </DropdownMenuItem>
            <DropdownMenuItem
              disabled={!project.active || project.active === pyprojectPath}
              onSelect={() => open("rename")}
            >
              <PencilIcon /> Rename file
            </DropdownMenuItem>
            <DropdownMenuItem
              variant="destructive"
              disabled={
                !project.active ||
                project.active === pyprojectPath ||
                project.files.length === 1
              }
              onSelect={() => open("delete")}
            >
              <TrashIcon /> Delete file
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      {searching && (
        <div className="relative shrink-0 px-2 py-2">
          <Input
            ref={filterInput}
            aria-label="Find Python files"
            placeholder="Find Python files"
            className="pr-8"
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                setQuery(null);
                filterButton.current?.focus();
              } else if (event.key === "Enter" && matchingPaths.length === 1) {
                event.preventDefault();
                const next = openProjectFile(project, matchingPaths[0]);
                if (next === project && next.active !== matchingPaths[0])
                  return;
                change(next);
                setQuery(null);
                filterButton.current?.focus();
              }
            }}
          />
          <Button
            variant="ghost"
            size="icon-xs"
            className="absolute inset-y-0 right-3 my-auto"
            aria-label="Clear file filter"
            onClick={() => {
              setQuery("");
              filterInput.current?.focus();
            }}
          >
            <XIcon />
          </Button>
        </div>
      )}
      {query?.trim() && matchingPaths.length === 0 && (
        <p role="status" className="px-3 py-2 text-xs text-muted-foreground">
          No matching files.
        </p>
      )}
      <FileTree
        model={model}
        className="repository-tree mt-1.5 [--trees-git-added-color-override:color-mix(in_oklch,var(--success),var(--foreground)_20%)] [--trees-git-modified-color-override:color-mix(in_oklch,var(--info),var(--foreground)_20%)]"
        style={{ flex: 1, height: 0, minHeight: 0 }}
        role="region"
        aria-label="Python project files"
      />
      <div className="flex min-h-7 shrink-0 items-center justify-between gap-1 border-t px-2 text-xs text-muted-foreground">
        <span
          role="status"
          className="truncate"
          title={copyResult || `${projectFolder}/`}
        >
          {copyResult || `${projectFolder}/`}
        </span>
        {edits.length > 0 && (
          <span className="shrink-0">
            {edits.length} {edits.length === 1 ? "change" : "changes"}
          </span>
        )}
      </div>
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
                <Label htmlFor={id} className="text-sm font-medium">
                  File path
                </Label>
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
