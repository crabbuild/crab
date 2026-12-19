export type Row = {
  section: string;
  name: string;
  detail: string;
};

export type Report = {
  format: string;
  rows: Row[];
  note?: string;
  thumbnail?: Uint8Array<ArrayBuffer>;
};

export function add(
  report: Report,
  section: string,
  name: string,
  detail: string,
) {
  if (report.rows.length >= 5000) {
    report.note = "Showing the first 5,000 entries.";
    return;
  }
  report.rows.push({
    section,
    name: name.slice(0, 512),
    detail: detail.slice(0, 1024),
  });
}

export type Node = { name: string; parent?: string; detail: string };

export function hierarchy(report: Report, nodes: Map<string, Node>) {
  for (const [id, node] of nodes) {
    const path = [node.name];
    const seen = new Set([id]);
    let parent = node.parent;
    while (
      parent &&
      nodes.has(parent) &&
      !seen.has(parent) &&
      path.length < 32
    ) {
      seen.add(parent);
      const ancestor = nodes.get(parent)!;
      path.unshift(ancestor.name);
      parent = ancestor.parent;
    }
    add(report, "Hierarchy", path.join(" / "), node.detail);
    if (report.rows.length >= 5000) break;
  }
}
