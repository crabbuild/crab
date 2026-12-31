import { useContext, useEffect, useId, useState } from "react";
import { CodeXml, Network, ZoomIn, ZoomOut } from "lucide-react";
import { CodeBlockCopyButton, type CustomRendererProps } from "streamdown";
import { mermaidThemes } from "@/components/discussion/markdown-renderer";
import { DiscussionCodeTheme } from "@/components/discussion/repository-context";
import { Button } from "@/components/ui/button";

// Mermaid measures labels in the document. Keep directives, custom styles,
// navigation and external resources out of that step, even on parse errors.
function passiveDiagram(source: string) {
  return (
    source.length <= 8192 &&
    source.split("\n").length <= 120 &&
    /^\s*(?:flowchart|graph|sequenceDiagram|stateDiagram(?:-v2)?|erDiagram|classDiagram|pie|gantt|journey|mindmap)\b/i.test(
      source,
    ) &&
    !/%%\s*\{|@\{|<[/!?a-z]|&(?:#|\w+;)|(?:https?|data|javascript):|\/\/|\b(?:click|links?|href|callback|style|classDef|linkStyle|image|icon|url)\b/i.test(
      source,
    )
  );
}

export function Diagram({ code }: CustomRendererProps) {
  const id = useId();
  const theme = useContext(DiscussionCodeTheme)?.theme ?? "light";
  const [source, setSource] = useState(false);
  const [zoom, setZoom] = useState(false);
  const [image, setImage] = useState<string>();
  useEffect(() => {
    let cancelled = false;
    setImage(undefined);
    async function draw() {
      if (!passiveDiagram(code)) return "";
      const { createMermaidPlugin } = await import("@streamdown/mermaid");
      if (cancelled) return "";
      const renderer = createMermaidPlugin().getMermaid({
        startOnLoad: false,
        securityLevel: "strict",
        htmlLabels: false,
        flowchart: { htmlLabels: false },
        suppressErrorRendering: true,
        maxEdges: 100,
        theme: "base",
        themeCSS: ".edgeLabel rect, .labelBkg { opacity: 1 !important; }",
        fontFamily: "Geist Variable, system-ui, sans-serif",
        themeVariables: {
          ...mermaidThemes[theme],
          darkMode: theme === "dark",
          fontSize: "14px",
        },
      });
      const { svg } = await renderer.render(
        "agent" + id.replace(/\W/g, ""),
        code,
      );
      // An image document disables script, interaction and external resources.
      // Never insert provider-derived SVG markup into the repository DOM.
      return "data:image/svg+xml;charset=utf-8," + encodeURIComponent(svg);
    }
    void draw()
      .catch(() => "")
      .then((result) => {
        if (!cancelled) setImage(result);
      });
    return () => {
      cancelled = true;
    };
  }, [code, id, theme]);
  const showSource = source || !image;
  return (
    <figure className="my-4 min-w-0 overflow-hidden rounded-xl border bg-muted">
      <figcaption className="flex min-h-10 items-center gap-2 border-b px-3 text-xs font-medium text-muted-foreground">
        <Network size={15} aria-hidden /> Mermaid
        <div className="ml-auto flex items-center gap-1">
          {image && (
            <>
              {!source && (
                <Button
                  type="button"
                  variant="ghost"
                  size="icon-sm"
                  aria-label={zoom ? "Fit diagram" : "Zoom in"}
                  onClick={() => setZoom(!zoom)}
                >
                  {zoom ? <ZoomOut /> : <ZoomIn />}
                </Button>
              )}
              <Button
                type="button"
                size="sm"
                variant="ghost"
                onClick={() => setSource(!source)}
              >
                {source ? <Network /> : <CodeXml />}
                {source ? "Diagram" : "Source"}
              </Button>
            </>
          )}
          <CodeBlockCopyButton code={code} aria-label="Copy Mermaid source" />
        </div>
      </figcaption>
      {showSource ? (
        <>
          <div className="px-4 pt-3 text-xs text-muted-foreground">
            {image === undefined
              ? "Rendering diagram…"
              : !image
                ? "Diagram unavailable. Showing source."
                : "Mermaid source"}
          </div>
          <pre
            tabIndex={0}
            className="max-h-80 overflow-auto p-4 text-xs leading-5"
          >
            <code>{code}</code>
          </pre>
        </>
      ) : (
        <div
          className="agent-diagram max-h-[60vh] overflow-auto p-4"
          tabIndex={0}
        >
          <img
            alt="Mermaid diagram"
            className="mx-auto block"
            style={zoom ? { width: "200%", maxWidth: "none" } : undefined}
            src={image}
            onError={() => setImage("")}
          />
        </div>
      )}
    </figure>
  );
}
