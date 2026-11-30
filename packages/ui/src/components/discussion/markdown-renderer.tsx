import { useContext } from "react";
import { code } from "./code-highlighter";
import {
  Streamdown,
  defaultRehypePlugins,
  type StreamdownProps,
} from "streamdown";
import type { Element, Root, RootContent } from "hast";
import { cn } from "@/lib/utils";
import { codeThemeChoices, type CodeThemes } from "@/lib/code-theme";
import { DiscussionCodeTheme } from "./repository-context";

function element(
  tagName: string,
  children: Element["children"],
  properties: Element["properties"] = {},
): Element {
  return { type: "element", tagName, properties, children };
}

function safeMarkdownHtml() {
  return (root: Root) => {
    function visit(parent: Root | Element) {
      const nodes: RootContent[] = [];
      const details: { summary: Element; children: typeof nodes }[] = [];
      for (const node of parent.children) {
        const current = details.at(-1)?.children ?? nodes;
        if (node.type === "raw") {
          // Recognize only the Markdown details form. Raw attributes and HTML
          // inside the heading never become DOM nodes.
          const title =
            /^<details>[ \t]*\r?\n[ \t]*<summary>([^<>\r\n]+)<\/summary>$/.exec(
              node.value.trim(),
            )?.[1];
          if (title) {
            details.push({
              summary: element("summary", [{ type: "text", value: title }]),
              children: [],
            });
            continue;
          }
          if (node.value.trim() === "</details>" && details.length) {
            const section = details.pop()!;
            const output = details.at(-1)?.children ?? nodes;
            output.push(
              element("details", [
                section.summary,
                ...(section.children as Element["children"]),
              ]),
            );
            continue;
          }
          continue;
        }
        if (node.type === "element") visit(node);
        current.push(node);
      }
      // An unfinished draft keeps its body visible in Preview.
      for (const section of details) nodes.push(...section.children);
      parent.children = nodes as Element["children"];
    }
    visit(root);
  };
}

function markdownAlerts() {
  return (root: Root) => {
    function visit(parent: Root | Element) {
      for (const node of parent.children) {
        if (node.type === "element") visit(node);
        if (node.type === "element" && node.tagName === "blockquote") {
          const paragraph = node.children.find(
            (child) => child.type !== "text" || child.value.trim(),
          );
          const marker =
            paragraph?.type === "element" && paragraph.tagName === "p"
              ? paragraph.children[0]
              : null;
          if (marker?.type === "text") {
            const alert =
              /^\[!(NOTE|TIP|IMPORTANT|WARNING|CAUTION)\](?:\r?\n|$)/.exec(
                marker.value,
              );
            if (alert) {
              const kind = alert[1].toLowerCase();
              marker.value = marker.value.slice(alert[0].length);
              node.tagName = "aside";
              node.properties = {
                className: ["markdown-alert"],
                dataKind: kind,
              };
              node.children.unshift(
                element(
                  "p",
                  [
                    {
                      type: "text",
                      value: kind[0].toUpperCase() + kind.slice(1),
                    },
                  ],
                  { className: ["markdown-alert-title"] },
                ),
              );
            }
          }
        }
      }
    }
    visit(root);
  };
}

const plugins = { code };
const semanticEmphasis: StreamdownProps["components"] = {
  strong: ({ children }) => <strong>{children}</strong>,
  em: ({ children }) => <em>{children}</em>,
  del: ({ children }) => <del>{children}</del>,
};
// Keep relative repository paths intact while limiting Markdown URL schemes.
function markdownUrl(value: string) {
  const protocol = /^[^/?#]*?:/.exec(value)?.[0];
  return !protocol || /^(https?|ircs?|mailto|xmpp):$/i.test(protocol)
    ? value
    : "";
}
// Highlighting replaces code nodes asynchronously; keep its scroll areas reachable by keyboard.
function keyboardCodeScroll(root: HTMLDivElement | null) {
  if (!root) return;
  const update = () =>
    root
      .querySelectorAll<HTMLElement>('[data-streamdown="code-block-body"]')
      .forEach((node) => {
        node.tabIndex = 0;
        node.setAttribute("aria-label", "Scrollable code block");
        node.setAttribute("role", "region");
      });
  update();
  const observer = new MutationObserver(update);
  observer.observe(root, { childList: true, subtree: true });
  return () => observer.disconnect();
}
export function MarkdownRenderer({
  children,
  className,
  components,
  rehypePlugins = [],
  appearance,
}: {
  children: string;
  className?: string;
  components?: StreamdownProps["components"];
  rehypePlugins?: StreamdownProps["rehypePlugins"];
  appearance?: { theme: "light" | "dark"; codeThemes: CodeThemes };
}) {
  const context = useContext(DiscussionCodeTheme);
  const selected = appearance ?? context;
  const themes = selected?.codeThemes ?? codeThemeChoices.github.themes;
  return (
    <div
      ref={keyboardCodeScroll}
      className={cn(
        "discussion-markdown",
        selected?.theme === "dark" && "dark",
        className,
      )}
    >
      <Streamdown
        mode="static"
        parseIncompleteMarkdown={false}
        plugins={plugins}
        controls={false}
        lineNumbers={false}
        shikiTheme={[themes.light, themes.dark]}
        // Streamdown requires its raw plugin to avoid escaping HTML before rehype.
        // Drop unsupported raw nodes first; sanitize before trusted enrichment.
        rehypePlugins={[
          safeMarkdownHtml,
          defaultRehypePlugins.raw,
          defaultRehypePlugins.sanitize,
          defaultRehypePlugins.undoubleClobberPrefix,
          markdownAlerts,
          ...rehypePlugins,
        ]}
        components={{ ...semanticEmphasis, ...components }}
        urlTransform={markdownUrl}
      >
        {children}
      </Streamdown>
    </div>
  );
}
