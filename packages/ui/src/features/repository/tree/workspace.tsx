import {
  createContext,
  useCallback,
  useContext,
  useLayoutEffect,
  useRef,
  useState,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";

type Dock = { rev: string; target: HTMLDivElement; tree: ReactNode };
const ShowTree = createContext<(dock: Dock) => void>(() => {});

// Pierre destroys its selection subscription when an Activity disconnects
// effects. Keep one live tree per open snapshot above the tab Activities.
// Moving its host preserves loaded folders, expansion and the scrollport.
export function TreeWorkspace({
  revisions,
  children,
}: {
  revisions: Set<string>;
  children: ReactNode;
}) {
  const [docks, setDocks] = useState<Dock[]>([]);
  const show = useCallback((dock: Dock) => {
    // Reordering mounted portals can reconnect their effects and reset
    // the tree when returning to an earlier revision.
    setDocks((current) => {
      const index = current.findIndex((other) => other.rev === dock.rev);
      if (index < 0) return [...current, dock];
      const next = current.slice();
      next[index] = dock;
      return next;
    });
  }, []);
  const retained = docks.filter((dock) => revisions.has(dock.rev));
  if (retained.length !== docks.length) setDocks(retained);
  return (
    <ShowTree value={show}>
      {children}
      {retained.map((dock) => (
        <TreePortal key={dock.rev} {...dock} />
      ))}
    </ShowTree>
  );
}

function TreePortal({ target, tree }: Dock) {
  const [container] = useState(() => document.createElement("div"));
  useLayoutEffect(() => {
    container.style.display = "contents";
    target.append(container);
    return () => container.remove();
  }, [container, target]);
  return createPortal(tree, container);
}

export function TreeSlot({
  rev,
  children,
}: {
  rev: string;
  children: ReactNode;
}) {
  const show = useContext(ShowTree);
  const target = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (target.current) show({ rev, target: target.current, tree: children });
  }, [show, rev, children]);
  return <div ref={target} className="contents" />;
}
