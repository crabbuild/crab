import { origin, type Snapshot } from "./agent-composer";

export const templates = {
  Review: "Review these changes for bugs and regressions. Cite files and lines. Do not edit.",
  Explain: "Explain how this works and trace the relevant code paths. Do not edit.",
  Fix: "Reproduce the issue, fix its cause and run focused regression tests.",
  Refactor: "Simplify the implementation while preserving behavior. Verify with tests.",
  "Generate tests": "Add focused tests for the behavior and edge cases. Run them and report the results.",
  "Address feedback": "Address the attached feedback and verify the changes. Do not post replies or resolve threads.",
};

export function applyTemplate(task: string, template: string) {
  const previous = Object.values(templates).find(text => task === text || task.startsWith(text + " "));
  const rest = previous ? task.slice(previous.length).trimStart() : task;
  return rest ? template + " " + rest : template;
}

export function sensitive(item: Snapshot) {
  if (/(?:^|[/\\])(?:\.env(?:\..*)?|\.npmrc|\.netrc|credentials(?:\.json)?|id_(?:rsa|ed25519)|[^/]+\.(?:pem|key|p12))$/i.test(item.path ?? item.label)) return true;
  return /-----BEGIN [A-Z ]*PRIVATE KEY-----|\b(?:AKIA[A-Z\d]{16}|gh[pousr]_[A-Za-z0-9]{20,}|sk-[\w-]{20,})|(?:password|passwd|secret|api[_-]?key|access[_-]?token|authorization)["']?\s*[:=]\s*["']?[^\s"']{4}/i.test(item.text);
}

// Display paths locally, but share only a short, distinct source label.
export function sources(items: Snapshot[], active: string, label: string) {
  const names = new Map([[active, label]]);
  for (const item of items) {
    const root = item[origin]?.root;
    if (!root || names.has(root)) continue;
    const base = item.repository || "Repository";
    let name = base;
    for (let i = 2; [...names.values()].includes(name); i++) name = base + " (" + i + ")";
    names.set(root, name);
  }
  return items.map(item => {
    const root = item[origin]?.root;
    return root && root !== active ? { ...item, repository: names.get(root) } : item;
  });
}

export function selectedText(text: string, start: number, end: number, columns?: [number, number]) {
  const lines = text.split(/\r?\n/).slice(start - 1, end);
  if (!lines.length || lines.length !== end - start + 1) throw new Error("The selected range moved. Select it again.");
  if (columns) {
    lines[lines.length - 1] = lines.at(-1)!.slice(0, columns[1] - 1);
    lines[0] = lines[0].slice(columns[0] - 1);
  }
  return lines.join(text.includes("\r\n") ? "\r\n" : "\n");
}

// Editors without a language server still have tokenized source. Ignore braces
// inside literals and comments, and stop indentation-based blocks at dedent.
export function declarationEnd(lines: string[], index: number, python: boolean) {
  const indent = lines[index].search(/\S/);
  if (python) {
    let last = index;
    for (let i = index + 1; i < lines.length; i++) {
      if (!lines[i].trim()) continue;
      if (lines[i].search(/\S/) <= indent) break;
      last = i;
    }
    return last;
  }
  let depth = 0;
  for (let i = index; i < lines.length; i++) {
    if (i > index && !depth && lines[i].trim() && lines[i].search(/\S/) <= indent && !/^\s*[){]/.test(lines[i])) break;
    for (const char of lines[i]) {
      if ("{([".includes(char)) depth++;
      else if ("})]".includes(char)) depth--;
    }
    if (depth <= 0 && !/^\s*\{/.test(lines[i + 1] ?? "") && !/(?:=>|=)\s*$/.test(lines[i])) return i;
  }
  return index;
}

export function suggested(paths: string[], item: Snapshot | undefined, callers: string[], edited: string[]) {
  const path = item?.path;
  const stem = path?.split("/").pop()?.split(".")[0];
  const dir = path?.slice(0, path.lastIndexOf("/") + 1);
  const imports = new Set(Array.from((item?.text ?? "").matchAll(/(?:from\s+|import\s+|require\(\s*)["']([^"']+)["']/g),
    match => match[1].split("/").pop()));
  const available = new Set(paths);
  const picks = new Set<string>();
  const add = (p: string) => { if (p !== path && available.has(p)) picks.add(p); };
  if (stem) for (const p of paths) {
    const name = p.split("/").pop()!;
    if (name.startsWith(stem + ".") || name.startsWith(stem + "_test.") || name.startsWith("test_" + stem + ".")) add(p);
    if (picks.size >= 3) break;
  }
  if (imports.size) for (const p of paths) {
    const name = p.split("/").pop()!;
    if (imports.has(name) || imports.has(name.replace(/\.[^.]+$/, ""))) add(p);
    if (picks.size >= 5) break;
  }
  callers.slice(0, 3).forEach(add);
  edited.slice(0, 4).forEach(add);
  if (dir) for (const p of paths) {
    if (picks.size >= 6) break;
    if (p.startsWith(dir)) add(p);
  }
  return [...picks];
}
