// Only commands that survived runner redaction reach this parser. Treat
// their fields as untrusted repository paths and plain text, never URLs.
export function sourceError(command: string) {
  const match = /^::error ([^:]+)::(.+)$/i.exec(command);
  if (!match) return;
  const fields = new Map<string, string>();
  for (const pair of match[1].split(",")) {
    const split = pair.indexOf("=");
    const name = pair.slice(0, split).trim();
    if (split < 1 || fields.has(name)) return;
    fields.set(
      name,
      pair
        .slice(split + 1)
        .replace(/%3A/gi, ":")
        .replace(/%2C/gi, ",")
        .replaceAll("%25", "%"),
    );
  }
  const file = fields.get("file")?.replace(/^\.\//, "");
  const line = fields.get("line");
  const col = fields.get("col");
  const position = /^[1-9]\d{0,8}$/;
  if (
    !file ||
    /[\\:\x00-\x1f\x7f]/.test(file) ||
    file.split("/").some((p) => !p || p === "." || p === "..") ||
    !line ||
    !position.test(line) ||
    (col !== undefined && !position.test(col))
  )
    return;
  const message = match[2]
    .replace(/%0A/gi, "\n")
    .replace(/%0D/gi, "\r")
    .replaceAll("%25", "%");
  return { file, line, col, message, title: fields.get("title") };
}
