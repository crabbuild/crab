import { noCapabilities } from "../../services/repo-capabilities";
import type { EditorTab } from "../components/EditorPane";
import type { OpenRepo } from "../state";
import { publishToast } from "./toasts";

export type Pane = { title: string } & (
  | { kind: "file"; tab: EditorTab; repo: OpenRepo }
  | { kind: "diff"; path: string; repo: OpenRepo }
  | { kind: "terminal"; id: string; ssh: boolean; snapshot: string }
  | { kind: "worktree"; repo: OpenRepo }
  | { kind: "activity" }
);

export function detach(view: Pane) {
  if ("repo" in view) view = { ...view, repo: { ...view.repo, capabilities: noCapabilities() } };
  void window.crab.detach(view).catch(error => publishToast({
    kind: "error", title: "Cannot open window", body: String(error),
  }));
}

export function dragOut(open: () => void) {
  return {
    draggable: true,
    onDragStart(event: React.DragEvent) {
      event.dataTransfer.setData("application/x-crab-tab", "tab");
      event.dataTransfer.effectAllowed = "move";
    },
    onDragEnd(event: React.DragEvent) {
      const { clientX: x, clientY: y } = event;
      if (x < 0 || y < 0 || x >= innerWidth || y >= innerHeight) open();
    },
  };
}
