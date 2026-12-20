import type { ParsedHunk } from "./parse-patch";

export type PointerPatchKind = "crab" | "lfs";

// Match the version lines supported by crab-git. This only selects safer
// whole-file controls. The native reader validates actual pointer contents.
export function pointerVersion(line: string): PointerPatchKind | null {
  switch (line) {
    case "version https://crab.build/spec/v1":
    case "version https://crab.dev/spec/v1":
      return "crab";
    case "version https://git-lfs.github.com/spec/v1":
    case "version http://git-media.io/v/2":
    case "version https://hawser.github.com/spec/v1":
      return "lfs";
    default:
      return null;
  }
}

// Only the first line of either version identifies a pointer. A URL in
// documentation or a diff filename must not take away hunk controls.
export function pointerChange(hunk?: ParsedHunk): PointerPatchKind | null {
  if (!hunk || (hunk.oldStart !== 1 && hunk.newStart !== 1)) return null;
  let before = hunk.oldStart === 1;
  let after = hunk.newStart === 1;
  let kind: PointerPatchKind | null = null;
  for (const line of hunk.body.split("\n")) {
    if (line.startsWith("\\")) continue;
    const oldLine = before && line[0] !== "+";
    const newLine = after && line[0] !== "-";
    if (oldLine || newLine) {
      const match = pointerVersion(line.slice(1).trimEnd());
      if (match === "crab") return match;
      if (match) kind = match;
    }
    if (oldLine) before = false;
    if (newLine) after = false;
    if (!before && !after) break;
  }
  return kind;
}

export function pointerKindLabel(kind: PointerPatchKind | null): string {
  return kind === "crab" ? "Crab pointer" : kind === "lfs" ? "LFS pointer" : "Pointer";
}
