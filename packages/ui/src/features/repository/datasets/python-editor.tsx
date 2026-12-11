import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useEffect, useRef } from "react";
import { pythonHighlight } from "./python-syntax";
import { isPythonPath, pythonFileUri } from "./python-project";

import { startCompletion } from "@codemirror/autocomplete";
import type { LSPClient } from "@codemirror/lsp-client";
import { lintGutter, lintKeymap, openLintPanel } from "@codemirror/lint";
import {
  copyLineDown,
  defaultKeymap,
  history,
  historyField,
  historyKeymap,
  indentSelection,
  toggleComment,
} from "@codemirror/commands";
import { python } from "@codemirror/lang-python";
import {
  bracketMatching,
  foldGutter,
  foldKeymap,
  indentOnInput,
  indentUnit,
  syntaxHighlighting,
  toggleFold,
} from "@codemirror/language";
import {
  gotoLine,
  openSearchPanel,
  search,
  searchKeymap,
} from "@codemirror/search";
import {
  drawSelection,
  EditorView,
  keymap,
  lineNumbers,
  type Command,
} from "@codemirror/view";
import { Compartment, EditorState } from "@codemirror/state";
import { KebabHorizontalIcon } from "@primer/octicons-react";
import {
  CircleAlertIcon,
  CircleHelpIcon,
  CopyIcon,
  FoldVerticalIcon,
  IndentIncreaseIcon,
  ListOrderedIcon,
  ListTreeIcon,
  MessageSquareIcon,
  NavigationIcon,
  PencilIcon,
  RefreshCwIcon,
  SearchIcon,
  SparklesIcon,
} from "lucide-react";

const editActions = [
  { label: "Find and replace", icon: SearchIcon, command: openSearchPanel },
  { label: "Go to line", icon: ListOrderedIcon, command: gotoLine },
  { label: "Toggle comment", icon: MessageSquareIcon, command: toggleComment },
  { label: "Duplicate lines", icon: CopyIcon, command: copyLineDown },
  {
    label: "Indent selection",
    icon: IndentIncreaseIcon,
    command: indentSelection,
  },
  {
    label: "Fold or unfold block",
    icon: FoldVerticalIcon,
    command: toggleFold,
  },
];

const intelligenceActions = [
  {
    label: "Go to definition",
    icon: NavigationIcon,
    command: "jumpToDefinition",
  },
  { label: "Find references", icon: ListTreeIcon, command: "findReferences" },
  { label: "Rename symbol", icon: PencilIcon, command: "renameSymbol" },
  {
    label: "Signature help",
    icon: CircleHelpIcon,
    command: "showSignatureHelp",
  },
] as const;

const editorTheme = EditorView.theme({
  "&": {
    height: "100%",
    color: "var(--foreground)",
    backgroundColor: "var(--background)",
  },
  ".cm-scroller": {
    fontFamily: "var(--font-mono)",
    fontSize: "var(--python-code-font-size, var(--text-caption))",
    lineHeight: "1.65",
    overflow: "auto",
    overscrollBehavior: "contain",
  },
  ".cm-content": {
    paddingBlock: "10px",
    caretColor: "var(--foreground)",
  },
  ".cm-line": { paddingInline: "10px" },
  ".cm-gutters": {
    backgroundColor: "var(--muted)",
    color: "var(--muted-foreground)",
    border: "0",
  },
  ".cm-lineNumbers .cm-gutterElement": { paddingInline: "8px" },
  ".cm-selectionBackground, ::selection": {
    backgroundColor: "var(--secondary) !important",
  },
  ".cm-cursor": { borderLeftColor: "var(--foreground)" },
  ".cm-tooltip": {
    backgroundColor: "var(--popover)",
    color: "var(--popover-foreground)",
    borderColor: "var(--border)",
    borderRadius: "var(--radius)",
  },
  ".cm-panels": {
    backgroundColor: "var(--muted)",
    color: "var(--foreground)",
    borderColor: "var(--border)",
  },
  ".cm-panel .cm-textfield, .cm-panel .cm-button": {
    background: "var(--background)",
    color: "var(--foreground)",
    border: "1px solid var(--border)",
    borderRadius: "var(--radius-sm)",
  },
  "&.cm-focused": { outline: "none" },
});

export type PythonEditorSnapshots = Map<
  string,
  {
    state: { doc: string; selection: unknown; history?: unknown };
    scroll: ReturnType<EditorView["scrollSnapshot"]>;
  }
>;
const snapshotFields = { history: historyField };
const pythonLanguageExtension = new Compartment();

export function PythonEditor({
  path,
  source,
  help,
  client,
  languageFailed,
  retryLanguage,
  snapshots,
  onChange,
  onRun,
}: {
  path: string;
  source: string;
  help: string;
  client?: LSPClient;
  languageFailed: boolean;
  retryLanguage: () => void;
  snapshots: PythonEditorSnapshots;
  onChange: (source: string) => void;
  onRun: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView>(null);
  const sourceRef = useRef(source);
  const changeRef = useRef(onChange);
  const runRef = useRef(onRun);
  const isPython = isPythonPath(path);
  const actionsLabel = isPython
    ? "Python code actions"
    : "Project configuration actions";
  changeRef.current = onChange;
  runRef.current = onRun;
  sourceRef.current = source;

  useEffect(() => {
    if (!container.current) return;
    const runFromEditor = () => {
      runRef.current();
      return true;
    };
    const saved = snapshots.get(path);
    const restore = saved?.state.doc === sourceRef.current ? saved : undefined;
    const extensions = [
      ...(isPython
        ? [
            python(),
            syntaxHighlighting(pythonHighlight),
            foldGutter(),
            lintGutter(),
            indentOnInput(),
            indentUnit.of("    "),
          ]
        : []),
      pythonLanguageExtension.of([]),
      lineNumbers(),
      history(),
      drawSelection(),
      bracketMatching(),
      search({ top: true }),
      EditorView.lineWrapping,
      editorTheme,
      keymap.of([
        ...(isPython
          ? [
              { key: "Ctrl-Enter", run: runFromEditor },
              { mac: "Cmd-Enter", run: runFromEditor },
            ]
          : []),
        ...defaultKeymap,
        ...historyKeymap,
        ...lintKeymap,
        ...searchKeymap,
        ...foldKeymap,
      ]),
      EditorView.contentAttributes.of({
        "aria-label": isPython ? "Python code" : "Project configuration",
        ...(isPython ? { "aria-describedby": help } : {}),
        "aria-multiline": "true",
        autocapitalize: "off",
        spellcheck: "false",
      }),
      EditorView.updateListener.of((update) => {
        if (update.docChanged) changeRef.current(update.state.doc.toString());
      }),
    ];
    const state = restore
      ? EditorState.fromJSON(restore.state, { extensions }, snapshotFields)
      : EditorState.create({ doc: sourceRef.current, extensions });
    const view = new EditorView({
      parent: container.current,
      state,
      scrollTo: restore?.scroll,
    });
    view.scrollDOM.tabIndex = 0;
    view.scrollDOM.setAttribute("role", "region");
    view.scrollDOM.setAttribute(
      "aria-label",
      isPython ? "Python editor viewport" : "Project configuration viewport",
    );
    editor.current = view;
    return () => {
      editor.current = null;
      // Retain undo and cursor position without retaining a connection to an old server.
      snapshots.set(path, {
        state: view.state.toJSON(snapshotFields),
        scroll: view.scrollSnapshot(),
      });
      view.destroy();
    };
  }, [help, isPython, path, snapshots]);

  useEffect(() => {
    if (!isPython) return;
    editor.current?.dispatch({
      effects: pythonLanguageExtension.reconfigure(
        client?.plugin(pythonFileUri(path), "python") ?? [],
      ),
    });
  }, [client, isPython, path]);

  useEffect(() => {
    const view = editor.current;
    if (view && view.state.doc.toString() !== source) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: source },
      });
    }
  }, [source]);

  function commandAction(command: Command) {
    const view = editor.current;
    if (!view) return;
    view.focus();
    command(view);
  }

  async function languageAction(
    name: (typeof intelligenceActions)[number]["command"],
  ) {
    const view = editor.current;
    if (!view) return;
    const commands = await import("@codemirror/lsp-client");
    if (editor.current === view) {
      view.focus();
      commands[name](view);
    }
  }

  return (
    <div className="flex h-full min-w-0 flex-col">
      <div className="flex min-h-8 shrink-0 items-center gap-2 border-b px-3 text-xs text-muted-foreground max-sm:absolute max-sm:top-0 max-sm:right-0 max-sm:z-10 max-sm:h-(--python-tab-height) max-sm:border-0 max-sm:px-1">
        <span
          className="mr-auto min-w-0 truncate font-mono max-sm:sr-only"
          title={path}
        >
          {path}
        </span>
        {isPython && (
          <kbd className="hidden shrink-0 sm:inline">Ctrl/⌘ + Enter</kbd>
        )}
        <DropdownMenu modal={false}>
          <DropdownMenuTrigger asChild>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label={actionsLabel}
              title={actionsLabel}
            >
              <KebabHorizontalIcon />
            </Button>
          </DropdownMenuTrigger>
          <DropdownMenuContent
            align="end"
            className="w-60 max-w-[calc(100vw-1rem)]"
          >
            <DropdownMenuLabel>Edit and navigate</DropdownMenuLabel>
            {editActions
              .filter(
                ({ command }) =>
                  isPython ||
                  (command !== toggleFold && command !== toggleComment),
              )
              .map(({ label, icon: Icon, command }) => (
                <DropdownMenuItem
                  key={label}
                  onSelect={() => commandAction(command)}
                >
                  <Icon aria-hidden /> {label}
                </DropdownMenuItem>
              ))}
            {isPython && (
              <>
                <DropdownMenuSeparator />
                <DropdownMenuLabel>
                  {client || languageFailed
                    ? "Code intelligence"
                    : "Starting code intelligence…"}
                </DropdownMenuLabel>
                {languageFailed && (
                  <DropdownMenuItem onSelect={retryLanguage}>
                    <RefreshCwIcon aria-hidden /> Retry code intelligence
                  </DropdownMenuItem>
                )}
                <DropdownMenuItem
                  disabled={!client}
                  onSelect={() => commandAction(startCompletion)}
                >
                  <SparklesIcon aria-hidden /> Code completion
                </DropdownMenuItem>
                {intelligenceActions.map(({ label, icon: Icon, command }) => (
                  <DropdownMenuItem
                    key={label}
                    disabled={!client}
                    onSelect={() => void languageAction(command)}
                  >
                    <Icon aria-hidden /> {label}
                  </DropdownMenuItem>
                ))}
                <DropdownMenuItem
                  disabled={!client}
                  onSelect={() => commandAction(openLintPanel)}
                >
                  <CircleAlertIcon aria-hidden /> Show problems
                </DropdownMenuItem>
              </>
            )}
          </DropdownMenuContent>
        </DropdownMenu>
      </div>
      <div
        className="min-h-0 flex-1 focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring"
        ref={container}
      />
    </div>
  );
}
