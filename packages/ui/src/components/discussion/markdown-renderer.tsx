import { useContext, useEffect, useMemo, useState } from "react";
import type { MermaidConfig } from "@streamdown/mermaid";
import { code } from "./code-highlighter";
import {
  Streamdown,
  defaultRehypePlugins,
  type DiagramPlugin,
  type MermaidOptions,
  type PluginConfig,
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

function taskText(node: RootContent): string {
  if (node.type === "text") return node.value;
  // A nested checklist has its own labels, separate from the parent task.
  if (node.type !== "element" || node.tagName === "ul" || node.tagName === "ol")
    return "";
  if (node.tagName === "img") return String(node.properties.alt ?? "");
  return node.children.map(taskText).join("");
}

export function markdownSemantics() {
  return (root: Root) => {
    function visit(parent: Root | Element) {
      for (const node of parent.children) {
        if (node.type === "element") visit(node);
        if (
          node.type === "element" &&
          node.tagName === "input" &&
          node.properties.type === "checkbox" &&
          parent.type === "element"
        ) {
          node.properties.ariaLabel = taskText(parent).trim() || "Task";
        }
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

const mermaidFence = /(^|\n)\s*(?:```|~~~)\s*mermaid\b/i;

// GitHub's Markdown affordances: code blocks copy, while tables and images keep
// GitHub's plain presentation instead of Streamdown's export toolbars. Diagrams
// keep their fullscreen, download, and pan-zoom controls.
const controls = {
  code: { copy: true },
  table: false,
  mermaid: { copy: true, download: true, fullscreen: true, panZoom: true },
  image: false,
} satisfies StreamdownProps["controls"];

// Mermaid's own palette parsing needs literal colors; these mirror GitHub's
// light and dark surfaces and keep the diagram background on the page canvas.
export const mermaidThemes = {
  light: {
    background: "transparent",
    mainBkg: "#f6f8fa",
    primaryColor: "#f6f8fa",
    primaryBorderColor: "#d1d9e0",
    primaryTextColor: "#1f2328",
    secondaryColor: "#eff2f5",
    tertiaryColor: "#ffffff",
    lineColor: "#59636e",
    textColor: "#1f2328",
    nodeBorder: "#d1d9e0",
    clusterBkg: "#f6f8fa",
    clusterBorder: "#d1d9e0",
    edgeLabelBackground: "#ffffff",
    titleColor: "#1f2328",
    actorBkg: "#f6f8fa",
    actorBorder: "#d1d9e0",
    actorTextColor: "#1f2328",
    signalColor: "#59636e",
    signalTextColor: "#1f2328",
    noteBkgColor: "#fff8c5",
    noteTextColor: "#1f2328",
    noteBorderColor: "#d4a72c",
  },
  dark: {
    background: "transparent",
    mainBkg: "#151b23",
    primaryColor: "#151b23",
    primaryBorderColor: "#3d444d",
    primaryTextColor: "#e6edf3",
    secondaryColor: "#212830",
    tertiaryColor: "#0d1117",
    lineColor: "#9198a1",
    textColor: "#e6edf3",
    nodeBorder: "#3d444d",
    clusterBkg: "#151b23",
    clusterBorder: "#3d444d",
    edgeLabelBackground: "#0d1117",
    titleColor: "#e6edf3",
    actorBkg: "#151b23",
    actorBorder: "#3d444d",
    actorTextColor: "#e6edf3",
    signalColor: "#9198a1",
    signalTextColor: "#e6edf3",
    noteBkgColor: "#3b2300",
    noteTextColor: "#e6edf3",
    noteBorderColor: "#9e6a03",
  },
} satisfies Record<"light" | "dark", MermaidConfig["themeVariables"]>;
export const semanticEmphasis: StreamdownProps["components"] = {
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
export function keyboardCodeScroll(root: HTMLDivElement | null) {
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
  const [diagram, setDiagram] = useState<DiagramPlugin>();
  const wantsDiagram = mermaidFence.test(children);
  // Mermaid is a large dependency. Load the plugin only when a mermaid fence
  // exists so ordinary comments and READMEs never pay for the diagram bundle.
  useEffect(() => {
    if (!wantsDiagram || diagram) return;
    let cancelled = false;
    void import("@streamdown/mermaid")
      .then(({ mermaid }) => {
        if (!cancelled) setDiagram(mermaid);
      })
      .catch(() => {
        // A failed diagram bundle leaves the fence readable as code.
      });
    return () => {
      cancelled = true;
    };
  }, [diagram, wantsDiagram]);
  const plugins = useMemo<PluginConfig>(
    () => (diagram ? { code, mermaid: diagram } : { code }),
    [diagram],
  );
  const mermaid = useMemo<MermaidOptions>(
    () => ({
      config: {
        theme: "base",
        fontFamily:
          '"Geist Variable", "Geist", ui-sans-serif, system-ui, sans-serif',
        themeVariables: {
          fontSize: "14px",
          ...(selected?.theme === "dark"
            ? mermaidThemes.dark
            : mermaidThemes.light),
        },
      },
    }),
    [selected?.theme],
  );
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
        controls={controls}
        lineNumbers={false}
        codeBlockMaxHeight={0}
        tableMaxHeight={0}
        mermaid={mermaid}
        shikiTheme={[themes.light, themes.dark]}
        // Streamdown requires its raw plugin to avoid escaping HTML before rehype.
        // Drop unsupported raw nodes first; sanitize before trusted enrichment.
        rehypePlugins={[
          safeMarkdownHtml,
          defaultRehypePlugins.raw,
          defaultRehypePlugins.sanitize,
          defaultRehypePlugins.undoubleClobberPrefix,
          markdownSemantics,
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
