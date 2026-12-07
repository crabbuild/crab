import { Tabs, TabsContent, TabsList, TabsTrigger } from "@/components/ui/tabs";
import { XIcon } from "@primer/octicons-react";
import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  type ComponentProps,
} from "react";
import { FileTypeIcon } from "../file-type-icon";
import { PythonEditor, type PythonEditorSnapshots } from "./python-editor";
import type { PythonProject } from "./python-project";

export function PythonEditorTabs({
  project,
  select,
  close,
  edit,
  ...editor
}: Omit<
  ComponentProps<typeof PythonEditor>,
  "path" | "source" | "onChange" | "snapshots"
> & {
  project: PythonProject;
  select: (path: string) => void;
  close: (path: string) => void;
  edit: (path: string, source: string) => void;
}) {
  const snapshots = useRef<PythonEditorSnapshots>(new Map());
  const strip = useRef<HTMLDivElement>(null);
  const empty = useRef<HTMLParagraphElement>(null);
  const focusAfterClose = useRef(false);
  const { active, tabs, files } = project;
  const byPath = useMemo(
    () => new Map(files.map((file) => [file.path, file])),
    [files],
  );
  const names = tabs.map((path) => path.slice(path.lastIndexOf("/") + 1));

  useEffect(() => {
    for (const path of snapshots.current.keys()) {
      if (!byPath.has(path)) snapshots.current.delete(path);
    }
  }, [byPath]);

  useLayoutEffect(() => {
    const list = strip.current;
    const selected = list?.querySelector<HTMLElement>(
      '[role="tab"][aria-selected="true"]',
    );
    if (list && selected) {
      const outer = list.getBoundingClientRect();
      const inner = selected.getBoundingClientRect();
      if (inner.left < outer.left) list.scrollLeft += inner.left - outer.left;
      if (inner.right > outer.right)
        list.scrollLeft += inner.right - outer.right;
    }
    if (focusAfterClose.current) {
      (selected ?? empty.current)?.focus({ preventScroll: true });
      focusAfterClose.current = false;
    }
  }, [active, tabs]);

  function closeTab(path: string) {
    focusAfterClose.current = path === active;
    close(path);
  }

  if (!active)
    return (
      <div className="grid h-full place-content-center px-5 text-center">
        <p ref={empty} tabIndex={-1} className="text-sm text-muted-foreground">
          Select a file from Files to start editing.
        </p>
      </div>
    );

  return (
    <Tabs
      value={active}
      onValueChange={select}
      className="relative h-full min-w-0 gap-0"
    >
      <div
        ref={strip}
        className="shrink-0 overflow-x-auto bg-muted/30 max-sm:pr-10"
      >
        <TabsList
          variant="editor"
          aria-label="Open Python files"
          className="min-w-full justify-start border-b px-1 pt-0.5 group-data-[orientation=horizontal]/tabs:h-(--python-tab-height)"
        >
          {tabs.map((path, index) => {
            const name = names[index];
            const duplicate = names.indexOf(name) !== names.lastIndexOf(name);
            return (
              <TabsTrigger
                key={path}
                value={path}
                title={path}
                aria-label={duplicate ? path : undefined}
                aria-keyshortcuts="Delete"
                className="max-w-52 text-xs group-data-[variant=editor]/tabs-list:h-full group-data-[variant=editor]/tabs-list:px-2 group-data-[variant=editor]/tabs-list:py-0"
                onKeyDown={(event) => {
                  if (event.key === "Delete") {
                    event.preventDefault();
                    closeTab(path);
                  }
                }}
              >
                <FileTypeIcon path={path} className="size-3.5" />
                <span className="truncate">{duplicate ? path : name}</span>
                <span
                  title={`Close ${path}`}
                  aria-hidden="true"
                  className="grid size-5 shrink-0 place-items-center rounded-sm text-muted-foreground hover:bg-accent hover:text-foreground [&_svg]:size-3"
                  onMouseDown={(event) => event.preventDefault()}
                  onClick={(event) => {
                    event.stopPropagation();
                    closeTab(path);
                  }}
                >
                  <XIcon />
                </span>
              </TabsTrigger>
            );
          })}
        </TabsList>
      </div>
      {tabs.map((path) => {
        const file = byPath.get(path);
        if (!file) return null;
        return (
          <TabsContent key={path} value={path} className="min-h-0">
            <PythonEditor
              {...editor}
              path={path}
              source={file.source}
              snapshots={snapshots.current}
              onChange={(source) => edit(path, source)}
            />
          </TabsContent>
        );
      })}
    </Tabs>
  );
}
