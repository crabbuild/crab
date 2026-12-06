import { pythonLanguage } from "@codemirror/lang-python";
import { HighlightStyle } from "@codemirror/language";
import { highlightTree, tags } from "@lezer/highlight";
import { useMemo, type ReactNode } from "react";

export const pythonHighlight = HighlightStyle.define([
  { tag: tags.keyword, class: "font-medium text-info" },
  { tag: tags.string, class: "text-success" },
  { tag: [tags.number, tags.bool, tags.null], class: "text-done" },
  { tag: tags.comment, class: "italic text-muted-foreground" },
  {
    tag: [tags.definition(tags.function(tags.name)), tags.typeName],
    class: "text-warning",
  },
]);

export function PythonCode({ code }: { code: string }) {
  const tokens = useMemo(() => {
    const output: ReactNode[] = [];
    let end = 0;
    highlightTree(
      pythonLanguage.parser.parse(code),
      pythonHighlight,
      (from, to, classes) => {
        output.push(code.slice(end, from));
        output.push(
          <span className={classes} key={from}>
            {code.slice(from, to)}
          </span>,
        );
        end = to;
      },
    );
    output.push(code.slice(end));
    return output;
  }, [code]);

  return (
    <pre
      aria-label="Python example"
      tabIndex={0}
      className="min-h-0 overflow-auto bg-muted/30 px-3 py-3 font-mono text-xs leading-relaxed whitespace-break-spaces break-all"
    >
      <code>{tokens}</code>
    </pre>
  );
}
