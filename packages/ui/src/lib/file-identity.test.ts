import { afterEach, expect, it, vi } from "vitest";
import { hashFile, hashFiles } from "./file-identity";

class WorkerFixture {
  static workers: WorkerFixture[] = [];
  onmessage: ((event: MessageEvent<unknown>) => void) | null = null;
  onerror: (() => void) | null = null;
  terminate = vi.fn();
  postMessage = vi.fn();
  constructor() {
    WorkerFixture.workers.push(this);
  }
  finish(sha256: string) {
    this.onmessage?.(new MessageEvent("message", { data: { sha256 } }));
  }
}
afterEach(() => {
  WorkerFixture.workers = [];
  vi.unstubAllGlobals();
});
it("keeps queued cancellation from bypassing another file's active worker", async () => {
  vi.stubGlobal("Worker", WorkerFixture);
  const file = new File(["bytes"], "original.bin");
  const first = hashFile(file, new AbortController().signal);
  const queued = new AbortController();
  const second = hashFile(file, queued.signal);
  const third = hashFile(file, new AbortController().signal);
  await vi.waitFor(() => expect(WorkerFixture.workers).toHaveLength(1));
  queued.abort();
  await expect(second).rejects.toMatchObject({ name: "AbortError" });
  expect(WorkerFixture.workers).toHaveLength(1);
  WorkerFixture.workers[0].finish("a".repeat(64));
  await expect(first).resolves.toBe("a".repeat(64));
  await vi.waitFor(() => expect(WorkerFixture.workers).toHaveLength(2));
  expect(WorkerFixture.workers[1].postMessage).toHaveBeenCalledWith(file);
  WorkerFixture.workers[1].finish("b".repeat(64));
  await expect(third).resolves.toBe("b".repeat(64));
  expect(
    WorkerFixture.workers.every(
      (worker) => worker.terminate.mock.calls.length === 1,
    ),
  ).toBe(true);
});
it("terminates cancelled work and rejects malformed digest output", async () => {
  vi.stubGlobal("Worker", WorkerFixture);
  const controller = new AbortController();
  const pending = hashFile(new File(["bytes"], "a.bin"), controller.signal);
  await vi.waitFor(() => expect(WorkerFixture.workers).toHaveLength(1));
  controller.abort();
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(WorkerFixture.workers[0].terminate).toHaveBeenCalledOnce();
  const next = hashFile(
    new File(["bytes"], "b.bin"),
    new AbortController().signal,
  );
  await vi.waitFor(() => expect(WorkerFixture.workers).toHaveLength(2));
  WorkerFixture.workers[1].finish("not-a-digest");
  await expect(next).rejects.toThrow("could not be hashed");
});

it("reuses one worker for a folder and keeps progress separate from ordered hashes", async () => {
  vi.stubGlobal("Worker", WorkerFixture);
  const files = [new File(["a"], "a"), new File(["b"], "b")];
  const progress = vi.fn();
  const work = hashFiles(files, new AbortController().signal, progress);
  await vi.waitFor(() => expect(WorkerFixture.workers).toHaveLength(1));
  const worker = WorkerFixture.workers[0];
  worker.onmessage?.(new MessageEvent("message", { data: { bytes: 1 } }));
  expect(worker.postMessage).toHaveBeenCalledTimes(1);
  worker.finish("a".repeat(64));
  expect(worker.postMessage).toHaveBeenLastCalledWith(files[1]);
  worker.finish("b".repeat(64));
  await expect(work).resolves.toEqual(["a".repeat(64), "b".repeat(64)]);
  expect(progress.mock.calls).toEqual([
    [0, 1],
    [1, 0],
  ]);
  expect(worker.terminate).toHaveBeenCalledOnce();
});
