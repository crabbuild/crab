import { afterEach, expect, it, vi } from "vitest";
import { createPreviewCache } from "./preview-cache";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function fixture() {
  const cache = createPreviewCache();
  const fetch = vi.fn(async () => Response.json({ number: 1 }));
  vi.stubGlobal("fetch", fetch);
  const read = (
    number = 1,
    account = "alice",
    session = "first",
    repo = "repo",
  ) =>
    cache.load(
      "/api/repos/team/project/issues/" + number,
      new AbortController().signal,
      repo,
      account,
      { key: session, current: () => true },
      () => true,
    );
  return { cache, fetch, read };
}

it("shares in-flight and recent reads only within a repository and session", async () => {
  const { fetch, read } = fixture();
  await Promise.all([read(), read()]);
  await read();
  expect(fetch).toHaveBeenCalledTimes(1);
  await read(1, "bob");
  await read(1, "alice", "second");
  await read(1, "alice", "first", "different");
  expect(fetch).toHaveBeenCalledTimes(4);
});

it("evicts the oldest preview and expires the remaining reads", async () => {
  const now = vi.spyOn(performance, "now").mockReturnValue(100);
  const { fetch, read } = fixture();
  for (const n of [1, 2, 3, 4, 1, 4]) await read(n);
  expect(fetch).toHaveBeenCalledTimes(5);
  now.mockReturnValue(10_100);
  await read(4);
  expect(fetch).toHaveBeenCalledTimes(6);
});

it("does not retain in-flight reads across edits or cache issue transfers", async () => {
  const { cache, fetch, read } = fixture();
  const pending = read();
  cache.clear();
  await pending;
  fetch.mockResolvedValueOnce(
    Response.json({ transfer: { state: "pending" } }),
  );
  await read();
  await read();
  expect(fetch).toHaveBeenCalledTimes(3);
});
