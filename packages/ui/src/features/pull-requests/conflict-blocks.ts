// Indices use CodeMirror's UTF-16 offsets and one position per line break.
export function conflictBlocks(text: string) {
  const markers = [];
  let from = 0;
  // Match the server's line boundaries, including mixed LF/CRLF input.
  // A Unicode separator within a line isn't the start of a Git marker.
  for (const line of text.split("\n")) {
    const after = Math.min(text.length, from + line.length + 1);
    const label = line.trim();
    if (label === "=======" || /^(?:<<<<<<<|>>>>>>>|\|{7})(?:\s|$)/.test(label))
      markers.push({ label, from, after });
    from = after;
  }
  const blocks = [];
  for (let i = 0; i < markers.length; i += 3) {
    const start = markers[i];
    const middle = markers[i + 1];
    const end = markers[i + 2];
    // Never guess a replacement span across nested or half-edited markers.
    if (
      start.label !== "<<<<<<< PR head" ||
      middle?.label !== "=======" ||
      end?.label !== ">>>>>>> Base branch"
    ) {
      return { blocks: [], incomplete: true, first: markers[0].from };
    }
    blocks.push({ start, middle, end });
  }
  return { blocks, incomplete: false, first: markers[0]?.from };
}
