export const maxInlineBytes = 900 * 1024;
export const maxInlineTotal = 4 * 1024 * 1024;
export const maxFiles = 1_000;

export type SelectedFile = { name: string; file: File };

export function selectUploads(
  current: SelectedFile[],
  added: SelectedFile[],
  directoryHex: string,
) {
  const files = new Map(current.map((row) => [row.name, row]));
  const encoder = new TextEncoder();
  for (const row of added) {
    const { name, file } = row;
    const parts = name.split("/");
    if (
      !name ||
      name.includes("\0") ||
      name.includes("\\") ||
      parts.some(
        (part) =>
          !part ||
          part === "." ||
          part === ".." ||
          part.toLowerCase() === ".git" ||
          encoder.encode(part).length > 255,
      ) ||
      (directoryHex ? directoryHex.length / 2 + 1 : 0) +
        encoder.encode(name).length >
        1024
    )
      throw new Error(`Invalid repository path: ${name}`);
    if (!Number.isSafeInteger(file.size))
      throw new Error(
        `Cannot read the exact size of ${name}. Use Git LFS from the command line.`,
      );
    if (
      file.name.toLowerCase() === ".gitattributes" &&
      file.size > maxInlineBytes
    )
      throw new Error(".gitattributes must fit in a 900 KiB Git file.");
    files.set(name, row);
    if (files.size > maxFiles)
      throw new Error("Select no more than 1,000 files.");
  }
  for (const name of files.keys()) {
    let slash = name.indexOf("/");
    while (slash >= 0) {
      const prefix = name.slice(0, slash);
      if (files.has(prefix))
        throw new Error(`${prefix} cannot be both a file and a folder.`);
      slash = name.indexOf("/", slash + 1);
    }
  }
  const selected = [...files.values()];
  const attributes = selected.filter(
    ({ file }) => file.name.toLowerCase() === ".gitattributes",
  );
  if (attributes.reduce((sum, { file }) => sum + file.size, 0) > maxInlineTotal)
    throw new Error("Selected .gitattributes files exceed 4 MiB in total.");
  return selected;
}

// Move the largest files first to keep as many small files as possible in Git.
export function lfsPaths(files: SelectedFile[], reservedBytes = 0) {
  const paths = new Set<string>();
  let total = reservedBytes;
  for (const { name, file } of files) {
    if (file.size > maxInlineBytes) paths.add(name);
    else total += file.size;
  }
  if (total <= maxInlineTotal) return paths;
  for (const { file, name } of [...files].sort(
    (a, b) => b.file.size - a.file.size,
  )) {
    if (total <= maxInlineTotal) break;
    if (paths.has(name) || file.name.toLowerCase() === ".gitattributes")
      continue;
    paths.add(name);
    total -= file.size;
  }
  return paths;
}

export function selectedFiles(files: FileList) {
  const selected: SelectedFile[] = [];
  for (const file of files) {
    const name = file.webkitRelativePath || file.name;
    if (name.split("/").some((part) => part.toLowerCase() === ".git")) continue;
    selected.push({ name, file });
    if (selected.length > maxFiles) break;
  }
  return selected;
}

export async function droppedFiles(transfer: DataTransfer) {
  // Read handles synchronously. The drag data store closes after the drop event.
  const items = Array.from(transfer.items).filter(
    (item) => item.kind === "file",
  );
  const entries = items.map((item) => item.webkitGetAsEntry?.());
  if (!entries.some(Boolean)) return selectedFiles(transfer.files);
  const files: SelectedFile[] = [];
  async function visit(entry: FileSystemEntry, prefix: string) {
    if (entry.name.toLowerCase() === ".git") return;
    const name = prefix + entry.name;
    if (entry.isFile) {
      if (files.length >= maxFiles)
        throw new Error("Select no more than 1,000 files.");
      const file = await new Promise<File>((resolve, reject) =>
        (entry as FileSystemFileEntry).file(resolve, reject),
      );
      files.push({ name, file });
      return;
    }
    if (!entry.isDirectory) throw new Error(`Cannot read ${name}.`);
    const reader = (entry as FileSystemDirectoryEntry).createReader();
    // Directory readers return batches. Only an empty batch means EOF.
    for (;;) {
      const batch = await new Promise<FileSystemEntry[]>((resolve, reject) =>
        reader.readEntries(resolve, reject),
      );
      if (!batch.length) return;
      for (const child of batch) await visit(child, name + "/");
    }
  }
  for (const entry of entries) {
    if (!entry)
      throw new Error(
        "Cannot read the whole selection. Choose files or a folder instead.",
      );
    await visit(entry, "");
  }
  return files;
}
