import { useLayoutEffect, useRef, useState } from "react";
import {
  Compartment,
  EditorState,
  StateField,
  type Range,
} from "@codemirror/state";
import {
  Decoration,
  EditorView,
  keymap,
  lineNumbers,
  WidgetType,
} from "@codemirror/view";
import {
  defaultKeymap,
  history,
  historyKeymap,
  isolateHistory,
  undo,
  undoDepth,
  redo,
  redoDepth,
} from "@codemirror/commands";
import { ArrowDown, ArrowUp, Check, RotateCcw, RotateCw } from "lucide-react";
import { Button, buttonVariants } from "@/components/ui/button";
import { codeEditorTheme } from "@/components/ui/code-editor-theme";
import { conflictBlocks } from "./conflict-blocks";

type Block = ReturnType<typeof conflictBlocks>["blocks"][number];

class Choices extends WidgetType {
  constructor(
    readonly block: Block,
    readonly number: number,
  ) {
    super();
  }

  toDOM(view: EditorView) {
    const bar = document.createElement("div");
    bar.className =
      "flex flex-wrap items-center gap-1 border-y bg-muted px-2 py-1 font-sans";
    bar.role = "group";
    bar.ariaLabel = `Conflict ${this.number}`;
    const { start, middle, end } = this.block;
    for (const choice of ["head", "base", "both"]) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = buttonVariants({
        variant: "ghost",
        size: "xs",
        className:
          choice === "head"
            ? "text-success"
            : choice === "base"
              ? "text-info"
              : "",
      });
      button.textContent = "Keep " + choice;
      button.onclick = () => {
        const { state } = view;
        if (state.readOnly) return;
        const head = state.doc.slice(start.after, middle.from);
        const base = state.doc.slice(middle.after, end.from);
        const insert =
          choice === "both"
            ? head.append(base)
            : choice === "head"
              ? head
              : base;
        view.dispatch({
          changes: { from: start.from, to: end.after, insert },
          selection: { anchor: start.from },
          annotations: isolateHistory.of("full"),
        });
        view.focus();
      };
      bar.append(button);
    }
    const number = document.createElement("span");
    number.className = "ml-auto pr-1 text-xs text-muted-foreground";
    number.textContent = `#${this.number}`;
    bar.append(number);
    return bar;
  }
}

const headLine = Decoration.line({
  class: "bg-success/10 border-l-2 border-success",
});
const baseLine = Decoration.line({
  class: "bg-info/10 border-l-2 border-info",
});
const marker = Decoration.line({ class: "bg-muted text-muted-foreground" });
function analyze(state: EditorState) {
  const result = conflictBlocks(state.doc.toString());
  const decorations: Range<Decoration>[] = [];
  function lines(from: number, to: number, style: Decoration) {
    while (from < to) {
      decorations.push(style.range(from));
      from = state.doc.lineAt(from).to + 1;
    }
  }
  for (const [index, block] of result.blocks.entries()) {
    const { start, middle, end } = block;
    decorations.push(
      Decoration.widget({
        widget: new Choices(block, index + 1),
        block: true,
        side: -1,
      }).range(start.from),
      marker.range(start.from),
    );
    lines(start.after, middle.from, headLine);
    decorations.push(marker.range(middle.from));
    lines(middle.after, end.from, baseLine);
    decorations.push(marker.range(end.from));
  }
  return { ...result, decorations: Decoration.set(decorations, true) };
}
const regions = StateField.define({
  create: analyze,
  update: (value, transaction) =>
    transaction.docChanged ? analyze(transaction.state) : value,
  provide: (field) =>
    EditorView.decorations.from(field, (value) => value.decorations),
});
const access = new Compartment();
function permissions(frozen: boolean) {
  return [EditorState.readOnly.of(frozen), EditorView.editable.of(!frozen)];
}

export default function ConflictEditor({
  path,
  fileId,
  text,
  frozen,
  resolved,
  histories,
  onEdit,
  onResolve,
}: {
  path: string;
  fileId: string;
  text: string;
  frozen: boolean;
  resolved: boolean;
  histories: Map<string, EditorState>;
  onEdit: (text: string) => void;
  onResolve: () => void;
}) {
  const container = useRef<HTMLDivElement>(null);
  const editor = useRef<EditorView>(null);
  const edit = useRef(onEdit);
  edit.current = onEdit;
  const [state, setState] = useState(() => {
    const retained = histories.get(fileId);
    if (retained) return retained;
    // Keep mixed line endings verbatim. For uniform CRLF files, newly
    // typed lines must also serialize with CRLF.
    const separator =
      text.includes("\r\n") && !/(?<!\r)\n/.test(text) ? "\r\n" : "\n";
    return EditorState.create({
      doc: text,
      extensions: [
        EditorState.lineSeparator.of(separator),
        lineNumbers(),
        history(),
        regions,
        codeEditorTheme,
        keymap.of([...defaultKeymap, ...historyKeymap]),
        access.of(permissions(frozen)),
        EditorView.contentAttributes.of({
          "aria-label": path,
          "aria-multiline": "true",
          spellcheck: "false",
          autocapitalize: "off",
          autocorrect: "off",
        }),
      ],
    });
  });
  useLayoutEffect(() => {
    if (!container.current) return;
    const view = new EditorView({
      state,
      parent: container.current,
      dispatchTransactions(transactions, view) {
        view.update(transactions);
        setState(view.state);
        if (transactions.some((t) => t.docChanged))
          edit.current(view.state.sliceDoc());
      },
    });
    editor.current = view;
    const first = state.field(regions).first;
    if (first !== undefined && !histories.has(fileId))
      view.dispatch({
        selection: { anchor: first },
        effects: EditorView.scrollIntoView(first, { y: "center" }),
      });
    return () => {
      histories.set(fileId, view.state);
      view.destroy();
      editor.current = null;
    };
  }, [histories, fileId]);

  useLayoutEffect(() => {
    editor.current?.dispatch({
      effects: access.reconfigure(permissions(frozen)),
    });
  }, [frozen]);

  const { blocks, incomplete, first } = state.field(regions);
  const anchor = state.selection.main.head;
  const nextIndex = blocks.findIndex(({ end }) => end.after > anchor);
  const index = nextIndex < 0 ? blocks.length - 1 : nextIndex;
  function jump(direction: number) {
    const next = (index + direction + blocks.length) % blocks.length;
    const position = blocks[next].start.from;
    editor.current?.dispatch({
      selection: { anchor: position },
      effects: EditorView.scrollIntoView(position, { y: "center" }),
    });
  }
  const invalid =
    text.includes("\0") || new TextEncoder().encode(text).length > 128 * 1024;
  return (
    <>
      <div className="flex shrink-0 flex-wrap items-center gap-1 border-b bg-muted px-3 py-2 text-xs">
        <span role="status" className="mr-auto">
          {invalid
            ? "Use UTF-8 text up to 128 KiB without NUL characters."
            : incomplete
              ? "Remove remaining conflict markers or undo your edits."
              : first === undefined
                ? resolved
                  ? "Resolved"
                  : "Ready to mark as resolved"
                : `Conflict ${index + 1} of ${blocks.length}`}
        </span>
        {blocks.length > 0 && (
          <>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Previous conflict"
              title="Previous conflict"
              onClick={() => jump(-1)}
            >
              <ArrowUp />
            </Button>
            <Button
              size="icon-sm"
              variant="ghost"
              aria-label="Next conflict"
              title="Next conflict"
              onClick={() => jump(1)}
            >
              <ArrowDown />
            </Button>
          </>
        )}
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label="Undo"
          title="Undo"
          disabled={frozen || !undoDepth(state)}
          onClick={() => editor.current && undo(editor.current)}
        >
          <RotateCcw />
        </Button>
        <Button
          size="icon-sm"
          variant="ghost"
          aria-label="Redo"
          title="Redo"
          disabled={frozen || !redoDepth(state)}
          onClick={() => editor.current && redo(editor.current)}
        >
          <RotateCw />
        </Button>
        <Button
          variant="outline"
          size="sm"
          disabled={frozen || resolved || invalid || first !== undefined}
          onClick={onResolve}
        >
          <Check /> Mark as resolved
        </Button>
      </div>
      <div
        ref={container}
        className="min-h-0 flex-1 overflow-hidden bg-background focus-within:ring-2 focus-within:ring-inset focus-within:ring-ring/50 [&_.cm-editor]:h-full [&_.cm-scroller]:overflow-auto"
      />
    </>
  );
}
