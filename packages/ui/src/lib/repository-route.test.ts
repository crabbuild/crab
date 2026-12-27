import { describe, expect, it } from "vitest";
import type { Refs } from "./api";
import {
  repoHref,
  repositoryRoute,
  repositoryRef,
  revisionAddress,
} from "./repository-route";

const repo = { owner: "team", name: "repo.name" };
const hex = (path: string) =>
  Array.from(new TextEncoder().encode(path), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");
const url = (path: string) => new URL(path, "http://localhost");
const refs: Refs = {
  head: { name: "refs/heads/main", oid: "a".repeat(40) },
  unborn_head: null,
  generation: 1,
  refs: [
    "refs/heads/main",
    "refs/heads/feature",
    "refs/heads/feature/x",
    "refs/tags/v1.0",
    "refs/heads/shared",
    "refs/tags/shared",
  ].map((name) => ({ name, oid: "a".repeat(40) })),
};

describe("GitHub repository addresses", () => {
  it("round trips private conversation links and rejects arbitrary session paths", () => {
    const agent = "01941d40-a8b2-74ee-b639-8d0671d97033";
    expect(
      repositoryRoute(url(repoHref(repo, { view: "agents", agent }))),
    ).toMatchObject({ view: "agents", agent });
    expect(repositoryRoute(url("/team/repo.name/agents/unknown"))).toBeNull();
  });
  it("keeps Security under Settings", () => {
    expect(repositoryRoute(url("/team/repo.name/security"))).toBeNull();
  });
  it("round trips native run links and rejects malformed run paths", () => {
    const run = "01941d40-a8b2-74ee-b639-8d0671d97033";
    for (const params of [{ view: "actions" }, { view: "actions", run }]) {
      expect(repositoryRoute(url(repoHref(repo, params)))).toMatchObject(
        params,
      );
    }
    expect(
      repositoryRoute(url("/team/repo.name/actions/runs/invalid")),
    ).toBeNull();
  });
  it.each([
    [
      { view: "issue-views" },
      "/team/repo.name/issues/views",
      { view: "issue-views" },
    ],
    [
      { view: "settings", section: "security", branch: "refs/heads/main" },
      "/team/repo.name/settings/security?branch=refs%2Fheads%2Fmain",
      { view: "settings", section: "security" },
    ],
    [{}, "/team/repo.name", { view: "code" }],
    [
      {
        view: "datasets",
        rev: "refs/heads/feature/x",
        config: "test data",
        split: "train",
      },
      "/team/repo.name/datasets/feature%2Fx?config=test+data&split=train",
      { view: "datasets", rev: "feature/x" },
    ],
    [
      {
        view: "tables",
        rev: "refs/tags/release/2026",
        namespace: "analytics.events",
        table: "weekly",
      },
      "/team/repo.name/tables/refs%2Ftags%2Frelease%2F2026?namespace=analytics.events&table=weekly",
      { view: "tables", rev: "refs/tags/release/2026" },
    ],
    [
      { rev: "refs/heads/feature/x", path: hex("src"), kind: "Tree" },
      "/team/repo.name/tree/feature%2Fx/src",
      { rev: "feature/x", path: hex("src"), kind: "Tree" },
    ],
    [
      { rev: "main", path: hex("src/main.rs"), kind: "Blob" },
      "/team/repo.name/blob/main/src/main.rs",
      { rev: "main", path: hex("src/main.rs"), kind: "Blob" },
    ],
    [
      { view: "blame", rev: "main", path: hex("README.md"), kind: "Blob" },
      "/team/repo.name/blame/main/README.md",
      { view: "blame" },
    ],
    [
      { view: "commits", rev: "main" },
      "/team/repo.name/commits/main",
      { view: "commits", rev: "main" },
    ],
    [
      { view: "commits", rev: "a".repeat(40), since: "b".repeat(40) },
      `/team/repo.name/commits/${"a".repeat(40)}?since=${"b".repeat(40)}`,
      { view: "commits", rev: "a".repeat(40), since: "b".repeat(40) },
    ],
    [
      { view: "commit", rev: "a".repeat(40) },
      `/team/repo.name/commit/${"a".repeat(40)}`,
      { view: "commit" },
    ],
    [
      { view: "issues", issue: "new" },
      "/team/repo.name/issues/new",
      { issue: "new" },
    ],
    [
      { view: "issues", issue: "42" },
      "/team/repo.name/issues/42",
      { issue: "42" },
    ],
    [
      { view: "milestones" },
      "/team/repo.name/milestones",
      { view: "milestones" },
    ],
    [
      { view: "milestones", action: "new" },
      "/team/repo.name/milestones/new",
      { view: "milestones", action: "new" },
    ],
    [
      { view: "milestones", milestone: "9" },
      "/team/repo.name/milestones/9",
      { view: "milestones", milestone: "9" },
    ],
    [
      { view: "settings", section: "activity" },
      "/team/repo.name/settings/activity",
      { view: "settings", section: "activity" },
    ],
    [{ view: "pulls" }, "/team/repo.name/pulls", { view: "pulls" }],
    [
      { view: "pulls", action: "queue", branch: "refs/heads/release/next" },
      "/team/repo.name/pulls/queue?branch=refs%2Fheads%2Frelease%2Fnext",
      { view: "pulls", action: "queue" },
    ],
    [
      { view: "fork-compare", rev: "refs/heads/feature/x" },
      "/team/repo.name/fork-compare/feature%2Fx",
      { view: "fork-compare", head: "feature/x" },
    ],
    [
      { view: "pulls", pull: "7", pull_tab: "files" },
      "/team/repo.name/pull/7/files",
      { pull: "7", pullTab: "files" },
    ],
    [
      {
        view: "pulls",
        pull: "7",
        pull_tab: "commits",
        pull_commit: "a".repeat(40),
      },
      `/team/repo.name/pull/7/commits/${"a".repeat(40)}`,
      { pull: "7", pullTab: "commits", pullCommit: "a".repeat(40) },
    ],
    [
      {
        view: "pulls",
        pull: "new",
        base: "refs/heads/main",
        head: "refs/heads/feature/x",
      },
      "/team/repo.name/compare/main...feature%2Fx",
      { pull: "new", base: "main", head: "feature/x" },
    ],
    [
      { view: "releases", release: "new" },
      "/team/repo.name/releases/tag/new",
      { release: "new" },
    ],
    [
      { view: "releases", release: "2" },
      "/team/repo.name/releases/tag/2",
      { release: "2" },
    ],
    [
      { view: "releases", release: "release/2026", action: "edit" },
      "/team/repo.name/releases/edit/release%2F2026",
      { release: "release/2026", action: "edit" },
    ],
    [
      { view: "releases", action: "new" },
      "/team/repo.name/releases/new",
      { action: "new" },
    ],
    [
      { view: "releases", action: "latest" },
      "/team/repo.name/releases/latest",
      { action: "latest" },
    ],
    [
      { view: "settings", section: "members" },
      "/team/repo.name/settings/access",
      { section: "members" },
    ],
    [
      { view: "settings", section: "properties" },
      "/team/repo.name/settings/properties",
      { view: "settings", section: "properties" },
    ],
    [
      { view: "create", rev: "main", path: hex("src") },
      "/team/repo.name/new/main/src",
      { view: "create" },
    ],
  ] as const)("builds and resolves %s", (params, href, route) => {
    expect(repoHref(repo, params)).toBe(href);
    expect(repositoryRoute(url(href), refs)).toMatchObject({
      ...repo,
      ...route,
    });
  });

  it.each(["ff2f254646", hex("résumé #1?.md"), hex("src/a+b%2f.md")])(
    "round-trips raw Git path %s",
    (path) => {
      const href = repoHref(repo, { rev: "feature/x", path, kind: "Blob" });
      expect(repositoryRoute(url(href), refs)).toMatchObject({
        rev: "feature/x",
        path,
      });
    },
  );

  it("resolves pasted slash refs without consuming encoded path components", () => {
    expect(
      repositoryRoute(url("/team/repo.name/blob/feature/x/src/main.rs"), refs),
    ).toMatchObject({ rev: "feature/x", path: hex("src/main.rs") });
    expect(
      repositoryRoute(
        url("/team/repo.name/blob/feature%2Fx/src/main.rs"),
        refs,
      ),
    ).toMatchObject({ rev: "feature/x", path: hex("src/main.rs") });
  });

  it("uses short tags while keeping branch/tag collisions unambiguous", () => {
    expect(revisionAddress(refs, "refs/tags/v1.0")).toBe("v1.0");
    const name = revisionAddress(refs, "refs/tags/shared");
    expect(repositoryRoute(url(repoHref(repo, { rev: name })), refs)?.rev).toBe(
      "refs/tags/shared",
    );
  });

  it("pins full OIDs even if a ref has that name", () => {
    const oid = "b".repeat(40);
    const ambiguous: Refs = {
      ...refs,
      refs: [
        ...refs.refs,
        { name: `refs/heads/${oid}`, oid: "c".repeat(40) },
        { name: "refs/tags/HEAD", oid },
      ],
    };
    expect(repositoryRef(ambiguous, oid)).toBeUndefined();
    const qualified = revisionAddress(ambiguous, `refs/heads/${oid}`);
    expect(
      repositoryRef(
        ambiguous,
        repositoryRoute(url(repoHref(repo, { rev: qualified })), ambiguous)
          ?.rev,
      )?.oid,
    ).toBe("c".repeat(40));
    expect(revisionAddress(ambiguous, "refs/tags/HEAD")).toBe("refs/tags/HEAD");
  });

  it("keeps list filters in the query and navigation in the path", () => {
    const href = repoHref(repo, {
      view: "issues",
      q: "is:closed bug fix",
    });
    expect(href).toBe("/team/repo.name/issues?q=is%3Aclosed+bug+fix");
    expect(repositoryRoute(url(href))).toMatchObject({ view: "issues" });
  });

  it("retains file kinds in path history addresses", () => {
    const href = repoHref(repo, {
      view: "commits",
      rev: "main",
      path: hex("src/main.rs"),
      kind: "Blob",
    });
    expect(repositoryRoute(url(href))).toMatchObject({
      view: "commits",
      path: hex("src/main.rs"),
      kind: "Blob",
    });
  });

  it.each([
    "/team/repo.name/unknown",
    "/team/repo.name/properties",
    "/team/repo.name/activity",
    "/team/repo.name/results",
    "/team/repo.name/results?report=frozen-report",
    "/team/repo.name/blob/main",
    "/team/repo.name/blob/main/a%XX",
    "/team/repo.name/pull/1/unknown",
    "/team/repo.name/compare/main...",
    "/team/repo.name/commit/main/file",
    "/team/repo.name/releases/2",
    "/team/repo.name/releases/2?action=edit",
    "/api",
  ])("rejects unknown or malformed page %s", (path) => {
    expect(repositoryRoute(url(path), refs)).toBeNull();
  });
  it.each([
    "/team/repo.name?view=issues&issue=1",
    "/team/repo.name?rev=main&path=524541444d452e6d64&kind=Blob#L3",
    "/team/repo.name?view=pulls&pull=1&pull_tab=files",
    "/team/repo.name?view=releases&release=new",
    "/team/repo.name/settings?section=members",
    "/team/repo.name/releases/tag/v1?action=edit",
    "/team/repo.name/compare?base=main&head=feature",
    "/team/repo.name/blob/main/README.md?rev=feature",
  ])("rejects query-based navigation %s", (path) => {
    expect(repositoryRoute(url(path), refs)).toBeNull();
  });
});
