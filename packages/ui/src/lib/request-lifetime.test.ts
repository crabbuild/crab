import { afterEach, expect, it, vi } from "vitest";
import { captureRequest, StaleRequest } from "./request-lifetime";

afterEach(() => vi.unstubAllGlobals());

it("suppresses an old owner's delayed unauthorized headers", async () => {
  let current = true;
  let reply = (_response: Response) => {};
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  vi.stubGlobal(
    "fetch",
    vi.fn(
      () =>
        new Promise<Response>((resolve) => {
          reply = resolve;
        }),
    ),
  );
  const pending = captureRequest(() => current).fetch("/api/private");
  current = false;
  reply(new Response("", { status: 401 }));
  await expect(pending).rejects.toBeInstanceOf(StaleRequest);
  expect(expired).not.toHaveBeenCalled();
});

it("does not expose a success or error body completed after its owner changed", async () => {
  for (const fails of [false, true]) {
    let current = true;
    let finish = () => {};
    const pending = captureRequest(() => current).read(
      () =>
        new Promise<string>((resolve, reject) => {
          finish = () =>
            fails ? reject(new Error("Old failure")) : resolve("Old secret");
        }),
    );
    current = false;
    finish();
    await expect(pending).rejects.toBeInstanceOf(StaleRequest);
  }
});

it("preserves raw File bytes, headers and successful empty DELETE responses", async () => {
  const file = new File(["binary payload"], "payload.bin");
  const send = vi.fn(
    async (_url: string, _init?: RequestInit) =>
      new Response(null, { status: 204 }),
  );
  vi.stubGlobal("fetch", send);
  const lifetime = captureRequest(() => true);
  const response = await lifetime.fetch("/api/asset", {
    method: "DELETE",
    body: file,
    headers: { "X-CSRF-Token": "csrf", "X-Crab-Repository-Id": "repository" },
  });
  expect(response.status).toBe(204);
  expect(send.mock.calls[0]?.[1]).toMatchObject({
    method: "DELETE",
    body: file,
    headers: { "X-CSRF-Token": "csrf", "X-Crab-Repository-Id": "repository" },
  });
});

it("checks ownership before sending and keeps current structured failures intact", async () => {
  const browser = new EventTarget();
  const expired = vi.fn();
  browser.addEventListener("crab-session-expired", expired);
  vi.stubGlobal("window", browser);
  const body = {
    error: { code: "conflict", message: "Current version changed" },
  };
  const send = vi.fn(
    async (_url: string, _init?: RequestInit) =>
      new Response(JSON.stringify(body), { status: 401 }),
  );
  vi.stubGlobal("fetch", send);
  await expect(
    captureRequest(() => false).fetch("/api/private"),
  ).rejects.toBeInstanceOf(StaleRequest);
  expect(send).not.toHaveBeenCalled();
  const lifetime = captureRequest(() => true);
  const prepared = '{"request_id":"original","body":"original bytes"}';
  const response = await lifetime.fetch("/api/private", {
    method: "POST",
    body: prepared,
  });
  expect(send.mock.calls[0]?.[1]?.body).toBe(prepared);
  expect(await lifetime.read(() => response.json())).toEqual(body);
  expect(expired).toHaveBeenCalledOnce();
});
