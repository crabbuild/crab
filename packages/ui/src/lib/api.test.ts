import { captureRequest } from "./request-lifetime";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  displayHex,
  endpoint,
  parentHex,
  request,
  requestExactIntegers,
  startGitImport,
} from "./api";

const repo = {
  id: "00000000-0000-4000-8000-000000000099",
  owner: "team",
  name: "repo.name",
  description: "",
  access: "read" as const,
  can_admin: false,
  archive_version: 0,
  archived: false,
  protection_version: 0,
  protected_branches: [],
};
afterEach(() => vi.unstubAllGlobals());

describe("byte-preserving repository navigation", () => {
  it("does not confuse a hex nibble pair with a directory separator", () => {
    expect(parentHex("e2f02f66696c65")).toBe("e2f0");
    expect(parentHex("e2f0")).toBe("");
  });
  it("keeps invalid UTF-8 and literal escape-like names distinct", () => {
    expect(displayHex("ff2f252f612562")).toBe("%FF/%25/a%25b");
    expect(displayHex("254646")).toBe("%25FF");
  });
  it("preserves opaque API cursors", () => {
    expect(
      new URL(
        endpoint(repo, "tree", { cursor: "a+b/c=" }),
        "http://localhost",
      ).searchParams.get("cursor"),
    ).toBe("a+b/c=");
  });
});

it("shows the server error rather than pretending failed data loaded", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            error: { code: "read_limit", message: "Read budget exceeded" },
          }),
          { status: 422 },
        ),
    ),
  );
  await expect(
    request(
      "/api/repos/team/repo.name/file-preview",
      new AbortController().signal,
    ),
  ).rejects.toThrow("Read budget exceeded");
});

it("shows a plain-text server error instead of a JSON parse failure", async () => {
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response("Failed to deserialize query string", {
          status: 400,
          headers: { "Content-Type": "text/plain; charset=utf-8" },
        }),
    ),
  );
  await expect(
    request("/api/repos/team/repo.name/tree", new AbortController().signal),
  ).rejects.toThrow("Failed to deserialize query string");
});

it("notifies the application when a repository request loses its session", async () => {
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  vi.stubGlobal(
    "fetch",
    vi.fn(
      async () =>
        new Response(JSON.stringify({ error: { message: "Sign in" } }), {
          status: 401,
        }),
    ),
  );
  await expect(
    request("/api/repos", new AbortController().signal),
  ).rejects.toThrow("Sign in");
  expect(expired).toHaveBeenCalledOnce();
});

it("coalesces concurrent repository reads without coupling abort signals", async () => {
  let resolveResponse: (response: Response) => void = () => undefined;
  const fetchMock = vi.fn(
    () =>
      new Promise<Response>((resolve) => {
        resolveResponse = resolve;
      }),
  );
  vi.stubGlobal("fetch", fetchMock);
  const firstController = new AbortController();
  const secondController = new AbortController();
  const firstUrl = "/api/repos/team/repo.name/tree?limit=200&path_hex=";
  const secondUrl = "/api/repos/team/repo.name/tree?path_hex=&limit=100";

  const first = request(firstUrl, firstController.signal, undefined, "alice");
  firstController.abort();
  const second = request(
    secondUrl,
    secondController.signal,
    undefined,
    "alice",
  );

  expect(fetchMock).toHaveBeenCalledOnce();
  resolveResponse(new Response(JSON.stringify({ items: [] })));
  await expect(first).rejects.toMatchObject({ name: "AbortError" });
  await expect(second).resolves.toMatchObject({ data: { items: [] } });

  fetchMock.mockImplementation(
    async () => new Response(JSON.stringify({ items: [] })),
  );
  await Promise.all([
    request(
      "/api/repos/team/repo.name/tree?limit=200&cursor=page",
      new AbortController().signal,
    ),
    request(
      "/api/repos/team/repo.name/tree?limit=100&cursor=page",
      new AbortController().signal,
    ),
  ]);
  expect(fetchMock).toHaveBeenCalledTimes(3);
});

it("does not coalesce an account's private read with another account's in-flight response", async () => {
  const responses: ((response: Response) => void)[] = [];
  const fetchMock = vi.fn(
    () => new Promise<Response>((resolve) => responses.push(resolve)),
  );
  vi.stubGlobal("fetch", fetchMock);
  const url = "/api/organizations/private-account-switch";
  const alice = request(url, new AbortController().signal, undefined, "alice");
  const bob = request(url, new AbortController().signal, undefined, "bob");
  expect(fetchMock).toHaveBeenCalledTimes(2);
  responses[0](new Response(JSON.stringify({ actor: "alice", role: "owner" })));
  responses[1](new Response(JSON.stringify({ actor: "bob", role: "member" })));
  await expect(alice).resolves.toMatchObject({
    data: { actor: "alice", role: "owner" },
  });
  await expect(bob).resolves.toMatchObject({
    data: { actor: "bob", role: "member" },
  });
});

it("keeps unbound imperative reads independent across credential changes", async () => {
  const responses: ((response: Response) => void)[] = [];
  const fetchMock = vi.fn(
    () => new Promise<Response>((resolve) => responses.push(resolve)),
  );
  vi.stubGlobal("fetch", fetchMock);
  const first = request("/api/private", new AbortController().signal);
  const second = request("/api/private", new AbortController().signal);
  expect(fetchMock).toHaveBeenCalledTimes(2);
  responses[0](new Response(JSON.stringify({ actor: "alice" })));
  responses[1](new Response(JSON.stringify({ actor: "bob" })));
  await expect(first).resolves.toMatchObject({ data: { actor: "alice" } });
  await expect(second).resolves.toMatchObject({ data: { actor: "bob" } });
});

it("ignores an aborted import's delayed unauthorized reply before session side effects", async () => {
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  let reply = (_response: Response) => {};
  vi.stubGlobal(
    "fetch",
    vi.fn(
      () =>
        new Promise<Response>((resolve) => {
          reply = resolve;
        }),
    ),
  );
  const controller = new AbortController();
  const pending = startGitImport(
    captureRequest(() => true),
    {
      request_id: "request",
      source: "https://git.example/team/project.git",
      name: "project",
      visibility: "private",
    },
    "csrf",
    controller.signal,
  );
  controller.abort();
  reply(
    new Response(JSON.stringify({ error: { message: "Old session" } }), {
      status: 401,
    }),
  );
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  expect(expired).not.toHaveBeenCalled();
});

it("does not return an import result aborted while its body was being read", async () => {
  let finish = (_body: string) => {};
  const response = new Response("");
  const read = vi.spyOn(response, "text").mockImplementation(
    () =>
      new Promise<string>((resolve) => {
        finish = resolve;
      }),
  );
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => response),
  );
  const controller = new AbortController();
  const pending = startGitImport(
    captureRequest(() => true),
    {
      request_id: "request",
      source: "https://git.example/team/project.git",
      name: "project",
      visibility: "private",
    },
    "csrf",
    controller.signal,
  );
  await vi.waitFor(() => expect(read).toHaveBeenCalledOnce());
  controller.abort();
  finish(JSON.stringify({ id: "original" }));
  await expect(pending).rejects.toMatchObject({ name: "AbortError" });
});

it("does not share a previous sign-in's response with a new sign-in of the same account", async () => {
  const replies: ((response: Response) => void)[] = [];
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  vi.stubGlobal(
    "fetch",
    vi.fn(() => new Promise<Response>((resolve) => replies.push(resolve))),
  );
  let oldCurrent = true;
  const old = request(
    "/api/private",
    new AbortController().signal,
    undefined,
    "alice",
    { key: "old-sign-in", current: () => oldCurrent },
  );
  oldCurrent = false;
  const fresh = request(
    "/api/private",
    new AbortController().signal,
    undefined,
    "alice",
    { key: "new-sign-in", current: () => true },
  );
  expect(replies).toHaveLength(2);
  replies[0](new Response("", { status: 401 }));
  replies[1](new Response(JSON.stringify({ owner: "new-sign-in" })));
  await expect(old).rejects.toThrow("earlier view or sign-in");
  await expect(fresh).resolves.toMatchObject({
    data: { owner: "new-sign-in" },
  });
  expect(expired).not.toHaveBeenCalled();
});

it("keeps a shared read usable for its current subscriber after another owner disappears", async () => {
  let reply = (_response: Response) => {};
  const send = vi.fn(
    () =>
      new Promise<Response>((resolve) => {
        reply = resolve;
      }),
  );
  vi.stubGlobal("fetch", send);
  const session = { key: "one-sign-in", current: () => true };
  let mounted = true;
  const first = request(
    "/api/shared",
    new AbortController().signal,
    undefined,
    "alice",
    session,
    () => mounted,
  );
  const second = request(
    "/api/shared",
    new AbortController().signal,
    undefined,
    "alice",
    session,
  );
  mounted = false;
  reply(new Response(JSON.stringify({ value: "current" })));
  expect(send).toHaveBeenCalledOnce();
  await expect(first).rejects.toThrow("earlier view or sign-in");
  await expect(second).resolves.toMatchObject({ data: { value: "current" } });
});

it("does not subscribe a remounted root to a disposed producer with the same sign-in key", async () => {
  for (const account of ["alice", "local"]) {
    const replies: ((response: Response) => void)[] = [];
    const send = vi.fn(
      () => new Promise<Response>((resolve) => replies.push(resolve)),
    );
    vi.stubGlobal("fetch", send);
    let mounted = true;
    const url = `/api/remounted/${account}`;
    const first = request(
      url,
      new AbortController().signal,
      undefined,
      account,
      { key: "same-key", current: () => mounted },
    );
    mounted = false;
    const fresh = request(
      url,
      new AbortController().signal,
      undefined,
      account,
      { key: "same-key", current: () => true },
    );
    expect(send).toHaveBeenCalledTimes(2);
    replies[0](new Response(JSON.stringify({ old: true })));
    replies[1](new Response(JSON.stringify({ fresh: true })));
    await expect(first).rejects.toThrow("earlier view or sign-in");
    await expect(fresh).resolves.toMatchObject({ data: { fresh: true } });
  }
});

it("isolates lossless row reads from concurrent ordinary JSON readers", async () => {
  const url = "/api/repos/team/project/datasets/rows";
  const signal = new AbortController().signal;
  vi.stubGlobal(
    "fetch",
    vi.fn(async () => new Response('{"id":9007199254740993}')),
  );
  const [plain, exact] = await Promise.all([
    request(url, signal, repo.id, "account"),
    requestExactIntegers(url, signal, repo.id, "account"),
  ]);
  expect([plain.data, exact.data]).toEqual([
    { id: 2 ** 53 },
    { id: 9007199254740993n },
  ]);
});
