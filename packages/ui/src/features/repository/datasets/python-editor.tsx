import { Button } from "@/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "@/components/ui/dropdown-menu";
import { useEffect, useMemo, useRef } from "react";
import { pythonHighlight } from "./python-syntax";
import { pythonFileUri } from "./python-project";

import { startCompletion } from "@codemirror/autocomplete";
import type { LSPClient } from "@codemirror/lsp-client";
import { lintGutter, lintKeymap, openLintPanel } from "@codemirror/lint";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { python } from "@codemirror/lang-python";
import {
  indentOnInput,
  indentUnit,
  syntaxHighlighting,
} from "@codemirror/language";
import {
  drawSelection,
  EditorView,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import { Compartment } from "@codemirror/state";
import { KebabHorizontalIcon } from "@primer/octicons-react";

const editorTheme = EditorView.theme({
  "&": {
    height: "100%",
    color: "var(--foreground)",
    backgroundColor: "var(--background)",
  },
  ".cm-scroller": {
    fontFamily: "var(--font-mono)",
    fontSize: "var(--text-caption)",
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
  "&.cm-focused": { outline: "none" },
});

export function PythonEditor({
  path,
  source,
  help,
  client,
  languageFailed,
  retryLanguage,
  onChange,
  onRun,
}: {
  path: string;
  source: string;
  help: string;
  client?: LSPClient;
  languageFailed: boolean;
  retryLanguage: () => void;
  onChange: (source: string) => void;
  onRun: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView>(null);
  const sourceRef = useRef(source);
  const changeRef = useRef(onChange);
  const runRef = useRef(onRun);
  const languageExtension = useMemo(() => new Compartment(), []);
  changeRef.current = onChange;
  runRef.current = onRun;
  sourceRef.current = source;

  useEffect(() => {
    if (!container.current) return;
    const runFromEditor = () => {
      runRef.current();
      return true;
    };
    const view = new EditorView({
      parent: container.current,
      doc: sourceRef.current,
      extensions: [
        python(),
        languageExtension.of([]),
        syntaxHighlighting(pythonHighlight),
        lineNumbers(),
        lintGutter(),
        history(),
        drawSelection(),
        indentOnInput(),
        indentUnit.of("    "),
        EditorView.lineWrapping,
        editorTheme,
        keymap.of([
          { key: "Ctrl-Enter", run: runFromEditor },
          { mac: "Cmd-Enter", run: runFromEditor },
          ...defaultKeymap,
          ...historyKeymap,
          ...lintKeymap,
        ]),
        EditorView.contentAttributes.of({
          "aria-label": "Python code",
          "aria-describedby": help,
          "aria-multiline": "true",
          autocapitalize: "off",
          spellcheck: "false",
        }),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) changeRef.current(update.state.doc.toString());
        }),
      ],
    });
    view.scrollDOM.tabIndex = 0;
    view.scrollDOM.setAttribute("role", "region");
    view.scrollDOM.setAttribute("aria-label", "Python editor viewport");
    editor.current = view;
    return () => {
      editor.current = null;
      view.destroy();
    };
  }, [help, languageExtension]);

  useEffect(() => {
    editor.current?.dispatch({
      effects: languageExtension.reconfigure(
        client?.plugin(pythonFileUri(path), "python") ?? [],
      ),
    });
  }, [client, path, languageExtension]);

  useEffect(() => {
    const view = editor.current;
    if (view && view.state.doc.toString() !== source) {
      view.dispatch({
        changes: { from: 0, to: view.state.doc.length, insert: source },
      });
    }
  }, [source]);

  async function languageAction(
    name:
      | "jumpToDefinition"
      | "findReferences"
      | "renameSymbol"
      | "showSignatureHelp",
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
      <div className="flex min-h-8 shrink-0 items-center gap-2 border-b px-3 text-xs text-muted-foreground">
        <span className="mr-auto min-w-0 truncate font-mono" title={path}>
          {path}
        </span>
        <kbd className="hidden shrink-0 sm:inline">Ctrl/⌘ + Enter</kbd>
        {languageFailed ? (
          <Button size="sm" variant="ghost" onClick={retryLanguage}>
            Retry code intelligence
          </Button>
        ) : (
          <DropdownMenu modal={false}>
            <DropdownMenuTrigger asChild>
              <Button
                size="icon-sm"
                variant="ghost"
                aria-label="Python code actions"
                title={
                  client ? "Python code actions" : "Starting code intelligence"
                }
                disabled={!client}
              >
                <KebabHorizontalIcon />
              </Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem
                onSelect={() => {
                  if (editor.current) {
                    editor.current.focus();
                    startCompletion(editor.current);
                  }
                }}
              >
                Code completion
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => void languageAction("jumpToDefinition")}
              >
                Go to definition
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => void languageAction("findReferences")}
              >
                Find references
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => void languageAction("renameSymbol")}
              >
                Rename symbol
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => void languageAction("showSignatureHelp")}
              >
                Signature help
              </DropdownMenuItem>
              <DropdownMenuItem
                onSelect={() => {
                  if (editor.current) openLintPanel(editor.current);
                }}
              >
                Show problems
              </DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        )}
      </div>
      <div
        className="min-h-0 flex-1 focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring"
        ref={container}
      />
    </div>
  );
}
