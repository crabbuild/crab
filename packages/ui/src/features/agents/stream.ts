import type { AgentEvent } from "@/lib/contracts";

export class StreamGap extends Error {}

// The server sends one JSON data line per durable event. A missing sequence
// requires a fresh snapshot, never a jump past an unseen tool or message.
export async function readEvents(
  stream: ReadableStream<Uint8Array>,
  after: number,
  onEvent: (event: AgentEvent) => void,
) {
  const reader = stream.getReader();
  const decoder = new TextDecoder("utf-8", { fatal: true });
  let pending = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) {
        decoder.decode();
        break;
      }
      const lines = (pending + decoder.decode(value, { stream: true })).split(
        "\n",
      );
      pending = lines.pop() ?? "";
      if (pending.length > 65536)
        throw new Error("Event exceeds the page limit.");
      for (const line of lines) {
        if (!line.startsWith("data:")) continue;
        const event: AgentEvent = JSON.parse(line.slice(5));
        if (event.seq !== after + 1)
          throw new StreamGap("Conversation changed. Reconnect to reload.");
        after = event.seq;
        onEvent(event);
      }
    }
    if (pending) throw new StreamGap("Incomplete event.");
    return after;
  } finally {
    await reader.cancel().catch(() => {});
  }
}
