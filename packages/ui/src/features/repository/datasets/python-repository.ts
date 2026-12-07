import {
  RequestFailure,
  request,
  type Entry,
  type Page,
  type Timing,
} from "@/lib/api";
import type { ProjectEdit } from "../files/journal";
import { pathHex } from "./model";
import {
  isProjectPath,
  projectFolder,
  type ProjectFile,
} from "./python-project";

export type TrackedPythonFile = ProjectFile & { oid: string };

const maxProjectFiles = 1000;
const maxProjectBytes = 16 * 1024 * 1024;
const maxFileBytes = 900 * 1024;
const directoryPath = /^(?:[A-Za-z_]\w*\/)*[A-Za-z_]\w*$/;

export async function loadTrackedPython(
  url: string,
  ...context: Tail<Parameters<typeof request<Page<Entry>>>>
): Promise<{ data: TrackedPythonFile[]; timing: Timing }> {
  const start = performance.now();
  const [signal, repository] = context;
  const tree = new URL(url, window.location.origin);
  const revision = tree.searchParams.get("rev");
  const remaining = [projectFolder];
  const found: Entry[] = [];
  let directories = 0;
  let bytes = 0;
  while (remaining.length) {
    const directory = remaining.pop()!;
    directories++;
    tree.searchParams.set("path_hex", pathHex(directory));
    let cursor: string | null = null;
    do {
      if (cursor) tree.searchParams.set("cursor", cursor);
      else tree.searchParams.delete("cursor");

      let page: Page<Entry>;
      try {
        ({ data: page } = await request<Page<Entry>>(
          tree.pathname + tree.search,
          ...context,
        ));
      } catch (error) {
        if (
          directory === projectFolder &&
          !cursor &&
          error instanceof RequestFailure &&
          error.status === 404
        )
          return {
            data: [],
            timing: { url, roundtrip: performance.now() - start, server: null },
          };
        throw error;
      }
      if (page.commit !== revision)
        throw new Error("The Python project changed revisions.");
      for (const entry of page.items) {
        if (
          !entry.path.startsWith(directory + "/") ||
          entry.path_hex !== pathHex(entry.path)
        )
          continue;
        const relative = entry.path.slice(projectFolder.length + 1);
        if (entry.kind === "Tree" && directoryPath.test(relative)) {
          remaining.push(entry.path);
        } else if (isProjectPath(relative)) {
          if (
            entry.kind !== "Blob" ||
            !/^100(644|755)$/.test(entry.mode) ||
            (entry.classification && entry.classification !== "OrdinaryGit")
          )
            throw new Error(
              `Python project file ${relative} must be a regular Git file.`,
            );
          bytes += entry.size ?? maxFileBytes;
          found.push(entry);
        }
        if (
          found.length + directories + remaining.length > maxProjectFiles ||
          bytes > maxProjectBytes
        )
          throw new Error(
            "The Python project exceeds the browser's 1,000 entry or 16 MiB limit.",
          );
      }
      cursor = page.next;
    } while (cursor);
  }

  const blob = new URL(tree);
  blob.pathname = blob.pathname.replace(/\/tree$/, "/blob");
  blob.search = "";
  if (revision) blob.searchParams.set("rev", revision);
  const files: TrackedPythonFile[] = [];
  for (let offset = 0; offset < found.length; offset += 8) {
    const batch = await Promise.all(
      found.slice(offset, offset + 8).map(async (entry) => {
        const path = entry.path.slice(projectFolder.length + 1);
        if (entry.size != null && entry.size > maxFileBytes)
          throw new Error(`Python project file ${path} exceeds 900 KiB.`);
        const address = new URL(blob);
        address.searchParams.set("path_hex", entry.path_hex);
        const response = await fetch(address.pathname + address.search, {
          signal,
          redirect: "error",
          headers: repository
            ? { "X-Crab-Repository-Id": repository }
            : undefined,
        });
        if (
          !response.ok ||
          response.headers.get("x-crab-blob-oid") !== entry.oid
        )
          throw new Error(`Could not verify the saved Python file ${path}.`);
        const contents = await response.arrayBuffer();
        if (contents.byteLength > maxFileBytes)
          throw new Error(`Python project file ${path} exceeds 900 KiB.`);
        return {
          path,
          source: new TextDecoder("utf-8", {
            fatal: true,
            ignoreBOM: true,
          }).decode(contents),
          oid: entry.oid,
        };
      }),
    );
    files.push(...batch);
  }
  files.sort((left, right) => left.path.localeCompare(right.path));
  return {
    data: files,
    timing: { url, roundtrip: performance.now() - start, server: null },
  };
}

type Tail<T extends unknown[]> = T extends [unknown, ...infer Rest]
  ? Rest
  : never;

export function pythonProjectEdits(
  files: ProjectFile[],
  tracked: TrackedPythonFile[],
): ProjectEdit[] {
  const baseline = new Map(tracked.map((file) => [file.path, file]));
  const edits: ProjectEdit[] = [];
  for (const file of files) {
    const before = baseline.get(file.path);
    baseline.delete(file.path);
    if (before?.source !== file.source)
      edits.push({
        path_hex: pathHex(`${projectFolder}/${file.path}`),
        content: file.source,
        expected_blob: before?.oid,
      });
  }
  for (const file of baseline.values())
    edits.push({
      path_hex: pathHex(`${projectFolder}/${file.path}`),
      expected_blob: file.oid,
    });
  return edits;
}
