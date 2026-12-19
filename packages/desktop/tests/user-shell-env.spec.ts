import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import * as path from "node:path";

const fixture = vi.hoisted(() => ({ read: vi.fn() }));
vi.mock("shell-env", () => ({ shellEnv: fixture.read }));
import { getExpandedEnv, getUserShellBaseEnv, invalidateUserShellEnvCache } from "../services/env/userShellEnv";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>(done => { resolve = done; });
  return { promise, resolve };
}
beforeEach(() => {
  invalidateUserShellEnvCache(); fixture.read.mockReset();
});
afterEach(() => { invalidateUserShellEnvCache(); });

describe("shared user environment admission", () => {
  it("coalesces concurrent login environment requests", async () => {
    const waiting = deferred<NodeJS.ProcessEnv>(); fixture.read.mockReturnValue(waiting.promise);
    const first = getUserShellBaseEnv(), second = getUserShellBaseEnv();
    await vi.waitFor(() => expect(fixture.read.mock.calls.length).toBe(1));
    expect(first).toBe(second);
    waiting.resolve({ PATH: "/fixture/login", CRAB_SHELL_FIXTURE: "shared" });
    expect((await second).CRAB_SHELL_FIXTURE).toBe("shared");
  });

  it("does not let an invalidated pending lookup replace the next cache owner", async () => {
    const old = deferred<NodeJS.ProcessEnv>(), next = deferred<NodeJS.ProcessEnv>();
    fixture.read.mockReturnValueOnce(old.promise).mockReturnValueOnce(next.promise);
    const previous = getUserShellBaseEnv();
    await vi.waitFor(() => expect(fixture.read.mock.calls.length).toBe(1));
    invalidateUserShellEnvCache(); const current = getUserShellBaseEnv();
    await vi.waitFor(() => expect(fixture.read.mock.calls.length).toBe(2));
    old.resolve({ PATH: "/fixture/old" }); await previous;
    expect(getUserShellBaseEnv()).toBe(current);
    next.resolve({ PATH: "/fixture/new" });
    expect((await current).PATH?.split(path.delimiter)).toContain("/fixture/new");
  });

  it("preserves explicit variables and both process and login paths", async () => {
    fixture.read.mockResolvedValue({ PATH: "/fixture/login", CRAB_SHELL_FIXTURE: "shared" });
    const env = await getExpandedEnv({ PATH: "/fixture/explicit", CRAB_SHELL_FIXTURE: "explicit" });
    expect(env.CRAB_SHELL_FIXTURE).toBe("explicit");
    expect(env.PATH.split(path.delimiter).slice(0, 2)).toEqual(["/fixture/explicit", "/fixture/login"]);
  });
});
