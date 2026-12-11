import { Button } from "@/components/ui/button";
import { OverlayContainer } from "@/components/ui/overlay-container";
import {
  ResizableHandle,
  ResizablePanel,
  ResizablePanelGroup,
} from "@/components/ui/resizable";
import {
  MaximizeIcon,
  MinimizeIcon,
  MinusIcon,
  EllipsisIcon,
  PanelBottomIcon,
  PanelLeftIcon,
  PanelRightIcon,
} from "lucide-react";
import { TerminalIcon } from "@primer/octicons-react";
import {
  useId,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import type { PanelImperativeHandle } from "react-resizable-panels";

const resizeTarget = { coarse: 32, fine: 16 };
const controlSize = "pointer-coarse:min-h-11 pointer-coarse:min-w-11";
const handleStyle = "shrink-0 hover:bg-ring data-[resize-active]:bg-ring";

export function PythonWorkspace({
  summary,
  action,
  tools,
  files,
  editor,
  output,
  hasOutput,
  outputHasError,
}: {
  summary: ReactNode;
  action: ReactNode;
  tools: ReactNode;
  files: ReactNode;
  editor: ReactNode;
  output: ReactNode;
  hasOutput: boolean;
  outputHasError: boolean;
}) {
  const titleId = useId();
  const projectId = useId();
  const outputId = useId();
  const [surface, setSurface] = useState<HTMLDialogElement | null>(null);
  const [focused, setFocused] = useState(false);
  const [width, setWidth] = useState(() => window.innerWidth);
  const [toolsOpen, setToolsOpen] = useState(false);
  const [dock, setDock] = useState<"bottom" | "right">("bottom");
  const [filesCollapsed, setFilesCollapsed] = useState(() => width < 640);
  const [outputCollapsed, setOutputCollapsed] = useState(() => width < 640);
  const filesPanel = useRef<PanelImperativeHandle>(null);
  const outputPanel = useRef<PanelImperativeHandle>(null);
  const outputToggle = useRef<HTMLButtonElement>(null);
  const focusToggle = useRef<HTMLButtonElement>(null);
  const toolsToggle = useRef<HTMLButtonElement>(null);
  const stacked = width < 640;
  const canDockRight = width >= 960;
  const dockedRight = canDockRight && dock === "right";

  useLayoutEffect(() => {
    const frame = surface?.parentElement;
    if (!surface || !frame) return;
    const measure = () => {
      setWidth(surface.clientWidth);
      // Use the inline frame's page position so scrolling and full screen do
      // not resize the workbench's slot in the document.
      const offset = frame.getBoundingClientRect().top + window.scrollY;
      const inset = `${Math.max(0, offset)}px`;
      if (frame.style.getPropertyValue("--python-workbench-inset") !== inset)
        frame.style.setProperty("--python-workbench-inset", inset);
    };
    const observer = new ResizeObserver(measure);
    observer.observe(surface);
    observer.observe(document.body);
    window.addEventListener("resize", measure);
    measure();
    return () => {
      observer.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [surface]);

  useLayoutEffect(() => {
    if (stacked) {
      filesPanel.current?.collapse();
      outputPanel.current?.collapse();
    }
  }, [stacked]);

  function focusWorkspace(next: boolean) {
    if (!surface) return;
    // Move the same dialog onto the top layer so editors and workers stay live.
    surface.close();
    if (next) surface.showModal();
    else surface.show();
    setFocused(next);
    if (stacked) setToolsOpen(false);
    (stacked ? toolsToggle.current : focusToggle.current)?.focus({
      preventScroll: true,
    });
  }

  function minimizeOutput() {
    outputToggle.current?.focus({ preventScroll: true });
    outputPanel.current?.collapse();
  }

  const OutputIcon = dockedRight ? PanelRightIcon : PanelBottomIcon;
  const showOutputControl = !stacked || hasOutput || !outputCollapsed;
  const outputControl = (
    <Button
      ref={outputToggle}
      variant="ghost"
      size="icon-sm"
      className={`${controlSize} relative max-sm:min-h-11 max-sm:min-w-11`}
      aria-label={outputCollapsed ? "Show output" : "Hide output"}
      title={outputCollapsed ? "Show output" : "Hide output"}
      aria-describedby={
        outputCollapsed && outputHasError ? `${outputId}-error` : undefined
      }
      aria-expanded={!outputCollapsed}
      aria-controls={outputId}
      onClick={() => {
        if (!outputCollapsed) outputPanel.current?.collapse();
        else if (stacked) {
          filesPanel.current?.collapse();
          outputPanel.current?.resize("48%");
        } else outputPanel.current?.expand();
      }}
    >
      <OutputIcon />
      {outputCollapsed && hasOutput && (
        <span
          aria-hidden
          className={`absolute top-1 right-1 size-1.5 rounded-full ${outputHasError ? "bg-destructive" : "bg-info"}`}
        />
      )}
      {outputCollapsed && outputHasError && (
        <span id={`${outputId}-error`} className="sr-only">
          Python run failed
        </span>
      )}
    </Button>
  );
  return (
    <div className="h-[max(20rem,calc(100dvh-var(--python-workbench-inset,0px)))] min-w-0">
      <dialog
        open
        ref={setSurface}
        role={focused ? undefined : "presentation"}
        aria-labelledby={focused ? titleId : undefined}
        className="static m-0 h-full max-h-none w-full max-w-none overflow-hidden overscroll-none border-0 bg-background p-0 text-foreground modal:fixed modal:inset-0 modal:h-dvh"
        onCancel={(event) => {
          if (event.defaultPrevented) return;
          event.preventDefault();
          focusWorkspace(false);
        }}
      >
        <OverlayContainer.Provider
          value={focused ? (surface ?? undefined) : undefined}
        >
          <section
            aria-label="Python workbench"
            data-focused={focused || undefined}
            className="flex h-full min-w-0 flex-col overflow-hidden rounded-lg border bg-background [--python-tab-height:2rem] max-sm:[--python-code-font-size:1rem] pointer-coarse:[--python-tab-height:2.75rem] data-[focused]:rounded-none data-[focused]:border-0"
          >
            <header className="flex shrink-0 flex-wrap items-center justify-between gap-x-2 gap-y-1 border-b bg-muted/40 px-3 py-1.5 sm:gap-x-4 sm:py-2">
              <div className="min-w-0">
                <h2 id={titleId} className="text-sm font-semibold">
                  Python workbench
                </h2>
                <div className={stacked ? "sr-only" : undefined}>{summary}</div>
              </div>
              {stacked && (
                <div className="flex items-center gap-0.5">
                  {action}
                  {showOutputControl && outputControl}
                  <Button
                    ref={toolsToggle}
                    size="icon-sm"
                    variant="ghost"
                    className="min-h-11 min-w-11"
                    aria-label="Workbench tools"
                    aria-expanded={toolsOpen}
                    onClick={() => setToolsOpen(!toolsOpen)}
                  >
                    <EllipsisIcon />
                  </Button>
                </div>
              )}
              <div
                className={`${stacked ? (toolsOpen ? "flex basis-full border-t pt-1.5" : "hidden") : "flex"} min-w-0 flex-wrap items-center gap-1`}
              >
                {tools}
                {!stacked && action}
                <div className="ml-1 flex items-center gap-0.5 border-l pl-1.5">
                  <Button
                    variant="ghost"
                    size="icon-sm"
                    className={controlSize}
                    aria-label={filesCollapsed ? "Show files" : "Hide files"}
                    title={filesCollapsed ? "Show files" : "Hide files"}
                    aria-expanded={!filesCollapsed}
                    aria-controls={projectId}
                    onClick={() => {
                      if (!filesCollapsed) filesPanel.current?.collapse();
                      else if (stacked) {
                        outputPanel.current?.collapse();
                        filesPanel.current?.resize("65%");
                        setToolsOpen(false);
                      } else filesPanel.current?.expand();
                    }}
                  >
                    <PanelLeftIcon />
                  </Button>
                  {(!stacked || !showOutputControl) && outputControl}
                  <Button
                    ref={focusToggle}
                    variant="ghost"
                    size="icon-sm"
                    className={controlSize}
                    aria-label={focused ? "Exit full screen" : "Full screen"}
                    title={focused ? "Exit full screen" : "Full screen"}
                    onClick={() => focusWorkspace(!focused)}
                  >
                    {focused ? <MinimizeIcon /> : <MaximizeIcon />}
                  </Button>
                </div>
              </div>
            </header>
            <ResizablePanelGroup
              orientation={stacked ? "vertical" : "horizontal"}
              className="min-h-0 flex-1"
              resizeTargetMinimumSize={resizeTarget}
            >
              <ResizablePanel
                panelRef={filesPanel}
                collapsible
                defaultSize={filesCollapsed ? "0%" : stacked ? "33%" : "16rem"}
                minSize={stacked ? "20%" : "13rem"}
                maxSize={stacked ? "65%" : "48%"}
                groupResizeBehavior={
                  stacked ? "preserve-relative-size" : "preserve-pixel-size"
                }
                onResize={({ asPercentage }) =>
                  setFilesCollapsed(asPercentage === 0)
                }
              >
                <div
                  id={projectId}
                  hidden={filesCollapsed}
                  className="h-full min-w-0 overflow-hidden bg-muted/20"
                >
                  {files}
                </div>
              </ResizablePanel>
              <ResizableHandle
                withHandle
                aria-label="Resize files pane"
                className={stacked && filesCollapsed ? "hidden" : handleStyle}
              />
              <ResizablePanel minSize="35%">
                <ResizablePanelGroup
                  orientation={dockedRight ? "horizontal" : "vertical"}
                  resizeTargetMinimumSize={resizeTarget}
                >
                  <ResizablePanel minSize="36%">{editor}</ResizablePanel>
                  <ResizableHandle
                    withHandle
                    aria-label="Resize output pane"
                    className={
                      stacked && outputCollapsed ? "hidden" : handleStyle
                    }
                  />
                  <ResizablePanel
                    panelRef={outputPanel}
                    defaultSize={outputCollapsed ? "0%" : "32%"}
                    minSize="18%"
                    maxSize="64%"
                    collapsible
                    onResize={({ asPercentage }) =>
                      setOutputCollapsed(asPercentage === 0)
                    }
                  >
                    <section
                      id={outputId}
                      hidden={outputCollapsed}
                      aria-label="Python output"
                      className="flex h-full min-w-0 flex-col"
                    >
                      <div className="flex min-h-8 shrink-0 items-center gap-0.5 border-b bg-muted/25 pr-1.5 pl-3">
                        <h3 className="m-0 mr-auto flex items-center gap-1.5 text-xs font-medium">
                          <TerminalIcon
                            aria-hidden="true"
                            className="size-3.5 text-muted-foreground"
                          />
                          Output
                        </h3>
                        {canDockRight && (
                          <Button
                            variant="ghost"
                            size="icon-sm"
                            className={controlSize}
                            aria-label={
                              dockedRight
                                ? "Dock output to bottom"
                                : "Dock output to right"
                            }
                            title={
                              dockedRight
                                ? "Dock output to bottom"
                                : "Dock output to right"
                            }
                            onClick={() =>
                              setDock(dockedRight ? "bottom" : "right")
                            }
                          >
                            {dockedRight ? (
                              <PanelBottomIcon />
                            ) : (
                              <PanelRightIcon />
                            )}
                          </Button>
                        )}
                        <Button
                          variant="ghost"
                          size="icon-sm"
                          className={controlSize}
                          aria-label="Minimize output"
                          title="Minimize output"
                          onClick={minimizeOutput}
                        >
                          <MinusIcon />
                        </Button>
                      </div>
                      {output}
                    </section>
                  </ResizablePanel>
                </ResizablePanelGroup>
              </ResizablePanel>
            </ResizablePanelGroup>
          </section>
        </OverlayContainer.Provider>
      </dialog>
    </div>
  );
}
