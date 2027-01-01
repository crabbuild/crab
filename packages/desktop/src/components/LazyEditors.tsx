import { lazy, Suspense, type ComponentProps } from "react";

// Keep Monaco, its workers and Shiki out of the workspace startup path.
// The boundary belongs inside the pane so tabs and navigation stay usable.
const Code = lazy(() => import("./CodeEditor").then(m => ({ default: m.CodeEditor })));
const Merge = lazy(() => import("./MergeEditor").then(m => ({ default: m.MergeEditor })));
const loading = <div role="status" className="p-3 text-xs text-muted-foreground">Loading editor…</div>;

export function CodeEditor(props: ComponentProps<typeof Code>) {
  return <Suspense fallback={loading}><Code {...props} /></Suspense>;
}

export function MergeEditor(props: ComponentProps<typeof Merge>) {
  return <Suspense fallback={loading}><Merge {...props} /></Suspense>;
}

// Both diff renderers need their themes before first paint. Load them together
// on first use so empty workspaces and terminal windows skip the highlighter.
async function loadDiffs() {
  const [renderers] = await Promise.all([
    import("@pierre/diffs/react"),
    import("@pierre/diffs").then(({ preloadHighlighter }) =>
      preloadHighlighter({ themes: ["pierre-dark", "pierre-light"], langs: [] }),
    ),
  ]);
  return renderers;
}

const Patch = lazy(() => loadDiffs().then(m => ({ default: m.PatchDiff })));
const Files = lazy(() => loadDiffs().then(m => ({ default: m.MultiFileDiff })));
const loadingDiff = <div role="status" className="p-3 text-xs text-muted-foreground">Loading diff…</div>;

export function PatchDiff(props: ComponentProps<typeof Patch>) {
  return <Suspense fallback={loadingDiff}><Patch {...props} /></Suspense>;
}

export function MultiFileDiff(props: ComponentProps<typeof Files>) {
  return <Suspense fallback={loadingDiff}><Files {...props} /></Suspense>;
}
