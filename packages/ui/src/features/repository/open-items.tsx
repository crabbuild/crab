import {
  DatabaseIcon,
  FileIcon,
  GitPullRequestIcon,
  IssueOpenedIcon,
  TableIcon,
} from "@primer/octicons-react";
import {
  Activity,
  createContext,
  createRef,
  useContext,
  useEffect,
  useEffectEvent,
  useCallback,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import { OverlayContainer } from "@/components/ui/overlay-container";
import { displayHex, navigate } from "@/lib/api";
import { repositoryRoute, type RepositoryRoute } from "@/lib/repository-route";
import { datasetPath } from "./datasets/model";

function itemFor(
  route: RepositoryRoute,
  url: URL,
  selection?: { config: string; split: string },
) {
  const { view, rev, kind, path, issue, pull } = route;
  const params = url.searchParams;
  const href = url.pathname + url.search + url.hash;
  function item(
    identity: (string | null | undefined)[],
    Icon: typeof FileIcon,
    label: string,
    title = label,
  ) {
    return {
      id: JSON.stringify(identity),
      view,
      Icon,
      label,
      title,
      url,
      href,
      selection,
    };
  }
  const datasetFile = view === "datasets" && datasetPath(params.get("file"));
  const blob =
    ["code", "blame", "edit"].includes(view) && kind === "Blob" && path;
  const file = datasetFile || blob;
  if (file) {
    const name = displayHex(file);
    return item(
      [datasetFile ? view : "file", rev, file],
      datasetFile ? DatabaseIcon : FileIcon,
      name.slice(name.lastIndexOf("/") + 1),
      `${name} · ${rev ?? "HEAD"}`,
    );
  }
  if (issue && /^[1-9]\d*$/.test(issue))
    return item([view, issue], IssueOpenedIcon, `Issue #${issue}`);
  if (pull && /^[1-9]\d*$/.test(pull))
    return item([view, pull], GitPullRequestIcon, `Pull #${pull}`);
  if (view === "datasets") {
    const config = selection?.config ?? params.get("config");
    const split = selection?.split ?? params.get("split");
    if (params.get("mode") !== "files") {
      const label = [config, split].filter(Boolean).join(" / ") || "Datasets";
      return item(
        [view, rev, config, split],
        DatabaseIcon,
        label,
        `${label} · ${rev ?? "HEAD"}`,
      );
    }
  }
  const namespace = params.get("namespace");
  const table = params.get("table");
  if (view === "tables" && namespace && table)
    return item(
      [view, rev, namespace, table],
      TableIcon,
      table,
      `${namespace}.${table} · ${rev ?? "HEAD"}`,
    );
}

type FilePosition = { top: number; left: number; source: boolean };
// Each file owns one snapshot across pinning and reordering. Capturing it
// before the pane detaches must not schedule a render or fetch another file.
export const OpenFilePosition = createContext<
  RefObject<FilePosition | null> | undefined
>(undefined);

export type Item = NonNullable<ReturnType<typeof itemFor>> & {
  key: number;
  position?: RefObject<FilePosition | null>;
  pinned?: boolean;
  edited?: boolean;
  description?: string;
  dormant?: boolean;
};

// Keep navigation state only. Arbitrary query strings can carry pasted SQL,
// credentials or form content. Search titles come from the next authorized read.
const tabParams = new Set([
  "repository_id",
  "kind",
  "thread",
  "reply",
  "threads",
  "check",
  "mode",
  "file",
  "config",
  "split",
  "panel",
  "column",
  "row",
  "sort",
  "desc",
  "columns",
  "namespace",
  "table",
  "snapshot",
  "other",
]);

function savedTab({ url, href, pinned, selection, position }: Item) {
  const scroll = position?.current ?? undefined;
  const keys = [...url.searchParams.keys()];
  if (keys.every((key) => tabParams.has(key)))
    return { href, pinned, selection, scroll };
  const address = new URL(url);
  for (const key of keys)
    if (!tabParams.has(key)) address.searchParams.delete(key);
  return {
    href: address.pathname + address.search + address.hash,
    pinned,
    selection,
    scroll,
  };
}

function restoreTabs(key: string, repo: RepositoryRoute) {
  const items: Item[] = [];
  try {
    const saved: unknown = JSON.parse(sessionStorage.getItem(key) ?? "[]");
    if (!Array.isArray(saved)) return items;
    const seen = new Set<string>();
    for (const entry of saved) {
      if (typeof entry?.href !== "string" || !entry.href.startsWith("/"))
        continue;
      if (!URL.canParse(entry.href, location.origin)) continue;
      const url = new URL(entry.href, location.origin);
      const route = repositoryRoute(url);
      if (
        url.origin !== location.origin ||
        url.pathname.startsWith("//") ||
        route?.owner !== repo.owner ||
        route.name !== repo.name
      )
        continue;
      const split = entry.selection;
      const selection =
        route.view === "datasets" &&
        typeof split?.config === "string" &&
        typeof split?.split === "string"
          ? { config: split.config, split: split.split }
          : undefined;
      const item = itemFor(route, url, selection);
      if (!item || seen.has(item.id)) continue;
      seen.add(item.id);
      items.push({
        ...item,
        key: items.length + 1,
        pinned: entry.pinned === true,
        position: filePosition(item.view, entry.scroll),
        dormant: true,
      });
    }
  } catch {
    // Browser storage may be blocked or contain malformed JSON.
  }
  return items.sort((a, b) => Number(b.pinned) - Number(a.pinned));
}

function rememberFile(container: ParentNode, position: Item["position"]) {
  if (!position) return;
  const body = container.querySelector(".file-body");
  if (!body) return;
  const source = body.querySelector(".file-source-code");
  const code =
    source
      ?.querySelector("diffs-container")
      ?.shadowRoot?.querySelector<HTMLElement>("[data-code]") ??
    body.querySelector<HTMLElement>(".blame-source");
  position.current = {
    top: window.scrollY,
    left: code?.scrollLeft ?? 0,
    source: !!source,
  };
}

function filePosition(view: Item["view"], scroll?: FilePosition) {
  if (view !== "code" && view !== "blame") return;
  const position = createRef<FilePosition>();
  if (
    scroll &&
    Number.isFinite(scroll.top) &&
    scroll.top >= 0 &&
    Number.isFinite(scroll.left) &&
    scroll.left >= 0
  ) {
    position.current = {
      top: scroll.top,
      left: scroll.left,
      source: scroll.source === true,
    };
  }
  return position;
}

export const ItemTitle = createContext<((title?: string) => void) | null>(null);

// Reuse the visible discussion's authorized read. Searching the tab strip
// must never fetch individual issue or pull request titles.
export function useItemTitle(title?: string) {
  const report = useContext(ItemTitle);
  useEffect(() => report?.(title), [report, title]);
}

export function useOpenItems(route: RepositoryRoute, url: URL, scope: string) {
  const storageKey = "crab.tabs:" + scope;
  const [items, setItems] = useState(() => restoreTabs(storageKey, route));
  const href = url.pathname + url.search + url.hash;
  const existing = items.find((item) => item.href === href);
  const current = existing ?? itemFor(route, url);
  const save = useEffectEvent((event?: PageTransitionEvent) => {
    // Refresh leaves the active pane mounted, so its detach callback won't run.
    if (event) rememberFile(document, existing?.position);
    try {
      if (items.length)
        sessionStorage.setItem(storageKey, JSON.stringify(items.map(savedTab)));
      else sessionStorage.removeItem(storageKey);
    } catch {
      // Keep the in-memory strip usable when browser storage is full or disabled.
    }
  });
  useLayoutEffect(() => {
    save();
  }, [items, storageKey]);
  useEffect(() => {
    window.addEventListener("pagehide", save);
    return () => {
      window.removeEventListener("pagehide", save);
      save();
    };
  }, []);
  // Reconcile before rendering the pane to avoid mounting a second editor.
  if (current && (!existing || existing.dormant)) {
    const previous = items.find((item) => item.id === current.id);
    const key =
      previous?.key ?? Math.max(0, ...items.map((item) => item.key)) + 1;
    // A new deep link takes precedence over a dormant tab's saved position.
    const position =
      (previous?.dormant ? existing : previous)?.position ??
      filePosition(current.view);
    const next = { ...previous, ...current, key, position, dormant: false };
    setItems(
      previous
        ? items.map((item) => (item === previous ? next : item))
        : [...items, next],
    );
  }
  // The manifest chooses a default split for partial addresses. Give that
  // pane the explicit split's identity without remounting it or rewriting history.
  const resolveSplit = useCallback(
    (url: URL, config: string, split: string) => {
      const route = repositoryRoute(url);
      const resolved = route && itemFor(route, url, { config, split });
      if (!resolved) return;
      setItems((items) => {
        const pending = items.find((item) => item.url === url);
        if (!pending || pending.id === resolved.id) return items;
        const other = items.find((item) => item.id === resolved.id);
        // Keep the existing editor but use the pinned slot if the two URLs merge.
        const slot =
          pending.pinned && !other?.pinned ? pending : (other ?? pending);
        const next = {
          ...(other ?? pending),
          ...resolved,
          pinned: slot.pinned,
        };
        return items.flatMap((item) => {
          if (item === slot) return [next];
          return item === other || item === pending ? [] : [item];
        });
      });
    },
    [],
  );
  const selected = current?.id;
  const reportTitle = useCallback(
    (description?: string) => {
      setItems((items) => {
        const item = items.find((item) => item.id === selected);
        if (!item || item.description === description) return items;
        return items.map((other) =>
          other === item ? { ...item, description } : other,
        );
      });
    },
    [selected],
  );

  const markEdited = useCallback((key: number) => {
    setItems((items) =>
      items.map((item) =>
        item.key === key ? { ...item, edited: true } : item,
      ),
    );
  }, []);

  function move(item: Item, action: "pin" | "left" | "right" | number) {
    const index = items.indexOf(item);
    const next = items.slice();
    next.splice(index, 1);
    if (action === "pin") {
      // Both groups meet at this boundary. A pin change never remounts the pane.
      const boundary = next.filter((other) => other.pinned).length;
      next.splice(boundary, 0, { ...item, pinned: !item.pinned });
    } else {
      const target =
        typeof action === "number"
          ? action
          : index + (action === "left" ? -1 : 1);
      if (
        target === index ||
        !items[target] ||
        !!items[target].pinned !== !!item.pinned
      )
        return;
      next.splice(target, 0, item);
    }
    setItems(next);
  }

  function close(removed: Item[], root: string) {
    const keys = new Set(removed.map((item) => item.key));
    const remaining = items.filter((item) => !keys.has(item.key));
    const active = items.findIndex((item) => item.id === selected);
    // Resolve the next URL once for the entire batch. Navigating through
    // intermediate victims would revive their effects and add history entries.
    if (active >= 0 && keys.has(items[active].key)) {
      const right = items.slice(active + 1).find((item) => !keys.has(item.key));
      navigate((right ?? remaining.at(-1))?.href ?? root);
    }
    setItems(remaining);
  }
  return {
    items,
    selected,
    close,
    move,
    resolveSplit,
    reportTitle,
    markEdited,
  };
}

// Activity disconnects effects (polling, shortcuts, workers) while preserving
// local state. Detach its DOM too so IDs, labels and document queries stay
// unique even when several copies of the same editor are open.
export function ItemPane({
  item,
  markEdited,
  active,
  children,
}: {
  item: Item;
  markEdited: (key: number) => void;
  active: boolean;
  children: ReactNode;
}) {
  const [container] = useState(() => document.createElement("div"));
  const { key: itemKey, position } = item;
  const scroll = useRef(0);
  // Detached panes can hold unsent comments and CodeMirror documents.
  // Only warn after editing a multiline field, never for a search or filter.
  useEffect(() => {
    function edited(event: Event) {
      const target = event.target;
      if (
        !(
          target instanceof HTMLTextAreaElement ||
          (target instanceof HTMLElement && target.isContentEditable)
        )
      )
        return;
      container.removeEventListener("input", edited);
      markEdited(itemKey);
    }
    container.addEventListener("input", edited);
    return () => container.removeEventListener("input", edited);
  }, [container, itemKey, markEdited]);
  const attach = useCallback(
    (host: HTMLDivElement) => {
      container.style.display = "contents";
      host.append(container);
      return () => {
        // Removing the pane can shrink the document and clamp scrollY to zero
        // before the parent's layout effect cleanup runs.
        scroll.current = window.scrollY;
        rememberFile(container, position);
        container.remove();
      };
    },
    [container, position],
  );
  useLayoutEffect(() => {
    if (!active) return;
    window.scrollTo({ top: scroll.current, behavior: "instant" });
  }, [active]);
  return (
    <>
      {active && <div ref={attach} className="contents" />}
      <Activity mode={active ? "visible" : "hidden"}>
        <OverlayContainer value={container}>
          <OpenFilePosition value={position}>
            {createPortal(children, container)}
          </OpenFilePosition>
        </OverlayContainer>
      </Activity>
    </>
  );
}
