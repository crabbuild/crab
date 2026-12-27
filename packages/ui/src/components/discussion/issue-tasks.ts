import type { Element, Root } from "hast";

// GFM synthesizes checkbox inputs without source positions. The list item
// retains its marker offset, including for nested tasks and loose paragraphs.
export function issueTasks(source: string) {
  return (root: Root) => {
    let total = 0;
    let done = 0;
    function visit(parent: Root | Element, start?: number) {
      for (const node of parent.children) {
        if (node.type !== "element") continue;
        if (
          node.tagName === "input" &&
          node.properties.type === "checkbox" &&
          start !== undefined
        ) {
          const marker = /^(?:[-+*]|\d{1,9}[.)])[ \t]+\[([ xX])\]/.exec(
            source.slice(start),
          );
          // Never patch a guessed offset when a renderer transformed the source.
          if (
            !marker ||
            (marker[1] !== " ") !== Boolean(node.properties.checked)
          )
            continue;
          node.properties.dataTaskOffset = start + marker[0].length - 2;
          total++;
          if (node.properties.checked) done++;
        }
        visit(
          node,
          node.tagName === "li" ? node.position?.start.offset : start,
        );
      }
    }
    visit(root);
    if (total)
      root.children.unshift({
        type: "element",
        tagName: "div",
        properties: {
          className: ["mb-3", "text-xs", "text-muted-foreground"],
          role: "status",
        },
        children: [
          { type: "text", value: `${done} of ${total} tasks complete` },
        ],
      });
  };
}
