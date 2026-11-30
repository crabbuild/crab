import { emptyIssueTemplates, emptyPullRollup } from "../fixtures";
import type { FilePreview } from "@/lib/contracts";
import { conversationPage } from "../conversation";
import type { DiscussionAuthor } from "@/components/discussion/author";
import { expect, type Locator, type Page } from "@playwright/test";
import { emptyReactions, emptyReviewers } from "../fixtures";

const base = "a".repeat(40);
const head = "b".repeat(40);
const mergeBase = "f".repeat(40);
const pathHex = "README.md"
  .split("")
  .map((character) => character.charCodeAt(0).toString(16).padStart(2, "0"))
  .join("");

interface PullSubmission {
  request_id: string;
  title: string;
  body: string;
  base_ref: string;
  head_ref: string;
  expected: { base_oid: string; head_oid: string };
}

export async function mockPullRequest(
  page: Page,
  profiles: Record<string, DiscussionAuthor["profile"]> = {},
) {
  const author = (name: string): DiscussionAuthor => ({
    name,
    profile: profiles[name] ?? null,
  });
  const reactionStates = new Map<string, ReturnType<typeof emptyReactions>>();
  const reactionWrites: string[] = [];
  function reactions(target: string) {
    let summary = reactionStates.get(target);
    if (!summary) {
      summary = emptyReactions();
      reactionStates.set(target, summary);
    }
    return summary;
  }
  async function react(scope: Locator) {
    await scope
      .getByRole("button", { name: "Add reaction", exact: true })
      .click();
    await page
      .getByRole("menuitemcheckbox", { name: "Heart", exact: true })
      .click();
    await expect(
      scope.getByRole("button", { name: "Heart: 1 reaction", exact: true }),
    ).toHaveAttribute("aria-pressed", "true");
  }
  const lifecycle: {
    repositoryId: string;
    organizationId?: string;
    forkedFrom?: { id: string; owner: string; name: string };
    state: "open" | "closed" | "merged";
    branchesAvailable: boolean;
    head: string;
  } = {
    repositoryId: "00000000-0000-4000-8000-000000000099",
    state: "open",
    branchesAvailable: true,
    head,
  };
  const pullSubmissions: PullSubmission[] = [];
  let created: PullSubmission | undefined;
  let mergePending = false;
  let mergeRequest = "";
  let mergeMethod: "fast_forward" | "merge_commit" = "merge_commit";
  let mergeMessage = "";
  let checkState: "success" | null = null;
  const comments: Array<Record<string, unknown>> = [];
  const reviews: Array<Record<string, unknown>> = [];
  const threads: Array<Record<string, unknown>> = [
    {
      number: 1,
      pull: 2,
      path: "README.md",
      path_hex: pathHex,
      side: "new",
      start_line: 1,
      end_line: 1,
      author: author("Bob"),
      body: "Consider a clearer opening.",
      reactions: reactions("pulls/2/threads/1"),
      suggested_text: "Applied content",
      base_oid: base,
      head_oid: head,
      old_blob_oid: "c".repeat(40),
      new_blob_oid: "d".repeat(40),
      resolved: false,
      outdated: false,
      vanished: false,
      resolver: null,
      current: true,
      version: 1,
      created_at: 1_700_000_060_000,
      updated_at: 1_700_000_060_000,
      can_edit: true,
      can_reply: true,
      can_resolve: true,
    },
  ];
  const replies: Array<Record<string, unknown>> = [];
  const pull = () => {
    const approvals = lifecycle.branchesAvailable && reviews.length ? 1 : 0;
    return {
      draft: false,
      number: created ? 2 : 1,
      title: created?.title ?? "Improve the README",
      body: created?.body ?? "Please review.",
      reactions: reactions(`pulls/${created ? 2 : 1}`),
      state: lifecycle.state,
      author: author("Alice"),
      base_ref: "refs/heads/main",
      base_oid: base,
      head_ref: "refs/heads/feature/docs",
      head_oid: lifecycle.head,
      original_base_oid: base,
      original_head_oid: lifecycle.head,
      version: lifecycle.state === "open" ? 1 : 2,
      created_at: 1_700_000_000_000,
      closed_at: lifecycle.state === "open" ? null : 1_700_000_060_000,
      merged_at: lifecycle.state === "merged" ? 1_700_000_060_000 : null,
      updated_at: 1_700_000_000_000,
      can_edit: true,
      can_manage: !mergePending,
      can_apply_suggestions:
        lifecycle.state === "open" &&
        !mergePending &&
        lifecycle.branchesAvailable,
      can_decide: true,
      can_merge:
        lifecycle.state === "open" &&
        (mergePending ||
          (lifecycle.branchesAvailable &&
            approvals >= 1 &&
            checkState === "success")),
      branches_available:
        lifecycle.state === "merged" || lifecycle.branchesAvailable,
      merge_methods: ["merge_commit", "squash", "rebase", "fast_forward"],
      merge_requirements: {
        protected: true,
        required_approvals: 1,
        approvals,
        changes_requested: 0,
        checks_satisfied: checkState === "success",
        checks: [
          {
            context: "ci/test",
            state: checkState,
            description:
              checkState === "success" ? "Tests passed in 42s" : null,
            target_url:
              checkState === "success" ? "https://ci.example.test/42" : null,
            author: checkState === "success" ? "CI service" : null,
            updated_at: checkState === "success" ? 1_700_000_040_000 : null,
            run_id: checkState === "success" ? 7 : null,
          },
        ],
        satisfied: approvals >= 1 && checkState === "success",
      },
      merge:
        lifecycle.state === "merged"
          ? {
              author: author("Local operator"),
              method: mergeMethod,
              commit_oid: lifecycle.head,
              message: mergeMessage,
              created_at: 1_700_000_200_000,
            }
          : null,
      merge_pending: mergePending
        ? {
            request_id: mergeRequest,
            author: author("Local operator"),
            method: mergeMethod,
            pull_version: 1,
            base_oid: base,
            head_oid: lifecycle.head,
            message: mergeMessage,
            created_at: 1_700_000_150_000,
          }
        : null,
    };
  };
  await page.route("**/api/**", async (route) => {
    const request = route.request();
    const url = new URL(request.url());
    const path = url.pathname;
    if (
      url.pathname === "/api/repos/team/project/star" &&
      route.request().method() === "GET"
    )
      return route.fulfill({ json: { count: 0, starred: false, version: 0 } });
    if (
      request.method() === "GET" &&
      /^\/api\/repos\/team\/project\/issues\/\d+\/hierarchy$/.test(path)
    )
      return route.fulfill({
        json: {
          hierarchy: {
            parent: null,
            version: 0,
            progress: { total: 0, closed: 0 },
            children: [],
            next: null,
          },
          can_manage: true,
        },
      });
    if (
      request.method() === "GET" &&
      /^\/api\/repos\/team\/project\/(issues|pulls)\/\d+\/projects$/.test(path)
    )
      return route.fulfill({ json: { items: [], can_manage: true } });
    if (path.endsWith("/issues/templates") && request.method() === "GET")
      return route.fulfill({ json: emptyIssueTemplates });
    if (path.endsWith("/pulls/templates") && request.method() === "GET")
      return route.fulfill({
        json: { default: null, items: [], truncated: false, source: null },
      });
    if (path.endsWith("/pulls/open-comparison") && request.method() === "GET")
      return route.fulfill({ json: { pull_number: null } });
    if (path.endsWith("/issues/pins") && request.method() === "GET")
      return route.fulfill({
        json: { version: 0, items: [], can_manage: true },
      });
    if (
      url.pathname.startsWith("/api/repos/team/project/") &&
      !["GET", "HEAD"].includes(route.request().method())
    )
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        lifecycle.repositoryId,
      );
    if (path.endsWith("/assignees"))
      return route.fulfill({ json: { items: [], can_manage: true } });
    if (path.endsWith("/labels"))
      return route.fulfill({ json: { items: [], can_manage: true } });
    if (path.endsWith("/discussion-search"))
      return route.fulfill({
        json: {
          start: 0,
          end: (url.searchParams.get("query") ?? "").length,
          items: [],
          error: null,
        },
      });
    if (path.endsWith("/conversation"))
      return conversationPage(route, {
        comments,
        reviews,
        head: lifecycle.branchesAvailable ? lifecycle.head : null,
      });
    if (path.endsWith("/reviewers"))
      return route.fulfill({ json: emptyReviewers() });
    if (path.endsWith("/codeowners"))
      return route.fulfill({
        json: {
          path: null,
          base_oid: base,
          head_oid: lifecycle.head,
          groups: [],
          affected_paths: 0,
          missing_paths: 0,
          problem: null,
          invalid_lines: 0,
        },
      });
    if (path.endsWith("/links"))
      return route.fulfill({
        json: { items: [], next: null, can_manage: false },
      });
    if (path.endsWith("/activity"))
      return route.fulfill({ json: { items: [], next: null } });
    if (/\/(issues|pulls)\/\d+\/milestone$/.test(path))
      return route.fulfill({
        json: { milestone: null, version: 0, can_manage: true },
      });
    if (path === "/api/session")
      return route.fulfill({
        json: {
          authenticated: true,
          account: null,
          mode: "local",
          user: null,
          csrf: null,
        },
      });
    if (path === "/api/repos")
      return route.fulfill({
        json: {
          repositories: [
            {
              id: lifecycle.repositoryId,
              organization_id: lifecycle.organizationId,
              fork: !!lifecycle.forkedFrom,
              forked_from: lifecycle.forkedFrom,
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              access: "write",
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [
                {
                  branch: "main",
                  required_approvals: 1,
                  required_checks: ["ci/test"],
                },
              ],
            },
          ],
        },
      });
    if (path.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: base },
          unborn_head: null,
          refs: [
            { name: "refs/heads/main", oid: base },
            { name: "refs/heads/feature/docs", oid: lifecycle.head },
          ],
          generation: 2,
        },
      });
    if (path.endsWith("/changes")) {
      const revision = url.searchParams.get("rev") ?? "";
      const compareByRef = revision.startsWith("refs/");
      expect(url.searchParams.get("merge_base")).toBe("true");
      expect(url.searchParams.get("base")).toBe(
        compareByRef ? "refs/heads/main" : base,
      );
      if (compareByRef) expect(revision).toBe("refs/heads/feature/docs");
      return route.fulfill({
        json: {
          base: mergeBase,
          base_tip: base,
          commit: compareByRef ? lifecycle.head : revision,
          generation: 2,
          changes: [
            {
              path: "README.md",
              path_hex: pathHex,
              kind: "Modified",
              old: {
                path: "README.md",
                path_hex: pathHex,
                kind: "Blob",
                oid: "c".repeat(40),
                mode: "100644",
              },
              new: {
                path: "README.md",
                path_hex: pathHex,
                kind: "Blob",
                oid: "d".repeat(40),
                mode: "100644",
              },
            },
          ],
        },
      });
    }
    if (path.endsWith("/diff")) {
      const revision = url.searchParams.get("rev");
      expect(revision).toMatch(/^[a-f0-9]{40}$/);
      expect(url.searchParams.get("base")).toBe(mergeBase);
      return route.fulfill({
        json: {
          base: mergeBase,
          commit: revision,
          path: "README.md",
          old: {
            oid: "c".repeat(40),
            size: 11,
            mode: "100644",
            classification: "OrdinaryGit",
            text: "Old content\n",
          },
          new: {
            oid: "d".repeat(40),
            size: 11,
            mode: "100644",
            classification: "OrdinaryGit",
            text: "New content\n",
          },
        },
      });
    }
    if (path === "/api/repos/team/project/file-preview") {
      expect(url.searchParams.get("rev")).toBe(lifecycle.head);
      expect(url.searchParams.get("path_hex")).toBe(pathHex);
      return route.fulfill({
        json: {
          oid: "d".repeat(40),
          size: 12,
          mode: "100644",
          classification: "OrdinaryGit",
          preview: { state: "inline", text: "New content\n" },
          commit: lifecycle.head,
          generation: 1,
        } satisfies FilePreview,
      });
    }
    if (
      path === "/api/repos/team/project/pulls/2/suggestions" &&
      request.method() === "POST"
    ) {
      const input = request.postDataJSON();
      expect(input).toEqual({
        request_id: expect.stringMatching(
          /^[\da-f]{8}(?:-[\da-f]{4}){3}-[\da-f]{12}$/,
        ),
        expected_head: lifecycle.head,
        message: "Apply review suggestions from pull request #2",
        threads: [{ number: 1, version: 1 }],
      });
      threads[0].outdated = true;
      return route.fulfill({
        json: { commit: "e".repeat(40) },
      });
    }
    if (path === "/api/repos/team/project/commits") {
      expect(url.searchParams.get("rev")).toBe(lifecycle.head);
      expect(url.searchParams.get("base")).toBe(base);
      expect(url.searchParams.get("limit")).toBe("50");
      return route.fulfill({
        json: {
          items: [
            {
              oid: lifecycle.head,
              tree: "e".repeat(40),
              parents: [base],
              author: "Alice",
              author_seconds: 1_700_000_040,
              message: "Document remote browsing\n\nExplain the workflow.",
            },
          ],
          next: null,
        },
      });
    }
    if (
      path === `/api/repos/team/project/commits/${lifecycle.head}/check-runs`
    ) {
      expect(url.searchParams.get("limit")).toBe("50");
      return route.fulfill({
        json: {
          sha: lifecycle.head,
          items: [
            {
              id: 7,
              head_sha: lifecycle.head,
              name: "ci/test",
              status: "completed",
              conclusion: "success",
              details_url: "https://ci.example.test/runs/7",
              output_title: "All tests passed",
              author: "CI service",
              version: 3,
              started_at: 1_700_000_020_000,
              completed_at: 1_700_000_040_000,
              created_at: 1_700_000_010_000,
              updated_at: 1_700_000_040_000,
            },
          ],
          next: null,
        },
      });
    }
    if (
      path === `/api/repos/team/project/commits/${lifecycle.head}/check-runs/7`
    )
      return route.fulfill({
        json: {
          id: 7,
          head_sha: lifecycle.head,
          name: "ci/test",
          status: "completed",
          conclusion: "success",
          details_url: "https://ci.example.test/runs/7",
          output_title: "All tests passed",
          author: "CI service",
          version: 3,
          started_at: 1_700_000_020_000,
          completed_at: 1_700_000_040_000,
          created_at: 1_700_000_010_000,
          updated_at: 1_700_000_040_000,
          output: {
            title: "All tests passed",
            summary: "The **required test suite** passed.",
            text: "No failures were reported.",
            annotations: [
              {
                path: "src/lib.rs",
                start_line: 42,
                end_line: 44,
                level: "warning",
                title: "Slow assertion",
                message: "This assertion took longer than expected.",
              },
            ],
            steps: [
              {
                name: "Build and test",
                status: "completed",
                conclusion: "success",
                log: "44 passed; 0 failed\n<script>alert(1)</script>\n",
              },
            ],
          },
        },
      });
    if (path === "/api/repos/team/project/pulls") {
      if (request.method() === "POST") {
        const input = request.postDataJSON() as PullSubmission;
        pullSubmissions.push(input);
        expect(input.base_ref).toBe("refs/heads/main");
        expect(input.head_ref).toBe("refs/heads/feature/docs");
        expect(input.expected.base_oid).toBe(base);
        if (input.expected.head_oid !== lifecycle.head)
          return route.fulfill({
            status: 409,
            headers: { "X-Crab-Write-Outcome": "rejected" },
            json: {
              error: {
                code: "comparison_changed",
                message:
                  "A branch moved or was deleted. Review the updated comparison before creating the pull request",
              },
            },
          });
        created = input;
        return route.fulfill({ status: 201, json: pull() });
      }
      const query = url.searchParams.get("q")?.toLowerCase();
      const item = pull();
      const matches =
        !query ||
        [item.title, item.body].some((value) =>
          value.toLowerCase().includes(query),
        );
      return route.fulfill({
        json: {
          items: matches
            ? [
                {
                  ...item,
                  kind: "pull",
                  rollup: emptyPullRollup(
                    item.number,
                    lifecycle.branchesAvailable ? lifecycle.head : null,
                  ),
                  comment_count: comments.length,
                  reaction_count: 0,
                },
              ]
            : [],
          next: null,
          counts: {
            open: matches && item.state === "open" ? 1 : 0,
            closed: matches && item.state !== "open" ? 1 : 0,
            merged: matches && item.state === "merged" ? 1 : 0,
          },
          authored_by_me: false,
          assigned_to_me: false,
          review_requested_from_me: false,
          matching: matches ? 1 : 0,
          navigation: query
            ? { kind: "results" }
            : {
                kind: "state",
                selected: "open",
                open: "is:open",
                closed: "is:closed",
              },
        },
      });
    }
    if (path.includes("/reactions/")) {
      expect(request.method()).toBe("PUT");
      const target = path.split("/reactions/")[1];
      const summary = reactionStates.get(target);
      expect(summary).toBeDefined();
      const input = request.postDataJSON() as {
        kind: keyof ReturnType<typeof emptyReactions>["groups"];
        active: boolean;
      };
      summary!.groups[input.kind] = {
        count: input.active ? 1 : 0,
        reacted: input.active,
      };
      summary!.revision++;
      reactionWrites.push(target);
      return route.fulfill({ json: summary });
    }
    if (/\/pulls\/\d+\/state$/.test(path)) {
      const input = request.postDataJSON();
      lifecycle.state = input.state;
      const saved = input.body
        ? {
            number: comments.length + 1,
            author: author("Alice"),
            body: input.body,
            reactions: emptyReactions(),
            version: 1,
            created_at: Date.now(),
            updated_at: Date.now(),
            can_edit: true,
          }
        : null;
      if (saved) comments.push(saved);
      return route.fulfill({ json: { comment: saved } });
    }
    if (/\/pulls\/\d+$/.test(path)) {
      if (request.method() === "PATCH") {
        lifecycle.state = "closed";
        return route.fulfill({ json: pull() });
      }
      return route.fulfill({
        headers: { "Server-Timing": "handler;dur=12.5" },
        json: pull(),
      });
    }
    if (/\/pulls\/\d+\/comments$/.test(path)) {
      if (request.method() === "POST") {
        comments.push({
          number: 1,
          author: author("Alice"),
          body: "Verified in the browser.",
          reactions: reactions("pulls/2/comments/1"),
          version: 1,
          created_at: 1_700_000_100_000,
          updated_at: 1_700_000_100_000,
          can_edit: true,
        });
        return route.fulfill({ status: 201, json: comments[0] });
      }
      return route.fulfill({ json: { items: comments, next: null } });
    }
    if (
      request.method() === "GET" &&
      /\/pulls\/\d+\/pending-review$/.test(path)
    ) {
      await route.fulfill({ json: { version: null, comments: [] } });
      return;
    }
    if (/\/pulls\/\d+\/threads\/navigation$/.test(path)) {
      const current = threads.filter(
        (thread) => !thread.outdated && !thread.vanished,
      );
      const outdated = threads.filter(
        (thread) => thread.outdated || thread.vanished,
      );
      const open = current.filter((thread) => !thread.resolved);
      const around = Number(
        url.searchParams.get("around") ?? Number.MAX_SAFE_INTEGER,
      );
      const nearby = threads
        .filter((thread) => !thread.resolved)
        .map((thread) => Number(thread.number))
        .sort((a, b) => a - b);
      const next = nearby.find((number) => number > around) ?? null;
      return route.fulfill({
        json: {
          base_oid: mergeBase,
          head_oid: lifecycle.head,
          summary: {
            open: open.length,
            resolved: current.length - open.length,
            outdated: outdated.length,
            outdated_unresolved: outdated.filter((thread) => !thread.resolved)
              .length,
            previous:
              nearby.reverse().find((number) => number < around) ?? null,
            next,
          },
        },
      });
    }
    if (/\/pulls\/\d+\/threads$/.test(path)) {
      if (request.method() === "POST") {
        const input = request.postDataJSON();
        const thread = {
          number: threads.length + 1,
          reactions: reactions(`pulls/2/threads/${threads.length + 1}`),
          pull: 2,
          path: "README.md",
          path_hex: input.path_hex,
          side: input.side,
          start_line: input.start_line,
          end_line: input.end_line,
          author: author("Alice"),
          body: input.body,
          suggested_text: input.suggested_text,
          base_oid: input.base_oid,
          head_oid: input.head_oid,
          old_blob_oid: "c".repeat(40),
          new_blob_oid: "d".repeat(40),
          resolved: false,
          outdated: false,
          vanished: false,
          resolver: null,
          current: true,
          version: 1,
          created_at: 1_700_000_070_000,
          updated_at: 1_700_000_070_000,
          can_edit: true,
          can_reply: true,
          can_resolve: true,
        };
        threads.push(thread);
        return route.fulfill({ status: 201, json: thread });
      }
      const outdated = url.searchParams.get("outdated") === "true";
      const resolved = url.searchParams.get("resolved");
      return route.fulfill({
        json: {
          items: threads.filter(
            (thread) =>
              Boolean(thread.outdated) === outdated &&
              (resolved === null || String(thread.resolved) === resolved),
          ),
          next: null,
        },
      });
    }
    if (/\/pulls\/\d+\/threads\/\d+\/replies$/.test(path)) {
      if (request.method() === "POST") {
        const input = request.postDataJSON();
        const reply = {
          number: replies.length + 1,
          reactions: reactions(
            `pulls/2/threads/${Number(path.match(/threads\/(\d+)\/replies$/)?.[1])}/replies/${replies.length + 1}`,
          ),
          pull: 2,
          thread: Number(path.match(/threads\/(\d+)\/replies$/)?.[1] ?? 1),
          author: author("Alice"),
          body: input.body,
          version: 1,
          created_at: 1_700_000_080_000,
          updated_at: 1_700_000_080_000,
          can_edit: true,
        };
        replies.push(reply);
        return route.fulfill({ status: 201, json: reply });
      }
      const thread = Number(path.match(/threads\/(\d+)\/replies$/)?.[1] ?? 1);
      return route.fulfill({
        json: {
          items: replies.filter((reply) => reply.thread === thread),
          next: null,
        },
      });
    }
    if (/\/pulls\/\d+\/threads\/\d+$/.test(path)) {
      const number = Number(path.match(/threads\/(\d+)$/)?.[1] ?? 1);
      const thread = threads.find((item) => item.number === number);
      if (!thread) return route.fulfill({ status: 404 });
      if (request.method() === "PATCH") {
        const input = request.postDataJSON();
        if (typeof input.resolved === "boolean")
          thread.resolved = input.resolved;
        thread.version = Number(thread.version) + 1;
        return route.fulfill({ json: thread });
      }
      return route.fulfill({ json: thread });
    }
    if (/\/pulls\/\d+\/reviews$/.test(path)) {
      if (request.method() === "POST") {
        const input = request.postDataJSON();
        if (input.commit_oid !== lifecycle.head)
          return route.fulfill({
            status: 409,
            json: {
              error: {
                code: "conflict",
                message:
                  "The pull request head changed. Reload the comparison.",
              },
            },
          });
        checkState = "success";
        reviews.push({
          number: 1,
          author: author("Bob"),
          body: input.body,
          reactions: reactions("pulls/2/reviews/1"),
          state: input.state,
          commit_oid: lifecycle.head,
          current: lifecycle.branchesAvailable,
          version: 1,
          created_at: 1_700_000_050_000,
          updated_at: 1_700_000_050_000,
          can_edit: true,
        });
        return route.fulfill({ status: 201, json: reviews[0] });
      }
      return route.fulfill({
        json: {
          head_oid: lifecycle.branchesAvailable ? lifecycle.head : null,
          items: reviews.map((review) => ({
            ...review,
            current: lifecycle.branchesAvailable,
          })),
          next: null,
        },
      });
    }
    if (/\/pulls\/\d+\/merge$/.test(path)) {
      const input = request.postDataJSON();
      if (!mergePending) {
        mergePending = true;
        mergeRequest = input.request_id;
        mergeMethod = input.method;
        mergeMessage = input.message;
        expect(input.method).toBe("merge_commit");
        expect(input.message).toBe("Merge pull request #2 from feature/docs");
        return route.fulfill({
          status: 503,
          json: {
            error: {
              message:
                "The merge may have completed. Reload the pull request before retrying the same submission",
            },
          },
        });
      }
      expect(input.request_id).toBe(mergeRequest);
      mergePending = false;
      lifecycle.state = "merged";
      return route.fulfill({ json: pull() });
    }
    return route.fulfill({
      status: 404,
      json: { error: { message: "Fixture route unavailable" } },
    });
  });

  return {
    react,
    reactionWrites,
    lifecycle,
    pull,
    pullSubmissions,
    mergeBase,
    threads,
  };
}
