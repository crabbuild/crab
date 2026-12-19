import { ResizableHandle } from "@/components/ui/resizable";
import { Layers } from "lucide-react";
import { useCallback, useState } from "react";
import { Panel, PanelGroup } from "react-resizable-panels";
import { SafePatchDiff } from "../components/SafePatchDiff";
import { StashesPanel } from "../components/StashesPanel";
import { getWatchPath } from "../hooks/useFileWatcher";
import { rpc } from "../ipc";
import { OpenRepo } from "../state";

export function StashBrowser({ repo }: { repo: OpenRepo }) {
  const [selectedStashRef, setSelectedStashRef] = useState<string | null>(null);
  const [selectedFilePath, setSelectedFilePath] = useState<string | null>(null);
  const [stashPatch, setStashPatch] = useState<string | null>(null);
  const [patchLoading, setPatchLoading] = useState(false);

  const handleSelectStash = useCallback(
    (stashRef: string) => {
      setSelectedStashRef(stashRef);
      setSelectedFilePath(null);
      setPatchLoading(true);
      setStashPatch(null);
      rpc
        .gitStashShowPatch(repo.repo_id, stashRef)
        .then((r) => setStashPatch(r.patch))
        .catch(() => setStashPatch(null))
        .finally(() => setPatchLoading(false));
    },
    [repo.repo_id],
  );

  const handleSelectStashFile = useCallback(
    (stashRef: string, filePath: string) => {
      setSelectedStashRef(stashRef);
      setSelectedFilePath(filePath);
      setPatchLoading(true);
      setStashPatch(null);
      // Get the full stash patch and filter to the specific file
      rpc
        .gitStashShowPatch(repo.repo_id, stashRef)
        .then((r) => {
          // Filter patch to only show the selected file
          const filtered = filterPatchToFile(r.patch, filePath);
          setStashPatch(filtered);
        })
        .catch(() => setStashPatch(null))
        .finally(() => setPatchLoading(false));
    },
    [repo.repo_id],
  );

  return (
    <PanelGroup direction="horizontal" className="h-full">
      {/* Left: stash list */}
      <Panel defaultSize={35} minSize={20} maxSize={60}>
        <StashesPanel
          repoId={repo.repo_id}
          repoPath={getWatchPath(repo)}
          onSelectStash={handleSelectStash}
          onSelectStashFile={handleSelectStashFile}
          selectedStashRef={selectedStashRef}
          selectedFilePath={selectedFilePath}
        />
      </Panel>

      <ResizableHandle aria-label="Resize stash preview" />

      {/* Right: diff preview */}
      <Panel defaultSize={65} minSize={30}>
        <div className="h-full overflow-auto bg-background">
          {!selectedStashRef && (
            <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
              <div className="text-center">
                <Layers size={20} className="mx-auto mb-2 text-muted-foreground/50" />
                <p>Select a stash to preview its changes</p>
              </div>
            </div>
          )}
          {selectedStashRef && patchLoading && (
            <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
              <span className="flex items-center gap-2">
                <span className="h-3 w-3 animate-spin rounded-full border-2 border-primary border-t-transparent" />
                Loading diff…
              </span>
            </div>
          )}
          {selectedStashRef && !patchLoading && stashPatch && (
            <div className="p-0">
              <SafePatchDiff
                patch={stashPatch}
                className="gx-patch-diff"
              />
            </div>
          )}
          {selectedStashRef && !patchLoading && !stashPatch && (
            <div className="flex h-full items-center justify-center text-xs text-muted-foreground">
              No diff available for this stash
            </div>
          )}
        </div>
      </Panel>
    </PanelGroup>
  );
}

// ── Helpers ──────────────────────────────────────────────────────────

/**
 * Filter a unified patch to only include hunks for a specific file.
 * Looks for `diff --git a/<path> b/<path>` headers and extracts
 * everything until the next `diff --git` header.
 */
function filterPatchToFile(patch: string, filePath: string): string {
  const lines = patch.split("\n");
  const result: string[] = [];
  let capturing = false;

  for (const line of lines) {
    if (line.startsWith("diff --git ")) {
      // Check if this diff section is for our file
      const match = line.match(/diff --git a\/(.+?) b\/(.+)/);
      if (match) {
        const [, aPath, bPath] = match;
        capturing = aPath === filePath || bPath === filePath;
      } else {
        capturing = false;
      }
    }
    if (capturing) {
      result.push(line);
    }
  }

  return result.join("\n");
}
