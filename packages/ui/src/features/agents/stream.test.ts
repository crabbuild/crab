import { describe, expect, it } from "vitest";
import { readEvents, StreamGap } from "./stream";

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
  it("previews cumulative text without advancing the replay cursor", async () => {
    const seen: string[] = [];
    const frames = ["Hello", "Hello 🦀"]
      .map(
        (text) =>
          "data: " +
          JSON.stringify({ type: "preview", after: 2, text }) +
          "\n\n",
      )
      .join("");
    expect(
      await readEvents(
        stream(frames),
        2,
        () => {
          throw new Error("unexpected commit");
        },
        (text) => seen.push(text),
      ),
    ).toBe(2);
    expect(seen).toEqual(["Hello", "Hello 🦀"]);
  });

  it.each([
    'id: 2\ndata: {"type":"preview","after":2,"text":"answer"}\n\n',
    'data: {"type":"preview","after":3,"text":"answer"}\n\n',
    'data: {"type":"preview","seq":3,"after":2,"text":"answer"}\n\n',
    'data: {"type":"preview","after":2,"text":"a"}\n\ndata: {"type":"preview","after":2,"text":"b"}\n\n',
  ])("rejects conflicting previews %j", async (input) => {
    await expect(
      readEvents(
        stream(input),
        2,
        () => {},
        () => {},
      ),
    ).rejects.toBeInstanceOf(StreamGap);
  });

  it("accepts a quiet connection with only Axum keep-alives", async () => {
    expect(await readEvents(stream(":\n\n:\n\n"), 3, () => {})).toBe(3);
  });

  it.each(["", "\n", "\r\n\r\n"])(
    "treats a closed stream without an event or keep-alive as a gap %j",
    async (input) => {
      await expect(
        readEvents(stream(input), 3, () => {}),
      ).rejects.toBeInstanceOf(StreamGap);
    },
  );

  it("resumes after a confirmed cursor across split Unicode and keep-alives", async () => {
    const values: unknown[] = [];
    const event = { type: "user", text: "你好", request_id: "id", seq: 3 };
    const input =
      ": ping\r\n\r\nid: 3\r\ndata: " + JSON.stringify(event) + "\r\n\r\n";
    expect(await readEvents(stream(input), 2, (e) => values.push(e))).toBe(3);
    expect(values).toEqual([event]);
  });
  it.each([
    'data: {"type":"completed","seq":8}\n\n',
    'data: {"seq":2}',
    'data: {"seq":2}\n',
    'id: 3\ndata: {"seq":2}\n\n',
    'data: {"seq":2}\ndata: {"seq":3}\n\n',
  ])(
    "never advances on a gap, conflicting ID or partial frame %j",
    async (input) => {
      const seen: number[] = [];
      await expect(
        readEvents(stream(input), 1, (e) => seen.push(e.seq)),
      ).rejects.toThrow();
      expect(seen).toEqual([]);
    },
  );

  it("bounds complete frames in UTF-8 bytes even in a single chunk", async () => {
    const event = { seq: 1, type: "user", text: "🦀".repeat(8192) };
    const bytes = new TextEncoder().encode(
      "data: " + JSON.stringify(event) + "\n\n",
    );
    let cancelled = false;
    const input = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(bytes);
      },
      cancel() {
        cancelled = true;
      },
    });
    await expect(readEvents(input, 0, () => {})).rejects.toThrow("page limit");
    expect(cancelled).toBe(true);
  });
});
