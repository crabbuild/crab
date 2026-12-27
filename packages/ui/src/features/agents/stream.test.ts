import { describe, expect, it } from "vitest";
import { readEvents } from "./stream";

function stream(text: string) {
  const bytes = new TextEncoder().encode(text);
  return new ReadableStream<Uint8Array>({
    start(controller) {
      for (const byte of bytes) controller.enqueue(Uint8Array.of(byte));
      controller.close();
    },
  });
}

describe("private agent events", () => {
  it("resumes after a confirmed cursor across split Unicode and keep-alives", async () => {
    const values: unknown[] = [];
    const event = { type: "user", text: "你好", request_id: "id", seq: 3 };
    const input =
      ": ping\r\n\r\nid: 3\r\ndata: " + JSON.stringify(event) + "\r\n\r\n";
    expect(await readEvents(stream(input), 2, (e) => values.push(e))).toBe(3);
    expect(values).toEqual([event]);
  });
  it.each(['data: {"type":"completed","seq":8}\n\n', 'data: {"seq":2}'])(
    "rejects a gap or incomplete cursor",
    async (input) => {
      await expect(readEvents(stream(input), 1, () => {})).rejects.toThrow();
    },
  );
});
