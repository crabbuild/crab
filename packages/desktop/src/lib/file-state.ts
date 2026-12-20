type Entry = { path: string; code: string };
type FileState = "empty" | "partial" | "full";

// Porcelain v1 XY describes the index and worktree in one snapshot. For
// unmerged paths XY describes the two parents instead of staging progress.
const conflicts = new Set(["DD", "AU", "UD", "UA", "DU", "AA", "UU"]);

export function stagingSnapshot(entries: readonly Entry[]) {
  const status = new Map<string, string>();
  const states: Record<string, FileState> = Object.create(null);
  let hasConflicts = false;
  for (const { path, code } of entries) {
    const conflict = conflicts.has(code);
    hasConflicts ||= conflict;
    const staged = !conflict && /^[MADRTC]/.test(code);
    const state = staged ? (code[1]?.trim() ? "partial" : "full") : "empty";
    // A staged deletion followed by a new file at the same path yields
    // two records. Keep both sides reviewable with a single row per zone.
    if (status.has(path) && states[path] !== state) {
      states[path] = "partial";
      status.set(path, "??");
    } else {
      states[path] = state;
      status.set(path, code);
    }
  }
  const paths = Array.from(status.keys());
  const stagedPaths = paths.filter(path => states[path] !== "empty");
  return {
    entries: paths.map(path => ({ path, code: status.get(path)! })),
    states,
    status,
    hasConflicts,
    stagedPaths,
    // Tracking and notebook stripping read from disk and replace the index.
    // Neither can safely process a deletion or a partly staged file.
    wholeFiles: stagedPaths.filter(path => states[path] === "full" && status.get(path)?.[0] !== "D"),
    partialNotebook: stagedPaths.some(path => states[path] === "partial" && path.endsWith(".ipynb")),
  };
}
