import { createContext } from "react";
import type { RepositoryRoute } from "@/lib/repository-route";

const regions = {
  grid: ".data-grid-scroll",
  diff: ".change-diff-pane",
  schema: "[data-tab-scroll=schema]",
  stats: "[data-tab-scroll=stats]",
};
const names = Object.keys(regions) as (keyof typeof regions)[];
type Offset = { top: number; left: number };
type Position = Offset & {
  source: boolean;
  regions?: Partial<Record<keyof typeof regions, Offset>>;
};

// The ref follows the tab through pinning and reordering. Sampling on detach
// or pagehide avoids renders and storage writes during scrolling.
type TabScroll = { current: Position | null; pending: boolean; file: boolean };
export const TabPosition = createContext<TabScroll | undefined>(undefined);

function valid(offset?: Offset): offset is Offset {
  return (
    !!offset &&
    Number.isFinite(offset.top) &&
    offset.top >= 0 &&
    Number.isFinite(offset.left) &&
    offset.left >= 0
  );
}

export function tabPosition(view: RepositoryRoute["view"], saved?: Position) {
  if (view === "edit") return;
  const position: TabScroll = {
    current: null,
    pending: false,
    file: view === "code" || view === "blame",
  };
  if (valid(saved)) {
    const snapshot: Position = {
      top: saved.top,
      left: saved.left,
      source: saved.source === true,
    };
    for (const name of names) {
      const offset = saved.regions?.[name];
      if (valid(offset))
        (snapshot.regions ??= {})[name] = {
          top: offset.top,
          left: offset.left,
        };
    }
    position.current = snapshot;
  }
  return position;
}

export function rememberPosition(container: ParentNode, position?: TabScroll) {
  // A pane can detach while its loading placeholder still clamps scroll to zero.
  if (!position || position.pending) return;
  const body = container.querySelector(".file-body");
  if (position.file && !body) return;
  const source = body?.querySelector(".file-source-code");
  const code =
    source
      ?.querySelector("diffs-container")
      ?.shadowRoot?.querySelector<HTMLElement>("[data-code]") ??
    body?.querySelector<HTMLElement>(".blame-source");
  const snapshot: Position = {
    top: window.scrollY,
    left: code?.scrollLeft ?? 0,
    source: !!source,
  };
  for (const name of names) {
    const node = container.querySelector(regions[name]);
    if (node && (node.scrollTop || node.scrollLeft))
      (snapshot.regions ??= {})[name] = {
        top: node.scrollTop,
        left: node.scrollLeft,
      };
  }
  position.current = snapshot;
}

export function restorePosition(container: HTMLElement, position: TabScroll) {
  const saved = position.current;
  if (!saved) return;
  const nested = names.filter((name) => saved.regions?.[name]);
  const events = new AbortController();
  const observer = new ResizeObserver(() => {
    // The pane may still be a loading notice. Native scroll anchoring can
    // also move the page again when a lazy workbench appears above the schema.
    if (saved.top && window.scrollY !== saved.top)
      window.scrollTo({ top: saved.top, behavior: "instant" });
    position.pending = Math.abs(window.scrollY - saved.top) > 0.5;
    for (const name of nested) {
      const offset = saved.regions?.[name];
      const node = container.querySelector(regions[name]);
      if (!node || !offset) {
        position.pending = true;
        continue;
      }
      // Column profiles can expand a sticky header after rows have loaded.
      // The table grows while the outer scroll region stays the same size.
      if (node.firstElementChild) observer.observe(node.firstElementChild);
      node.scrollTo({ ...offset, behavior: "instant" });
      if (
        Math.abs(node.scrollTop - offset.top) > 0.5 ||
        Math.abs(node.scrollLeft - offset.left) > 0.5
      )
        position.pending = true;
    }
    if (position.file && !position.pending) cleanup();
  });
  function cleanup() {
    observer.disconnect();
    events.abort();
  }
  function stop() {
    position.pending = false;
    cleanup();
  }
  // The first input hands scrolling back to the user, even if a shorter
  // page or a filtered grid could only restore part of the original offset.
  position.pending = true;
  observer.observe(document.body);
  for (const type of ["wheel", "touchstart", "pointerdown", "keydown"])
    window.addEventListener(type, stop, {
      passive: true,
      signal: events.signal,
    });
  return cleanup;
}
