import { describe, expect, it } from "vitest";
import { connectionSignInHref, signInHref, signInReturnTo } from "./navigation";

const connection = "01900000-0000-7000-8000-000000000001";

describe("connection sign-in navigation", () => {
  it("retains the requested page and anchor while clearing the callback error", () => {
    const url = new URL(
      "https://crab.example/team/repo/issues?state=closed&auth_error=failed#issue-7",
    );
    const choices = new URL(signInHref(url), url);
    expect(choices.pathname).toBe("/-/sign-in");
    expect(choices.searchParams.get("return_to")).toBe(
      "/team/repo/issues?state=closed#issue-7",
    );
    const selected = new URL(
      connectionSignInHref(connection, choices, true),
      url,
    );
    expect(selected.pathname).toBe(`/auth/connections/${connection}/login`);
    expect(selected.searchParams.get("return_to")).toBe(
      "/team/repo/issues?state=closed#issue-7",
    );
    expect(selected.searchParams.get("sign_up")).toBe("true");
  });

  it.each([
    "https://external.example/path",
    "//external.example/path",
    "/\\external.example/path",
    "/path\nnext",
    "/auth/connections/another/callback",
    "/-/sign-in?return_to=/",
  ])(
    "keeps an unsafe target inside the server login request: %j",
    (returnTo) => {
      const url = new URL("https://crab.example/-/sign-in");
      url.searchParams.set("return_to", returnTo);
      expect(signInReturnTo(url)).toBe("/");
      const selected = new URL(connectionSignInHref(connection, url), url);
      expect(selected.origin).toBe(url.origin);
      expect(selected.pathname).toBe(`/auth/connections/${connection}/login`);
      expect(selected.searchParams.get("return_to")).toBe("/");
      expect(selected.searchParams.has("sign_up")).toBe(false);
    },
  );
});
