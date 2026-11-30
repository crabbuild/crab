import { getFiletypeFromFileName, getSharedHighlighter } from "@pierre/diffs";
import {
  LiveTokenizer,
  isSupportedLanguage,
  type LiveTextEdit,
} from "@pierre/highlights";
import { type Range } from "@codemirror/state";
import {
  Decoration,
  ViewPlugin,
  type DecorationSet,
  type EditorView,
  type ViewUpdate,
} from "@codemirror/view";

export async function sourceHighlighting(filename: string, themeName: string) {
  const lang = getFiletypeFromFileName(filename);
  const highlighter = await getSharedHighlighter({
    themes: [themeName],
    langs: [lang],
    preferredHighlighter: "highlights",
  });
  const resolvedTheme = highlighter.getTheme(themeName).zed;
  if (!resolvedTheme)
    throw new Error("The selected code theme does not support Highlights");
  const theme = resolvedTheme;

  return ViewPlugin.fromClass(
    class {
      tokenizer: LiveTokenizer;
      decorations: DecorationSet;

      constructor(view: EditorView) {
        this.tokenizer = new LiveTokenizer({
          code: view.state.doc.toString(),
          lang: isSupportedLanguage(lang) ? lang : "text",
          theme,
          tokenizeMaxLineLength: 1000,
        });
        this.decorations = this.render(view);
      }

      update(update: ViewUpdate) {
        if (update.docChanged) {
          const edits: LiveTextEdit[] = [];
          // Both APIs use pre-edit UTF-16 coordinates; preserve that document
          // identity for multi-cursor edits, undo and line joins.
          update.changes.iterChanges((from, to, _newFrom, _newTo, text) => {
            const start = update.startState.doc.lineAt(from);
            const end = update.startState.doc.lineAt(to);
            edits.push({
              range: {
                start: { line: start.number - 1, character: from - start.from },
                end: { line: end.number - 1, character: to - end.from },
              },
              newText: text.toString(),
            });
          });
          this.tokenizer.applyEdits(edits);
        }
        if (update.docChanged || update.viewportChanged)
          this.decorations = this.render(update.view);
      }

      render(view: EditorView) {
        const ranges: Range<Decoration>[] = [];
        const seen = new Set<number>();
        for (const visible of view.visibleRanges) {
          const end = view.state.doc.lineAt(visible.to).number;
          for (
            let number = view.state.doc.lineAt(visible.from).number;
            number <= end;
            number++
          ) {
            if (seen.has(number)) continue;
            seen.add(number);
            const line = view.state.doc.line(number);
            for (const token of this.tokenizer.getLineTokens(number - 1)
              .tokens) {
              if (!token.content.length) continue;
              const flags = token.fontStyle ?? 0;
              const style = [
                `color:${token.color ?? "inherit"}`,
                flags & 1 ? "font-style:italic" : "",
                flags & 2 ? "font-weight:bold" : "",
                flags & 12
                  ? `text-decoration:${[flags & 4 ? "underline" : "", flags & 8 ? "line-through" : ""].filter(Boolean).join(" ")}`
                  : "",
              ]
                .filter(Boolean)
                .join(";");
              ranges.push(
                Decoration.mark({ attributes: { style } }).range(
                  line.from + token.offset,
                  line.from + token.offset + token.content.length,
                ),
              );
            }
          }
        }
        return Decoration.set(ranges, true);
      }

      destroy() {
        this.tokenizer.dispose();
      }
    },
    { decorations: (plugin) => plugin.decorations },
  );
}
