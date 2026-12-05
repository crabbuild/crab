import { useRef, useState } from "react";
import {
  ArrowLeftRightIcon,
  CalendarRangeIcon,
  Columns3Icon,
  CopyIcon,
  GripVerticalIcon,
  PencilIcon,
  PlusIcon,
  Table2Icon,
  Trash2Icon,
} from "lucide-react";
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
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { Field, FieldGroup, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { TabsList, TabsTrigger } from "@/components/ui/tabs";
import { cn } from "@/lib/utils";
import { CommandError, useProjectCommands } from "./commands";
import { selectedGrouping } from "./grouping";
import type {
  Command,
  Definition,
  Layout,
  Project,
  ProjectTarget,
  View,
} from "./model";

const layoutIcons = {
  table: Table2Icon,
  board: Columns3Icon,
  roadmap: CalendarRangeIcon,
};

const LAYOUT_LABELS: Record<Layout, string> = {
  table: "Table",
  board: "Board",
  roadmap: "Roadmap",
};

function nextViewName(views: readonly View[], base: string): string {
  const existing = new Set(views.map((view) => view.name.toLowerCase()));
  if (!existing.has(base.toLowerCase())) return base;
  let index = 2;
  while (existing.has(`${base} ${index}`.toLowerCase())) index += 1;
  return `${base} ${index}`;
}

export function ProjectViewTabs({
  project,
  active,
  overview,
  target,
  editable,
  issueTypes = false,
  preserveSelection,
  onSelectView,
}: {
  project: Project;
  active: string;
  overview?: boolean;
  target?: ProjectTarget;
  editable: boolean;
  issueTypes?: boolean;
  preserveSelection: () => void;
  onSelectView?: (viewId: string) => void;
}) {
  const commands = useProjectCommands();
  const { views } = project.definition;
  const selected = views.findIndex((view) => view.id === active);
  const current = selected >= 0 ? views[selected] : undefined;
  const drag = useRef<{ from: number; version: number } | undefined>(undefined);
  const [dropIndex, setDropIndex] = useState<number>();
  const [renaming, setRenaming] = useState<View>();
  const [renameValue, setRenameValue] = useState("");
  const canReorder = !!target && views.length > 1;
  const enabled = canReorder && editable;
  const canEditView = !!target && editable;

  function finishDrag() {
    drag.current = undefined;
    setDropIndex(undefined);
  }

  function submitCommand(
    command: Extract<Command, { kind: "edit" | "reorder_views" }>,
  ) {
    if (!target) return Promise.resolve(undefined);
    return "repo" in target
      ? commands.submit(target.repo, command)
      : commands.submitOrganization(target.organization, command);
  }

  function saveDefinition(definition: Definition) {
    return submitCommand({
      kind: "edit",
      project: project.id,
      version: project.version,
      definition,
      archived: project.archived,
    });
  }

  function move(from: number, to: number, version: number) {
    if (!enabled || !target || from === to || to < 0 || to >= views.length)
      return;
    const order = views.map((view) => view.id);
    const moved = order[from];
    if (!moved) return;
    order.splice(from, 1);
    order.splice(to, 0, moved);
    preserveSelection();
    void submitCommand({
      kind: "reorder_views",
      project: project.id,
      version,
      order,
    });
  }

  async function createView(layout: Layout) {
    if (!canEditView || views.length >= 12) return;
    const view: View = {
      id: crypto.randomUUID(),
      name: nextViewName(views, LAYOUT_LABELS[layout]),
      layout,
      query: "",
      status: null,
      hide_closed: false,
      group_by: layout === "board" ? "status" : undefined,
    };
    const result = await saveDefinition({
      ...project.definition,
      views: [...views, view],
    });
    if (result?.outcome === "applied") onSelectView?.(view.id);
  }

  async function changeLayout(view: View, layout: Layout) {
    if (!canEditView || view.layout === layout) return;
    await saveDefinition({
      ...project.definition,
      views: views.map((entry) =>
        entry.id === view.id
          ? {
              ...entry,
              layout,
              group_by: selectedGrouping(
                layout,
                project.definition.fields,
                issueTypes,
                entry.group_by,
              ),
            }
          : entry,
      ),
    });
  }

  async function duplicateView(view: View) {
    if (!canEditView || views.length >= 12) return;
    const copy: View = {
      ...view,
      id: crypto.randomUUID(),
      name: nextViewName(views, `${view.name} copy`).slice(0, 60),
    };
    const result = await saveDefinition({
      ...project.definition,
      views: [...views, copy],
    });
    if (result?.outcome === "applied") onSelectView?.(copy.id);
  }

  async function deleteView(view: View) {
    if (!canEditView || views.length <= 1) return;
    const nextViews = views.filter((entry) => entry.id !== view.id);
    const result = await saveDefinition({
      ...project.definition,
      views: nextViews,
    });
    if (result?.outcome === "applied" && nextViews[0])
      onSelectView?.(nextViews[0].id);
  }

  return (
    <>
      <div className="project-view-bar">
        <TabsList
          variant="line"
          className="project-view-tabs min-w-0 justify-start"
          aria-label="Project views"
        >
          {overview && <TabsTrigger value="overview">Overview</TabsTrigger>}
          {views.map((view, index) => {
            const Icon = layoutIcons[view.layout];
            return (
              <div
                key={view.id}
                role="presentation"
                data-view-tab={view.id}
                className={cn(
                  "flex h-full shrink-0 items-center",
                  dropIndex === index && "ring-1 ring-inset ring-primary",
                )}
                onDragOver={(event) => {
                  if (!enabled || !drag.current || drag.current.from === index)
                    return;
                  event.preventDefault();
                  event.dataTransfer.dropEffect = "move";
                  setDropIndex(index);
                }}
                onDragLeave={(event) => {
                  if (
                    !(event.relatedTarget instanceof Node) ||
                    !event.currentTarget.contains(event.relatedTarget)
                  )
                    setDropIndex(undefined);
                }}
                onDrop={(event) => {
                  const captured = drag.current;
                  if (!captured) return;
                  event.preventDefault();
                  finishDrag();
                  if (captured.version === project.version)
                    move(captured.from, index, captured.version);
                }}
              >
                {canReorder && (
                  <span
                    aria-hidden="true"
                    data-view-tab-handle={view.id}
                    draggable={enabled}
                    className={cn(
                      "hidden h-full w-4 items-center justify-center text-muted-foreground sm:flex",
                      enabled && "cursor-grab active:cursor-grabbing",
                    )}
                    onDragStart={(event) => {
                      if (!enabled) return;
                      drag.current = { from: index, version: project.version };
                      event.dataTransfer.effectAllowed = "move";
                      event.dataTransfer.setData("text/plain", view.id);
                    }}
                    onDragEnd={finishDrag}
                  >
                    <GripVerticalIcon className="size-3.5" />
                  </span>
                )}
                <TabsTrigger value={view.id}>
                  <Icon data-icon="inline-start" />
                  {view.name}
                </TabsTrigger>
              </div>
            );
          })}
          <TabsTrigger value="history">History</TabsTrigger>
        </TabsList>
        <div className="project-view-actions">
          {current && (canReorder || canEditView) && (
            <DropdownMenu modal={false}>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  disabled={!canEditView}
                  aria-label={
                    canReorder
                      ? `Reorder ${current.name} view`
                      : `View options for ${current.name}`
                  }
                >
                  <ArrowLeftRightIcon />
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-48">
                {canReorder && (
                  <>
                    <DropdownMenuItem
                      disabled={selected === 0}
                      onSelect={() =>
                        move(selected, selected - 1, project.version)
                      }
                    >
                      Move left
                    </DropdownMenuItem>
                    <DropdownMenuItem
                      disabled={selected === views.length - 1}
                      onSelect={() =>
                        move(selected, selected + 1, project.version)
                      }
                    >
                      Move right
                    </DropdownMenuItem>
                    <DropdownMenuSeparator />
                  </>
                )}
                <DropdownMenuLabel>Layout</DropdownMenuLabel>
                <DropdownMenuRadioGroup
                  value={current.layout}
                  onValueChange={(value) =>
                    void changeLayout(current, value as Layout)
                  }
                >
                  {(["table", "board", "roadmap"] as const).map((layout) => {
                    const Icon = layoutIcons[layout];
                    return (
                      <DropdownMenuRadioItem key={layout} value={layout}>
                        <Icon
                          aria-hidden="true"
                          className="text-muted-foreground"
                        />
                        {LAYOUT_LABELS[layout]}
                      </DropdownMenuRadioItem>
                    );
                  })}
                </DropdownMenuRadioGroup>
                <DropdownMenuSeparator />
                <DropdownMenuItem
                  onSelect={() => {
                    setRenaming(current);
                    setRenameValue(current.name);
                  }}
                >
                  <PencilIcon aria-hidden="true" />
                  Rename view
                </DropdownMenuItem>
                <DropdownMenuItem
                  disabled={views.length >= 12}
                  onSelect={() => void duplicateView(current)}
                >
                  <CopyIcon aria-hidden="true" />
                  Duplicate view
                </DropdownMenuItem>
                <DropdownMenuItem
                  disabled={views.length <= 1}
                  onSelect={() => void deleteView(current)}
                >
                  <Trash2Icon aria-hidden="true" />
                  Delete view
                </DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenu>
          )}
          {canEditView && views.length < 12 && (
            <DropdownMenu modal={false}>
              <DropdownMenuTrigger asChild>
                <Button
                  type="button"
                  variant="ghost"
                  size="sm"
                  aria-label="New view"
                >
                  <PlusIcon data-icon="inline-start" aria-hidden="true" />
                  <span className="hidden sm:inline">New view</span>
                </Button>
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" className="w-44">
                <DropdownMenuLabel>Create view</DropdownMenuLabel>
                {(["table", "board", "roadmap"] as const).map((layout) => {
                  const Icon = layoutIcons[layout];
                  return (
                    <DropdownMenuItem
                      key={layout}
                      onSelect={() => void createView(layout)}
                    >
                      <Icon
                        aria-hidden="true"
                        className="text-muted-foreground"
                      />
                      {LAYOUT_LABELS[layout]}
                    </DropdownMenuItem>
                  );
                })}
              </DropdownMenuContent>
            </DropdownMenu>
          )}
        </div>
      </div>
      {renaming && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !commands.locked) setRenaming(undefined);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Rename view</DialogTitle>
              <DialogDescription>
                Choose a short name for {renaming.name}.
              </DialogDescription>
            </DialogHeader>
            <form
              className="grid gap-4"
              onSubmit={async (event) => {
                event.preventDefault();
                if (!renameValue.trim() || commands.locked) return;
                const result = await saveDefinition({
                  ...project.definition,
                  views: views.map((entry) =>
                    entry.id === renaming.id
                      ? { ...entry, name: renameValue.trim() }
                      : entry,
                  ),
                });
                if (result?.outcome === "applied") setRenaming(undefined);
              }}
            >
              <FieldGroup>
                <Field>
                  <FieldLabel htmlFor="project-view-rename">
                    View name
                  </FieldLabel>
                  <Input
                    id="project-view-rename"
                    required
                    maxLength={60}
                    value={renameValue}
                    onChange={(event) => setRenameValue(event.target.value)}
                    disabled={commands.locked}
                  />
                </Field>
              </FieldGroup>
              <CommandError />
              <DialogFooter>
                <Button
                  type="button"
                  variant="outline"
                  disabled={commands.locked}
                  onClick={() => setRenaming(undefined)}
                >
                  Cancel
                </Button>
                <Button
                  type="submit"
                  disabled={!renameValue.trim() || commands.locked}
                >
                  Save view name
                </Button>
              </DialogFooter>
            </form>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
