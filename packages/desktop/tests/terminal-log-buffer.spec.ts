import { afterEach, expect, it, vi } from "vitest";
import { bufferTerminalLogs } from "../services/terminal-log-buffer";

afterEach(() => { vi.useRealTimers(); });

it("coalesces bursts per session without postponing the first write indefinitely", () => {
  vi.useFakeTimers();
  const append = vi.fn();
  const logs = bufferTerminalLogs(append);
  logs.write("shell", "first");
  logs.write("other", "second");
  vi.advanceTimersByTime(20);
  logs.write("shell", " 🦀");
  expect(append).not.toHaveBeenCalled();
  vi.advanceTimersByTime(20);
  expect(append.mock.calls).toEqual([["shell", "first 🦀"], ["other", "second"]]);
});

it("flushes a large burst and the final tail in order without reviving cleared logs", () => {
  vi.useFakeTimers();
  const append = vi.fn();
  const logs = bufferTerminalLogs(append);
  const large = "a".repeat(65536);
  logs.write("shell", large);
  expect(append).toHaveBeenCalledWith("shell", large);
  logs.write("shell", "tail");
  logs.write("other", "cleared");
  logs.discard("other");
  logs.flush();
  expect(append.mock.calls).toEqual([["shell", large], ["shell", "tail"]]);
  expect(vi.getTimerCount()).toBe(0);
});
