import type { AgentEvent } from "@/lib/contracts";

export class StreamGap extends Error {}

// Crab emits one JSON line and an optional cursor per SSE frame. Only the
// terminating blank line confirms delivery, even when a chunk ends in JSON.
export async function readEvents(
  stream: ReadableStream<Uint8Array>,
  after: number,
  onEvent: (event: AgentEvent) => void,
  onPreview?: (text: string) => void,
) {
  const reader = stream.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  const frame = new Uint8Array(32 * 1024);
  let length = 0;
  let start = 0;
  let received = false;
  let data: string | undefined;
  let id: string | undefined;
  let preview = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      for (const byte of value) {
        if (length === frame.length)
          throw new Error("Event exceeds the page limit.");
        frame[length++] = byte;
        if (byte !== 10) continue;
        const line = decoder
          .decode(frame.subarray(start, length - 1))
          .replace(/\r$/, "");
        start = length;
        if (line) received = true;
        if (line.startsWith(":")) continue;
        if (line.startsWith("id:") && id === undefined) {
          id = line.slice(3).trim();
          continue;
        }
        if (line.startsWith("data:") && data === undefined) {
          data = line.slice(5);
          continue;
        }
        if (line || (id !== undefined && data === undefined))
          throw new StreamGap("Unexpected event frame.");
        if (data !== undefined) {
          const event:
            | AgentEvent
            | { type: "preview"; after: number; text: string } =
            JSON.parse(data);
          if (event.type === "preview") {
            if (
              !onPreview ||
              id !== undefined ||
              "seq" in event ||
              event.after !== after ||
              typeof event.text !== "string" ||
              !event.text.startsWith(preview) ||
              event.text.length <= preview.length
            )
              throw new StreamGap("Unexpected response preview.");
            preview = event.text;
            onPreview(preview);
          } else {
            if (
              event.seq !== after + 1 ||
              (id !== undefined && id !== String(event.seq))
            )
              throw new StreamGap("Conversation changed. Reconnect to reload.");
            after = event.seq;
            preview = "";
            onEvent(event);
          }
        }
        length = start = 0;
        id = data = undefined;
      }
    }
    if (length) throw new StreamGap("Incomplete event.");
    // Axum sends comments while a command is quiet. An empty response
    // must spend a retry or a failing proxy can force endless reconnects.
    if (!received)
      throw new StreamGap("Stream closed without data. Reconnect to continue.");
    return after;
  } finally {
    await reader.cancel().catch(() => {});
  }
}
