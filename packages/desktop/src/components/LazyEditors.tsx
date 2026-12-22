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
