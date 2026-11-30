import { afterEach, describe, expect, it, vi } from "vitest";
import {
  abortSharedRequests,
  displayHex,
  endpoint,
  parentHex,
  privateRequest,
  request,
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

  const first = request(firstUrl, firstController.signal);
  firstController.abort();
  const second = request(secondUrl, secondController.signal);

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

it("private reads keep independent transports across an account consumer abort", async () => {
  const responses: ((response: Response) => void)[] = [];
  const fetchMock = vi.fn(
    (_url: string, init: RequestInit) =>
      new Promise<Response>((resolve, reject) => {
        responses.push(resolve);
        init.signal?.addEventListener(
          "abort",
          () => reject(init.signal?.reason),
          { once: true },
        );
      }),
  );
  vi.stubGlobal("fetch", fetchMock);
  const previous = new AbortController();
  const first = privateRequest("/api/private", previous.signal, repo.id);
  const rejected = expect(first).rejects.toMatchObject({ name: "AbortError" });
  previous.abort();
  const second = privateRequest(
    "/api/private",
    new AbortController().signal,
    repo.id,
  );
  expect(fetchMock).toHaveBeenCalledTimes(2);
  expect(fetchMock.mock.calls[1][1].headers).toMatchObject({
    "X-Crab-Repository-Id": repo.id,
  });
  responses[0](new Response(JSON.stringify({ owner: "previous" })));
  responses[1](new Response(JSON.stringify({ owner: "current" })));
  await rejected;
  await expect(second).resolves.toMatchObject({ data: { owner: "current" } });
});

it("null error bodies keep their HTTP status and session refresh behavior", async () => {
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  for (const status of [401, 403]) {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("null", { status })),
    );
    await expect(
      privateRequest("/api/account/identities", new AbortController().signal),
    ).rejects.toMatchObject({
      message: `Request failed (${status})`,
      status,
    });
  }
  expect(expired).toHaveBeenCalledOnce();
});

it("a changed session retires old shared transports without evicting the new owner's read", async () => {
  const pending: Array<{
    signal: AbortSignal;
    resolve: (response: Response) => void;
  }> = [];
  const fetchMock = vi.fn(
    (_url: string, init: RequestInit) =>
      new Promise<Response>((resolve, reject) => {
        const signal = init.signal!;
        pending.push({ signal, resolve });
        signal.addEventListener("abort", () => reject(signal.reason), {
          once: true,
        });
      }),
  );
  vi.stubGlobal("fetch", fetchMock);
  const first = request("/api/personal-work", new AbortController().signal);
  const firstFailure = expect(first).rejects.toMatchObject({
    name: "AbortError",
  });
  abortSharedRequests();
  expect(pending[0].signal.aborted).toBe(true);
  const second = request("/api/personal-work", new AbortController().signal);
  await firstFailure;
  const sibling = request("/api/personal-work", new AbortController().signal);
  expect(fetchMock).toHaveBeenCalledTimes(2);
  pending[1].resolve(
    new Response(JSON.stringify({ items: ["current owner"] })),
  );
  await expect(second).resolves.toMatchObject({
    data: { items: ["current owner"] },
  });
  await expect(sibling).resolves.toMatchObject({
    data: { items: ["current owner"] },
  });
});
