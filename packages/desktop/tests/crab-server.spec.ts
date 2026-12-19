import { describe, expect, it } from "vitest";
import { serverOrigin, serverRemote, validRepository } from "../electron/crab-server";
import { serverArguments } from "../electron/server-account";

const origin = "https://code.example:8443";

describe("Crab Server Git remotes", () => {
  it.each(["code.example:8443", origin + "/"])("canonicalizes %s", address => {
    expect(serverOrigin(address)).toBe(origin);
  });
  it.each(["http://code.example", "file:///private", "https://user@host", "host/api/..",
    "host?x", "host#x", "host:0", "https://host\\path", "https://host/path"])("rejects %s", value => {
    expect(() => serverOrigin(value)).toThrow();
  });
  it.each(["/git/org/demo.git", "/org/demo.git", "/org/demo"])("reads server remotes at %s", path => {
    expect(serverRemote(origin + path)).toEqual({ origin, repository: "org/demo" });
  });
  it.each(["https://user@host/org/name.git", "https://host/../org/name", origin + "/org/name?ref=main",
    origin + "/org/name/issues", "crab://bucket/team/repo", "git@host:org/repo.git"])("ignores %s", value => {
    expect(serverRemote(value)).toBeUndefined();
  });
  it.each(["org/..", "/name", "org/./repo", "bad?query/name", "org/%2e%2e", "org/repo#ref"])("rejects %s", value => {
    expect(validRepository(value)).toBe(false);
  });
});

describe("Crab Server accounts", () => {
  it("binds device approval to the requested authority", () => {
    expect(serverArguments({ origin, action: "login" })).toEqual(["auth", "login", "--headless", "--hostname", "code.example:8443", "--json"]);
  });
  it("requires HTTPS even for local sign-in", () => {
    expect(() => serverArguments({ origin: "http://localhost:8788", action: "login" })).toThrow();
  });
});
