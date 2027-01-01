import { chooseSelectOption } from "./select";
import { expect, test, type Page, type Route } from "@playwright/test";
import type { FilePreview } from "@/lib/contracts";
import { tableFromArrays, tableToIPC } from "apache-arrow";
import { strToU8, zipSync } from "fflate";
import { parquetWriteBuffer } from "hyparquet-writer";
import initSqlJs from "sql.js";
import { emptyIssueTemplates, sampleWav } from "./fixtures";
import { mkdir, readFile, writeFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { createServer } from "node:http";
import {
  expectNoAccessibilityViolations,
  selectDarkTheme,
  selectTheme,
} from "./accessibility";
import { openRecovery, recoveryChip } from "./recovery";

const oid = "a".repeat(40);
const pathOid = "b".repeat(40);
const pathParent = "c".repeat(40);
const addedPathOid = "d".repeat(40);
const readme =
  "# Team project\n\nBrowse the [source entry](src/index.ts) without cloning.\n\n" +
  "![Architecture](docs/architecture.png) ![Vector](docs/vector.svg) " +
  "![Build status](https://status.example/build.svg)\n\n" +
  '```typescript\nconst project: string = "Crab";\n```\n';
const rustSource = `pub struct Crab;

impl Crab {
    pub fn open(&self) {}
}

pub fn serve(crab: &Crab) {
    crab.open();
}
`;
const typescriptSource = `interface Repository {
  open(): void;
}

export function browse(repository: Repository) {
  repository.open();
}
`;
const additionalSymbolSources = {
  "src/navigation.rs": [
    `// ${"A wide source line with horizontal scrolling. ".repeat(12)}`,
    ...Array.from({ length: 80 }, (_, index) => `// Before ${index}`),
    "pub fn navigate() {}",
    ...Array.from({ length: 80 }, (_, index) => `// After ${index}`),
  ].join("\n"),
  "src/main.py": `class Repository:
    def open(self):
        return None

def browse(repository):
    repository.open()
`,
  "cmd/crab/main.go": `package main

type Repository struct{}

func (Repository) Open() {}

func Browse(repository Repository) { repository.Open() }
`,
  "src/Repository.java": `class Repository {
  void open() {}
}

class Browser {
  void browse(Repository repository) { repository.open(); }
}
`,
  "src/repository.c": `struct Repository { int open; };

void browse(struct Repository *repository) {}
`,
  "src/repository.cpp": `class Repository {
 public:
  void open() {}
};

void browse(Repository& repository) { repository.open(); }
`,
} as const;
const pathHex = (path: string) =>
  Array.from(new TextEncoder().encode(path), (byte) =>
    byte.toString(16).padStart(2, "0"),
  ).join("");

function pdfBytes(text: string) {
  const stream = `BT /F1 20 Tf 72 720 Td (${text}) Tj ET`;
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
    `<< /Length ${Buffer.byteLength(stream)} >>\nstream\n${stream}\nendstream`,
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
  ];
  return pdfObjects(objects);
}

function pdfObjects(objects: string[]) {
  let value = "%PDF-1.4\n";
  const offsets = [0];
  for (const [index, object] of objects.entries()) {
    offsets.push(Buffer.byteLength(value));
    value += `${index + 1} 0 obj\n${object}\nendobj\n`;
  }
  const xref = Buffer.byteLength(value);
  value += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  value += offsets
    .slice(1)
    .map((offset) => `${String(offset).padStart(10, "0")} 00000 n \n`)
    .join("");
  value += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return strToU8(value);
}

async function routePreviewFiles(
  page: Page,
  files: Record<
    string,
    {
      text: string | null;
      bytes: Uint8Array;
      size?: number;
      storage?: "CrabPointer" | "LfsPointer";
    }
  >,
) {
  await page.route(
    "**/api/repos/team/project/file-preview?*",
    async (route) => {
      const path = new URL(route.request().url()).searchParams.get("path_hex");
      const file = Object.entries(files).find(
        ([name]) => pathHex(name) === path,
      )?.[1];
      if (!file) return route.fallback();
      const size = file.size ?? file.bytes.byteLength;
      let preview: FilePreview["preview"];
      if (size > 1024 * 1024) preview = { state: "omitted_size" };
      else if (file.bytes.includes(0)) preview = { state: "binary" };
      else {
        try {
          preview = {
            state: "inline",
            text: new TextDecoder("utf-8", { fatal: true }).decode(file.bytes),
          };
        } catch {
          preview = { state: "unsupported_encoding" };
        }
      }
      if (preview.state === "inline" && file.text !== null)
        expect(preview.text).toBe(file.text);
      return route.fulfill({
        json: {
          oid,
          size,
          stored_size: file.storage ? size : undefined,
          mode: "100644",
          classification: file.storage ?? "OrdinaryGit",
          preview,
          commit: oid,
          generation: 1,
        } satisfies FilePreview,
      });
    },
  );
  await page.route(
    /\/api\/repos\/team\/project\/(?:blob|crab-content|lfs-content)\?/,
    async (route) => {
      const address = new URL(route.request().url());
      const path = address.searchParams.get("path_hex");
      const file = Object.entries(files).find(
        ([name]) => pathHex(name) === path,
      )?.[1];
      if (!file) return route.fallback();
      const kind =
        file.storage === "CrabPointer"
          ? "crab-content"
          : file.storage === "LfsPointer"
            ? "lfs-content"
            : "blob";
      if (address.pathname !== `/api/repos/team/project/${kind}`)
        return route.fallback();
      const range = route.request().headers()["range"];
      if (range) {
        const match = /^bytes=(\d+)-(\d*)$/.exec(range);
        if (!match) return route.fulfill({ status: 416 });
        const start = Number(match[1]);
        const end = Math.min(
          match[2] ? Number(match[2]) + 1 : file.bytes.byteLength,
          file.bytes.byteLength,
        );
        return route.fulfill({
          status: 206,
          body: Buffer.from(file.bytes.slice(start, end)),
          contentType: "application/octet-stream",
          headers: {
            "accept-ranges": "bytes",
            "content-range": `bytes ${start}-${end - 1}/${file.bytes.byteLength}`,
          },
        });
      }
      return route.fulfill({
        body:
          route.request().method() === "HEAD"
            ? undefined
            : Buffer.from(file.bytes),
        contentType: "application/octet-stream",
        headers: {
          "accept-ranges": "bytes",
          "content-length": String(file.bytes.byteLength),
        },
      });
    },
  );
}

test.beforeEach(async ({ page }) => routeRepository(page));

async function routeRepository(page: Page) {
  let created = false;
  let createdBranch: string | null = null;
  let createdBranchHead = oid;
  let deleted = false;
  let currentHead = oid;
  let currentReadme = readme;
  let currentReadmeOid = oid;
  let uploadedFiles: string[] = [];
  let protectionVersion = 0;
  let archiveVersion = 0;
  let archived = false;
  let protectionRules: Array<{
    branch: string;
    required_approvals: number;
    required_checks: string[];
  }> = [];
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (
      url.pathname === "/api/repos/team/project/star" &&
      route.request().method() === "GET"
    )
      return route.fulfill({ json: { count: 0, starred: false, version: 0 } });
    if (url.pathname === "/api/repos/team/project/issues/templates")
      return route.fulfill({ json: emptyIssueTemplates });
    if (
      url.pathname.startsWith("/api/repos/team/project/") &&
      !["GET", "HEAD"].includes(route.request().method())
    )
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        "00000000-0000-4000-8000-000000000099",
      );
    if (url.pathname === "/api/session")
      return route.fulfill({
        json: { authenticated: true, mode: "local", user: null, csrf: null },
      });
    if (url.pathname === "/api/repos")
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              ...(page.url().includes("scenario=huggingface") && {
                huggingface_endpoint: "https://hub.crab.example",
                visibility: page.url().includes("scenario=huggingface-public")
                  ? "public"
                  : "private",
              }),
              access: "write",
              can_admin: true,
              archive_version: archiveVersion,
              archived,
              protection_version: protectionVersion,
              protected_branches: page.url().includes("scenario=protected")
                ? [
                    {
                      branch: "main",
                      required_approvals: 1,
                      required_checks: [],
                    },
                  ]
                : protectionRules,
            },
          ],
        },
      });
    if (url.pathname.endsWith("/settings/archive")) {
      expect(route.request().method()).toBe("PUT");
      const body = route.request().postDataJSON() as {
        expected_version: number;
        archived: boolean;
        repository: string;
      };
      if (body.expected_version !== archiveVersion)
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "settings_changed",
              message: "Repository settings changed; reload before saving",
            },
          },
        });
      expect(body.repository).toBe("team/project");
      archiveVersion += 1;
      archived = body.archived;
      return route.fulfill({ json: { version: archiveVersion, archived } });
    }
    if (url.pathname.endsWith("/settings/branch-protections")) {
      expect(route.request().method()).toBe("PUT");
      const body = route.request().postDataJSON() as {
        expected_version: number;
        rules: typeof protectionRules;
      };
      if (body.expected_version !== protectionVersion)
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "settings_changed",
              message:
                "Branch protection settings changed; reload before saving",
            },
          },
        });
      protectionVersion += 1;
      protectionRules = body.rules;
      return route.fulfill({
        json: { version: protectionVersion, rules: protectionRules },
      });
    }
    if (url.pathname.endsWith("/uploads")) {
      const body = route.request().postDataJSON() as {
        request_id: string;
        branch: string;
        expected_head: string;
        files: { path_hex: string; content_base64: string }[];
        message: string;
      };
      expect(route.request().method()).toBe("POST");
      expect(body).toEqual({
        request_id: expect.any(String),
        branch: "refs/heads/main",
        expected_head: oid,
        files: [
          {
            path_hex: pathHex("notes.txt"),
            content_base64: "YWxwaGEK",
          },
          {
            path_hex: pathHex("raw.bin"),
            content_base64: "AP8KgA==",
          },
        ],
        message: "Upload repository files",
      });
      uploadedFiles = ["notes.txt", "raw.bin"];
      currentHead = "2".repeat(40);
      return route.fulfill({
        status: 201,
        json: {
          request_id: body.request_id,
          repository_id: "00000000-0000-4000-8000-000000000099",
          branch: "refs/heads/main",
          commit: currentHead,
          paths_hex: body.files.map((file) => file.path_hex),
        },
      });
    }
    if (url.pathname.endsWith("/contents")) {
      const body = route.request().postDataJSON() as {
        request_id: string;
        branch: string;
        expected_head: string;
        new_branch?: string;
        expected_blob?: string;
        path_hex: string;
        content?: string;
        message: string;
      };
      const method = route.request().method();
      if (body.new_branch) {
        expect(method).toBe("PATCH");
        expect(body).toEqual({
          request_id: expect.any(String),
          branch: "refs/heads/main",
          expected_head: oid,
          new_branch: "docs/readme-review",
          expected_blob: oid,
          path_hex: pathHex("README.md"),
          content: "# Proposed in Crab\n",
          message: "Propose README update",
        });
        createdBranch = `refs/heads/${body.new_branch}`;
        createdBranchHead = "3".repeat(40);
        return route.fulfill({
          status: 200,
          json: {
            request_id: body.request_id,
            repository_id: "00000000-0000-4000-8000-000000000099",
            branch: createdBranch,
            commit: createdBranchHead,
            path_hex: body.path_hex,
          },
        });
      }
      if (method === "POST") {
        expect(body).toEqual({
          request_id: expect.any(String),
          branch: "refs/heads/main",
          expected_head: oid,
          path_hex: pathHex("NEW.md"),
          content: "Created from Crab\n",
          message: "Create NEW.md",
        });
        created = true;
      } else if (method === "PATCH") {
        expect(body).toEqual({
          request_id: expect.any(String),
          branch: "refs/heads/main",
          expected_head: oid,
          expected_blob: oid,
          path_hex: pathHex("README.md"),
          content: "# Edited in Crab\n",
          message: "Update README",
        });
        currentHead = "e".repeat(40);
        currentReadmeOid = "f".repeat(40);
        currentReadme = body.content ?? "";
      } else {
        expect(method).toBe("DELETE");
        expect(body).toEqual({
          request_id: expect.any(String),
          branch: "refs/heads/main",
          expected_head: "e".repeat(40),
          expected_blob: "f".repeat(40),
          path_hex: pathHex("README.md"),
          message: "Delete README",
        });
        currentHead = "1".repeat(40);
        deleted = true;
      }
      return route.fulfill({
        status: method === "POST" ? 201 : 200,
        json: {
          request_id: body.request_id,
          repository_id: "00000000-0000-4000-8000-000000000099",
          branch: "refs/heads/main",
          commit: currentHead,
          path_hex: body.path_hex,
        },
      });
    }
    if (url.pathname.endsWith("/branches")) {
      const body = route.request().postDataJSON() as {
        name: string;
        source_oid: string;
      };
      expect(route.request().method()).toBe("POST");
      if (body.name === "existing")
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "branch_exists",
              message: "A branch with this name already exists",
            },
          },
        });
      createdBranch = `refs/heads/${body.name}`;
      createdBranchHead = body.source_oid;
      return route.fulfill({
        status: 201,
        json: { branch: createdBranch, commit: body.source_oid },
      });
    }
    if (url.pathname.endsWith("/refs"))
      return route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: currentHead },
          refs: [
            { name: "refs/heads/main", oid: currentHead },
            ...(createdBranch
              ? [{ name: createdBranch, oid: createdBranchHead }]
              : []),
          ],
          generation: 1,
        },
      });
    if (url.pathname.endsWith("/commit")) {
      if (
        route.request().headers()["x-test-latest-commit"] === "fail-once" &&
        url.searchParams.get("path_hex") === pathHex("src/index.ts")
      )
        return route.fulfill({
          status: 422,
          json: {
            error: {
              message: "This request exceeds the repository read budget",
            },
          },
        });
      return route.fulfill({
        json: {
          oid: url.searchParams.has("path_hex") ? pathOid : oid,
          tree: "b".repeat(40),
          parents: [],
          author: "Alice",
          author_seconds: 1_700_000_000,
          message: url.searchParams.has("path_hex")
            ? "Update this path"
            : "Make the repository easier to browse",
        },
      });
    }
    if (url.pathname.endsWith("/commits"))
      return route.fulfill({
        json: (() => {
          const pathHistory = url.searchParams.has("path_hex");
          const added = url.searchParams.get("cursor") === "older-path";
          return {
            items: [
              {
                oid: pathHistory ? (added ? addedPathOid : pathOid) : oid,
                tree: "b".repeat(40),
                parents: pathHistory && !added ? [pathParent] : [],
                author: "Alice",
                author_seconds: 1_700_000_000,
                message: pathHistory
                  ? added
                    ? "Add this path"
                    : "Update this path"
                  : "Make the repository easier to browse",
                change_kind: pathHistory
                  ? added
                    ? "Added"
                    : "Modified"
                  : undefined,
              },
            ],
            next: pathHistory && !added ? "older-path" : null,
            commit: oid,
          };
        })(),
      });
    if (url.pathname.endsWith("/search")) {
      const query = url.searchParams.get("q")?.toLowerCase() ?? "";
      return route.fulfill({
        json: {
          items: [
            ...(!deleted ? ["README.md"] : []),
            "src/index.ts",
            ...(created ? ["NEW.md"] : []),
          ]
            .filter((path) => path.toLowerCase().includes(query))
            .map((path) => ({
              path,
              path_hex: pathHex(path),
              kind: "Blob",
              oid,
              mode: "100644",
            })),
          commit: currentHead,
          truncated: false,
        },
      });
    }
    if (
      url.pathname.endsWith("/tree") ||
      url.pathname.endsWith("/tree-attribution")
    )
      return route.fulfill({
        json: {
          ...(url.pathname.endsWith("/tree-attribution")
            ? { state: "ready" }
            : {}),
          items: (url.searchParams.get("path_hex") === pathHex("src")
            ? [["src/index.ts", "Blob"]]
            : url.searchParams.get("path_hex")
              ? []
              : [
                  ["zeta.txt", "Blob"],
                  ...(!deleted ? [["README.md", "Blob"]] : []),
                  ["Beta", "Tree"],
                  ["file10.txt", "Blob"],
                  ["src", "Tree"],
                  ["alpha", "Tree"],
                  ["file2.txt", "Blob"],
                  ...(created ? [["NEW.md", "Blob"]] : []),
                  ...uploadedFiles.map((path) => [path, "Blob"]),
                ]
          ).map(([path, kind]) => ({
            path,
            path_hex: pathHex(path),
            kind,
            oid,
            mode: kind === "Tree" ? "040000" : "100644",
            ...(url.pathname.endsWith("/tree-attribution")
              ? {
                  last_commit: {
                    oid,
                    author: "Alice",
                    author_seconds: 1_700_000_000,
                    message: `Update ${path}`,
                  },
                }
              : {}),
          })),
          next: null,
          commit: oid,
          generation: 1,
          directory_oid: oid,
        },
      });
    if (url.pathname.endsWith("/file-codeowners"))
      return route.fulfill({
        json: {
          commit: url.searchParams.get("rev"),
          path_hex: url.searchParams.get("path_hex"),
          source: null,
        },
      });
    if (url.pathname.endsWith("/file-preview")) {
      const requestedPath = url.searchParams.get("path_hex");
      const additionalSymbolSource = Object.entries(
        additionalSymbolSources,
      ).find(([path]) => requestedPath === pathHex(path))?.[1];
      const text =
        requestedPath === pathHex("README.md")
          ? currentReadme
          : requestedPath === pathHex("src/lib.rs")
            ? rustSource
            : requestedPath === pathHex("src/symbols.ts")
              ? typescriptSource
              : (additionalSymbolSource ?? "Hello, team!");
      return route.fulfill({
        json: {
          oid:
            url.searchParams.get("path_hex") === pathHex("README.md")
              ? currentReadmeOid
              : oid,
          size: text.length,
          mode: "100644",
          classification: "OrdinaryGit",
          preview: { state: "inline", text },
          commit: oid,
          generation: 1,
        } satisfies FilePreview,
      });
    }
    if (url.pathname.endsWith("/blame"))
      return route.fulfill({
        json: {
          ranges: [
            {
              start: 1,
              lines: 2,
              commit: {
                oid: "1".repeat(40),
                tree: "2".repeat(40),
                parents: [],
                author: "Alice",
                author_seconds: 1_690_000_000,
                message: "Start the project documentation",
              },
            },
            {
              start: 3,
              lines: 3,
              commit: {
                oid: "3".repeat(40),
                tree: "4".repeat(40),
                parents: ["1".repeat(40)],
                author: "Bob",
                author_seconds: 1_700_000_000,
                message: "Explain repository navigation",
              },
            },
          ],
        },
      });
    if (url.pathname.endsWith("/changes"))
      return route.fulfill({
        json: {
          base: url.searchParams.get("merge_base") ? currentHead : null,
          base_tip: url.searchParams.get("merge_base")
            ? currentHead
            : undefined,
          commit: url.searchParams.get("merge_base") ? createdBranchHead : oid,
          changes: [
            {
              path: "src/index.ts",
              path_hex: pathHex("src/index.ts"),
              kind: "Modified",
              old: {
                path: "src/index.ts",
                path_hex: pathHex("src/index.ts"),
                kind: "Blob",
                oid: "1".repeat(40),
                mode: "100644",
              },
              new: {
                path: "src/index.ts",
                path_hex: pathHex("src/index.ts"),
                kind: "Blob",
                oid: "2".repeat(40),
                mode: "100644",
              },
            },
            {
              path: "src/lib/new.ts",
              path_hex: pathHex("src/lib/new.ts"),
              kind: "Added",
              old: null,
              new: {
                path: "src/lib/new.ts",
                path_hex: pathHex("src/lib/new.ts"),
                kind: "Blob",
                oid: "3".repeat(40),
                mode: "100644",
              },
            },
            {
              path: "docs/old.md",
              path_hex: pathHex("docs/old.md"),
              kind: "Deleted",
              old: {
                path: "docs/old.md",
                path_hex: pathHex("docs/old.md"),
                kind: "Blob",
                oid: "4".repeat(40),
                mode: "100644",
              },
              new: null,
            },
          ],
        },
      });
    if (url.pathname.endsWith("/diff")) {
      const path = ["src/index.ts", "src/lib/new.ts", "docs/old.md"].find(
        (candidate) => pathHex(candidate) === url.searchParams.get("path_hex"),
      );
      if (!path) throw new Error("Unexpected changed-file fixture path");
      const added = path === "src/lib/new.ts";
      const deleted = path === "docs/old.md";
      return route.fulfill({
        json: {
          base: null,
          commit: oid,
          path,
          old: added
            ? null
            : {
                oid: "5".repeat(40),
                size: 12,
                mode: "100644",
                classification: "OrdinaryGit",
                text: deleted
                  ? "# Old docs\n\nRendered **markdown**.\n"
                  : "Old content\n",
              },
          new: deleted
            ? null
            : {
                oid: "6".repeat(40),
                size: 12,
                mode: "100644",
                classification: "OrdinaryGit",
                text: "New content\n",
              },
        },
      });
    }
    if (url.pathname.endsWith("/issues"))
      return route.fulfill({
        json: {
          items: [
            {
              kind: "issue",
              number: url.searchParams.get("q") === "is:closed" ? 43 : 42,
              comment_count: 0,
              reaction_count: 0,
              author: { name: "Alice", profile: null },
              body: null,
              title: "Keep object storage reads bounded",
              closed_at:
                url.searchParams.get("q") === "is:closed"
                  ? 1700000001000
                  : null,
              state:
                url.searchParams.get("q") === "is:closed" ? "closed" : "open",
              labels: [
                {
                  id: 1,
                  name: "kind/bug",
                  color: "d1242f",
                  description: "Something is not working",
                  version: 1,
                  created_at: 1_700_000_000_000,
                  updated_at: 1_700_000_000_000,
                },
              ],
              assignees: [
                {
                  id: "00000000-0000-4000-8000-000000000001",
                  name: "Alice",
                  profile: null,
                },
              ],
              version: 1,
              created_at: 1_700_000_000_000,
              updated_at: 1_700_000_000_000,
              can_edit: true,
              can_label: true,
              can_assign: true,
            },
          ],
          next: null,
          counts: {
            open: 1,
            closed: 1,
            merged: 0,
          },
          authored_by_me: false,
          assigned_to_me: false,
          review_requested_from_me: false,
          matching: 1,
          navigation: {
            kind: "state",
            selected:
              url.searchParams.get("q") === "is:closed" ? "closed" : "open",
            open: "is:open",
            closed: "is:closed",
          },
        },
      });
    return route.fulfill({
      status: 404,
      json: { error: { message: "Fixture route unavailable" } },
    });
  });
}

test("repository tabs resume the file and issue filter until reselected", async ({
  page,
}) => {
  const file = `/team/project/blob/${oid}/src/index.ts#L7`;
  await page.goto(file);
  const tabs = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  const code = tabs.getByRole("link", { name: "Code", exact: true });
  const issues = tabs.getByRole("link", { name: "Issues" });
  await issues.click();
  await page.getByRole("link", { name: /^Closed \d+$/ }).click();
  await expect(page).toHaveURL(/q=is%3Aclosed/);
  const filtered = page.url();
  await expect(tabs.getByRole("link", { name: "Datasets" })).toHaveAttribute(
    "href",
    `/team/project/datasets/${oid}`,
  );
  await code.click();
  await expect(page).toHaveURL(file);
  await issues.click();
  await expect(page).toHaveURL(filtered);
  await issues.click();
  await expect(page).toHaveURL("/team/project/issues");
  await page.goBack();
  await expect(page).toHaveURL(filtered);
  await code.click();
  await code.click();
  await expect(page).toHaveURL("/team/project");
});

test("repository tabs keep data selections separate and skip creation forms", async ({
  page,
}) => {
  const selection =
    "/team/project/datasets/main?config=default&split=train&panel=profile";
  await page.goto(selection);
  const tabs = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  await tabs.getByRole("link", { name: "Tables" }).click();
  await expect(page).toHaveURL("/team/project/tables/main");
  await tabs.getByRole("link", { name: "Datasets" }).click();
  await expect(page).toHaveURL(selection);
  await page.goto("/team/project/issues/new");
  await tabs.getByRole("link", { name: "Code" }).click();
  await expect(tabs.getByRole("link", { name: "Issues" })).toHaveAttribute(
    "href",
    "/team/project/issues",
  );
  await expect(tabs.getByRole("link", { name: "Datasets" })).toHaveAttribute(
    "href",
    "/team/project/datasets/main",
  );
});

test("native Actions shares the repository sidebar preference and keeps mobile navigation independent", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({ json: { runs: [], next: null } }),
  );
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        workflows: [
          "ci.yml",
          ...Array.from(
            { length: 24 },
            (_, index) => "build-" + index + ".yml",
          ),
        ].map((name) => ({
          path: ".github/workflows/" + name,
          diagnostic: null,
        })),
        dispatch_forms: {},
      },
    }),
  );
  await page.goto("/team/project/issues");
  const collapse = page.getByRole("button", { name: "Collapse sidebar" });
  await collapse.press("Enter");
  await page.goto("/team/project/actions");
  const sidebar = page.getByRole("complementary", {
    name: "Actions navigation",
  });
  await expect(sidebar).toHaveCSS("width", "56px");
  const ci = sidebar.getByRole("button", { name: "ci.yml" });
  await ci.hover();
  await expect(page.getByRole("tooltip")).toHaveText("ci.yml");
  await page.setViewportSize({ width: 390, height: 800 });
  const menu = sidebar.getByRole("button", { name: "Actions navigation" });
  await expect(ci).toBeHidden();
  await menu.click();
  await ci.press("Escape");
  await expect(menu).toBeFocused();
  await menu.click();
  await ci.click();
  await expect(menu).toHaveText("ci.yml");
  await expect(ci).toBeHidden();
  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(sidebar).toHaveCSS("width", "56px");
  await page.getByRole("button", { name: "Expand sidebar" }).click();
  await expect(sidebar).toHaveCSS("width", "256px");
  await expect(ci).toHaveAttribute("aria-pressed", "true");
  await sidebar.getByRole("link", { name: "Caches" }).focus();
  await expect(collapse).toBeInViewport({ ratio: 1 });
  await expect(sidebar.getByRole("link", { name: "Caches" })).toBeInViewport();
  await sidebar.getByRole("searchbox").fill("ci.");
  await expect(sidebar.getByRole("button", { name: /build-/ })).toHaveCount(0);
  await expect(ci).toBeVisible();
});

test("native Actions previews typed inputs, preserves defaults and rejects missing or invalid values", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/build.yaml";
  const broken = ".github/workflows/broken.yml";
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({ json: { runs: [], next: null } }),
  );
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        workflows: [path, broken, ".github/workflows/push.yml"].map((path) => ({
          path,
          diagnostic: null,
        })),
        dispatch_forms: {
          [path]: {
            inputs: {
              runner: {
                type: "choice",
                required: true,
                options: ["ubuntu-latest", "ubuntu-24.04"],
              },
              channel: {
                type: "choice",
                required: true,
                options: ["", "beta"],
              },
              lint: { type: "boolean", default: true },
              copies: { type: "number", default: "1" },
              label: {
                type: "string",
                description: "Name for this build",
                default: "Draft",
              },
              use_default: { type: "number", default: "9007199254740993" },
            },
          },
          [broken]: { invalid: "invalid workflow input default" },
        },
      },
    }),
  );
  const bodies: unknown[] = [];
  await page.route(base + "/workflows/build.yaml/*", (route) => {
    bodies.push(route.request().postDataJSON());
    return route.fulfill({
      json: { matched: true, commit: oid, jobs: [], plan_digest: null },
    });
  });
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/team/project/actions");
  await page.getByRole("button", { name: "Actions navigation" }).click();
  await page.getByRole("button", { name: "build.yaml", exact: true }).click();
  await page.getByRole("button", { name: "Run workflow options" }).click();
  const preview = page.getByRole("button", { name: "Preview jobs" });
  await expect(page.getByLabel("label", { exact: true })).toHaveValue("Draft");
  await expect(page.getByText("Name for this build")).toBeVisible();
  await expect(page.getByLabel("lint", { exact: true })).toHaveText("true");
  await expect(page.getByLabel("copies", { exact: true })).toHaveValue("1");
  await expect(page.getByLabel("use_default")).toHaveValue("9007199254740993");
  await page.getByRole("button", { name: "Run workflow", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Enter a value for runner",
  );
  await chooseSelectOption(page.getByLabel(/^runner/), "ubuntu-24.04");
  const channel = page.getByLabel(/^channel/);
  await expect(channel).toHaveText("Select a value");
  await preview.click();
  await expect(page.getByRole("alert")).toContainText(
    "Enter a value for channel",
  );
  await chooseSelectOption(channel, "");
  await expect(channel).toHaveText("(empty)");
  for (const invalid of ["9007199254740993", "1e-400"]) {
    await page.getByLabel("copies", { exact: true }).fill(invalid);
    await preview.click();
    await expect(page.getByRole("alert")).toContainText(
      "valid number for copies",
    );
  }
  expect(bodies).toEqual([]);
  await page.getByLabel("copies", { exact: true }).fill("-1.5");
  await chooseSelectOption(page.getByLabel("lint", { exact: true }), "false");
  await page.getByLabel("label", { exact: true }).fill("  release  ");
  await preview.click();
  await expect(page.getByRole("region", { name: "Job preview" })).toBeVisible();
  expect(bodies).toEqual([
    {
      event: "workflow_dispatch",
      inputs: {
        runner: "ubuntu-24.04",
        channel: "",
        copies: -1.5,
        lint: false,
        label: "  release  ",
      },
    },
  ]);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Actions navigation" }).click();
  await page.getByRole("button", { name: "build.yaml", exact: true }).click();
  await page.getByRole("button", { name: "Actions navigation" }).click();
  await page.getByRole("button", { name: "broken.yml", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText(
    "invalid workflow input default",
  );
  await page.getByRole("button", { name: "Actions navigation" }).click();
  await page.getByRole("button", { name: "push.yml", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Run workflow", exact: true }),
  ).toHaveCount(0);
});

test("native Actions retries the same submission and shows job logs and cancellation", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97033";
  const path = ".github/workflows/build.yml";
  const run = {
    key: { run: id, attempt: 1 },
    path,
    commit: oid,
    queued_ms: 1730000000000,
    trigger: "push",
    reference: "refs/heads/main",
  };
  const base = "**/api/repos/team/project/actions";
  let cancelled = false;
  const submissions: string[] = [];
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: submissions.length
        ? { commit: pathOid, workflows: [], dispatch_forms: {} }
        : {
            commit: oid,
            workflows: [{ path, diagnostic: null }],
            dispatch_forms: {
              [path]: { inputs: { lint: { type: "boolean" } } },
            },
          },
    }),
  );
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({
      json: {
        runs: [
          {
            ...run,
            id,
            status: cancelled ? "cancelled" : "queued",
            execution_enabled: true,
          },
        ],
        next: null,
      },
    }),
  );
  await page.route(base + "/workflows/build.yml/plan?*", (route) => {
    const body = route.request().postDataJSON();
    if (body.event === "push") {
      expect(body).toEqual({
        event: "push",
        branch: "release/v2",
        changed_paths: ["docs/notes", " docs/space "],
      });
      return route.fulfill({
        json: { commit: oid, matched: false, plan_digest: null, jobs: [] },
      });
    }
    if (body.event === "tag") {
      expect(body).toEqual({ event: "tag", tag: "v1.0.0" });
    } else if (body.event === "schedule") {
      expect(body).toEqual({ event: "schedule" });
    } else if (body.event === "merge_group") {
      expect(body).toEqual({ event: "merge_group", base: "main" });
    } else if (body.event === "pull_request") {
      expect(body).toEqual({
        event: "pull_request",
        base: "main",
        activity: "synchronize",
        changed_paths: ["src/main.rs"],
      });
    } else {
      expect(body).toEqual({
        event: "workflow_dispatch",
        inputs: { lint: true },
      });
    }
    return route.fulfill({
      json: {
        commit: oid,
        matched: true,
        times: body.event === "schedule" ? ["30 5 * * 1-5"] : [],
        plan_digest: "a".repeat(64),
        jobs: [
          { id: "build[0]", runner: "ubuntu-24.04", needs: [] },
          { id: "test", runner: "ubuntu-latest", needs: ["build[0]"] },
        ],
      },
    });
  });
  await page.route(base + "/workflows/build.yml/dispatch?*", (route) => {
    const request = route.request();
    expect(request.method()).toBe("POST");
    expect(request.headers()["x-crab-repository-id"]).toBe(
      "00000000-0000-4000-8000-000000000099",
    );
    const body = request.postDataJSON();
    expect(body.expected_commit).toBe(oid);
    expect(body.inputs).toEqual({ lint: true });
    submissions.push(body.submission_id);
    if (submissions.length === 1) return route.abort();
    return route.fulfill({
      status: 202,
      json: {
        run: {
          ...run,
          event: submissions.length === 2 ? id : body.submission_id,
          key: {
            repository: "00000000-0000-4000-8000-000000000099",
            run: id,
            attempt: 1,
          },
        },
      },
    });
  });
  await page.route(base + "/runs/" + id + "?*", (route) =>
    route.fulfill({
      json: {
        run,
        execution_enabled: true,
        status: cancelled ? "cancelled" : "queued",
        executor_jobs: cancelled ? [] : ["build[0]"],
        jobs: [
          {
            id: "build[0]",
            runner: "ubuntu-24.04",
            needs: [],
            state: cancelled ? "cancelled" : "queued",
          },
          {
            id: "test",
            runner: "ubuntu-latest",
            needs: ["build[0]"],
            state: cancelled ? "cancelled" : "blocked",
          },
        ],
      },
    }),
  );
  await page.route(base + "/runs/" + id + "/jobs/*/logs?*", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith("/test/logs"))
      return route.fulfill({ status: 404 });
    expect(decodeURIComponent(url.pathname)).toContain("/build[0]/logs");
    const cursor = Number(url.searchParams.get("cursor"));
    if (cursor === 2)
      return route.fulfill({
        status: 403,
        json: { error: { message: "Log access revoked" } },
      });
    return route.fulfill({
      json: {
        cursor,
        next: cursor + 1,
        complete: false,
        eof: false,
        step: {
          index: 1,
          part: cursor,
          partial: true,
          stdout: { lines: [cursor ? "build ready" : "[redacted]"] },
          stderr: { lines: [] },
        },
      },
    });
  });
  await page.route(base + "/runs/" + id + "/cancel?*", (route) => {
    expect(route.request().method()).toBe("POST");
    cancelled = true;
    return route.fulfill({ status: 202 });
  });
  await page.goto("/team/project");
  await page.getByRole("link", { name: "Actions", exact: true }).click();
  await expect(page.getByRole("link", { name: /build.yml/ })).toBeVisible();
  await page.getByRole("button", { name: "build.yml", exact: true }).click();
  await page.getByRole("button", { name: "Run workflow options" }).click();
  await chooseSelectOption(page.getByLabel("lint", { exact: true }), "true");
  await expect(page.getByText("Push", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Preview jobs" }).click();
  const preview = page.getByRole("region", { name: "Job preview" });
  await expect(
    preview.getByText("Preview only. No run was submitted."),
  ).toBeVisible();
  await expect(preview.getByText("Needs build[0]")).toBeVisible();
  await preview.getByText("Plan digest").click();
  await expect(preview.getByText("a".repeat(64))).toBeVisible();
  await chooseSelectOption(page.getByLabel("lint", { exact: true }), "false");
  await expect(preview).toHaveCount(0);
  const event = page.getByLabel("Workflow event");
  await page.setViewportSize({ width: 320, height: 800 });
  await chooseSelectOption(event, "push");
  await expect(
    page.getByRole("button", { name: "Run workflow", exact: true }),
  ).toHaveCount(0);
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(page.getByText("Enter a branch name.")).toBeVisible();
  await page.getByLabel("Pushed branch").fill("release/v2");
  const paths = page.getByLabel("Changed paths");
  await paths.fill("docs/file\n".repeat(301));
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(page.getByText(/up to 300 changed paths/)).toBeVisible();
  await page.getByLabel("Changed paths").fill("docs/notes\n docs/space \n");
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(preview.getByText(/does not match/)).toBeVisible();
  await expect(preview.getByText("Plan digest")).toHaveCount(0);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await chooseSelectOption(event, "pull_request");
  await expect(preview).toHaveCount(0);
  await page.getByLabel("Base branch").fill("main");
  await chooseSelectOption(
    page.getByLabel("Pull request activity"),
    "synchronize",
  );
  await page.getByLabel("Changed paths").fill("src/main.rs");
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(preview.getByText("Needs build[0]")).toBeVisible();
  await chooseSelectOption(event, "merge_group");
  await expect(preview).toHaveCount(0);
  await expect(page.getByLabel("Changed paths")).toHaveCount(0);
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(preview.getByText("Plan digest")).toBeVisible();
  await page.setViewportSize({ width: 1280, height: 720 });
  await chooseSelectOption(event, "tag");
  await expect(page.getByLabel("Changed paths")).toHaveCount(0);
  await page.getByLabel("Pushed tag").fill("v1.0.0");
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(preview.getByText("Plan digest")).toBeVisible();
  await chooseSelectOption(event, "schedule");
  await expect(page.getByLabel("Base branch")).toHaveCount(0);
  await expect(page.getByLabel("Changed paths")).toHaveCount(0);
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(preview.getByText("30 5 * * 1-5")).toBeVisible();
  await chooseSelectOption(event, "workflow_dispatch");
  await expect(preview).toHaveCount(0);
  expect(submissions).toHaveLength(0);
  await chooseSelectOption(page.getByLabel("lint", { exact: true }), "true");
  await page.getByRole("button", { name: "Run workflow", exact: true }).click();
  await expect(event).toBeDisabled();
  await expect(
    page.getByRole("button", { name: "Retry submission" }),
  ).toBeEnabled();
  await page.reload();
  await expect(page.getByLabel("Workflow inputs (JSON)")).toHaveValue(
    '{"lint":true}',
  );
  await expect(event).toBeDisabled();
  expect(submissions).toHaveLength(1);
  await page.getByRole("button", { name: "Retry submission" }).click();
  await expect(page.getByRole("alert")).toContainText("Submission unconfirmed");
  await page.getByRole("button", { name: "Retry submission" }).click();
  await expect(page).toHaveURL("/team/project/actions/runs/" + id);
  expect(submissions).toEqual([
    expect.any(String),
    submissions[0],
    submissions[0],
  ]);
  await expect(page.getByText("Needs build[0]")).toBeVisible();
  const graph = page.getByRole("navigation", { name: "Job dependencies" });
  await graph.getByRole("button", { name: "test", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "test · ubuntu-latest" }),
  ).toBeFocused();
  await expect(page.getByText("[redacted]")).toHaveCount(0);
  await graph.getByRole("button", { name: "build[0]", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "build[0] · ubuntu-24.04" }),
  ).toBeFocused();
  await expect(page.getByText("[redacted]")).toBeVisible();
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await expect(page.getByText("build ready")).toBeVisible();
  await page.getByRole("button", { name: "Follow output" }).click();
  await expect(page.getByRole("alert")).toContainText("Log access revoked");
  await expect(page.getByText("build ready")).toHaveCount(0);
  await page.getByRole("button", { name: "Cancel run" }).click();
  await expect(
    page.getByText("cancelled", { exact: true }).first(),
  ).toBeVisible();
  await page.getByRole("link", { name: "All workflow runs" }).click();
  await expect(
    page.getByText("Add a YAML workflow", { exact: false }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Retry submission" }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("link", { name: /build.yml.*cancelled/ }),
  ).toBeVisible();
  const refused = "01941d40-a8b2-74ee-b639-8d0671d97034";
  await page.route(base + "/runs/" + refused + "?*", (route) =>
    route.fulfill({
      json: {
        run: { ...run, push: { previous: null } },
        status: "check_limit",
        execution_enabled: false,
      },
    }),
  );
  await page.goto("/team/project/actions/runs/" + refused);
  await expect(page.getByText(/already has 100 checks/)).toBeVisible();
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
  const merge = "01941d40-a8b2-74ee-b639-8d0671d97035";
  await page.route(base + "/runs/" + merge + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          ...run,
          reference: "refs/pull/7/merge",
          push: null,
          pull: {
            number: 7,
            base_oid: "a".repeat(40),
            head_oid: "b".repeat(40),
          },
        },
        status: "success",
        execution_enabled: true,
        jobs: [],
      },
    }),
  );
  await page.goto("/team/project/actions/runs/" + merge);
  await expect(
    page.getByRole("link", { name: "Pull request #7" }),
  ).toHaveAttribute("href", "/team/project/pull/7");
  await expect(
    page.getByText(/Merge of base aaaaaaaa and head bbbbbbbb/),
  ).toBeVisible();
  await expect(page.getByText("refs/pull/7/merge")).toBeVisible();
  await expect(page.getByRole("button", { name: "Cancel run" })).toHaveCount(0);
});

test("native Actions checks a lost submission without sending the workflow again", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/build.yml";
  const key = {
    repository: "00000000-0000-4000-8000-000000000099",
    run: "01941d40-a8b2-74ee-b639-8d0671d97033",
    attempt: 1,
  };
  const posts: string[] = [];
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: posts.length
        ? { workflows: [], dispatch_forms: {} }
        : {
            commit: oid,
            workflows: [{ path, diagnostic: null }],
            dispatch_forms: { [path]: { inputs: {} } },
          },
    }),
  );
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({ json: { runs: [], next: null } }),
  );
  await page.route(base + "/workflows/build.yml/dispatch?*", (route) => {
    posts.push(route.request().postDataJSON().submission_id);
    return route.abort();
  });
  await page.goto("/team/project/actions");
  await page.getByRole("button", { name: "build.yml", exact: true }).click();
  await page.getByRole("button", { name: "Run workflow options" }).click();
  await page.getByRole("button", { name: "Run workflow", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Submission unconfirmed");
  const check = page.getByRole("button", { name: "Check submission" });
  await expect(check).toHaveCount(0);
  let checks = 0;
  await page.route(base + "/submissions/" + posts[0] + "?*", (route) => {
    expect(route.request().method()).toBe("GET");
    checks++;
    if (checks === 1) return route.fulfill({ status: 404 });
    return route.fulfill({
      json: { submission_id: checks === 2 ? key.run : posts[0], key },
    });
  });
  await page.route(base + "/runs/" + key.run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key,
          path,
          reference: "refs/heads/main",
          commit: oid,
          queued_ms: 1730000000000,
        },
        status: "success",
        execution_enabled: false,
      },
    }),
  );
  await page.evaluate(() => sessionStorage.clear());
  await page.setViewportSize({ width: 320, height: 800 });
  await page.reload();
  await expect(check).toBeVisible();
  expect(checks).toBe(0);
  await check.click();
  await expect(page.getByRole("alert")).toContainText("No receipt yet");
  await check.click();
  await expect(page.getByRole("alert")).toContainText("Could not verify");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
  await page.reload();
  await check.click();
  await expect(page).toHaveURL("/team/project/actions/runs/" + key.run);
  await page.getByRole("link", { name: "All workflow runs" }).click();
  await expect(
    page.getByText("Add a YAML workflow", { exact: false }),
  ).toBeVisible();
  await expect(check).toHaveCount(0);
  expect(checks).toBe(3);
  expect(posts).toHaveLength(1);
});

test("native Actions requires a saved request and explicit confirmation to forget an uncertain reply", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/build.yml";
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        workflows: [{ path, diagnostic: null }],
        dispatch_forms: { [path]: { inputs: {} } },
      },
    }),
  );
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({ json: { runs: [], next: null } }),
  );
  const submissions: string[] = [];
  await page.route(base + "/workflows/build.yml/dispatch?*", (route) => {
    submissions.push(route.request().postDataJSON().submission_id);
    if (submissions.length === 1) return route.fulfill({ status: 503 });
    if (submissions.length === 2) return route.fulfill({ status: 409 });
    return route.fulfill({
      status: 422,
      json: {
        path,
        reason: "Missing input",
        remediation: "Enter a branch name.",
      },
    });
  });
  await page.goto("/team/project/actions");
  await page.getByRole("button", { name: "build.yml", exact: true }).click();
  await page.getByRole("button", { name: "Run workflow options" }).click();
  await page.evaluate(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("crab.actions.submissions")) {
        Storage.prototype.setItem = original;
        throw new DOMException("full", "QuotaExceededError");
      }
      return original.call(this, key, value);
    };
  });
  const start = page.getByRole("button", { name: "Run workflow", exact: true });
  await start.click();
  await expect(page.getByRole("alert")).toContainText("No request sent");
  expect(submissions).toHaveLength(0);
  await start.click();
  await expect(page.getByRole("alert")).toContainText("HTTP 503");
  await page.getByRole("button", { name: "Retry submission" }).click();
  await expect(page.getByRole("alert")).toContainText("branch changed");
  const forget = page.getByRole("button", { name: "Forget submission" });
  page.once("dialog", (dialog) => dialog.dismiss());
  await forget.click();
  await expect(forget).toBeVisible();
  page.once("dialog", (dialog) => dialog.accept());
  await forget.click();
  await start.click();
  await expect(page.getByRole("alert")).toContainText("Missing input");
  await expect(start).toBeEnabled();
  expect(submissions).toEqual([
    expect.any(String),
    submissions[0],
    expect.not.stringMatching(submissions[0]),
  ]);
});

test("native Actions retries one rerun and separates logs and controls by attempt", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const run = "**/api/repos/team/project/actions/runs/" + id;
  let current = 1;
  let cancelled = false;
  const submissions: string[] = [];
  await page.route(run + "?*", (route) => {
    const attempt = Number(
      new URL(route.request().url()).searchParams.get("attempt") ?? current,
    );
    const status =
      attempt === 1 ? "failure" : cancelled ? "cancelled" : "queued";
    return route.fulfill({
      json: {
        run: {
          key: { run: id, attempt },
          path: ".github/workflows/ci.yml",
          reference: "refs/heads/main",
          commit: oid,
          queued_ms: Date.now(),
          source_expires_ms: Date.now() + 3600000,
        },
        status,
        source: "retained",
        execution_enabled: true,
        jobs: [
          { id: "build", runner: "ubuntu-latest", needs: [], state: status },
        ],
      },
    });
  });
  await page.route(run + "/jobs/build/logs?*", (route) => {
    const query = new URL(route.request().url()).searchParams;
    expect(query.get("cursor")).toBe("0");
    return route.fulfill({
      json: {
        cursor: 0,
        next: 1,
        complete: true,
        eof: true,
        step: {
          index: 0,
          part: 0,
          partial: false,
          stdout: { lines: ["output " + query.get("attempt")] },
          stderr: { lines: [] },
        },
      },
    });
  });
  await page.route(run + "/rerun?*", (route) => {
    expect(route.request().method()).toBe("POST");
    const data = route.request().postDataJSON();
    expect(data).toEqual({
      submission_id: expect.any(String),
      expected_attempt: 1,
    });
    submissions.push(data.submission_id);
    if (submissions.length === 1) return route.abort();
    current = 2;
    return route.fulfill({
      status: 202,
      json: {
        run: {
          key: {
            repository: "00000000-0000-4000-8000-000000000099",
            run: id,
            attempt: 2,
          },
        },
      },
    });
  });
  await page.route(run + "/cancel?*", (route) => {
    expect(new URL(route.request().url()).searchParams.get("attempt")).toBe(
      "2",
    );
    cancelled = true;
    return route.fulfill({ status: 202 });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await expect(page.getByText("output 1")).toBeVisible();
  const rerun = page.getByRole("button", { name: "Re-run jobs" });
  await rerun.click();
  await expect(page.getByRole("alert")).toContainText("Rerun unconfirmed");
  await page.reload();
  await expect(page.getByText("output 1")).toBeVisible();
  await rerun.click();
  await expect(page.getByText("output 2")).toBeVisible();
  expect(submissions).toEqual([expect.any(String), submissions[0]]);
  await expect(page.getByText("output 1")).toHaveCount(0);
  await page.getByRole("button", { name: "Attempt 2", exact: true }).click();
  await page
    .getByRole("menuitemradio", { name: "Attempt 1", exact: true })
    .click();
  await expect(page.getByText("output 1")).toBeVisible();
  await expect(rerun).toHaveCount(0);
  await page.getByRole("button", { name: "Latest attempt" }).click();
  await page.getByRole("button", { name: "Cancel run" }).click();
  await expect(
    page.getByText("cancelled", { exact: true }).first(),
  ).toBeVisible();
});

test("native Actions downloads an artifact from the displayed run", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const artifact = "01941d40-a8b2-74ee-b639-8d0671d97037";
  const run = "**/api/repos/team/project/actions/runs/" + id;
  await page.route(run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run: id, attempt: 1 },
          path: ".github/workflows/ci.yml",
          reference: "refs/heads/main",
          commit: oid,
          queued_ms: Date.now(),
        },
        status: "success",
        execution_enabled: true,
        artifacts: [
          {
            id: artifact,
            name: "test-report",
            bytes: 2048,
            sha256: "a".repeat(64),
            expires_ms: Date.now() + 86400000,
          },
        ],
      },
    }),
  );
  let expired = false;
  await page.route(run + "/artifacts/" + artifact + "*", (route) =>
    expired
      ? route.fulfill({ status: 404, json: {} })
      : route.fulfill({
          contentType: "application/zip",
          body: Buffer.alloc(2048),
        }),
  );
  await page.setViewportSize({ width: 375, height: 760 });
  await page.goto("/team/project/actions/runs/" + id);
  const files = page.getByRole("region", { name: "Artifacts" });
  await expect(files.getByText("sha256:" + "a".repeat(64))).toBeVisible();
  await expect(files.getByText(/2 KB · Expires/)).toBeVisible();
  expect(await files.evaluate((el) => el.scrollWidth - el.clientWidth)).toBe(0);
  const incoming = page.waitForEvent("download");
  const button = files.getByRole("button", {
    name: "Download test-report.zip",
  });
  await button.click();
  const download = await incoming;
  expect(download.suggestedFilename()).toBe("test-report.zip");
  expect(await download.failure()).toBeNull();
  expired = true;
  await button.click();
  await expect(files.getByRole("alert")).toContainText(
    "Could not download test-report",
  );
  await expect(
    page.getByRole("button", { name: "New issue for workflow run" }),
  ).toBeVisible();
  await files
    .getByRole("button", { name: "New issue for test-report" })
    .click();
  const description = page.getByRole("textbox", { name: "Add a description" });
  await expect(description).toHaveValue(
    new RegExp("/actions/runs/" + id + "[?]attempt=1"),
  );
  expect(await description.inputValue()).toContain("a".repeat(64));
});

test("native Actions waits for the first log, follows new parts and stops at expiry", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const run = "**/api/repos/team/project/actions/runs/" + id;
  let retired = false;
  const cursors: number[] = [];
  await page.route(run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run: id, attempt: 1 },
          path: ".github/workflows/ci.yml",
          reference: "refs/heads/main",
          commit: oid,
          queued_ms: Date.now(),
        },
        status: retired ? "success" : "queued",
        execution_enabled: true,
        executor_jobs: retired ? [] : ["lint"],
        jobs: [
          {
            id: "lint",
            state: retired ? "success" : "queued",
            runner: "ubuntu-latest",
            needs: [],
          },
        ],
      },
    }),
  );
  await page.route(run + "/jobs/lint/logs?*", (route) => {
    const cursor = Number(
      new URL(route.request().url()).searchParams.get("cursor"),
    );
    cursors.push(cursor);
    if (cursors.length <= 2) return route.fulfill({ status: 404, json: {} });
    if (retired)
      return route.fulfill({
        json: { expired: true, purged: true, complete: true },
      });
    const waiting = cursor === 1 && cursors.filter((c) => c === 1).length <= 2;
    return route.fulfill({
      json: {
        cursor,
        next: waiting ? cursor : cursor + 1,
        complete: cursor === 1 && !waiting,
        eof: cursor === 1 && !waiting,
        step: waiting
          ? null
          : {
              index: 0,
              part: cursor,
              partial: cursor === 0,
              exit: cursor ? 0 : null,
              stdout: { lines: [cursor ? "lint passed" : "[redacted]"] },
              stderr: { lines: [] },
            },
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await expect(page.getByText("Waiting for the first log page…")).toBeVisible();
  await expect(page.getByText("[redacted]")).toBeVisible({ timeout: 10000 });
  await page.getByRole("button", { name: "Follow output" }).click();
  await expect.poll(() => cursors).toEqual([0, 0, 0, 1]);
  await expect(page.getByText("[redacted]")).toBeVisible();
  await page.getByRole("button", { name: "Pause", exact: true }).click();
  await expect(page.getByText("[redacted]")).toBeVisible();
  await page.getByRole("button", { name: "Follow output" }).click();
  await expect(page.getByText("lint passed")).toBeVisible();
  await expect(page.getByText("Step 1 · Part 2 · Exit 0")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Next", exact: true }),
  ).toBeDisabled();
  expect(cursors).toEqual([0, 0, 0, 1, 0, 1, 1]);
  retired = true;
  await expect(page.getByText("These logs have expired.")).toBeVisible();
  await expect(page.getByText("lint passed")).toHaveCount(0);
  expect(cursors).toEqual([0, 0, 0, 1, 0, 1, 1, 1]);
});

test("a running step shows its lines before its log page is complete", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97034";
  const run = "**/api/repos/team/project/actions/runs/" + id;
  const stream = (lines: string[]) => ({
    bytes: 1,
    lines,
    times_ms: lines.map((_, index) => index + 1),
  });
  const step = (index: number, lines: string[], exit: number | null) => ({
    index,
    part: 0,
    partial: false,
    exit,
    recorded_ms: 1,
    stdout: stream(lines),
    stderr: stream([]),
  });
  // Each entry answers one read. The last one stays.
  const compiling = {
    step: null,
    open: { ...step(0, ["compiling"], null), label: "Build" },
  };
  const linking = {
    step: null,
    open: { ...step(0, ["compiling", "linking"], null), label: "Build" },
  };
  const built = { step: step(0, ["compiling", "linking"], 0), open: null };
  const testing = {
    step: null,
    open: { ...step(1, ["12 tests"], null), label: "Test" },
  };
  const answers = { "0": [compiling, linking, built], "1": [testing] };
  let active = true;
  await page.route(run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run: id, attempt: 1 },
          path: ".github/workflows/ci.yml",
          reference: "refs/heads/main",
          commit: oid,
          queued_ms: Date.now(),
        },
        status: active ? "queued" : "cancelled",
        execution_enabled: true,
        executor_jobs: active ? ["build"] : [],
        jobs: [
          {
            id: "build",
            state: active ? "queued" : "cancelled",
            runner: "ubuntu-latest",
            needs: [],
          },
        ],
      },
    }),
  );
  await page.route(run + "/jobs/build/logs?*", (route) => {
    const cursor = new URL(route.request().url()).searchParams.get("cursor") as
      | "0"
      | "1";
    const queue = answers[cursor];
    const answer = queue.length > 1 ? queue.shift()! : queue[0];
    return route.fulfill({
      json: {
        cursor: Number(cursor),
        next: Number(cursor) + (answer.step ? 1 : 0),
        complete: false,
        eof: false,
        steps: cursor === "1" || answer.step ? [[0, 0]] : [],
        labels: cursor === "1" || answer.step ? ["Build"] : [],
        ...answer,
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await expect(page.getByText("Step 1 · Part 1 · Running")).toBeVisible();
  await expect(page.getByText("Build", { exact: true })).toBeVisible();
  await expect(page.getByText("compiling", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Next", exact: true }),
  ).toBeDisabled();
  await page.getByRole("button", { name: "Follow output" }).click();
  // Every read of an unfinished page adds its new lines.
  await expect(page.getByText("linking", { exact: true })).toBeVisible({
    timeout: 10000,
  });
  // A reader who follows the output moves on with the job.
  await expect(page.getByText("Step 2 · Part 1 · Running")).toBeVisible({
    timeout: 10000,
  });
  await expect(page.getByText("12 tests", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("button", { name: /Build Step 1/ }),
  ).toBeVisible();
  // A job that ends early keeps the lines of its last page.
  active = false;
  await expect(
    page.getByText("The job stopped before all output was collected."),
  ).toBeVisible({ timeout: 20000 });
  await expect(page.getByText("12 tests", { exact: true })).toBeVisible();
  await expect(
    page.getByText("Step 2 · Part 1", { exact: true }),
  ).toBeVisible();
});

test("all repository tabs fit a phone and arrow keys only move focus", async ({
  page,
}) => {
  await page.setViewportSize({ width: 320, height: 800 });
  await page.goto("/team/project/issues");
  const tabs = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  const issues = tabs.getByRole("link", { name: "Issues" });
  await issues.focus();
  await page.keyboard.press("End");
  await expect(tabs.getByRole("link", { name: "Settings" })).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await expect(tabs.getByRole("link", { name: "Code" })).toBeFocused();
  await page.keyboard.press("ArrowRight");
  await page.keyboard.press("ArrowRight");
  await expect(tabs.getByRole("link", { name: "Pulls" })).toBeFocused();
  await expect(issues).toHaveAttribute("aria-current", "page");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL("/team/project/pulls");
  await page.evaluate(() => document.fonts.ready);
  expect(await tabs.evaluate((nav) => nav.scrollWidth - nav.clientWidth)).toBe(
    0,
  );
});

test("open items keep file controls, change presentation in place and close with the keyboard", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/src/index.ts#L7");
  const items = page.getByRole("navigation", { name: "Open items" });
  const code = page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Code" });
  await page
    .getByRole("button", { name: "Close file tree", exact: true })
    .click();
  await code.click();
  await page
    .getByRole("region", { name: "Folders and files" })
    .getByRole("link", { name: "README.md", exact: true })
    .click();
  await page.getByRole("button", { name: "Blame", exact: true }).click();
  await expect(items.getByRole("link")).toHaveCount(2);
  const readme = items.getByRole("link", { name: "Switch to README.md" });
  await readme.focus();
  await page.keyboard.press("ArrowLeft");
  await expect(
    items.getByRole("link", { name: "Switch to index.ts" }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL("/team/project/blob/main/src/index.ts#L7");
  await expect(
    page.getByRole("button", { name: "Open file tree", exact: true }),
  ).toBeVisible();
  await items.getByRole("button", { name: "List open items (2)" }).click();
  await page.getByRole("menuitem", { name: /README.md/ }).click();
  await expect(page).toHaveURL("/team/project/blame/main/README.md");
  await readme.press("Delete");
  await expect(page).toHaveURL("/team/project/blob/main/src/index.ts#L7");
  await expect(items.getByRole("link")).toBeFocused();
  await items.getByRole("button", { name: "Close index.ts" }).click();
  await expect(items).toHaveCount(0);
  await expect(page).toHaveURL("/team/project");
  await page.goBack();
  await expect(items.getByRole("link")).toHaveCount(1);
});

async function openThreeFiles(page: Page) {
  await page.goto("/team/project/blob/main/src/navigation.rs");
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Code" })
    .click();
  await page
    .getByRole("region", { name: "Folders and files" })
    .getByRole("link", { name: "README.md", exact: true })
    .click();
  await page.getByRole("link", { name: "source entry" }).click();
  await expect(page.locator(".file-source-code")).toBeVisible();
  return page.getByRole("navigation", { name: "Open items" });
}

test("tab dragging restores order, pins and the active file without reading background files", async ({
  page,
}) => {
  const rail = await openThreeFiles(page);
  const tab = (name: string) =>
    rail.getByRole("link", { name: `Switch to ${name}` });
  const reads: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.endsWith("/file-preview")) reads.push(url.href);
  });
  await tab("navigation.rs").dragTo(tab("index.ts"));
  await expect(rail.getByRole("link")).toHaveText([
    "README.md",
    "index.ts",
    "navigation.rs",
  ]);
  await tab("navigation.rs").click({ button: "right" });
  await page.getByRole("menuitem", { name: "Pin tab", exact: true }).click();
  await tab("index.ts").dragTo(tab("README.md"));
  await tab("navigation.rs").dragTo(tab("README.md"));
  const order = ["navigation.rs", "index.ts", "README.md"];
  await expect(rail.getByRole("link")).toHaveText(order);
  await expect(tab("index.ts")).toHaveAttribute("aria-current", "page");
  expect(reads).toEqual([]);
  await page.reload();
  await expect(page.locator(".file-source-code")).toBeVisible();
  await expect(rail.getByRole("link")).toHaveText(order);
  await expect(tab("index.ts")).toHaveAttribute("aria-current", "page");
  await expect(
    rail.getByRole("button", { name: "Unpin navigation.rs" }),
  ).toBeVisible();
  expect(reads).toHaveLength(1);
  await tab("README.md").click();
  await expect(page.getByRole("link", { name: "source entry" })).toBeVisible();
  await rail.getByRole("button", { name: "Close index.ts" }).click();
  await page.reload();
  await expect(rail.getByRole("link")).toHaveText([
    "navigation.rs",
    "README.md",
  ]);
});

test("open items stay with their repository and sign-in across visits", async ({
  page,
}) => {
  const rail = await openThreeFiles(page);
  const home = "/team/project";
  const src = page.getByRole("treeitem", { name: "src", exact: true });
  await expect(src).toHaveAttribute("aria-expanded", "true");
  await page.route("**/api/repos?owner=team&name=second", (route) =>
    route.fulfill({
      json: {
        repositories: [
          {
            id: "00000000-0000-4000-8000-000000000100",
            owner: "team",
            name: "second",
            access: "read",
          },
        ],
      },
    }),
  );
  await page.goto("/team/second/blob/main/README.md");
  await expect(rail.getByRole("link")).toHaveText(["README.md"]);
  await expect(src).toHaveAttribute("aria-expanded", "false");
  await page.goto(home);
  await expect(rail.getByRole("link")).toHaveCount(3);
  await rail.getByRole("link", { name: "Switch to README.md" }).click();
  await expect(src).toHaveAttribute("aria-expanded", "true");
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "local",
        sign_in_id: "second-session",
        user: null,
        csrf: null,
      },
    }),
  );
  await page.goto(home + "/blob/main/README.md");
  await expect(rail.getByRole("link")).toHaveText(["README.md"]);
  await expect(src).toHaveAttribute("aria-expanded", "false");
});

test("open items keep working when session storage is blocked", async ({
  page,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, "sessionStorage", {
      get() {
        throw new DOMException("Blocked", "SecurityError");
      },
    });
  });
  const rail = await openThreeFiles(page);
  await rail
    .getByRole("link", { name: "Switch to index.ts" })
    .dragTo(rail.getByRole("link", { name: "Switch to navigation.rs" }));
  await expect(rail.getByRole("link")).toHaveText([
    "index.ts",
    "navigation.rs",
    "README.md",
  ]);
});

test("tab pinning and searching a background file leave the active file and its reads alone", async ({
  page,
}) => {
  const rail = await openThreeFiles(page);
  const reads: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.startsWith("/api/repos/")) reads.push(url.pathname);
  });
  const readme = rail.getByRole("link", { name: "Switch to README.md" });
  await readme.click({ button: "right" });
  await page.getByRole("menuitem", { name: "Pin tab", exact: true }).click();
  await expect(rail.getByRole("link")).toHaveText([
    "README.md",
    "navigation.rs",
    "index.ts",
  ]);
  await readme.click({ button: "middle" });
  await expect(rail.getByRole("link")).toHaveCount(3);
  await page.keyboard.press("Alt+Shift+o");
  const search = page.getByRole("searchbox", { name: "Search open tabs" });
  await expect(search).toBeFocused();
  await search.fill("no such file");
  await expect(page.getByText("No matching tabs")).toBeVisible();
  await search.fill("file MAIN src/nav");
  await expect(page.getByRole("menuitem")).toHaveCount(1);
  await expectNoAccessibilityViolations(page);
  await expect(page).toHaveURL("/team/project/blob/main/src/index.ts");
  expect(reads).toEqual([]);
  await search.press("Enter");
  await expect(page).toHaveURL("/team/project/blob/main/src/navigation.rs");
  await rail.getByRole("button", { name: "Unpin README.md" }).click();
  await readme.click({ button: "middle" });
  await expect(rail.getByRole("link")).toHaveText([
    "navigation.rs",
    "index.ts",
  ]);
});

for (const [direction, survivors] of [
  ["left", ["README.md", "index.ts"]],
  ["right", ["navigation.rs", "README.md"]],
] as const) {
  test(`tab actions close tabs to the ${direction} of the clicked file`, async ({
    page,
  }) => {
    const rail = await openThreeFiles(page);
    await rail
      .getByRole("link", { name: "Switch to README.md" })
      .click({ button: "right" });
    await page
      .getByRole("menuitem", {
        name: `Close tabs to the ${direction}`,
        exact: true,
      })
      .click();
    await expect(rail.getByRole("link")).toHaveText([...survivors]);
    await expect(rail.getByRole("link").last()).toHaveAttribute(
      "aria-current",
      "page",
    );
  });
}

test("tab menu preserves pins on group closes and clears section history on close all", async ({
  page,
}) => {
  const rail = await openThreeFiles(page);
  const actions = rail.getByRole("button", {
    name: "Tab actions",
    exact: true,
  });
  const menu = (name: string) =>
    page.getByRole("menuitem", { name, exact: true });
  await actions.click();
  await menu("Move tab left").click();
  await expect(rail.getByRole("link")).toHaveText([
    "navigation.rs",
    "index.ts",
    "README.md",
  ]);
  await actions.click();
  await menu("Pin tab").click();
  await rail
    .getByRole("link", { name: "Switch to README.md" })
    .press("Shift+F10");
  await menu("Close other tabs").click();
  await expect(rail.getByRole("link")).toHaveText(["index.ts", "README.md"]);
  await actions.click();
  await menu("Close unpinned tabs").click();
  await expect(rail.getByRole("link")).toHaveText(["index.ts"]);
  await actions.click();
  await expect(menu("Close tabs to the left")).toBeDisabled();
  await menu("Close all tabs").click();
  await expect(rail).toHaveCount(0);
  await expect(page).toHaveURL("/team/project");
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues" })
    .click();
  await expect(
    page
      .getByRole("navigation", { name: "Repository", exact: true })
      .getByRole("link", { name: "Code" }),
  ).toHaveAttribute("href", "/team/project");
});

test("open items restore a scrolled document when switching by keyboard", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/src/navigation.rs");
  await expect(
    page.locator('.file-source-code [data-line="82"]'),
  ).toBeAttached();
  const issues = page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues" });
  await issues.focus();
  await page.evaluate(() => window.scrollTo({ top: 315, behavior: "instant" }));
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL("/team/project/issues");
  await page.getByRole("link", { name: "Switch to navigation.rs" }).click();
  await expect(
    page.locator('.file-source-code [data-line="82"]'),
  ).toBeAttached();
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(315);
});

test("open items restore each file's vertical and horizontal position on demand after refresh", async ({
  page,
}) => {
  const text = ("long line ".repeat(40) + "\n").repeat(140);
  await routePreviewFiles(page, {
    "file2.txt": { text, bytes: strToU8(text) },
    "zeta.txt": { text, bytes: strToU8(text) },
  });
  const code = page.locator(".file-source-code [data-code]");
  const tree = (name: string) =>
    page.getByRole("treeitem", { name, exact: true });
  const tab = (name: string) =>
    page.getByRole("link", { name: `Switch to ${name}`, exact: true });
  const position = () =>
    code.evaluate((node) => [window.scrollY, node.scrollLeft]);
  async function scroll(top: number, left: number) {
    await expect(code).toBeVisible();
    await code.evaluate(
      (node, [y, x]) => {
        window.scrollTo({ top: y, behavior: "instant" });
        node.scrollLeft = x;
      },
      [top, left],
    );
    await expect.poll(position).toEqual([top, left]);
  }
  await page.goto("/team/project/blob/main/file2.txt");
  await scroll(632, 130);
  await tree("zeta.txt").click();
  await expect(tab("zeta.txt")).toHaveAttribute("aria-current", "page");
  await scroll(1493, 242);
  const reads: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname.endsWith("/file-preview"))
      reads.push(url.searchParams.get("path_hex") ?? "");
  });
  await page.reload();
  await expect.poll(position).toEqual([1493, 242]);
  expect(reads).toEqual([pathHex("zeta.txt")]);
  // Clicking the offscreen tab would scroll the document up to the strip.
  await tab("file2.txt").evaluate((node) =>
    node.focus({ preventScroll: true }),
  );
  await page.keyboard.press("Enter");
  await expect.poll(position).toEqual([632, 130]);
  await tree("zeta.txt").click();
  await expect.poll(position).toEqual([1493, 242]);
  await page.goto("/team/project/blob/main/file2.txt#L100");
  await expect(
    page.locator('.file-source-code [data-line="100"]'),
  ).toBeInViewport();
});

test("open items keep a background Markdown source position until the tab closes", async ({
  page,
}) => {
  const text = "# Project\n\n" + "A line of text.\n\n".repeat(100);
  await routePreviewFiles(page, {
    "README.md": { text, bytes: strToU8(text) },
  });
  await page.goto("/team/project/blob/main/README.md");
  await page.getByRole("button", { name: "Code", exact: true }).click();
  const source = page.locator('.file-source-code [data-line="100"]');
  await expect(source).toBeAttached();
  const issues = page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues" });
  await issues.focus();
  await page.evaluate(() => window.scrollTo({ top: 902, behavior: "instant" }));
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL("/team/project/issues");
  await page.reload();
  await page.getByRole("link", { name: "Switch to README.md" }).click();
  await expect(source).toBeAttached();
  await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(902);
  await page
    .getByRole("button", { name: "Close README.md", exact: true })
    .click();
  await expect(page).toHaveURL("/team/project");
  await page.goto("/team/project/blob/main/README.md");
  await expect(
    page.getByRole("button", { name: "Preview", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  expect(await page.evaluate(() => window.scrollY)).toBe(0);
});

test("tab actions let users cancel closing an edited file", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/README.md");
  await page
    .getByRole("button", { name: "Edit this file", exact: true })
    .click();
  const editor = page.getByLabel("File content");
  await expect(editor).toBeFocused();
  await editor.press("ControlOrMeta+a");
  await page.keyboard.insertText("Draft in progress");
  const close = page.getByRole("button", {
    name: "Close README.md",
    exact: true,
  });
  page.once("dialog", (dialog) => dialog.dismiss());
  await close.click();
  await expect(editor).toHaveText("Draft in progress");
  page.once("dialog", (dialog) => dialog.accept());
  await close.click();
  await expect(page).toHaveURL("/team/project");
  await expect(close).toHaveCount(0);
});

test("open items restore the file editor and its undo history without submitting", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/README.md");
  await page
    .getByRole("button", { name: "Edit this file", exact: true })
    .click();
  const editor = page.getByLabel("File content");
  await expect(editor).toBeFocused();
  const original = await editor.textContent();
  await editor.press("ControlOrMeta+a");
  await page.keyboard.insertText("Draft in progress");
  await page.getByLabel("Commit message").fill("Update instructions");
  const navigation = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  await navigation.getByRole("link", { name: "Issues" }).click();
  await expect(editor).toHaveCount(0);
  await page.getByRole("link", { name: "Switch to README.md" }).click();
  await expect(editor).toHaveText("Draft in progress");
  await expect(page.getByLabel("Commit message")).toHaveValue(
    "Update instructions",
  );
  await editor.press("ControlOrMeta+z");
  await expect(editor).toHaveText(original!);
});

test("open items restore dataset and table scroll offsets after refresh", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1000, height: 510 });
  await routePythonSplit(page, true);
  const address = { commit: oid, config: "default", split: "train" };
  await page.route("**/api/repos/team/project/datasets/index?*", (route) =>
    route.fulfill({
      json: { ...address, state: "ready", rows: 60, sharded: true },
    }),
  );
  let profileReady = Promise.resolve();
  await page.route(
    "**/api/repos/team/project/datasets/profile?*",
    async (route) => {
      await profileReady;
      await route.fulfill({
        json: {
          ...address,
          state: "ready",
          rows: 60,
          columns: [
            {
              name: "column_0",
              types: { string: 60 },
              nulls: 0,
              categories: [{ value: "sample", count: 60 }],
            },
          ],
        },
      });
    },
  );
  const row = Object.fromEntries(
    Array.from({ length: 12 }, (_, i) => [
      `column_${i}`,
      "long text ".repeat(4),
    ]),
  );
  await page.route("**/api/repos/team/project/datasets/rows?*", (route) =>
    route.fulfill({
      json: {
        ...address,
        rows: Array.from({ length: 60 }, (_, row_idx) => ({ row_idx, row })),
        next_offset: null,
        next_cursor: null,
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/tables",
    (route) =>
      route.fulfill({
        json: {
          connection: {
            warehouse: "team/project/main",
            reference: "refs/heads/main",
            region: "us-east-1",
          },
          commit: oid,
          namespaces: [],
          tables: ["events"],
          table: {
            name: "analytics.events",
            location: "s3://fixture--tables/events",
            format_version: 2,
            schema_id: 0,
            current_snapshot: null,
            snapshot_context: [],
            schema: {
              fields: [
                {
                  name: "long_column".repeat(20),
                  type: "long",
                  required: true,
                },
              ],
            },
            snapshots: [],
            snapshot_count: 0,
          },
        },
      }),
  );
  const grid = page.getByRole("region", { name: "Dataset table" });
  const schema = page.locator("[data-tab-scroll=schema]");
  const position = (node: Element) => [
    window.scrollY,
    node.scrollTop,
    node.scrollLeft,
  ];
  await page.goto("/team/project/datasets/main?config=default&split=train");
  const distribution = grid.getByRole("group", {
    name: "column_0 distribution across full split",
  });
  await expect(distribution).toBeVisible();
  await grid.evaluate((node) => {
    window.scrollTo({ top: 141, behavior: "instant" });
    node.scrollTop = 327;
    node.scrollLeft = 109;
  });
  await expect.poll(() => grid.evaluate(position)).toEqual([141, 327, 109]);
  await page.goto("/team/project/tables/main?namespace=analytics&table=events");
  await schema.evaluate((node) => {
    window.scrollTo({ top: 271, behavior: "instant" });
    node.scrollLeft = 153;
  });
  await expect.poll(() => schema.evaluate(position)).toEqual([271, 0, 153]);
  await page.reload();
  await expect.poll(() => schema.evaluate(position)).toEqual([271, 0, 153]);
  // Let rows paint before their sticky header grows to fit the profile.
  let release!: () => void;
  profileReady = new Promise<void>((resolve) => {
    release = resolve;
  });
  try {
    await page.getByRole("link", { name: "Switch to default / train" }).click();
    await expect.poll(() => grid.evaluate(position)).toEqual([141, 327, 109]);
  } finally {
    release();
  }
  await expect(distribution).toBeVisible();
  await expect.poll(() => grid.evaluate(position)).toEqual([141, 327, 109]);
});

test("open items isolate dataset split controls and dismiss the previous split menu", async ({
  page,
}) => {
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        card: null,
        splits: ["train", "validation"].map((split) => ({
          config: "default",
          split,
          files: [split + ".csv"],
          viewer: true,
        })),
      },
    }),
  );
  await page.goto(
    "/team/project/datasets/main?config=default&split=train&panel=profile",
  );
  const split = page.getByRole("combobox", { name: "Split", exact: true });
  await split.click();
  await page.getByRole("option", { name: "validation" }).click();
  await expect(split).toHaveText("validation");
  await expect(page.getByRole("listbox")).toHaveCount(0);
  const items = page.getByRole("navigation", { name: "Open items" });
  await items.getByRole("link", { name: "Switch to default / train" }).click();
  await expect(split).toHaveText("train");
  await expect(page.getByRole("listbox")).toHaveCount(0);
  await items
    .getByRole("button", { name: "Close default / validation" })
    .click();
  await expect(split).toHaveText("train");
  await expect(items.getByRole("link")).toHaveCount(1);
});

test("GitHub paths retain file context, pin permalinks, and restore browser history", async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid },
          unborn_head: null,
          generation: 1,
          refs: [
            { name: "refs/heads/main", oid },
            { name: "refs/heads/feature/x", oid },
          ],
        },
      }),
  );
  const catalogReads: string[] = [];
  page.on("request", (request) => {
    const url = new URL(request.url());
    if (url.pathname === "/api/repos") catalogReads.push(url.search);
  });
  await page.goto("/team/project");
  const navigation = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  await expect(navigation.getByRole("link")).toHaveText([
    "Code",
    "Issues",
    "Pull requests",
    "Actions",
    "Projects",
    "Datasets",
    "Tables",
    "Settings",
  ]);
  await expect(
    navigation.getByRole("link", { name: "Pull requests" }),
  ).toHaveAttribute("href", "/team/project/pulls");
  await expect(
    navigation.getByRole("link", { name: "Results", exact: true }),
  ).toHaveCount(0);
  await expect(
    navigation.getByRole("link", { name: "Projects", exact: true }),
  ).toHaveAttribute("href", "/team/project/projects");
  await expect(
    navigation.getByRole("link", { name: "Activity", exact: true }),
  ).toHaveCount(0);
  await expect(
    page
      .getByRole("complementary", { name: "About this repository" })
      .getByRole("link", { name: "Activity", exact: true }),
  ).toHaveAttribute("href", "/team/project/settings/activity");
  await page.getByRole("button", { name: "Add file", exact: true }).click();
  await page.getByRole("menuitem", { name: "Create new file" }).click();
  await expect(page).toHaveURL("/team/project/new/main");
  await page.goBack();
  await expect(
    page.getByRole("region", { name: "Folders and files" }),
  ).toBeVisible();
  await page
    .getByRole("region", { name: "Folders and files" })
    .getByRole("link", { name: "README.md", exact: true })
    .click();
  await expect(page).toHaveURL("/team/project/blob/main/README.md");
  await page.getByRole("button", { name: "Blame", exact: true }).click();
  await expect(page).toHaveURL("/team/project/blame/main/README.md");
  await page.reload();
  await expect(page.getByLabel("Blame commits")).toBeVisible();
  await page.keyboard.press("y");
  await expect(page).toHaveURL(`/team/project/blame/${oid}/README.md`);
  await expect(
    page.getByRole("button", {
      name: "Switch branches or tags, current aaaaaaa",
      exact: true,
    }),
  ).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL("/team/project/blame/main/README.md");
  await expect(page.getByLabel("Blame commits")).toBeVisible();
  await page
    .getByRole("button", {
      name: "Switch branches or tags, current main",
      exact: true,
    })
    .click();
  await page
    .getByRole("menuitemradio", { name: "feature/x", exact: true })
    .click();
  await expect(page).toHaveURL("/team/project/blame/feature%2Fx/README.md");
  await page.reload();
  await expect(page.getByLabel("Blame commits")).toBeVisible();
  expect(catalogReads.length).toBeGreaterThan(0);
  expect(
    catalogReads.every(
      (query) =>
        new URLSearchParams(query).get("owner") === "team" &&
        new URLSearchParams(query).get("name") === "project",
    ),
  ).toBe(true);
});

for (const path of [
  "/team/project/results",
  "/team/project/results?report=frozen-report",
  `/team/project?rev=main&path=${pathHex("README.md")}&kind=Blob#L3`,
  "/team/project?view=releases&release=2",
  "/team/project/releases/2",
  "/team/project/issues?state=closed",
  "/team/project/pulls?state=open",
]) {
  test(`unsupported browser address shows not found without repository reads: ${path}`, async ({
    page,
  }) => {
    const repositoryReads: string[] = [];
    page.on("request", (request) => {
      if (new URL(request.url()).pathname.startsWith("/api/repos"))
        repositoryReads.push(request.url());
    });
    await page.goto(path);
    await expect(
      page.getByText("Page not found", { exact: true }),
    ).toBeVisible();
    await expect(page).toHaveURL(path);
    expect(repositoryReads).toEqual([]);
  });
}

for (const theme of ["light", "dark"] as const) {
  test(`repository views pass automated WCAG A and AA checks in ${theme} theme`, async ({
    page,
  }) => {
    test.setTimeout(60_000);
    await page.goto("/team/project");
    await selectTheme(page, theme);
    for (const view of [
      {
        location: "/team/project",
        ready: page.getByRole("region", { name: "Folders and files" }),
      },
      {
        location: `/team/project/blob/main/README.md`,
        ready: page.locator(".file-panel"),
      },
      {
        location: "/team/project/delete/main/README.md",
        ready: page.getByRole("heading", { name: "Delete README.md" }),
      },
      {
        location: `/team/project/commit/${oid}`,
        ready: page.getByRole("heading", {
          name: "3 changed files",
          exact: true,
        }),
      },
      {
        location: "/team/project/issues",
        ready: page.getByRole("heading", { name: "All issues" }),
      },
      {
        location: "/team/project/issues/new",
        ready: page.getByRole("heading", { name: "New issue", exact: true }),
      },
      {
        location: "/team/project/branches",
        ready: page.getByRole("heading", {
          name: "Branches",
          exact: true,
          level: 2,
        }),
      },
      {
        location: "/team/project/settings",
        ready: page.getByRole("heading", { name: "General", exact: true }),
      },
    ]) {
      await test.step(view.location, async () => {
        await page.goto(view.location);
        await expect(view.ready).toBeVisible();
        await expectNoAccessibilityViolations(page);
      });
    }
  });
}

test("new issue Markdown toolbar formats selections and remains usable on mobile", async ({
  page,
}) => {
  await page.goto("/team/project/issues/new");
  const editor = page.locator(".discussion-editor");
  const toolbar = editor.getByRole("toolbar", {
    name: "Description formatting",
  });
  await expect(
    toolbar.getByRole("button", { name: "Add heading", exact: true }),
  ).toBeVisible();
  await expect(
    toolbar.getByRole("button", { name: "Add a task list", exact: true }),
  ).toBeVisible();
  await expect(
    toolbar.getByRole("button", {
      name: "Mention a person or team",
      exact: true,
    }),
  ).toBeVisible();

  const description = editor.getByRole("textbox", {
    name: "Description",
    exact: true,
  });
  await description.fill("Ship safely");
  await description.evaluate((input: HTMLTextAreaElement) =>
    input.setSelectionRange(5, 11),
  );
  await toolbar
    .getByRole("button", { name: "Add bold text", exact: true })
    .click();
  await expect(description).toHaveValue("Ship **safely**");
  await expect(description).toBeFocused();
  await page.keyboard.press("ControlOrMeta+i");
  await expect(description).toHaveValue("Ship **_safely_**");

  await editor.getByRole("tab", { name: "Preview", exact: true }).click();
  await expect(toolbar).toBeHidden();
  await expect(
    editor
      .getByRole("tabpanel", { name: "Preview", exact: true })
      .locator("strong em"),
  ).toHaveText("safely");

  await editor.getByRole("tab", { name: "Write", exact: true }).click();
  await description.fill("test\nship");
  await description.selectText();
  await toolbar
    .getByRole("button", { name: "Add a task list", exact: true })
    .click();
  await expect(description).toHaveValue("- [ ] test\n- [ ] ship");

  await page.setViewportSize({ width: 320, height: 900 });
  await toolbar
    .getByRole("button", { name: "Mention a person or team", exact: true })
    .focus();
  const bounds = await toolbar.boundingBox();
  expect(bounds).not.toBeNull();
  expect(bounds!.x).toBeGreaterThanOrEqual(0);
  expect(bounds!.x + bounds!.width).toBeLessThanOrEqual(320);
  await expectNoAccessibilityViolations(page);
});

test("commit page keeps a sticky file tree beside independently scrolling diffs", async ({
  page,
}) => {
  await page.goto(`/team/project/commit/${oid}`);

  await expect(
    page.getByRole("heading", { name: "3 changed files", exact: true }),
  ).toBeVisible();
  const tree = page.locator('file-tree-container[aria-label="Changed files"]');
  await expect(
    tree.getByRole("treeitem", { name: "docs", exact: true }),
  ).toHaveAttribute("aria-expanded", "true");
  await expect(
    tree.getByRole("treeitem", { name: "src", exact: true }),
  ).toHaveAttribute("aria-expanded", "true");
  await expect(
    tree.getByRole("treeitem", { name: "lib", exact: true }),
  ).toHaveAttribute("aria-expanded", "true");

  const modified = tree.getByRole("treeitem", {
    name: "index.ts",
    exact: true,
  });
  await expect(modified).toHaveAttribute("aria-selected", "true");
  await expect(modified.locator('[data-icon-token="typescript"]')).toHaveCount(
    1,
  );
  const workspace = page.locator(".change-workspace");
  const diff = page.locator(".change-diff-pane");
  const panels = diff.locator(".diff-panel");
  await expect(panels).toHaveCount(3);
  await expect(
    diff.getByRole("heading", { name: "src/index.ts", exact: true }),
  ).toBeVisible();
  await expect(
    diff.getByRole("heading", { name: "src/lib/new.ts", exact: true }),
  ).toBeVisible();
  await expect(
    diff.getByRole("heading", { name: "docs/old.md", exact: true }),
  ).toBeVisible();
  await expect(panels.first()).toContainText("Modified");
  await expect(panels.first()).toContainText("New content");

  await expect(workspace).toHaveCSS("position", "sticky");
  await expect(diff).toHaveCSS("overflow-y", "auto");
  const treeScroll = tree.locator('[data-file-tree-virtualized-scroll="true"]');
  await expect(treeScroll).toHaveCSS("overflow-y", "auto");

  await workspace.evaluate((node) => {
    node.style.height = "300px";
    node.style.minHeight = "0";
  });
  await expect
    .poll(() => diff.evaluate((node) => node.scrollHeight > node.clientHeight))
    .toBe(true);

  const deleted = tree.getByRole("treeitem", { name: "old.md", exact: true });
  const deletedPanel = diff.locator(`#changed-file-${pathHex("docs/old.md")}`);
  await deleted.click();
  await expect(deleted).toHaveAttribute("aria-selected", "true");
  await expect
    .poll(() => diff.evaluate((node) => node.scrollTop))
    .toBeGreaterThan(0);
  await expect
    .poll(async () => {
      const paneTop = await diff.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      const paneBottom = await diff.evaluate(
        (node) => node.getBoundingClientRect().bottom,
      );
      const panelTop = await deletedPanel.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      const panelBottom = await deletedPanel.evaluate(
        (node) => node.getBoundingClientRect().bottom,
      );
      return panelTop >= paneTop && panelBottom <= paneBottom;
    })
    .toBe(true);
  await expect(panels.first()).toBeAttached();

  await expect
    .poll(async () => {
      const treeRight = await tree.evaluate(
        (node) => node.getBoundingClientRect().right,
      );
      const diffLeft = await diff.evaluate(
        (node) => node.getBoundingClientRect().left,
      );
      return diffLeft - treeRight;
    })
    .toBeGreaterThanOrEqual(0);

  await workspace.evaluate((node) => {
    node.style.removeProperty("height");
    node.style.removeProperty("min-height");
  });
  await page.setViewportSize({ width: 600, height: 900 });
  await expect(workspace).toHaveCSS("position", "static");
  await expect(diff).toHaveCSS("overflow-y", "visible");
  await expect
    .poll(async () => {
      const treeBottom = await tree.evaluate(
        (node) => node.getBoundingClientRect().bottom,
      );
      const diffTop = await diff.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      return diffTop - treeBottom;
    })
    .toBeGreaterThanOrEqual(0);
  const markdownPanel = diff.locator(`#changed-file-${pathHex("docs/old.md")}`);
  await expect(
    markdownPanel.getByRole("group", { name: "Markdown view" }),
  ).toBeVisible();
  await expect(
    markdownPanel.getByRole("heading", { name: "Old docs" }),
  ).toBeVisible();
  const markdownPreview = markdownPanel.locator(".diff-markdown-preview");
  await expect(markdownPreview).toContainText("Rendered markdown.");
  const previewChrome = await markdownPreview.evaluate((node) => {
    const style = getComputedStyle(node);
    const content = node.querySelector(".discussion-markdown");
    return {
      border: style.borderTopWidth,
      margin: style.marginTop,
      padding: content ? getComputedStyle(content).paddingTop : null,
    };
  });
  expect(previewChrome).toEqual({
    border: "0px",
    margin: "0px",
    padding: "16px",
  });
  await markdownPanel.getByRole("button", { name: "Raw diff" }).click();
  await expect(markdownPanel.locator(".diff-markdown-preview")).toHaveCount(0);
  await expect(
    markdownPanel.locator("diffs-container [data-code]"),
  ).toBeVisible();
  await markdownPanel.getByRole("button", { name: "Preview" }).click();
  await expect(
    markdownPanel.getByRole("heading", { name: "Old docs" }),
  ).toBeVisible();

  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  const settingsPopover = page.locator('[data-slot="popover-content"]');
  await expect(page.getByRole("group", { name: "Appearance" })).toBeVisible();
  await expect(
    settingsPopover.getByRole("button", { name: "github-light-default" }),
  ).toBeVisible();
  await settingsPopover
    .getByRole("button", { name: "Dark", exact: true })
    .click();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await settingsPopover
    .getByRole("button", { name: "github-light-default" })
    .click();
  await settingsPopover
    .getByRole("button", { name: "pierre-light", exact: true })
    .click();
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("crab-code-theme")))
    .toBe("pierre");
  await page.keyboard.press("Escape");
  await page
    .getByRole("button", { name: "Diff settings", exact: true })
    .click();
  await settingsPopover
    .getByRole("button", { name: "Reset to default theme" })
    .click();
  await page.keyboard.press("Escape");
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("crab-code-theme")))
    .toBe("github");
  await selectTheme(page, "light");
  await expectNoAccessibilityViolations(page);
});

test("changed file tree searches nested paths and restores collapsed navigation", async ({
  page,
}, info) => {
  await page.goto(`/team/project/commit/${oid}`);
  const tree = page.locator(".change-file-tree");
  const search = page.getByRole("searchbox", {
    name: "Filter changed files",
  });
  await page.getByRole("button", { name: "Collapse all", exact: true }).click();
  await expect(
    tree.getByRole("treeitem", { name: "src", exact: true }),
  ).toHaveAttribute("aria-expanded", "false");
  await expect(
    tree.getByRole("treeitem", { name: "new.ts", exact: true }),
  ).toHaveCount(0);
  await search.fill("new.ts");
  await expect(
    tree.getByRole("treeitem", { name: "new.ts", exact: true }),
  ).toBeVisible();
  await expect(
    tree.getByRole("treeitem", { name: "old.md", exact: true }),
  ).toHaveCount(0);
  await expect(
    page.getByRole("status").filter({ hasText: /^1 of \d+ files shown$/ }),
  ).toBeVisible();
  await search.fill("no-match");
  await expect(
    page.getByRole("status").filter({ hasText: /^0 of \d+ files shown$/ }),
  ).toBeVisible();
  await expect(
    page.getByText("No changed files match these filters."),
  ).toBeVisible();
  await search.press("Escape");
  await page.getByRole("button", { name: "Expand all", exact: true }).click();
  await expect(
    tree.getByRole("treeitem", { name: "new.ts", exact: true }),
  ).toBeVisible();
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await tree.getByRole("treeitem", { name: "new.ts", exact: true }).click();
  await expect(
    page.locator(
      `#changed-file-${pathHex("src/lib/new.ts")} diffs-container [data-code]`,
    ),
  ).toBeVisible();
  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    await expectNoAccessibilityViolations(page);
    await page.screenshot({
      path: info.outputPath(`changed-tree-${theme}.png`),
    });
  }
  expect(errors).toEqual([]);
});

test("overview groups files with their commit and opens the tree when navigating", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/team/project");
  await expect(
    page.getByRole("complementary", { name: "About this repository" }),
  ).toBeVisible();
  await expect(page.locator(".tree-sidebar")).toHaveCount(0);
  const panel = page.getByRole("region", { name: "Folders and files" });
  const toolbar = page.locator(".repo-overview .toolbar");
  await expect(toolbar).toHaveCSS("margin-bottom", "16px");
  await expect
    .poll(async () => {
      const toolbarBottom = await toolbar.evaluate(
        (node) => node.getBoundingClientRect().bottom,
      );
      const panelTop = await panel.evaluate(
        (node) => node.getBoundingClientRect().top,
      );
      return panelTop - toolbarBottom;
    })
    .toBeGreaterThanOrEqual(16);
  await expect(
    panel.getByText("Make the repository easier to browse"),
  ).toBeVisible();
  await expect(
    panel.getByRole("columnheader", { name: "Last commit" }),
  ).toBeVisible();
  const readmeRow = panel.getByRole("row").filter({ hasText: "README.md" });
  await expect(readmeRow.getByText("Update README.md")).toHaveAttribute(
    "href",
    `/team/project/commit/${oid}`,
  );
  await expect(readmeRow.getByRole("time")).toHaveAttribute(
    "datetime",
    "2023-11-14T22:13:20.000Z",
  );
  await expect
    .poll(() =>
      panel
        .locator("tbody tr td:first-child a")
        .allTextContents()
        .then((names) => names.map((name) => name.trim())),
    )
    .toEqual([
      "alpha",
      "Beta",
      "src",
      "file2.txt",
      "file10.txt",
      "README.md",
      "zeta.txt",
    ]);
  await expect(
    panel.getByRole("button", { name: "Next", exact: true }),
  ).toHaveCount(0);
  const readmePanel = page.getByRole("region", { name: "README.md" });
  await expect(readmePanel).toBeVisible();
  await expect(
    readmePanel.getByRole("heading", { name: "Team project" }),
  ).toBeVisible();
  await expect(
    readmePanel.getByRole("link", { name: "source entry" }),
  ).toHaveAttribute("href", `/team/project/blob/main/src/index.ts`);
  await expect(
    readmePanel.getByRole("img", { name: "Architecture" }),
  ).toHaveAttribute(
    "src",
    `/api/repos/team/project/asset?rev=${oid}&path_hex=${pathHex("docs/architecture.png")}`,
  );
  await expect(
    readmePanel.getByRole("link", { name: "Vector" }),
  ).toHaveAttribute(
    "href",
    `/api/repos/team/project/blob?rev=${oid}&path_hex=${pathHex("docs/vector.svg")}`,
  );
  await expect(
    readmePanel.getByRole("link", { name: "Build status" }),
  ).toHaveAttribute("href", "https://status.example/build.svg");
  await expect(
    readmePanel.getByRole("img", { name: "Build status" }),
  ).toHaveCount(0);
  await expect(readmePanel.locator(".repository-readme-body")).toHaveCSS(
    "padding",
    "32px",
  );
  await panel.getByRole("link", { name: "README.md", exact: true }).click();
  await expect(page).toHaveURL(/\/(tree|blob)\/main(?:\/|$)/);
  await expect(page.locator(".tree-sidebar")).toBeVisible();
  await expect(page.locator(".breadcrumb")).toContainText("project/README.md");
  await page.getByRole("button", { name: "Copy path", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Path copied", exact: true }),
  ).toBeVisible();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("README.md");
  await expect(page.locator(".file-panel")).toBeVisible();
  await expect(page.locator(".latest-commit")).toContainText(
    "Update this path",
  );
  await expect(page.locator(".tree-sidebar")).toHaveCSS("width", "320px");
  await expect(page.getByPlaceholder("Go to file")).toBeVisible();
  await page
    .getByRole("button", { name: "Close file tree", exact: true })
    .click();
  await expect(page.locator(".tree-sidebar")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Open file tree", exact: true }),
  ).toBeVisible();
  await expect(page.locator(".file-navigation .breadcrumb")).toContainText(
    "project/README.md",
  );
  await page.keyboard.press("t");
  await expect(page.locator(".tree-sidebar")).toBeVisible();
  await expect(page.getByPlaceholder("Go to file")).toBeFocused();
  await page.getByPlaceholder("Go to file").fill("README");
  await expect(
    page
      .getByLabel("Repository file search results")
      .getByRole("option", { name: "README.md" }),
  ).toBeVisible();
  await page.getByPlaceholder("Go to file").press("Escape");
  await page.getByRole("link", { name: "History", exact: true }).click();
  await expect(page).toHaveURL(/\/commits\/main\/README\.md\?kind=Blob$/);
  await expect(page.getByRole("heading", { name: "Commits" })).toBeVisible();
  await expect(
    page.getByRole("link", { name: "README.md", exact: true }),
  ).toHaveAttribute("href", `/team/project/blob/main/README.md`);
  await expect(page.locator(".commit-list")).toContainText("Update this path");
  await expect(page.getByRole("button", { name: "Newer" })).toBeDisabled();
  await page.getByRole("button", { name: "Older" }).click();
  await expect(page.locator(".commit-list")).toContainText("Add this path");
  await expect(page.getByRole("button", { name: "Older" })).toBeDisabled();
  await page.getByRole("button", { name: "Newer" }).click();
  await expect(page.locator(".commit-list")).toContainText("Update this path");
});

test("the history of a file lists thirty commits per page", async ({
  page,
}) => {
  await routeRepository(page);
  await page.route("**/api/repos/team/project/commits?*", (route) => {
    const query = new URL(route.request().url()).searchParams;
    const start = Number(query.get("cursor") ?? 0);
    const end = Math.min(start + Number(query.get("limit")), 35);
    return route.fulfill({
      json: {
        items: Array.from({ length: end - start }, (_, index) => ({
          oid: (start + index + 1).toString(16).padStart(40, "0"),
          tree: "b".repeat(40),
          parents: [],
          author: "Alice",
          author_seconds: 1_700_000_000,
          message: `Change ${start + index + 1}`,
        })),
        next: end < 35 ? String(end) : null,
      },
    });
  });
  await page.goto("/team/project/commits/main/README.md?kind=Blob");
  const commits = page.locator(".commit-list > li");
  await expect(commits).toHaveCount(30);
  await page.getByRole("button", { name: "Older" }).click();
  await expect(commits).toHaveCount(5);
});

test("Markdown files switch between source and a repository-aware preview", async ({
  page,
}) => {
  const markdown =
    readme +
    "\nA footnote[^note].\n\n[^note]: Footnote body.\n\n" +
    "| Command | Meaning |\n| --- | --- |\n| `cargo test` | run tests |\n\n" +
    "```mermaid\ngraph TD\n  A[Start] --> B[Ship]\n```\n";
  await routePreviewFiles(page, {
    "README.md": { text: markdown, bytes: strToU8(markdown) },
  });
  await page.goto(`/team/project/blob/main/README.md`);
  const preview = page.locator(".file-markdown-preview");
  await expect(preview).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Preview", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  await expect(
    preview.getByRole("heading", { name: "Team project" }),
  ).toBeVisible();
  await expect(
    preview.getByRole("link", { name: "source entry" }),
  ).toHaveAttribute("href", `/team/project/blob/main/src/index.ts`);
  await expect(
    preview.getByRole("img", { name: "Architecture" }),
  ).toHaveAttribute(
    "src",
    `/api/repos/team/project/asset?rev=${oid}&path_hex=${pathHex("docs/architecture.png")}`,
  );
  // Mermaid also renders a code block until the diagram is ready.
  await expect(
    preview.locator("[data-streamdown=code-block][data-language=typescript]"),
  ).toContainText('const project: string = "Crab";');
  await preview.locator("a[data-footnote-ref]").click();
  await expect(page).toHaveURL(/#user-content-fn-note$/);
  await preview.locator("a[data-footnote-backref]").click();
  await expect(page).toHaveURL(/#user-content-fnref-note$/);
  const chrome = await preview.evaluate((node) => {
    const style = (element: Element | null) =>
      element ? getComputedStyle(element) : null;
    const codeBlock = node.querySelector('[data-streamdown="code-block"]');
    const tableWrapper = node.querySelector(
      '[data-streamdown="table-wrapper"]',
    );
    return {
      blockBorder: style(codeBlock)?.borderTopWidth ?? null,
      blockRadius: style(codeBlock)?.borderTopLeftRadius ?? null,
      bodyBorder:
        style(node.querySelector('[data-streamdown="code-block-body"]'))
          ?.borderTopWidth ?? null,
      headerBorder:
        style(node.querySelector('[data-streamdown="code-block-header"]'))
          ?.borderBottomWidth ?? null,
      tableWrapperBorder: style(tableWrapper)?.borderTopWidth ?? null,
      cellBorder:
        style(node.querySelector('[data-streamdown="table-cell"]'))
          ?.borderTopWidth ?? null,
    };
  });
  expect(chrome).toEqual({
    blockBorder: "0px",
    blockRadius: "6px",
    bodyBorder: "0px",
    headerBorder: "1px",
    tableWrapperBorder: "0px",
    cellBorder: "1px",
  });
  await expect(
    preview.getByRole("button", { name: "Copy Code", exact: true }).first(),
  ).toBeVisible();
  await expect(preview.locator('[title="Copy table"]')).toHaveCount(0);
  const mermaid = preview.locator('[data-streamdown="mermaid-block"]');
  await mermaid.scrollIntoViewIfNeeded();
  await expect(
    mermaid
      .locator('[data-streamdown="mermaid"] svg')
      .filter({ hasText: "Ship" }),
  ).toBeVisible({ timeout: 20000 });
  await page.getByRole("button", { name: "Code", exact: true }).click();
  await expect(preview).toHaveCount(0);
});

test("oversized source requires explicit byte inspection", async ({
  page,
}, info) => {
  const bytes = new Uint8Array(2 * 1024 * 1024).fill(65);
  await routePreviewFiles(page, { "huge.rs": { text: null, bytes } });
  let rawRequests = 0;
  let completedRawRequests = 0;
  const abortedRawRequests: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/blob")) rawRequests += 1;
  });
  page.on("requestfinished", (request) => {
    if (new URL(request.url()).pathname.endsWith("/blob"))
      completedRawRequests += 1;
  });
  page.on("requestfailed", (request) => {
    if (new URL(request.url()).pathname.endsWith("/blob"))
      abortedRawRequests.push(
        request.failure()?.errorText ?? "unknown failure",
      );
  });
  await page.goto("/team/project/blob/main/huge.rs");
  await expect(page.locator(".file-panel .notice")).toContainText(
    "Preview omitted because of file size",
  );
  await expect(
    page.getByRole("button", { name: "Info", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  for (const name of ["Copy file contents", "Edit this file", "Blame"]) {
    await expect(page.getByRole("button", { name, exact: true })).toHaveCount(
      0,
    );
  }
  await expect(page.locator(".file-source-code")).toHaveCount(0);
  for (const theme of ["light", "dark"] as const) {
    await selectTheme(page, theme);
    for (const width of [1280, 390]) {
      await page.setViewportSize({ width, height: 900 });
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth),
      ).toBeLessThanOrEqual(width);
      await expectNoAccessibilityViolations(page);
      await page.screenshot({
        path: info.outputPath(`omitted-preview-${theme}-${width}.png`),
      });
    }
  }
  expect(rawRequests).toBe(0);
  const preview = page.getByRole("button", { name: "Preview", exact: true });
  await preview.focus();
  await page.keyboard.press("Enter");
  await expect(page.locator(".generic-file-preview")).toContainText(
    "Text sample",
  );
  // Vite's root StrictMode exercises setup/cleanup twice. Count the completed
  // read separately and prove that any discarded setup cancels its request.
  await expect.poll(() => completedRawRequests).toBe(1);
  for (const failure of abortedRawRequests)
    expect(failure).toContain("ERR_ABORTED");
  expect(rawRequests).toBe(1 + abortedRawRequests.length);
});

test("empty, binary and unsupported text previews remain distinct", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "empty.rs": { text: "", bytes: new Uint8Array() },
    "binary.rs": { text: null, bytes: new Uint8Array([0, 65]) },
    "non-utf8.rs": { text: null, bytes: new Uint8Array([255, 65]) },
  });
  await page.goto("/team/project/blob/main/empty.rs");
  await expect(page.locator(".file-metadata")).toContainText("0 lines");
  await expect(
    page.getByRole("button", { name: "Copy file contents", exact: true }),
  ).toBeVisible();
  for (const [name, title] of [
    ["binary.rs", "Binary file"],
    ["non-utf8.rs", "Unsupported text encoding"],
  ]) {
    await page.goto(`/team/project/blob/main/${name}`);
    await expect(page.locator(".file-metadata")).toContainText(title);
    await page.getByRole("button", { name: "Info", exact: true }).click();
    await expect(page.locator(".file-panel .notice")).toContainText(title);
    await expect(
      page.getByRole("button", { name: "Copy file contents", exact: true }),
    ).toHaveCount(0);
  }
});

test("code palette persists and follows light and dark appearance", async ({
  page,
}) => {
  await page.goto(`/team/project/blob/main/README.md`);
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  const highlighted = page.locator("[data-streamdown=code-block]");
  await expect(highlighted).toContainText('const project: string = "Crab";');

  await page
    .getByRole("button", { name: "Open user menu", exact: true })
    .click();
  await page.getByRole("menuitem", { name: "Appearance", exact: true }).click();
  await page.getByRole("radio", { name: /^VS Code/ }).click();
  await expect(page.locator("html")).toHaveAttribute(
    "data-code-theme",
    "vscode",
  );
  await expect
    .poll(() => page.evaluate(() => localStorage.getItem("crab-code-theme")))
    .toBe("vscode");

  await page.goBack();
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(highlighted).toContainText('const project: string = "Crab";');

  const codeColors = () =>
    highlighted.evaluate((container) => {
      const tokens = container.querySelectorAll(
        "[data-streamdown=code-block-body] code span[style]",
      );
      return [...(tokens ?? [])].map((token) => getComputedStyle(token).color);
    });
  await expect
    .poll(async () => new Set(await codeColors()).size)
    .toBeGreaterThan(1);
  const lightColors = await codeColors();
  await selectTheme(page, "dark");
  await expect(highlighted).toBeVisible();
  await expect.poll(codeColors).not.toEqual(lightColors);

  await page.reload();
  await expect(page.locator("html")).toHaveAttribute(
    "data-code-theme",
    "vscode",
  );
});

test("supported source files expose browser-parsed current-file symbols", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1600, height: 1200 });
  await page.goto(`/team/project/blob/main/src/lib.rs`);

  const treeSidebar = page.locator(".tree-sidebar");
  const tree = page.locator(".repository-tree");
  const breadcrumb = page.locator(".file-navigation");
  const fileHeader = page.locator(".file-panel > .panel-header");
  const symbols = page.getByRole("complementary", { name: "Code symbols" });
  const symbolsHeader = symbols.locator(".code-symbols-header");
  await expect(symbols).toBeVisible();
  await expect(symbols).toHaveCSS("position", "sticky");
  await expect(breadcrumb).toHaveCSS("position", "sticky");
  await expect(fileHeader).toHaveCSS("position", "sticky");
  await expect
    .poll(() =>
      treeSidebar.evaluate((node) =>
        Math.max(0, node.getBoundingClientRect().bottom - window.innerHeight),
      ),
    )
    .toBe(0);
  await expect
    .poll(async () => {
      const [sidebarBottom, treeBottom] = await Promise.all([
        treeSidebar.evaluate((node) => node.getBoundingClientRect().bottom),
        tree.evaluate((node) => node.getBoundingClientRect().bottom),
      ]);
      return Math.abs(sidebarBottom - treeBottom);
    })
    .toBeLessThanOrEqual(1);
  await expect
    .poll(() =>
      symbols.evaluate((node) =>
        Math.max(0, node.getBoundingClientRect().bottom - window.innerHeight),
      ),
    )
    .toBeLessThanOrEqual(1);
  await expect(symbols.getByText("impl Crab", { exact: true })).toBeVisible();
  await expect(
    symbols.getByRole("button", { name: /serve function 7/ }),
  ).toBeVisible();
  const resize = page.getByRole("separator", { name: "Resize symbols pane" });
  const originalWidth = (await symbols.boundingBox())!.width;
  await resize.focus();
  await resize.press("ArrowLeft");
  await expect
    .poll(async () => (await symbols.boundingBox())!.width)
    .toBeGreaterThan(originalWidth + 10);
  const grip = resize.locator(":scope > div");
  const bounds = (await grip.boundingBox())!;
  const keyboardWidth = (await symbols.boundingBox())!.width;
  await page.mouse.move(
    bounds.x + bounds.width / 2,
    bounds.y + bounds.height / 2,
  );
  await page.mouse.down();
  await page.mouse.move(bounds.x - 50, bounds.y + bounds.height / 2, {
    steps: 5,
  });
  await page.mouse.up();
  await expect
    .poll(async () => (await symbols.boundingBox())!.width)
    .toBeGreaterThan(keyboardWidth + 35);
  await expectNoAccessibilityViolations(page);

  await page.locator(".file-source-code").evaluate((node) => {
    node.style.minHeight = `${window.innerHeight * 3}px`;
  });
  await page.evaluate(() => window.scrollTo(0, 900));
  await expect
    .poll(async () => {
      const [breadcrumbBottom, headerTop] = await Promise.all([
        breadcrumb.evaluate((node) => node.getBoundingClientRect().bottom),
        fileHeader.evaluate((node) => node.getBoundingClientRect().top),
      ]);
      return Math.abs(breadcrumbBottom - headerTop);
    })
    .toBeLessThanOrEqual(1);
  await expect
    .poll(() =>
      treeSidebar.evaluate((node) => {
        const bounds = node.getBoundingClientRect();
        return [bounds.top, window.innerHeight - bounds.bottom];
      }),
    )
    .toEqual([0, 0]);
  await expect
    .poll(() =>
      page.evaluate(() => ({
        document: document.scrollingElement?.scrollTop ?? 0,
        source: document.querySelector(".file-source-code")?.scrollTop ?? 0,
      })),
    )
    .toEqual({ document: 900, source: 0 });
  await expect
    .poll(async () => {
      const [symbolsBounds, symbolsHeaderTop, toolbarTop] = await Promise.all([
        symbols.evaluate((node) => {
          const bounds = node.getBoundingClientRect();
          return {
            top: bounds.top,
            bottomOverflow: Math.max(0, bounds.bottom - window.innerHeight),
          };
        }),
        symbolsHeader.evaluate((node) => node.getBoundingClientRect().top),
        fileHeader.evaluate((node) => node.getBoundingClientRect().top),
      ]);
      return Math.max(
        Math.abs(symbolsBounds.top - toolbarTop),
        Math.abs(symbolsBounds.top - symbolsHeaderTop),
        symbolsBounds.bottomOverflow,
      );
    })
    .toBeLessThanOrEqual(1);
  await expect(symbols).toBeVisible();
  await page.evaluate(() => window.scrollTo(0, 0));

  await symbols.getByPlaceholder("Filter symbols").fill("serve");
  await expect(
    symbols.getByRole("button", { name: /serve function 7/ }),
  ).toBeVisible();
  await expect(
    symbols.getByRole("button", { name: /open method 4/ }),
  ).toHaveCount(0);

  await symbols.getByRole("button", { name: /serve function 7/ }).click();
  await expect(page).toHaveURL(/#L7$/);
  await expect(page.locator('[data-line="7"]')).toHaveAttribute(
    "data-code-symbol-target",
    "true",
  );
  const allSymbols = symbols.getByRole("button", {
    name: "All symbols",
    exact: true,
  });
  await allSymbols.focus();
  await allSymbols.press("Enter");
  await expect(symbols.getByPlaceholder("Filter symbols")).toHaveValue("serve");
  await symbols.getByPlaceholder("Filter symbols").fill("");

  await page.locator('[data-line="8"] span', { hasText: "open" }).click();
  await expect(symbols.getByText("Definitions 1")).toBeVisible();
  await expect(symbols.getByText("References 1")).toBeVisible();
  const reference = symbols.getByRole("button", { name: "open call 8" });
  await reference.click();
  await expect(reference).toHaveAttribute("aria-current", "location");
  await expect(page).toHaveURL(/#L8$/);
  await expectNoAccessibilityViolations(page);

  await symbols.getByRole("button", { name: "Close symbols" }).click();
  await expect(symbols).toHaveCount(0);
  await page.getByRole("button", { name: "Open code symbols" }).click();
  await expect(
    page.getByRole("complementary", { name: "Code symbols" }),
  ).toBeVisible();
});

test("source navigation loads the matching symbol parser for each language", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1600, height: 1200 });
  await page.goto(`/team/project/blob/main/src/symbols.ts`);
  const typeScriptSymbols = page.getByRole("complementary", {
    name: "Code symbols",
  });
  await expect(
    typeScriptSymbols.getByRole("button", { name: /Repository interface 1/ }),
  ).toBeVisible();
  await expect(
    typeScriptSymbols.getByRole("button", { name: /browse function 5/ }),
  ).toBeVisible();

  for (const [path, symbol] of [
    ["src/main.py", /browse function 5/],
    ["cmd/crab/main.go", /Browse function 7/],
    ["src/Repository.java", /browse method 6/],
    ["src/repository.c", /browse function 3/],
    ["src/repository.cpp", /browse function 6/],
  ] as const) {
    await page.goto(`/team/project/blob/main/${path}`);
    await expect(
      page
        .getByRole("complementary", { name: "Code symbols" })
        .getByRole("button", { name: symbol }),
    ).toBeVisible();
  }
});

test("symbol details show every current-file use with highlighted source previews", async ({
  page,
}) => {
  const text = `fn build_metrics(value: i32) -> i32 { value + 1 }
fn report() {
    let callback = build_metrics;
    let first = { let text = "🦀é"; build_metrics(1) };
    let second = callback(build_metrics(2)) + build_metrics(3);
    let description = "build_metrics"; // build_metrics
}
`;
  await routePreviewFiles(page, {
    "src/references.rs": { text, bytes: strToU8(text) },
  });
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/team/project/blob/main/src/references.rs");
  const symbols = page.getByRole("complementary", { name: "Code symbols" });
  await symbols
    .getByRole("button", { name: "build_metrics function 1" })
    .click();
  await expect(
    symbols.getByRole("heading", { name: "References 4" }),
  ).toBeVisible();
  const definition = symbols.getByRole("button", {
    name: "build_metrics function 1",
  });
  await expect(definition).toContainText(
    "fn build_metrics(value: i32) -> i32 { value + 1 }",
  );
  await expect(
    symbols.getByRole("button", { name: "build_metrics identifier 3" }),
  ).toContainText("let callback = build_metrics;");
  await expect(
    symbols
      .getByRole("button", { name: "build_metrics call 4" })
      .locator("mark"),
  ).toHaveText("build_metrics");
  const repeated = symbols.getByRole("button", {
    name: "build_metrics call 5",
  });
  await expect(repeated).toContainText(
    "let second = callback(build_metrics(2)) + build_metrics(3);",
  );
  await expect(repeated.locator("mark")).toHaveCount(2);
  await repeated.click();
  await expect(page).toHaveURL(/#L5$/);
  await expect(repeated).toHaveAttribute("aria-current", "location");
  await expect(symbols.locator(".code-symbol-detail-title")).toHaveText(
    "functionbuild_metrics",
  );
  await expect
    .poll(() =>
      definition
        .locator("code span")
        .evaluateAll(
          (nodes) =>
            new Set(nodes.map((node) => getComputedStyle(node).color)).size,
        ),
    )
    .toBeGreaterThan(1);
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expect
    .poll(() =>
      definition
        .locator("code span")
        .evaluateAll(
          (nodes) =>
            new Set(nodes.map((node) => getComputedStyle(node).color)).size,
        ),
    )
    .toBeGreaterThan(1);
  await expectNoAccessibilityViolations(page);
  await symbols.getByRole("button", { name: "Close symbols" }).click();
  await page
    .locator('.file-source-code [data-line="1"] span', {
      hasText: /^build_metrics$/,
    })
    .click();
  await expect(
    symbols.getByRole("heading", { name: "References 4" }),
  ).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(repeated).toBeVisible();
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
});

test("file code owners follow the inspected commit and link to the exact policy line", async ({
  page,
}) => {
  const historical = pathParent;
  const file = "README.md";
  const policy = ".github/CODEOWNERS";
  const owner = "@release-owner";
  const text = `${"# Ownership rules\n".repeat(6)}*.md ${owner}\n`;
  const seen: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/file-preview"),
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      const source = query.get("path_hex") === pathHex(policy);
      return route.fulfill({
        json: {
          oid,
          size: source ? text.length : readme.length,
          mode: "100644",
          classification: "OrdinaryGit",
          preview: { state: "inline", text: source ? text : readme },
          commit: query.get("rev") === historical ? historical : oid,
          generation: 1,
        } satisfies FilePreview,
      });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/file-codeowners"),
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      const rev = query.get("rev");
      const path = query.get("path_hex");
      if (rev) seen.push(rev);
      const source =
        path === pathHex(file) && rev === historical
          ? {
              path: policy,
              path_hex: pathHex(policy),
              line: 7,
              owners: [
                { reference: owner, eligible: true },
                { reference: "@unavailable", eligible: false },
              ],
              problem: null,
            }
          : null;
      return route.fulfill({ json: { commit: rev, path_hex: path, source } });
    },
  );
  const button = page.getByRole("button", { name: "Code owners", exact: true });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`/team/project/blob/${historical}/${file}`);
  await button.focus();
  await button.press("Enter");
  const popover = page.getByRole("dialog", { name: "File code owners" });
  await expect(popover.getByRole("listitem")).toHaveText(owner);
  await expect(popover).toContainText(
    "Some listed owners could not be resolved or lack Write access.",
  );
  const rule = popover.getByRole("link", { name: `${policy}, line 7` });
  const target = `/team/project/blob/${historical}/${policy}#L7`;
  await expect(rule).toHaveAttribute("href", target);
  await expectNoAccessibilityViolations(page);
  await rule.click();
  await expect(page).toHaveURL(target);
  await expect(page.locator('.file-source-code [data-line="7"]')).toContainText(
    owner,
  );
  await page.goto(`/team/project/blob/main/${file}`);
  await expect.poll(() => seen).toContain(oid);
  await expect(button).toHaveCount(0);
});

test("source stays beside the file tree across tablet widths and remains reachable on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1133, height: 1140 });
  await page.goto("/team/project/blob/main/src/navigation.rs#L82");
  const source = page.locator('.file-source-code [data-line="82"]');
  await expect(source).toBeInViewport();

  for (const width of [900, 785, 641, 600, 390, 1133]) {
    await page.setViewportSize({ width, height: 1140 });
    if (width > 640) {
      await expect
        .poll(() =>
          page.evaluate(() => {
            const tree = document
              .querySelector(".tree-sidebar")
              ?.getBoundingClientRect();
            const main = document
              .querySelector(".code-main")!
              .getBoundingClientRect();
            return (
              !!tree && main.left >= tree.right && main.right <= innerWidth
            );
          }),
        )
        .toBe(true);
    }
    await expect(page.locator(".file-source-code")).toBeVisible();
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBeLessThanOrEqual(width);
  }

  await page.setViewportSize({ width: 785, height: 1140 });
  await page
    .getByRole("button", { name: "Close file tree", exact: true })
    .click();
  await expect(page.locator(".tree-sidebar")).toHaveCount(0);
  await expect
    .poll(() =>
      page
        .locator(".code-main")
        .evaluate((node) => node.getBoundingClientRect().width),
    )
    .toBe(785);
  await expectNoAccessibilityViolations(page);
});

async function longFileTree(page: Page) {
  await page.route("**/api/repos/team/project/tree?*", (route) =>
    route.fulfill({
      json: {
        items: Array.from({ length: 100 }, (_, index) => {
          const path = `file-${index}.txt`;
          return {
            path,
            path_hex: pathHex(path),
            kind: "Blob",
            oid,
            mode: "100644",
          };
        }),
        next: null,
        commit: oid,
        generation: 1,
        directory_oid: oid,
      },
    }),
  );
}

test("scrolls a long file tree inside the sheet", async ({
  browserName,
  context,
  page,
}) => {
  await longFileTree(page);
  await page.setViewportSize({ width: 390, height: 700 });
  await page.goto("/team/project/blob/main/README.md");
  const openFiles = page.getByRole("button", { name: "Open file tree" });
  await openFiles.click();
  const sheet = page.getByRole("dialog", { name: "Repository files" });
  const scrollport = sheet.locator("[data-file-tree-virtualized-scroll]");
  await expect(
    sheet.getByRole("treeitem", { name: "file-0.txt" }),
  ).toBeInViewport();
  const pageTop = await page.evaluate(() => window.scrollY);
  const { x, y, height } = (await scrollport.boundingBox())!;
  if (browserName === "chromium") {
    const client = await context.newCDPSession(page);
    await client.send("Emulation.setTouchEmulationEnabled", {
      enabled: true,
      maxTouchPoints: 1,
    });
    const startY = y + height - 30;
    await client.send("Input.dispatchTouchEvent", {
      type: "touchStart",
      touchPoints: [{ x: x + 64, y: startY }],
    });
    for (let distance = 30; distance <= 240; distance += 30) {
      await client.send("Input.dispatchTouchEvent", {
        type: "touchMove",
        touchPoints: [{ x: x + 64, y: startY - distance }],
      });
    }
    await client.send("Input.dispatchTouchEvent", {
      type: "touchEnd",
      touchPoints: [],
    });
    await client.detach();
  } else {
    await page.mouse.move(x + 64, y + height / 2);
    await page.mouse.wheel(0, 240);
  }
  await expect
    .poll(() => scrollport.evaluate((node) => node.scrollTop))
    .toBeGreaterThan(100);
  await expect(
    sheet.getByRole("button", { name: "Close file tree" }),
  ).toBeInViewport();
  expect(await page.evaluate(() => window.scrollY)).toBe(pageTop);
  await page.mouse.click(32, 32);
  await expect(sheet).toBeHidden();
  await expect(openFiles).toBeFocused();
});

test.describe("phone code navigation", () => {
  test.use({ hasTouch: true, isMobile: true });

  test("keeps source visible and dismisses the file tree after navigation", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 320, height: 800 });
    await page.goto("/team/project/blob/main/src/index.ts");
    const openFiles = page.getByRole("button", { name: "Open file tree" });
    const files = page.getByRole("dialog", { name: "Repository files" });
    await expect(page.locator(".file-source-code")).toBeInViewport();
    const breadcrumbs = page.getByRole("navigation", { name: "File path" });
    const commit = page.locator(".file-viewer > .latest-commit");
    await expect
      .poll(async () => {
        const path = (await breadcrumbs.boundingBox())!;
        return (await commit.boundingBox())!.y - path.y - path.height;
      })
      .toBeGreaterThanOrEqual(8);
    await expect(files).toHaveCount(0);
    await openFiles.tap();
    await expect(
      files.getByRole("treeitem", { name: "README.md" }),
    ).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(files).toBeHidden();
    await expect(openFiles).toBeFocused();
    await page.getByRole("link", { name: "Go to parent folder" }).tap();
    await expect(page).toHaveURL("/team/project/tree/main/src");
    const parent = page.getByRole("link", { name: ".. (parent folder)" });
    await expect(parent).toHaveAttribute("href", "/team/project/tree/main");
    await parent.tap();
    await expect(page).toHaveURL("/team/project/tree/main");
    await expect(parent).toHaveCount(0);
    await page.goBack();
    await expect(parent).toBeVisible();
    await openFiles.tap();
    await files.getByRole("treeitem", { name: "README.md" }).tap();
    await expect(page).toHaveURL("/team/project/blob/main/README.md");
    await expect(files).toBeHidden();
    await expectNoAccessibilityViolations(page);
  });
});

test("Symbols grip stays at the viewport midpoint across file lengths and scrolling", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 1000 });
  const divider = page.getByRole("separator", { name: "Resize symbols pane" });
  const expectAlignedDivider = async () => {
    await expect
      .poll(() =>
        divider.evaluate((node) => {
          const line = node.getBoundingClientRect();
          const grip = node.firstElementChild!.getBoundingClientRect();
          const parent = node.parentElement!;
          const source = parent
            .querySelector(".file-body")!
            .getBoundingClientRect();
          const toolbar = parent
            .querySelector(".file-toolbar")!
            .getBoundingClientRect();
          const symbols = parent
            .querySelector(".code-symbols-panel")!
            .getBoundingClientRect();
          const tree = parent
            .closest(".code-layout")!
            .querySelector(".tree-resizer")!;
          const treeTarget = tree
            .querySelector(".pane-resizer-target")!
            .getBoundingClientRect();
          const treeGripY =
            tree.getBoundingClientRect().top +
            parseFloat(getComputedStyle(tree, "::after").top);
          return Math.max(
            Math.abs(grip.y + grip.height / 2 - innerHeight / 2),
            Math.abs(grip.x + grip.width / 2 - source.right + 0.5),
            Math.abs(line.x + line.width / 2 - grip.x - grip.width / 2),
            Math.abs(line.y + line.height / 2 - grip.y - grip.height / 2),
            Math.abs(symbols.top - toolbar.top),
            Math.abs(treeTarget.y + treeTarget.height / 2 - innerHeight / 2),
            Math.abs(treeGripY - innerHeight / 2),
          );
        }),
      )
      .toBeLessThanOrEqual(0.02);
  };
  for (const [count, continuation] of [
    [1, 0],
    [30, 0],
    [1, 200],
    [120, 200],
  ]) {
    const text = [
      ...Array.from(
        { length: count },
        (_, index) => `pub fn symbol_${index}() {}`,
      ),
      ...Array.from(
        { length: continuation },
        () => "// Source continues below the outline.",
      ),
    ].join("\n");
    await routePreviewFiles(page, {
      "src/outline.rs": { text, bytes: strToU8(text) },
    });
    await page.goto("/team/project/blob/main/src/outline.rs");
    const symbols = page.getByRole("complementary", { name: "Code symbols" });
    await expect(
      symbols.getByRole("button", { name: "symbol_0 function 1", exact: true }),
    ).toBeVisible();
    await expectAlignedDivider();
    const grip = (await divider.locator(":scope > div").boundingBox())!;
    const middle = { x: grip.x + grip.width / 2, y: grip.y + grip.height / 2 };
    const width = (await symbols.boundingBox())!.width;
    // Start beside the grip, then drag vertically beyond its target.
    await page.mouse.move(middle.x + 10, middle.y);
    await expect(divider).toHaveAttribute("data-separator", "hover");
    await page.mouse.down();
    await page.mouse.move(middle.x - 50, middle.y + 120, { steps: 8 });
    await expect(divider).toHaveAttribute("data-separator", "active");
    await page.mouse.up();
    await expect
      .poll(async () => (await symbols.boundingBox())!.width)
      .toBeGreaterThan(width + 40);
    await expectAlignedDivider();
    const draggedWidth = (await symbols.boundingBox())!.width;
    await divider.press("ArrowRight");
    await expect
      .poll(async () => (await symbols.boundingBox())!.width)
      .toBeLessThan(draggedWidth - 10);
    await divider.dblclick();
    await expect
      .poll(async () => (await symbols.boundingBox())!.width)
      .toBe(320);
    await page.evaluate(() => window.scrollTo(0, 900));
    await expectAlignedDivider();
    await page.evaluate(() =>
      window.scrollTo({
        top: document.documentElement.scrollHeight,
        behavior: "instant",
      }),
    );
    await expectAlignedDivider();
    await expect(page.locator(".site-footer")).toBeInViewport();
    await expect(symbols.locator(".code-symbols-header")).toBeInViewport({
      ratio: 1,
    });
    await expect(
      symbols.getByRole("textbox", { name: "Filter symbols" }),
    ).toBeInViewport({ ratio: 1 });
    await expect(page.locator(".tree-sidebar-controls")).toBeInViewport({
      ratio: 1,
    });
    if (count === 1) {
      expect((await symbols.boundingBox())!.height).toBeLessThan(400);
    } else {
      const list = symbols.locator(".code-symbols-list");
      await expect
        .poll(() =>
          list.evaluate((node) => node.scrollHeight > node.clientHeight),
        )
        .toBe(true);
      const documentPosition = await page.evaluate(() => window.scrollY);
      await list.hover();
      await page.mouse.wheel(0, 10000);
      await expect
        .poll(() => list.evaluate((node) => node.scrollTop))
        .toBeGreaterThan(0);
      await page.mouse.wheel(0, -10000);
      await expect.poll(() => list.evaluate((node) => node.scrollTop)).toBe(0);
      expect(await page.evaluate(() => window.scrollY)).toBe(documentPosition);
    }
  }
  for (const height of [720, 1200]) {
    await page.setViewportSize({ width: 1440, height });
    for (const top of [0, 900, Number.MAX_SAFE_INTEGER]) {
      await page.evaluate((top) => window.scrollTo(0, top), top);
      await expectAlignedDivider();
    }
  }
});

test("file navigation stays joined to Code and Blame when the explorer toggles while scrolled", async ({
  page,
}) => {
  for (const width of [1440, 785]) {
    await page.setViewportSize({ width, height: 900 });
    await page.goto("/team/project/blob/main/src/navigation.rs#L82");
    await expect(
      page.locator('.file-source-code [data-line="82"]'),
    ).toBeInViewport();
    await page
      .getByRole("button", { name: "Close file tree", exact: true })
      .click();
    await page.evaluate(() =>
      window.scrollTo({ top: 1200, behavior: "instant" }),
    );

    const navigation = page.locator(".file-navigation");
    const toolbar = page.locator(".file-panel > .panel-header");
    const joinedHeader = async () => {
      await expect
        .poll(() =>
          navigation.evaluate((node) => node.getBoundingClientRect().top),
        )
        .toBe(0);
      await expect
        .poll(async () => {
          const [row, controls] = await Promise.all([
            navigation.boundingBox(),
            toolbar.boundingBox(),
          ]);
          return Math.abs(controls!.y - row!.y - row!.height);
        })
        .toBeLessThanOrEqual(1);
    };
    await joinedHeader();
    const openTree = page.getByRole("button", {
      name: "Open file tree",
      exact: true,
    });
    await expect(openTree).toBeInViewport();
    await page.getByRole("button", { name: "Blame", exact: true }).click();
    await expect(page.getByLabel("Blame view", { exact: true })).toBeVisible();
    await joinedHeader();
    await page.getByRole("button", { name: "Code", exact: true }).click();
    await expect(
      page.locator('.file-source-code [data-line="82"]'),
    ).toBeInViewport();
    await joinedHeader();
    await openTree.click();
    await joinedHeader();
    await expect(
      page.locator('.file-source-code [data-line="82"]'),
    ).toBeInViewport();
    if (width > 900) {
      const symbols = page.getByRole("complementary", { name: "Code symbols" });
      await expect
        .poll(async () => {
          const [pane, controls] = await Promise.all([
            symbols.boundingBox(),
            toolbar.boundingBox(),
          ]);
          return Math.abs(pane!.y - controls!.y);
        })
        .toBe(0);
      const [controls, pane] = await Promise.all([
        toolbar.boundingBox(),
        symbols.boundingBox(),
      ]);
      expect(controls!.x + controls!.width).toBeLessThanOrEqual(pane!.x);
    }
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBeLessThanOrEqual(width);
    await page.getByRole("button", { name: "Top", exact: true }).click();
    await expect.poll(() => page.evaluate(() => window.scrollY)).toBe(0);
    await expect(
      page.getByRole("button", { name: "Top", exact: true }),
    ).toBeHidden();
  }
});

test("a citation highlights only the selected source lines with readable syntax colors", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/src/lib.rs#L7-L9");
  const lines = page.locator(".file-source-code [data-code-symbol-target]");
  await expect(lines).toHaveCount(3);
  await expect(lines.first()).toHaveAttribute("data-line", "7");
  await expect(lines.last()).toHaveAttribute("data-line", "9");
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expect(lines).toHaveCount(3);
  await expectNoAccessibilityViolations(page);
});

test("symbol and line-hash navigation preserve the source horizontal scroll position", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1133, height: 900 });
  await page.goto("/team/project/blob/main/src/navigation.rs#L82");
  const source = page.locator(".file-source-code [data-code]");
  const target = page.locator('.file-source-code [data-line="82"]');
  await expect(target).toBeInViewport();
  await expect(source).toHaveJSProperty("scrollLeft", 0);
  const symbols = page.getByRole("complementary", { name: "Code symbols" });

  for (const offset of [0, 120]) {
    await source.evaluate((node, left) => {
      node.scrollLeft = left;
    }, offset);
    await page.evaluate(() => window.scrollTo({ top: 0, behavior: "instant" }));
    await symbols
      .getByRole("button", { name: "navigate function 82", exact: true })
      .click();
    await expect(target).toHaveAttribute("data-code-symbol-target", "true");
    await expect(target).toBeInViewport();
    await expect
      .poll(() =>
        target.evaluate((node) =>
          Math.abs(
            node.getBoundingClientRect().top +
              node.getBoundingClientRect().height / 2 -
              innerHeight / 2,
          ),
        ),
      )
      .toBeLessThanOrEqual(1);
    await expect(source).toHaveJSProperty("scrollLeft", offset);
    await symbols
      .getByRole("button", { name: "All symbols", exact: true })
      .click();
  }
  await expect(page).toHaveURL(/#L82$/);
});

test("long file breadcrumbs keep complete entry names on one line and leave copying reachable", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const path =
    "source/commands/history_recovery/fixtures/layered_catalog_reconstruction_tests.rs";
  await page.setViewportSize({ width: 917, height: 1314 });
  await page.goto(`/team/project/blob/main/${path}`);
  const trail = page.getByRole("navigation", {
    name: "File path",
    exact: true,
  });
  await expect(trail).toBeVisible();
  const entries = await trail.locator("a, strong").evaluateAll((elements) =>
    elements.map((element) => {
      const range = document.createRange();
      range.selectNodeContents(element);
      return {
        lines: range.getClientRects().length,
        width: element.clientWidth,
        full: element.scrollWidth,
      };
    }),
  );
  expect(entries.length).toBeGreaterThan(3);
  expect(
    entries.every((entry) => entry.lines === 1 && entry.width >= entry.full),
  ).toBe(true);
  await expect(trail.locator("strong")).toBeInViewport({ ratio: 1 });
  await page.getByRole("button", { name: "Copy path", exact: true }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(path);
  await page.setViewportSize({ width: 390, height: 844 });
  await selectDarkTheme(page);
  await expect(
    page.getByRole("separator", { name: "Resize symbols pane" }),
  ).toHaveCount(0);
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
});

test("SQL workbench shares form controls and keeps chart axes keyboard accessible", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "metrics.csv": {
      text: null,
      bytes: strToU8(
        "name,category,score,count\nalpha,primary,0.91,2\nbeta,secondary,0.98,5\n",
      ),
    },
  });
  await page.goto("/team/project/blob/main/metrics.csv");
  const workbench = page.getByRole("region", {
    name: "metrics.csv query workbench",
  });
  await expect(workbench.getByRole("cell", { name: "alpha" })).toBeVisible();
  const editor = workbench.getByRole("textbox", { name: "SQL query" });
  const surface = workbench.locator(".sql-editor");
  const search = workbench.locator(".data-search");
  await workbench.getByRole("searchbox", { name: "Search rows" }).fill("beta");
  await expect(workbench.getByRole("cell", { name: "alpha" })).toHaveCount(0);
  await workbench.getByRole("searchbox", { name: "Search rows" }).clear();
  await expect(surface).toHaveCSS(
    "border-radius",
    await search.evaluate((node) => getComputedStyle(node).borderRadius),
  );
  await expect(surface).toHaveCSS("border-width", "1px");
  await editor.focus();
  await expect(surface).toHaveCSS("box-shadow", /0px 0px 0px 2px/);
  await expect(workbench.locator(".cm-editor")).toHaveCSS(
    "outline-style",
    "none",
  );
  const label = workbench.getByRole("combobox", { name: "Label", exact: true });
  const value = workbench.getByRole("combobox", { name: "Value", exact: true });

  for (const [width, theme] of [
    [1280, "light"],
    [390, "dark"],
  ] as const) {
    await page.setViewportSize({ width, height: 900 });
    await selectTheme(page, theme);
    await workbench.getByRole("button", { name: "Chart", exact: true }).click();
    await expect(
      workbench.getByRole("combobox", { name: "Label", exact: true }),
    ).toHaveText("name");
    await label.press("ArrowDown");
    const category = page.getByRole("option", {
      name: "category",
      exact: true,
    });
    await category.focus();
    await category.press("Enter");
    await expect(label).toBeFocused();
    await expect(label).toHaveText("category");
    await expect(
      workbench
        .getByRole("img", { name: "Bar chart for query result" })
        .locator("svg"),
    ).toBeVisible();
    await value.press("ArrowDown");
    await expect(
      page.getByRole("option", { name: "category", exact: true }),
    ).toHaveCount(0);
    const count = page.getByRole("option", { name: "count", exact: true });
    await count.focus();
    await count.press("Enter");
    await expect(value).toBeFocused();
    await expect(value).toHaveText("count");
    await workbench.getByRole("button", { name: "Table", exact: true }).click();
    await workbench.getByRole("button", { name: "Chart", exact: true }).click();
    await expect(label).toHaveText("category");
    await expect(value).toHaveText("count");
    await expect(
      workbench
        .getByRole("img", { name: "Bar chart for query result" })
        .locator("svg"),
    ).toBeVisible();
    const chartData = workbench.getByText("Chart data", { exact: true });
    await chartData.click();
    await expect(
      workbench.getByRole("row", { name: "primary 2" }),
    ).toBeVisible();
    const chartKind = workbench.getByRole("combobox", {
      name: "Chart type",
      exact: true,
    });
    await chartKind.click();
    await page.getByRole("option", { name: "Donut", exact: true }).click();
    await expect(
      workbench
        .getByRole("img", { name: "Donut for query result" })
        .locator("svg"),
    ).toBeVisible();
    await chartKind.click();
    await page.getByRole("option", { name: "Bar chart", exact: true }).click();
    await expect(
      workbench.locator(
        "select:visible, input:not([data-slot]):visible, button:not([data-slot]):visible",
      ),
    ).toHaveCount(0);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    expect(
      await editor
        .locator(".cm-line")
        .first()
        .evaluate((line) => {
          return (
            getComputedStyle(line, "::selection").color ===
            getComputedStyle(line).color
          );
        }),
    ).toBe(true);
    await expectNoAccessibilityViolations(page);
  }
});

test("SQL results share search and order across the table, chart and downloads", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "survey.csv": {
      text: null,
      bytes: strToU8(
        "site,period,sightings\nHarbour,morning,12\nReef,morning,7\nLagoon,morning,4\nHarbour,evening,8\nReef,evening,11\nLagoon,evening,6\n",
      ),
    },
  });
  await page.goto("/team/project/blob/main/survey.csv");
  const workbench = page.getByRole("region", {
    name: "survey.csv query workbench",
  });
  const search = workbench.getByRole("searchbox", { name: "Search rows" });
  const column = workbench.getByRole("columnheader", { name: "sightings" });
  const csv = workbench.getByRole("button", {
    name: "Download query result as CSV",
  });
  await search.fill(" hArBoUr ");
  await column.getByRole("button").click();
  await expect(workbench.getByRole("cell", { name: "Harbour" })).toHaveCount(2);
  await workbench.getByRole("button", { name: "Chart", exact: true }).click();
  await expect(workbench.getByText(/2 matching · 6 loaded/)).toBeVisible();
  await workbench.getByText("Chart data", { exact: true }).click();
  await expect(
    workbench.getByRole("row", { name: "Harbour 20 2" }),
  ).toBeVisible();

  async function downloadRows(name: string) {
    const done = page.waitForEvent("download");
    await csv.click();
    await page.getByRole("menuitem", { name }).click();
    const file = await done;
    return readFile(await file.path(), "utf8");
  }
  expect(await downloadRows("Filtered rows · 2")).toBe(
    "site,period,sightings\r\nHarbour,evening,8\r\nHarbour,morning,12",
  );
  const all = await downloadRows("All loaded rows · 6");
  expect(all.split("\r\n").slice(1)).toEqual([
    "Lagoon,morning,4",
    "Lagoon,evening,6",
    "Reef,morning,7",
    "Harbour,evening,8",
    "Reef,evening,11",
    "Harbour,morning,12",
  ]);
  await workbench.getByRole("button", { name: "Table", exact: true }).click();
  await expect(search).toHaveValue(" hArBoUr ");
  await expect(column).toHaveAttribute("aria-sort", "ascending");
  await page.setViewportSize({ width: 390, height: 844 });
  await workbench.getByRole("button", { name: "Chart", exact: true }).click();
  await search.fill("absent");
  await expect(
    workbench.getByText("No loaded rows match this search."),
  ).toBeVisible();
  await expect(
    workbench.getByRole("region", { name: "Query result chart" }),
  ).toHaveCount(0);
  await csv.click();
  await expect(
    page.getByRole("menuitem", { name: "Filtered rows · 0" }),
  ).toBeDisabled();
  await expect(
    page.getByRole("menuitem", { name: "All loaded rows · 6" }),
  ).toBeEnabled();
  await page.keyboard.press("Escape");
  await workbench.getByRole("button", { name: "Clear search" }).click();
  await expect(search).toBeFocused();
  await expect(workbench.getByText("6 of 6 result rows charted")).toBeVisible();
});

test("SQL filtering spans pages within the result cap and resets on a new run", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "metrics.csv": { text: null, bytes: strToU8("name,value\nalpha,1\n") },
  });
  await page.goto("/team/project/blob/main/metrics.csv");
  const workbench = page.getByRole("region", {
    name: "metrics.csv query workbench",
  });
  const search = workbench.getByRole("searchbox", { name: "Search rows" });
  await expect(search).toBeVisible();
  const editor = workbench.getByRole("textbox", { name: "SQL query" });
  await editor.fill(
    "SELECT i::INTEGER AS n, CASE WHEN i % 2 = 0 THEN 'even' ELSE 'odd' END AS parity FROM range(1100) t(i)",
  );
  const run = workbench.getByRole("button", { name: "Run query" });
  await run.click();
  await expect(workbench.getByText(/1,000 row cap/)).toBeVisible();
  await search.fill("even");
  const grid = workbench.locator(".data-grid-scroll");
  const next = workbench.getByRole("button", { name: "Next", exact: true });
  const previous = workbench.getByRole("button", {
    name: "Previous",
    exact: true,
  });
  const bottom = () =>
    grid.evaluate((el) => {
      el.scrollTop = el.scrollHeight;
      return el.scrollTop;
    });
  expect(await bottom()).toBeGreaterThan(0);
  await next.click();
  await expect(
    grid.getByRole("rowheader", { name: "101", exact: true }),
  ).toBeInViewport();
  await expect(grid).toHaveJSProperty("scrollTop", 0);
  await page.setViewportSize({ width: 390, height: 844 });
  await workbench.getByRole("button", { name: "Full screen results" }).click();
  expect(await bottom()).toBeGreaterThan(0);
  await previous.click();
  await expect(grid).toHaveJSProperty("scrollTop", 0);
  await expect(
    grid.getByRole("rowheader", { name: "1", exact: true }),
  ).toBeInViewport();
  await next.click();
  await expect(
    workbench.getByRole("dialog", { name: "SQL results" }),
  ).toHaveJSProperty("scrollTop", 0);
  await workbench.getByRole("button", { name: "Exit full screen" }).click();
  await page.setViewportSize({ width: 1280, height: 720 });
  await workbench.getByRole("button", { name: "Chart", exact: true }).click();
  await expect(
    workbench.getByText("40 of 500 result rows charted · 460 omitted"),
  ).toBeVisible();
  const done = page.waitForEvent("download");
  await workbench
    .getByRole("button", { name: "Download query result as JSON" })
    .click();
  await page.getByRole("menuitem", { name: "Filtered rows · 500" }).click();
  const file = await done;
  expect(file.suggestedFilename()).toBe("metrics-query-filtered.json");
  expect(JSON.parse(await readFile(await file.path(), "utf8"))).toEqual(
    Array.from({ length: 500 }, (_, i) => ({ n: i * 2, parity: "even" })),
  );
  await workbench.getByRole("button", { name: "Table", exact: true }).click();
  await expect(workbench.getByText("Page 2 of 5")).toBeVisible();
  await expect(
    workbench.getByRole("button", { name: /Recent runs.*1/ }),
  ).toBeVisible();
  await run.click();
  await expect(search).toHaveValue("");
  await expect(workbench.getByText("Page 1 of 10")).toBeVisible();
});

test("mobile SQL schema fits long column names and types without horizontal scrolling", async ({
  page,
}) => {
  const SQL = await initSqlJs();
  const database = new SQL.Database();
  const column = "timestamp_of_first_confirmed_observation";
  database.run(`
    CREATE TABLE survey (site TEXT, period TEXT, sightings INTEGER);
    CREATE TABLE visits (${column} TIMESTAMP WITH TIME ZONE NOT NULL);
  `);
  const bytes = database.export();
  database.close();
  await routePreviewFiles(page, { "survey.sqlite": { text: null, bytes } });
  await page.goto("/team/project/blob/main/survey.sqlite");
  const schema = page.getByRole("complementary", { name: "Dataset schema" });
  const field = schema.getByTitle(`Insert ${column} into the query`);
  await expect(field).toContainText("timestamp with time zone");
  await page.setViewportSize({ width: 390, height: 844 });
  const toggle = schema.getByRole("button", { name: /^Schema/ });
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await toggle.press("Enter");
  for (const width of [390, 320]) {
    await page.setViewportSize({ width, height: 844 });
    await expect(field).toBeVisible();
    expect(
      await schema
        .locator("ol, button, button span, button code")
        .evaluateAll((elements) =>
          elements
            .filter((el) => el.scrollWidth > el.clientWidth)
            .map((el) => el.textContent),
        ),
    ).toEqual([]);
  }
  await field.click();
  await expect(page.getByRole("textbox", { name: "SQL query" })).toContainText(
    `"${column}"`,
  );
});

test("SQL charts and exports keep adjacent large integer IDs distinct across engines", async ({
  page,
}) => {
  const SQL = await initSqlJs();
  const db = new SQL.Database();
  db.run("CREATE TABLE data(n INTEGER); INSERT INTO data VALUES(1)");
  const sqlite = db.export();
  db.close();
  await routePreviewFiles(page, {
    "ids.csv": { text: null, bytes: strToU8("n\n1\n") },
    "ids.sqlite": { text: null, bytes: sqlite },
  });
  const ids = ["9007199254740992", "9007199254740993"];
  for (const extension of ["csv", "sqlite"]) {
    await page.goto(`/team/project/blob/main/ids.${extension}`);
    const bench = page.getByRole("region", {
      name: `ids.${extension} query workbench`,
    });
    await expect(
      bench.getByRole("table", { name: "Query results" }),
    ).toBeVisible();
    await bench
      .getByRole("textbox", { name: "SQL query" })
      .fill(
        "SELECT 9007199254740992 AS id, 12 AS n UNION ALL SELECT 9007199254740993, 8",
      );
    await bench.getByRole("button", { name: "Run query" }).click();
    for (const name of ids)
      await expect(
        bench.getByRole("cell", { name, exact: true }),
      ).toBeVisible();
    const done = page.waitForEvent("download");
    await bench
      .getByRole("button", { name: "Download query result as JSON" })
      .click();
    const file = await done;
    expect(JSON.parse(await readFile(await file.path(), "utf8"))).toEqual([
      { id: ids[0], n: 12 },
      { id: ids[1], n: 8 },
    ]);
    await bench.getByRole("button", { name: "Chart", exact: true }).click();
    await expect(bench.getByText(/Large integers in id/)).toBeVisible();
    await expect(
      bench.getByRole("combobox", { name: "Value", exact: true }),
    ).toHaveText("n");
    await bench.getByText("Chart data", { exact: true }).click();
    const values = bench.getByRole("region", { name: "Chart values" });
    for (const name of ids)
      await expect(
        values.getByRole("cell", { name, exact: true }),
      ).toBeVisible();
    await bench.getByRole("button", { name: "Table", exact: true }).click();
  }
});

test("Explain preserves query plans and the compact SQL header across engines", async ({
  page,
}) => {
  const SQL = await initSqlJs();
  const database = new SQL.Database();
  database.run(
    "CREATE TABLE data (name TEXT, score REAL); INSERT INTO data VALUES ('alpha', 1), ('beta', 2)",
  );
  const sqlite = database.export();
  database.close();
  await routePreviewFiles(page, {
    "plan.csv": { text: null, bytes: strToU8("name,score\nalpha,1\nbeta,2\n") },
    "plan.sqlite": { text: null, bytes: sqlite },
  });
  let releaseCsv = () => {};
  const csvReady = new Promise<void>((resolve) => {
    releaseCsv = resolve;
  });
  await page.route(
    (url) =>
      url.pathname.endsWith("/blob") &&
      url.searchParams.get("path_hex") === pathHex("plan.csv"),
    async (route) => {
      await csvReady;
      await route.fallback();
    },
  );
  const join =
    "SELECT a.name, b.score FROM data a JOIN data b ON a.score = b.score";
  for (const extension of ["csv", "sqlite"]) {
    await page.goto(`/team/project/blob/main/plan.${extension}`);
    const workbench = page.getByRole("region", {
      name: `plan.${extension} query workbench`,
    });
    const editor = workbench.getByRole("textbox", { name: "SQL query" });
    const explain = workbench.getByRole("button", {
      name: "Explain",
      exact: true,
    });
    try {
      if (extension === "csv") await expect(explain).toBeDisabled();
      await editor.press("ControlOrMeta+a");
      await page.keyboard.insertText(join);
      await expect(editor).toHaveText(join);
    } finally {
      releaseCsv();
    }
    await expect(
      workbench.getByRole("cell", { name: "alpha", exact: true }),
    ).toBeVisible();
    await expect(editor).toHaveText(join);
    await explain.click();
    const plan = workbench.getByRole("region", {
      name: "Query plan",
      exact: true,
    });
    await expect(plan).toBeVisible();
    await expect(
      workbench.getByRole("button", { name: "Chart", exact: true }),
    ).toHaveCount(0);
    await expect(
      workbench.getByText("Local data workbench", { exact: true }),
    ).toHaveCount(0);
    await expect(workbench.locator(".data-query-heading")).toContainText(
      extension === "sqlite" ? "SQLite" : "DuckDB",
    );
    await expect(editor).toHaveAccessibleDescription(/Read-only.*Ctrl\+Space/);
    if (extension === "csv") {
      const diagram = plan.locator("pre");
      await expect(diagram).toContainText("HASH_JOIN");
      await expect(diagram).toHaveCSS("white-space", "pre");
      expect((await diagram.innerText()).split("\n").length).toBeGreaterThan(
        10,
      );
      expect((await diagram.boundingBox())!.height).toBeGreaterThan(100);
    } else {
      await expect(
        plan.getByRole("columnheader", { name: "detail", exact: true }),
      ).toBeVisible();
      await expect(plan).toContainText("SCAN");
    }
    for (const [width, theme] of [
      [1280, "light"],
      [390, "dark"],
    ] as const) {
      await page.setViewportSize({ width, height: 900 });
      await selectTheme(page, theme);
      expect(
        await page.evaluate(() => document.documentElement.scrollWidth),
      ).toBeLessThanOrEqual(width);
      await expectNoAccessibilityViolations(page);
    }
    await editor.press("ControlOrMeta+a");
    await page.keyboard.insertText("SELECT missing_column FROM data");
    await workbench
      .getByRole("button", { name: "Run query", exact: true })
      .click();
    await expect(workbench.getByRole("alert")).toContainText(
      "Query did not run",
    );
    await expect(plan).toBeVisible();
    await expect(workbench.getByText(/Showing an earlier plan/)).toBeVisible();
    await workbench.getByRole("button", { name: "Restore SQL" }).click();
    await expect(editor).toHaveText(join);
    await expect(workbench.getByRole("alert")).toHaveCount(0);
    await expect(workbench.getByText("SQL edited.")).toHaveCount(0);
    await workbench
      .getByRole("button", { name: "Count rows", exact: true })
      .click();
    await workbench
      .getByRole("button", { name: "Run query", exact: true })
      .click();
    await expect(
      workbench.getByRole("cell", { name: "2", exact: true }),
    ).toBeVisible();
    await expect(plan).toHaveCount(0);
    await expect(
      workbench.getByRole("button", { name: "Chart", exact: true }),
    ).toBeVisible();
  }
});

test("delimited workbenches preserve encoded text and align their headers", async ({
  page,
}) => {
  test.setTimeout(60_000);
  const columns = [
    "name",
    "amount (£)",
    ...Array.from({ length: 10 }, (_, index) => `field_${index}`),
  ];
  const csv = `${columns.join(",")}\ncafé,10,${Array(10).fill("1").join(",")}\n`;
  const latin1 = Uint8Array.from(csv, (character) => character.charCodeAt(0));
  const tsv = "name\tamount (£)\ncafé\t10\n";
  const utf16 = new Uint8Array(2 + tsv.length * 2);
  const units = new DataView(utf16.buffer);
  units.setUint16(0, 0xfeff, true);
  for (let index = 0; index < tsv.length; index++)
    units.setUint16(2 + index * 2, tsv.charCodeAt(index), true);
  const rangeRequests: string[] = [];
  page.on("request", (request) => {
    if (
      request.url().includes("/blob?") &&
      new URL(request.url()).searchParams.get("path_hex") ===
        pathHex("large.csv")
    )
      rangeRequests.push(request.headers()["range"] ?? "");
  });
  await routePreviewFiles(page, {
    "encoded.csv": { text: null, bytes: latin1 },
    "encoded.tsv": { text: null, bytes: utf16 },
    "large.csv": {
      text: null,
      bytes: strToU8("name,value\nlarge,1\n"),
      size: 5 * 1024 * 1024 * 1024,
    },
  });
  for (const name of ["encoded.csv", "encoded.tsv"]) {
    await page.goto(`/team/project/blob/main/${name}`);
    const workbench = page.getByRole("region", {
      name: `${name} query workbench`,
    });
    await expect(
      workbench.getByRole("columnheader", { name: "amount (£)", exact: true }),
    ).toBeVisible();
    await expect(
      workbench.getByRole("cell", { name: "café", exact: true }),
    ).toBeVisible();
    for (const width of [1440, 900]) {
      await page.setViewportSize({ width, height: 1000 });
      await expect
        .poll(() =>
          workbench.evaluate((node) => {
            const schema = node
              .querySelector(".data-schema-heading")!
              .getBoundingClientRect();
            const result = node
              .querySelector(".data-results-toolbar")!
              .getBoundingClientRect();
            return Math.abs(schema.height - result.height);
          }),
        )
        .toBeLessThanOrEqual(1);
    }
    await page.setViewportSize({ width: 640, height: 1000 });
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBeLessThanOrEqual(640);
    await expect(
      workbench.getByRole("button", { name: "Table", exact: true }),
    ).toBeVisible();
    await page.setViewportSize({ width: 1440, height: 1000 });
    await workbench.getByRole("button", { name: "Chart", exact: true }).click();
    await expect(
      workbench.getByRole("region", { name: "Query result chart" }),
    ).toBeVisible();
    await expectNoAccessibilityViolations(page);
    await workbench.getByRole("button", { name: "Table", exact: true }).click();
  }
  await page.goto("/team/project/blob/main/large.csv");
  await expect(
    page.getByRole("cell", { name: "large", exact: true }),
  ).toBeVisible();
  expect(rangeRequests.some((value) => value.startsWith("bytes="))).toBe(true);
});

function sampleGlb(count = 3) {
  const positionSize = count * 12;
  const bufferSize = positionSize + 32;
  const json = JSON.stringify({
    asset: { version: "2.0" },
    scene: 0,
    scenes: [{ nodes: [0] }],
    nodes: [{ mesh: 0 }],
    meshes: [{ primitives: [{ attributes: { POSITION: 0 }, material: 0 }] }],
    materials: [
      {
        doubleSided: true,
        pbrMetallicRoughness: {
          baseColorFactor: [1, 0.3, 0.1, 1],
          metallicFactor: 0,
        },
      },
    ],
    buffers: [{ byteLength: bufferSize }],
    bufferViews: [
      { buffer: 0, byteOffset: 0, byteLength: positionSize },
      { buffer: 0, byteOffset: positionSize, byteLength: 8 },
      { buffer: 0, byteOffset: positionSize + 8, byteLength: 24 },
    ],
    accessors: [
      {
        bufferView: 0,
        componentType: 5126,
        type: "VEC3",
        count,
        min: [-1, -1, 0],
        max: [1, 1, 0],
      },
      {
        bufferView: 1,
        componentType: 5126,
        type: "SCALAR",
        count: 2,
        min: [0],
        max: [1],
      },
      { bufferView: 2, componentType: 5126, type: "VEC3", count: 2 },
    ],
    animations: [
      {
        name: "Slide",
        channels: [{ sampler: 0, target: { node: 0, path: "translation" } }],
        samplers: [{ input: 1, output: 2 }],
      },
    ],
  });
  const len = Math.ceil(json.length / 4) * 4;
  const bin = new Uint8Array(28 + len + bufferSize);
  const view = new DataView(bin.buffer);
  [0x46546c67, 2, bin.length, len, 0x4e4f534a].forEach((n, i) =>
    view.setUint32(i * 4, n, true),
  );
  bin.set(strToU8(json.padEnd(len)), 20);
  view.setUint32(len + 20, bufferSize, true);
  view.setUint32(len + 24, 0x004e4942, true);
  const positions = new Float32Array(bin.buffer, len + 28);
  positions.set([-1, -1, 0, 1, -1, 0, 0, 1, 0]);
  positions.set([0, 1, 0, 0, 0, 1, 0, 0], count * 3);
  return { bin, json, positions, base: len + 28 };
}

async function resumeFile(page: Page, name: string) {
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues" })
    .click();
  await expect(page).toHaveURL("/team/project/issues");
  await page
    .getByRole("link", { name: "Switch to " + name, exact: true })
    .click();
}

test("3D previews render GLB animation, linked glTF, OBJ and STL with local camera controls", async ({
  page,
}, info) => {
  const { bin, json, positions } = sampleGlb();
  const gltf = JSON.parse(json);
  gltf.buffers[0].uri = "./mesh.bin";
  gltf.images = [
    {
      uri: "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=",
    },
  ];
  gltf.textures = [{ source: 0 }];
  gltf.materials[0].pbrMetallicRoughness.baseColorTexture = { index: 0 };
  await page.addInitScript(() => {
    document.addEventListener("DOMContentLoaded", () => {
      const policy = document.createElement("meta");
      policy.httpEquiv = "Content-Security-Policy";
      policy.content =
        "connect-src 'self' https://extensions.duckdb.org; img-src 'self' data: blob:";
      document.head.append(policy);
    });
  });
  const violations: string[] = [];
  page.on("console", (msg) => {
    if (/Content Security Policy|Couldn't load texture/i.test(msg.text()))
      violations.push(msg.text());
  });
  const obj =
    "v 0 1 0\nv -1 -1 -1\nv 1 -1 -1\nv 1 -1 1\nv -1 -1 1\nf 1 2 3\nf 1 3 4\nf 1 4 5\nf 1 5 2\nf -1 -2 -3 -4";
  const stl =
    "solid x\nfacet normal 0 0 1\n outer loop\n vertex 0 0 0\n vertex 1 0 0\n vertex 0 1 0\n endloop\nendfacet\nendsolid";
  await routePreviewFiles(page, {
    "part.glb": { text: null, bytes: bin, storage: "LfsPointer" },
    "part.gltf": { text: null, bytes: strToU8(JSON.stringify(gltf)) },
    "mesh.bin": {
      text: null,
      bytes: new Uint8Array(
        positions.buffer,
        positions.byteOffset,
        positions.byteLength,
      ),
      storage: "CrabPointer",
    },
    "part.obj": { text: obj, bytes: strToU8(obj) },
    "part.stl": { text: stl, bytes: strToU8(stl) },
  });
  await page.goto("/team/project/blob/main/part.glb");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  const viewer = page.locator(".model-viewer");
  await expect(viewer).toContainText("1 triangle", { timeout: 15000 });
  const canvas = viewer.locator("canvas");
  const before = await canvas.screenshot();
  await viewer.getByRole("button", { name: "Play animation" }).click();
  await expect
    .poll(async () => before.equals(await canvas.screenshot()))
    .toBe(false);
  await viewer.getByRole("button", { name: "Pause animation" }).click();
  await page.goto("/team/project/blob/main/part.gltf");
  await expect(viewer).toContainText("1 triangle");
  expect(violations).toEqual([]);
  await page.goto("/team/project/blob/main/part.obj");
  await expect(viewer).toContainText("6 triangles");
  await viewer.screenshot({ path: info.outputPath("mesh.png") });
  const solid = await canvas.screenshot();
  await viewer.getByText("Wireframe").click();
  await canvas.press("ArrowRight");
  await expect
    .poll(async () => solid.equals(await canvas.screenshot()))
    .toBe(false);
  await resumeFile(page, "part.obj");
  await expect(viewer.getByText("Wireframe")).toHaveAttribute(
    "data-state",
    "on",
  );
  const resumed = await canvas.screenshot();
  await viewer.getByText("Solid").click();
  await expect
    .poll(async () => resumed.equals(await canvas.screenshot()))
    .toBe(false);
  await page.setViewportSize({ width: 390, height: 844 });
  await viewer.screenshot({ path: info.outputPath("mesh-mobile.png") });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
  await page.goto("/team/project/blob/main/part.stl");
  await expect(viewer).toContainText("1 triangle");
});

test("CAD preview sections and isolates STEP parts without fetching again", async ({
  page,
}) => {
  const { model } = await import("@margoengine/brep");
  const step = model.bodiesToSTEP([
    model.box("Case", [0.05, 0.024, 0.01]),
    model.box("Pin", [0.014, 0.01, 0.02]),
  ]);
  await routePreviewFiles(page, {
    "case.STP": { bytes: strToU8(step), text: null, storage: "LfsPointer" },
    "huge.igs": {
      bytes: new Uint8Array(),
      text: null,
      size: 100 * 1024 ** 2,
      storage: "CrabPointer",
    },
  });
  const reads: string[] = [];
  page.on("request", (request) => {
    if (/\/(lfs|crab)-content\?/.test(request.url())) reads.push(request.url());
  });
  const preview = page.getByRole("button", { name: "Preview", exact: true });
  await page.goto("/team/project/blob/main/case.STP");
  await preview.waitFor();
  expect(reads).toHaveLength(0);
  await preview.click();
  const viewer = page.locator(".model-viewer");
  await expect(viewer).toContainText("2 parts", { timeout: 15000 });
  const canvas = viewer.locator("canvas");
  const before = await canvas.screenshot();
  await viewer.getByRole("button", { name: "Section X" }).click();
  await viewer
    .getByRole("slider", { name: "Section position" })
    .press("ArrowRight");
  await expect(viewer).toContainText("51%");
  await expect
    .poll(async () => before.equals(await canvas.screenshot()))
    .toBe(false);
  const cut = await canvas.screenshot();
  await resumeFile(page, "case.STP");
  await expect(viewer.getByRole("slider")).toHaveValue("51");
  await expect
    .poll(async () => cut.equals(await canvas.screenshot()))
    .toBe(true);
  await viewer.getByRole("button", { name: /Isolate part/ }).click();
  await page.getByRole("searchbox", { name: "Find a part" }).fill("Pin");
  await page.getByRole("button", { name: /Part 2 · Pin/ }).click();
  await expect(viewer).toContainText("14 × 10 × 20 mm");
  await expect(viewer.getByRole("slider")).toHaveCount(0);
  await viewer.getByRole("button", { name: "Measure" }).click();
  const center = await canvas.evaluate((el) => ({
    x: el.clientWidth / 2,
    y: el.clientHeight / 2,
  }));
  await canvas.click({ position: center });
  await expect(viewer).toContainText("Pick end point");
  await canvas.click({ position: { ...center, x: center.x + 15 } });
  await expect(viewer.getByRole("status").filter({ hasText: /^≈/ })).toHaveText(
    /≈ [0-9.]+ mm/,
  );
  await viewer.getByRole("button", { name: "Show all" }).click();
  await expect(viewer).toContainText("2 parts");
  await expectNoAccessibilityViolations(page);
  expect(reads).toHaveLength(1);
  await page.goto("/team/project/blob/main/huge.igs");
  await preview.click();
  await expect(page.getByRole("alert")).toContainText("up to 40 MiB");
  expect(reads).toHaveLength(1);
});

test("CAD preview preserves IGES dimensions and IFC placements and units", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "panel.igs": {
      text: null,
      bytes: await readFile("tests/fixtures/panel.igs"),
    },
    "bay.ifc": {
      text: null,
      bytes: await readFile("tests/fixtures/bay.ifc"),
      storage: "CrabPointer",
    },
  });
  const viewer = page.locator(".model-viewer");
  await page.goto("/team/project/blob/main/panel.igs");
  await expect(viewer).toContainText("200 × 150 × 0 mm", { timeout: 15000 });
  await resumeFile(page, "panel.igs");
  const ruler = viewer.getByRole("button", { name: "Measure" });
  await ruler.click();
  const canvas = viewer.locator("canvas");
  await expect(canvas).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(viewer).toContainText("Pick end point");
  await page.keyboard.press("Shift+ArrowRight");
  await page.keyboard.press("Space");
  await expect(viewer.getByRole("status").filter({ hasText: /^≈/ })).toHaveText(
    /≈ [1-9][0-9.]* mm/,
  );
  await page.keyboard.press("Escape");
  await expect(ruler).toHaveAttribute("aria-pressed", "false");
  await page.goto("/team/project/blob/main/bay.ifc");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(viewer).toContainText("20 × 16 × 3.5 m", { timeout: 15000 });
  await viewer.getByRole("button", { name: /Isolate part/ }).click();
  await page.getByRole("button", { name: /IFCCOLUMN #29/i }).click();
  await expect(viewer).toContainText("0.55 × 0.55 × 3.2 m");
});

test.describe("CAD preview on touch screens", () => {
  test.use({ hasTouch: true, viewport: { width: 320, height: 800 } });
  test("fits section and measurement controls at narrow widths", async ({
    page,
  }) => {
    await routePreviewFiles(page, {
      "panel.igs": {
        text: null,
        bytes: await readFile("tests/fixtures/panel.igs"),
      },
    });
    await page.goto("/team/project/blob/main/panel.igs");
    const tools = page.locator(".cad-tools");
    await tools.getByRole("button", { name: "Section X" }).tap();
    await tools.getByRole("button", { name: "Measure" }).tap();
    await expect(tools).toContainText("200 × 150 × 0 mm");
    const sizes = await tools
      .locator("button,input")
      .evaluateAll((items) =>
        items.map((el) =>
          Math.min(
            el.getBoundingClientRect().width,
            el.getBoundingClientRect().height,
          ),
        ),
      );
    expect(Math.min(...sizes)).toBeGreaterThanOrEqual(44);
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth),
    ).toBeLessThanOrEqual(320);
  });
});

for (const [file, source] of [
  ["plant.step", "#1=CARTESIAN_POINT('',(1.,2.,3.));"],
  ["district.ifc", "#1=IFCCARTESIANPOINT((1.,2.,3.));"],
  ["empty.stp", ""],
  [
    "plant.iges",
    "110,1.,2.,3.,4.,5.,6.;                                       1P      1",
  ],
]) {
  test(
    "CAD preview samples a single range on request for " + file,
    async ({ page }) => {
      const size = 128 * 1024 ** 2;
      await routePreviewFiles(page, {
        [file]: {
          text: null,
          bytes: new Uint8Array(),
          size,
          storage: "CrabPointer",
        },
      });
      const ranges: string[] = [];
      const length = 4 * 1024 ** 2;
      const start = file.endsWith(".iges") ? size - length : 0;
      await page.route("**/crab-content?*", (route) => {
        ranges.push(route.request().headers().range);
        const body = Buffer.alloc(length);
        body.write([source, source.replace("1.", "8."), source, ""].join("\n"));
        return route.fulfill({
          status: 206,
          body,
          headers: {
            "content-range": `bytes ${start}-${start + length - 1}/${size}`,
          },
        });
      });
      await page.goto("/team/project/blob/main/" + file);
      await page.getByRole("button", { name: "Preview", exact: true }).click();
      const points = page.getByRole("button", {
        name: "Preview points · read 4 MiB",
      });
      await expect(points).toBeVisible();
      expect(ranges).toEqual([]);
      await points.click();
      if (!source) {
        await expect(page.getByRole("alert")).toContainText(
          "No usable 3D coordinates",
        );
        await expect(page.getByRole("button", { name: "Retry" })).toBeVisible();
        expect(ranges).toEqual([`bytes=0-${length - 1}`]);
        return;
      }
      const viewer = page.locator(".model-viewer");
      await expect(viewer).toContainText(
        "Source points only · Assembly placements not applied",
      );
      await expect(viewer.getByRole("button", { name: "Measure" })).toHaveCount(
        0,
      );
      await viewer.getByRole("button", { name: "Fit", exact: true }).click();
      expect(ranges).toEqual([`bytes=${start}-${start + length - 1}`]);
    },
  );
}

test("large stored models sample bounded geometry and reject remote glTF links", async ({
  page,
}) => {
  // Four independent preview loads precede the full 54 MB position scan.
  test.setTimeout(90_000);
  const count = 1_500_000;
  const size = 84 + count * 50;
  const stl = new Uint8Array(size);
  const view = new DataView(stl.buffer);
  view.setUint32(80, count, true);
  for (const first of [0, count - 32768]) {
    view.setFloat32(84 + first * 50 + 24, 1, true);
    view.setFloat32(84 + first * 50 + 40, 1, true);
  }
  const { json } = sampleGlb();
  const remote = JSON.parse(json);
  remote.buffers[0].uri = "https://example.invalid/remote.bin";
  const vertices = 4_500_000;
  const { bin: big, base } = sampleGlb(vertices);
  const positions = new Float32Array(big.buffer, base, vertices * 3);
  for (let i = 9; i < positions.length; i += 9)
    positions.set(positions.subarray(0, 9), i);
  await routePreviewFiles(page, {
    "large.stl": { text: null, bytes: stl, storage: "LfsPointer" },
    "native.stl": { text: null, bytes: stl, storage: "CrabPointer" },
    "native.glb": { text: null, bytes: big, storage: "CrabPointer" },
    "large.glb": { text: null, bytes: big, storage: "LfsPointer" },
    "remote.gltf": { text: null, bytes: strToU8(JSON.stringify(remote)) },
  });
  const reads: string[] = [];
  page.on("request", (req) => {
    if (req.url().includes("example.invalid")) reads.push("remote");
    if (/\/(crab|lfs)-content\?/.test(req.url()))
      reads.push(req.headers()["range"]);
  });
  for (const [file, bytes] of [
    ["native.glb", 4 * 1024 ** 2],
    ["native.stl", 84 + 131072 * 50],
  ] as const) {
    await page.goto("/team/project/blob/main/" + file);
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    await expect(page.getByRole("button", { name: /Scan shape/ })).toBeVisible({
      timeout: 20_000,
    });
    expect(reads).toEqual([`bytes=0-${bytes - 1}`]);
    reads.length = 0;
  }
  await page.goto("/team/project/blob/main/large.stl");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByText(/Sample of 1,500,000 triangles/)).toBeVisible({
    timeout: 20_000,
  });
  expect(reads).toHaveLength(4);
  expect(reads[0]).toBe(`bytes=0-${83 + 32768 * 50}`);
  for (const range of reads.slice(1)) {
    const [start, end] = range.slice(6).split("-").map(Number);
    expect(end - start + 1).toBe(32768 * 50);
  }
  reads.length = 0;
  await page.goto("/team/project/blob/main/large.glb");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByText(/Position sample/)).toBeVisible({
    timeout: 20_000,
  });
  expect(reads).toHaveLength(4);
  const bands = reads.map((range) => range.slice(6).split("-").map(Number));
  expect(bands[0]).toEqual([0, 1024 * 1024 - 1]);
  expect(bands[3][1]).toBe(base + vertices * 12 - 1);
  for (const [start, end] of bands)
    expect(end - start + 1).toBeLessThanOrEqual(1024 * 1024);
  await page.getByRole("button", { name: /Scan shape/ }).click();
  await expect(page.getByText(/Scanned positions/)).toBeVisible({
    timeout: 30000,
  });
  expect(reads.slice(4)).toEqual([`bytes=${base}-${base + vertices * 12 - 1}`]);
  await page.goto("/team/project/blob/main/remote.gltf");
  await expect(
    page.getByText("Only relative repository resources can be previewed."),
  ).toBeVisible();
  expect(reads).not.toContain("remote");
});

test("HDR exposure and KTX2 mip selection update actual preview pixels", async ({
  page,
}) => {
  const hdr = Buffer.concat([
    Buffer.from("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 1 +X 2\n"),
    Buffer.from([128, 0, 0, 128, 255, 255, 255, 128]),
  ]);
  const ktx = new Uint8Array(152);
  ktx.set([171, 75, 84, 88, 32, 50, 48, 187, 13, 10, 26, 10]);
  ktx[12] = 37;
  ktx[16] = 1;
  ktx[20] = ktx[24] = 2;
  ktx[36] = 1;
  ktx[40] = 2;
  ktx[80] = 136;
  ktx[88] = ktx[96] = 16;
  ktx[104] = 128;
  ktx[112] = ktx[120] = 4;
  ktx.set([0, 255, 0, 255], 128);
  ktx.set([255, 0, 0, 255], 136);
  await routePreviewFiles(page, {
    "map.hdr": { text: null, bytes: hdr },
    "tile.ktx2": { text: null, bytes: ktx },
  });
  const pixel = () =>
    page
      .locator(".image-stage canvas")
      .evaluate((node: HTMLCanvasElement) => [
        ...node.getContext("2d")!.getImageData(0, 0, 1, 1).data,
      ]);
  await page.goto("/team/project/blob/main/map.hdr");
  await expect(page.getByText("Radiance HDR · 2 × 1 px")).toBeVisible({
    timeout: 20_000,
  });
  const original = await pixel();
  await page.getByRole("button", { name: "Increase exposure" }).click();
  await expect
    .poll(async () => (await pixel())[0])
    .toBeGreaterThan(original[0]);
  await page.goto("/team/project/blob/main/tile.ktx2");
  await expect(
    page.getByText("KTX2 · RGBA8 · Mip 0 of 2 × 2 · 2 × 2 px"),
  ).toBeVisible({ timeout: 20_000 });
  expect(await pixel()).toEqual([255, 0, 0, 255]);
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Mip level" }),
    "1",
  );
  await expect(
    page.getByText("KTX2 · RGBA8 · Mip 1 of 2 × 2 · 1 × 1 px"),
  ).toBeVisible();
  expect(await pixel()).toEqual([0, 255, 0, 255]);
});

test("streamed audio renders a live waveform without a separate analysis request", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "long.wav": { text: null, bytes: sampleWav(1200), storage: "CrabPointer" },
  });
  const ranges: string[] = [];
  page.on("request", (req) => {
    if (req.url().includes("/crab-content?"))
      ranges.push(req.headers()["range"]);
  });
  await page.goto("/team/project/blob/main/long.wav");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await page.getByRole("button", { name: "Play", exact: true }).click();
  await expect(page.getByText("Live waveform", { exact: true })).toBeVisible();
  await expect
    .poll(() =>
      page
        .locator("audio")
        .evaluate((node: HTMLAudioElement) => node.currentTime),
    )
    .toBeGreaterThan(0);
  expect(ranges.length).toBeGreaterThan(0);
  for (const range of ranges) expect(range).toMatch(/^bytes=/);
});

test("media review opens a pinned timestamp issue and streams large video", async ({
  page,
}) => {
  const video = await readFile("../desktop/tests/fixtures/media/seek.webm");
  await routePreviewFiles(page, {
    "voice.wav": { text: null, bytes: sampleWav() },
    "review.webm": {
      text: null,
      bytes: video,
      storage: "LfsPointer",
      size: 3 * 1024 ** 3,
    },
  });
  await page.goto("/team/project/blob/main/voice.wav#t=1.5");
  const waveform = page.getByRole("slider", { name: "Seek on waveform" });
  await expect(waveform).toBeVisible();
  await expect(page.locator("audio")).toHaveJSProperty("currentTime", 1.5);
  await waveform.click();
  await expect(page.locator("audio")).toHaveJSProperty("currentTime", 2);
  await page.getByRole("button", { name: "New issue at time" }).click();
  await expect(
    page.getByRole("textbox", { name: "Add a description" }),
  ).toHaveValue(new RegExp("/blob/" + oid + "/voice.wav#t=2.000"));
  await page.goto("/team/project/blob/main/review.webm");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  const next = page.getByRole("button", { name: "Next frame" });
  await expect(next).toBeEnabled();
  await expect(page.locator("video")).toHaveAttribute(
    "src",
    new RegExp("lfs-content\\?rev=" + oid),
  );
  await next.click();
  await expect
    .poll(() =>
      page
        .locator("video")
        .evaluate((node: HTMLVideoElement) => node.currentTime),
    )
    .toBeCloseTo(1 / 30, 3);
  await page.setViewportSize({ width: 390, height: 844 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
});

test("texture edits preserve hidden masks and export the selected channel as PNG", async ({
  page,
}, info) => {
  const bytes = new Uint8Array(18 + 8);
  bytes[2] = 2;
  bytes.set([2, 0, 1, 0, 32, 40, 0, 0, 85, 0, 0, 0, 170, 255], 12);
  await routePreviewFiles(page, {
    "mask.tga": { text: null, bytes, storage: "LfsPointer" },
  });
  const requests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/lfs-content?")) requests.push(request.url());
  });
  await page.goto("/team/project/blob/main/mask.tga");
  await expect(
    page.getByRole("button", { name: "Pointer", exact: true }),
  ).toBeVisible();
  expect(requests).toEqual([]);
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByText("TGA · 32-bit · 2 × 1 px")).toBeVisible();
  await page.getByTitle("Red", { exact: true }).click();
  await page.getByRole("button", { name: "Flip horizontally" }).click();
  await page.getByRole("button", { name: "Rotate clockwise" }).click();
  await expect(page.getByText("TGA · 32-bit · 1 × 2 px")).toBeVisible();
  await resumeFile(page, "mask.tga");
  await expect(page.getByTitle("Red", { exact: true })).toHaveAttribute(
    "data-state",
    "on",
  );
  await expect(page.getByText("TGA · 32-bit · 1 × 2 px")).toBeVisible();
  const downloaded = page.waitForEvent("download");
  await page.getByRole("button", { name: "Export PNG" }).click();
  const png = await downloaded;
  expect(png.suggestedFilename()).toBe("mask-r.png");
  const payload = await readFile(await png.path());
  expect(
    await page.evaluate(
      async (data) => {
        const image = await createImageBitmap(
          new Blob([new Uint8Array(data)], { type: "image/png" }),
        );
        const ctx = new OffscreenCanvas(image.width, image.height).getContext(
          "2d",
        )!;
        ctx.drawImage(image, 0, 0);
        return [
          image.width,
          image.height,
          ...ctx.getImageData(0, 0, 1, 2).data,
        ];
      },
      [...payload],
    ),
  ).toEqual([1, 2, 170, 170, 170, 255, 85, 85, 85, 255]);
  await page.getByRole("button", { name: "Reset", exact: true }).click();
  await expect(page.getByText("TGA · 32-bit · 2 × 1 px")).toBeVisible();
  expect(requests).toEqual([
    expect.stringContaining(
      `/lfs-content?rev=${oid}&path_hex=${pathHex("mask.tga")}`,
    ),
  ]);
  await page.setViewportSize({ width: 390, height: 844 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await page.screenshot({ path: info.outputPath("mobile-texture.png") });
  await expectNoAccessibilityViolations(page);
});

test("large Crab DDS reads only the header and selected mip at the pinned commit", async ({
  page,
}, info) => {
  const offset = 128 + 8192 ** 2 + 4096 ** 2;
  const bytes = new Uint8Array(offset + 2048 ** 2);
  const header = new DataView(bytes.buffer);
  bytes.set(strToU8("DDS "));
  for (const [at, value] of [
    [4, 124],
    [8, 0xa1007],
    [12, 8192],
    [16, 8192],
    [28, 3],
    [76, 32],
    [80, 4],
  ])
    header.setUint32(at, value, true);
  bytes.set(strToU8("DXT5"), 84);
  for (let at = offset; at < bytes.length; at += 16) {
    bytes[at] = 255;
    header.setUint16(at + 8, 0x349c, true);
  }
  await routePreviewFiles(page, {
    "rock.dds": { text: null, bytes, storage: "CrabPointer" },
  });
  const reads: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/crab-content?")) {
      expect(request.url()).toContain(
        `/crab-content?rev=${oid}&path_hex=${pathHex("rock.dds")}`,
      );
      reads.push(request.headers()["range"]);
    }
  });
  await page.goto("/team/project/blob/main/rock.dds");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(
    page.getByText("DDS · DXT5 · Mip 2 of 8192 × 8192 · 2048 × 2048 px"),
  ).toBeVisible();
  expect(reads).toEqual(["bytes=0-127", `bytes=${offset}-${bytes.length - 1}`]);
  const stage = page.locator(".image-stage");
  expect(
    await stage.evaluate((node) => node.scrollHeight <= node.clientHeight),
  ).toBe(true);
  await page.screenshot({ path: info.outputPath("dds.png"), fullPage: true });
  await page.getByText("1:1", { exact: true }).click();
  await expect(stage.locator("canvas")).toHaveCSS("width", "2048px");
});

test("saved layers composite locally in PSD, PSB and PDF-compatible Illustrator files", async ({
  page,
}) => {
  const { writePsdUint8Array } = await import("ag-psd");
  const layer = (name: string, red: number) => ({
    name,
    imageData: {
      width: 1,
      height: 1,
      data: new Uint8ClampedArray([red, 20, 30, 255]),
    },
  });
  const doc = {
    width: 1,
    height: 1,
    children: [layer("Base", 10), layer("Signal", 240)],
  };
  const stream = "/OC /L1 BDC 1 0 0 rg 0 0 32 32 re f EMC";
  const ai = pdfObjects([
    "<< /Type /Catalog /Pages 2 0 R /OCProperties << /OCGs [5 0 R] /D << /Order [5 0 R] /ON [5 0 R] >> >> >>",
    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 32 32] /Resources << /Properties << /L1 5 0 R >> >> /Contents 4 0 R >>",
    "<< /Length " + stream.length + " >>\nstream\n" + stream + "\nendstream",
    "<< /Type /OCG /Name (Signal) >>",
  ]);
  const stored = (bytes: Uint8Array) => ({
    bytes,
    text: null,
    storage: "LfsPointer" as const,
  });
  await routePreviewFiles(page, {
    "design.psd": stored(writePsdUint8Array(doc)),
    "design.psb": stored(writePsdUint8Array(doc, { psb: true })),
    "design.ai": stored(ai),
  });
  let reads = 0;
  page.on("request", (request) => {
    if (request.url().includes("/lfs-content?")) reads++;
  });
  for (const ext of ["psd", "psb", "ai"]) {
    await page.goto("/team/project/blob/main/design." + ext);
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    if (ext !== "ai")
      await page.getByRole("button", { name: "Inspect layers" }).click();
    const box = page.getByRole("checkbox", { name: "Signal" });
    await expect(box).toBeChecked();
    const pixel = () =>
      page
        .locator(".asset-composite canvas,.pdf-page-stage canvas")
        .evaluate((el) => [
          ...(el as HTMLCanvasElement)
            .getContext("2d")!
            .getImageData(0, 0, 1, 1).data,
        ]);
    const shown = ext === "ai" ? [255, 0, 0, 255] : [240, 20, 30, 255];
    await expect.poll(pixel).toEqual(shown);
    await box.uncheck();
    await expect
      .poll(pixel)
      .toEqual(ext === "ai" ? [255, 255, 255, 255] : [10, 20, 30, 255]);
    await page.getByRole("button", { name: "Reset visibility" }).click();
    await expect.poll(pixel).toEqual(shown);
  }
  expect(reads).toBe(3);
});

test("large USDZ reads only the first range for a small root layer", async ({
  page,
}) => {
  const root = strToU8(
    '#usda 1.0\ndef Xform "Assembly"\n{\n def Mesh "Panel"\n {\n int[] faceVertexCounts = [3, 4]\n }\n}',
  );
  const bytes = zipSync(
    { "main.usda": root, "texture.png": new Uint8Array(5 * 1024 ** 2) },
    { level: 0 },
  );
  await routePreviewFiles(page, {
    "part.usdz": { bytes, text: null, storage: "CrabPointer" },
  });
  const ranges: string[] = [];
  page.on("request", (r) => {
    if (r.url().includes("/crab-content?")) ranges.push(r.headers().range);
  });
  await page.goto("/team/project/blob/main/part.usdz");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await page.getByRole("button", { name: "Meshes 1" }).click();
  await expect(page.getByText("/Assembly/Panel")).toBeVisible();
  await page
    .getByRole("searchbox", { name: "Filter entries" })
    .fill("no match");
  await expect(page.getByText("No matching entries.")).toBeVisible();
  expect(ranges).toEqual(["bytes=0-65535"]);
});

test("large Photoshop and unknown assets inspect only a bounded prefix on demand", async ({
  page,
}) => {
  const bytes = new Uint8Array(60 * 1024 ** 2);
  bytes.set(strToU8("8BPS"));
  bytes.set([0, 2], 4);
  bytes.set([0, 4, 0, 0, 16, 0, 0, 0, 32, 0, 0, 16, 0, 3], 12);
  const jpeg = await page.evaluate(async () => {
    const canvas = new OffscreenCanvas(12, 8);
    canvas.getContext("2d")!.fillRect(0, 0, 12, 8);
    const blob = await canvas.convertToBlob({ type: "image/jpeg" });
    return [...new Uint8Array(await blob.arrayBuffer())];
  });
  const data = new DataView(bytes.buffer);
  data.setUint32(30, 40 + jpeg.length + (jpeg.length % 2));
  bytes.set(strToU8("8BIM"), 34);
  data.setUint16(38, 1036);
  data.setUint32(42, 28 + jpeg.length);
  data.setUint32(46, 1);
  data.setUint32(50, 12);
  data.setUint32(54, 8);
  data.setUint32(66, jpeg.length);
  data.setUint16(70, 24);
  data.setUint16(72, 1);
  bytes.set(jpeg, 74);
  await routePreviewFiles(page, {
    "atlas.psb": { text: null, bytes, storage: "LfsPointer" },
    "level.umap": { text: null, bytes, storage: "CrabPointer" },
  });
  const reads: string[] = [];
  page.on("requestfinished", (request) => {
    if (/\/(?:crab|lfs)-content\?/.test(request.url()))
      reads.push(request.headers()["range"]);
  });
  await page.goto("/team/project/blob/main/atlas.psb");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByText("8192 × 4096 px")).toBeVisible();
  await expect(page.getByText("RGB · 16-bit")).toBeVisible();
  const image = page.getByRole("img", { name: "Thumbnail of atlas.psb" });
  await expect(image).toHaveJSProperty("naturalWidth", 12);
  await page.goto("/team/project/blob/main/level.umap");
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(page.getByText("Unreal Engine map")).toBeVisible();
  await expect(page.locator(".file-facts")).toContainText("60 MB");
  expect(reads).toEqual(["bytes=0-1048575", "bytes=0-65535"]);
});

test("unsupported DDS keeps the original download available", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "bad.dds": { text: null, bytes: new Uint8Array(128) },
  });
  await page.goto("/team/project/blob/main/bad.dds");
  await expect(
    page.getByRole("alert").filter({ hasText: "Invalid DDS header." }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Download raw file" }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Export PNG" })).toHaveCount(0);
});

test("Git LFS previews load on request and respect the stored file size", async ({
  page,
}) => {
  const markdown =
    "# Stored Markdown\n\nThe payload came from Git LFS. [Sibling document](sibling.md)";
  const names = {
    "stored.md": markdown.length,
    "oversized.md": 2 * 1024 * 1024,
    "large.csv": 51 * 1024 * 1024,
    "unknown-size.csv": undefined,
  };
  const commit = "e".repeat(40);
  const artifactReads: string[] = [];
  await page.route(
    "**/api/repos/team/project/file-preview?*",
    async (route) => {
      const path = new URL(route.request().url()).searchParams.get("path_hex");
      const file = Object.entries(names).find(
        ([name]) => pathHex(name) === path,
      );
      if (!file) return route.fallback();
      const pointer = `version https://git-lfs.github.com/spec/v1\noid sha256:${"f".repeat(64)}\nsize ${file[1] ?? 100_000_000}\n`;
      return route.fulfill({
        json: {
          oid: pathOid,
          size: pointer.length,
          stored_size: file[1],
          mode: "100644",
          classification: "LfsPointer",
          preview: { state: "inline", text: pointer },
          commit,
          generation: 1,
        } satisfies FilePreview,
      });
    },
  );
  await page.route("**/api/repos/team/project/lfs-content?*", async (route) => {
    artifactReads.push(route.request().url());
    return route.fulfill({
      body: markdown,
      contentType: "application/octet-stream",
    });
  });

  await page.goto("/team/project/blob/main/stored.md");
  await expect(
    page.getByRole("button", { name: "Pointer", exact: true }),
  ).toHaveAttribute("aria-pressed", "true");
  expect(artifactReads).toEqual([]);
  await page.getByRole("button", { name: "Preview", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Stored Markdown" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Sibling document" }),
  ).toHaveAttribute("href", `/team/project/blob/${commit}/sibling.md`);
  await expect(page.getByRole("link", { name: "Raw pointer" })).toHaveAttribute(
    "href",
    `/api/repos/team/project/blob?rev=${commit}&path_hex=${pathHex("stored.md")}`,
  );
  expect(
    new Set(artifactReads.map((url) => new URL(url).searchParams.get("rev"))),
  ).toEqual(new Set([commit]));
  const previewReads = artifactReads.length;

  for (const [name, limit] of [
    ["oversized.md", "1.0 MB"],
    ["large.csv", "50.0 MB"],
  ]) {
    await page.goto(`/team/project/blob/main/${name}`);
    await page.getByRole("button", { name: "Preview", exact: true }).click();
    await expect(
      page.getByText(`Preview is limited to ${limit}`),
    ).toBeVisible();
    await expect(
      page.getByRole("link", { name: "Download Git LFS file" }),
    ).toBeVisible();
  }
  await page.goto("/team/project/blob/main/unknown-size.csv");
  await expect(
    page.getByRole("link", { name: "Download Git LFS file" }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Preview", exact: true }),
  ).toHaveCount(0);
  expect(artifactReads).toHaveLength(previewReads);
});

test("Data Studio copies runnable private split examples at the selected commit", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  let next: { page: number; offset: number } | null = null;
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "",
              visibility: "private",
              access: "write",
            },
          ],
        },
      }),
  );
  const file = `${oid}/git/66697273742e70617271756574.parquet`;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname.endsWith("/source")) {
      expect(Object.fromEntries(searchParams)).toEqual({
        rev: oid,
        config: "reviews",
        split: "validation",
      });
      return route.fulfill({ json: { commit: oid, files: [file], next } });
    }
    return route.fulfill({
      json: pathname.endsWith("/splits")
        ? {
            commit: oid,
            card: null,
            splits: [
              {
                config: "reviews",
                split: "validation",
                files: [],
                viewer: true,
                sharded: true,
              },
            ],
          }
        : { state: "pending", job: null },
    });
  });
  await page.addInitScript(() => {
    Object.defineProperty(navigator, "clipboard", {
      value: {
        async writeText(text: string) {
          sessionStorage.setItem("copied-dataset-example", text);
        },
      },
    });
  });
  await page.goto("/team/project/datasets/main");
  const controls = page.getByRole("button", { name: "Dataset controls" });
  await expect(controls).toHaveAttribute("aria-expanded", "false");
  await controls.click();
  await page.getByRole("button", { name: "New issue for dataset" }).click();
  const description = page.getByRole("textbox", { name: "Add a description" });
  await expect(description).toHaveValue(
    new RegExp("/datasets/" + oid + "[?]config=reviews&split=validation"),
  );
  await page.keyboard.press("Escape");
  const trigger = page.getByRole("button", { name: "Use with…" });
  await trigger.click();
  await expect(page.getByRole("menuitem")).toHaveText([
    "Hugging Face Datasets",
    "pandas",
    "Polars",
    "PyArrow",
    "LanceDB",
    "NumPy",
    "PyTorch",
    "TensorFlow",
    "JAX",
    "Spark",
  ]);
  await page.getByRole("menuitem", { name: "Polars", exact: true }).click();
  const dialog = page.getByRole("dialog", { name: "Use with Polars" });
  await dialog.getByRole("button", { name: "Copy Python" }).click();
  await expect(dialog.getByRole("status")).toHaveText("Copied");
  const copied = await page.evaluate(() =>
    sessionStorage.getItem("copied-dataset-example"),
  );
  const highlighted = dialog.locator('pre[aria-label="Python example"] code');
  expect(await highlighted.textContent()).toBe(copied);
  await expect(highlighted.locator("span.text-info").first()).toBeVisible();
  await expect(highlighted.locator("span.text-success").first()).toBeVisible();
  expect(copied).toContain('sys.executable, "-m", "pip", "install",');
  expect(copied).toContain('"polars",');
  expect(copied).toContain("from datasets import load_dataset");
  expect(copied).toContain(
    `${new URL(page.url()).origin}/api/repos/team/project/datasets/content/${file}`,
  );
  expect(copied).toContain('"parquet", data_files=files');
  expect(copied).not.toContain("with requests.Session");
  expect(copied).toContain('token = getpass("Crab Git read token: ")');
  expect(copied).toContain('with_format("polars")');
  await page.keyboard.press("Escape");
  await expect(trigger).toBeFocused();

  next = { page: 1, offset: 0 };
  await trigger.click();
  await page
    .getByRole("menuitem", { name: "Hugging Face Datasets", exact: true })
    .click();
  const streaming = page.getByRole("dialog", {
    name: "Use with Hugging Face Datasets",
  });
  await expect(
    streaming.locator('pre[aria-label="Python example"] code'),
  ).toContainText("streaming=True");
  await page.keyboard.press("Escape");
  await trigger.click();
  await page.getByRole("menuitem", { name: "PyTorch", exact: true }).click();
  const large = page.getByRole("dialog", { name: "Use with PyTorch" });
  await expect(
    large.getByRole("button", { name: "Open in Python workbench" }),
  ).toHaveCount(0);
  await large.getByRole("button", { name: "Copy Python" }).click();
  const paged = await page.evaluate(() =>
    sessionStorage.getItem("copied-dataset-example"),
  );
  expect(paged).toContain('"torch",');
  expect(paged).toContain(`"rev": "${oid}"`);
  expect(paged).toContain('params.update(page=page["next"]["page"]');
  expect(paged).toContain('with_format("torch")');
  await page.keyboard.press("Escape");
  await trigger.click();
  await page.getByRole("menuitem", { name: "LanceDB", exact: true }).click();
  const lance = page.getByRole("dialog", { name: "Use with LanceDB" });
  await expect(lance).toContainText("full local copy");
  await expect(
    lance.getByRole("button", { name: "Open in Python workbench" }),
  ).toHaveCount(0);
  await lance.getByRole("button", { name: "Copy Python" }).click();
  const script = await page.evaluate(() =>
    sessionStorage.getItem("copied-dataset-example"),
  );
  expect(script).toContain('"lancedb==0.38.0"');
  expect(script).toContain(`"rev": "${oid}"`);
  expect(script).toContain('"config": "reviews"');
  expect(script).toContain('"split": "validation"');
  expect(script).toContain('token = getpass("Crab Git read token: ")');
  expect(script).toContain('page["commit"] != params["rev"]');
  expect(script).toContain('db.create_table("data"');
  expect(script).not.toContain("load_dataset");
});

async function routePythonSplit(page: Page, fromRows = false) {
  await page.route("**/api/repos/team/project/tree?*", (route) => {
    const { searchParams } = new URL(route.request().url());
    if (
      searchParams.get("path_hex") !==
      Buffer.from("workbench/python").toString("hex")
    )
      return route.fallback();
    return route.fulfill({
      status: 404,
      json: { error: { code: "not_found", message: "Path not found" } },
    });
  });
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        card: null,
        splits: [
          {
            config: "default",
            split: "train",
            viewer: true,
            sharded: true,
            files: [],
          },
        ],
      },
    }),
  );
  await page.route("**/api/repos/team/project/datasets/rows?*", (route) => {
    const { searchParams } = new URL(route.request().url());
    if (!fromRows || searchParams.get("length") === "100")
      expect(Object.fromEntries(searchParams)).toEqual({
        rev: oid,
        config: "default",
        split: "train",
        length: "100",
      });
    expect(route.request().headers()["x-crab-repository-id"]).toBeTruthy();
    return route.fulfill({
      json: {
        commit: oid,
        config: "default",
        split: "train",
        rows: [
          { row_idx: 0, row: { score: 4 } },
          { row_idx: 1, row: { score: 8 } },
        ],
        next_offset: null,
        next_cursor: "later",
      },
    });
  });
}

test("Data Studio loads and runs a tracked Python package at the selected revision", async ({
  page,
}) => {
  await routePythonSplit(page);
  let prepared = false;
  await page.route("**/api/repos/team/project/datasets/rows?*", (route) =>
    prepared
      ? route.fallback()
      : route.fulfill({ status: 202, json: { state: "pending", job: null } }),
  );
  const root = "workbench/python";
  const hex = (path: string) => Buffer.from(path).toString("hex");
  const sources: Record<string, string> = {
    [`${root}/pyproject.toml`]:
      '[project]\nname = "tracked-example"\nversion = "0.1.0"\ndependencies = []',
    [`${root}/src/metrics/run.py`]: "from .summary import total\ntotal(rows)",
    [`${root}/src/metrics/summary.py`]:
      'def total(rows):\n    return sum(row["score"] for row in rows)',
  };
  const entries: Record<string, string[]> = {
    [root]: ["pyproject.toml", "src", "dataset.parquet"],
    [`${root}/src`]: ["metrics"],
    [`${root}/src/metrics`]: ["run.py", "summary.py"],
  };
  await page.route("**/api/repos/team/project/tree?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const path = Buffer.from(params.get("path_hex") ?? "", "hex").toString();
    if (!entries[path]) return route.fallback();
    expect(params.get("rev")).toBe(oid);
    return route.fulfill({
      json: {
        commit: oid,
        next: null,
        items: entries[path].map((name) => {
          const full = `${path}/${name}`;
          return {
            path: full,
            path_hex: hex(full),
            oid: pathOid,
            kind: entries[full] ? "Tree" : "Blob",
            mode: entries[full] ? "040000" : "100644",
            size: sources[full]?.length ?? 0,
          };
        }),
      },
    });
  });
  await page.route("**/api/repos/team/project/blob?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const path = Buffer.from(params.get("path_hex") ?? "", "hex").toString();
    expect(params.get("rev")).toBe(oid);
    expect(sources[path]).toBeDefined();
    return route.fulfill({
      body: sources[path],
      headers: { "x-crab-blob-oid": pathOid },
    });
  });

  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const tree = workbench.getByRole("region", { name: "Python project files" });
  await tree.getByRole("treeitem", { name: "pyproject.toml" }).click();
  await expect(
    workbench.getByRole("textbox", {
      name: "Project configuration",
      exact: true,
    }),
  ).toContainText('name = "tracked-example"');
  await expect(tree.getByText("dataset.parquet")).toHaveCount(0);
  await expect(
    workbench.getByRole("button", { name: "Run Python", exact: true }),
  ).toBeDisabled();
  prepared = true;
  await workbench
    .getByRole("button", {
      name: "Prepare the dataset sample to run Python",
      exact: true,
    })
    .click();
  await workbench.getByRole("button", { name: "Check status" }).click();
  await workbench.getByRole("tab", { name: "run.py" }).click();
  await workbench
    .getByRole("button", { name: "Run Python", exact: true })
    .click();
  await expect(
    workbench
      .getByRole("region", { name: "Output" })
      .getByText("12", { exact: true }),
  ).toBeVisible({ timeout: 45_000 });
});

test("Data Studio opens a runnable multi-file project from its guides", async ({
  page,
}) => {
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const editor = workbench.getByRole("textbox", {
    name: "Python code",
    exact: true,
  });
  await editor.fill("original_draft = 42");
  await workbench.getByRole("button", { name: "Documents" }).click();
  await page.getByRole("menuitem", { name: "Workbench basics" }).click();
  const topics = page.getByRole("navigation", { name: "Python guide topics" });
  await topics
    .getByRole("button", { name: "Projects and Git commits" })
    .click();
  const guide = page.getByRole("dialog", { name: "Projects and Git commits" });
  await expect(
    guide.getByRole("heading", { name: "Organize modules" }),
  ).toBeVisible();
  await guide.getByRole("button", { name: "Open example" }).click();
  await expect(
    workbench.getByRole("tab", { name: "project_report.py" }),
  ).toHaveAttribute("aria-selected", "true");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByLabel("Python console")).toContainText(
    "Checked 2 sample rows",
    { timeout: 45_000 },
  );
  await workbench.getByRole("tab", { name: "analysis.py" }).click();
  await expect(editor).toHaveText("original_draft = 42");

  await page.setViewportSize({ width: 390, height: 740 });
  await workbench.getByRole("button", { name: "Workbench tools" }).click();
  await workbench.getByRole("button", { name: "Documents" }).click();
  await page.getByRole("menuitem", { name: "Workbench basics" }).click();
  await page.getByRole("combobox", { name: "Topic" }).click();
  await page
    .getByRole("option", { name: "Troubleshooting", exact: true })
    .click();
  await expect(
    page
      .getByRole("dialog", { name: "Troubleshooting" })
      .getByRole("heading", { name: "Import fails" }),
  ).toBeVisible();
});

test("Data Studio opens, restores, and closes Python tabs from the project tree", async ({
  page,
}) => {
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const tree = workbench.getByRole("region", { name: "Python project files" });
  const tabs = workbench.getByRole("tablist", { name: "Open Python files" });
  const editor = workbench.getByRole("textbox", { name: "Python code" });
  const starter = tabs.getByRole("tab", { name: "analysis.py" });
  await workbench.getByRole("button", { name: "New Python file" }).click();
  await page
    .getByRole("textbox", { name: "File path" })
    .fill("metrics/helpers.py");
  await page.getByRole("button", { name: "Create file" }).click();
  const folder = tree.getByRole("treeitem", { name: "metrics", exact: true });
  const helper = tree.getByRole("treeitem", {
    name: "helpers.py",
    exact: true,
  });
  const helperTab = tabs.getByRole("tab", { name: "helpers.py", exact: true });
  await expect(folder).toHaveAttribute("aria-expanded", "true");
  await expect(helperTab).toHaveAttribute("aria-selected", "true");
  await editor.fill("value = 5");
  await tree.getByRole("treeitem", { name: "analysis.py" }).click();
  await folder.press("ArrowLeft");
  await expect(folder).toHaveAttribute("aria-expanded", "false");
  await starter.press("ArrowRight");
  await expect(helperTab).toHaveAttribute("aria-selected", "true");
  await expect(folder).toHaveAttribute("aria-expanded", "true");
  await expect(editor).toHaveText("value = 5");
  const mod = await page.evaluate(() =>
    navigator.platform.includes("Mac") ? "Meta" : "Control",
  );
  await editor.press(`${mod}+z`);
  await expect(editor).toHaveText("");
  await editor.press(`${mod}+Shift+z`);
  await expect(editor).toHaveText("value = 5");

  await helperTab.press("Delete");
  await expect(starter).toBeFocused();
  await expect(helperTab).toHaveCount(0);
  await workbench.getByRole("button", { name: "Find Python files" }).click();
  const search = workbench.getByPlaceholder("Find Python files");
  await search.fill("helpers");
  await expect(tree.getByRole("treeitem", { name: "analysis.py" })).toHaveCount(
    0,
  );
  await helper.click();
  await expect(editor).toHaveText("value = 5");
  await workbench.getByRole("button", { name: "File actions" }).click();
  await page.getByRole("menuitem", { name: "Rename file" }).click();
  await page
    .getByRole("textbox", { name: "File path" })
    .fill("metrics/totals.py");
  await page.getByRole("button", { name: "Rename file" }).click();
  const totals = tabs.getByRole("tab", { name: "totals.py" });
  await expect(totals).toHaveAttribute("aria-selected", "true");
  await expect(tree.getByRole("treeitem", { name: "totals.py" })).toBeVisible();
  await page.reload();
  await expect(totals).toHaveAttribute("aria-selected", "true");
  await expect(editor).toHaveText("value = 5");
  await tabs.getByTitle("Close analysis.py", { exact: true }).click();
  await totals.press("Delete");
  await expect(
    workbench.getByText("Select a file from Files to start editing."),
  ).toBeFocused();
  await expect(tree.getByRole("treeitem", { name: "totals.py" })).toBeVisible();
  await expect(
    workbench.getByRole("button", { name: "Run Python" }),
  ).toBeDisabled();
});

test("Data Studio navigates draft files and project requirements from the sidebar", async ({
  page,
}) => {
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const files = workbench.getByRole("tabpanel", { name: "Files" });
  await workbench.getByRole("button", { name: "Examples" }).click();
  await page.getByRole("menuitem", { name: "Run a multi-file report" }).click();
  const item = files.getByRole("treeitem", {
    name: "project_report.py",
    exact: true,
  });
  await expect(item).toHaveAttribute("data-item-git-status", "added");
  await files.getByRole("button", { name: "Collapse folders" }).click();
  await expect(
    files.getByRole("treeitem", { name: "examples", exact: true }),
  ).toHaveAttribute("aria-expanded", "false");
  await files.getByRole("button", { name: "File actions" }).click();
  await page.getByRole("menuitem", { name: "Reveal active file" }).click();
  await expect(item).toBeVisible();
  await files.getByRole("button", { name: "Find Python files" }).click();
  const filter = files.getByRole("textbox", { name: "Find Python files" });
  await filter.fill("profile.py");
  await filter.press("Enter");
  await expect(
    workbench.getByRole("tab", { name: "profile.py", exact: true }),
  ).toHaveAttribute("aria-selected", "true");

  await workbench.getByRole("tab", { name: "Dependencies" }).click();
  const packages = workbench.getByRole("tabpanel", { name: "Dependencies" });
  await packages.getByRole("button", { name: "Edit pyproject.toml" }).click();
  await workbench
    .getByRole("textbox", { name: "Project configuration", exact: true })
    .fill(
      '[project]\nname = "sidebar-test"\nversion = "0.1.0"\ndependencies = ["numpy", "pandas", "pyarrow", "polars", "requests"]',
    );
  const requirements = packages.getByRole("list", {
    name: "Project dependencies",
  });
  await expect(requirements.getByRole("listitem")).toHaveCount(5);
  await packages
    .getByRole("textbox", { name: "Filter project packages" })
    .fill("arrow");
  await expect(requirements.getByRole("listitem")).toHaveCount(1);
  await expect(requirements).toContainText("pyarrow");
  await workbench.getByRole("tab", { name: "Files", exact: true }).click();
  await workbench.getByRole("tab", { name: "Dependencies" }).click();
  await expect(requirements.getByRole("listitem")).toHaveCount(1);
});

test("Data Studio opens the Use with browser example and runs it on the split sample", async ({
  page,
}) => {
  test.setTimeout(75_000);
  await routePythonSplit(page, true);
  await page.goto("/team/project/datasets/main");
  await page.getByRole("button", { name: "Use with…" }).click();
  await page.getByRole("menuitem", { name: "pandas", exact: true }).click();
  await page.getByRole("button", { name: "Open in Python workbench" }).click();
  const workbench = page.getByRole("region", { name: "Python workbench" });
  await expect(
    workbench.getByRole("tab", { name: "use_pandas.py" }),
  ).toHaveAttribute("aria-selected", "true");
  const studio = page.getByRole("region", { name: "Data Studio" });
  const controls = studio.getByRole("button", { name: "Dataset controls" });
  await expect(controls).toHaveAttribute("aria-expanded", "false");
  await expect(
    studio.getByText("default / train", { exact: true }),
  ).toBeVisible();
  await expect(
    studio.getByRole("combobox", { name: "Configuration" }),
  ).toBeHidden();
  await expect(studio.getByRole("button", { name: "Use with…" })).toBeHidden();
  await controls.click();
  await expect(
    studio.getByRole("combobox", { name: "Configuration" }),
  ).toBeVisible();
  await expect(
    studio.getByRole("combobox", { name: "Split", exact: true }),
  ).toBeVisible();
  await expect(
    studio.getByRole("button", { name: /Switch branches or tags/ }),
  ).toBeVisible();
  await controls.click();
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(
    workbench
      .getByRole("table", { name: "Python result" })
      .getByRole("cell", { name: "8", exact: true }),
  ).toBeVisible({ timeout: 45_000 });
  await workbench
    .getByRole("tab", { name: "analysis.py", exact: true })
    .click();
  await page.getByRole("link", { name: "Rows", exact: true }).click();
  await expect(studio.getByRole("button", { name: "Use with…" })).toBeVisible();
  await page
    .getByRole("link", { name: "Python workbench", exact: true })
    .click();
  await expect(
    workbench.getByRole("tab", { name: "analysis.py", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(controls).toHaveAttribute("aria-expanded", "false");
});

test("Data Studio resizes and docks its Python panes without leaving the workbench", async ({
  page,
}) => {
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const output = workbench.getByRole("region", { name: "Python output" });
  const editor = workbench.getByRole("textbox", { name: "Python code" });
  const filesBar = workbench.getByRole("tablist", { name: "Python project" });
  const editorBar = workbench.getByRole("tablist", {
    name: "Open Python files",
  });
  await expect(filesBar).toBeVisible();
  const filesBounds = (await filesBar.boundingBox())!;
  const editorBounds = (await editorBar.boundingBox())!;
  expect([filesBounds.y, filesBounds.height]).toEqual([
    editorBounds.y,
    editorBounds.height,
  ]);
  const fillsViewport = () =>
    workbench.evaluate((node) => {
      const bounds = node.getBoundingClientRect();
      return bounds.top > 0 && Math.abs(bounds.bottom - innerHeight) < 1;
    });
  await expect.poll(fillsViewport).toBe(true);
  await expect(
    output.getByRole("heading", { name: "Output" }),
  ).toBeInViewport();
  await page.setViewportSize({ width: 1280, height: 900 });
  await expect.poll(fillsViewport).toBe(true);

  const baseline = (await output.boundingBox())!.height;
  const separator = workbench.getByRole("separator", {
    name: "Resize output pane",
  });
  await expect(separator).toHaveAttribute("aria-orientation", "horizontal");
  await separator.press("ArrowUp");
  await expect
    .poll(async () => (await output.boundingBox())?.height)
    .toBeGreaterThan(baseline);

  await output.getByRole("button", { name: "Dock output to right" }).click();
  await expect(separator).toHaveAttribute("aria-orientation", "vertical");
  const bounds = (await separator.boundingBox())!;
  const outputWidth = (await output.boundingBox())!.width;
  await page.mouse.move(
    bounds.x + bounds.width / 2,
    bounds.y + bounds.height / 2,
  );
  await page.mouse.down();
  await page.mouse.move(bounds.x - 50, bounds.y + bounds.height / 2, {
    steps: 5,
  });
  await page.mouse.up();
  await expect
    .poll(async () => (await output.boundingBox())?.width)
    .toBeGreaterThan(outputWidth);

  await workbench
    .getByRole("button", { name: "Full screen", exact: true })
    .click();
  await expect(
    page.getByRole("dialog", { name: "Python workbench" }),
  ).toBeVisible();
  expect(
    await page
      .getByRole("link", { name: "Rows", exact: true })
      .evaluate((link) => {
        (link as HTMLElement).focus();
        return link === document.activeElement;
      }),
  ).toBe(false);
  expect(
    await workbench.evaluate((node) => {
      const bounds = node.getBoundingClientRect();
      return (
        bounds.top === 0 &&
        bounds.left === 0 &&
        bounds.width === innerWidth &&
        bounds.height === innerHeight
      );
    }),
  ).toBe(true);

  await editor.fill("work_in_progress = 42");
  await workbench.getByRole("button", { name: "Examples" }).click();
  const example = page.getByRole("menuitem", { name: "Count values" });
  await example.click();
  await expect(editor).toContainText("from collections import Counter");
  await workbench.getByRole("tab", { name: "analysis.py" }).click();
  await expect(editor).toHaveText("work_in_progress = 42");

  const documents = workbench.getByRole("button", { name: "Documents" });
  await documents.click();
  await page.getByRole("menuitem", { name: "Data and output APIs" }).click();
  const guide = page.getByRole("dialog", { name: "Data and output APIs" });
  await expect(guide.getByLabel("Python example")).toContainText(
    "display(rows[:5])",
  );
  await guide.getByRole("button", { name: "Close", exact: true }).click();
  await expect(documents).toBeFocused();
  await workbench.getByRole("button", { name: "New Python file" }).click();
  const fileDialog = page.getByRole("dialog", { name: "New Python file" });
  await fileDialog
    .getByRole("textbox", { name: "File path" })
    .fill("helpers.py");
  await fileDialog.getByRole("button", { name: "Create file" }).click();
  await editor.fill('message = "kept when exiting"');
  await expectNoAccessibilityViolations(page);
  await page.keyboard.press("Escape");
  await expect(
    workbench.getByRole("button", { name: "Full screen", exact: true }),
  ).toBeFocused();
  await expect(editor).toContainText('message = "kept when exiting"');
  await expect.poll(fillsViewport).toBe(true);

  await page.setViewportSize({ width: 390, height: 740 });
  await page.reload();
  await expect.poll(fillsViewport).toBe(true);
  await expect(
    workbench.getByRole("button", { name: "Examples" }),
  ).toBeHidden();
  await expect(output).toBeHidden();
  const datasetControls = page.getByRole("button", {
    name: "Dataset controls",
  });
  await datasetControls.click();
  await expect(
    page.getByRole("combobox", { name: "Configuration" }),
  ).toBeVisible();
  await datasetControls.click();
  const tools = workbench.getByRole("button", { name: "Workbench tools" });
  await tools.click();
  await expect(
    workbench.getByRole("button", { name: "Show files" }),
  ).toHaveAttribute("aria-expanded", "false");
  await expect(separator).toBeHidden();
  await workbench.getByRole("button", { name: "Show files" }).click();
  await expect(
    workbench.getByRole("treeitem", { name: "helpers.py" }),
  ).toBeVisible();
  await tools.click();
  await workbench
    .getByRole("button", { name: "Full screen", exact: true })
    .click();
  await expect(
    page.getByRole("dialog", { name: "Python workbench" }),
  ).toBeVisible();
  await expect(
    workbench.getByRole("button", { name: "Run Python" }),
  ).toBeInViewport();
  expect(await workbench.evaluate((node) => node.scrollWidth)).toBe(390);
});

test("Data Studio keeps the active Python session after a package download fails", async ({
  page,
}) => {
  test.setTimeout(45_000);
  await routePythonSplit(page);
  await page
    .context()
    .route("https://cdn.jsdelivr.net/pyodide/**", (route) => route.abort());
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const editor = workbench.getByRole("textbox", { name: "Python code" });
  const output = workbench.getByRole("region", { name: "Python output" });
  const run = workbench.getByRole("button", { name: "Run Python" });
  await editor.fill('session_value = 73\nprint("Original output")');
  await run.click();
  await expect(output.getByLabel("Python console")).toHaveText(
    "Original output",
    { timeout: 30_000 },
  );

  await workbench.getByRole("tab", { name: "Dependencies" }).click();
  const dependencies = workbench.getByRole("tabpanel", {
    name: "Dependencies",
  });
  await dependencies.getByLabel("Package requirement").fill("humanize");
  await dependencies.getByRole("button", { name: "Install package" }).click();
  await expect(dependencies.getByRole("alert")).toBeVisible({
    timeout: 20_000,
  });
  await expect(
    dependencies.getByRole("button", { name: "Retry update" }),
  ).toBeEnabled();
  await expect(dependencies.getByLabel("Package requirement")).toHaveValue(
    "humanize",
  );
  await expect(output.getByLabel("Python console")).toHaveText(
    "Original output",
  );
  await editor.fill("session_value + 1");
  await run.click();
  await expect(output.getByText("74", { exact: true })).toBeVisible();
});

test("Data Studio completes Pyodide package names and versions from the catalog", async ({
  page,
}) => {
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  await workbench.getByRole("tab", { name: "Dependencies" }).click();
  const input = workbench.getByRole("combobox", {
    name: "Package requirement",
  });
  const suggestions = page.getByRole("listbox", {
    name: "Package suggestions",
  });

  await workbench
    .getByRole("button", { name: "Browse Pyodide packages" })
    .click();
  await expect
    .poll(() => suggestions.getByRole("option").count())
    .toBeGreaterThan(100);
  await input.fill("sklearn");
  const scikit = suggestions.getByRole("option", { name: /scikit-learn/ });
  await expect(scikit).toBeVisible();
  await input.press("ArrowDown");
  await expect(scikit).toHaveAttribute("aria-selected", "true");
  await input.press("Enter");
  await expect(input).toHaveValue("scikit-learn");
  await expect(suggestions).toHaveCount(0);
  await expect(
    workbench.getByRole("list", { name: "Project dependencies" }),
  ).toHaveCount(0);

  await input.fill("pandas==");
  await suggestions.getByRole("option", { name: /^pandas==\d/ }).click();
  await expect(input).toHaveValue(/^pandas==\d/);
  await input.fill("crab-custom-package");
  await expect(page.getByText(/No catalog matches/)).toBeVisible();
  await expect(
    workbench.getByRole("button", { name: "Install package" }),
  ).toBeEnabled();

  await page.context().route("https://pypi.org/pypi/humanize/json", (route) =>
    route.fulfill({
      json: {
        info: { version: "4.15.0" },
        urls: [{ filename: "humanize-4.15.0-py3-none-any.whl", yanked: false }],
      },
    }),
  );
  await input.fill("humanize");
  await workbench.getByRole("button", { name: "Check on PyPI" }).click();
  await expect(
    suggestions.getByRole("option", { name: /humanize.*Pure Python wheel/ }),
  ).toBeVisible();
  await input.fill("humanize==");
  await suggestions.getByRole("option", { name: /^humanize==4.15.0/ }).click();
  await expect(input).toHaveValue("humanize==4.15.0");

  await page.setViewportSize({ width: 390, height: 760 });
  const tools = workbench.getByRole("button", { name: "Workbench tools" });
  await tools.click();
  await workbench
    .getByRole("button", { name: "Full screen", exact: true })
    .click();
  await tools.click();
  await workbench.getByRole("button", { name: "Show files" }).click();
  await input.fill("pandas");
  const mobileSuggestion = suggestions.getByRole("option", {
    name: /^pandas Pyodide/,
  });
  await expect(mobileSuggestion).toBeInViewport({ ratio: 1 });
  await mobileSuggestion.click();
  await expect(input).toHaveValue("pandas");
});

test("Data Studio loads bundled packages and browser-compatible Hugging Face Datasets", async ({
  page,
}) => {
  test.setTimeout(120_000);
  await routePythonSplit(page);
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  const examples = workbench.getByRole("button", { name: "Examples" });
  const run = workbench.getByRole("button", { name: "Run Python" });
  const result = workbench.getByRole("table", { name: "Python result" });
  await examples.click();
  await page.getByRole("menuitem", { name: "Summarize with pandas" }).click();
  await run.click();
  await expect(result.getByRole("columnheader", { name: "mean" })).toBeVisible({
    timeout: 45_000,
  });
  await workbench.getByRole("tab", { name: "Dependencies" }).click();
  const dependencies = workbench.getByRole("tabpanel", {
    name: "Dependencies",
  });
  await dependencies.getByLabel("Package requirement").fill("hugging face");
  await page.getByRole("option", { name: /^datasets/ }).click();
  await dependencies.getByRole("button", { name: "Install package" }).click();
  await expect(dependencies.getByText("Installed 5.0.0")).toBeVisible({
    timeout: 90_000,
  });
  await examples.click();
  await page
    .getByRole("menuitem", { name: "Create a Hugging Face dataset" })
    .click();
  await run.click();
  await expect(
    result.getByRole("cell", { name: "8", exact: true }),
  ).toBeVisible({ timeout: 45_000 });
});

test("Data Studio runs Python on the pinned split in a stoppable browser worker", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await routePythonSplit(page);

  const workerRequests: string[] = [];
  page.context().on("request", (request) => {
    if (request.url().includes("pyodide.asm.wasm"))
      workerRequests.push(request.url());
  });
  await page.goto("/team/project/datasets/main?panel=python");
  await expect(
    page.getByRole("button", { name: "Dataset controls" }),
  ).toHaveAttribute("aria-expanded", "false");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  await expect(workbench.getByText("First 2 rows in rows")).toBeVisible();
  expect(workerRequests).toHaveLength(0);
  const editor = workbench.getByRole("textbox", { name: "Python code" });
  const actions = workbench.getByRole("button", {
    name: "Python code actions",
  });
  await editor.fill("label = 'sample'");
  await actions.click();
  await page.getByRole("menuitem", { name: "Toggle comment" }).click();
  await expect(editor).toHaveText("# label = 'sample'");
  await actions.click();
  await page.getByRole("menuitem", { name: "Find and replace" }).click();
  await expect(workbench.getByRole("textbox", { name: "Find" })).toBeFocused();
  await page.keyboard.press("Escape");
  await actions.click();
  await expect(
    page.getByRole("menuitem", { name: "Code completion" }),
  ).toBeEnabled({ timeout: 30_000 });
  await page.keyboard.press("Escape");
  await editor.fill("# Show the first five rows.\nrows[:5]");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  const table = workbench.getByRole("table", { name: "Python result" });
  await expect(table.getByRole("cell", { name: "8", exact: true })).toBeVisible(
    { timeout: 45_000 },
  );
  expect(workerRequests.length).toBeGreaterThan(0);

  await editor.fill('total = sum(row["score"] for row in rows)\nprint(total)');
  await editor.press("Control+Enter");
  await expect(workbench.getByLabel("Python console")).toHaveText("12");
  await editor.fill("total * 2");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByText("24", { exact: true })).toBeVisible();

  await workbench.getByRole("button", { name: "Minimize output" }).click();
  const showOutput = workbench.getByRole("button", { name: "Show output" });
  await expect(showOutput).toBeFocused();
  await expect(
    workbench.getByRole("region", { name: "Python output" }),
  ).toHaveCount(0);
  await editor.fill("total * 3");
  await editor.press("Control+Enter");
  await showOutput.click();
  await expect(workbench.getByText("36", { exact: true })).toBeVisible();

  await workbench.getByRole("button", { name: "New Python file" }).click();
  await page
    .getByRole("textbox", { name: "File path" })
    .fill("metrics/summary.py");
  await page.getByRole("button", { name: "Create file" }).click();
  await editor.fill(
    'def total(rows):\n    return sum(row["score"] for row in rows)',
  );
  await workbench
    .getByRole("tab", { name: "analysis.py", exact: true })
    .click();
  await editor.fill("from metrics.summary import total\ntotal(rows)");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByText("12", { exact: true })).toBeVisible();

  await workbench.getByRole("tab", { name: "summary.py" }).click();
  await editor.fill(
    'def total(rows):\n    return 2 * sum(row["score"] for row in rows)',
  );
  await workbench
    .getByRole("tab", { name: "analysis.py", exact: true })
    .click();
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByText("24", { exact: true })).toBeVisible();

  await page.reload();
  await expect(
    workbench.getByRole("tab", { name: "summary.py" }),
  ).toBeVisible();
  await expect(editor).toContainText("from metrics.summary import total");
  await actions.click();
  await expect(
    page.getByRole("menuitem", { name: "Code completion" }),
  ).toBeEnabled({ timeout: 30_000 });
  await page.keyboard.press("Escape");

  await editor.fill("message: str = 42");
  const diagnostic = workbench.locator(".cm-lintRange-error");
  await expect(diagnostic).toHaveCount(1);
  await diagnostic.hover();
  await expect(page.getByText(/not assignable to declared type/)).toBeVisible();
  await actions.click();
  await page.getByRole("menuitem", { name: "Show problems" }).click();
  const problems = workbench.locator(".cm-panel-lint");
  await expect(problems).toContainText("not assignable to declared type");
  await problems.getByRole("button", { name: "close", exact: true }).click();

  await editor.fill('message = "sample"\nmessage.up');
  await editor.press("Control+Space");
  await expect(
    page.getByRole("option", { name: "upper", exact: true }),
  ).toBeVisible();
  await editor.press("Escape");

  await workbench
    .getByTitle("Close metrics/summary.py", { exact: true })
    .click();
  await expect(workbench.getByRole("tab", { name: "summary.py" })).toHaveCount(
    0,
  );
  await editor.fill("from metrics.summary import total\ntotal");
  await editor.press("End");
  await editor.press("ArrowLeft");
  await actions.click();
  await page.getByRole("menuitem", { name: "Go to definition" }).click();
  await expect(
    workbench.getByRole("tab", { name: "summary.py" }),
  ).toHaveAttribute("aria-selected", "true");
  await expect(editor).toContainText("def total");
  await workbench
    .getByRole("tab", { name: "analysis.py", exact: true })
    .click();
  await editor.fill("from metrics.summary import total\ntotal(");
  await actions.click();
  await page.getByRole("menuitem", { name: "Signature help" }).click();
  await expect(workbench.locator(".cm-lsp-signature-tooltip")).toContainText(
    "(rows: Unknown) -> int",
  );

  await editor.fill("from metrics.summary import total\ntotal");
  await editor.press("End");
  await editor.press("ArrowLeft");
  await actions.click();
  await page.getByRole("menuitem", { name: "Find references" }).click();
  const references = workbench.getByRole("listbox", { name: "Reference list" });
  await expect(references).toBeVisible();
  await references.press("Escape");
  await actions.click();
  await page.getByRole("menuitem", { name: "Rename symbol" }).click();
  const rename = workbench.locator(".cm-lsp-rename-panel input[name=name]");
  await rename.fill("sum_scores");
  await rename.press("Enter");
  await expect(editor).toContainText("from metrics.summary import sum_scores");
  await workbench.getByRole("tab", { name: "summary.py" }).click();
  await expect(editor).toContainText("def sum_scores");
  await workbench
    .getByRole("tab", { name: "analysis.py", exact: true })
    .click();

  // Reload starts a new worker. Confirm the saved workspace runs before
  // testing error reporting in the initialized Python session.
  await editor.fill("from metrics.summary import sum_scores\nsum_scores(rows)");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByText("24", { exact: true })).toBeVisible({
    timeout: 45_000,
  });
  await editor.fill('raise ValueError("Check the sample")');
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByRole("alert")).toContainText("Check the sample");

  await editor.fill("while True:\n    pass");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await expect(workbench.getByText("Running analysis…")).toBeVisible();
  await workbench.getByRole("button", { name: "Stop", exact: true }).click();
  await expect(
    workbench.getByText("Python session cleared.", { exact: false }),
  ).toBeVisible();

  await page.setViewportSize({ width: 390, height: 844 });
  await editor.fill("len(rows)");
  await workbench.getByRole("button", { name: "Run Python" }).click();
  await workbench.getByRole("button", { name: "Show output" }).click({
    timeout: 45_000,
  });
  await expect(workbench.getByText("2", { exact: true })).toBeVisible({
    timeout: 45_000,
  });

  await editor.fill(
    [
      'print("Before the diagram")',
      'display({"image/svg+xml": \'<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="green"/></svg>\'}, raw=True)',
      'display({"text/html": \'<strong>Analysis notes</strong><script>document.body.dataset.pythonMarkup = "ran"</script>\'}, raw=True)',
      'display({"application/json": {"total": 12}}, raw=True)',
      'display({"text/markdown": "### A flow diagram\\n" + chr(96)*3 + "mermaid\\nflowchart LR\\n    A[Load sample] --> B[Plot results]\\n" + chr(96)*3}, raw=True)',
      'display({"application/vnd.vegalite.v5+json": {"mark": "bar", "data": {"values": [{"label": "Scores", "value": 12}]}, "encoding": {"x": {"field": "label"}, "y": {"field": "value", "type": "quantitative"}}}}, raw=True)',
      'print("After the diagram")',
    ].join("\n"),
  );
  await workbench.getByRole("button", { name: "Run Python" }).click();
  const output = workbench.getByRole("region", { name: "Python output" });
  await expect(
    output.getByRole("img", { name: "Python figure" }),
  ).toBeVisible();
  await expect(output.getByText("Analysis notes")).toBeVisible();
  await expect(output.getByLabel("Python JSON")).toContainText('"total": 12');
  await expect(
    output.getByRole("heading", { name: "A flow diagram" }),
  ).toBeVisible();
  const diagram = output.locator('[data-streamdown="mermaid-block"]');
  await diagram.scrollIntoViewIfNeeded();
  await expect(
    diagram.locator('[data-streamdown="mermaid"] svg').filter({
      hasText: "Plot results",
    }),
  ).toBeVisible({ timeout: 20000 });
  await expect(
    output.getByRole("img", { name: "Python chart" }).locator("canvas"),
  ).toBeVisible();
  await expect(output.getByLabel("Python console").first()).toHaveText(
    "Before the diagram",
  );
  await expect(output.getByLabel("Python console").last()).toHaveText(
    "After the diagram",
  );
  expect(
    await page.locator("body").getAttribute("data-python-markup"),
  ).toBeNull();
  await expectNoAccessibilityViolations(page);
});

test("Data Studio pins Lance row links and finds nearest rows without Parquet actions", async ({
  page,
}) => {
  const lance = { format: "lance", path: "survey.lance", table_version: "3" };
  const selector = { config: "default", split: "train" };
  const spec = "a".repeat(64);
  const binding = {
    spec,
    search: {
      field: "vector",
      model: "survey",
      revision: "r1",
      metric: "l2",
      dimension: 2,
      columns: ["id"],
    },
    rows: 3,
    mode: "exact",
  };
  const calls: string[] = [];
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    const action = pathname.split("/").at(-1) ?? "";
    calls.push(action);
    if (action === "retrieve") {
      expect(route.request().postDataJSON()).toEqual({
        ...selector,
        rev: oid,
        spec,
        query: { row_idx: 2 },
        k: 10,
      });
      // Keep the integer tokens intact until the browser decodes the response.
      return route.fulfill({
        contentType: "application/json",
        body: `{"config":"default","split":"train","commit":"${oid}","spec":"${spec}","rows":[
          {"row_idx":0,"row":{"id":9007199254740993},"distance":1},
          {"row_idx":1,"row":{"id":9007199254740992},"distance":2}
        ]}`,
      });
    }
    expect(searchParams.get("rev")).toBe(oid);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [{ ...selector, files: [], viewer: true, lance }],
        },
      });
    if (action === "index")
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          rows: 3,
          lance,
          converted_parquet: false,
          columns: [
            { id: 1, name: "id" },
            { id: 2, name: "vector" },
          ],
        },
      });
    if (action === "search-index") return route.fulfill({ json: binding });
    const idx = Number(searchParams.get("offset"));
    const id = ["9007199254740993", "9007199254740992", "7"][idx];
    return route.fulfill({
      contentType: "application/json",
      body: `{"commit":"${oid}","config":"default","split":"train","next_offset":null,
        "rows":[{"row_idx":${idx},"row":{"id":${id},"vector":[${idx},1]}}]}`,
    });
  });
  await page.goto(
    "/team/project/datasets/main?config=default&split=train&row=3",
  );
  const inspector = page.getByRole("dialog", { name: "Row 3", exact: true });
  await expect(inspector).toBeVisible();
  await expect(
    page.getByText("Lance v3", { exact: true }).first(),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Use with…" })).toHaveCount(0);
  expect(calls).not.toContain("search-index");
  await inspector.getByText("Find similar").click();
  await inspector.getByRole("button", { name: "Find nearest rows" }).click();
  const neighbor = inspector.getByRole("link", { name: /Row 1 ·/ });
  await expect(neighbor).toContainText("9007199254740993");
  await expect(inspector.getByRole("link", { name: /Row 2 ·/ })).toContainText(
    "9007199254740992",
  );
  await expect(neighbor).toHaveAttribute("href", new RegExp(`${oid}.*row=1`));
  await neighbor.click();
  await expect(
    page.getByRole("dialog", { name: "Row 1", exact: true }),
  ).toContainText("9007199254740993");
  expect(calls).not.toContain("source");
  expect(calls).not.toContain("jobs");
});

test("LanceDB edits live rows in one draft and publishes only the reviewed proposal", async ({
  page,
}) => {
  const repository = "00000000-0000-4000-8000-000000000099";
  const parent = { rev: oid, config: "default", split: "train" };
  const lance = { format: "lance", path: "survey.lance", table_version: "3" };
  const target = { parent, branch: "refs/heads/main", table_version: "3" };
  const bytes = Buffer.alloc(901 * 1024, 9);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  const proposal = {
    ...target,
    scope: { repository, ownership_epoch: 1, placement_generation: 1 },
    request_id: "00000000-0000-4000-8000-000000000111",
    files: {
      "data/new.lance": "AQID",
      "data/large.lance": bytes.toString("base64"),
      "_transactions/3-abc.txn": "BAUG",
      "_versions/4.manifest": "BwgJ",
    },
  };
  const changes = [
    { op: "update", row_idx: 0, values: '{"scene":"Sunrise"}' },
    { op: "delete", row_idx: 1 },
    { op: "append", values: '{"scene":"Forest","id":9007199254740993}' },
  ];
  let previews = 0;
  let commits = 0;
  let uploads = 0;
  await page.route("**/api/repos/team/project/uploads/lfs**", (route) => {
    const request = route.request();
    const params = new URL(request.url()).searchParams;
    expect(request.method()).toBe("PUT");
    expect(request.headers()["x-crab-repository-id"]).toBe(repository);
    expect(params.get("sha256")).toBe(sha256);
    expect(params.get("size")).toBe(String(bytes.length));
    expect(request.postDataBuffer()?.equals(bytes)).toBe(true);
    return route.fulfill({ status: ++uploads === 1 ? 503 : 200 });
  });
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const request = route.request();
    const url = new URL(request.url());
    if (url.pathname.endsWith("/lance/preview")) {
      expect(request.headers()["x-crab-repository-id"]).toBe(repository);
      expect(request.postDataJSON()).toEqual({ ...target, changes });
      previews++;
      return route.fulfill({
        json: {
          proposal,
          diff: [
            {
              row_idx: 0,
              before: '{"scene":"Meadow","id":1}',
              after: '{"scene":"Sunrise","id":1}',
            },
            { row_idx: 1, before: '{"scene":"Lake","id":2}' },
            { after: changes[2].values },
          ],
        },
      });
    }
    if (url.pathname.endsWith("/lance/commit")) {
      expect(request.postDataJSON()).toEqual({
        ...proposal,
        files: {
          ...proposal.files,
          "data/large.lance": { sha256, size: bytes.length },
        },
      });
      if (++commits === 1) return route.abort();
      return route.fulfill({
        status: 201,
        json: {
          repository_id: repository,
          request_id: proposal.request_id,
          branch: target.branch,
          commit: pathOid,
        },
      });
    }
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              files: [],
              viewer: true,
              lance,
            },
          ],
        },
      });
    if (url.pathname.endsWith("/index"))
      return route.fulfill({
        json: {
          state: "ready",
          commit: url.searchParams.get("rev"),
          rows: 2,
          lance,
          converted_parquet: false,
          columns: [
            { id: 1, name: "scene", type: "Utf8" },
            { id: 2, name: "id", type: "Int64" },
          ],
        },
      });
    const rows = ["Meadow", "Lake"].map((scene, row_idx) => ({
      row_idx,
      row: { scene, id: row_idx + 1 },
    }));
    return route.fulfill({
      json: {
        commit: oid,
        config: "default",
        split: "train",
        rows: rows.slice(Number(url.searchParams.get("offset"))),
        next_offset: null,
      },
    });
  });
  await page.goto("/team/project/datasets/main?config=default&split=train");
  await page.getByRole("button", { name: "Edit rows" }).click();
  const dialog = page.getByRole("dialog");
  const click = (name: string) =>
    dialog.getByRole("button", { name, exact: true }).click();
  await click("Update row");
  await dialog.getByLabel("scene", { exact: true }).fill("Sunrise");
  await click("Queue update");
  await click("Delete row");
  await expect(dialog.getByRole("alert")).toContainText("already has a change");
  await dialog.getByLabel("Row number").fill("2");
  await click("Delete row");
  await expect(dialog).toContainText("Lake");
  await click("Queue deletion");
  await click("Append row");
  await dialog.getByLabel("scene", { exact: true }).fill("Forest");
  await dialog.getByLabel("id", { exact: true }).fill("9007199254740993");
  await click("Add to draft");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: "Draft · 3" }).click();
  await click("Preview changes");
  const diff = dialog.getByRole("region", { name: "Row changes" });
  await expect(diff).toContainText("9007199254740993");
  await expect(diff.locator("article").first()).toContainText("Meadow");
  await expect(diff.locator("article").first()).toContainText("Sunrise");
  await expect(diff.locator("article").first()).not.toContainText("id");
  expect(commits).toBe(0);
  await page.setViewportSize({ width: 390, height: 844 });
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await expect(dialog).toContainText("in Git LFS");
  expect(uploads).toBe(0);
  await click("Publish one commit");
  await expect(dialog.getByRole("alert")).toContainText(
    "No commit was requested",
  );
  expect(commits).toBe(0);
  await click("Retry same update");
  await expect(dialog.getByRole("alert")).toContainText("response was lost");
  await click("Retry same update");
  await expect(dialog.getByRole("status")).toContainText("Lance v4 published");
  expect(previews).toBe(1);
  expect(commits).toBe(2);
});

test("LanceDB reviews a matching update locally and retries the same request after a lost response", async ({
  page,
}) => {
  const lance = { format: "lance", path: "survey.lance", table_version: "3" };
  const selector = { config: "default", split: "train" };
  const repository = "00000000-0000-4000-8000-000000000099";
  const request_id = "00000000-0000-4000-8000-000000000111";
  const branch = "refs/heads/main";
  const proposal = {
    scope: { repository, ownership_epoch: 1, placement_generation: 1 },
    parent: { rev: oid, ...selector },
    branch,
    request_id,
    table_version: "3",
    files: {
      "data/sample.lance": "AQID",
      "_transactions/3-abc.txn": "BAUG",
      "_versions/4.manifest": "BwgJ",
    },
  };
  let attempts = 0;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/lance/commit")) {
      expect(route.request().method()).toBe("POST");
      expect(route.request().postDataJSON()).toEqual(proposal);
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        repository,
      );
      attempts++;
      if (attempts === 1) return route.abort();
      if (attempts === 2)
        return route.fulfill({
          status: 201,
          json: {
            repository_id: repository,
            request_id,
            branch,
            commit: pathOid,
          },
        });
      return route.fulfill({
        status: 409,
        json: { error: { code: "conflict", message: "The branch moved." } },
      });
    }
    if (path.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [{ ...selector, files: [], viewer: true, lance }],
        },
      });
    if (path.endsWith("/index")) {
      const published =
        new URL(route.request().url()).searchParams.get("rev") === pathOid;
      return route.fulfill({
        json: {
          state: "ready",
          commit: published ? pathOid : oid,
          rows: published ? 3 : 1,
          lance,
          converted_parquet: false,
          columns: [{ id: 1, name: "scene" }],
        },
      });
    }
    return route.fulfill({
      json: {
        commit: oid,
        ...selector,
        rows: [{ row_idx: 0, row: { scene: "Glacier lake" } }],
        next_offset: null,
      },
    });
  });
  await page.goto("/team/project/datasets/main?config=default&split=train");
  await page.getByRole("button", { name: "Connect in Python" }).click();
  const code = page.getByLabel("Python example");
  await expect(code).toContainText(repository + "/" + oid);
  await expect(code).toContainText("version=3");
  await page.keyboard.press("Escape");
  const review = page.getByRole("button", { name: "Review update" });
  await review.click();
  const file = page.getByLabel("Choose a staged update");
  const choose = (body: object) =>
    file.setInputFiles({
      name: "update.json",
      mimeType: "application/json",
      buffer: Buffer.from(JSON.stringify(body)),
    });
  await choose({ ...proposal, branch: "refs/heads/elsewhere" });
  const dialog = page.getByRole("dialog", { name: "Review LanceDB update" });
  await expect(dialog.getByRole("alert")).toContainText("different repository");
  await choose(proposal);
  await expect(dialog).toContainText("3 new files");
  expect(attempts).toBe(0);
  const publish = dialog.getByRole("button", { name: "Publish one commit" });
  await publish.click();
  await expect(dialog.getByRole("alert")).toContainText("response was lost");
  await dialog.getByRole("button", { name: "Retry same update" }).click();
  await expect(dialog.getByRole("status")).toContainText("Lance v4 published");
  await expect(dialog.getByText("+2 net")).toBeVisible();
  await expect(
    dialog.getByRole("link", { name: "Open published rows" }),
  ).toHaveAttribute("href", new RegExp(pathOid));
  expect(attempts).toBe(2);
  await page.keyboard.press("Escape");
  await page.setViewportSize({ width: 390, height: 844 });
  await review.click();
  await choose(proposal);
  await publish.click();
  await expect(dialog.getByRole("alert")).toContainText("The branch moved.");
  await expect(
    dialog.getByRole("button", { name: "Retry same update" }),
  ).toBeDisabled();
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
});

function fulfillParquet(route: Route, bytes: Buffer) {
  const range = /^bytes=(\d+)-(\d*)$/.exec(
    route.request().headers().range ?? "",
  );
  const start = Number(range?.[1] ?? 0);
  const end = range?.[2]
    ? Math.min(Number(range[2]) + 1, bytes.length)
    : bytes.length;
  return route.fulfill({
    status: range ? 206 : 200,
    headers: {
      "accept-ranges": "bytes",
      "content-length": String(end - start),
      ...(range
        ? {
            "content-range":
              "bytes " + start + "-" + (end - 1) + "/" + bytes.length,
          }
        : {}),
    },
    body:
      route.request().method() === "HEAD"
        ? undefined
        : bytes.subarray(start, end),
  });
}

test("Data Studio waits for the complete converted split before running browser SQL", async ({
  page,
}) => {
  test.setTimeout(60_000);
  const files = ["first.csv.gz", "last.csv.gz"];
  const bytes = Buffer.from(
    parquetWriteBuffer({
      columnData: [{ name: "id", type: "INT32", data: [8, 21] }],
    }),
  );
  let ready = false;
  let reads = 0;
  await page.route("**/api/repos/team/project/datasets/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            { config: "default", split: "train", viewer: true, files },
            {
              config: "default",
              split: "mixed",
              viewer: false,
              files: ["a.csv", "b.json"],
            },
          ],
        },
      });
    if (url.pathname.endsWith("/index"))
      return route.fulfill({
        json: ready
          ? {
              state: "ready",
              commit: oid,
              rows: 2,
              converted_parquet: true,
              converted_bytes: bytes.length,
            }
          : { state: "pending" },
      });
    if (!url.pathname.endsWith("/parquet")) return route.fallback();
    expect(Object.fromEntries(url.searchParams)).toEqual({
      rev: oid,
      config: "default",
      split: "train",
    });
    reads++;
    return fulfillParquet(route, bytes);
  });
  await page.goto("/team/project/datasets/main?panel=sql");
  const studio = page.getByRole("region", { name: "Data Studio" });
  await expect(
    studio.getByText("This revision has no published index yet"),
  ).toBeVisible();
  expect(reads).toBe(0);
  ready = true;
  await studio.getByRole("button", { name: "Check status" }).click();
  await expect(studio.getByText("2 rows across 2 files")).toBeVisible();
  await expect(
    studio.getByRole("cell", { name: "21", exact: true }),
  ).toBeVisible({ timeout: 30000 });
  expect(reads).toBeGreaterThan(0);
  await page.setViewportSize({ width: 390, height: 844 });
  await studio.getByRole("combobox", { name: "Split", exact: true }).click();
  await page.getByRole("option", { name: "mixed", exact: true }).click();
  await expect(
    studio.getByText(/can’t be queried as a single dataset/),
  ).toBeVisible();
  await expect(studio.getByRole("textbox", { name: "SQL query" })).toHaveCount(
    0,
  );
  await studio.getByText("Source files (2)").click();
  await expect(studio.getByText("b.json", { exact: true })).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("Data Studio compares one page of pinned split summaries only on demand", async ({
  page,
}) => {
  const splits = Array.from({ length: 17 }, (_, i) => ({
    config: "default",
    split: "part-" + i,
    files: ["part-" + i + ".csv"],
    viewer: i !== 3,
  }));
  const active = { commit: oid, config: "default", split: "part-0" };
  const reads: string[] = [];
  let stale = true;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    expect(route.request().method()).toBe("GET");
    expect(searchParams.get("rev")).toBe(oid);
    const action = pathname.split("/").at(-1)!;
    const offset = searchParams.get("summary_offset");
    if (action === "splits" && offset === null)
      return route.fulfill({ json: { commit: oid, splits } });
    reads.push(offset ?? action);
    if (offset !== null) {
      const start = Number(offset);
      return route.fulfill({
        json: {
          commit: stale ? pathOid : oid,
          offset: start,
          summaries: splits
            .slice(start, start + 16)
            .map(({ config, split }, i) => ({
              config,
              split,
              state: i === 2 ? null : "ready",
              rows: i === 2 ? null : 100 + start + i,
              converted_bytes: i === 2 ? null : 2048,
            })),
        },
      });
    }
    expect(searchParams.get("split")).toBe(active.split);
    const index = {
      ...active,
      state: "ready",
      rows: 0,
      converted_parquet: true,
      converted_bytes: 1024,
    };
    if (action === "index") return route.fulfill({ json: index });
    if (action === "profile")
      return route.fulfill({
        json: {
          ...index,
          truncated: true,
          columns: [{ name: "label", types: { number: 1 } }],
          class_names: { label: ["x", "y"] },
        },
      });
    return route.fulfill({ json: { ...active, rows: [], next_offset: null } });
  });
  await page.goto("/team/project/datasets/main");
  const overview = page.getByRole("region", { name: "Dataset overview" });
  await expect(page.getByText("0 rows in this split")).toBeVisible();
  expect(reads.sort()).toEqual(["index", "profile", "rows"]);
  await overview.getByRole("button", { name: /configuration/ }).click();
  await expect(overview.getByRole("alert")).toContainText("Could not confirm");
  await expect(overview.getByText("101", { exact: true })).toHaveCount(0);
  stale = false;
  await overview.getByRole("button", { name: "Refresh comparison" }).click();
  const table = overview.getByRole("table", { name: "Dataset splits" });
  const row = (split: string) =>
    table.getByRole("row").filter({
      has: page.getByRole("link", {
        name: "default / " + split,
        exact: true,
      }),
    });
  await expect(row("part-1")).toContainText("101");
  await expect(row("part-1")).toContainText("2 KB");
  await expect(
    row("part-0").getByRole("cell", { name: "0", exact: true }),
  ).toBeVisible();
  await expect(row("part-2")).toContainText("Unknown");
  await expect(row("part-3")).toContainText("Files only");
  await expect(overview.getByText("1 field shown")).toBeVisible();
  const field = overview.getByRole("link", { name: /label · 2 labels/ });
  const url = new URL((await field.getAttribute("href"))!, page.url());
  expect(url.pathname).toBe("/team/project/datasets/" + oid);
  expect(Object.fromEntries(url.searchParams)).toMatchObject({
    panel: "profile",
    column: "0",
    split: active.split,
    config: "default",
    repository_id: "00000000-0000-4000-8000-000000000099",
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await overview.getByRole("button", { name: "Next splits" }).click();
  await expect(row("part-16")).toContainText("116");
  await expect(row("part-1")).toHaveCount(0);
  await expect(row("part-16").getByRole("link")).toHaveAttribute(
    "href",
    new RegExp(oid + ".*split=part-16"),
  );
  expect(reads.slice(3)).toEqual(["0", "0", "16"]);
  expect(
    await page.evaluate(
      () => document.documentElement.scrollWidth <= innerWidth,
    ),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
});

test("Data Studio shows automatic retries and protects read-only or mismatched preparation", async ({
  page,
}) => {
  let state = "queued";
  let mismatch = false;
  await page.route("**/api/repos?*", (route) =>
    route.fulfill({
      json: {
        repositories: [
          {
            id: "00000000-0000-4000-8000-000000000099",
            owner: "team",
            name: "project",
            access: "read",
          },
        ],
      },
    }),
  );
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    expect(route.request().method()).toBe("GET");
    const split = { config: "default", split: "train" };
    if (new URL(route.request().url()).pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...split, viewer: true, files: ["train.csv"] }],
        },
      });
    return route.fulfill({
      json: {
        state: "pending",
        job: {
          ...split,
          id: "d".repeat(64),
          commit: mismatch ? pathOid : oid,
          state,
          attempt: state === "queued" ? 0 : 2,
          retry_after_ms: 60000,
          progress: null,
          message: state === "failed" ? "Missing shard" : null,
        },
      },
    });
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/team/project/datasets/main");
  const prep = page.getByRole("region", { name: "Split preparation" });
  const refresh = page.getByRole("button", { name: "Check status" });
  await expect(prep).toContainText("Waiting for a preparation worker");
  await expect(prep.getByText(/Attempt/)).toHaveCount(0);
  await expect(prep.getByRole("button")).toHaveCount(1);
  state = "retrying";
  await refresh.click();
  await expect(prep).toContainText("retry automatically");
  await expect(prep).toContainText("Attempt 2");
  await expect(prep).toContainText("Checks every 10s");
  state = "failed";
  await refresh.click();
  await expect(prep.getByRole("alert")).toContainText("Missing shard");
  await expect(prep).toContainText("A repository writer");
  await expect(prep.getByText(/Checks every/)).toHaveCount(0);
  await expect(prep.getByRole("button")).toHaveCount(1);
  await expectNoAccessibilityViolations(page);
  mismatch = true;
  await refresh.click();
  await expect(page.getByRole("alert")).toContainText(
    "another split or revision",
  );
  await expect(page.getByText("Missing shard")).toHaveCount(0);
});

test("Data Studio browses, charts, and filters a pinned index on mobile", async ({
  page,
}) => {
  let jobState: "running" | "cancelled" | "ready" | null = null;
  const jobId = "d".repeat(64);
  const submissions: string[] = [];
  const job = () => ({
    id: jobId,
    commit: oid,
    config: "default",
    split: "train",
    state: jobState,
    attempt: 1,
    progress: { completed_shards: 16, total_shards: 32 },
    retry_after_ms: null,
    message: null,
  });
  let pageReads = 0;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    const action = pathname.split("/").at(-1);
    if (action === "jobs" || action === "cancel") {
      expect(route.request().method()).toBe("POST");
      expect(route.request().headers()["x-crab-repository-id"]).toBe(
        "00000000-0000-4000-8000-000000000099",
      );
      const { request_id, ...payload } = route.request().postDataJSON();
      expect(request_id).toMatch(/^[a-f\d-]{36}$/);
      submissions.push(request_id);
      if (action === "cancel") {
        expect(pathname).toContain(`/jobs/${jobId}/cancel`);
        jobState = "cancelled";
      } else {
        expect(payload).toEqual({
          operation: "prepare",
          rev: oid,
          config: "default",
          split: "train",
        });
        jobState = "running";
      }
      return route.fulfill({
        status: action === "cancel" ? 200 : 202,
        json: job(),
      });
    }
    expect(searchParams.get("rev")).toBe(oid);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              files: ["data/train.csv"],
              viewer: true,
            },
          ],
        },
      });
    expect(searchParams.get("config")).toBe("default");
    expect(searchParams.get("split")).toBe("train");
    if (action === "index") {
      return jobState !== "ready"
        ? route.fulfill({
            status: 202,
            headers: { "Retry-After": "5" },
            json: { state: "pending", job: jobState ? job() : null },
          })
        : route.fulfill({
            json: {
              state: "ready",
              commit: oid,
              rows: 90,
              converted_parquet: true,
            },
          });
    }
    if (action === "parquet")
      return route.fulfill({
        body: "PAR1",
        contentType: "application/octet-stream",
        headers: {
          "Content-Disposition": "attachment; filename=dataset.parquet",
        },
      });

    pageReads++;
    const offset = searchParams.get("offset");
    if (action === "search") {
      const term = searchParams.get("query");
      expect(["Café", "absent"].includes(term ?? "")).toBe(true);
      if (term === "absent")
        return route.fulfill({
          json: {
            commit: oid,
            config: "default",
            split: "train",
            rows: [],
            next_offset: null,
          },
        });
    }
    if (action === "filter") {
      expect(searchParams.get("column")).toBe("score");
      expect(searchParams.get("op")).toBe("ge");
      expect(searchParams.get("value")).toBe("9007199254740993");
    }
    const example =
      action === "filter"
        ? "High score"
        : offset === "42"
          ? "Later result"
          : "Café review";
    return route.fulfill({
      json: {
        commit: oid,
        config: "default",
        split: "train",
        rows: [
          {
            row_idx: offset === "42" ? 42 : 0,
            row: {
              review: example,
              score: action === "filter" ? 9_007_199_254_740_994 : 8,
              votes: 4,
              approved: true,
              metadata: { source: "test" },
            },
          },
          ...(action === "rows" && offset === "0"
            ? [
                {
                  row_idx: 11,
                  row: {
                    review: "Another review",
                    score: 2,
                    votes: 1,
                    approved: null,
                  },
                },
              ]
            : []),
        ],
        next_offset: action === "rows" && offset === "0" ? 42 : null,
      },
    });
  });
  const workbenchReads: string[] = [];
  page.on("request", (request) => {
    if (
      request.url().includes("duckdb-browser") ||
      request.url().includes(pathHex("data/train.csv"))
    )
      workbenchReads.push(request.url());
  });

  await page.goto("/team/project/datasets/main");
  const studio = page.getByRole("region", { name: "Data Studio" });
  await expect(
    studio.getByRole("button", { name: "Prepare split" }),
  ).toBeVisible();
  expect(submissions).toHaveLength(0);
  await studio.getByRole("button", { name: "Prepare split" }).click();
  await expect(
    studio.getByRole("progressbar", { name: "Verified dataset shards" }),
  ).toHaveAttribute("aria-valuenow", "16");
  const preparation = studio.getByRole("region", { name: "Split preparation" });
  await expect(preparation).toContainText("16 of 32 shards verified");
  await expect(preparation.getByText("50%")).toBeVisible();
  await expect(preparation).toContainText("Attempt 1");
  await studio.getByRole("button", { name: "Cancel preparation" }).click();
  await expect(studio.getByText("Preparation cancelled")).toBeVisible();
  await studio.getByRole("button", { name: "Retry preparation" }).click();
  await expect(studio.getByText("Preparing rows for this split")).toBeVisible();
  expect(new Set(submissions).size).toBe(3);
  jobState = "ready";
  await studio.getByRole("button", { name: "Check status" }).click();
  const rows = studio.getByRole("region", { name: "Indexed rows" });
  await expect(rows.getByText("90 rows in this split")).toBeVisible();
  await expect(rows.getByRole("cell", { name: "Café review" })).toBeVisible();
  await expect(
    studio.getByRole("link", { name: "SQL workbench" }),
  ).toHaveAttribute(
    "href",
    "/team/project/datasets/main?config=default&split=train&panel=sql",
  );
  await page.setViewportSize({ width: 390, height: 844 });
  const paging = rows.getByRole("navigation", { name: "Dataset row pages" });
  const previousPage = paging.getByRole("button", { name: "Previous page" });
  const nextPage = paging.getByRole("button", { name: "Next page" });
  expect((await nextPage.boundingBox())!.y).toBe(
    (await previousPage.boundingBox())!.y,
  );
  const download = page.waitForEvent("download");
  await rows.getByRole("link", { name: "Download Parquet" }).click();
  expect((await download).suggestedFilename()).toBe("dataset.parquet");

  await page.evaluate(() => {
    const policy = document.createElement("meta");
    policy.httpEquiv = "Content-Security-Policy";
    policy.content = "script-src 'self' 'wasm-unsafe-eval'";
    document.head.append(policy);
  });
  const readsBeforeChart = pageReads;
  await rows.getByRole("button", { name: "Charts", exact: true }).click();
  const charts = rows.getByRole("region", { name: "Dataset charts" });
  const kind = charts.getByRole("combobox", { name: "Chart type" });
  await expect(kind).toHaveText("Histogram");
  await expect(
    charts
      .getByRole("img", { name: "Histogram for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await expect(
    charts.getByText("Page 1 · 2 of 2 displayed rows charted"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Line", exact: true }).click();
  await expect(
    charts.getByRole("img", { name: "Line for dataset page 1" }).locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Scatter", exact: true }).click();
  await expect(
    charts
      .getByRole("img", { name: "Scatter for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await expect(charts.getByRole("combobox", { name: "Y axis" })).toHaveText(
    "votes",
  );
  await kind.click();
  await page
    .getByRole("option", { name: "Category counts", exact: true })
    .click();
  await charts.getByRole("combobox", { name: "Column" }).click();
  await page.getByRole("option", { name: "approved", exact: true }).click();
  await expect(
    charts.getByText("Page 1 · 1 of 2 displayed rows charted"),
  ).toBeVisible();
  await expect(
    charts
      .getByRole("img", { name: "Category counts for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Bar chart", exact: true }).click();
  await expect(
    charts
      .getByRole("img", { name: "Bar chart for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Area", exact: true }).click();
  await expect(
    charts.getByRole("img", { name: "Area for dataset page 1" }).locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Box plot", exact: true }).click();
  await expect(
    charts
      .getByRole("img", { name: "Box plot for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Donut", exact: true }).click();
  await expect(
    charts
      .getByRole("img", { name: "Donut for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page.getByRole("option", { name: "Heatmap", exact: true }).click();
  await expect(
    charts
      .getByRole("img", { name: "Heatmap for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await kind.click();
  await page
    .getByRole("option", { name: "Missing values", exact: true })
    .click();
  await expect(
    charts
      .getByRole("img", { name: "Missing values for dataset page 1" })
      .locator("svg"),
  ).toBeVisible();
  await charts.getByText("Chart data", { exact: true }).click();
  await expect(charts.getByRole("row", { name: "approved 1" })).toBeVisible();
  await expect(charts.getByRole("alert")).toHaveCount(0);
  expect(pageReads).toBe(readsBeforeChart);
  expect(
    await studio.evaluate((element) => element.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1280, height: 720 });
  await expect
    .poll(
      async () =>
        (
          await charts
            .getByRole("img", { name: "Missing values for dataset page 1" })
            .locator("svg")
            .boundingBox()
        )?.width ?? 0,
    )
    .toBeGreaterThan(650);
  await page.setViewportSize({ width: 390, height: 844 });
  await rows.getByRole("button", { name: "Next page" }).click();
  await expect(
    charts
      .getByRole("img", { name: "Missing values for dataset page 2" })
      .locator("svg"),
  ).toBeVisible();
  await rows.getByRole("button", { name: "Table", exact: true }).click();
  await expect(rows.getByRole("cell", { name: "Later result" })).toBeVisible();
  await rows.getByRole("button", { name: "Previous page" }).click();
  const inspect = rows.getByRole("button", {
    name: "Inspect row 1",
    exact: true,
  });
  await inspect.click();
  const detail = page.getByRole("dialog", { name: "Row 1" });
  await expect(detail.getByLabel("Row JSON")).toContainText('"source": "test"');
  await expect(detail).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(inspect).toBeFocused();

  const search = rows.getByRole("searchbox", { name: "Search rows" });
  await search.fill("Ca");
  await search.press("Enter");
  await expect(rows.getByRole("alert")).toContainText("at least 3 characters");
  await search.fill("Café");
  await search.press("Enter");
  await expect(rows.getByText("Search results for “Café”")).toBeVisible();
  await expect(rows.getByRole("cell", { name: "Café review" })).toBeVisible();
  await search.fill("absent");
  await search.press("Enter");
  await expect(
    rows.getByText("No rows match. Try another search or filter."),
  ).toBeVisible();
  await rows.getByRole("button", { name: "Clear", exact: true }).click();
  await expect(rows.getByRole("cell", { name: "Café review" })).toBeVisible();
  await rows.getByRole("button", { name: "Filter", exact: true }).click();
  const filter = rows.getByRole("form", { name: "Filter dataset rows" });
  await filter.getByRole("combobox", { name: "Column" }).fill("score");
  await filter.getByRole("combobox", { name: "Type" }).click();
  await page.getByRole("option", { name: "Number", exact: true }).click();
  await filter.getByRole("combobox", { name: "Comparison" }).click();
  await page.getByRole("option", { name: "At least", exact: true }).click();
  await filter.getByRole("textbox", { name: "Value" }).fill("9007199254740993");
  await filter.getByRole("button", { name: "Apply filter" }).click();
  await expect(rows.getByRole("cell", { name: "High score" })).toBeVisible();
  expect(workbenchReads).toEqual([]);
  expect(
    await studio.evaluate((element) => element.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1280, height: 720 });
  await expect(rows.getByRole("cell", { name: "High score" })).toBeVisible();
});

test("Data Studio profiles an entire pinned split and opens a typed row filter", async ({
  page,
}) => {
  const baseline = { boolean: 0, number: 0, text: 0, array: 0, object: 0 };
  let profileReads = 0;
  const reads: string[] = [];
  await page.route("**/api/repos/team/project/datasets/*?*", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    const action = pathname.split("/").at(-1) ?? "";
    reads.push(action);
    expect(searchParams.get("rev")).toBe(oid);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              files: ["data/train.parquet"],
              viewer: true,
            },
          ],
        },
      });
    expect(searchParams.get("config")).toBe("default");
    expect(searchParams.get("split")).toBe("train");
    if (action === "review") {
      expect(searchParams.get("keys")).toBe("[]");
      return route.fulfill({
        json: {
          commit: oid,
          base: null,
          config: "default",
          split: "train",
          keys: [],
          rows: 120000,
          result: { duplicates: 1, examples: [{ first: 1, repeat: 120000 }] },
        },
      });
    }
    if (action === "profile") {
      profileReads++;
      return profileReads === 1
        ? route.fulfill({
            status: 202,
            headers: { "Retry-After": "5" },
            json: {
              state: "pending",
              job: {
                id: "d".repeat(64),
                commit: oid,
                config: "default",
                split: "train",
                state: "running",
                attempt: 1,
                progress: null,
                retry_after_ms: null,
                message: null,
              },
            },
          })
        : route.fulfill({
            json: {
              state: "ready",
              commit: oid,
              config: "default",
              split: "train",
              rows: 120_000,
              truncated: false,
              columns: [
                {
                  name: "score",
                  absent: 200,
                  nulls: 10,
                  types: { ...baseline, number: 119_790 },
                  numeric: {
                    min: "9007199254740993",
                    max: "9007199254741010",
                    bins: [
                      {
                        lower: 9_007_199_254_740_992,
                        upper: 9_007_199_254_741_000,
                        count: 46_100,
                      },
                      {
                        lower: 9_007_199_254_741_000,
                        upper: 9_007_199_254_741_010,
                        count: 73_690,
                      },
                    ],
                  },
                  categories: [],
                },
                {
                  name: "language",
                  absent: 0,
                  nulls: 1,
                  types: { ...baseline, text: 119_999 },
                  numeric: null,
                  categories: [
                    { value: "English", count: 79_999 },
                    { value: "Spanish", count: 40_000 },
                  ],
                },
              ],
            },
          });
    }
    if (action === "index")
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          rows: 120_000,
          converted_parquet: false,
        },
      });
    if (action === "filter") {
      expect(searchParams.get("column")).toBe("language");
      expect(searchParams.get("value")).toBe('"Spanish"');
    }
    return route.fulfill({
      json: {
        commit: oid,
        config: "default",
        split: "train",
        next_offset: null,
        rows: [
          {
            row_idx: 0,
            row: { language: action === "filter" ? "Spanish" : "English" },
          },
        ],
      },
    });
  });

  await page.goto(`/team/project/datasets/${oid}?panel=profile`);
  const studio = page.getByRole("region", { name: "Data Studio" });
  await expect(studio.getByText("Preparing this split profile")).toBeVisible();
  await studio.getByRole("button", { name: "Check status" }).click();
  const profile = studio.getByRole("region", { name: "Split profile" });
  await expect(
    profile.getByText("120,000 rows across the split · 2 columns profiled"),
  ).toBeVisible();
  await expect(
    profile.getByText("9007199254740993", { exact: true }),
  ).toBeVisible();
  await expect(profile.getByText("210 (0.2%)", { exact: true })).toBeVisible();
  await expect(
    profile
      .getByRole("img", { name: "Whole-split histogram for score" })
      .locator("svg"),
  ).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await profile.getByRole("button", { name: "Quality report" }).click();
  const report = profile.getByRole("region", {
    name: "Dataset quality report",
  });
  await expect(report.getByRole("status")).toContainText(
    "2 of 2 fields flagged",
  );
  await expect(
    report.getByRole("link", { name: "Inspect quality for language" }),
  ).toHaveAttribute("href", /panel=profile&column=1/);
  const save = page.waitForEvent("download");
  await report.getByRole("button", { name: "Download report" }).click();
  const contents = JSON.parse(
    await readFile(await (await save).path(), "utf8"),
  );
  expect(contents).toMatchObject({
    repository_id: "00000000-0000-4000-8000-000000000099",
    commit: oid,
    config: "default",
    split: "train",
    rows: 120000,
    flagged: 2,
  });
  expect(contents.fields[0]).toMatchObject({ name: "score", missing: 210 });
  await report.getByRole("combobox", { name: "Missing limit" }).click();
  await page.getByRole("option", { name: "1%", exact: true }).click();
  await expect(report.getByRole("status")).toContainText("No findings");
  expect(
    await report.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
  await report.getByText("Check duplicates").click();
  await expect(
    report.getByText("Duplicate rows beyond first occurrences · 1"),
  ).toBeVisible();
  await expect(report.getByText("Row 120000")).toHaveAttribute(
    "href",
    /row=120000/,
  );
  await report.getByText("Clear scan").click();
  await profile.getByRole("searchbox", { name: "Find a column" }).fill("lang");
  await expect(profile.getByRole("link", { name: "score Number" })).toHaveCount(
    0,
  );
  await profile.getByRole("link", { name: "language Text" }).click();
  await expect(page).toHaveURL(/panel=profile&column=1/);
  await expect(
    profile.getByRole("region", { name: "Top values" }),
  ).toContainText("79,999");
  expect(reads).toEqual(["splits", "profile", "profile", "review"]);
  await expectNoAccessibilityViolations(page);
  await profile.getByRole("link", { name: "Filter rows" }).click();
  const filter = studio.getByRole("form", { name: "Filter dataset rows" });
  await expect(filter.getByRole("combobox", { name: "Column" })).toHaveValue(
    "language",
  );
  await expect(filter.getByRole("combobox", { name: "Type" })).toHaveText(
    "Text",
  );
  await filter.getByRole("textbox", { name: "Value" }).fill("Spanish");
  await filter.getByRole("button", { name: "Apply filter" }).click();
  await expect(studio.getByRole("cell", { name: "Spanish" })).toBeVisible();
});

async function routeSurvey(page: Page, viewer = false) {
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        splits: [
          {
            config: "survey",
            split: "train",
            viewer,
            files: ["survey.csv"],
          },
        ],
      },
    }),
  );
  await routePreviewFiles(page, {
    "survey.csv": {
      text: null,
      bytes: strToU8(
        "site,period,sightings\nHarbour,morning,12\nReef,morning,7\nHarbour,evening,8\n",
      ),
    },
  });
}

test("Data Studio warns when storage is blocked and still runs the SQL draft", async ({
  page,
}) => {
  await page.addInitScript(() => {
    Object.defineProperty(window, "sessionStorage", {
      get() {
        throw new DOMException("Blocked", "SecurityError");
      },
    });
  });
  await routeSurvey(page);
  await page.goto(
    "/team/project/datasets/main?config=survey&split=train&panel=sql",
  );
  const bench = page.getByRole("region", {
    name: "SQL workbench",
    exact: true,
  });
  await expect(
    bench.getByRole("table", { name: "Query results" }),
  ).toBeVisible();
  await bench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT 42 AS answer");
  await expect(bench.getByText(/Draft could not be saved/)).toBeVisible();
  await bench.getByRole("button", { name: "Run query" }).click();
  await expect(
    bench.getByRole("cell", { name: "42", exact: true }),
  ).toBeVisible();
  await expect(bench.getByText("SQL edited.")).toHaveCount(0);
});

test("Data Studio recovers SQL drafts after panel changes and reloads without running them", async ({
  page,
}) => {
  await routeSurvey(page, true);
  const bytes = Buffer.from(
    parquetWriteBuffer({
      columnData: [
        { name: "site", data: ["Harbour", "Reef", "Harbour"] },
        { name: "period", data: ["morning", "morning", "evening"] },
        { name: "sightings", data: ["12", "7", "8"] },
      ],
    }),
  );
  await page.route("**/datasets/parquet?*", (route) =>
    fulfillParquet(route, bytes),
  );
  await page.route(/datasets\/(profile|index)\?/, (route) =>
    route.fulfill({
      json: {
        state: "ready",
        commit: oid,
        config: "survey",
        split: "train",
        converted_parquet: true,
        converted_bytes: bytes.length,
        columns: [],
        rows: 3,
      },
    }),
  );
  const url = "/team/project/datasets/main?config=survey&split=train&panel=sql";
  await page.goto(url);
  const bench = page.getByRole("region", {
    name: "SQL workbench",
    exact: true,
  });
  const editor = bench.getByRole("textbox", { name: "SQL query" });
  const table = bench.getByRole("table", { name: "Query results" });
  const restore = bench.getByRole("button", { name: "Restore SQL" });
  await expect(table).toBeVisible({ timeout: 60_000 });
  const draft = "SELECT 1234 AS unsaved";
  await editor.fill(draft);
  await expect(bench.getByText("SQL edited.")).toBeVisible();
  await restore.click();
  await expect(editor).toContainText("LIMIT 100");
  await expect(restore).toHaveCount(0);
  await editor.fill(draft);
  await page.getByRole("link", { name: "Profile", exact: true }).click();
  await expect(editor).toHaveCount(0);
  await page.getByRole("link", { name: "SQL workbench", exact: true }).click();
  await expect(bench.getByText("Ready to run")).toBeVisible();
  await expect(editor).toHaveText(draft);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  await expect(bench.getByText("Ready to run")).toBeVisible();
  await expect(bench.getByText("Draft restored.")).toBeVisible();
  await expect(table).toHaveCount(0);
  await page.goto(url + "&sql=SELECT+42+AS+shared");
  await expect(editor).toHaveText("SELECT 42 AS shared");
  await expect(bench.getByText("Ready to run")).toBeVisible();
  await page.goto(url);
  await expect(editor).toHaveText(draft);
  await bench.getByRole("button", { name: "Run query" }).click();
  await expect(table.getByRole("cell", { name: "1234" })).toBeVisible();
  await expect(bench.getByText("Draft restored.")).toHaveCount(0);
  await bench.getByRole("button", { name: "Sample rows" }).click();
  await page.reload();
  await expect(table.getByText("Reef")).toBeVisible();
});

test("Data Studio reproduces completed SQL without running links automatically and detects mismatches", async ({
  page,
  context,
}) => {
  test.setTimeout(60000);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await routeSurvey(page);
  await page.goto(
    "/team/project/datasets/main?config=survey&split=train&panel=sql",
  );
  const work = page.getByRole("region", { name: "SQL workbench", exact: true });
  const editor = work.getByRole("textbox", { name: "SQL query" });
  const run = work.getByRole("button", { name: "Run query", exact: true });
  const query = "SELECT sum(sightings) AS total FROM data";
  await expect(
    work.getByRole("cell", { name: "Reef", exact: true }),
  ).toBeVisible();
  await editor.fill(query);
  await run.click();
  await expect(
    work.getByRole("cell", { name: "27", exact: true }),
  ).toBeVisible();
  await editor.fill("SELECT 0 AS draft");
  await work.getByRole("button", { name: "Reproduce analysis" }).click();
  const record = work.getByRole("region", { name: "Analysis record" });
  await expect(record.locator("pre")).toHaveText(query);
  await record.getByRole("button", { name: "Copy analysis link" }).click();
  await expect(record.getByText("Analysis link copied")).toBeVisible();
  const link = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(link.pathname).toBe("/team/project/datasets/" + oid);
  expect(link.searchParams.get("sql")).toBe(query);
  const file = page.waitForEvent("download");
  await record
    .getByRole("button", { name: "Download analysis record" })
    .click();
  expect(
    JSON.parse(await readFile(await (await file).path(), "utf8")),
  ).toMatchObject({
    sql: query,
    commit: oid,
    engine: "browser",
    rows: 1,
    url: link.href,
    sha256: link.searchParams.get("verify"),
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(link.href);
  await expect(editor).toHaveText(query);
  await expect(run).toBeEnabled();
  await expect(work.getByRole("cell", { name: "27", exact: true })).toHaveCount(
    0,
  );
  await run.click();
  await expect(work.getByText(/Analysis matches the shared/)).toBeVisible();
  await work.getByRole("button", { name: "Reproduce analysis" }).click();
  expect(
    await record.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
  await editor.fill("SELECT 28 AS total");
  await run.click();
  await expect(
    work.getByText(/Analysis differs from the shared/),
  ).toBeVisible();
  await editor.fill("SELECT * FROM range(1001)");
  await run.click();
  await expect(work.getByText(/Result capped. Add a LIMIT/)).toBeVisible();
  await expect(
    work.getByRole("button", { name: "Copy analysis link" }),
  ).toHaveCount(0);
});

test("Data Studio shares a completed SQL chart with a fresh browser and saves the same view", async ({
  page,
  browser,
  context,
}) => {
  test.setTimeout(60000);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await routeSurvey(page);
  const ordinary =
    "/team/project/datasets/main?config=survey&split=train&panel=sql";
  await page.goto(ordinary);
  const bench = page.getByRole("region", {
    name: "SQL workbench",
    exact: true,
  });
  const editor = bench.getByRole("textbox", { name: "SQL query" });
  await bench.getByRole("searchbox", { name: "Search rows" }).fill("Harbour");
  await bench
    .getByRole("columnheader", { name: "sightings" })
    .getByRole("button")
    .click();
  await bench.getByRole("button", { name: "Chart", exact: true }).click();
  await chooseSelectOption(bench.getByRole("combobox", { name: "Aggregate" }), {
    label: "Average",
  });
  await editor.fill("SELECT 42 AS edited");
  await bench.getByRole("button", { name: "Copy view" }).click();
  await expect(page.getByText(/Search included/)).toContainText("Harbour");
  await expectNoAccessibilityViolations(page);
  const copy = page.getByRole("button", { name: "Copy link", exact: true });
  await copy.click();
  await expect(page.getByText("Copied", { exact: true })).toBeVisible();
  const link = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(link.pathname).toBe(`/team/project/datasets/${oid}`);
  expect(Object.fromEntries(link.searchParams)).toMatchObject({
    sql: 'SELECT *\nFROM "data"\nLIMIT 100',
    engine: "browser",
    config: "survey",
    split: "train",
    chart: "bar",
    x: "site",
    y: "sightings",
    aggregate: "mean",
    sort: "sightings",
    search: "Harbour",
  });
  await page.getByRole("checkbox", { name: /Use edited draft/ }).check();
  await copy.click();
  await expect(page.getByText("Copied", { exact: true })).toBeVisible();
  const draft = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(draft.searchParams.get("sql")).toBe("SELECT 42 AS edited");
  expect(
    draft.searchParams.has("chart") || draft.searchParams.has("search"),
  ).toBe(false);
  await page.keyboard.press("Escape");
  await bench.getByRole("button", { name: "Views", exact: true }).click();
  await page.getByLabel("View name").fill("Mean sightings");
  await page.getByRole("button", { name: "Save view" }).click();
  const saved = page.getByRole("link", { name: /Mean sightings/ });
  await expect(saved).toHaveAttribute("href", link.pathname + link.search);
  await page.reload();
  await bench.getByRole("button", { name: "Views", exact: true }).click();
  await saved.click();
  await expect(bench.getByText("Ready to run")).toBeVisible();
  await bench.getByRole("button", { name: "Run query" }).click();
  await expect(bench.getByRole("combobox", { name: "Aggregate" })).toHaveText(
    "Average",
  );

  const recipientContext = await browser.newContext({
    viewport: { width: 390, height: 844 },
  });
  try {
    const recipient = await recipientContext.newPage();
    await routeRepository(recipient);
    await routeSurvey(recipient);
    await recipient.goto(link.href);
    await expect(recipient.getByText("Ready to run")).toBeVisible();
    await expectNoAccessibilityViolations(recipient);
    const chart = recipient.getByRole("region", { name: "Query result chart" });
    const table = recipient.getByRole("table", { name: "Query results" });
    await expect(chart).toHaveCount(0);
    await expect(table).toHaveCount(0);
    await recipient.getByRole("button", { name: "Run query" }).click();
    await expect(
      recipient.getByRole("searchbox", { name: "Search rows" }),
    ).toHaveValue("Harbour");
    await chart.getByText("Chart data", { exact: true }).click();
    await expect(
      chart.getByRole("row", { name: "Harbour 10 2" }),
    ).toBeVisible();
    await recipient.goto(new URL(ordinary, link).href);
    await expect(table).toBeVisible();
    link.searchParams.set("y", "retired");
    await recipient.goto(link.href);
    await recipient.getByRole("button", { name: "Run query" }).click();
    await expect(recipient.getByText(/Showing the table/)).toBeVisible();
    await expect(table).toBeVisible();
  } finally {
    await recipientContext.close();
  }
});

test("Data Studio remembers desktop and mobile SQL layouts across datasets and reloads", async ({
  page,
}) => {
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        splits: ["visits", "scores"].map((config) => ({
          config,
          split: "train",
          viewer: false,
          files: [`${config}.csv`],
        })),
      },
    }),
  );
  await routePreviewFiles(page, {
    "visits.csv": { text: null, bytes: strToU8("site\nHarbour\n") },
    "scores.csv": { text: null, bytes: strToU8("score\n42\n") },
  });
  const desktop = { width: 1280, height: 900 };
  const mobile = { width: 390, height: 844 };
  await page.setViewportSize(desktop);
  await page.goto("/team/project/datasets/main?config=visits&panel=sql");
  const schema = page.getByRole("complementary", { name: "Dataset schema" });
  const toggle = schema.getByRole("button", { name: /^Schema/ });
  const chart = page.getByRole("region", { name: "Query result chart" });
  const table = page.getByRole("table", { name: "Query results" });
  const showChart = page.getByRole("button", { name: "Chart", exact: true });
  await expect(schema.getByTitle("Insert site into the query")).toBeVisible();
  await expect(table).toBeVisible();
  await toggle.click();
  await page.setViewportSize(mobile);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await toggle.click();
  await expect(schema.getByTitle("Insert site into the query")).toBeVisible();
  await showChart.click();
  await expect(chart).toBeVisible();
  const editor = page.getByRole("textbox", { name: "SQL query" });
  await editor.fill("SELECT site FROM data");
  await expect(page.getByText("SQL edited.")).toBeVisible();
  await page.getByRole("combobox", { name: "Configuration" }).click();
  await page.getByRole("option", { name: "scores" }).click();
  const score = schema.getByTitle("Insert score into the query");
  await expect(score).toBeVisible();
  await expect(chart).toBeVisible();
  await page.setViewportSize(desktop);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(table).toBeVisible();
  await page.reload();
  await expect(page.getByRole("cell", { name: "42" })).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await page.setViewportSize(mobile);
  await expect(score).toBeVisible();
  await expect(chart).toBeVisible();
  await page.getByRole("button", { name: "Table", exact: true }).click();
  await page.setViewportSize(desktop);
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await showChart.click();
  await page.reload();
  await expect(chart).toBeVisible();
  await page.setViewportSize(mobile);
  await expect(table).toBeVisible();
  await page.getByRole("combobox", { name: "Configuration" }).click();
  await page.getByRole("option", { name: "visits" }).click();
  await expect(editor).toHaveText("SELECT site FROM data");
  await expect(page.getByText("Draft restored.")).toBeVisible();
});

test("Data Studio queries a commit-pinned Parquet split and opens a SQLite file", async ({
  page,
}) => {
  test.setTimeout(120_000);
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        card: "README.md",
        splits: [
          {
            config: "default",
            split: "train",
            files: ["data/first.parquet", "data/second.parquet"],
            viewer: true,
          },
          {
            config: "default",
            split: "test",
            files: ["data/test.parquet"],
            viewer: true,
          },
          {
            config: "default",
            split: "evaluation",
            files: ["runs.sqlite"],
            viewer: false,
          },
        ],
      },
    }),
  );
  const scores = (data: number[]) =>
    new Uint8Array(
      parquetWriteBuffer({
        columnData: [{ name: "score", type: "INT32", data }],
      }),
    );
  const SQL = await initSqlJs();
  const database = new SQL.Database();
  database.run(
    "CREATE TABLE runs (run TEXT); INSERT INTO runs VALUES ('sqlite-run')",
  );
  const sqlite = database.export();
  database.close();
  await routePreviewFiles(page, {
    "data/first.parquet": {
      text: null,
      bytes: scores([10, 20]),
      storage: "CrabPointer",
    },
    "data/second.parquet": {
      text: null,
      bytes: scores([30]),
      storage: "LfsPointer",
    },
    "data/test.parquet": { text: null, bytes: scores([80]) },
    "runs.sqlite": { text: null, bytes: sqlite },
  });
  await page.route("**/api/repos/team/project/tree?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        generation: 1,
        next: null,
        items: [
          {
            path: "runs.sqlite",
            path_hex: pathHex("runs.sqlite"),
            kind: "Blob",
            mode: "100644",
            oid,
          },
        ],
      },
    }),
  );
  const ranges: string[] = [];
  page.on("request", (request) => {
    const address = new URL(request.url());
    if (
      /\/(?:crab-content|lfs-content)$/.test(address.pathname) &&
      request.headers()["range"]
    ) {
      expect(address.searchParams.get("rev")).toBe(oid);
      ranges.push(address.searchParams.get("path_hex") ?? "");
    }
  });

  await page.goto("/team/project/datasets/main?panel=sql");
  const studio = page.getByRole("region", { name: "Data Studio" });
  const train = studio.getByRole("region", {
    name: "default / train query workbench",
  });
  await expect(
    train.getByRole("cell", { name: "30", exact: true }),
  ).toBeVisible({ timeout: 60_000 });
  await expect(train.getByText("3 source rows")).toBeVisible();
  const schema = train.getByRole("complementary", { name: "Dataset schema" });
  const field = schema.getByTitle("Insert score into the query");
  await expect(schema.getByText("view", { exact: true })).toBeVisible();
  await expect(field).toBeVisible();
  for (const width of [1280, 390, 320]) {
    await page.setViewportSize({ width, height: 900 });
    const editor = (await train.locator(".sql-editor").boundingBox())!;
    for (const name of ["Copy view", "Views"]) {
      const button = train.getByRole("button", { name, exact: true });
      const bounds = (await button.boundingBox())!;
      expect(editor.y - bounds.y - bounds.height).toBeGreaterThanOrEqual(8);
    }
    expect(
      await studio.evaluate((node) => node.scrollWidth),
    ).toBeLessThanOrEqual(width);
  }
  const toggle = schema.getByRole("button", {
    name: /Schema.*1 view.*1 column/,
  });
  await expect(field).toBeHidden();
  const collapsed = (await schema.boundingBox())!;
  await toggle.click();
  await expect(field).toBeVisible();
  expect((await schema.boundingBox())!.height).toBeGreaterThan(
    collapsed.height,
  );
  await toggle.press("Space");
  await expect(toggle).toHaveAttribute("aria-expanded", "false");
  await expect(field).toBeHidden();
  await expect(
    train.getByRole("cell", { name: "30", exact: true }),
  ).toBeVisible();
  await page.setViewportSize({ width: 1280, height: 900 });
  await expect(field).toBeVisible();
  await expect(toggle).toHaveAttribute("aria-expanded", "true");
  const results = train.getByRole("region", {
    name: "Query results data explorer",
  });
  const search = results.getByRole("searchbox", { name: "Search rows" });
  await search.fill("30");
  const body = (await train.locator(".data-workbench-body").boundingBox())!;
  expect((await results.boundingBox())!.width).toBeLessThan(body.width);
  await toggle.click();
  await expect(field).toBeHidden();
  await expect(toggle).toBeFocused();
  const full = (await results.boundingBox())!;
  expect(full.x).toBe(body.x);
  expect(full.width).toBe(body.width);
  await toggle.press("Enter");
  await expect(field).toBeVisible();
  await expect(search).toHaveValue("30");
  await search.clear();
  expect(ranges).toEqual(
    expect.arrayContaining([
      pathHex("data/first.parquet"),
      pathHex("data/second.parquet"),
    ]),
  );
  await train
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT sum(score) AS total FROM data");
  await train.getByRole("button", { name: "Run query" }).click();
  await expect(
    train.getByRole("cell", { name: "60", exact: true }),
  ).toBeVisible();

  await studio.getByRole("combobox", { name: "Split", exact: true }).click();
  await page.getByRole("option", { name: "evaluation", exact: true }).click();
  await expect(
    studio
      .getByRole("region", { name: "default / evaluation query workbench" })
      .getByRole("cell", { name: "sqlite-run" }),
  ).toBeVisible();

  await studio.getByRole("combobox", { name: "Split", exact: true }).click();
  await page.getByRole("option", { name: "test", exact: true }).click();
  const testSplit = studio.getByRole("region", {
    name: "default / test query workbench",
  });
  await expect(
    testSplit.getByRole("cell", { name: "80", exact: true }),
  ).toBeVisible();
  await studio
    .getByRole("link", { name: "Open commit-pinned Data Studio" })
    .click();
  await expect(page).toHaveURL(
    new RegExp(`/datasets/${oid}\\?config=default&split=test`),
  );
  await page.reload();
  await expect(
    testSplit.getByRole("cell", { name: "80", exact: true }),
  ).toBeVisible();

  const draft = new URL(page.url());
  draft.searchParams.set("sql", "SELECT score FROM data");
  await page.goto(draft.href);
  await expect(testSplit.getByText("Ready to run")).toBeVisible();
  await expect(testSplit.getByRole("table")).toHaveCount(0);
  await testSplit.getByRole("button", { name: "Run query" }).click();
  await expect(
    testSplit.getByRole("cell", { name: "80", exact: true }),
  ).toBeVisible();

  await studio.getByRole("link", { name: "Browse files" }).click();
  await studio.getByRole("link", { name: "runs.sqlite", exact: true }).click();
  const sqliteWorkbench = studio.getByRole("region", {
    name: "runs.sqlite query workbench",
  });
  await expect(
    sqliteWorkbench.getByRole("cell", { name: "sqlite-run" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  const sql = sqliteWorkbench.getByRole("textbox", { name: "SQL query" });
  await sql.fill("SELECT run FROM runs");
  await page.reload();
  await expect(sql).toHaveText("SELECT run FROM runs");
  await expect(sqliteWorkbench.getByText("Draft restored.")).toBeVisible();
});

test("a signed-out Data Studio visitor can browse nested files without a manifest", async ({
  page,
}) => {
  await page.route("**/api/session", (route) =>
    route.fulfill({ json: { authenticated: false, mode: "oidc" } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              public_read_only: true,
              visibility: "public",
            },
          ],
        },
      }),
  );
  await page.route("**/api/repos/team/project/datasets/splits?*", (route) =>
    route.fulfill({
      status: 404,
      json: { error: { message: "Path not found" } },
    }),
  );
  await page.route("**/api/repos/team/project/tree?*", (route) => {
    const address = new URL(route.request().url());
    expect(address.searchParams.get("rev")).toBe(oid);
    const nested = address.searchParams.get("path_hex") === pathHex("data");
    return route.fulfill({
      json: {
        commit: oid,
        generation: 1,
        next: null,
        items: nested
          ? [
              {
                path: "data/test.parquet",
                path_hex: pathHex("data/test.parquet"),
                kind: "Blob",
                mode: "100644",
                oid,
              },
            ]
          : [
              {
                path: "data",
                path_hex: pathHex("data"),
                kind: "Tree",
                mode: "040000",
                oid,
              },
            ],
      },
    });
  });
  await page.goto("/team/project/datasets/main");
  const studio = page.getByRole("region", { name: "Data Studio" });
  await studio.getByRole("link", { name: "data", exact: true }).click();
  await expect(
    studio.getByRole("link", { name: "test.parquet", exact: true }),
  ).toBeVisible();
  await studio.getByRole("link", { name: "Parent folder" }).click();
  await expect(
    studio.getByRole("link", { name: "data", exact: true }),
  ).toBeVisible();
});

test("format-aware previews explore data, office files, media, and databases locally", async ({
  page,
}) => {
  test.setTimeout(60_000);
  const duckdbWorkerRequests: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("duckdb-browser-mvp.worker"))
      duckdbWorkerRequests.push(request.url());
  });
  const csv = "run,model,score\n1,small,0.91\n2,large,0.98\n";
  const svg =
    '<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="#0969da"/></svg>';
  const workbook = zipSync({
    "xl/workbook.xml": strToU8(
      '<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheets><sheet name="Experiments"/></sheets></workbook>',
    ),
    "xl/worksheets/sheet1.xml": strToU8(
      '<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row><c r="A1" t="inlineStr"><is><t>epoch</t></is></c><c r="B1" t="inlineStr"><is><t>loss</t></is></c></row><row><c r="A2"><v>1</v></c><c r="B2"><v>0.42</v></c></row></sheetData></worksheet>',
    ),
  });
  const SQL = await initSqlJs();
  const database = new SQL.Database();
  database.run(
    "CREATE TABLE runs (id INTEGER, model TEXT, score REAL); " +
      "INSERT INTO runs VALUES (1, 'large', 0.98); " +
      "CREATE VIEW top_runs AS SELECT * FROM runs WHERE score > 0.95;",
  );
  const sqlite = database.export();
  database.close();
  const parquet = new Uint8Array(
    parquetWriteBuffer({
      columnData: [
        { name: "run", data: [1, 2], type: "INT32" },
        { name: "score", data: [0.91, 0.98], type: "DOUBLE" },
      ],
    }),
  );
  const arrow = tableToIPC(
    tableFromArrays({ run: [1, 2], model: ["small", "large"] }),
    "file",
  );
  await routePreviewFiles(page, {
    "metrics.csv": {
      text: null,
      bytes: strToU8(csv),
    },
    "diagram.svg": { text: svg, bytes: strToU8(svg) },
    "report.xlsx": { text: null, bytes: workbook },
    "runs.sqlite": { text: null, bytes: sqlite },
    "features.parquet": {
      text: null,
      bytes: parquet,
      size: 5 * 1024 * 1024 * 1024,
    },
    "batch.arrow": { text: null, bytes: arrow },
    "handbook.pdf": {
      text: null,
      bytes: pdfBytes("Private in-browser PDF preview"),
    },
    "model.onnx": {
      text: null,
      bytes: new Uint8Array([0x08, 0x03, 0x12, 0x00, 0xff, 0x00]),
    },
  });

  await page.goto(`/team/project/blob/main/metrics.csv`);
  const csvWorkbench = page.getByRole("region", {
    name: "metrics.csv query workbench",
  });
  await expect(csvWorkbench.getByRole("cell", { name: "large" })).toBeVisible();
  const csvEditor = csvWorkbench.getByRole("textbox", { name: "SQL query" });
  await expect(csvWorkbench.locator(".cm-editor")).toBeVisible();
  await expect(
    csvWorkbench.locator(".cm-line span").filter({ hasText: "SELECT" }).first(),
  ).toHaveCSS("font-weight", "600");
  await csvEditor.fill("SELECT sc");
  await csvEditor.press("Control+Space");
  await expect(page.getByRole("option", { name: /score/ })).toBeVisible();
  await csvEditor.press("Enter");
  await expect(csvEditor).toHaveText("SELECT score");
  await csvEditor.fill("SELECT model, score FROM data WHERE score > 0.95");
  await csvWorkbench.getByRole("button", { name: "Run query" }).click();
  await expect(csvWorkbench.getByRole("cell", { name: "0.98" })).toBeVisible();
  await csvWorkbench.getByRole("button", { name: "Chart" }).click();
  await expect(
    csvWorkbench.getByRole("region", { name: "Query result chart" }),
  ).toBeVisible();
  await csvWorkbench.getByText("Recent runs", { exact: false }).click();
  await expect(csvWorkbench.getByText(/Query · success · 1 row/)).toBeVisible();

  await csvWorkbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT model, score FROM data");
  await csvWorkbench.getByRole("button", { name: "Explain" }).click();
  await expect(
    csvWorkbench.getByRole("region", { name: "Query plan", exact: true }),
  ).toBeVisible();
  const resultDownload = page.waitForEvent("download");
  await csvWorkbench
    .getByRole("button", { name: "Download query result as CSV" })
    .click();
  expect((await resultDownload).suggestedFilename()).toBe("metrics-query.csv");

  await csvWorkbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT sum(i) AS total FROM range(10000000000) values(i)");
  await csvWorkbench.getByRole("button", { name: "Run query" }).click();
  await csvWorkbench.getByRole("button", { name: "Stop query" }).click();
  await expect(csvWorkbench.getByText(/Query stopped/)).toBeVisible();
  await csvWorkbench.getByRole("button", { name: "Count rows" }).click();
  await csvWorkbench.getByRole("button", { name: "Run query" }).click();
  await expect(
    csvWorkbench.getByRole("region", { name: "Query result chart" }),
  ).toBeVisible();
  await csvWorkbench
    .getByRole("button", { name: "Table", exact: true })
    .click();
  await expect(csvWorkbench.getByRole("cell", { name: "2" })).toBeVisible();
  await page.setViewportSize({ width: 600, height: 900 });
  await expect(
    csvWorkbench.getByRole("textbox", { name: "SQL query" }),
  ).toBeVisible();
  await expect(
    csvWorkbench.getByRole("table", { name: "Query results" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1280, height: 720 });

  await page.goto(`/team/project/blob/main/diagram.svg`);
  const image = page.getByRole("img", { name: "Preview of diagram.svg" });
  await expect(image).toBeVisible();
  await expect
    .poll(() =>
      image.evaluate((node) => (node as HTMLImageElement).naturalWidth),
    )
    .toBe(80);
  const zoom = page.getByRole("slider", { name: "Image zoom" });
  await zoom.press("ArrowRight");
  await expect(zoom).toHaveAttribute("aria-valuenow", "125");

  await page.goto(`/team/project/blob/main/report.xlsx`);
  await expect(
    page.getByRole("navigation", { name: "Workbook sheets" }),
  ).toContainText("Experiments");
  await expect(page.getByRole("cell", { name: "0.42" })).toBeVisible();

  await page.goto(`/team/project/blob/main/runs.sqlite`);
  const sqliteWorkbench = page.getByRole("region", {
    name: "runs.sqlite query workbench",
  });
  await expect(
    sqliteWorkbench.getByRole("complementary", { name: "Dataset schema" }),
  ).toContainText("top_runs");
  await expect(
    sqliteWorkbench.getByRole("cell", { name: "large" }),
  ).toBeVisible();
  const sqliteEditor = sqliteWorkbench.getByRole("textbox", {
    name: "SQL query",
  });
  await sqliteEditor.fill("SELECT sc");
  await sqliteEditor.press("Control+Space");
  const sqliteCompletion = page.getByRole("option", { name: /score/ });
  await expect(sqliteCompletion).toBeVisible();
  await sqliteCompletion.click();
  await expect(sqliteEditor).toHaveText("SELECT score");
  await sqliteWorkbench
    .getByRole("searchbox", { name: "Filter columns" })
    .fill("score");
  await expect(
    sqliteWorkbench.getByTitle("Insert model into the query"),
  ).toHaveCount(0);
  await sqliteWorkbench
    .getByRole("searchbox", { name: "Filter columns" })
    .clear();
  await sqliteWorkbench.getByRole("button", { name: "top_runs" }).click();
  await sqliteWorkbench.getByRole("button", { name: "Sample rows" }).click();
  await expect(sqliteEditor).toContainText('FROM "top_runs"');
  await sqliteWorkbench.getByRole("button", { name: "Run query" }).click();
  await expect(
    sqliteWorkbench.getByRole("cell", { name: "large" }),
  ).toBeVisible();
  await sqliteEditor.fill("SELECT avg(score) AS average FROM runs");
  await sqliteWorkbench.getByRole("button", { name: "Run query" }).click();
  await expect(
    sqliteWorkbench.getByRole("columnheader", { name: "average" }),
  ).toBeVisible();
  await expect(
    sqliteWorkbench.getByRole("cell", { name: "0.98" }),
  ).toBeVisible();
  await sqliteEditor.fill(
    "WITH RECURSIVE count_up(value) AS (VALUES(0) UNION ALL SELECT value + 1 FROM count_up WHERE value < 100000000) SELECT sum(value) FROM count_up",
  );
  await sqliteWorkbench.getByRole("button", { name: "Run query" }).click();
  await sqliteWorkbench.getByRole("button", { name: "Stop query" }).click();
  await expect(sqliteWorkbench.getByText(/Query stopped/)).toBeVisible();
  await expect(
    sqliteWorkbench.getByRole("button", { name: "Run query" }),
  ).toBeEnabled();

  await page.goto(`/team/project/blob/main/features.parquet`);
  const parquetWorkbench = page.getByRole("region", {
    name: "features.parquet query workbench",
  });
  await expect
    .poll(() =>
      duckdbWorkerRequests.some(
        (url) =>
          new URL(url).searchParams.get("worker-policy") ===
          "duckdb-extensions-v1",
      ),
    )
    .toBe(true);
  await expect(parquetWorkbench).toContainText("5.00 GB");
  await expect(parquetWorkbench).toContainText("2 source rows");
  const parquetQuery = parquetWorkbench.getByRole("textbox", {
    name: "SQL query",
  });
  await parquetQuery.fill("SELECT  FROM data");
  await parquetQuery.press("Home");
  for (let index = 0; index < 7; index += 1)
    await parquetQuery.press("ArrowRight");
  await parquetWorkbench.getByTitle("Insert score into the query").click();
  await expect(parquetQuery).toHaveText('SELECT "score" FROM data');
  await parquetWorkbench
    .getByRole("button", { name: "Profile columns" })
    .click();
  await expect(parquetQuery).toContainText("approx_count_distinct");
  await parquetWorkbench.getByRole("button", { name: "Run query" }).click();
  const profileColumn = parquetWorkbench.getByRole("columnheader", {
    name: "column_name",
  });
  await profileColumn.getByRole("button").click();
  await expect(profileColumn).toHaveAttribute("aria-sort", "ascending");
  await parquetWorkbench.getByRole("button", { name: "Count rows" }).click();
  await parquetWorkbench.getByRole("button", { name: "Run query" }).click();
  const countResult = parquetWorkbench.getByRole("table", {
    name: "Query results",
  });
  await expect(countResult.getByRole("row")).toHaveCount(2);
  await expect(countResult.getByRole("cell", { name: "2" })).toBeVisible();

  await page.goto(`/team/project/blob/main/batch.arrow`);
  const arrowWorkbench = page.getByRole("region", {
    name: "batch.arrow query workbench",
  });
  await expect(arrowWorkbench).toContainText("2 source rows", {
    timeout: 15_000,
  });
  await expect(
    arrowWorkbench.getByRole("complementary", { name: "Dataset schema" }),
  ).toContainText("1 table");
  await arrowWorkbench
    .getByRole("textbox", { name: "SQL query" })
    .fill("SELECT model FROM data WHERE run = 2");
  await arrowWorkbench.getByRole("button", { name: "Run query" }).click();
  await expect(
    arrowWorkbench.getByRole("cell", { name: "large" }),
  ).toBeVisible();
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await page.goto(`/team/project/blob/main/handbook.pdf`);
  await expect(
    page.getByRole("img", { name: "Page 1 of handbook.pdf" }),
  ).toBeVisible();
  await expect(page.getByText("Page 1 of 1")).toBeVisible();
  await expect(page.getByText("Private in-browser PDF preview")).toBeAttached();

  await page.goto(`/team/project/blob/main/model.onnx`);
  await expect(page.getByText("ONNX model")).toBeVisible();
  await expect(
    page.getByRole("heading", { name: "Hex and ASCII" }),
  ).toBeVisible();
  await expect(page.getByText(/00000000\s+08 03 12 00 ff 00/)).toBeVisible();
});

test("audio previews play and pause using the shared media controls", async ({
  page,
}) => {
  await routePreviewFiles(page, {
    "sample.wav": { text: null, bytes: sampleWav() },
  });

  await page.goto("/team/project/blob/main/sample.wav");
  const player = page.getByRole("region", {
    name: "Audio preview of sample.wav",
  });
  const position = player.getByRole("slider", { name: "Playback position" });
  await expect(position).toHaveAttribute("aria-valuemax", "4");
  await player.getByRole("button", { name: "Play", exact: true }).click();
  await expect
    .poll(() =>
      player
        .locator("audio")
        .evaluate((node: HTMLAudioElement) => node.currentTime),
    )
    .toBeGreaterThan(0);
  await player.getByRole("button", { name: "Pause", exact: true }).click();
  await expect(
    player.getByRole("button", { name: "Play", exact: true }),
  ).toBeVisible();
  await chooseSelectOption(
    player.getByRole("combobox", { name: "Playback speed" }),
    "1.5",
  );
  await expect
    .poll(() =>
      player
        .locator("audio")
        .evaluate((node: HTMLAudioElement) => node.playbackRate),
    )
    .toBe(1.5);
});

test("blame and source panes resize with pointer and keyboard controls", async ({
  page,
}) => {
  await page.goto(`/team/project/blob/main/README.md`);
  await page.getByRole("button", { name: "Blame", exact: true }).click();

  const separator = page.getByRole("separator", {
    name: "Resize blame pane",
  });
  const blamePane = page.getByLabel("Blame commits");
  const sourcePane = page.getByLabel("File source");
  await expect(separator).toHaveAttribute("aria-valuenow", "48");
  await expect(blamePane).toBeVisible();
  await expect(sourcePane).toBeVisible();
  await expectNoAccessibilityViolations(page);

  const initialWidth = (await blamePane.boundingBox())?.width ?? 0;
  const handle = await separator.boundingBox();
  if (!handle) throw new Error("Blame resize handle is not visible");
  const grabX = handle.x + 2;
  await page.mouse.move(grabX, handle.y + 20);
  await page.mouse.down();
  await page.mouse.move(grabX + 1, handle.y + 20);
  await expect(separator).toHaveAttribute("aria-valuenow", "48");
  await page.mouse.move(grabX + 120, handle.y + 20);
  await page.mouse.up();
  await expect
    .poll(async () => (await blamePane.boundingBox())?.width ?? 0)
    .toBeGreaterThan(initialWidth + 80);

  await separator.press("Home");
  await expect(separator).toHaveAttribute("aria-valuenow", "25");
  await separator.press("ArrowRight");
  await expect(separator).toHaveAttribute("aria-valuenow", "30");
  await separator.dblclick();
  await expect(separator).toHaveAttribute("aria-valuenow", "48");

  const touch = await page.context().newCDPSession(page);
  const sendTouches = (
    type: "touchStart" | "touchMove" | "touchEnd" | "touchCancel",
    touchPoints: { id: number; x: number; y: number }[],
  ) => touch.send("Input.dispatchTouchEvent", { type, touchPoints });
  try {
    await touch.send("Emulation.setTouchEmulationEnabled", {
      enabled: true,
      maxTouchPoints: 2,
    });
    const box = (await separator.boundingBox())!;
    const first = {
      id: 1,
      x: box.x + box.width / 2,
      y: box.y + box.height / 2,
    };
    const moved = { ...first, x: first.x + 40 };
    await sendTouches("touchStart", [first]);
    await sendTouches("touchMove", [moved]);
    await expect
      .poll(async () => Number(await separator.getAttribute("aria-valuenow")))
      .toBeGreaterThan(48);
    const ownedValue = await separator.getAttribute("aria-valuenow");
    const current = (await separator.boundingBox())!;
    const second = { id: 2, x: current.x + current.width / 2, y: moved.y + 20 };
    // Capture the secondary native pointer before React rejects its pointerdown.
    // Its later capture loss must not end the owning pointer's drag.
    await separator.evaluate((node) => {
      node.addEventListener(
        "pointerdown",
        (event) => {
          const pointerId = (event as PointerEvent).pointerId;
          node.setAttribute("data-captured-pointer", String(pointerId));
          node.setPointerCapture(pointerId);
        },
        { once: true },
      );
    });
    await sendTouches("touchStart", [moved, second]);
    await sendTouches("touchMove", [moved, { ...second, x: second.x + 80 }]);
    await expect(separator).toHaveAttribute("aria-valuenow", ownedValue!);
    const captured = Number(
      await separator.getAttribute("data-captured-pointer"),
    );
    expect(captured).toBeGreaterThan(0);
    await separator.evaluate(
      (node, pointerId) => node.releasePointerCapture(pointerId),
      captured,
    );
    const secondaryMoved = { ...second, x: second.x + 81 };
    await sendTouches("touchMove", [moved, secondaryMoved]);
    await sendTouches("touchMove", [
      { ...moved, x: moved.x + 40 },
      secondaryMoved,
    ]);
    await expect
      .poll(async () => Number(await separator.getAttribute("aria-valuenow")))
      .toBeGreaterThan(Number(ownedValue));
    const beforeCancel = await separator.getAttribute("aria-valuenow");
    await sendTouches("touchCancel", []);

    const resumed = {
      ...first,
      x: (await separator.boundingBox())!.x + box.width / 2,
    };
    await sendTouches("touchStart", [resumed]);
    await sendTouches("touchMove", [{ ...resumed, x: resumed.x + 40 }]);
    await expect
      .poll(async () => Number(await separator.getAttribute("aria-valuenow")))
      .toBeGreaterThan(Number(beforeCancel));
    await sendTouches("touchEnd", []);
  } finally {
    await separator.evaluate((node) =>
      node.removeAttribute("data-captured-pointer"),
    );
    await touch.detach();
  }
});

test("file tree controls align the branch picker and place collapse after search", async ({
  page,
}) => {
  await page.clock.install();
  await page.goto(`/team/project/blob/main/README.md`);
  const sidebar = page.locator(".tree-sidebar");
  await expect(sidebar.getByText("Files", { exact: true })).toHaveCount(0);
  const branch = sidebar.getByRole("button", {
    name: /^Switch branches or tags/,
  });
  const search = sidebar.getByRole("button", { name: "Focus file search" });
  const collapse = sidebar.getByRole("button", { name: "Close file tree" });
  const searchBounds = await search.boundingBox();
  const collapseBounds = await collapse.boundingBox();
  expect(collapseBounds!.x).toBeGreaterThan(
    searchBounds!.x + searchBounds!.width,
  );
  expect(collapseBounds!.y).toBe(searchBounds!.y);
  const iconOffset = await branch.evaluate((node) => {
    const icon = node.querySelector('[data-icon="inline-start"]')!;
    return (
      icon.getBoundingClientRect().left - node.getBoundingClientRect().left
    );
  });
  expect(iconOffset).toBeLessThan(16);
  const arrowOffset = await branch.evaluate((node) => {
    const arrow = node.querySelector('[data-icon="inline-end"]')!;
    return (
      node.getBoundingClientRect().right - arrow.getBoundingClientRect().right
    );
  });
  expect(arrowOffset).toBeLessThan(16);

  await branch.click();
  const dialog = page.getByRole("dialog", { name: "Switch branches/tags" });
  await expect(dialog).toBeVisible();
  expect((await dialog.boundingBox())!.x).toBeCloseTo(
    (await branch.boundingBox())!.x,
    0,
  );
  // Move focus after unmount, before Radix restores the branch trigger.
  await page.clock.pauseAt(
    await page.evaluate(() => new Date(Date.now() + 100).toISOString()),
  );
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await search.click();
  await expect(page.locator("#repository-tree-search")).toBeFocused();
  await page.clock.runFor(1);
  await expect(page.locator("#repository-tree-search")).toBeFocused();
});

test("a short file leaves the tree usable after reopening and resizing", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1280, height: 1100 });
  const text = "# Short file\n";
  await routePreviewFiles(page, {
    "README.md": { text, bytes: strToU8(text) },
  });
  await page.goto("/team/project/blob/main/README.md");
  await expect(
    page.getByRole("region", { name: "File README.md" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Close file tree" }).click();
  await page.getByRole("button", { name: "Open file tree" }).click();

  const sidebar = page.locator(".tree-sidebar");
  const footer = page.locator(".site-footer");
  for (const height of [1100, 1280]) {
    await page.setViewportSize({ width: 1280, height });
    await expect
      .poll(async () => {
        const pane = (await sidebar.boundingBox())!;
        const bottom = (await footer.boundingBox())!;
        return Math.max(
          Math.abs(pane.y + pane.height - bottom.y),
          Math.abs(bottom.y + bottom.height - height),
        );
      })
      .toBeLessThanOrEqual(1);
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(sidebar).toBeHidden();
  await page.getByRole("button", { name: "Go to file" }).click();
  const drawer = page.getByRole("dialog", { name: "Repository files" });
  const search = drawer.getByRole("combobox", { name: "Go to file" });
  await expect(search).toBeFocused();
  await search.fill("readme");
  await expect(
    drawer.getByRole("option", { name: "README.md" }),
  ).toBeInViewport();
});

test("file tree scrolls independently while its resize grip stays viewport-centered", async ({
  page,
}) => {
  const source = "A line of repository content.\n".repeat(200);
  await routePreviewFiles(page, {
    "long.txt": { text: source, bytes: strToU8(source) },
  });
  await longFileTree(page);
  await page.goto(`/team/project/blob/main/long.txt`);
  const sidebar = page.locator(".tree-sidebar");
  const separator = page.getByRole("separator", {
    name: "Resize file tree pane",
  });
  const treeScroll = sidebar.locator(
    '[data-file-tree-virtualized-scroll="true"]',
  );
  await expect(treeScroll).toBeVisible();
  await expect(treeScroll).toHaveCSS("overscroll-behavior-y", "contain");
  const pagePosition = await page.evaluate(() => window.scrollY);
  const scrollport = (await treeScroll.boundingBox())!;
  const scrollbarX = scrollport.x + scrollport.width - 3;
  await page.mouse.move(scrollbarX, scrollport.y + 40);
  await page.mouse.wheel(0, 500);
  await expect
    .poll(() => treeScroll.evaluate((node) => node.scrollTop))
    .toBeGreaterThan(0);
  await expect(separator).toHaveAttribute("aria-valuenow", "320");
  await treeScroll.hover();
  await page.mouse.wheel(0, 10000);
  await expect
    .poll(() =>
      treeScroll.evaluate(
        (node) => node.scrollHeight - node.clientHeight - node.scrollTop,
      ),
    )
    .toBe(0);
  const endPosition = await treeScroll.evaluate((node) => node.scrollTop);
  await expect
    .poll(() => page.evaluate(() => window.scrollY))
    .toBe(pagePosition);

  // Leave room for the scrollport to grow as the repository header scrolls out.
  // A list already at its bottom would naturally clamp its previous offset.
  await page.mouse.wheel(0, -500);
  await expect
    .poll(() => treeScroll.evaluate((node) => node.scrollTop))
    .toBeLessThan(endPosition);
  const treePosition = await treeScroll.evaluate((node) => node.scrollTop);

  for (const scrollTop of [900, Number.MAX_SAFE_INTEGER]) {
    await page.evaluate((top) => window.scrollTo(0, top), scrollTop);
    await expect
      .poll(async () => {
        const pane = (await sidebar.boundingBox())!;
        const divider = (await separator.boundingBox())!;
        const grip = (await separator
          .locator(".pane-resizer-target")
          .boundingBox())!;
        return Math.max(
          Math.abs(divider.y + divider.height / 2 - (pane.y + pane.height / 2)),
          Math.abs(grip.y + grip.height / 2 - page.viewportSize()!.height / 2),
        );
      })
      .toBeLessThanOrEqual(1);
    await expect
      .poll(() => treeScroll.evaluate((node) => node.scrollTop))
      .toBe(treePosition);
  }
  await expect(separator).toBeInViewport();
  await separator.press("ArrowRight");
  await expect(separator).toHaveAttribute("aria-valuenow", "344");
});

test("file tree and content panes resize with pointer and keyboard controls", async ({
  page,
}) => {
  await page.goto(`/team/project/blob/main/README.md`);

  const separator = page.getByRole("separator", {
    name: "Resize file tree pane",
  });
  const treePane = page.locator(".tree-sidebar");
  const contentPane = page.locator(".code-main");
  await expect(separator).toHaveAttribute("aria-valuenow", "320");
  await expect(treePane).toBeVisible();
  await expect(contentPane).toBeVisible();
  await expectNoAccessibilityViolations(page);

  const initialWidth = (await treePane.boundingBox())?.width ?? 0;
  const handle = await separator.locator(".pane-resizer-target").boundingBox();
  if (!handle) throw new Error("File tree resize handle is not visible");
  const grabX = handle.x + 2;
  const grabY = handle.y + handle.height / 2;
  await page.mouse.move(grabX, grabY);
  await page.mouse.down();
  await page.mouse.move(grabX + 1, grabY);
  await expect(separator).toHaveAttribute("aria-valuenow", "321");
  await page.mouse.move(grabX + 120, grabY);
  await page.mouse.up();
  await expect
    .poll(async () => (await treePane.boundingBox())?.width ?? 0)
    .toBeGreaterThan(initialWidth + 80);

  await separator.press("Home");
  await expect(separator).toHaveAttribute("aria-valuenow", "240");
  await separator.press("ArrowRight");
  await expect(separator).toHaveAttribute("aria-valuenow", "264");
  await separator.locator(".pane-resizer-target").dblclick();
  await expect(separator).toHaveAttribute("aria-valuenow", "320");

  await page.setViewportSize({ width: 600, height: 900 });
  await expect(separator).toBeHidden();
  await expect(treePane).toBeHidden();
  await expect(contentPane).toBeVisible();
  await page.getByRole("button", { name: "Open file tree" }).click();
  await expect(
    page.getByRole("dialog", { name: "Repository files" }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
});

test("blame commit messages open their commit details", async ({ page }) => {
  await page.goto(`/team/project/blob/main/README.md`);
  await page.getByRole("button", { name: "Blame", exact: true }).click();

  const message = page.getByRole("link", {
    name: "Start the project documentation",
    exact: true,
  });
  await expect(message).toHaveAttribute(
    "href",
    `/team/project/commit/${"1".repeat(40)}`,
  );
  await message.click();
  await expect(
    page.getByRole("heading", {
      name: "Make the repository easier to browse",
      exact: true,
    }),
  ).toBeVisible();
});

test("footer groups the Crab mark and tagline into one compact signature", async ({
  page,
}) => {
  await page.goto("/");
  const headerMark = page.locator(".global-header .brand-mark");
  const footer = page.locator(".site-footer");
  const brand = footer.getByRole("link", { name: "Crab repositories" });
  const footerMark = brand.locator(".footer-brand-mark");
  const tagline = footer.getByText("Git for any file at any scale");
  await expect(headerMark).toBeVisible();
  await expect(footerMark).toBeVisible();
  expect(
    await headerMark.evaluate((image: HTMLImageElement) => image.naturalWidth),
  ).toBeGreaterThan(0);
  expect(
    await footerMark.evaluate((image: HTMLImageElement) => image.naturalWidth),
  ).toBeGreaterThan(0);
  await expect(tagline).toBeVisible();
  const spacing = await footer.evaluate((node) => {
    const brand = node.querySelector(".footer-brand")?.getBoundingClientRect();
    const tagline = node
      .querySelector(".footer-tagline")
      ?.getBoundingClientRect();
    return brand && tagline
      ? tagline.left - brand.right
      : Number.POSITIVE_INFINITY;
  });
  expect(spacing).toBeLessThanOrEqual(12);
});

test("code search preserves scope and links each match to the searched commit", async ({
  page,
}) => {
  const expression = "render NOT is:archived";
  let continuationAttempts = 0;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/code-search",
    (route) => {
      const request = new URL(route.request().url());
      expect(request.searchParams.get("q")).toBe(expression);
      expect(request.searchParams.get("kind")).toBe("symbol");
      expect(request.searchParams.get("path")).toBe("src");
      expect(request.searchParams.get("rev")).toBe("refs/heads/main");
      expect(request.searchParams.get("case_sensitive")).toBe("true");
      const cursor = request.searchParams.get("cursor");
      if (cursor) {
        expect(cursor).toBe("signed-search-cursor");
        if (++continuationAttempts === 1)
          return route.fulfill({
            status: 503,
            json: { error: { message: "Search is temporarily unavailable" } },
          });
      }
      const item = cursor ? "src/index.ts" : "src/render.ts";
      return route.fulfill({
        json: {
          commit: oid,
          scanned: cursor ? 1 : 3,
          skipped: cursor ? 0 : 1,
          next: cursor ? null : "signed-search-cursor",
          items: [
            {
              path: item,
              path_hex: pathHex(item),
              more_lines: false,
              lines: [
                {
                  line: cursor ? 7 : 2,
                  before: "export function ",
                  matched: "render",
                  after: "() {}",
                },
              ],
            },
          ],
        },
      });
    },
  );
  await page.goto("/team/project");
  await page
    .locator(".repo-overview-header")
    .getByRole("link", { name: "Search code", exact: true })
    .click();
  const form = page.getByRole("search", { name: "Search repository code" });
  await form.getByLabel("Search text").fill(expression);
  await chooseSelectOption(form.getByLabel("Search in"), "symbol");
  await form.getByLabel("Directory (optional)").fill("src");
  await form.getByRole("checkbox", { name: "Match case" }).check();
  await form.getByRole("button", { name: "Search", exact: true }).click();
  await expect(page).toHaveURL(/code-search\?.*kind=symbol/);
  const results = page.getByRole("region", { name: "Code search results" });
  await expect(
    results.getByText("1 matching file", { exact: false }),
  ).toBeVisible();
  await expect(
    results.getByText("Skipped 1 file", { exact: false }),
  ).toBeVisible();
  await expect(results.locator("mark")).toHaveText("render");
  const next = results.getByRole("button", { name: "Scan next page" });
  await next.click();
  await expect(results.getByRole("alert")).toHaveText(
    "Search is temporarily unavailable",
  );
  await expect(
    results.getByRole("link", { name: "src/render.ts" }),
  ).toBeVisible();
  await next.click();
  await expect(
    results.getByText("2 matching files", { exact: false }),
  ).toBeVisible();
  await expectNoAccessibilityViolations(page);
  const line = results.locator("a[href$='#L7']");
  await expect(line).toHaveAttribute(
    "href",
    `/team/project/blob/${oid}/src/index.ts#L7`,
  );
  await line.click();
  await expect(page).toHaveURL(`/team/project/blob/${oid}/src/index.ts#L7`);
  await page.goBack();
  await expect(form.getByLabel("Search text")).toHaveValue(expression);
});

test("Go to file finds a deep repository path before its directory is expanded", async ({
  page,
}) => {
  await page.setExtraHTTPHeaders({ "x-test-latest-commit": "fail-once" });
  await page.goto("/team/project");
  await expect(
    page.getByRole("button", { name: "Go to file T", exact: true }),
  ).toBeVisible();
  await page.keyboard.press("t");
  await expect(page.getByPlaceholder("Go to file")).toBeFocused();
  await page.getByPlaceholder("Go to file").fill("index");
  const result = page
    .getByLabel("Repository file search results")
    .getByRole("option", { name: "src/index.ts" });
  await expect(result).toBeVisible();
  await page.getByPlaceholder("Go to file").press("Enter");
  await expect(page).toHaveURL(/\/blob\/main\/src\/index\.ts$/);
  await expect(page.getByPlaceholder("Go to file")).toHaveValue("");
  await expect(page.getByLabel("Repository files")).toBeVisible();
  await expect(page.locator(".breadcrumb")).toContainText(
    "project/src/index.ts",
  );
  const latestCommit = page.locator(".latest-commit-error");
  await expect(latestCommit).toContainText("Latest commit unavailable");
  await expect(latestCommit).toContainText("repository read budget");
  await expect(page.locator(".file-panel")).toBeVisible();
  expect((await latestCommit.boundingBox())?.height).toBeLessThanOrEqual(60);
  await page.setExtraHTTPHeaders({});
  await page.getByRole("button", { name: "Retry latest commit" }).click();
  await expect(latestCommit).toHaveCount(0);
  await expect(page.locator(".latest-commit")).toContainText(
    "Update this path",
  );
});

test("deep links expand the active path and select its file", async ({
  page,
}) => {
  await page.goto(`/team/project/blob/main/src/index.ts`);
  const tree = page.locator('[aria-label="Repository files"]');
  // Directory loading and the selection frame finish after the tree mounts.
  await expect(
    tree.getByRole("treeitem", { name: "index.ts", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  const state = await tree.evaluate((tree) => {
    const rows = [
      ...(tree.shadowRoot?.querySelectorAll('[role="treeitem"]') ?? []),
    ];
    const active = rows.find(
      (row) => row.getAttribute("aria-selected") === "true",
    );
    return {
      active: active?.getAttribute("aria-label"),
      expanded: rows
        .filter((row) => row.getAttribute("aria-expanded") === "true")
        .map((row) => row.getAttribute("aria-label")),
    };
  });
  expect(state.active).toBe("index.ts");
  expect(state.expanded).toContain("src");
});

test("file tree opens new and existing files after tab switches without reloading folders", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/src/index.ts");
  const tabs = page.getByRole("navigation", { name: "Open items" });
  const file = (name: string) =>
    page.getByRole("treeitem", { name, exact: true });
  const tab = (name: string) =>
    tabs.getByRole("link", { name: `Switch to ${name}` });
  await expect(file("index.ts")).toHaveAttribute("aria-selected", "true");
  const reads: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/tree"))
      reads.push(request.url());
  });
  await file("README.md").click();
  await expect(page.getByRole("link", { name: "source entry" })).toBeVisible();
  await file("file2.txt").click();
  await expect(tab("file2.txt")).toHaveAttribute("aria-current", "page");
  const selected = page.getByRole("treeitem", { selected: true });
  for (const name of ["index.ts", "README.md", "file2.txt", "index.ts"]) {
    await tab(name).click();
    await expect(selected).toHaveCount(1);
    await expect(selected).toHaveAccessibleName(name);
  }
  await file("README.md").click();
  await expect(page).toHaveURL("/team/project/blob/main/README.md");
  await expect(page.getByRole("link", { name: "source entry" })).toBeVisible();
  await expect(tabs.getByRole("link")).toHaveCount(3);
  await file("zeta.txt").click();
  await expect(page).toHaveURL("/team/project/blob/main/zeta.txt");
  await expect(tab("zeta.txt")).toHaveAttribute("aria-current", "page");
  await expect(file("src")).toHaveAttribute("aria-expanded", "true");
  expect(reads).toEqual([]);
  const first = await tabs.getByRole("link").first().boundingBox();
  expect(first?.x).toBe(0);
  expect(first?.height).toBeLessThanOrEqual(32);
});

test("file tree keeps expanded folders when desktop tabs reopen on a phone", async ({
  page,
}) => {
  await page.goto("/team/project/blob/main/README.md");
  await page.getByRole("link", { name: "source entry" }).click();
  const entry = page.getByRole("treeitem", { name: "index.ts", exact: true });
  await expect(entry).toHaveAttribute("aria-selected", "true");
  await page.setViewportSize({ width: 390, height: 844 });
  const openFiles = page.getByRole("button", { name: "Open file tree" });
  await openFiles.click();
  await expect(entry).toBeVisible();
  await page.getByRole("treeitem", { name: "README.md", exact: true }).click();
  await expect(page).toHaveURL("/team/project/blob/main/README.md");
  await openFiles.click();
  await entry.click();
  await expect(page).toHaveURL("/team/project/blob/main/src/index.ts");
});

test("file tree follows the directory revision while another commit remains open", async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid },
          generation: 1,
          refs: [
            { name: "refs/heads/main", oid },
            { name: "refs/heads/topic", oid: pathOid },
          ],
        },
      }),
  );
  await page.goto("/team/project/blob/main/README.md");
  const src = page.getByRole("treeitem", { name: "src", exact: true });
  await src.click();
  await expect(page).toHaveURL("/team/project/tree/main/src");
  await page.getByRole("button", { name: /^Switch branches or tags/ }).click();
  await page.getByRole("menuitemradio", { name: "topic", exact: true }).click();
  await expect(page).toHaveURL("/team/project/tree/topic/src");
  await expect(src).toHaveCount(1);
  await page.getByRole("treeitem", { name: "zeta.txt", exact: true }).click();
  await expect(page).toHaveURL("/team/project/blob/topic/zeta.txt");
  await page.getByRole("link", { name: "Switch to README.md" }).click();
  await expect(src).toHaveAttribute("aria-expanded", "true");
  await page.getByRole("treeitem", { name: "index.ts", exact: true }).click();
  await expect(page).toHaveURL("/team/project/blob/main/src/index.ts");
});

test("file tree restores nested expansions on refresh and respects later collapses", async ({
  page,
}) => {
  await page.route(
    (url) =>
      url.pathname.endsWith("/tree") &&
      url.searchParams.get("path_hex") === pathHex("src"),
    (route) =>
      route.fulfill({
        json: {
          items: [
            {
              path: "src/lib",
              path_hex: pathHex("src/lib"),
              kind: "Tree",
              mode: "040000",
              oid,
            },
          ],
          next: null,
          commit: oid,
          generation: 1,
          directory_oid: oid,
        },
      }),
  );
  await page.goto("/team/project/blob/main/README.md");
  const src = page.getByRole("treeitem", { name: "src", exact: true });
  const lib = page.getByRole("treeitem", { name: "lib", exact: true });
  const readmeTab = page.getByRole("link", { name: "Switch to README.md" });
  await src.click();
  await lib.click();
  await expect(lib).toHaveAttribute("aria-expanded", "true");
  await readmeTab.click();
  await expect(page).toHaveURL("/team/project/blob/main/README.md");
  const reads: string[] = [];
  // Strict Mode cancels the first root fetch during its mount check.
  page.on("response", (response) => {
    const url = new URL(response.url());
    if (url.pathname.endsWith("/tree"))
      reads.push(url.searchParams.get("path_hex") ?? "");
  });
  await page.reload();
  await expect(lib).toHaveAttribute("aria-expanded", "true");
  await expect(
    page.getByRole("treeitem", { selected: true }),
  ).toHaveAccessibleName("README.md");
  await expect
    .poll(() => reads)
    .toEqual(["", pathHex("src"), pathHex("src/lib")]);
  await src.click();
  await expect(src).toHaveAttribute("aria-expanded", "false");
  await readmeTab.click();
  await expect(page).toHaveURL("/team/project/blob/main/README.md");
  reads.length = 0;
  await page.reload();
  await expect(src).toHaveAttribute("aria-expanded", "false");
  expect(reads).toEqual([""]);
});

test("file tree restores the exact scroll position on refresh even away from the active row", async ({
  page,
}) => {
  await longFileTree(page);
  await page.goto("/team/project/blob/main/file-0.txt");
  await expect(page.locator(".file-source-code")).toBeVisible();
  const scroll = page.locator(
    ".tree-sidebar [data-file-tree-virtualized-scroll]",
  );
  await expect(
    page.getByRole("treeitem", { name: "file-0.txt", selected: true }),
  ).toBeVisible();
  await scroll.evaluate((el) => {
    el.scrollTop = 1450;
  });
  const row = page.getByRole("treeitem", { name: "file-50.txt" });
  await expect(row).toBeInViewport();
  await page.reload();
  await expect(row).toBeInViewport();
  expect(await scroll.evaluate((el) => el.scrollTop)).toBe(1450);
});

test("file tree retains its scroll position across file and section switches", async ({
  page,
}) => {
  await longFileTree(page);
  await page.goto("/team/project/blob/main/file-0.txt");
  await expect(page.locator(".file-source-code")).toBeVisible();
  const scroll = page.locator(
    ".tree-sidebar [data-file-tree-virtualized-scroll]",
  );
  const row = page.getByRole("treeitem", { name: "file-50.txt", exact: true });
  await expect(
    page.getByRole("treeitem", { name: "file-0.txt", exact: true }),
  ).toHaveAttribute("aria-selected", "true");
  await scroll.evaluate((el) => {
    el.scrollTop = 1450;
  });
  await expect(row).toBeInViewport();
  // Pierre disables pointer events while its virtual list is scrolling.
  await expect(row).toHaveCSS("pointer-events", "auto");
  const top = await scroll.evaluate((el) => el.scrollTop);
  await row.click();
  const link = page.getByRole("link", { name: "Switch to file-50.txt" });
  await expect(link).toHaveAttribute("aria-current", "page");
  await expect(row).toHaveAttribute("aria-selected", "true");
  expect(await scroll.evaluate((el) => el.scrollTop)).toBe(top);
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues" })
    .click();
  await expect(scroll).toHaveCount(0);
  await link.click();
  await expect(row).toHaveAttribute("aria-selected", "true");
  expect(await scroll.evaluate((el) => el.scrollTop)).toBe(top);

  for (const name of ["file-0.txt", "file-50.txt", "file-0.txt"]) {
    await page.getByRole("link", { name: `Switch to ${name}` }).click();
    const active = page.getByRole("treeitem", {
      name,
      selected: true,
      exact: true,
    });
    await expect(active).toBeInViewport();
  }
});

test("one directory click selects, expands, and loads its children", async ({
  page,
}) => {
  const treeRequests: string[] = [];
  page.on("request", (request) => {
    if (new URL(request.url()).pathname.endsWith("/tree"))
      treeRequests.push(request.url());
  });
  await page.goto(`/team/project/blob/main/README.md`);
  const tree = page.locator('[aria-label="Repository files"]');
  const directory = tree.getByRole("treeitem", {
    name: "src",
    exact: true,
  });
  await expect(directory).toHaveAttribute("aria-expanded", "false");
  await page.waitForLoadState("networkidle");
  treeRequests.length = 0;

  await directory.click();

  await expect(page).toHaveURL("/team/project/tree/main/src");
  await expect(directory).toHaveAttribute("aria-selected", "true");
  await expect(directory).toHaveAttribute("aria-expanded", "true");
  await expect(
    tree.getByRole("treeitem", { name: "index.ts", exact: true }),
  ).toBeVisible();
  expect(
    treeRequests.filter((url) => !new URL(url).searchParams.get("path_hex")),
  ).toHaveLength(0);

  await directory.click();
  await expect(directory).toHaveAttribute("aria-expanded", "false");
  await expect(
    tree.getByRole("treeitem", { name: "index.ts", exact: true }),
  ).toHaveCount(0);
});

test("inline file creation keeps editor settings and drafts through preview and commit review", async ({
  page,
}) => {
  await page.goto("/team/project/new/main/src");
  await expect(page.locator('[aria-label="Repository files"]')).toBeVisible();
  const filename = page.getByRole("textbox", {
    name: "File name",
    exact: true,
  });
  const editor = page.getByRole("textbox", {
    name: "File content",
    exact: true,
  });
  const commit = page.getByRole("button", {
    name: "Commit changes…",
    exact: true,
  });
  await expect(commit).toBeDisabled();
  await filename.fill("guide.md");
  await page.getByRole("combobox", { name: "Tab size", exact: true }).click();
  await page.getByRole("option", { name: "4", exact: true }).click();
  await editor.fill("alpha");
  await editor.press("Home");
  await editor.press("Tab");
  await expect(editor).toHaveText(/^ {4}alpha$/);
  await editor.press("ControlOrMeta+z");
  await expect(editor).toHaveText("alpha");
  await page
    .getByRole("combobox", { name: "Line wrapping", exact: true })
    .click();
  await page.getByRole("option", { name: "Soft wrap", exact: true }).click();
  await expect(editor).toHaveCSS("white-space", "break-spaces");
  const draft = "# Draft guide\n\n[Readme](../README.md)\n";
  await editor.fill(draft);
  await page.getByRole("tab", { name: "Preview", exact: true }).click();
  await expect(
    page.getByRole("heading", { name: "Draft guide" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Readme", exact: true }),
  ).toHaveAttribute("href", "/team/project/blob/main/README.md");
  await page.getByRole("tab", { name: "Edit", exact: true }).click();
  await expect(editor.locator(".cm-line")).toHaveText(draft.split("\n"));
  await editor.focus();
  await editor.press("Escape");
  await editor.press("Tab");
  await expect(editor).not.toBeFocused();
  await commit.click();
  const dialog = page.getByRole("dialog", {
    name: "Commit changes",
    exact: true,
  });
  await expect(dialog.getByLabel("Commit message")).toHaveValue(
    "Create guide.md",
  );
  await dialog.getByLabel("Commit message").fill("Add the draft guide");
  await dialog
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  await expect(commit).toBeFocused();
  await expect(editor.locator(".cm-line")).toHaveText(draft.split("\n"));
  await commit.click();
  await expect(dialog.getByLabel("Commit message")).toHaveValue(
    "Add the draft guide",
  );
  await page.route(
    (url) => url.pathname.endsWith("/contents"),
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      expect(route.request().postDataJSON()).toEqual({
        request_id: expect.any(String),
        branch: "refs/heads/main",
        expected_head: oid,
        path_hex: pathHex("src/guide.md"),
        content: draft,
        message: "Add the draft guide",
      });
      await route.fulfill({
        status: 409,
        json: {
          error: {
            message: "The branch changed. Your draft is still available.",
          },
        },
      });
    },
  );
  await dialog
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  await expect(dialog.getByRole("alert")).toContainText("The branch changed");
  await dialog
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  await expect(editor.locator(".cm-line")).toHaveText(draft.split("\n"));
  for (const [width, theme] of [
    [1280, "light"],
    [390, "dark"],
  ] as const) {
    await page.setViewportSize({ width, height: 900 });
    await selectTheme(page, theme);
    expect(
      await page.evaluate(
        () => document.documentElement.scrollWidth <= innerWidth,
      ),
    ).toBe(true);
    await expectNoAccessibilityViolations(page);
    await commit.click();
    await dialog.evaluate((element) =>
      Promise.all(
        element.getAnimations().map((animation) => animation.finished),
      ),
    );
    await expectNoAccessibilityViolations(page);
    await dialog
      .getByRole("button", { name: "Cancel changes", exact: true })
      .click();
    expect(
      await editor
        .locator(".cm-line")
        .first()
        .evaluate((line) => {
          return (
            getComputedStyle(line, "::selection").color ===
            getComputedStyle(line).color
          );
        }),
    ).toBe(true);
  }
});

test("source editor recolors live edits, filename changes and themes without losing undo", async ({
  page,
}, info) => {
  const errors: string[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.goto("/team/project/new/main/src");
  const filename = page.getByRole("textbox", {
    name: "File name",
    exact: true,
  });
  const editor = page.getByRole("textbox", {
    name: "File content",
    exact: true,
  });
  await filename.fill("example.ts");
  const draft =
    'const title = "🦀 Crab";\n/* comment\ncontinued */\nconst count = 42;';
  await editor.fill(draft);
  const colors = () =>
    editor
      .locator(".cm-line span[style]")
      .evaluateAll((nodes) =>
        nodes.map((node) => getComputedStyle(node).color),
      );
  await expect
    .poll(async () => new Set(await colors()).size)
    .toBeGreaterThan(2);
  const light = await colors();
  await editor.press("ControlOrMeta+End");
  await editor.press("Enter");
  await editor.pressSequentially("const ready = true;");
  await expect(
    editor.locator(".cm-line").last().locator("span[style]"),
  ).not.toHaveCount(0);
  await editor.press("ControlOrMeta+z");
  await expect(editor).not.toContainText("const ready = true;");
  await filename.fill("example.txt");
  await expect.poll(async () => new Set(await colors()).size).toBe(1);
  await filename.fill("example.ts");
  await expect
    .poll(async () => new Set(await colors()).size)
    .toBeGreaterThan(2);
  await selectTheme(page, "dark");
  await expect.poll(colors).not.toEqual(light);
  await editor.focus();
  await editor.press("ControlOrMeta+Shift+KeyZ");
  await expect(editor).toContainText("const ready = true;");
  await page.getByRole("tab", { name: "Preview", exact: true }).click();
  await expect(page.locator(".file-code-preview [data-code]")).toContainText(
    "const ready = true;",
  );
  await page.getByRole("tab", { name: "Edit", exact: true }).click();
  for (const width of [1440, 600]) {
    await page.setViewportSize({ width, height: 1000 });
    await page.screenshot({
      path: info.outputPath(`source-editor-dark-${width}.png`),
    });
  }
  expect(errors).toEqual([]);
});

test("file-tree add menu commits a file and keeps GitHub control spacing", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto(`/team/project/blob/main/README.md`);
  const add = page.getByRole("button", {
    name: "Add file",
    exact: true,
  });
  await expect(add).toBeVisible();
  await expect(add).toHaveCSS("width", "32px");
  await expect(add).toHaveCSS("height", "32px");
  await add.click();
  await page.getByRole("menuitem", { name: "Create new file" }).click();
  await expect(
    page.getByRole("heading", { name: "Create new file" }),
  ).toBeVisible();
  await expect(page.getByLabel("File name")).toBeFocused();
  await page.setViewportSize({ width: 360, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(360);
  await page.getByLabel("File name").fill("NEW.md");
  await page.getByLabel("File content").fill("Created from Crab\n");
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  await page.getByLabel("Commit message").fill("Create NEW.md");
  await page.getByRole("button", { name: "Commit changes" }).click();
  await expect(page).toHaveURL(/\/blob\/main\/NEW\.md$/);
  await expect(page.locator(".breadcrumb")).toContainText("project/NEW.md");
  await page.getByRole("button", { name: "Copy file contents" }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("Hello, team!");
});

test("Data Studio creates the first dataset on mobile in one commit", async ({
  page,
}) => {
  await page.setViewportSize({ width: 375, height: 740 });
  await page.route(
    (url) => url.pathname.endsWith("/refs"),
    (r) =>
      r.fulfill({
        json: {
          head: null,
          unborn_head: "refs/heads/main",
          refs: [],
          generation: 1,
        },
      }),
  );
  const requests: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/uploads"),
    (r) => {
      requests.push(r.request().postData()!);
      const body = r.request().postDataJSON();
      return r.fulfill({
        status: 201,
        json: {
          repository_id: "00000000-0000-4000-8000-000000000099",
          request_id: body.request_id,
          branch: body.branch,
          commit: "2".repeat(40),
          paths_hex: body.files.map((f: { path_hex: string }) => f.path_hex),
        },
      });
    },
  );
  await page.goto("/team/project/datasets/main?scenario=protected");
  await page.getByRole("button", { name: "Create dataset" }).click();
  const wizard = page.getByRole("dialog", { name: "Create dataset" });
  await wizard.getByLabel("Dataset title").fill("My corpus");
  await wizard.getByLabel("Language codes").fill("en, fr");
  await wizard.getByRole("button", { name: "Choose data" }).click();
  const pick = wizard.getByLabel("Choose files to upload");
  const file = {
    name: "train.csv",
    mimeType: "text/csv",
    buffer: Buffer.from("id,text\n1,train\n"),
  };
  await pick.setInputFiles({ ...file, name: "sample.exe" });
  await expect(wizard.getByRole("alert")).toContainText("Choose CSV");
  await pick.setInputFiles([file, { ...file, name: "test.csv" }]);
  const split = wizard.getByLabel("Split for test.csv");
  await expect(split).toHaveValue("test");
  await split.fill("all");
  const review = wizard.getByRole("button", { name: "Review dataset" });
  await review.click();
  await expect(wizard.getByRole("alert")).toContainText("reserved");
  await split.fill("validation");
  await wizard.getByRole("button", { name: "Back" }).click();
  await expect(wizard.getByLabel("Dataset title")).toHaveValue("My corpus");
  await wizard.getByRole("button", { name: "Choose data" }).click();
  await review.click();
  await expect(wizard.getByText("First commit on main")).toBeVisible();
  await wizard.getByText("Create README.md").click();
  const card = await wizard.locator("pre").textContent();
  expect(card).toContain('language: ["en","fr"]');
  expect(card).toContain('split: "validation"');
  expect(card).toContain("# My corpus");
  expect(requests).toHaveLength(0);
  expect(
    await wizard.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
  await expectNoAccessibilityViolations(page);
  await wizard
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  await expect(
    page.getByRole("link", { name: "Open dataset", exact: true }),
  ).toHaveAttribute("href", /\/datasets\/2{40}.*split=train/);
  expect(requests).toHaveLength(1);
  expect(JSON.parse(requests[0])).toMatchObject({
    expected_head: "0".repeat(40),
    branch: "refs/heads/main",
    files: [
      ...["train.csv", "test.csv"].map((name) => ({
        path_hex: pathHex("data/" + name),
        content_base64: file.buffer.toString("base64"),
      })),
      { path_hex: pathHex("README.md"), content: card },
    ],
  });
});

test("Data Studio publishes on a protected branch and recovers the exact card with original files", async ({
  page,
}) => {
  const requests: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/datasets/splits"),
    (r) => r.fulfill({ status: 404, json: { message: "No dataset" } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/file-preview"),
    (r) =>
      r.fulfill({
        json: {
          mode: "100644",
          commit: oid,
          oid: "6".repeat(40),
          classification: "OrdinaryGit",
          preview: { state: "inline", text: "# Keep me\n" },
        },
      }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/uploads"),
    (r) => {
      requests.push(r.request().postData()!);
      if (requests.length === 1) return r.abort("failed");
      const body = r.request().postDataJSON();
      return r.fulfill({
        status: 201,
        json: {
          repository_id: "00000000-0000-4000-8000-000000000099",
          request_id: body.request_id,
          branch: "refs/heads/" + body.new_branch,
          commit: "8".repeat(40),
          paths_hex: body.files.map((f: { path_hex: string }) => f.path_hex),
        },
      });
    },
  );
  await page.goto("/team/project/datasets/main?scenario=protected");
  await page.getByRole("button", { name: "Create dataset" }).click();
  const wizard = page.getByRole("dialog", { name: "Create dataset" });
  await wizard.getByRole("button", { name: "Choose data" }).click();
  const original = {
    name: "train.jsonl",
    mimeType: "application/x-ndjson",
    buffer: Buffer.from('{"id":7}\n'),
  };
  await wizard.getByLabel("Choose files to upload").setInputFiles(original);
  await wizard.getByRole("button", { name: "Review dataset" }).click();
  await wizard.getByLabel("New branch name").fill("dataset-proposal");
  await wizard.getByRole("button", { name: "Propose changes" }).click();
  await expect.poll(() => requests.length).toBe(1);
  const body = JSON.parse(requests[0]);
  expect(body).toMatchObject({
    expected_head: oid,
    new_branch: "dataset-proposal",
  });
  expect(body.files[1]).toMatchObject({
    expected_blob: "6".repeat(40),
    content: expect.stringContaining("# Keep me\n"),
  });
  await page.reload();
  const recovery = await openRecovery(page, "Saved file command");
  await recovery
    .getByLabel("Reselect original upload files")
    .setInputFiles(original);
  await recovery
    .getByRole("button", { name: "Retry original file command" })
    .click();
  await expect(recovery.getByRole("status")).toContainText("8".repeat(40));
  expect(requests).toEqual([requests[0], requests[0]]);
});
test("Data Studio preserves existing card metadata and hides creation on a pinned commit", async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname.endsWith("/datasets/splits"),
    (r) => r.fulfill({ status: 404, json: { message: "No dataset" } }),
  );
  await page.route(
    (url) => url.pathname.endsWith("/file-preview"),
    (r) =>
      r.fulfill({
        json: {
          mode: "100644",
          commit: oid,
          oid: pathOid,
          classification: "OrdinaryGit",
          preview: {
            state: "inline",
            text: "---\nlicense: mit\n---\n# Project\n",
          },
        },
      }),
  );
  let uploads = 0;
  await page.route(
    (url) => url.pathname.endsWith("/uploads"),
    (r) => {
      uploads++;
      return r.abort();
    },
  );
  const create = page.getByRole("button", { name: "Create dataset" });
  await page.goto("/team/project/datasets/" + oid);
  await expect(page.getByRole("region", { name: "Data Studio" })).toBeVisible();
  await expect(create).toHaveCount(0);
  await page.goto("/team/project/datasets/main");
  await create.click();
  const wizard = page.getByRole("dialog", { name: "Create dataset" });
  await wizard.getByLabel("Language codes").fill("invalid code");
  const choose = wizard.getByRole("button", { name: "Choose data" });
  await expect(choose).toBeDisabled();
  await wizard.getByLabel("Language codes").fill("en");
  await choose.click();
  await wizard.getByLabel("Choose files to upload").setInputFiles({
    name: "data.csv",
    mimeType: "text/csv",
    buffer: Buffer.from("id\n1\n"),
  });
  await wizard.getByRole("button", { name: "Review dataset" }).click();
  await expect(wizard.getByRole("alert")).toContainText(
    "already has front matter",
  );
  await expect(
    wizard.getByRole("button", { name: "Commit changes" }),
  ).toHaveCount(0);
  expect(uploads).toEqual(0);
});

test("file-tree add menu uploads text and binary files in one commit", async ({
  page,
}) => {
  await page.goto(`/team/project/blob/main/README.md`);
  await page.getByRole("button", { name: "Add file" }).click();
  await page.getByRole("menuitem", { name: "Upload files" }).click();
  await expect(
    page.getByRole("heading", { name: "Upload files" }),
  ).toBeVisible();
  await page.getByLabel("Choose files to upload").evaluate((element) => {
    const transfer = new DataTransfer();
    transfer.items.add(
      new File(["alpha\n"], "notes.txt", { type: "text/plain" }),
    );
    transfer.items.add(
      new File([new Uint8Array([0, 255, 10, 128])], "raw.bin", {
        type: "application/octet-stream",
      }),
    );
    const input = element as HTMLInputElement;
    input.files = transfer.files;
    input.dispatchEvent(new Event("change", { bubbles: true }));
  });
  const files = page.getByRole("list", { name: "Files to upload" });
  await expect(files).toContainText("notes.txt");
  await expect(files).toContainText("raw.bin");
  await page.setViewportSize({ width: 360, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(360);
  await page.getByLabel("Commit message").fill("Upload repository files");
  await page.getByRole("button", { name: "Commit changes" }).click();
  await expect(page).toHaveURL(/\/(tree|blob)\/main(?:\/|$)/);
  await expect(
    page.getByRole("region", { name: "Folders and files" }),
  ).toContainText("raw.bin");
});

test("protected file edits create a review branch and open the exact comparison", async ({
  page,
}) => {
  await page.goto(`/team/project/edit/main/README.md?scenario=protected`);
  await expect(
    page.getByRole("heading", { name: "Editing README.md" }),
  ).toBeVisible();
  const direct = page.getByRole("radio", {
    name: /Commit directly to main/,
  });
  await expect(direct).toBeDisabled();
  await expect(
    page.getByRole("radio", {
      name: /Create a new branch for this commit/,
    }),
  ).toBeChecked();
  await page.getByLabel("File content").fill("# Proposed in Crab\n");
  await page.getByLabel("Commit message").fill("Propose README update");
  await page.getByLabel("New branch name").fill("docs/readme-review");
  await page.getByRole("button", { name: "Propose changes" }).click();
  await expect(page).toHaveURL(/\/compare\//);
  await expect(page.getByRole("combobox", { name: "base:" })).toHaveText(
    "main",
  );
  await expect(page.getByRole("combobox", { name: "compare:" })).toHaveText(
    "docs/readme-review",
  );
  await expect(
    page.getByRole("textbox", { name: "Title", exact: true }),
  ).toHaveValue("Propose README update");
});

test("branch file actions edit and delete through reviewable commit pages", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto(`/team/project/blob/main/README.md`);
  const edit = page.getByRole("button", {
    name: "Edit this file",
    exact: true,
  });
  const remove = page.getByRole("button", {
    name: "Delete this file",
    exact: true,
  });
  await expect(edit).toBeVisible();
  await expect(remove).toBeVisible();

  await edit.click();
  await expect(
    page.getByRole("heading", { name: "Editing README.md" }),
  ).toBeVisible();
  await expect(page.getByLabel("File content")).toBeFocused();
  await page.getByLabel("File content").fill("# Edited in Crab\n");
  await page.getByLabel("Commit message").fill("Update README");
  await page.getByRole("button", { name: "Commit changes" }).click();
  await page.getByRole("button", { name: "Copy file contents" }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("# Edited in Crab\n");

  await page
    .getByRole("button", { name: "Delete this file", exact: true })
    .click();
  await expect(
    page.getByRole("heading", { name: "Delete README.md" }),
  ).toBeVisible();
  await expect(page.locator(".delete-file-summary")).toContainText(
    "remain available in the repository history",
  );
  const direct = page.getByRole("radio", { name: "Commit directly to main" });
  const propose = page.getByRole("radio", {
    name: "Create a new branch for this commit and start a pull request",
  });
  await direct.focus();
  await direct.press("ArrowDown");
  await expect(propose).toBeChecked();
  await expect(page.getByLabel("New branch name")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Propose changes" }),
  ).toBeDisabled();
  await propose.press("ArrowUp");
  await expect(direct).toBeChecked();
  await expect(page.getByLabel("New branch name")).toHaveCount(0);
  await page.getByLabel("Commit message").fill("Delete README");
  await page.getByRole("button", { name: "Commit changes" }).click();
  await expect(page).toHaveURL("/team/project/tree/main");
  await expect(
    page.getByRole("region", { name: "Folders and files" }),
  ).not.toContainText("README.md");
});

test("mobile Code menu stays within the viewport and theme selection persists", async ({
  page,
}) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/team/project");
  await expect(page.getByRole("table")).toBeVisible();
  const codeButton = page.getByRole("button", { name: "Code", exact: true });
  const dialog = page.getByRole("dialog", { name: "Clone with HTTP" });
  for (const [width, theme] of [
    [320, "light"],
    [360, "dark"],
    [390, "light"],
  ] as const) {
    await page.setViewportSize({ width, height: 800 });
    await selectTheme(page, theme);
    await codeButton.click();
    await expect(dialog).toBeVisible();
    await expect(
      dialog.getByLabel("Repository URL", { exact: true }),
    ).toHaveValue(`${new URL(page.url()).origin}/git/team/project.git`);
    await expect(
      dialog.getByRole("button", { name: "Copy URL", exact: true }),
    ).toBeVisible();
    await expect(
      dialog.getByRole("link", { name: "Download ZIP" }),
    ).toHaveAttribute("href", `/api/repos/team/project/archive?rev=${oid}`);
    const geometry = await dialog.evaluate((menu) => {
      const bounds = menu.getBoundingClientRect();
      return {
        viewport: innerWidth,
        body: document.documentElement.scrollWidth,
        left: bounds.left,
        right: bounds.right,
      };
    });
    expect(geometry.body).toBeLessThanOrEqual(geometry.viewport);
    expect(geometry.left).toBeGreaterThanOrEqual(0);
    expect(geometry.right).toBeLessThanOrEqual(geometry.viewport);
    await codeButton.click();
    await expect(dialog).toHaveCount(0);
  }
  await page.reload();
  await expect(page.locator("html")).toHaveCSS("color-scheme", "light");
});

test("Code menu popover dismisses on outside click and Escape", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/team/project");
  await expect(page.getByRole("table")).toBeVisible();

  const codeButton = page.getByRole("button", { name: "Code", exact: true });
  const dialog = page.getByRole("dialog", { name: "Clone with HTTP" });

  await codeButton.click();
  await expect(dialog).toBeVisible();
  await expect(dialog.getByRole("tab", { name: "Hugging Face" })).toHaveCount(
    0,
  );
  await expect(codeButton).toHaveAttribute("aria-expanded", "true");

  await dialog.getByLabel("Repository URL", { exact: true }).focus();
  await dialog.getByRole("button", { name: "Copy URL", exact: true }).click();
  await expect(
    dialog.getByRole("button", { name: "Copied", exact: true }),
  ).toBeVisible();
  await expect(dialog).toBeVisible();

  await page.getByRole("table").click({ position: { x: 24, y: 24 } });
  await expect(dialog).toHaveCount(0);
  await expect(codeButton).toHaveAttribute("aria-expanded", "false");

  await codeButton.click();
  await expect(
    dialog.getByRole("button", { name: "Copy URL", exact: true }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(codeButton).toBeFocused();

  await page.goto("/team/project/blob/main/README.md");
  await page
    .getByRole("button", { name: "Close file tree", exact: true })
    .click();
  const compactButton = page.getByRole("button", {
    name: "Repository actions",
    exact: true,
  });
  await compactButton.click();
  await expect(dialog).toBeVisible();
  await page.locator(".file-panel").click({ position: { x: 24, y: 24 } });
  await expect(dialog).toHaveCount(0);
});

test("Hugging Face Code tab copies a revision-pinned private dataset example on mobile", async ({
  context,
  page,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.setViewportSize({ width: 320, height: 780 });
  await page.goto("/team/project?scenario=huggingface");
  const trigger = page.getByRole("button", { name: "Code", exact: true });
  await trigger.click();
  const access = page.getByRole("dialog", { name: "Repository access" });
  await access.getByRole("tab", { name: "Hugging Face" }).click();
  await expect(access.getByLabel("Hub endpoint")).toHaveValue(
    "https://hub.crab.example",
  );
  await access.getByRole("button", { name: "Copy endpoint" }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("https://hub.crab.example");
  const example = access.getByLabel("Hugging Face download example");
  await expect(example).toContainText("HF_TOKEN to a Crab token");
  await expect(example).toContainText("--revision '" + oid + "'");
  await chooseSelectOption(access.getByLabel("Repository type"), "dataset");
  await chooseSelectOption(access.getByLabel("Download with"), "python");
  await expect(example).toContainText('repo_type="dataset"');
  await expect(example).toContainText('token=environ["HF_TOKEN"]');
  const tokens = access.getByRole("link", { name: "personal access token" });
  await expect(tokens).toHaveAttribute("href", "/-/settings/tokens");
  await access.getByRole("button", { name: "Copy download example" }).click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe(await example.textContent());
  await expect
    .poll(() =>
      access.evaluate((node) => {
        const { left, right, top, bottom } = node.getBoundingClientRect();
        return (
          left >= 0 && right <= innerWidth && top >= 0 && bottom <= innerHeight
        );
      }),
    )
    .toBe(true);
  await tokens.scrollIntoViewIfNeeded();
  await expect(tokens).toBeInViewport();
  await expectNoAccessibilityViolations(page);
});

test("public Hugging Face examples suppress implicit credentials and preserve Git access", async ({
  page,
}) => {
  await page.goto("/team/project?scenario=huggingface-public");
  await page.getByRole("button", { name: "Code", exact: true }).click();
  const access = page.getByRole("dialog", { name: "Repository access" });
  await expect(
    access.getByRole("link", { name: "Download ZIP" }),
  ).toBeVisible();
  await access.getByRole("tab", { name: "Hugging Face" }).click();
  await expect(
    access.getByLabel("Hugging Face download example"),
  ).toContainText("HF_HUB_DISABLE_IMPLICIT_TOKEN=1");
  await expect(
    access.getByRole("link", { name: "personal access token" }),
  ).toHaveCount(0);
  await access.getByRole("tab", { name: "Git", exact: true }).click();
  await expect(access.getByLabel("Repository URL")).toBeVisible();
});

test("issues follow the GitHub list hierarchy in both themes and on mobile", async ({
  page,
}) => {
  await page.goto("/team/project/issues");
  const navigation = page.getByRole("complementary", {
    name: "Issue navigation",
  });
  await expect(
    navigation.getByRole("link", { name: "Issues", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("heading", { name: "All issues" })).toBeVisible();
  await expect(page.getByPlaceholder("Search all issues")).toBeVisible();
  await expect(page.locator(".issue-list-panel")).toContainText(
    "Keep object storage reads bounded",
  );
  await expect(page.getByText("kind/bug", { exact: true })).toBeVisible();

  await page.getByRole("link", { name: /^Closed \d+$/, exact: true }).click();
  await expect(page).toHaveURL(/q=is%3Aclosed/);
  await expect(
    page.getByRole("link", { name: /^Closed \d+$/, exact: true }),
  ).toHaveAttribute("aria-current", "page");

  for (const [width, theme] of [
    [1440, "dark"],
    [390, "light"],
  ] as const) {
    await page.setViewportSize({ width, height: 900 });
    await selectTheme(page, theme);
    const geometry = await page.evaluate(() => ({
      viewport: innerWidth,
      page: document.documentElement.scrollWidth,
    }));
    expect(geometry.page).toBeLessThanOrEqual(geometry.viewport);
    await expect(navigation).toBeVisible();
    await expect(page.locator(".issue-list-panel")).toBeVisible();
  }
});

test("an empty repository allows the first branch before pull request protection applies", async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: null,
          unborn_head: "refs/heads/main",
          refs: [],
          generation: 1,
        },
      }),
  );
  await page.goto("/team/project/new/main?scenario=protected");
  await expect(page.getByLabel("File name")).toHaveValue("README.md");
  await page.getByRole("button", { name: "Commit changes…" }).click();
  await expect(page.getByText("First commit on main")).toBeVisible();
  await expect(page.getByLabel("New branch name")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Commit changes", exact: true }),
  ).toBeVisible();
  await page.goto("/team/project/upload/main?scenario=protected");
  await expect(page.getByText("First commit on main")).toBeVisible();
  await expect(page.getByLabel("New branch name")).toHaveCount(0);
  await page.goto("/team/project/new/other");
  await expect(page.getByLabel("File content")).toHaveCount(0);
});

test("tag-only repositories browse files without inventing a default branch", async ({
  page,
}) => {
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: null,
          unborn_head: "refs/heads/main",
          refs: [{ name: "refs/tags/v1", oid }],
          generation: 1,
        },
      }),
  );
  await page.goto("/team/project");
  await expect(
    page.getByRole("button", {
      name: "Switch branches or tags, current v1",
      exact: true,
    }),
  ).toBeVisible();
  await expect(
    page.getByText("This repository is empty", { exact: true }),
  ).toHaveCount(0);
  await expect(page.getByRole("table")).toBeVisible();
  await page
    .getByRole("table")
    .getByRole("link", { name: "README.md", exact: true })
    .click();
  await expect(page.locator(".file-panel")).toBeVisible();
});

test("revision picker filters branches and tags and restores keyboard focus", async ({
  page,
}) => {
  const branch = "release/a-very-long-branch-name-that-still-fits-on-a-phone";
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid },
          unborn_head: null,
          refs: [
            { name: "refs/heads/main", oid },
            { name: `refs/heads/${branch}`, oid: "b".repeat(40) },
            {
              name: "refs/tags/v1.0",
              oid: "c".repeat(40),
              peeled: "d".repeat(40),
            },
          ],
          generation: 1,
        },
      }),
  );
  await page.goto("/team/project");
  const anchor = page.getByRole("button", { name: /^Switch branches or tags/ });
  await anchor.click();
  const dialog = page.getByRole("dialog", {
    name: "Switch branches/tags",
    exact: true,
  });
  const search = dialog.getByRole("textbox", {
    name: "Filter branches",
    exact: true,
  });
  await expect(search).toBeFocused();
  await expect(
    dialog.getByRole("menuitemradio", { name: "main default", exact: true }),
  ).toHaveAttribute("aria-checked", "true");
  await search.fill("missing");
  await expect(dialog.getByRole("status")).toHaveText(
    "No branches match “missing”.",
  );
  await search.fill("RELEASE/");
  await search.press("ArrowDown");
  await expect(
    dialog.getByRole("menuitemradio", { name: branch, exact: true }),
  ).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect(anchor).toBeFocused();
  await expect(page).toHaveURL(/\/tree\/release%2F/);
  await page.setViewportSize({ width: 360, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(360);
  await anchor.click();
  await dialog.getByRole("tab", { name: "Branches", exact: true }).focus();
  await page.keyboard.press("ArrowRight");
  await expect(
    dialog.getByRole("tab", { name: "Tags", exact: true }),
  ).toBeFocused();
  await dialog
    .getByRole("textbox", { name: "Filter tags", exact: true })
    .fill("v1");
  await dialog
    .getByRole("menuitemradio", { name: "v1.0", exact: true })
    .click();
  await expect(anchor).toHaveText("v1.0");
  await anchor.click();
  const geometry = await dialog.evaluate((element) => ({
    left: element.getBoundingClientRect().left,
    right: element.getBoundingClientRect().right,
    width: innerWidth,
    page: document.documentElement.scrollWidth,
  }));
  expect(geometry.left).toBeGreaterThanOrEqual(0);
  expect(geometry.right).toBeLessThanOrEqual(geometry.width);
  expect(geometry.page).toBeLessThanOrEqual(geometry.width);
  await page.keyboard.press("Escape");
  await expect(anchor).toBeFocused();
  for (const scheme of ["light", "dark"] as const) {
    await selectTheme(page, scheme);
    await expect(page.locator("html")).toHaveCSS("color-scheme", scheme);
  }
});

test("branch and tag pages follow the GitHub refs hierarchy", async ({
  page,
}) => {
  let alphaDeleted = false;
  let deleteAttempts = 0;
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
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
                  required_checks: [],
                },
                {
                  branch: "feature/docs",
                  required_approvals: 1,
                  required_checks: [],
                },
                {
                  branch: "alpha",
                  required_approvals: 1,
                  required_checks: [],
                  allow_deletions: true,
                },
              ],
            },
          ],
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid },
          unborn_head: null,
          refs: [
            { name: "refs/heads/main", oid },
            { name: "refs/heads/feature/docs", oid: "c".repeat(40) },
            ...(!alphaDeleted
              ? [{ name: "refs/heads/alpha", oid: "b".repeat(40) }]
              : []),
            {
              name: "refs/tags/v1.0",
              oid: "d".repeat(40),
              peeled: "e".repeat(40),
            },
          ],
          generation: 1,
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/branches/deletion",
    (route) => route.fulfill({ json: { retarget: null } }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/branches",
    (route) => {
      expect(route.request().method()).toBe("DELETE");
      expect(route.request().postDataJSON()).toEqual({
        name: "alpha",
        expected_oid: "b".repeat(40),
      });
      deleteAttempts += 1;
      if (deleteAttempts === 1)
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "branch_changed",
              message:
                "The branch changed or was already deleted; reload before retrying",
            },
          },
        });
      alphaDeleted = true;
      return route.fulfill({
        json: {
          branch: "refs/heads/alpha",
          deleted_oid: "b".repeat(40),
        },
      });
    },
  );
  await page.goto("/team/project?scenario=protected");
  await page.getByRole("link", { name: "3 branches", exact: true }).click();
  await expect(page).toHaveURL(/\/branches$/);
  await expect(
    page.getByRole("link", { name: "Code", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByRole("heading", { name: "Branches", level: 2 }),
  ).toBeVisible();
  const defaultGroup = page.getByRole("region", { name: "Default" });
  await expect(defaultGroup).toContainText("main");
  await expect(defaultGroup).toContainText("default");
  await expect(defaultGroup).toContainText("protected");
  const branches = page.getByRole("region", { name: "Branches" });
  await expect(branches.locator(".ref-name-cell > a")).toHaveText([
    "alpha",
    "feature/docs",
  ]);
  await branches.getByRole("button", { name: "Copy alpha" }).click();
  await expect(
    branches.getByRole("button", { name: "Copied alpha" }),
  ).toBeVisible();
  await expect(
    branches.getByRole("link", { name: "Compare", exact: true }).first(),
  ).toHaveAttribute("href", "/team/project/compare/main...alpha");
  await expect(
    defaultGroup.getByRole("button", { name: /^Delete / }),
  ).toHaveCount(0);
  await expect(
    branches.getByRole("button", { name: "Delete feature/docs" }),
  ).toHaveCount(0);
  await branches.getByRole("button", { name: "Delete alpha" }).click();
  await expect(branches.getByText("Delete alpha?")).toBeVisible();
  await branches.getByRole("button", { name: "Cancel" }).click();
  await expect(branches.getByText("Delete alpha?")).toHaveCount(0);
  await branches.getByRole("button", { name: "Delete alpha" }).click();
  await branches.getByRole("button", { name: "Delete branch" }).click();
  await expect(branches.getByRole("alert")).toHaveText(
    "The branch changed or was already deleted; reload before retrying",
  );
  await branches.getByRole("button", { name: "Delete branch" }).click();
  await expect(branches.getByRole("link", { name: "alpha" })).toHaveCount(0);
  expect(deleteAttempts).toBe(2);

  await page.getByRole("textbox", { name: "Search branches" }).fill("DOCS");
  await expect(page.locator(".ref-name-cell > a")).toHaveText(["feature/docs"]);
  await page
    .getByRole("navigation", { name: "Repository refs" })
    .getByRole("link", { name: "Tags", exact: true })
    .click();
  await expect(page).toHaveURL(/\/tags$/);
  await expect(page.getByRole("region", { name: "Tags" })).toContainText(
    "v1.0",
  );
  await expect(page.locator(".ref-commit")).toHaveText("eeeeeee");

  await selectTheme(page, "dark");
  await page.setViewportSize({ width: 390, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
});

test("repository settings sections have space between them on desktop and mobile", async ({
  page,
}) => {
  await page.goto("/team/project/settings");
  const panels = page.locator(".settings-content > .settings-section");
  await expect(
    page.getByRole("region", { name: "Pull request merge methods" }),
  ).toBeVisible();
  for (const width of [1205, 390]) {
    await page.setViewportSize({ width, height: 850 });
    const gaps = await panels.evaluateAll((panels) =>
      panels
        .slice(1)
        .map(
          (panel, index) =>
            panel.getBoundingClientRect().top -
            panels[index].getBoundingClientRect().bottom,
        ),
    );
    expect(gaps.length).toBeGreaterThanOrEqual(4);
    for (const gap of gaps) expect(gap).toBeGreaterThanOrEqual(16);
  }
});

test("repository settings changes the default branch with explicit confirmation", async ({
  page,
}) => {
  let defaultName = "refs/heads/main";
  const featureOid = "c".repeat(40);
  let update: unknown;
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    (route) =>
      route.fulfill({
        json: {
          head: {
            name: defaultName,
            oid: defaultName.endsWith("main") ? oid : featureOid,
          },
          unborn_head: null,
          refs: [
            { name: "refs/heads/main", oid },
            { name: "refs/heads/feature/docs", oid: featureOid },
          ],
          generation: defaultName.endsWith("main") ? 1 : 2,
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/settings/default-branch",
    (route) => {
      expect(route.request().method()).toBe("PATCH");
      update = route.request().postDataJSON();
      defaultName = "refs/heads/feature/docs";
      return route.fulfill({
        json: { branch: defaultName, commit: featureOid },
      });
    },
  );

  await page.goto("/team/project/settings");
  await expect(
    page.getByRole("link", { name: "Settings", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByRole("heading", { name: "Default branch" }),
  ).toBeVisible();
  await expect(page.locator(".default-branch-current")).toContainText("main");
  await page.getByRole("button", { name: "Change" }).click();
  await chooseSelectOption(
    page.getByRole("combobox", { name: "Choose a branch" }),
    "refs/heads/feature/docs",
  );
  await page.getByRole("button", { name: "Update", exact: true }).click();
  await expect(
    page.getByText("Change the default branch to feature/docs?"),
  ).toBeVisible();
  await page
    .getByRole("button", {
      name: "I understand, update the default branch",
    })
    .click();
  expect(update).toEqual({
    name: "feature/docs",
    expected_head: "refs/heads/main",
    expected_oid: featureOid,
  });
  await expect(page.locator(".default-branch-current")).toContainText(
    "feature/docs",
  );
  await selectTheme(page, "dark");
  await page.setViewportSize({ width: 390, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
});

test("repository settings archive and unarchive the repository with exact confirmation", async ({
  page,
}) => {
  const updates: unknown[] = [];
  page.on("request", (request) => {
    if (
      request.method() === "PUT" &&
      new URL(request.url()).pathname.endsWith("/settings/archive")
    )
      updates.push(request.postDataJSON());
  });

  await page.goto("/team/project/settings");
  await expect(
    page.getByRole("heading", { name: "Danger Zone" }),
  ).toBeVisible();
  await page
    .getByRole("button", { name: "Archive this repository", exact: true })
    .click();
  const archive = page.getByRole("region", { name: "archive repository" });
  const confirmArchive = archive.getByRole("button", {
    name: "I understand the consequences, archive this repository",
  });
  await expect(confirmArchive).toBeDisabled();
  await archive.getByLabel("Repository name").fill("team/project");
  await confirmArchive.click();

  await expect(
    page.getByText("This repository was archived and is read-only."),
  ).toBeVisible();
  await expect(
    page.getByText("Archived", { exact: true }).first(),
  ).toBeVisible();
  await expect(
    page.getByRole("button", {
      name: "Unarchive this repository",
      exact: true,
    }),
  ).toBeVisible();
  await expect(page.getByRole("button", { name: "Change" })).toHaveCount(0);
  await page.getByRole("link", { name: "Branches", exact: true }).click();
  await expect(
    page.getByRole("button", { name: "Add branch protection rule" }),
  ).toHaveCount(0);

  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues", exact: true })
    .click();
  await expect(page.getByRole("button", { name: "New issue" })).toHaveCount(0);
  await page.goto("/team/project/issues/new");
  await expect(
    page.getByRole("heading", { name: "This repository is read-only" }),
  ).toBeVisible();

  await page.goto("/team/project/settings");
  await page
    .getByRole("button", { name: "Unarchive this repository", exact: true })
    .click();
  const unarchive = page.getByRole("region", { name: "unarchive repository" });
  await unarchive.getByLabel("Repository name").fill("team/project");
  await unarchive
    .getByRole("button", {
      name: "I understand the consequences, unarchive this repository",
    })
    .click();
  await expect(
    page.getByText("This repository was archived and is read-only."),
  ).toHaveCount(0);
  await page
    .getByRole("navigation", { name: "Repository", exact: true })
    .getByRole("link", { name: "Issues", exact: true })
    .click();
  await expect(page.getByRole("button", { name: "New issue" })).toBeVisible();
  expect(updates).toEqual([
    {
      expected_version: 0,
      archived: true,
      repository: "team/project",
    },
    {
      expected_version: 1,
      archived: false,
      repository: "team/project",
    },
  ]);

  await selectTheme(page, "dark");
  await page.setViewportSize({ width: 390, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
});

test("repository settings create, edit, and delete branch protection rules", async ({
  page,
}) => {
  const updates: unknown[] = [];
  page.on("request", (request) => {
    if (
      request.method() === "PUT" &&
      new URL(request.url()).pathname.endsWith("/settings/branch-protections")
    )
      updates.push(request.postDataJSON());
  });

  await page.goto("/team/project/settings/branches");
  await expect(
    page.getByRole("link", { name: "Branches", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(
    page.getByRole("heading", { name: "Branch protection rules" }),
  ).toBeVisible();
  await expect(page.getByText("No branch protection rules")).toBeVisible();

  await page
    .getByRole("button", { name: "Add branch protection rule" })
    .click();
  await page.getByLabel("Branch name").fill("main");
  await chooseSelectOption(page.getByLabel("Required approving reviews"), "2");
  const queue = page.getByRole("checkbox", { name: "Require merge queue" });
  const allowDeletions = page.getByRole("checkbox", {
    name: "Allow deletions",
  });
  await expect(queue).toBeDisabled();
  await page.getByLabel("Required status checks").fill("ci/test\nsecurity");
  await queue.click();
  await allowDeletions.click();
  await expect(queue).toBeChecked();
  await page.getByRole("button", { name: "Save changes" }).click();
  const rule = page.locator(".protection-list > li");
  await expect(rule).toContainText("main");
  await expect(rule).toContainText("2 approving reviews required");
  await expect(rule).toContainText("Merge queue required");
  await expect(rule).toContainText("Deletions allowed");
  await expect(rule.locator(".protection-checks")).toContainText("ci/test");
  await expect(rule.locator(".protection-checks")).toContainText("security");
  expect(updates[0]).toEqual({
    expected_version: 0,
    rules: [
      {
        branch: "main",
        required_approvals: 2,
        require_merge_queue: true,
        allow_deletions: true,
        required_checks: ["ci/test", "security"],
      },
    ],
  });

  await page.getByRole("button", { name: "Edit main" }).click();
  await expect(queue).toBeChecked();
  await expect(allowDeletions).toBeChecked();
  await allowDeletions.click();
  await chooseSelectOption(page.getByLabel("Required approving reviews"), "1");
  await page.getByLabel("Required status checks").fill("build");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(rule).toContainText("1 approving review required");
  await expect(rule.locator(".protection-checks")).toHaveText("build");
  expect(updates[1]).toEqual({
    expected_version: 1,
    rules: [
      {
        branch: "main",
        required_approvals: 1,
        require_merge_queue: true,
        required_checks: ["build"],
      },
    ],
  });

  await page.getByRole("button", { name: "Delete main" }).click();
  const confirmation = page.getByRole("region", {
    name: "Delete main protection",
  });
  await expect(confirmation).toContainText("Remove protection from main?");
  await confirmation.getByRole("button", { name: "Remove rule" }).click();
  await expect(page.getByText("No branch protection rules")).toBeVisible();
  expect(updates[2]).toEqual({ expected_version: 2, rules: [] });

  await selectTheme(page, "dark");
  await page.setViewportSize({ width: 390, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
});

test("branch protection retains an edited proposal and never rebases an uncertain replacement", async ({
  page,
}) => {
  let writes = 0;
  await page.route(
    (url) => url.pathname.endsWith("/settings/branch-protections"),
    async (route) => {
      writes += 1;
      expect(route.request().postDataJSON()).toEqual({
        expected_version: 0,
        rules: [
          { branch: "main", required_approvals: 0, required_checks: ["build"] },
        ],
      });
      await route.abort("failed");
    },
  );

  await page.goto("/team/project/settings/branches");
  await page
    .getByRole("button", { name: "Add branch protection rule" })
    .click();
  await page.getByLabel("Branch name").fill("main");
  await page.getByLabel("Required status checks").fill("build");
  await page.reload();
  await expect(page.getByLabel("Branch name")).toHaveValue("main");
  await expect(page.getByLabel("Required status checks")).toHaveValue("build");
  expect(writes).toBe(0);

  await page.getByRole("button", { name: "Save changes", exact: true }).click();
  await expect(
    page.getByText("Branch protection outcome unknown"),
  ).toBeVisible();
  await page.reload();
  await expect(
    page.getByText("Branch protection outcome unknown"),
  ).toBeVisible();
  await expect(page.getByLabel("Branch name")).toHaveValue("main");
  await expect(
    page.getByRole("button", { name: "Save changes", exact: true }),
  ).toBeDisabled();
  expect(writes).toBe(1);

  const exported = await page
    .getByRole("link", { name: "Export proposal" })
    .getAttribute("href");
  expect(
    JSON.parse(decodeURIComponent(exported!.split(",", 2)[1])).submitted,
  ).toEqual({
    expected_version: 0,
    rules: [
      { branch: "main", required_approvals: 0, required_checks: ["build"] },
    ],
  });
  await page.getByRole("button", { name: "Discard proposal" }).click();
  await expect(page.getByLabel("Branch name")).toHaveCount(0);
  await expect(
    page.getByRole("button", { name: "Add branch protection rule" }),
  ).toBeEnabled();
  expect(writes).toBe(1);
});

test("branch protection refuses a saved edit after ownership changes at the same version", async ({
  page,
}) => {
  let organization = "00000000-0000-4000-8000-000000000001";
  let writes = 0;
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) =>
      route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              organization_id: organization,
              can_admin: true,
              access: "write",
              protection_version: 0,
              protected_branches: [
                { branch: "main", required_approvals: 0, required_checks: [] },
              ],
            },
          ],
        },
      }),
  );
  page.on("request", (request) => {
    if (
      new URL(request.url()).pathname.endsWith("/settings/branch-protections")
    )
      writes += 1;
  });

  await page.goto("/team/project/settings/branches");
  await page.getByRole("button", { name: "Edit main" }).click();
  await page.getByLabel("Required status checks").fill("original/team-check");
  organization = "00000000-0000-4000-8000-000000000002";
  await page.reload();
  await expect(
    page.getByText("Branch protection target changed"),
  ).toBeVisible();
  await expect(page.getByLabel("Required status checks")).toHaveValue(
    "original/team-check",
  );
  await expect(
    page.getByRole("button", { name: "Save changes", exact: true }),
  ).toBeDisabled();
  expect(writes).toBe(0);
});

test("repository settings manage members with a revisioned CSRF-protected replacement", async ({
  page,
}) => {
  let revision = 42;
  let conflictNext = false;
  let loseReply = false;
  let members = [
    { subject: "alice-id", name: "Alice", access: "admin" },
    { subject: "bob-id", name: "Bob", access: "read" },
  ];
  const updates: unknown[] = [];

  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        user: {
          issuer: "https://issuer.example",
          subject: "alice-id",
          name: "Alice",
        },
        csrf: "membership-csrf",
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/members",
    (route) => {
      if (route.request().method() === "GET")
        return route.fulfill({
          json: {
            revision,
            members,
            groups: [],
            can_admin: members.some(
              (m) => m.subject === "alice-id" && m.access === "admin",
            ),
            groups_supported: true,
          },
        });

      expect(route.request().method()).toBe("PUT");
      expect(route.request().headers()["x-csrf-token"]).toBe("membership-csrf");
      const update = route.request().postDataJSON() as {
        expected_revision: number;
        members: typeof members;
      };
      updates.push(update);
      if (conflictNext) {
        conflictNext = false;
        revision += 1;
        members = [
          { subject: "alice-id", name: "Alice", access: "admin" },
          { subject: "charlie-id", name: "Remote change", access: "write" },
        ];
        return route.fulfill({
          status: 409,
          json: {
            error: {
              code: "membership_changed",
              message: "Membership changed. Reload members and try again.",
            },
          },
        });
      }
      if (!update.members.some((member) => member.access === "admin"))
        return route.fulfill({
          status: 422,
          json: {
            error: {
              code: "administrator_required",
              message: "At least one administrator is required.",
            },
          },
        });
      expect(update.expected_revision).toBe(revision);
      revision += 1;
      members = update.members;
      if (loseReply) return route.abort("failed");
      return route.fulfill({
        json: {
          revision,
          members,
          groups: [],
          can_admin: members.some(
            (m) => m.subject === "alice-id" && m.access === "admin",
          ),
          groups_supported: true,
        },
      });
    },
  );

  await page.goto("/team/project/settings/access");
  await expect(
    page.getByRole("link", { name: "Members", exact: true }),
  ).toHaveAttribute("aria-current", "page");
  await expect(page.getByRole("heading", { name: "Members" })).toBeVisible();
  await expect(page.getByText("alice-id", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Add member", exact: true }).click();
  let form = page.locator(".member-form");
  await expect(form.locator("select")).toHaveCount(0);
  await form.getByLabel("Subject").fill("charlie-id");
  await form.getByLabel("Display name").fill("Charlie");
  await form.getByRole("button", { name: "Access" }).click();
  await page.getByRole("menuitemradio", { name: /^Read/ }).click();
  await form.getByRole("button", { name: "Add member", exact: true }).click();

  await page.getByRole("button", { name: "Edit Charlie" }).click();
  form = page.locator(".member-form");
  await form.getByLabel("Display name").fill("Charles");
  await form.getByRole("button", { name: "Access" }).click();
  await page.getByRole("menuitemradio", { name: /^Triage/ }).click();
  await form.getByRole("button", { name: "Save member" }).click();

  await page.getByRole("button", { name: "Remove Bob" }).click();
  const removal = page.getByRole("region", { name: "Remove member" });
  await expect(removal).toContainText("Remove this member?");
  await removal.getByRole("button", { name: "Remove member" }).click();
  await page.getByRole("button", { name: "Save access" }).click();
  expect(updates[0]).toEqual({
    expected_revision: 42,
    groups: [],
    members: [
      { subject: "alice-id", name: "Alice", access: "admin" },
      { subject: "charlie-id", name: "Charles", access: "triage" },
    ],
  });
  await expect(page.getByRole("status")).toContainText("Access updated.");
  await page.reload();
  await expect(
    page.locator('.member-role[data-access="triage"]'),
  ).toContainText("Triage");
  await page.getByRole("button", { name: "Edit Charles" }).click();
  form = page.locator(".member-form");
  await form.getByRole("button", { name: "Access" }).click();
  await page.getByRole("menuitemradio", { name: /^Write/ }).click();
  await form.getByRole("button", { name: "Save member" }).click();
  await page.getByRole("button", { name: "Save access" }).click();
  await expect(page.locator('.member-role[data-access="write"]')).toContainText(
    "Write",
  );

  await page.getByRole("button", { name: "Edit Charles" }).click();
  form = page.locator(".member-form");
  await form.getByLabel("Display name").fill("Charles draft");
  await form.getByRole("button", { name: "Save member" }).click();
  await page.reload();
  await expect(page.getByText("Charles draft", { exact: true })).toBeVisible();
  conflictNext = true;
  await page.getByRole("button", { name: "Save access" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "Another administrator changed membership.",
  );
  await expect(page.getByText("Charles draft", { exact: true })).toBeVisible();

  await page.getByRole("button", { name: "Reload members" }).click();
  await expect(
    page.getByText("Original revision 44 · current revision 45."),
  ).toBeVisible();
  await expect(page.getByText("Charles draft", { exact: true })).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Save access" }),
  ).toBeDisabled();
  await page
    .getByRole("button", { name: "Discard membership proposal" })
    .click();
  await expect(page.getByText("Remote change", { exact: true })).toBeVisible();
  await expect(page.getByText("Charles draft", { exact: true })).toHaveCount(0);

  await page.getByRole("button", { name: "Remove Alice" }).click();
  await page
    .getByRole("region", { name: "Remove member" })
    .getByRole("button", { name: "Remove member" })
    .click();
  await page.getByRole("button", { name: "Save access" }).click();
  await expect(page.getByRole("alert")).toContainText(
    "At least one administrator is required.",
  );
  await page
    .getByRole("button", { name: "Discard membership proposal" })
    .click();
  await page.getByRole("button", { name: "Edit Remote change" }).click();
  form = page.locator(".member-form");
  await form.getByLabel("Display name").fill("Committed without reply");
  await form.getByRole("button", { name: "Save member" }).click();
  loseReply = true;
  await page.getByRole("button", { name: "Save access" }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  await page.reload();
  await expect(
    page.getByText("Original revision 45 · current revision 46."),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Save access" }),
  ).toBeDisabled();
  const href = await page
    .getByRole("link", { name: "Export proposal" })
    .getAttribute("href");
  const proposal = JSON.parse(decodeURIComponent(href!.split(",")[1]));
  expect(proposal.update).toEqual(updates[4]);
  expect(proposal.submitted).toBe(true);
  expect(updates).toHaveLength(5);

  await selectTheme(page, "dark");
  await page.setViewportSize({ width: 390, height: 800 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
});

test("revision picker creates a branch from the exact viewed commit", async ({
  page,
}) => {
  await page.goto("/team/project");
  const anchor = page.getByRole("button", { name: /^Switch branches or tags/ });
  await anchor.click();
  const dialog = page.getByRole("dialog", {
    name: "Switch branches/tags",
    exact: true,
  });
  const search = dialog.getByRole("textbox", {
    name: "Filter branches",
    exact: true,
  });
  await search.fill("existing");
  await dialog
    .getByRole("button", {
      name: "Create branch: existing from 'main'",
      exact: true,
    })
    .click();
  await expect(dialog.getByRole("alert")).toHaveText(
    "A branch with this name already exists",
  );
  await expect(search).toHaveValue("existing");

  await search.fill("feature/browser");
  const request = page.waitForRequest(
    (candidate) =>
      candidate.url().endsWith("/api/repos/team/project/branches?") &&
      candidate.method() === "POST",
  );
  await dialog
    .getByRole("button", {
      name: "Create branch: feature/browser from 'main'",
      exact: true,
    })
    .click();
  expect((await request).postDataJSON()).toEqual({
    name: "feature/browser",
    source_oid: oid,
  });
  await expect(page).toHaveURL(/\/tree\/feature%2Fbrowser$/);
  await expect(anchor).toHaveText("feature/browser");
  await anchor.click();
  await expect(
    dialog.getByRole("menuitemradio", {
      name: "feature/browser",
      exact: true,
    }),
  ).toHaveAttribute("aria-checked", "true");
});

test("repository header places View forks to the right of Search code and stays responsive", async ({
  page,
}) => {
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "local",
          user: {
            issuer: "https://auth.example",
            subject: "user-1",
            name: "Alice",
          },
          csrf: "test-csrf",
        },
      });
    }
    if (url.pathname === "/api/notifications/unread") {
      return route.fulfill({ json: { count: 0 } });
    }
    if (url.pathname === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              visibility: "public",
              organization_id: "00000000-0000-4000-8000-000000000100",
              access: "write",
              can_admin: true,
              can_maintain: true,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    }
    if (
      url.pathname === "/api/organizations/00000000-0000-4000-8000-000000000100"
    ) {
      return route.fulfill({
        json: {
          organization: {
            id: "00000000-0000-4000-8000-000000000100",
            name: "team",
            display_name: "Team",
          },
          role: "owner",
        },
      });
    }
    return route.fallback();
  });

  for (const { gutter, ...viewport } of [
    { width: 1280, height: 720, gutter: "24px" },
    { width: 1024, height: 768, gutter: "24px" },
    { width: 768, height: 900, gutter: "16px" },
    { width: 390, height: 844, gutter: "4px" },
    { width: 320, height: 800, gutter: "4px" },
  ]) {
    await page.setViewportSize(viewport);
    if (viewport.width === 1280) {
      await page.goto("/team/project");
    }

    const header = page.locator(".repo-header");
    const overviewHeader = page.locator(".repo-overview-header");
    const actions = overviewHeader.locator(".repo-header-actions");
    await expect(header).toHaveCSS("padding-inline-start", gutter);
    await expect(page.locator(".repo-overview")).toHaveCSS(
      "padding-inline-start",
      gutter,
    );
    const nav = header.getByRole("navigation", { name: "Repository" });
    const watch = actions.getByRole("button", { name: "Watch", exact: true });
    const searchCode = actions.getByRole("link", {
      name: "Search code",
      exact: true,
    });
    const viewForks = actions.getByRole("link", {
      name: "View forks",
      exact: true,
    });

    await expect(nav).toBeVisible();
    await expect(header.locator(".repo-header-actions")).toHaveCount(0);
    await expect(
      overviewHeader.getByRole("heading", { name: "project", exact: true }),
    ).toBeVisible();
    await expect(watch).toBeVisible();
    await expect(searchCode).toBeVisible();
    await expect(viewForks).toBeVisible();

    const searchBox = await searchCode.boundingBox();
    const forksBox = await viewForks.boundingBox();
    expect(searchBox).not.toBeNull();
    expect(forksBox).not.toBeNull();
    expect(forksBox!.x).toBeGreaterThanOrEqual(
      searchBox!.x + searchBox!.width - 1,
    );
    const searchCenterY = searchBox!.y + searchBox!.height / 2;
    const forksCenterY = forksBox!.y + forksBox!.height / 2;
    expect(Math.abs(forksCenterY - searchCenterY)).toBeLessThanOrEqual(2);

    const scrollWidth = await page.evaluate(
      () => document.documentElement.scrollWidth,
    );
    expect(scrollWidth).toBeLessThanOrEqual(viewport.width);
    await expectNoAccessibilityViolations(page);
  }

  for (const path of [
    "/team/project/issues",
    "/team/project/pulls",
    "/team/project/projects",
    "/team/project/settings/activity",
    "/team/project/settings",
  ]) {
    await page.goto(path);
    await expect(page.locator(".repo-header")).toBeVisible();
    await expect(page.locator(".repo-header-actions")).toHaveCount(0);
  }
});

test("Danger Zone renders compact grouped rows with clear section spacing in light and dark themes", async ({
  page,
}) => {
  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/session") {
      return route.fulfill({
        json: {
          authenticated: true,
          mode: "local",
          user: {
            issuer: "https://auth.example",
            subject: "user-1",
            name: "Alice",
          },
          csrf: "test-csrf",
        },
      });
    }
    if (url.pathname === "/api/notifications/unread") {
      return route.fulfill({ json: { count: 0 } });
    }
    if (url.pathname === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description: "A repository for our team.",
              visibility: "private",
              organization_id: "00000000-0000-4000-8000-000000000100",
              access: "write",
              can_admin: true,
              can_configure_visibility: true,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    }
    return route.fallback();
  });

  await page.setViewportSize({ width: 1280, height: 720 });
  await page.goto("/team/project/settings");

  const dangerZone = page.locator(".danger-zone");
  const dangerList = dangerZone.locator(".danger-zone-list");
  const rows = dangerList.locator(".danger-zone-row");
  await expect(rows).toHaveCount(3);

  const prevSection = page
    .locator(".settings-content > .settings-section")
    .last();
  const prevBox = await prevSection.boundingBox();
  const dangerBox = await dangerZone.boundingBox();
  expect(prevBox).not.toBeNull();
  expect(dangerBox).not.toBeNull();
  expect(dangerBox!.y - (prevBox!.y + prevBox!.height)).toBeGreaterThanOrEqual(
    32,
  );

  const rowBoxes = await Promise.all(
    [0, 1, 2].map((i) => rows.nth(i).boundingBox()),
  );
  for (const box of rowBoxes) {
    expect(box).not.toBeNull();
    expect(box!.height).toBeLessThanOrEqual(76);
  }
  expect(
    Math.abs(rowBoxes[1]!.y - (rowBoxes[0]!.y + rowBoxes[0]!.height)),
  ).toBeLessThanOrEqual(2);
  expect(
    Math.abs(rowBoxes[2]!.y - (rowBoxes[1]!.y + rowBoxes[1]!.height)),
  ).toBeLessThanOrEqual(2);

  await expectNoAccessibilityViolations(page);
  await selectTheme(page, "dark");
  await expectNoAccessibilityViolations(page);

  await page
    .getByRole("button", { name: "Archive this repository", exact: true })
    .click();
  await expect(page.locator(".archive-confirm")).toBeVisible();
  await expectNoAccessibilityViolations(page);

  await page.setViewportSize({ width: 390, height: 844 });
  expect(
    await page.evaluate(() => document.documentElement.scrollWidth),
  ).toBeLessThanOrEqual(390);
  await expectNoAccessibilityViolations(page);
});

test("directory file table uses file-type-specific icons in light and dark themes", async ({
  page,
}) => {
  await page.route("**/api/repos/team/project/tree?*", async (route) => {
    const url = new URL(route.request().url());
    if (url.searchParams.get("path_hex")) return route.fallback();
    return route.fulfill({
      json: {
        items: [
          {
            path: "crates",
            path_hex: pathHex("crates"),
            kind: "Tree",
            oid,
            mode: "040000",
          },
          {
            path: "allocations.md",
            path_hex: pathHex("allocations.md"),
            kind: "Blob",
            oid,
            mode: "100644",
          },
          {
            path: "bindings.rs",
            path_hex: pathHex("bindings.rs"),
            kind: "Blob",
            oid,
            mode: "100644",
          },
          {
            path: "app.ts",
            path_hex: pathHex("app.ts"),
            kind: "Blob",
            oid,
            mode: "100644",
          },
          {
            path: "Cargo.toml",
            path_hex: pathHex("Cargo.toml"),
            kind: "Blob",
            oid,
            mode: "100644",
          },
        ],
        next: null,
        commit: oid,
        directory_oid: oid,
        generation: 1,
      },
    });
  });

  await page.goto("/team/project");
  const fileTable = page.locator(".file-table");
  await expect(fileTable).toBeVisible();

  const spriteInfo = await page.evaluate(() => {
    const sprites = document.querySelectorAll("#crab-file-type-icon-sprite");
    const sprite = sprites[0];
    const markdownSymbol = sprite?.querySelector("#file-tree-builtin-markdown");
    const rustSymbol = sprite?.querySelector("#file-tree-builtin-rust");
    return {
      count: sprites.length,
      markdownNs: markdownSymbol?.namespaceURI,
      rustNs: rustSymbol?.namespaceURI,
    };
  });
  expect(spriteInfo).toEqual({
    count: 1,
    markdownNs: "http://www.w3.org/2000/svg",
    rustNs: "http://www.w3.org/2000/svg",
  });

  for (const [token, symbolName] of [
    ["markdown", "file-tree-builtin-markdown"],
    ["rust", "file-tree-builtin-rust"],
    ["typescript", "file-tree-builtin-typescript"],
    ["default", "file-tree-builtin-default"],
  ] as const) {
    const icon = fileTable.locator(`svg.file-icon[data-icon-token="${token}"]`);
    await expect(icon).toBeVisible();
    await expect(icon.locator("use")).toHaveAttribute("href", `#${symbolName}`);
    const box = await icon.boundingBox();
    expect(box).not.toBeNull();
    expect(Math.round(box!.width)).toBe(16);
    expect(Math.round(box!.height)).toBe(16);
  }

  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("edits repository about details and settings attributes in light and dark themes", async ({
  page,
}) => {
  const repoId = "00000000-0000-4000-8000-000000000099";
  let description = "A repository for our team.";
  let descriptionVersion = 1;
  let homepage = "";
  let license = "";
  let isTemplate = false;
  let attributesVersion = 0;

  await page.route("**/api/**", async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === "/api/repos") {
      return route.fulfill({
        json: {
          repositories: [
            {
              id: repoId,
              owner: "team",
              name: "project",
              description,
              ...(homepage ? { homepage } : {}),
              ...(license ? { license } : {}),
              ...(isTemplate ? { is_template: true } : {}),
              access: "write",
              can_admin: true,
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
          next: null,
        },
      });
    }
    if (url.pathname === `/api/repositories/${repoId}/description`) {
      if (route.request().method() === "GET") {
        return route.fulfill({
          json: { description, version: descriptionVersion },
        });
      }
      if (route.request().method() === "PUT") {
        const body = route.request().postDataJSON() as {
          description: string;
          version: number;
        };
        expect(body.version).toBe(descriptionVersion);
        description = body.description;
        descriptionVersion += 1;
        return route.fulfill({
          json: { description, version: descriptionVersion },
        });
      }
    }
    if (url.pathname === `/api/repositories/${repoId}/attributes`) {
      const attributesPayload = () => ({
        ...(homepage ? { homepage } : {}),
        ...(license ? { license } : {}),
        ...(isTemplate ? { is_template: true } : {}),
        version: attributesVersion,
      });
      if (route.request().method() === "GET") {
        return route.fulfill({ json: attributesPayload() });
      }
      if (route.request().method() === "PUT") {
        const body = route.request().postDataJSON() as {
          homepage: string;
          license: string;
          is_template: boolean;
          version: number;
        };
        expect(body.version).toBe(attributesVersion);
        homepage = body.homepage;
        license = body.license;
        isTemplate = body.is_template;
        attributesVersion += 1;
        return route.fulfill({ json: attributesPayload() });
      }
    }
    return route.fallback();
  });

  await page.goto("/team/project");
  const about = page.locator(".repository-about");
  await expect(about).toBeVisible();

  await about.getByRole("button", { name: "Edit repository details" }).click();
  const dialog = page.getByRole("dialog", { name: "Edit repository details" });
  await expect(dialog).toBeVisible();
  await dialog.getByLabel("Description").fill("Fast serverless Git objects");
  await dialog.getByLabel("Website").fill("https://crab.build/docs");
  await dialog.getByLabel("License", { exact: true }).fill("MIT");
  await dialog.getByLabel("Template repository").check();
  await dialog.getByRole("button", { name: "Save changes" }).click();
  await expect(dialog).toBeHidden();

  await expect(about).toContainText("Fast serverless Git objects");
  await expect(
    about.getByRole("link", { name: "crab.build/docs" }),
  ).toHaveAttribute("href", "https://crab.build/docs");
  await expect(about).toContainText("MIT license");
  await expect(
    page.locator(".global-repository").getByText("Template", { exact: true }),
  ).toBeVisible();

  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);

  await selectTheme(page, "light");
  await page.goto("/team/project/settings");
  const detailsSection = page.getByRole("region", {
    name: "Repository details",
  });
  await expect(detailsSection).toContainText(
    "crab.build/docs · MIT license · Template repository",
  );

  await detailsSection.getByRole("button", { name: "Edit details" }).click();
  const settingsDialog = page.getByRole("dialog", {
    name: "Edit repository details",
  });
  await expect(settingsDialog).toBeVisible();
  await chooseSelectOption(
    settingsDialog.getByRole("combobox", { name: "License preset" }),
    "Apache-2.0",
  );
  await expect(
    settingsDialog.getByLabel("License", { exact: true }),
  ).toHaveValue("Apache-2.0");
  await settingsDialog.getByLabel("Template repository").uncheck();
  await settingsDialog.getByRole("button", { name: "Save changes" }).click();
  await expect(settingsDialog).toBeHidden();

  await expect(detailsSection).toContainText(
    "crab.build/docs · Apache-2.0 license",
  );
  await expect(
    page.locator(".global-repository").getByText("Template", { exact: true }),
  ).toBeHidden();
  await expectNoAccessibilityViolations(page);
  await selectDarkTheme(page);
  await expectNoAccessibilityViolations(page);
});

test("directory downloads show logical sizes and storage badges at the displayed commit", async ({
  page,
}, testInfo) => {
  const commit = "e".repeat(40);
  const files = [
    {
      path: "model-8b-q4_k_m.gguf",
      kind: "Blob",
      size: 9 * 1024 ** 3,
      classification: "CrabPointer",
    },
    {
      path: "weights.safetensors",
      kind: "Blob",
      size: 12 * 1024 ** 3,
      classification: "LfsPointer",
    },
    { path: "empty.txt", kind: "Blob", size: 0, classification: "OrdinaryGit" },
    { path: "assets", kind: "Tree" },
  ];
  await page.route("**/api/repos/team/project/tree*", async (route) => {
    const attribution = new URL(route.request().url()).pathname.endsWith(
      "tree-attribution",
    );
    await route.fulfill({
      json: {
        ...(attribution ? { state: "ready" } : {}),
        commit,
        generation: 1,
        directory_oid: oid,
        next: null,
        items: files.map((file) => ({
          ...file,
          path_hex: pathHex(file.path),
          oid,
          mode: file.kind === "Tree" ? "040000" : "100644",
          last_commit: {
            oid: commit,
            author: "Alice",
            author_seconds: 1_700_000_000,
            message: `Publish ${file.path}`,
          },
        })),
      },
    });
  });
  const payload = "verified model bytes";
  const edge = createServer((_request, response) => {
    response.writeHead(200, {
      "content-type": "application/octet-stream",
      "content-disposition":
        "attachment; filename*=UTF-8''model-8b-q4_k_m.gguf",
      "content-length": Buffer.byteLength(payload),
      connection: "close",
    });
    response.end(payload);
  });
  await new Promise<void>((resolve) => edge.listen(0, "127.0.0.1", resolve));
  page.once("close", () => {
    edge.closeAllConnections();
    edge.close();
  });
  const address = edge.address();
  if (!address || typeof address === "string")
    throw new Error("Missing edge listener");
  let reads = 0;
  await page.route(
    "**/api/repos/team/project/crab-content?*",
    async (route) => {
      reads++;
      const url = new URL(route.request().url());
      expect(url.searchParams.get("rev")).toBe(commit);
      expect(url.searchParams.get("download")).toBe("true");
      await route.fulfill({
        status: 307,
        headers: {
          location: `http://127.0.0.1:${address.port}/model?ticket=opaque`,
        },
      });
    },
  );
  await page.goto("/team/project");
  const panel = page.getByRole("region", { name: "Folders and files" });
  const xet = panel
    .getByRole("row")
    .filter({ hasText: "model-8b-q4_k_m.gguf" });
  const lfs = panel.getByRole("row").filter({ hasText: "weights.safetensors" });
  await expect(xet.getByText("9 GB", { exact: true })).toBeVisible();
  await expect(xet.getByText("Crab / Xet", { exact: true })).toBeVisible();
  await expect(lfs.getByText("12 GB", { exact: true })).toBeVisible();
  await expect(lfs.getByText("LFS", { exact: true })).toBeVisible();
  await expect(
    lfs.getByRole("link", {
      name: "Download weights.safetensors",
      exact: true,
    }),
  ).toHaveAttribute(
    "href",
    `/api/repos/team/project/lfs-content?rev=${commit}&path_hex=${pathHex("weights.safetensors")}&download=true`,
  );
  const empty = panel.getByRole("row").filter({ hasText: "empty.txt" });
  await expect(empty.getByText("0 bytes", { exact: true })).toBeVisible();
  await expect(
    empty.getByRole("link", { name: "Download empty.txt", exact: true }),
  ).toHaveAttribute(
    "href",
    `/api/repos/team/project/blob?rev=${commit}&path_hex=${pathHex("empty.txt")}`,
  );
  await expect(
    panel
      .getByRole("row")
      .filter({ hasText: "assets" })
      .getByRole("link", { name: /^Download/ }),
  ).toHaveCount(0);
  expect(reads).toBe(0);
  await expectNoAccessibilityViolations(page);
  await page.screenshot({
    path: testInfo.outputPath("directory-light.png"),
    fullPage: true,
  });
  await selectDarkTheme(page);
  await page.screenshot({
    path: testInfo.outputPath("directory-dark.png"),
    fullPage: true,
  });
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(
    xet.getByRole("link", {
      name: "Download model-8b-q4_k_m.gguf",
      exact: true,
    }),
  ).toBeVisible();
  await expect(xet.getByText("9 GB", { exact: true })).toBeVisible();
  await page.screenshot({
    path: testInfo.outputPath("directory-mobile.png"),
    fullPage: true,
  });
  const started = page.waitForEvent("download");
  await xet
    .getByRole("link", { name: "Download model-8b-q4_k_m.gguf", exact: true })
    .click();
  const download = await started;
  expect(download.suggestedFilename()).toBe("model-8b-q4_k_m.gguf");
  expect(await readFile((await download.path())!, "utf8")).toBe(payload);
  expect(reads).toBe(1);
});

test("repository reads discard the previous account's permissions when the session changes", async ({
  page,
}) => {
  let subject = "alice";
  let catalogReads = 0;
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "account-csrf",
        user: { issuer: "https://identity.example", subject, name: subject },
      },
    }),
  );
  await page.route(
    (url) => url.pathname === "/api/repos",
    (route) => {
      catalogReads += 1;
      return route.fulfill({
        json: {
          repositories: [
            {
              id: "00000000-0000-4000-8000-000000000099",
              owner: "team",
              name: "project",
              description:
                subject === "alice"
                  ? "Alice private repository view"
                  : "Bob repository view",
              access: subject === "alice" ? "write" : "read",
              can_admin: subject === "alice",
              archive_version: 0,
              archived: false,
              protection_version: 0,
              protected_branches: [],
            },
          ],
        },
      });
    },
  );
  await page.goto("/team/project");
  await expect(
    page.getByText("Alice private repository view", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Edit repository details", exact: true }),
  ).toBeVisible();
  const before = catalogReads;
  subject = "bob";
  await page.evaluate(() =>
    window.dispatchEvent(new Event("crab-session-expired")),
  );
  await expect(
    page.getByText("Bob repository view", { exact: true }),
  ).toBeVisible();
  await expect(
    page.getByText("Alice private repository view", { exact: true }),
  ).toHaveCount(0);
  expect(catalogReads).toBeGreaterThan(before);
  await expect(
    page.getByRole("button", { name: "Edit repository details", exact: true }),
  ).toHaveCount(0);
});

test("a delayed branch creation cannot navigate a surviving repository view after leaving and returning", async ({
  page,
}) => {
  let finish = () => {};
  let effects = 0;
  let completed = false;
  await page.route("**/api/repos/team/project/branches?", async (route) => {
    if (route.request().method() !== "POST") return route.fallback();
    const body = route.request().postDataJSON();
    effects += 1;
    await new Promise<void>((resolve) => {
      finish = resolve;
    });
    await route.fulfill({
      json: { branch: `refs/heads/${body.name}`, commit: oid },
    });
    completed = true;
  });
  await page.goto("/team/project");
  await page.getByRole("button", { name: /^Switch branches or tags/ }).click();
  const dialog = page.getByRole("dialog", {
    name: "Switch branches/tags",
    exact: true,
  });
  await dialog
    .getByRole("textbox", { name: "Filter branches", exact: true })
    .fill("held-browser");
  await dialog
    .getByRole("button", {
      name: "Create branch: held-browser from 'main'",
      exact: true,
    })
    .click();
  await expect.poll(() => effects).toBe(1);
  await page.keyboard.press("Escape");
  const navigation = page.getByRole("navigation", {
    name: "Repository",
    exact: true,
  });
  await navigation.getByRole("link", { name: "Issues", exact: true }).click();
  await expect(page).toHaveURL(/\/issues$/);
  await navigation.getByRole("link", { name: "Code", exact: true }).click();
  await expect(page).toHaveURL("/team/project");
  finish();
  await expect.poll(() => completed).toBe(true);
  await expect(page).toHaveURL("/team/project");
  await expect(
    page.getByRole("button", { name: /^Switch branches or tags/ }),
  ).toHaveText("main");
  expect(effects).toBe(1);
});

test("file command retains original bytes after lost reply and reload without automatic replay", async ({
  page,
}) => {
  const requests: string[] = [];
  const result = "7".repeat(40);
  const name = page.getByLabel("File name", { exact: true });
  await page.route(
    (url) => url.pathname.endsWith("/contents"),
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      requests.push(route.request().postData()!);
      if (requests.length === 1) return route.abort("failed");
      if (requests.length === 2)
        return route.fulfill({
          status: 404,
          json: { error: { message: "Repository not found" } },
        });
      const body = route.request().postDataJSON();
      await route.fulfill({
        status: 201,
        json: {
          request_id: body.request_id,
          repository_id: "00000000-0000-4000-8000-000000000099",
          branch: body.branch,
          commit: result,
          path_hex: body.path_hex,
        },
      });
    },
  );
  await page.goto("/team/project/new/main");
  await name.fill("retained.md");
  await page
    .getByLabel("File content", { exact: true })
    .fill("Exact original content\n");
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  const review = page.getByRole("dialog");
  await review
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  await expect(review).toContainText(
    "Recover the original command in Saved file command",
  );
  await review
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  const recovery = await openRecovery(page, "Saved file command");
  const retry = recovery.getByRole("button", {
    name: "Retry original file command",
  });
  await expect(retry).toBeEnabled();
  expect(requests).toHaveLength(1);
  // A slow branch lookup can mount the editor after the user opens recovery.
  let releaseRefs!: () => void;
  const refs = new Promise<void>((resolve) => {
    releaseRefs = resolve;
  });
  await page.route(
    (url) => url.pathname === "/api/repos/team/project/refs",
    async (route) => {
      await refs;
      await route.fallback();
    },
  );
  try {
    await page.reload();
    await openRecovery(page, "Saved file command");
    await retry.focus();
    await expect(name).toHaveCount(0);
  } finally {
    releaseRefs();
  }
  await expect(name).toBeVisible();
  await expect(retry).toBeFocused();
  expect(requests).toHaveLength(1);
  await retry.click();
  await expect(recovery.getByRole("alert")).toContainText(
    "Repository not found",
  );
  const exported = await recovery
    .getByRole("link", { name: "Export file command" })
    .getAttribute("href");
  expect(decodeURIComponent(exported!)).toContain("Exact original content");
  await expect(retry).toBeEnabled();
  await retry.click();
  await expect(recovery.getByRole("status")).toContainText(result);
  expect(requests).toEqual([requests[0], requests[0], requests[0]]);
});

test("file checkpoint failure prevents HTTP and preserves exportable input", async ({
  page,
}) => {
  let writes = 0;
  await page.addInitScript(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("crab.files.submission"))
        throw new DOMException("full", "QuotaExceededError");
      return original.call(this, key, value);
    };
  });
  await page.route(
    (url) => url.pathname.endsWith("/contents"),
    async (route) => {
      if (route.request().method() === "POST") writes++;
      await route.abort();
    },
  );
  await page.goto("/team/project/new/main");
  await page.getByLabel("File name", { exact: true }).fill("retained.md");
  await page
    .getByLabel("File content", { exact: true })
    .fill("Keep unsent input");
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  const review = page.getByRole("dialog");
  await review
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  await expect(review).toContainText(
    "Recover the original command in Saved file command",
  );
  await review
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  const recovery = await openRecovery(page, "Saved file command");
  await expect(recovery).toContainText("No file request was sent");
  const href = await recovery
    .getByRole("link", { name: "Export file command" })
    .getAttribute("href");
  expect(decodeURIComponent(href!)).toContain("Keep unsent input");
  expect(writes).toBe(0);
});

test("folder upload by drop preserves the hierarchy and skips Git metadata", async ({
  page,
}, info) => {
  const folder = info.outputPath("project");
  await mkdir(folder + "/docs", { recursive: true });
  await mkdir(folder + "/.git");
  await writeFile(folder + "/.git/config", "local only");
  await writeFile(folder + "/README", "root");
  await writeFile(folder + "/docs/README", "nested");
  for (let index = 0; index < 100; index++)
    await writeFile(`${folder}/item-${index}`, String(index));
  await page.goto("/team/project/upload/main");
  const zone = page.locator(".upload-dropzone");
  await expect(zone).toBeVisible();
  const box = await zone.boundingBox();
  const client = await page.context().newCDPSession(page);
  try {
    for (const type of ["dragEnter", "dragOver", "drop"] as const) {
      await client.send("Input.dispatchDragEvent", {
        type,
        x: box!.x + 20,
        y: box!.y + 20,
        data: { items: [], files: [folder], dragOperationsMask: 1 },
      });
    }
  } finally {
    await client.detach();
  }
  const files = page.getByRole("list", { name: "Files to upload" });
  await expect(files.getByRole("listitem")).toHaveCount(102);
  await files
    .getByRole("button", { name: "Remove project/README", exact: true })
    .click();
  await expect(files).toContainText("project/docs/README");
  await expect(files.getByRole("listitem")).toHaveCount(101);
});

test("folder upload keeps duplicate basenames and retries LFS before one commit", async ({
  page,
}, info) => {
  const folder = info.outputPath("weights");
  const bytes = Buffer.alloc(1024 * 1024, 42);
  const sha256 = createHash("sha256").update(bytes).digest("hex");
  await mkdir(folder + "/raw", { recursive: true });
  await mkdir(folder + "/sample");
  await writeFile(folder + "/raw/file.bin", bytes);
  await writeFile(folder + "/sample/file.bin", "small");
  await writeFile(folder + "/copy.bin", bytes);
  for (let index = 0; index < 125; index++)
    await writeFile(`${folder}/sample/${index}.txt`, String(index));
  const calls: string[] = [];
  const id = "00000000-0000-4000-8000-000000000099";
  await page.route(
    (url) => url.pathname.endsWith("/uploads/lfs"),
    async (route) => {
      const request = route.request();
      const query = new URL(request.url()).searchParams;
      expect(request.method()).toBe("PUT");
      expect(request.headers()["x-crab-repository-id"]).toBe(id);
      expect(query.get("sha256")).toBe(sha256);
      expect(query.get("size")).toBe(String(bytes.length));
      calls.push("object");
      if (calls.length === 1)
        return route.fulfill({
          status: 503,
          json: { message: "Storage busy" },
        });
      return route.fulfill({ status: 200 });
    },
  );
  await page.route(
    (url) => url.pathname.endsWith("/uploads"),
    async (route) => {
      const body = route.request().postDataJSON();
      calls.push("commit");
      const lfs = { sha256, size: bytes.length };
      expect(body.files).toHaveLength(128);
      expect(body.files).toEqual(
        expect.arrayContaining([
          {
            path_hex: pathHex("src/weights/sample/file.bin"),
            content_base64: "c21hbGw=",
          },
          { path_hex: pathHex("src/weights/raw/file.bin"), lfs },
          { path_hex: pathHex("src/weights/copy.bin"), lfs },
        ]),
      );
      return route.fulfill({
        status: 201,
        json: {
          request_id: body.request_id,
          repository_id: id,
          branch: body.branch,
          commit: "9".repeat(40),
          paths_hex: body.files.map((f: { path_hex: string }) => f.path_hex),
        },
      });
    },
  );
  await page.goto("/team/project/upload/main/src");
  await page.getByLabel("Choose folder to upload").setInputFiles(folder);
  const list = page.getByRole("list", { name: "Files to upload" });
  await expect(list).toContainText("weights/raw/file.bin");
  await expect(list).toContainText("weights/sample/file.bin");
  await expect(list.getByText("Git LFS", { exact: true })).toHaveCount(2);
  await page.getByLabel("Commit message").fill("Upload folder");
  await page
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  await expect(page.getByRole("alert")).toContainText("Storage busy");
  expect(calls).toEqual(["object"]);
  await page.reload();
  const recovery = await openRecovery(page, "Saved file command");
  await recovery
    .getByLabel("Reselect original upload folder")
    .setInputFiles(folder);
  await recovery
    .getByRole("button", { name: "Retry original file command" })
    .click();
  await expect(recovery.getByRole("status")).toContainText("9".repeat(40));
  expect(calls).toEqual(["object", "object", "commit"]);
});

test("file upload recovery verifies original bytes before exact resend", async ({
  page,
}) => {
  const requests: string[] = [];
  await page.route(
    (url) => url.pathname.endsWith("/uploads"),
    async (route) => {
      requests.push(route.request().postData()!);
      if (requests.length === 1) return route.abort("failed");
      const body = route.request().postDataJSON();
      await route.fulfill({
        status: 201,
        json: {
          request_id: body.request_id,
          repository_id: "00000000-0000-4000-8000-000000000099",
          branch: body.branch,
          commit: "8".repeat(40),
          paths_hex: body.files.map((f: { path_hex: string }) => f.path_hex),
        },
      });
    },
  );
  await page.goto("/team/project/upload/main");
  const original = {
    name: "notes.txt",
    mimeType: "text/plain",
    buffer: Buffer.from("original\n"),
  };
  await page.getByLabel("Choose files to upload").setInputFiles(original);
  await page.getByLabel("Commit message").fill("Retain upload");
  await page
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  const recovery = await openRecovery(page, "Saved file command");
  await expect(
    recovery.getByRole("button", { name: "Retry original file command" }),
  ).toBeEnabled();
  const stored = await page.evaluate(
    () =>
      Object.entries(sessionStorage).find(([k]) =>
        k.startsWith("crab.files.submission"),
      )?.[1],
  );
  expect(stored).not.toContain("content_base64");
  expect(stored).not.toContain("original\\n");
  await page.reload();
  await openRecovery(page, "Saved file command");
  expect(requests).toHaveLength(1);
  await recovery
    .getByLabel("Reselect original upload files")
    .setInputFiles({ ...original, buffer: Buffer.from("different") });
  await recovery
    .getByRole("button", { name: "Retry original file command" })
    .click();
  await expect(recovery.getByRole("alert")).toContainText("differ");
  expect(requests).toHaveLength(1);
  await recovery
    .getByLabel("Reselect original upload files")
    .setInputFiles(original);
  await recovery
    .getByRole("button", { name: "Retry original file command" })
    .click();
  await expect(recovery.getByRole("status")).toContainText("8".repeat(40));
  expect(requests).toEqual([requests[0], requests[0]]);
});

test("pre-Commit create draft restores text, name, message and proposed branch", async ({
  page,
}) => {
  let subject = "alice";
  await page.route("**/api/session", (route) =>
    route.fulfill({
      json: {
        authenticated: true,
        mode: "oidc",
        csrf: "account-csrf",
        user: { issuer: "https://identity.example", subject, name: subject },
      },
    }),
  );
  await page.goto("/team/project/new/main/src");
  expect(
    await page.evaluate(() =>
      Object.keys(sessionStorage).filter((k) =>
        k.startsWith("crab.files.draft"),
      ),
    ),
  ).toHaveLength(0);
  await page.getByLabel("File name", { exact: true }).fill("kept.md");
  await page
    .getByLabel("File content", { exact: true })
    .fill("Before Commit survives\n");
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  await page.getByLabel("Commit message").fill("My retained message");
  await page
    .getByRole("radio", { name: /Create a new branch for this commit/ })
    .check();
  await page.getByLabel("New branch name").fill("retained/topic");
  await page.reload();
  await expect(page.getByLabel("File name", { exact: true })).toHaveValue(
    "kept.md",
  );
  await expect(page.getByLabel("File content", { exact: true })).toContainText(
    "Before Commit survives",
  );
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  await expect(page.getByLabel("Commit message")).toHaveValue(
    "My retained message",
  );
  await expect(
    page.getByRole("radio", { name: /Create a new branch for this commit/ }),
  ).toBeChecked();
  await expect(page.getByLabel("New branch name")).toHaveValue(
    "retained/topic",
  );
  subject = "bob";
  await page.reload();
  await expect(page.getByLabel("File name", { exact: true })).toHaveValue("");
  await expect(recoveryChip(page, "Saved file drafts")).toHaveCount(0);
  subject = "alice";
  await page.reload();
  await expect(page.getByLabel("File name", { exact: true })).toHaveValue(
    "kept.md",
  );
  await expect(page.getByLabel("File content", { exact: true })).toContainText(
    "Before Commit survives",
  );
});

test("pre-Commit edit draft restores exact source but never retargets to a newer head", async ({
  page,
}) => {
  await page.goto("/team/project/edit/main/README.md");
  await page
    .getByLabel("File content", { exact: true })
    .fill("Retained old-head edit\n");
  await page.getByLabel("Commit message").fill("Keep original source");
  await page.reload();
  await expect(page.getByLabel("File content", { exact: true })).toContainText(
    "Retained old-head edit",
  );
  await expect(page.getByLabel("Commit message")).toHaveValue(
    "Keep original source",
  );
  await page.route(
    (url) => url.pathname.endsWith("/refs"),
    async (route) =>
      route.fulfill({
        json: {
          head: { name: "refs/heads/main", oid: "9".repeat(40) },
          refs: [{ name: "refs/heads/main", oid: "9".repeat(40) }],
        },
      }),
  );
  await page.reload();
  await expect(page.getByLabel("File content", { exact: true })).toContainText(
    "Team project",
  );
  await expect(
    page.getByLabel("File content", { exact: true }),
  ).not.toContainText("Retained old-head edit");
  const saved = await openRecovery(page, "Saved file drafts");
  await expect(saved).toContainText(oid);
  const href = await saved
    .getByRole("link", { name: "Export file draft" })
    .getAttribute("href");
  expect(decodeURIComponent(href!)).toContain("Retained old-head edit");
  await saved
    .getByRole("button", { name: "Discard file draft", exact: true })
    .click();
  await saved
    .getByRole("button", { name: "Confirm discard file draft", exact: true })
    .click();
  await expect(recoveryChip(page, "Saved file drafts")).toHaveCount(0);
});

test("failed draft write blocks Commit and root export survives leaving the form", async ({
  page,
}) => {
  let writes = 0;
  await page.addInitScript(() => {
    const original = Storage.prototype.setItem;
    Storage.prototype.setItem = function (key, value) {
      if (key.startsWith("crab.files.draft"))
        throw new DOMException("full", "QuotaExceededError");
      return original.call(this, key, value);
    };
  });
  await page.route(
    (url) => url.pathname.endsWith("/contents"),
    async (route) => {
      if (route.request().method() === "POST") writes++;
      await route.abort();
    },
  );
  await page.goto("/team/project/new/main");
  await page.getByLabel("File name", { exact: true }).fill("unsaved.txt");
  await page
    .getByLabel("File content", { exact: true })
    .fill("Cannot lose this draft");
  await page
    .getByRole("button", { name: "Commit changes…", exact: true })
    .click();
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Commit changes", exact: true })
    .click();
  expect(writes).toBe(0);
  await page
    .getByRole("dialog")
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  await page
    .locator(".inline-file-header")
    .getByRole("button", { name: "Cancel changes", exact: true })
    .click();
  await expect(page.getByLabel("File content", { exact: true })).toHaveCount(0);
  const saved = await openRecovery(page, "Saved file drafts");
  await expect(saved).toContainText("Unsaved");
  const links = saved.getByRole("link", { name: "Export file draft" });
  const hrefs = await links.evaluateAll((nodes) =>
    nodes.map((node) => (node as HTMLAnchorElement).href),
  );
  expect(
    hrefs.some((href) =>
      decodeURIComponent(href).includes("Cannot lose this draft"),
    ),
  ).toBe(true);
  expect(writes).toBe(0);
});

for (const unsaved of [false, true])
  test(`global file acknowledgement preserves a newer ${unsaved ? "unsaved" : "durable"} draft`, async ({
    page,
  }) => {
    const requests: string[] = [];
    await page.route(
      (url) => url.pathname.endsWith("/contents"),
      async (route) => {
        if (route.request().method() !== "POST") return route.fallback();
        requests.push(route.request().postData()!);
        if (requests.length === 1) return route.abort("failed");
        const body = route.request().postDataJSON();
        await route.fulfill({
          status: 201,
          json: {
            request_id: body.request_id,
            repository_id: "00000000-0000-4000-8000-000000000099",
            branch: body.branch,
            commit: "7".repeat(40),
            path_hex: body.path_hex,
          },
        });
      },
    );
    await page.goto("/team/project/new/main");
    await page.getByLabel("File name", { exact: true }).fill("original.txt");
    await page
      .getByLabel("File content", { exact: true })
      .fill("Original input");
    await page
      .getByRole("button", { name: "Commit changes…", exact: true })
      .click();
    const review = page.getByRole("dialog");
    await review
      .getByRole("button", { name: "Commit changes", exact: true })
      .click();
    await expect(review).toContainText(
      "Recover the original command in Saved file command",
    );
    await review
      .getByRole("button", { name: "Cancel changes", exact: true })
      .click();
    const command = await openRecovery(page, "Saved file command");
    await expect(
      command.getByRole("button", { name: "Retry original file command" }),
    ).toBeEnabled();
    // Close the panel before editing the form under it.
    await page.keyboard.press("Escape");
    if (unsaved)
      await page.evaluate(() => {
        const original = Storage.prototype.setItem;
        Storage.prototype.setItem = function (key, value) {
          if (key.startsWith("crab.files.draft"))
            throw new DOMException("full", "QuotaExceededError");
          return original.call(this, key, value);
        };
      });
    await page
      .getByLabel("File content", { exact: true })
      .fill("Newer authored draft");
    if (!unsaved)
      await page
        .locator(".inline-file-header")
        .getByRole("button", { name: "Cancel changes", exact: true })
        .click();
    await openRecovery(page, "Saved file command");
    await command
      .getByRole("button", { name: "Retry original file command" })
      .click();
    await expect(command.getByRole("status")).toContainText("7".repeat(40));
    const saved = await openRecovery(page, "Saved file drafts");
    const href = await saved
      .getByRole("link", { name: "Export file draft" })
      .getAttribute("href");
    expect(decodeURIComponent(href!)).toContain("Newer authored draft");
    expect(requests).toEqual([requests[0], requests[0]]);
    if (unsaved)
      await expect(
        page.getByLabel("File content", { exact: true }),
      ).toContainText("Newer authored draft");
  });

test("Data Studio queues partitioned views and downloads only complete parts", async ({
  page,
}) => {
  const source = { commit: oid, config: "default", split: "train" };
  let status = "empty";
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...source, files: ["train.jsonl"], viewer: true }],
        },
      });
    if (pathname.endsWith("/profile") || pathname.endsWith("/index"))
      return route.fulfill({
        json: {
          ...source,
          state: "ready",
          rows: 110000,
          columns: pathname.endsWith("/profile") ? [] : undefined,
        },
      });
    if (pathname.endsWith("/exports/one")) {
      expect(searchParams.get("part")).toBe("3");
      return route.fulfill({
        contentType: "application/x-ndjson",
        body: '{"id":109999}\n',
      });
    }
    if (pathname.endsWith("/exports")) {
      if (route.request().method() === "POST") {
        expect(route.request().postDataJSON().view).toMatchObject({
          partitioned: true,
          format: "jsonl",
          conditions: '[{"column":"id","op":"ge","value":12}]',
        });
        status = "running";
        return route.fulfill({ status: 202, json: { id: "one" } });
      }
      return route.fulfill({
        json: {
          items:
            status === "empty"
              ? []
              : [
                  {
                    id: "one",
                    source,
                    state: status,
                    matched: status === "ready" ? 109988 : null,
                    selection: true,
                    format: "jsonl",
                    count: 110000,
                    view: {
                      partitioned: true,
                      format: "jsonl",
                      conditions: '[{"column":"id","op":"ge","value":12}]',
                    },
                    part_count: 3,
                    completed: status === "ready" ? 3 : 1,
                    created: 0,
                    expires: 90000,
                    bytes: null,
                    releases: 0,
                    attempts: 3,
                    parts: [1, 2, 3].map((number) => ({
                      number,
                      offset: (number - 1) * 50000,
                      count: number === 3 ? 10000 : 50000,
                      matched:
                        number === 3 ? 10000 : number === 1 ? 49988 : 50000,
                      bytes: 44000,
                      blake3: "a".repeat(64),
                    })),
                  },
                ],
        },
      });
    }
    return route.fulfill({
      json: {
        ...source,
        rows: [{ row_idx: 12, row: { id: 12 } }],
        next_offset: 13,
      },
    });
  });
  const criteria = JSON.stringify([{ column: "id", op: "ge", value: "12" }]);
  await page.goto(
    "/team/project/datasets/main?criteria=" + encodeURIComponent(criteria),
  );
  await page.getByText("Analyze & export").click();
  const dialog = page.getByRole("dialog", { name: "Analyze & export" });
  await dialog.getByText("Background export · All matches").click();
  await dialog
    .getByRole("checkbox", { name: /Partition by source row/ })
    .check();
  await expect(
    dialog.getByText(/CSV headers and Parquet types stay consistent/),
  ).toBeVisible();
  await dialog.getByText("Queue all matches").click();
  await expect(dialog.getByText("1 of 3 parts complete")).toBeVisible();
  await expect(dialog.getByText(/Download part/)).toHaveCount(0);
  await expect(dialog.getByText("Download manifest")).toHaveCount(0);
  status = "ready";
  await dialog.getByText("Refresh history").click();
  const pending = page.waitForEvent("download");
  await dialog.getByText("Download manifest").click();
  const manifest = JSON.parse(
    await readFile(await (await pending).path(), "utf8"),
  );
  expect(manifest.source).toEqual(source);
  expect(manifest.view.conditions).toBe(
    '[{"column":"id","op":"ge","value":12}]',
  );
  expect(manifest.parts[2]).toMatchObject({
    offset: 100000,
    count: 10000,
    blake3: "a".repeat(64),
  });
  const downloadPart = page.waitForEvent("download");
  await dialog.getByText("Download part 3 · JSONL").click();
  const file = await downloadPart;
  expect(file.suggestedFilename()).toBe("dataset-one-part-3.jsonl");
  expect(await readFile(await file.path(), "utf8")).toBe('{"id":109999}\n');
});

test("Data Studio projects sharded columns and keeps paging and filters revision-pinned", async ({
  page,
}) => {
  let comparison = "eq";
  await page.route("**/api/repos/team/project/datasets/*?*", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    const action = pathname.split("/").at(-1);
    expect(searchParams.get("rev")).toBe(oid);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              files: [],
              viewer: true,
              sharded: true,
            },
          ],
        },
      });
    if (action === "index")
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          rows: 2,
          converted_parquet: false,
          sharded: true,
          equality_field: 1,
          columns: [
            { id: 1, name: "key" },
            { id: 2, name: "label" },
          ],
        },
      });
    expect(searchParams.get("config")).toBe("default");
    expect(searchParams.get("split")).toBe("train");
    if (action === "sql") {
      expect(searchParams.get("query")).toBe(
        "SELECT count(*) AS rows FROM data",
      );
      return route.fulfill({
        json: { commit: oid, source_rows: 2, rows: [{ rows: 2 }] },
      });
    }
    if (action === "profile") {
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          config: "default",
          split: "train",
          rows: 2,
          truncated: false,
          sharded: true,
          columns: [],
        },
      });
    }
    const continued = searchParams.has("cursor");
    if (continued) {
      expect(searchParams.get("cursor")).toBe("signed-cursor");
      expect(searchParams.has("offset")).toBe(false);
    }
    const filtered = action === "filter";
    if (filtered) {
      expect(searchParams.get("column")).toBe("key");
      expect(searchParams.get("op")).toBe(comparison);
      expect(searchParams.get("value")).toBe('"9007199254740993"');
      expect(searchParams.get("columns")).toBe("1");
      expect(searchParams.get("offset")).toBe("0");
    }
    const last = continued || filtered || searchParams.get("offset") === "1";
    const row =
      searchParams.get("columns") === "1"
        ? { key: last ? "9007199254740993" : "1" }
        : { key: last ? "9007199254740993" : "1", label: "fixture" };
    return route.fulfill({
      json: {
        commit: oid,
        config: "default",
        split: "train",
        rows: [{ row_idx: last ? 1 : 0, row }],
        next_offset: last ? null : 1,
        next_cursor: last ? null : "signed-cursor",
      },
    });
  });

  await page.goto(`/team/project/datasets/${oid}?scenario=huggingface`);
  const studio = page.getByRole("region", { name: "Data Studio" });
  await studio.getByRole("button", { name: "Use with…" }).click();
  await page.getByRole("menuitem", { name: "Dataset Viewer API" }).click();
  const viewer = page.getByRole("dialog", {
    name: "Use with Dataset Viewer API",
  });
  await expect(viewer).toContainText("Rows use logical field names");
  await expect(viewer).toContainText("/is-valid");
  await expect(viewer).toContainText("revision=" + oid);
  await page.keyboard.press("Escape");
  await expect(
    studio.getByRole("columnheader", { name: "label" }),
  ).toBeVisible();
  await studio.getByRole("button", { name: "Next page" }).click();
  await expect(
    studio.getByRole("cell", { name: "9007199254740993" }),
  ).toBeVisible();
  await page.goto(
    `/team/project/datasets/${oid}?chart=categories&x=label&offset=1`,
  );
  const footer = studio
    .getByRole("region", { name: "Indexed rows" })
    .locator("footer");
  await expect(footer).toContainText("From row 2");
  await studio.getByRole("button", { name: "Back to start" }).click();
  await expect(footer).toContainText("Page 1");
  await studio.getByRole("button", { name: "Table", exact: true }).click();
  await studio.getByRole("button", { name: "Next page" }).click();
  await expect(
    studio.getByRole("cell", { name: "9007199254740993" }),
  ).toBeVisible();
  await studio.getByRole("spinbutton", { name: "Row number" }).fill("1");
  await studio.getByRole("button", { name: "Go to row" }).click();
  await expect(
    studio.getByRole("cell", { name: "1", exact: true }),
  ).toBeVisible();
  await studio.getByText("Server SQL · Whole-split counts").click();
  await studio.getByRole("checkbox", { name: /Scan entire split/ }).check();
  const full = page.waitForRequest((request) => {
    const url = new URL(request.url());
    return (
      url.pathname.endsWith("/datasets/sql") &&
      url.searchParams.get("scan") === "full"
    );
  });
  await studio.getByRole("button", { name: "Run on server" }).click();
  await full;
  await expect(studio.getByText("2 source rows · Crab Server")).toBeVisible();
  const scan = studio.getByRole("checkbox", { name: /Scan entire split/ });
  await scan.uncheck();
  await expect(studio.getByText("Full split", { exact: true })).toBeVisible();
  await expect(studio.getByText("Next server run · Interactive")).toBeVisible();
  await studio.getByRole("button", { name: "Restore scan" }).click();
  await expect(scan).toBeChecked();
  const job = crypto.randomUUID();
  const grouped =
    "SELECT label AS category, COUNT(*) AS background_count FROM data GROUP BY label";
  await expect(studio.getByText(/100,000 rows and 16 MiB/)).toBeVisible();
  await expect(
    studio.getByText(/Optionally use LIMIT 1–100,000/),
  ).toBeVisible();
  await studio.getByRole("textbox", { name: "Server SQL" }).fill(grouped);
  await page.route("**/api/repos/team/project/datasets/queries?*", (route) => {
    if (route.request().method() === "GET") {
      const params = new URL(route.request().url()).searchParams;
      expect(Object.fromEntries(params)).toEqual({
        rev: oid,
        config: "default",
        split: "train",
      });
      return route.fulfill({ json: [{ id: job, query: grouped }] });
    }
    expect(route.request().method()).toBe("POST");
    expect(route.request().postDataJSON()).toMatchObject({
      rev: oid,
      config: "default",
      split: "train",
      query: grouped,
    });
    return route.fulfill({ status: 202, json: { id: job } });
  });
  await page.route(
    `**/api/repos/team/project/datasets/queries/${job}?*`,
    (route) =>
      route.fulfill({
        json: {
          id: job,
          commit: oid,
          state: "complete",
          checkpoints: 3,
          result_rows: 1234,
          expires: Date.now() + 86400000,
          completed_lanes: 3,
          total_lanes: 3,
          source_rows: 2500,
          rows: [
            { category: "group-alpha", background_count: "1" },
            { category: "group-beta", background_count: "1" },
          ],
        },
      }),
  );
  await studio.getByRole("button", { name: "Run in background" }).click();
  await expect(
    studio.getByRole("columnheader", { name: "background_count" }),
  ).toBeVisible();
  await expect(studio.getByText("group-beta")).toBeVisible();
  await expect(studio.getByText(/Preview of 2 rows/)).toBeVisible();
  await expect(
    studio.getByText(/Private result · 1,234 rows · Expires/),
  ).toBeVisible();
  await expect(studio.getByText("Background · Full split")).toBeVisible();
  await expect(
    studio.getByText("3 of 3 partitions complete · 3 checkpoints"),
  ).toBeVisible();
  await studio
    .getByRole("textbox", { name: "Server SQL" })
    .fill("SELECT MAX(key) FROM data");
  await page.reload();
  await studio.getByText("Server SQL · Whole-split counts").click();
  await expect(
    studio.getByRole("columnheader", { name: "background_count" }),
  ).toBeVisible();
  await expect(studio.getByText("SQL edited.")).toBeVisible();
  await page.evaluate(() => {
    for (const key of Object.keys(sessionStorage))
      if (key.startsWith("crab:sql-job:")) sessionStorage.removeItem(key);
  });
  await page.reload();
  await studio.getByText("Server SQL · Whole-split counts").click();
  await studio.getByRole("button", { name: "Recent results" }).click();
  await studio
    .getByRole("button", { name: /SELECT label AS category/ })
    .click();
  await expect(studio.getByText("group-beta")).toBeVisible();
  await expect(studio.getByRole("textbox", { name: "Server SQL" })).toHaveValue(
    "SELECT MAX(key) FROM data",
  );
  await page.route(
    `**/datasets/queries/${job}/export?format=parquet`,
    (route) =>
      route.fulfill({
        headers: {
          "Content-Disposition": "attachment; filename=result.parquet",
        },
        contentType: "application/vnd.apache.parquet",
        body: "PAR1",
      }),
  );
  const saved = page.waitForEvent("download");
  await studio.getByRole("button", { name: "Saved PARQUET" }).click();
  expect((await saved).suggestedFilename()).toBe(`query-${job}.parquet`);
  await page.route(`**/datasets/queries/${job}/export?format=csv`, (route) =>
    route.fulfill({ status: 404 }),
  );
  await studio.getByRole("button", { name: "Saved CSV" }).click();
  await expect(
    studio.getByText(/Download unavailable. Check recent results/),
  ).toBeVisible();
  await expect(
    studio.getByRole("checkbox", { name: /Scan entire split/ }),
  ).not.toBeChecked();
  await studio.getByRole("button", { name: "Columns (2)" }).click();
  await page.getByRole("checkbox", { name: "label" }).uncheck();
  await page.keyboard.press("Escape");
  await expect(studio.getByRole("columnheader", { name: "label" })).toHaveCount(
    0,
  );
  await studio.getByRole("button", { name: "Filter", exact: true }).click();
  await studio
    .getByRole("textbox", { name: "key equals" })
    .fill("9007199254740993");
  await studio.getByRole("button", { name: "Apply filter" }).click();
  await expect(
    studio.getByRole("cell", { name: "9007199254740993" }),
  ).toBeVisible();
  comparison = "ge";
  await studio.getByRole("combobox", { name: "Comparison" }).click();
  await page.getByRole("option", { name: "At least" }).click();
  const range = page.waitForRequest((request) => {
    const url = new URL(request.url());
    return (
      url.pathname.endsWith("/datasets/filter") &&
      url.searchParams.get("op") === "ge"
    );
  });
  await studio.getByRole("button", { name: "Apply filter" }).click();
  await range;
  await studio.getByRole("link", { name: "Profile", exact: true }).click();
  await expect(studio.getByText(/row count covers every shard/)).toBeVisible();
});

test("Data Studio seeks by row and runs revision-pinned server counts on a columnar split", async ({
  page,
}) => {
  const selection = { commit: oid, config: "default", split: "train" };
  await page.route("**/api/repos/team/project/datasets/*?*", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    expect(searchParams.get("rev")).toBe(oid);
    const action = pathname.split("/").at(-1);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              files: ["trips.parquet"],
              viewer: true,
            },
          ],
        },
      });
    expect(searchParams.get("config")).toBe("default");
    expect(searchParams.get("split")).toBe("train");
    if (action === "index")
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          rows: 432101963,
          converted_parquet: false,
          columnar: true,
        },
      });
    if (action === "sql") {
      expect(searchParams.get("query")).toBe(
        "SELECT count(*) AS rows FROM data",
      );
      return route.fulfill({
        json: {
          ...selection,
          source_rows: 432101963,
          rows: [{ rows: 432101963 }],
        },
      });
    }
    if (action !== "rows") return route.fallback();
    const offset = Number(searchParams.get("offset"));
    return route.fulfill({
      json: {
        ...selection,
        rows: [
          {
            row_idx: offset,
            row: { label: offset === 432101962 ? "Last trip" : "First trip" },
          },
        ],
        next_offset: offset === 432101962 ? null : 1,
      },
    });
  });
  await page.goto(`/team/project/datasets/${oid}`);
  await expect(page.getByRole("cell", { name: "First trip" })).toBeVisible();
  await page.getByRole("spinbutton", { name: "Row number" }).fill("432101963");
  await page.getByRole("button", { name: "Go to row" }).click();
  await expect(page.getByRole("cell", { name: "Last trip" })).toBeVisible();
  await page.getByText("Server SQL · Whole-split counts").click();
  await page.getByRole("button", { name: "Run on server" }).click();
  await expect(page.getByRole("cell", { name: "432,101,963" })).toBeVisible();
  const editor = page.getByRole("textbox", { name: "Server SQL" });
  const draft = "SELECT MAX(score) FROM data";
  await editor.fill(draft);
  await page.getByRole("button", { name: "Restore SQL" }).click();
  await expect(editor).toHaveValue("SELECT count(*) AS rows FROM data");
  await editor.fill(draft);
  await page.reload();
  await page.getByText("Server SQL · Whole-split counts").click();
  await expect(editor).toHaveValue(draft);
  await expect(page.getByText("Draft restored.")).toBeVisible();
});

test("Data Studio copies a pinned Viewer preview without fetching the split files", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const config = "english";
  const split = "validation";
  const reads: string[] = [];
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const path = new URL(route.request().url()).pathname;
    reads.push(path);
    return route.fulfill({
      json: path.endsWith("/splits")
        ? {
            commit: oid,
            definition: "layout",
            splits: [
              { config, split, viewer: true, files: ["validation.csv"] },
            ],
          }
        : { state: "pending", job: null },
    });
  });
  for (const scenario of ["huggingface", "huggingface-public"]) {
    await page.goto("/team/project/datasets/main?scenario=" + scenario);
    await page.getByRole("button", { name: "Use with…" }).click();
    await page.getByRole("menuitem", { name: "Dataset Viewer API" }).click();
    const dialog = page.getByRole("dialog", {
      name: "Use with Dataset Viewer API",
    });
    await dialog.getByRole("button", { name: "Copy Python" }).click();
    await expect(dialog.getByRole("status")).toHaveText("Copied");
    const code = await page.evaluate(() => navigator.clipboard.readText());
    const url = new URL(code.match(/Request\("([^"]+)"\)/)?.[1] ?? "");
    expect(url.origin + url.pathname).toBe(
      "https://hub.crab.example/first-rows",
    );
    expect(Object.fromEntries(url.searchParams)).toEqual({
      dataset: "team/project",
      config,
      split,
      revision: oid,
    });
    expect(code).toContain('response.headers["X-Crab-Commit"]');
    if (scenario === "huggingface") {
      expect(code).toContain('"Bearer " + os.environ["HF_TOKEN"]');
    } else {
      expect(code).not.toMatch(/Authorization|HF_TOKEN/);
    }
    await expectNoAccessibilityViolations(page);
  }
  expect(reads.some((path) => path.endsWith("/source"))).toBe(false);
});

test("Data Studio shares a filtered view, a source row and a pinned Hub example", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const address = { commit: oid, config: "english", split: "test" };
  await page.route("**/api/repos/team/project/file-preview?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        mode: "100644",
        preview: {
          state: "inline",
          text: "---\nconfigs: []\n---\n# Review scores\n\nHoldout examples.",
        },
      },
    }),
  );
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    expect(url.searchParams.get("rev")).toBe(oid);
    const action = url.pathname.split("/").at(-1);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          definition: "readme",
          card: "README.md",
          splits: [
            {
              config: "english",
              split: "test",
              viewer: true,
              files: ["data/test.parquet"],
            },
          ],
        },
      });
    if (action === "index")
      return route.fulfill({
        json: { ...address, state: "ready", rows: 3, converted_parquet: false },
      });
    if (action === "profile")
      return route.fulfill({
        json: {
          ...address,
          state: "ready",
          rows: 3,
          columns: [
            {
              name: "score",
              types: { number: 3 },
              nulls: 0,
              absent: 0,
              categories: [],
              numeric: {
                min: "1",
                max: "4",
                bins: [
                  { lower: 1, upper: 3, count: 2 },
                  { lower: 3, upper: 4, count: 1 },
                ],
              },
            },
          ],
        },
      });
    const filtered = action === "filter";
    if (filtered)
      expect(JSON.parse(url.searchParams.get("conditions") ?? "null")).toEqual([
        { column: "score", op: "ge", value: 1 },
        { column: "score", op: "lt", value: 3 },
      ]);
    const offset = Number(url.searchParams.get("offset"));
    return route.fulfill({
      json: {
        ...address,
        next_offset: null,
        rows: [1, 2, 4]
          .map((score, row_idx) => ({ row_idx, row: { score } }))
          .slice(offset, filtered ? 2 : 3),
      },
    });
  });
  await page.goto(`/team/project/datasets/${oid}?scenario=huggingface`);
  const studio = page.getByRole("region", { name: "Data Studio" });
  await studio.getByRole("link", { name: "Dataset card" }).click();
  await expect(
    studio.getByRole("heading", { name: "Review scores" }),
  ).toBeVisible();
  await expect(studio).not.toContainText("configs:");
  await studio.getByRole("link", { name: "Rows", exact: true }).click();
  await studio.getByRole("button", { name: "Use with…" }).click();
  await page.getByRole("menuitem", { name: "Hugging Face Datasets" }).click();
  await page.getByRole("button", { name: "Copy Python" }).click();
  const clipboard = () => page.evaluate(() => navigator.clipboard.readText());
  const code = await clipboard();
  expect(code).toContain('name="english"');
  expect(code).toContain(`revision="${oid}", split="test"`);
  expect(code).toContain("streaming=True");
  await page.keyboard.press("Escape");
  await studio.getByRole("button", { name: /Filter 1 ≤ score/ }).click();
  await expect(
    studio.getByRole("cell", { name: "4", exact: true }),
  ).toHaveCount(0);
  await studio.getByRole("button", { name: "Sort score ascending" }).click();
  await studio.getByRole("button", { name: "Copy view" }).click();
  const href = await clipboard();
  expect(new URL(href).searchParams.get("sort")).toBe("score");
  await page.goto(href);
  await expect(
    studio.getByText("Sorted by score", { exact: false }),
  ).toBeVisible();
  await studio.getByRole("button", { name: "Views", exact: true }).click();
  await page.getByLabel("View name").fill("Holdout");
  await page.getByRole("button", { name: "Save view" }).click();
  await expect(page.getByRole("link", { name: "Holdout" })).toHaveAttribute(
    "href",
    new URL(href).pathname + new URL(href).search,
  );
  await page.keyboard.press("Escape");
  await studio
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click();
  await studio.getByRole("button", { name: "Next row" }).click();
  await studio.getByRole("button", { name: "Copy row link" }).click();
  const row = await clipboard();
  expect(new URL(row).searchParams.get("row")).toBe("2");
  await page.goto(row);
  await expect(studio.getByRole("dialog", { name: "Row 2" })).toBeVisible();
});

test("Data Studio opens a shared large-split sort as a draft until explicitly run", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  let scans = 0;
  const address = { commit: oid, config: "default", split: "train" };
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    expect(url.searchParams.get("rev")).toBe(oid);
    const action = url.pathname.split("/").at(-1);
    if (action === "splits")
      return route.fulfill({
        json: {
          commit: oid,
          definition: "manifest",
          card: null,
          splits: [
            {
              config: "default",
              split: "train",
              viewer: true,
              sharded: true,
              files: [],
            },
          ],
        },
      });
    if (action === "sql") {
      scans++;
      expect(url.searchParams.get("query")).toBe(
        'SELECT * FROM data ORDER BY "score" DESC LIMIT 100',
      );
      return route.fulfill({
        json: { ...address, rows: [{ score: 12 }], source_rows: 5000 },
      });
    }
    if (action === "index")
      return route.fulfill({
        json: {
          ...address,
          state: "ready",
          rows: 5000,
          sharded: true,
          columns: [{ id: 1, name: "score", type: "int64" }],
        },
      });
    if (action === "profile")
      return route.fulfill({
        json: { ...address, state: "ready", rows: 5000, columns: [] },
      });
    return route.fulfill({
      json: {
        ...address,
        next_offset: null,
        rows: [{ row_idx: 0, row: { score: "3" } }],
      },
    });
  });
  await page.goto(`/team/project/datasets/${oid}`);
  await page
    .getByRole("link", { name: "Sort score descending in SQL" })
    .click();
  const panel = page.getByRole("region", { name: "SQL workbench" });
  await expect(panel.getByRole("textbox", { name: "Server SQL" })).toHaveValue(
    'SELECT * FROM data ORDER BY "score" DESC LIMIT 100',
  );
  const copy = panel.getByRole("button", { name: "Copy view" });
  const run = (await panel
    .getByRole("button", { name: "Run on server" })
    .boundingBox())!;
  expect(
    (await copy.boundingBox())!.y - run.y - run.height,
  ).toBeGreaterThanOrEqual(8);
  await copy.click();
  const link = await page.evaluate(() => navigator.clipboard.readText());
  expect(new URL(link).searchParams.get("engine")).toBe("server");
  await page.goto(link);
  await expect(panel.getByText(/Review the shared SQL draft/)).toBeVisible();
  expect(scans).toBe(0);
  await panel.getByRole("button", { name: "Run on server" }).click();
  await expect(
    panel.getByRole("cell", { name: "12", exact: true }),
  ).toBeVisible();
  expect(scans).toBe(1);
});

test("Data Studio preserves adjacent 64-bit IDs through Rows, clipboard, inspection and Python", async ({
  page,
  context,
}) => {
  test.setTimeout(75000);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const address = { commit: oid, config: "default", split: "train" };
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const path = new URL(route.request().url()).pathname;
    if (path.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [{ ...address, files: ["train.jsonl"], viewer: true }],
        },
      });
    const ready = { ...address, state: "ready", rows: 2 };
    if (path.endsWith("/index")) return route.fulfill({ json: ready });
    if (path.endsWith("/profile"))
      return route.fulfill({ json: { ...ready, columns: [] } });
    expect(path.endsWith("/rows")).toBe(true);
    // Send literal tokens. Serializing a JS number here would round the fixture.
    return route.fulfill({
      contentType: "application/json",
      body:
        '{"commit":"' +
        oid +
        '","config":"default","split":"train","next_offset":null,"rows":[{"row_idx":0,"row":{"id":9007199254740992}},{"row_idx":1,"row":{"id":9007199254740993,"meta":{"ref":-9223372036854775808}}}]}',
    });
  });
  await page.goto("/team/project/datasets/main");
  const grid = page.getByRole("table", { name: "Dataset rows" });
  await expect(
    grid.getByRole("cell", { name: "9007199254740992", exact: true }),
  ).toHaveCount(1);
  const second = grid.getByRole("cell", {
    name: "9007199254740993",
    exact: true,
  });
  await second.press("Enter");
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("9007199254740993");
  await grid.getByRole("button", { name: "Inspect row 2" }).click();
  const json = page.getByLabel("Row JSON");
  await expect(json).toContainText('"id": 9007199254740993');
  await expect(json).toContainText('"ref": -9223372036854775808');
  await page.goto("/team/project/datasets/main?panel=python");
  const workbench = page.getByRole("region", { name: "Python workbench" });
  await workbench
    .getByRole("textbox", { name: "Python code" })
    .fill('print(rows[1]["id"] - rows[0]["id"], rows[1]["meta"]["ref"])');
  await workbench
    .getByRole("button", { name: "Run Python", exact: true })
    .click();
  await expect(workbench.getByLabel("Python console")).toHaveText(
    "1 -9223372036854775808",
    { timeout: 45000 },
  );
});

test("Data Studio decodes class names and sends numeric filters at the selected commit", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const address = { commit: oid, config: "default", split: "train" };
  const items = [0, 1, -1, 3, null].map((label, row_idx) => ({
    row_idx,
    row: { label, details: { score: row_idx } },
  }));
  const filters: string[] = [];
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    expect(searchParams.get("rev")).toBe(oid);
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          definition: "readme",
          tags: [
            "format:csv",
            "modality:text",
            "language:en",
            "license:mit",
            "task_categories:text-classification",
            "size_categories:n<1K",
          ],
          splits: [{ ...address, files: ["train.csv"], viewer: true }],
        },
      });
    const ready = { ...address, state: "ready", rows: items.length };
    if (pathname.endsWith("/index")) return route.fulfill({ json: ready });
    if (pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...ready,
          class_names: { label: ["Negative", "Positive"] },
          columns: [],
        },
      });
    const filtered = pathname.endsWith("/filter");
    if (filtered) {
      expect(searchParams.get("column")).toBe("label");
      expect(searchParams.get("op")).toBe("eq");
      filters.push(String(searchParams.get("value")));
    }
    return route.fulfill({
      json: {
        ...address,
        next_offset: null,
        rows: filtered
          ? items.filter(
              ({ row }) => String(row.label) === searchParams.get("value"),
            )
          : items,
      },
    });
  });
  await page.goto("/team/project/datasets/main");
  const grid = page.getByRole("table", { name: "Dataset rows" });
  const positive = grid.getByRole("cell", {
    name: "Positive · 1",
    exact: true,
  });
  await expect(positive).toBeVisible();
  await expect(
    grid.getByRole("cell", { name: "Unlabeled · -1" }),
  ).toBeVisible();
  await expect(
    grid.getByRole("cell", { name: "3", exact: true }),
  ).toBeVisible();
  await expect(
    grid.getByRole("cell", { name: "NULL", exact: true }),
  ).toBeVisible();
  await page.setViewportSize({ width: 390, height: 844 });
  await expect(positive).toBeInViewport({ ratio: 1 });
  const overview = page.getByRole("region", { name: "Dataset overview" });
  await overview.getByRole("button", { name: /configuration/ }).click();
  await expect(overview.getByText("License · mit")).toBeVisible();
  await overview.getByRole("button", { name: /configuration/ }).click();
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  await expectNoAccessibilityViolations(page);
  await positive.press("Enter");
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toBe("1");
  await grid
    .getByRole("combobox", { name: "Filter label by class" })
    .press("Enter");
  await page
    .getByRole("option", { name: "Negative", exact: true })
    .press("Enter");
  await expect(positive).toHaveCount(0);
  await expect(grid.getByRole("cell", { name: "Negative · 0" })).toBeVisible();
  expect(filters).toEqual(["0"]);
  await grid
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click();
  const row = page.getByRole("dialog", { name: "Row 1" });
  await expect(row.getByLabel("Row JSON")).toContainText('"label": 0');
  const details = row.getByRole("button", { name: "1 field", exact: true });
  await details.click();
  await expect(details).toHaveAttribute("aria-expanded", "true");
  await expect(row.getByText('{ "score": 0 }', { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Remove condition 1" }).click();
  await expect(positive).toBeVisible();
});

test("Data Studio reviews staged JSONL changes across rows in one pinned branch command", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const source =
    '{"label":0,"id":9007199254740993}\r\n \r\n{ "label": 1, "id":9007199254740995 }\r\n';
  const split = { config: "default", split: "train", commit: oid };
  let previews = 0;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          definition: "layout",
          splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (url.pathname.endsWith("/profile") || url.pathname.endsWith("/index"))
      return route.fulfill({
        json: {
          ...split,
          state: "ready",
          rows: 2,
          class_names: { label: ["cat", "dog"] },
          columns: [
            {
              name: "label",
              types: { number: 2 },
              absent: 0,
              nulls: 0,
              categories: [],
              numeric: null,
            },
          ],
        },
      });
    return route.fulfill({
      json: {
        ...split,
        next_offset: null,
        rows: [
          { row_idx: 1, row: { label: 1 } },
          { row_idx: 0, row: { label: 0 } },
        ],
      },
    });
  });
  await page.route("**/api/repos/team/project/file-preview?*", (route) => {
    previews++;
    return route.fulfill({
      json: {
        oid: pathOid,
        commit: oid,
        mode: "100644",
        size: source.length,
        classification: "OrdinaryGit",
        preview: { state: "inline", text: source },
      },
    });
  });
  let commits = 0;
  await page.route("**/api/repos/team/project/contents*", (route) => {
    commits++;
    expect(route.request().method()).toBe("PATCH");
    const body = route.request().postDataJSON();
    expect(body).toMatchObject({
      branch: "refs/heads/main",
      expected_head: oid,
      expected_blob: pathOid,
      path_hex: pathHex("train.jsonl"),
      new_branch: "data/fixes",
      content:
        '{"label":1,"id":9007199254740993}\r\n \r\n{ "label": 0, "id":9007199254740995 }\r\n',
    });
    return route.fulfill({
      json: {
        repository_id: route.request().headers()["x-crab-repository-id"],
        request_id: body.request_id,
        commit: addedPathOid,
        branch: "refs/heads/data/fixes",
        path_hex: body.path_hex,
      },
    });
  });
  await page.goto("/team/project/datasets/main");
  await page
    .getByRole("button", { name: "Inspect row 2", exact: true })
    .click();
  await page
    .getByRole("button", { name: "Edit a cell on a new branch" })
    .click();
  const value = page.getByLabel("JSON value");
  const stage = page.getByRole("button", { name: "Stage change", exact: true });
  const commit = page.getByRole("button", { name: "Commit and review" });
  await value.fill("3");
  await stage.click();
  await expect(page.getByText(/Choose a declared class ID/)).toBeVisible();
  await value.fill("0");
  await stage.click();
  const review = page.getByRole("region", { name: "Staged changes" });
  await expect(review.locator("del")).toHaveText(["Before 1"]);
  await expect(review.locator("ins")).toHaveText(["After 0"]);
  await page.getByRole("button", { name: "Next row", exact: true }).click();
  await expect(value).toHaveValue("0");
  await page.getByLabel("New branch", { exact: true }).fill("data/fixes");
  await value.fill("1");
  await expect(commit).toBeDisabled();
  await stage.click();
  await review.getByRole("button", { name: "Remove row 1 label" }).click();
  await expect(value).toHaveValue("0");
  await value.fill("1");
  await stage.click();
  await expect(review.getByText("2 staged")).toBeVisible();
  await expect(review.locator("ins")).toHaveText(["After 0", "After 1"]);
  expect({ commits, previews }).toEqual({ commits: 0, previews: 1 });
  await commit.click();
  await expect(page).toHaveURL(/\/compare\/main\.\.\.data%2Ffixes/);
  expect(commits).toBe(1);
});

test("Data Studio compares commits, previews pinned media and proposes a JSONL cell change", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const row = {
    label: "good",
    photo: "img.png",
    messages: [{ role: "assistant", content: "Hello" }],
    trace: [{ name: "lookup", status: "ok" }],
  };
  const text = JSON.stringify(row) + "\r\n";
  const split = { config: "default", split: "train" };
  await page.route("**/api/repos/team/project/refs*", (route) =>
    route.fulfill({
      json: {
        head: { name: "refs/heads/main", oid },
        refs: [
          { name: "refs/heads/main", oid },
          { name: "refs/heads/previous", oid: pathParent },
        ],
        generation: 1,
      },
    }),
  );
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const commit = url.searchParams.get("rev");
    const address = { commit, ...split };
    switch (url.pathname.split("/").at(-1)) {
      case "splits":
        return route.fulfill({
          json: {
            commit,
            definition: "layout",
            splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
          },
        });
      case "profile":
        return route.fulfill({
          json: {
            ...address,
            state: "ready",
            rows: 1,
            columns: [
              {
                name: "label",
                types: commit === oid ? { text: 1 } : { number: 1 },
                absent: 0,
                nulls: 0,
                categories: commit === oid ? [{ value: "good", count: 1 }] : [],
                numeric: null,
              },
            ],
          },
        });
      case "index":
        return route.fulfill({ json: { ...address, state: "ready", rows: 1 } });
      default:
        return route.fulfill({
          json: { ...address, next_offset: null, rows: [{ row_idx: 0, row }] },
        });
    }
  });
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
    "base64",
  );
  await page.route("**/api/repos/team/project/file-preview?*", (route) =>
    route.fulfill({
      json: {
        oid: pathOid,
        commit: oid,
        mode: "100644",
        size: png.length,
        classification: "OrdinaryGit",
        preview: { state: "inline", text },
      },
    }),
  );
  let imageReads = 0;
  await page.route("**/api/repos/team/project/blob?*", (route) => {
    imageReads++;
    const params = new URL(route.request().url()).searchParams;
    expect(params.get("rev")).toBe(oid);
    expect(params.get("path_hex")).toBe(pathHex("img.png"));
    return route.fulfill({
      contentType: "application/octet-stream",
      body: png,
    });
  });
  await page.route("**/api/repos/team/project/contents*", (route) => {
    expect(route.request().method()).toBe("PATCH");
    expect(route.request().postDataJSON()).toMatchObject({
      expected_head: oid,
      expected_blob: pathOid,
      path_hex: pathHex("train.jsonl"),
      new_branch: "data/fix",
      content: text.replace("good", "better"),
    });
    return route.fulfill({
      status: 409,
      json: { error: { message: "Branch already exists" } },
    });
  });
  await page.goto("/team/project/datasets/main");
  const grid = page.getByRole("table", { name: "Dataset rows" });
  const image = grid.getByRole("button", { name: "Show image · img.png" });
  await expect(image).toBeVisible();
  await expect(grid.getByText("1 message · Hello")).toBeVisible();
  expect(imageReads).toBe(0);
  await image.press("Enter");
  await expect(grid.getByRole("img", { name: "img.png" })).toBeVisible();
  expect(imageReads).toBe(1);
  await image.press("Enter");
  await expect(grid.getByRole("img")).toHaveCount(0);
  await page.getByText("Lineage, quality and releases").click();
  await page.getByRole("combobox", { name: "Compare with revision" }).click();
  await page
    .getByRole("option", { name: "Compare with previous", exact: true })
    .click();
  await expect(page.getByText("Type changed")).toBeVisible();
  await page.getByRole("button", { name: "Copy training reference" }).click();
  expect(
    JSON.parse(await page.evaluate(() => navigator.clipboard.readText())),
  ).toMatchObject({ commit: oid, ...split, files: ["train.jsonl"] });
  await page
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click();
  await expect(page.getByLabel("messages timeline")).toContainText("Hello");
  await expect(page.getByLabel("trace timeline")).toContainText("lookup");
  await page.getByText("Preview image").click();
  await expect(page.getByRole("img", { name: "img.png" })).toBeVisible();
  await page
    .getByRole("button", { name: "Edit a cell on a new branch" })
    .click();
  const field = page.getByRole("combobox", { name: "Field", exact: true });
  await field.press("Enter");
  await expect(
    page.getByRole("option", { name: "photo", exact: true }),
  ).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(field).toBeFocused();
  await expect(field).toHaveText("label");
  await page.getByLabel("JSON value").fill('"better"');
  await page.getByLabel("New branch", { exact: true }).fill("data/fix");
  await page.getByRole("button", { name: "Commit and review" }).click();
  await expect(
    page.getByText("Branch already exists", { exact: false }).first(),
  ).toBeVisible();
  await page.getByRole("button", { name: "Draft dataset release tag" }).click();
  await expect(
    page.getByRole("heading", { name: "New release" }),
  ).toBeVisible();
  await expect(
    page.locator('input[value="Dataset default / train"]'),
  ).toBeVisible();
});

test("Data Studio gallery limits thumbnails, opens pinned media and restores saved column settings", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const png = Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
    "base64",
  );
  const rows = Array.from({ length: 7 }, (_, i) => ({
    row_idx: i,
    row: {
      photo: "photo" + i + ".png",
      label: i % 2,
      details: { nested: { note: "see me" } },
      messages: [
        {
          role: "user",
          content: [
            { type: "text", text: "Look here" },
            { type: "image", path: "photo0.png" },
          ],
        },
      ],
      remote: "https://example.org/skip.png",
    },
  }));
  await routePreviewFiles(
    page,
    Object.fromEntries(
      rows.map(({ row }, i) => [
        row.photo,
        { text: null, bytes: png, size: i === 4 ? 3145728 : png.length },
      ]),
    ),
  );
  const previews: string[] = [],
    blobs: string[] = [];
  page.on("request", (r) => {
    const url = new URL(r.url());
    if (url.hostname === "example.org")
      throw new Error("Remote image requested");
    if (
      !url.pathname.endsWith("/file-preview") &&
      !url.pathname.endsWith("/blob")
    )
      return;
    expect(url.searchParams.get("rev")).toBe(oid);
    (url.pathname.endsWith("/file-preview") ? previews : blobs).push(
      url.searchParams.get("path_hex")!,
    );
  });
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname } = new URL(route.request().url());
    const split = { config: "default", split: "train" };
    const ready = { commit: oid, ...split, state: "ready", rows: rows.length };
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...split, files: ["train.jsonl"], viewer: true }],
        },
      });
    if (pathname.endsWith("/index")) return route.fulfill({ json: ready });
    if (pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...ready,
          columns: [],
          class_names: { label: ["Apple", "Pear"] },
        },
      });
    return route.fulfill({ json: { ...ready, next_offset: null, rows } });
  });
  await page.goto("/team/project/datasets/main");
  const studio = page.getByRole("region", { name: "Data Studio" });
  const grid = studio.getByRole("table", { name: "Dataset rows" });
  await grid
    .getByRole("separator", { name: "Resize label" })
    .press("ArrowRight");
  const width = await grid
    .getByRole("separator", { name: "Resize label" })
    .getAttribute("aria-valuenow");
  await studio.getByRole("button", { name: "Grid settings" }).click();
  await page.getByRole("checkbox", { name: "remote", exact: true }).uncheck();
  await page.getByRole("checkbox", { name: "Compact rows" }).check();
  await page.getByRole("button", { name: "Pin label", exact: true }).click();
  await page.getByRole("button", { name: "Save layout" }).click();
  await page.reload();
  await expect(grid).toHaveClass(/compact-grid/);
  await expect(
    grid.getByRole("separator", { name: "Resize label" }),
  ).toHaveAttribute("aria-valuenow", width!);
  await expect(grid.getByRole("columnheader").nth(1)).toContainText("label");
  await expect(
    grid.getByRole("separator", { name: "Resize remote" }),
  ).toHaveCount(0);
  await grid
    .getByRole("button", { name: /Class distribution for label/ })
    .click();
  await expect(
    grid.getByRole("button", { name: /Apple · ID 0 · 4 rows/ }),
  ).toBeVisible();
  expect(previews).toHaveLength(0);
  await page.setViewportSize({ width: 390, height: 844 });
  await studio.getByRole("button", { name: "Gallery", exact: true }).click();
  const gallery = studio.getByRole("region", { name: "Media gallery" });
  await expect(gallery.getByRole("img")).toHaveCount(5);
  expect(previews).toHaveLength(6);
  expect(blobs).toHaveLength(5);
  expect(blobs).not.toContain(pathHex("photo4.png"));
  await expectNoAccessibilityViolations(page);
  await gallery
    .getByRole("button", { name: "Open image photo0.png from row 1" })
    .click();
  const modal = page.getByRole("dialog", { name: "photo0.png" });
  await expect(
    modal.getByRole("img", { name: "Preview of photo0.png" }),
  ).toBeVisible();
  await modal.getByRole("slider", { name: "Image zoom" }).press("ArrowRight");
  await expect(modal.getByText("125%")).toBeVisible();
  await modal.getByRole("button", { name: "Next", exact: true }).click();
  await page
    .getByRole("dialog", { name: "photo1.png" })
    .getByRole("button", { name: "Copy row link" })
    .click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toContain(oid + "?");
  expect(
    new URL(
      await page.evaluate(() => navigator.clipboard.readText()),
    ).searchParams.get("row"),
  ).toBe("2");
  await page.keyboard.press("Escape");
  await expect(
    gallery.getByRole("button", { name: "Open image photo0.png from row 1" }),
  ).toBeFocused();
  await gallery.getByRole("button", { name: "Next media" }).click();
  await expect(gallery.getByRole("img", { name: "photo6.png" })).toBeVisible();
  await studio.getByRole("button", { name: "Table", exact: true }).click();
  await grid
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click();
  const inspector = page.getByRole("dialog", { name: "Row 1" });
  await expect(inspector.getByLabel("messages timeline")).toContainText(
    "Look here",
  );
  await inspector
    .getByRole("button", { name: "Show image · photo0.png" })
    .click();
  await expect(
    inspector.getByRole("img", { name: "photo0.png" }),
  ).toBeVisible();
  await inspector.getByRole("button", { name: "1 field", exact: true }).click();
  await inspector.getByRole("button", { name: "Explore nested" }).click();
  await expect(inspector.getByText("/nested", { exact: true })).toBeVisible();
  await inspector.getByRole("button", { name: "Up one level" }).click();
  await expect(
    inspector.getByRole("button", { name: "Explore nested" }),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await studio.getByRole("button", { name: "Grid settings" }).click();
  await page.getByRole("button", { name: "Reset layout" }).click();
  await page.reload();
  await expect(
    grid.getByRole("separator", { name: "Resize remote" }),
  ).toHaveCount(1);
  await expect(grid).not.toHaveClass(/compact-grid/);
});

test("Data Studio plays repository audio and video after switching splits on mobile", async ({
  page,
}) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const webm = await readFile("../desktop/tests/fixtures/media/seek.webm");
  await routePreviewFiles(page, {
    "clip.webm": { text: null, bytes: webm, storage: "LfsPointer" },
    "sample.wav": { text: null, bytes: sampleWav(), storage: "CrabPointer" },
  });
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    const config = "default";
    const split = url.searchParams.get("split");
    if (url.pathname.endsWith("splits"))
      return route.fulfill({
        json: {
          commit: oid,
          definition: "layout",
          splits: ["train", "test"].map((split) => ({
            config,
            split,
            files: [split + ".jsonl"],
            viewer: true,
          })),
        },
      });
    const address = { commit: oid, split, config };
    if (url.pathname.endsWith("index"))
      return route.fulfill({ json: { ...address, state: "ready", rows: 1 } });
    if (url.pathname.endsWith("profile"))
      return route.fulfill({
        json: { ...address, state: "ready", rows: 1, columns: [] },
      });
    const row = {
      split,
      video: { path: "clip.webm" },
      audio: "sample.wav",
      remote: "https://example.org/private.wav",
    };
    return route.fulfill({
      json: { ...address, next_offset: null, rows: [{ row_idx: 0, row }] },
    });
  });
  await page.goto("/team/project/datasets/main");
  const studio = page.getByRole("region", { name: "Data Studio" });
  await expect(
    studio.getByRole("cell", { name: "train", exact: true }),
  ).toBeVisible();
  await studio.getByRole("combobox", { name: "Split", exact: true }).click();
  await page.getByRole("option", { name: "test", exact: true }).click();
  await expect(
    studio.getByRole("cell", { name: "test", exact: true }),
  ).toBeVisible();
  await expect(studio.getByText("Lineage, quality and releases")).toHaveCount(
    1,
  );
  await studio
    .getByRole("button", { name: "Inspect row 1", exact: true })
    .click();
  for (const [kind, name] of [
    ["audio", "Audio preview of sample.wav"],
    ["video", "Video preview of clip.webm"],
  ]) {
    await studio.getByText("Preview " + kind, { exact: true }).click();
    const player = studio.getByRole("region", { name });
    if (kind === "audio")
      await expect(
        player.getByRole("slider", { name: "Seek on waveform" }),
      ).toBeVisible();
    await player.getByRole("button", { name: "Play", exact: true }).click();
    await expect
      .poll(() =>
        player.locator(kind).evaluate((el: HTMLMediaElement) => el.currentTime),
      )
      .toBeGreaterThan(0);
    await player.getByRole("button", { name: "Pause", exact: true }).click();
  }
});

test("native Actions keeps filters when paging through sparse workflow history", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/build.yaml";
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: {
        commit: oid,
        workflows: [{ path, diagnostic: null }],
        dispatch_forms: {},
      },
    }),
  );
  await page.route(base + "/runs?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const match =
      params.get("workflow") === path &&
      params.get("branch") === "feat/ui" &&
      params.get("status") === "failure" &&
      params.get("event") === "push" &&
      params.get("q") === "abc123";
    return route.fulfill({
      json: {
        runs:
          match && params.get("before") === id
            ? [
                {
                  id: "01941d40-a8b2-74ee-b639-8d0671d97035",
                  path,
                  trigger: "push",
                  reference: "refs/heads/feat/ui",
                  commit: "abc123" + oid.slice(6),
                  queued_ms: 1000,
                  finished_ms: 66000,
                  status: "failure",
                  execution_enabled: true,
                },
              ]
            : [],
        next: match && !params.has("before") ? id : null,
      },
    });
  });
  await page.goto("/team/project/actions");
  await page.getByRole("button", { name: "build.yaml", exact: true }).click();
  await page.getByLabel("Filter by event").click();
  await page.getByRole("menuitemradio", { name: "Push", exact: true }).click();
  await page.getByLabel("Filter by status").click();
  await page
    .getByRole("menuitemradio", { name: "Failure", exact: true })
    .click();
  await page.getByLabel("Filter by branch").fill("feat/ui");
  await page.getByLabel("Search workflow runs").fill("abc123");
  await page.getByRole("button", { name: "Filter", exact: true }).click();
  await page.getByRole("link", { name: /Older runs/ }).click();
  await expect(page.getByText("1m 5s")).toBeVisible();
  await page.reload();
  await expect(page.getByLabel("Filter by branch")).toHaveValue("feat/ui");
  const filtered = page.url();
  const commit = "abc123" + oid.slice(6);
  const run = "01941d40-a8b2-74ee-b639-8d0671d97035";
  await page.route(base + "/runs/" + run + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run, attempt: 1 },
          path,
          commit,
          reference: "refs/heads/feat/ui",
          queued_ms: 1000,
        },
        status: "failure",
        jobs: [],
        execution_enabled: true,
      },
    }),
  );
  const options = page.getByRole("button", { name: "Run options" });
  const row = page.getByRole("link", { name: /abc123aa/ });
  const title = row.getByText("build.yaml");
  await row.hover();
  await expect(row).toHaveCSS("text-decoration-line", "none");
  await expect(title).toHaveCSS("text-decoration-line", "underline");
  await options.hover();
  await expect(title).toHaveCSS("text-decoration-line", "none");
  await page.getByRole("button", { name: "Clear filters" }).press("Tab");
  await expect(row).toBeFocused();
  await expect(row).toHaveCSS("outline-style", "solid");
  await expect(title).toHaveCSS("text-decoration-line", "underline");
  await options.click();
  await expect(options).toHaveAttribute("aria-expanded", "true");
  await expect(
    page.getByRole("heading", { name: "Actions", exact: true }),
  ).toBeVisible();
  await expect(
    page.getByRole("menuitem", { name: "View workflow file" }),
  ).toHaveAttribute("href", "/team/project/blob/" + commit + "/" + path);
  await expect(
    page.getByRole("menuitem", { name: "View commit" }),
  ).toHaveAttribute("href", "/team/project/commit/" + commit);
  await page.keyboard.press("Escape");
  await expect(options).toBeFocused();
  await page.getByText("abc123aa").click();
  await expect(page.getByText("Attempt 1", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "All workflow runs" }).click();
  await expect(page).toHaveURL(filtered);
  await page
    .getByRole("button", { name: "Remove branch filter: feat/ui" })
    .click();
  await expect(page.getByLabel("Filter by branch")).toHaveValue("");
  const remaining = new URL(page.url()).searchParams;
  expect(remaining.has("before")).toBe(false);
  expect(remaining.has("branch")).toBe(false);
  expect(Object.fromEntries(remaining)).toMatchObject({
    workflow: path,
    q: "abc123",
    status: "failure",
    event: "push",
  });
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(page).toHaveURL("/team/project/actions");
});

test("native Actions re-runs failures and navigates original logs through the job graph", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const base = "**/api/repos/team/project/actions/runs/" + id;
  let attempt = 1;
  const calls: string[] = [];
  await page.route(base + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          path: ".github/workflows/build.yaml",
          reference: "refs/heads/main",
          commit: oid,
          key: { run: id, attempt },
          queued_ms: Date.now(),
          source_expires_ms: Date.now() + 60000,
          push: { previous: null },
        },
        status: attempt === 1 ? "failure" : "queued",
        revision: {
          title: "Fix branch selection",
          author: "Jo Example",
          job_lines: [4, 14, 21],
        },
        actor: {
          profile: { name: "Lee Parker", handle: "lee" },
          rgb: "AAEC".repeat(1600),
        },
        timings:
          attempt === 1 ? { 0: { started_ms: 1000, finished_ms: 19000 } } : {},
        execution_enabled: true,
        source: "retained",
        reused_jobs: attempt === 2 ? { build: 1 } : {},
        jobs: [
          { id: "build", state: "success", runner: "ubuntu-latest", needs: [] },
          {
            id: "test",
            state: attempt === 1 ? "failure" : "queued",
            workflow: ".github/workflows/reused.yml",
            runner: "ubuntu-latest",
            needs: ["build"],
          },
          {
            id: "deploy",
            state: attempt === 1 ? "skipped" : "blocked",
            runner: "ubuntu-latest",
            needs: ["test"],
          },
        ],
      },
    }),
  );
  await page.route(base + "/rerun?*", (route) => {
    expect(route.request().postDataJSON()).toEqual({
      expected_attempt: 1,
      submission_id: expect.any(String),
      failed_only: true,
    });
    attempt = 2;
    return route.fulfill({
      status: 202,
      json: {
        run: {
          key: {
            repository: "00000000-0000-4000-8000-000000000099",
            run: id,
            attempt,
          },
        },
      },
    });
  });
  await page.route(base + "/jobs/*/logs?*", (route) => {
    const url = new URL(route.request().url());
    const job = url.pathname.split("/").at(-2);
    const cursor = Number(url.searchParams.get("cursor"));
    const text =
      job +
      " attempt " +
      url.searchParams.get("attempt") +
      " step " +
      (cursor + 1);
    calls.push(text);
    return route.fulfill({
      json: {
        cursor,
        next: cursor + 1,
        complete: true,
        eof: cursor === 1,
        labels: ["Install dependencies", "Run tests"],
        annotations:
          job === "test" && attempt === 1
            ? {
                "::error file=src/test.ts,line=41,col=3::Unexpected return value": 1,
              }
            : {},
        failures: job === "test" && attempt === 1 ? { 1: [1, 1] } : {},
        steps: [
          [0, 0],
          [1, 1],
        ],
        step: {
          index: cursor,
          recorded_ms: 1000,
          part: 0,
          partial: false,
          stdout: {
            lines: [text, "[redacted]"],
            times_ms: cursor === 1 ? [1023, 1426] : undefined,
          },
          stderr: { lines: [] },
          exit: job === "test" && attempt === 1 && cursor === 1 ? 1 : 0,
        },
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await expect(page.getByText("build attempt 1 step 1")).toBeVisible();
  const sidebar = page.getByRole("complementary", { name: "Run navigation" });
  const toggleSidebar = sidebar.getByRole("button", {
    name: /^(Expand|Collapse) sidebar$/,
  });
  await page.setViewportSize({ width: 1280, height: 650 });
  for (const scroll of [0, 300, Number.MAX_SAFE_INTEGER]) {
    await page.evaluate((y) => window.scrollTo(0, y), scroll);
    await expect
      .poll(() =>
        toggleSidebar.evaluate((button) => {
          const bottom = button
            .closest("aside")!
            .getBoundingClientRect().bottom;
          return Math.round(
            Math.min(innerHeight, bottom) -
              button.getBoundingClientRect().bottom,
          );
        }),
      )
      .toBe(16);
    await expect(toggleSidebar).toBeInViewport({ ratio: 1 });
    await expect(
      sidebar.getByRole("button", { name: "Summary" }),
    ).toBeInViewport();
    await expect
      .poll(() =>
        sidebar.evaluate((aside) =>
          Math.round(
            aside.parentElement!.getBoundingClientRect().bottom -
              aside.getBoundingClientRect().bottom,
          ),
        ),
      )
      .toBe(0);
  }
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.setViewportSize({ width: 1280, height: 720 });
  await expect(
    page.getByRole("heading", { name: "Fix branch selection" }),
  ).toBeVisible();
  await expect(page.getByText("Jo Example")).toBeVisible();
  await expect(
    page.getByRole("img", { name: "Lee Parker profile photo" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: ".github/workflows/reused.yml:14" }),
  ).toHaveAttribute(
    "href",
    "/team/project/blob/" + oid + "/.github/workflows/reused.yml#L14",
  );
  await expect(page.getByText("Recorded 00:00:01 UTC")).toBeVisible();
  await expect(page.getByRole("region", { name: "Run summary" })).toContainText(
    "1 / 3",
  );
  await expect(
    page.getByRole("navigation", { name: "Job dependencies" }),
  ).toContainText("18s");
  await page.getByRole("button", { name: "Zoom in" }).click();
  await expect(page.getByRole("button", { name: "Reset zoom" })).toHaveText(
    "125%",
  );
  await page.getByRole("button", { name: "Reset zoom" }).click();
  await expect(page.getByRole("button", { name: "Reset zoom" })).toHaveText(
    "100%",
  );
  await page
    .getByRole("region", { name: "Annotations" })
    .getByRole("button", { name: "View logs" })
    .click();
  await page.getByRole("button", { name: "Jump to failure" }).click();
  await expect(page.getByText("Process exited with code 1.")).toBeVisible();
  await expect(page.getByText("00:00:01.023")).toBeVisible();
  await expect(page.getByText("00:00:01.426")).toBeVisible();
  const toggle = page.getByRole("button", { name: "Show line timestamps" });
  await toggle.click();
  await expect(page.getByText("00:00:01.426")).toBeHidden();
  await toggle.click();
  await expect(page.getByText("00:00:01.426")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "src/test.ts:41:3" }),
  ).toHaveAttribute("href", "/team/project/blob/" + oid + "/src/test.ts#L41");
  await expect(page.getByText("Run tests", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Re-run failed jobs" }).click();
  await expect(page.getByText("Reused from attempt 1")).toBeVisible();
  const graph = page.getByRole("navigation", { name: "Job dependencies" });
  await graph.getByRole("button", { name: "test", exact: true }).click();
  await expect(graph.locator(":scope > div > svg path").first()).not.toHaveCSS(
    "stroke",
    "none",
  );
  await expect(page.getByText("test attempt 2 step 1")).toBeVisible();
  const step = page.getByRole("button", { name: /Step 1/ });
  await step.click();
  await expect(page.getByText("test attempt 2 step 1")).toBeHidden();
  await page.getByRole("button", { name: /Step 2/ }).click();
  await expect(page.getByText("test attempt 2 step 2")).toBeVisible();
  const findLine = page.getByLabel("Search this log page");
  await findLine.fill("[REDACTED]");
  await expect(page.locator("pre mark")).toHaveText("[redacted]");
  await findLine.fill("e");
  await expect(
    page.getByRole("status").filter({ hasText: "1 / 2" }),
  ).toBeVisible();
  await findLine.press("Enter");
  await expect(
    page.getByRole("status").filter({ hasText: "2 / 2" }),
  ).toBeVisible();
  await findLine.press("Shift+Enter");
  await expect(
    page.getByRole("status").filter({ hasText: "1 / 2" }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Wrap lines" }).click();
  await page.getByLabel("Search this log page").fill("attempt");
  await expect(page.getByText("[redacted]")).toBeHidden();
  await page.getByRole("button", { name: "Collapse sidebar" }).click();
  await expect(page.getByLabel("Search this log page")).toHaveValue("attempt");
  await page.getByRole("button", { name: "Focus job" }).click();
  await expect(graph).toBeHidden();
  await expect(
    page.getByRole("navigation", { name: "Run navigation" }),
  ).toBeHidden();
  await page.getByRole("button", { name: "Show summary" }).click();
  await page.getByRole("button", { name: "Expand sidebar" }).click();
  await expect(page.getByLabel("Search this log page")).toHaveValue("attempt");
  await graph.getByRole("button", { name: "build", exact: true }).click();
  await expect(page.getByText("build attempt 1 step 1")).toBeVisible();
  await expect(
    page.getByRole("button", { name: "Wrap lines" }),
  ).toHaveAttribute("aria-pressed", "false");
  expect(calls).not.toContain("build attempt 2 step 1");
  await page.setViewportSize({ width: 320, height: 760 });
  await page.getByRole("button", { name: "Fit graph" }).click();
  await expect(page.getByRole("button", { name: "Reset zoom" })).not.toHaveText(
    "100%",
  );
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(
    320,
  );
});

test("native Actions shares a log line pinned to the viewed attempt and reads its original output after a rerun", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const base = "**/api/repos/team/project/actions/runs/" + id;
  const job = "test suite[0]";
  let latest = 2;
  await page.route(base + "?*", (route) => {
    const attempt = Number(
      new URL(route.request().url()).searchParams.get("attempt") ?? latest,
    );
    return route.fulfill({
      json: {
        run: {
          key: { run: id, attempt },
          commit: oid,
          reference: "refs/heads/main",
          path: ".github/workflows/build.yaml",
          queued_ms: 1000,
        },
        status: "success",
        execution_enabled: true,
        jobs: [
          { id: job, runner: "ubuntu-latest", state: "success", needs: [] },
        ],
        reused_jobs: { [job]: 1 },
      },
    });
  });
  await page.route(base + "/jobs/*/logs?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const cursor = Number(params.get("cursor"));
    return route.fulfill({
      json: {
        cursor,
        next: cursor + 1,
        complete: true,
        eof: cursor === 1,
        step: {
          index: 0,
          part: cursor,
          stdout: {
            lines: [
              "first",
              "attempt " + params.get("attempt") + " page " + (cursor + 1),
            ],
          },
          stderr: { lines: [] },
          exit: 0,
        },
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id + "?q=private");
  await page.getByRole("button", { name: "Next", exact: true }).click();
  await expect(page.getByText("attempt 1 page 2")).toBeVisible();
  const line = page.getByRole("link", { name: "Link to line 2", exact: true });
  await line.click();
  await expect(line).toHaveAttribute("aria-current", "location");
  await expect(
    page.getByRole("link", { name: "All workflow runs" }),
  ).toHaveAttribute("href", "/team/project/actions?q=private");
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.getByRole("button", { name: "Copy line link" }).click();
  await expect(
    page.getByRole("status").filter({ hasText: "Line link copied" }),
  ).toBeVisible();
  const link = await page.evaluate(() => navigator.clipboard.readText());
  const url = new URL(link);
  expect(Object.fromEntries(url.searchParams)).toEqual({
    attempt: "2",
    job,
    cursor: "1",
  });
  expect(url.hash).toBe("#L2");
  latest = 3;
  await page.goto(link);
  await page.reload();
  await expect(page.getByText("Attempt 2", { exact: true })).toBeVisible();
  await expect(page.getByText("attempt 1 page 2")).toBeVisible();
  await expect(line).toBeFocused();
  await page.getByRole("button", { name: "Latest attempt" }).click();
  await expect(page.getByText("Attempt 3", { exact: true })).toBeVisible();
});

test("native Actions dispatch uses the selected branch definition and pins its revision on retry", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/build.yml";
  const ref = "refs/heads/release/candidate";
  const tip = "b".repeat(40);
  const head = { name: "refs/heads/main", oid };
  await page.route("**/api/repos/team/project/refs?*", (route) =>
    route.fulfill({
      json: {
        head,
        refs: [
          head,
          { name: ref, oid: tip },
          { name: "refs/tags/v1", oid: tip },
        ],
      },
    }),
  );
  await page.route(base + "/workflows?*", (route) => {
    const selected =
      new URL(route.request().url()).searchParams.get("ref") === ref;
    return route.fulfill({
      json: {
        commit: selected ? tip : oid,
        workflows: [{ path, diagnostic: null }],
        dispatch_forms: {
          [path]: {
            inputs: {
              label: {
                type: "string",
                default: selected ? "candidate" : "stable",
              },
            },
          },
        },
      },
    });
  });
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({
      json: {
        runs: [
          {
            id: "01941d40-a8b2-74ee-b639-8d0671d97036",
            path,
            commit: tip,
            revision: { author: "Alex Smith", title: "Prepare release" },
            reference: ref,
            status: "success",
            queued_ms: Date.now() - 60000,
            trigger: "push",
          },
        ],
        next: null,
      },
    }),
  );
  await page.route(base + "/workflows/build.yml/plan?*", (route) => {
    expect(new URL(route.request().url()).searchParams.get("ref")).toBe(ref);
    return route.fulfill({ json: { commit: tip, matched: true, jobs: [] } });
  });
  const requests: unknown[] = [];
  await page.route(base + "/workflows/build.yml/dispatch?*", (route) => {
    requests.push(route.request().postDataJSON());
    return route.abort();
  });
  await page.goto("/team/project/actions");
  await expect(page.getByText("Prepare release")).toBeVisible();
  await expect(page.getByText("AS", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "build.yml" }).click();
  await page.getByRole("button", { name: "Run workflow options" }).click();
  await expect(page.getByLabel("label", { exact: true })).toHaveValue("stable");
  const branch = page.getByLabel("Use workflow from branch");
  await branch.click();
  await expect(page.getByRole("option")).toHaveCount(2);
  await page.getByRole("option", { name: "release/candidate" }).click();
  await expect(page.getByLabel("label", { exact: true })).toHaveValue(
    "candidate",
  );
  await page.getByLabel("label", { exact: true }).fill("candidate-2");
  await page.getByRole("button", { name: "Preview jobs" }).click();
  await expect(page.getByRole("region", { name: "Job preview" })).toBeVisible();
  await page.getByRole("button", { name: "Run workflow", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("Submission unconfirmed");
  expect(requests[0]).toEqual({
    ref,
    submission_id: expect.any(String),
    expected_commit: tip,
    inputs: { label: "candidate-2" },
  });
  await page.reload();
  await page.getByRole("button", { name: "Retry submission" }).click();
  await expect(page.getByRole("alert")).toContainText("Submission unconfirmed");
  expect(requests).toEqual([requests[0], requests[0]]);
});

test("native Actions filters by actor and inclusive calendar dates without dropping pagination", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({ json: { workflows: [], dispatch_forms: {}, commit: oid } }),
  );
  await page.route(base + "/runs?*", (route) => {
    const p = new URL(route.request().url()).searchParams;
    const match =
      p.get("actor") === "alex" &&
      p.has("from") &&
      p.get("from") === p.get("to");
    return route.fulfill({
      json: {
        runs: match
          ? [
              {
                id: "01941d40-a8b2-74ee-b639-8d0671d97036",
                path: ".github/workflows/ci.yml",
                reference: "refs/heads/main",
                commit: oid,
                queued_ms: 1000,
                trigger: "push",
                status: "success",
                execution_enabled: true,
              },
            ]
          : [],
        next: "01941d40-a8b2-74ee-b639-8d0671d97037",
      },
    });
  });
  await page.goto("/team/project/actions");
  await page.getByRole("button", { name: "Actor and date filters" }).click();
  await page.getByLabel("Actor", { exact: true }).fill("@alex");
  for (const label of ["From", "Through"]) {
    await page
      .getByRole("button", { name: new RegExp("^" + label + ":") })
      .click();
    await page
      .getByRole("dialog", { name: label + " calendar" })
      .getByRole("button", { name: "Today", exact: true })
      .click();
  }
  await page.getByRole("button", { name: "Filter", exact: true }).click();
  await expect(page.getByText("aaaaaaaa", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Older runs" }).click();
  await page.reload();
  await expect(page.getByLabel("Actor", { exact: true })).toHaveValue("alex");
  await expect(page.getByText("aaaaaaaa", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Clear filters" }).click();
  await expect(page).toHaveURL("/team/project/actions");
});

test("native Actions searches all redacted parts and downloads only a complete job", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const base = "**/api/repos/team/project/actions/runs/" + id;
  let revoke = false;
  await page.route(base + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: { run: id, attempt: 2 },
          commit: oid,
          reference: "refs/heads/main",
          path: ".github/workflows/build.yaml",
          queued_ms: 1000,
        },
        status: "failure",
        execution_enabled: true,
        reused_jobs: { build: 1 },
        jobs: [
          { id: "build", runner: "ubuntu-latest", state: "success", needs: [] },
        ],
      },
    }),
  );
  await page.route(base + "/jobs/build/logs?*", (route) => {
    const params = new URL(route.request().url()).searchParams;
    const cursor = Number(params.get("cursor"));
    if (revoke && cursor === 1) return route.fulfill({ status: 403, json: {} });
    expect(params.get("attempt")).toBe("1");
    return route.fulfill({
      json: {
        cursor,
        next: cursor + 1,
        complete: true,
        eof: cursor === 2,
        expires_ms: Date.now() + 30 * 86400000,
        labels: ["Install", "Test"],
        steps: [
          [0, 0],
          [1, 2],
        ],
        step: {
          index: cursor === 2 ? 1 : 0,
          part: cursor % 2,
          exit: cursor === 0 ? null : 0,
          stdout: {
            lines:
              cursor === 1
                ? Array<string>(101).fill("[redacted]")
                : [["Started", "", "Tests completed"][cursor]],
            times_ms: [1000 + cursor],
          },
          stderr: { lines: [] },
        },
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await page.getByLabel("Search all job logs").fill("redacted");
  await page.getByRole("button", { name: "Search job" }).click();
  await page.getByRole("button", { name: "Next matches" }).click();
  await expect(
    page.getByRole("link", { name: /Step 1 · Install · Page 2 · Line 101/ }),
  ).toHaveAttribute("href", /cursor=1#L101$/);
  await page.getByLabel("Search all job logs").fill("COMPLETED");
  await page.getByRole("button", { name: "Search job" }).click();
  const link = page.getByRole("link", {
    name: /Step 2 · Test · Page 3 · Line 1/,
  });
  await expect(link).toHaveAttribute(
    "href",
    /attempt=2&job=build&cursor=2#L1$/,
  );
  await expect(link.locator("mark")).toHaveText("completed");
  await link.hover();
  await expect(link).toHaveCSS("text-decoration-line", "none");
  await expect(link.getByText(/Step 2 · Test/)).toHaveCSS(
    "text-decoration-line",
    "underline",
  );
  await link.click();
  await expect(
    page.getByRole("link", { name: "Link to line 1" }),
  ).toHaveAttribute("aria-current", "location");
  const download = page.getByRole("button", { name: "Download job log" });
  const incoming = page.waitForEvent("download");
  await download.click();
  const file = await incoming;
  expect(file.suggestedFilename()).toBe("build-attempt-1.txt");
  const text = await readFile(await file.path(), "utf8");
  expect(text).toMatch(
    /Install[\s\S]*00:00:01.000Z Started[\s\S]*\[redacted\][\s\S]*Test[\s\S]*Tests completed/,
  );
  revoke = true;
  let partial = false;
  page.on("download", () => {
    partial = true;
  });
  await download.click();
  await expect(page.getByRole("alert")).toContainText(
    "Could not read the complete job log",
  );
  expect(partial).toBe(false);
});

test("native Actions re-runs one matrix leg with a distinct scoped retry receipt", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const base = "**/api/repos/team/project/actions/runs/" + id;
  let attempt = 1;
  const calls: string[] = [];
  await page.route(base + "?*", (route) =>
    route.fulfill({
      json: {
        run: {
          key: {
            repository: "00000000-0000-4000-8000-000000000099",
            run: id,
            attempt,
          },
          commit: oid,
          reference: "refs/heads/main",
          path: ".github/workflows/build.yaml",
          queued_ms: 1000,
          source_expires_ms: Date.now() + 60000,
        },
        status: attempt === 1 ? "failure" : "queued",
        source: "retained",
        execution_enabled: true,
        jobs: [
          {
            id: "test[1]",
            runner: "ubuntu-latest",
            state: attempt === 1 ? "failure" : "queued",
            needs: [],
          },
        ],
      },
    }),
  );
  await page.route(base + "/jobs/*/logs?*", (route) =>
    route.fulfill({ status: 404, json: {} }),
  );
  await page.route(base + "/rerun?*", (route) => {
    const body = route.request().postDataJSON();
    expect(body).toEqual({
      expected_attempt: 1,
      submission_id: expect.any(String),
      job: "test[1]",
    });
    calls.push(body.submission_id);
    if (calls.length === 1) return route.abort();
    attempt++;
    return route.fulfill({
      status: 202,
      json: {
        run: {
          key: {
            repository: "00000000-0000-4000-8000-000000000099",
            run: id,
            attempt,
          },
        },
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  for (let i = 0; i < 2; i++) {
    await page.getByRole("button", { name: "Re-run job", exact: true }).click();
    await page
      .getByRole("button", { name: "Re-run job and dependents" })
      .click();
    if (!i) await expect(page.getByText(/Rerun unconfirmed/)).toBeVisible();
  }
  await expect(page.getByText("Attempt 2", { exact: true })).toBeVisible();
  expect(calls[1]).toBe(calls[0]);
});

test("native Actions browses and downloads attempt-specific artifacts", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const base = "**/api/repos/team/project/actions";
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({ json: { workflows: [], dispatch_forms: {}, commit: oid } }),
  );
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({
      json: {
        runs: [
          {
            id,
            attempt: 2,
            commit: oid,
            path: ".github/workflows/build.yml",
            execution_enabled: true,
            status: "success",
          },
        ],
        next: null,
      },
    }),
  );
  await page.route(base + "/runs/" + id + "?attempt=2", (route) =>
    route.fulfill({
      json: {
        artifacts: ["test-report", "binary"].map((name, i) => ({
          name,
          id: "a" + i,
          bytes: 100 + i,
          expires_ms: Date.now() + 60000,
          sha256: oid,
        })),
      },
    }),
  );
  await page.route(base + "/runs/" + id + "/artifacts/a0?attempt=2", (route) =>
    route.fulfill({ contentType: "application/zip", body: Buffer.alloc(100) }),
  );
  await page.goto("/team/project/actions?storage=artifacts");
  await expect(page.getByText("binary.zip", { exact: true })).toBeVisible();
  await page.getByLabel("Search artifacts on this page").fill("report");
  await expect(page.getByText("binary.zip", { exact: true })).toBeHidden();
  const incoming = page.waitForEvent("download");
  await page.getByRole("button", { name: "Download test-report.zip" }).click();
  expect((await incoming).suggestedFilename()).toBe("test-report.zip");
});

test("native Actions lists dependency caches and removes one for later jobs", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const run = "01941d40-a8b2-74ee-b639-8d0671d97036";
  let caches = ["npm-linux", "cargo-linux"].map((key, i) => ({
    id: "c" + i,
    key,
    bytes: 2048,
    last_used_ms: Date.now(),
    expires_ms: Date.now() + 86400000,
    run: i
      ? null
      : {
          id: run,
          attempt: 2,
          path: ".github/workflows/build.yml",
          event: "push",
          reference: "refs/heads/main",
        },
  }));
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({ json: { workflows: [], dispatch_forms: {}, commit: oid } }),
  );
  await page.route(base + "/caches?*", (route) => {
    const before = new URL(route.request().url()).searchParams.get("before");
    return route.fulfill({
      json: {
        caches: before ? [] : caches,
        next: before ? null : 7,
        usage: {
          entries: caches.length,
          bytes: 2048 * caches.length,
          max_entries: 512,
          max_bytes: 5 * 1024 ** 3,
        },
      },
    });
  });
  await page.route(base + "/caches/c0?*", (route) => {
    expect(route.request().method()).toBe("DELETE");
    caches = caches.slice(1);
    return route.fulfill({ status: 204 });
  });
  await page.goto("/team/project/actions");
  await page.getByRole("link", { name: "Caches", exact: true }).click();
  await expect(page.getByText("2 of 512 entries · 4 KB of 5 GB")).toBeVisible();
  await expect(
    page.getByRole("link", { name: "build.yml · Push · main" }),
  ).toHaveAttribute("href", new RegExp(`${run}.*attempt=2`));
  await page.getByLabel("Search caches on this page").fill("cargo");
  await expect(page.getByText("npm-linux", { exact: true })).toBeHidden();
  await page.getByLabel("Search caches on this page").fill("");
  await page.getByRole("button", { name: "Remove cache npm-linux" }).click();
  await page.getByRole("button", { name: "Remove cache", exact: true }).click();
  await expect(page.getByText("1 of 512 entries · 2 KB of 5 GB")).toBeVisible();
  await expect(page.getByText("npm-linux", { exact: true })).toHaveCount(0);
  await expect(page.getByText("cargo-linux", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Older caches" }).click();
  await expect(page.getByText("No saved caches")).toBeVisible();
  await expect(page.getByRole("link", { name: "Newest caches" })).toBeVisible();
});

test("native Actions explains recent events that started no run", async ({
  page,
}) => {
  const base = "**/api/repos/team/project/actions";
  const path = ".github/workflows/ci.yml";
  await page.route(base + "/workflows?*", (route) =>
    route.fulfill({
      json: {
        workflows: [{ path, diagnostic: null }],
        dispatch_forms: {},
        commit: oid,
      },
    }),
  );
  await page.route(base + "/runs?*", (route) =>
    route.fulfill({ json: { runs: [], next: null } }),
  );
  await page.route(base + "/skipped?*", (route) =>
    route.fulfill({
      json: {
        events: [
          {
            id: "e0",
            trigger: "push",
            path,
            reference: "refs/heads/release",
            commit: oid,
            pull: null,
            skipped_ms: Date.now(),
            code: "unsupported",
            reason: "job containers are unsupported",
            remediation: "Remove container.",
            source: { path: ".github/workflows/reused.yml", line: 12 },
          },
          {
            id: "e1",
            trigger: "pull_request",
            path,
            reference: "refs/heads/main",
            commit: pathOid,
            pull: 7,
            skipped_ms: Date.now(),
            code: "conflict",
            reason: "the pull request conflicts with its base branch",
            remediation: "Resolve the conflict and push the head branch.",
            source: null,
          },
        ],
      },
    }),
  );
  await page.goto("/team/project/actions");
  const list = page.getByRole("list", { name: "Events without a run" });
  await expect(list).toBeHidden();
  await page
    .getByRole("button", { name: "2 recent events started no run" })
    .click();
  await expect(list).toContainText("job containers are unsupported");
  await expect(
    list.getByRole("link", { name: ".github/workflows/reused.yml:12" }),
  ).toHaveAttribute("href", /reused\.yml.*#L12$/);
  await expect(list.getByRole("link", { name: "#7" })).toHaveAttribute(
    "href",
    /\/pull\/7$/,
  );
  await expect(list).toContainText("Resolve the conflict");
  await page.goto("/team/project/actions?branch=main");
  await expect(page.getByText("No matching runs on this page.")).toBeVisible();
  await expect(page.getByText(/started no run/)).toHaveCount(0);
});

test("native Actions names the run that holds or replaced a concurrency group", async ({
  page,
}) => {
  const id = "01941d40-a8b2-74ee-b639-8d0671d97036";
  const other = "01941d40-a8b2-74ee-b639-8d0671d97037";
  const base = "**/api/repos/team/project/actions/runs/";
  await page.route(base + "*", (route) => {
    const waiting = new URL(route.request().url()).pathname.endsWith(id);
    return route.fulfill({
      json: {
        run: {
          path: ".github/workflows/deploy.yml",
          reference: "refs/heads/main",
          commit: oid,
          key: { run: waiting ? id : other, attempt: 1 },
          queued_ms: Date.now(),
          source_expires_ms: Date.now() + 60000,
          push: { previous: null },
        },
        status: waiting ? "pending" : "cancelled",
        waiting_for: waiting ? other : null,
        waiting_jobs: waiting ? {} : { deploy: other },
        superseded_by: waiting ? null : id,
        execution_enabled: true,
        source: "retained",
        jobs: [
          { id: "deploy", state: "queued", runner: "ubuntu-latest", needs: [] },
        ],
      },
    });
  });
  await page.goto("/team/project/actions/runs/" + id);
  await expect(
    page.getByText("Waiting for another run in the same concurrency group."),
  ).toBeVisible();
  await page.getByRole("link", { name: "another run" }).click();
  await expect(page).toHaveURL(new RegExp(other));
  await expect(
    page.getByText("Waiting for another job of this run"),
  ).toBeVisible();
  await page.getByRole("link", { name: "a newer run" }).click();
  await expect(page).toHaveURL(new RegExp(id));
});

test("Data Studio server charts share, sort and download loaded rows without a second scan", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const base = { commit: oid, config: "default", split: "train" };
  let scans = 0;
  const records = [
    { site: "Harbour", n: "12", id: "9007199254740993" },
    { site: "Reef", n: "7", id: "9007199254740994" },
    { site: "Harbour", n: "8", id: "9007199254740995" },
  ];
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const url = new URL(route.request().url());
    if (url.pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...base, viewer: true, files: [], sharded: true }],
        },
      });
    expect(url.pathname).toMatch(/\/sql$/);
    scans++;
    expect(url.searchParams.get("rev")).toBe(oid);
    return route.fulfill({
      json: {
        ...base,
        rows: url.searchParams.get("query")?.includes("LIMIT 0") ? [] : records,
        source_rows: 3000,
      },
    });
  });
  await page.goto("/team/project/datasets/main?panel=sql");
  const work = page.getByRole("region", { name: "SQL workbench", exact: true });
  const button = (name: string) =>
    work.getByRole("button", { name, exact: true });
  const editor = work.getByRole("textbox", { name: "Server SQL" });
  await editor.fill("SELECT site,n,id FROM data LIMIT 3");
  await button("Run on server").click();
  await button("Reproduce analysis").click();
  await button("Copy analysis link").click();
  await expect(work.getByText("Analysis link copied")).toBeVisible();
  const analysisLink = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(analysisLink.searchParams.get("engine")).toBe("server");
  expect(analysisLink.searchParams.has("scan")).toBe(false);
  await button("Reproduce analysis").click();
  await work.getByRole("searchbox", { name: "Search rows" }).fill("Harbour");
  await work
    .getByRole("columnheader", { name: "n", exact: true })
    .getByRole("button")
    .click();
  await button("Chart").click();
  await work.getByText("Chart data", { exact: true }).click();
  await expect(work.getByRole("row", { name: "Harbour 20 2" })).toBeVisible();
  const file = page.waitForEvent("download");
  await button("Download query result as JSON").click();
  await page.getByRole("menuitem", { name: "Filtered rows · 2" }).click();
  expect(JSON.parse(await readFile(await (await file).path(), "utf8"))).toEqual(
    [records[2], records[0]],
  );
  await button("Copy view").click();
  await page.getByRole("button", { name: "Copy link" }).click();
  const href = await page.evaluate(() => navigator.clipboard.readText());
  expect(new URL(href).searchParams.get("engine")).toBe("server");
  await page.keyboard.press("Escape");
  await button("Views").click();
  await page.getByLabel("View name").fill("Harbour sum");
  await page.getByRole("button", { name: "Save view" }).click();
  await expect(page.getByRole("link", { name: /Harbour sum/ })).toHaveAttribute(
    "href",
    new URL(href).pathname + new URL(href).search,
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(href);
  await expect(editor).toHaveValue("SELECT site,n,id FROM data LIMIT 3");
  expect(scans).toBe(1);
  await button("Run on server").click();
  await work.getByText("Chart data", { exact: true }).click();
  await expect(work.getByRole("row", { name: "Harbour 20 2" })).toBeVisible();
  const source = await work
    .getByText("3,000 source rows · Crab Server")
    .boundingBox();
  const search = await work
    .getByRole("searchbox", { name: "Search rows" })
    .boundingBox();
  expect(source!.y + source!.height).toBeLessThanOrEqual(search!.y);
  const scan = work.getByRole("checkbox", { name: /Scan entire split/ });
  await scan.check();
  await button("Full screen results").click();
  const dialog = work.getByRole("dialog", { name: "SQL results" });
  await expect(dialog.getByText("Interactive", { exact: true })).toBeVisible();
  await expect(dialog.getByText("Next server run · Full split")).toBeVisible();
  await button("Restore scan").click();
  await expect(button("Restore scan")).toHaveCount(0);
  await button("Exit full screen").click();
  await expect(scan).not.toBeChecked();
  expect(scans).toBe(2);
  await editor.fill("SELECT * FROM data LIMIT 0");
  await button("Run on server").click();
  await expect(work.getByText("The query returned no rows.")).toBeVisible();
  await page.goto(analysisLink.href);
  await expect(editor).toHaveValue("SELECT site,n,id FROM data LIMIT 3");
  expect(scans).toBe(3);
  await button("Run on server").click();
  await expect(work.getByText(/Analysis matches the shared/)).toBeVisible();
  records[0].id = "9007199254740992";
  await page.reload();
  await button("Run on server").click();
  await expect(
    work.getByText(/Analysis differs from the shared/),
  ).toBeVisible();
  expect(scans).toBe(5);
});

test("Data Studio mobile grid resizes, pins, hides and copies cells in full screen", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await routeSurvey(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(
    "/team/project/datasets/main?config=survey&split=train&panel=sql",
  );
  const work = page.getByRole("region", { name: "SQL workbench", exact: true });
  const button = (name: string) =>
    work.getByRole("button", { name, exact: true });
  const table = work.getByRole("table", { name: "Query results" });
  const cell = table.getByRole("cell", { name: "Reef", exact: true });
  await expect(cell).toBeVisible();
  expect((await table.getByRole("cell").first().boundingBox())!.y).toBeLessThan(
    844,
  );
  await page.getByRole("button", { name: "Dataset controls" }).click();
  await expect(
    page.getByRole("combobox", { name: "Split", exact: true }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Dataset controls" }).click();
  const height = async () =>
    (await work.locator(".sql-editor").boundingBox())!.height;
  const compact = await height();
  await button("Expand SQL editor").click();
  expect(await height()).toBeGreaterThan(compact);
  await button("Compact SQL editor").click();
  await button("Full screen results").click();
  await expect(button("Exit full screen")).toBeVisible();
  await button("Grid settings").click();
  await page.getByRole("checkbox", { name: "Compact rows" }).click();
  await page.getByRole("checkbox", { name: "period", exact: true }).click();
  await page.getByRole("button", { name: "Pin sightings" }).click();
  await page.keyboard.press("Escape");
  await expect(table.getByRole("columnheader", { name: "period" })).toHaveCount(
    0,
  );
  const pinned = table.getByRole("columnheader", { name: "sightings" });
  const before = (await pinned.boundingBox())!;
  await table
    .getByRole("separator", { name: "Resize sightings" })
    .press("ArrowRight");
  expect((await pinned.boundingBox())!.width).toBeGreaterThan(before.width);
  await cell.click();
  await cell.getByRole("button", { name: "Copy cell" }).click();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(
    "Reef",
  );
  await page.keyboard.press("Escape");
  await expect(button("Full screen results")).toBeFocused();
  await expect(table.getByRole("columnheader", { name: "period" })).toHaveCount(
    0,
  );
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1280, height: 800 });
  const schema = work.getByRole("button", { name: /^Schema/ });
  await schema.click();
  await expect(schema).toHaveAttribute("aria-expanded", "false");
  await button("Full screen results").click();
  expect(
    (await work.getByRole("dialog", { name: "SQL results" }).boundingBox())!
      .width,
  ).toBe(1280);
  await button("Exit full screen").click();
});

test("Data Studio Rows shares a chart page and manages favorite views in folders", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await routeSurvey(page, true);
  const base = { commit: oid, config: "survey", split: "train" };
  const reads: number[] = [];
  await page.route(/datasets\/(index|profile|rows)\?/, (route) => {
    const url = new URL(route.request().url());
    if (!url.pathname.endsWith("/rows"))
      return route.fulfill({
        json: {
          ...base,
          state: "ready",
          rows: 50,
          columns: url.pathname.endsWith("/profile") ? [] : undefined,
        },
      });
    const offset = Number(url.searchParams.get("offset"));
    reads.push(offset);
    return route.fulfill({
      json: {
        ...base,
        next_offset: offset ? null : 25,
        rows: Array.from({ length: 25 }, (_, i) => ({
          row_idx: offset + i,
          row: { site: i ? "Lagoon" : offset ? "Harbour" : "Reef", n: 12 },
        })),
      },
    });
  });
  await page.goto("/team/project/datasets/main?config=survey&split=train");
  const button = (name: string) =>
    page.getByRole("button", { name, exact: true });
  await expect(page.getByRole("cell", { name: "Reef" })).toBeVisible();
  await button("Next page").click();
  await expect(page.getByRole("cell", { name: "Harbour" })).toBeVisible();
  await button("Charts").click();
  await chooseSelectOption(page.getByRole("combobox", { name: "Chart type" }), {
    label: "Bar chart",
  });
  await button("Copy view").click();
  await button("Copy link").click();
  const href = new URL(
    await page.evaluate(() => navigator.clipboard.readText()),
  );
  expect(href.searchParams.get("offset")).toBe("25");
  await page.keyboard.press("Escape");
  await button("Views").click();
  await page.getByLabel("View name", { exact: true }).fill("Harbour chart");
  await button("Save view").click();
  await button("Manage Harbour chart").click();
  await button("Duplicate").click();
  await button("Create copy").click();
  await button("Manage Harbour chart copy").click();
  await button("Rename / move").click();
  await page.getByLabel("New view name").fill("Review");
  await page.getByLabel("Folder", { exact: true }).fill("Reports");
  await button("Save changes").click();
  await button("Favorite Review").click();
  await page
    .getByRole("searchbox", { name: "Search saved views" })
    .fill("reports");
  await expect(page.getByRole("link", { name: /Harbour chart/ })).toHaveCount(
    0,
  );
  await expect(page.getByRole("link", { name: /Review/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await button("Table").click();
  await button("Views").click();
  await button("Manage Review").click();
  await button("Update").click();
  await button("Update view").click();
  await expect(
    page.getByRole("link", { name: "Review", exact: true }),
  ).not.toHaveAttribute("href", /chart=/);
  expect(reads).toEqual([0, 25]);
  await page.goto(href.href);
  await page.getByText("Chart data", { exact: true }).click();
  await expect(
    page.getByRole("region", { name: "Chart values" }),
  ).toContainText("Harbour");
  expect(reads).toEqual([0, 25, 25]);
  await expect(
    page.getByText("Page 2 · 25 of 25 displayed rows charted"),
  ).toBeVisible();
  const footer = page
    .getByRole("region", { name: "Indexed rows" })
    .locator("footer");
  await expect(footer).toContainText("Page 2 · 26–50 of 50");
  await selectTheme(page, "dark");
  await expect(
    page
      .getByRole("img", { name: "Bar chart for dataset page 2" })
      .locator("svg"),
  ).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
  await button("Previous page").click();
  await expect(footer).toContainText("Page 1");
  await expect(button("Previous page")).toBeDisabled();
  expect(reads).toEqual([0, 25, 25, 0]);
  href.searchParams.set("y", "removed");
  await page.goto(href.href);
  await expect(
    page.getByText(/Shared chart settings are unavailable/),
  ).toBeVisible();
  await expect(page.getByRole("cell", { name: "Harbour" })).toBeVisible();
});
test("Data Studio analyzes and exports the complete pinned selection without leaking partial results", async ({
  page,
}) => {
  const address = { commit: oid, config: "default", split: "train" };
  const offsets: string[] = [];
  let mismatch = false;
  await page.route("**/api/repos/team/project/datasets/**", (route) => {
    const { pathname, searchParams: p } = new URL(route.request().url());
    if (pathname.endsWith("/exports")) {
      if (route.request().method() === "POST") {
        const request = route.request().postDataJSON();
        expect(request).toMatchObject({
          rev: oid,
          config: "default",
          split: "train",
          view: {
            format: "parquet",
            sort: "id",
            descending: true,
            conditions: '[{"column":"id","op":"ge","value":9007199254740992}]',
          },
        });
        expect(request).not.toHaveProperty("offset");
        return route.fulfill({ status: 202, json: { id: request.request_id } });
      }
      return route.fulfill({ json: { items: [] } });
    }
    expect(p.get("rev")).toBe(oid);
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...address, files: ["train.jsonl"], viewer: true }],
        },
      });
    if (pathname.endsWith("/index") || pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...address,
          state: "ready",
          rows: 3,
          columns: pathname.endsWith("/profile") ? [] : undefined,
        },
      });
    expect(pathname.endsWith("/filter")).toBe(true);
    expect(p.get("column")).toBe("id");
    expect(p.get("value")).toBe("9007199254740992");
    expect(p.get("sort")).toBe("id");
    expect(p.get("descending")).toBe("true");
    const second = p.get("offset") === "1";
    if (p.get("length") === "100") offsets.push(p.get("offset")!);
    const result = {
      ...address,
      commit: second && mismatch ? pathOid : oid,
      next_offset: second ? null : 1,
      rows: [
        {
          row_idx: second ? 0 : 1,
          row: {
            id: "EXACT",
            score: second ? 23 : 17,
            text: second ? "=1+1" : "a,b",
          },
        },
      ],
    };
    return route.fulfill({
      contentType: "application/json",
      body: JSON.stringify(result).replace(
        '"EXACT"',
        second ? "9007199254740992" : "9007199254740993",
      ),
    });
  });
  const criteria = JSON.stringify([
    { column: "id", op: "ge", value: "9007199254740992" },
  ]);
  await page.goto(
    "/team/project/datasets/main?sort=id&desc=1&criteria=" +
      encodeURIComponent(criteria),
  );
  await page.setViewportSize({ width: 390, height: 844 });
  await page.getByRole("button", { name: "Analyze & export" }).click();
  const dialog = page.getByRole("dialog", { name: "Analyze & export" });
  await dialog.getByText("Background export · All matches").click();
  await dialog.getByRole("combobox", { name: "Background format" }).click();
  await page.getByRole("option", { name: "Parquet" }).click();
  const submitted = page.waitForResponse(
    (r) =>
      r.request().method() === "POST" &&
      new URL(r.url()).pathname.endsWith("/exports"),
  );
  await dialog.getByText("Queue all matches").click();
  expect((await submitted).status()).toBe(202);
  expect(
    await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth + 1),
  ).toBe(true);
  await dialog.getByText("Background export · All matches").click();
  await dialog.getByRole("button", { name: "Use this page (1)" }).click();
  await expect(dialog.getByText(/This page · 1 row/)).toBeVisible();
  expect(offsets).toEqual([]);
  await dialog.getByRole("button", { name: "Load all matches" }).click();
  await expect(dialog.getByText(/All matches · 2 rows/)).toBeVisible();
  expect(offsets).toEqual(["0", "1"]);
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(
    true,
  );
  await expectNoAccessibilityViolations(page);
  await page.setViewportSize({ width: 1320, height: 940 });
  await dialog.getByRole("button", { name: "Analyze in SQL" }).click();
  const query = dialog.getByRole("textbox", { name: "SQL query" });
  await expect(
    dialog.getByRole("cell", { name: "9007199254740993", exact: true }),
  ).toBeVisible({ timeout: 20000 });
  await query.fill("SELECT sum(score) AS total FROM data");
  await dialog.getByRole("button", { name: "Run query" }).click();
  await expect(
    dialog.getByRole("cell", { name: "40", exact: true }),
  ).toBeVisible();
  for (const format of ["JSONL", "CSV"]) {
    const download = page.waitForEvent("download");
    await dialog
      .getByRole("button", { name: "Download " + format, exact: true })
      .first()
      .click();
    const content = await readFile(await (await download).path(), "utf8");
    expect(content).toBe(
      format === "JSONL"
        ? '{"id":9007199254740993,"score":17,"text":"a,b"}\n{"id":9007199254740992,"score":23,"text":"=1+1"}\n'
        : 'id,score,text\r\n9007199254740993,17,"a,b"\r\n9007199254740992,23,\'=1+1',
    );
  }
  mismatch = true;
  await dialog.getByRole("button", { name: "Load all matches" }).click();
  await expect(dialog.getByRole("alert")).toContainText("selection changed");
  await expect(
    dialog.getByRole("button", { name: "Download JSONL" }),
  ).toHaveCount(0);
});

test("Data Studio checks duplicates and applies a pinned contract without sharing values", async ({
  page,
}) => {
  const split = { config: "default", split: "train" };
  let reads = 0;
  await page.route("**/api/repos/team/project/datasets/*?*", (route) => {
    const { pathname } = new URL(route.request().url());
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [{ ...split, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (pathname.endsWith("/profile"))
      return route.fulfill({
        json: {
          ...split,
          state: "ready",
          commit: oid,
          rows: 2,
          truncated: false,
          class_names: { label: ["cat", "dog"] },
          columns: [
            {
              name: "label",
              absent: 0,
              nulls: 0,
              types: { number: 2 },
              categories: [],
              numeric: null,
            },
            {
              name: "sample",
              absent: 0,
              nulls: 0,
              types: { array: 2 },
              categories: [],
              numeric: null,
            },
            {
              name: "id",
              absent: 0,
              nulls: 0,
              types: { text: 2 },
              categories: [],
              numeric: null,
            },
          ],
        },
      });
    if (pathname.endsWith("/index"))
      return route.fulfill({
        json: {
          state: "ready",
          commit: oid,
          rows: 2,
          converted_parquet: false,
        },
      });
    reads++;
    return route.fulfill({
      json: {
        ...split,
        commit: oid,
        next_offset: null,
        rows: [0, 1].map((row_idx) => ({
          row_idx,
          row: {
            id: "sensitive",
            label: row_idx,
            sample: [{ text: "private" }],
          },
        })),
      },
    });
  });
  await page.goto(`/team/project/datasets/${oid}?panel=profile`);
  await page.getByRole("button", { name: "Quality report" }).click();
  const report = page.getByRole("region", { name: "Dataset quality report" });
  await report.getByText("Require a quality check").click();
  await report.getByRole("combobox", { name: "Drift schedule" }).click();
  await page.getByRole("option", { name: "Mondays" }).click();
  await report.getByText("Approved split · 1 file · 2 rows").click();
  await expect(report.getByText("train.jsonl")).toBeVisible();
  await report.getByRole("combobox", { name: "Allowed row decrease" }).click();
  await page.getByRole("option", { name: "5%", exact: true }).click();
  const workflow = page.waitForEvent("download");
  await report.getByText("Download workflow").click();
  const yaml = await readFile(await (await workflow).path(), "utf8");
  expect(
    JSON.parse(
      Buffer.from(
        yaml.split("python3 -I - '")[1].split("'")[0],
        "base64",
      ).toString(),
    ).shrink,
  ).toBe(5);
  expect(yaml).toContain("30 5 * * 1");
  expect(yaml).toContain("opened, synchronize, reopened");
  expect(yaml).not.toContain("sensitive");
  await report.getByRole("combobox", { name: "Match duplicates by" }).click();
  await page.getByRole("option", { name: "id", exact: true }).click();
  expect(reads).toBe(0);
  await report.getByText("Check duplicates").click();
  await expect(
    report.getByText("Duplicate rows beyond first occurrences · 1"),
  ).toBeVisible();
  await expect(report.getByRole("link", { name: "Row 2" })).toHaveAttribute(
    "href",
    new RegExp(oid + ".*row=2"),
  );
  const pending = page.waitForEvent("download");
  await report.getByText("Download report").click();
  const file = await (await pending).path();
  expect(await readFile(file, "utf8")).not.toContain("sensitive");
  await report.getByLabel("Baseline quality report").setInputFiles(file);
  await expect(report.getByText(/Schema gate failed/)).toBeVisible();
  await expect(report.getByText(/Resolve duplicate keys/)).toBeVisible();
  await expect(report.getByText("Download workflow")).toHaveCount(0);
  await report.getByText("Clear scan").click();
  await expect(report.getByText(/Run the same duplicate scan/)).toBeVisible();
  expect(reads).toBe(1);
  await report
    .getByRole("button", { name: "Scan for detailed checks" })
    .click();
  await expect(report.getByText("Detailed checks included")).toBeVisible();
  await report
    .getByRole("combobox", { name: "Allowed class share change" })
    .click();
  await page.getByRole("option", { name: "10 pp", exact: true }).click();
  const detailed = page.waitForEvent("download");
  await report.getByText("Download workflow").click();
  const output = await readFile(await (await detailed).path(), "utf8");
  const policy = Buffer.from(
    output.split("python3 -I - '")[1].split("'")[0],
    "base64",
  ).toString();
  expect(policy).not.toContain("sensitive");
  expect(policy).not.toContain("private");
  expect(JSON.parse(policy).evidence).toEqual({
    shift: 10,
    counts: { label: [1, 1] },
    shapes: [
      ["sample", null, "object"],
      ["sample", null, "text", "text"],
    ],
  });
  expect(reads).toBe(2);
});

test("Data Studio validates large monitoring scans before downloading the scheduled check", async ({
  page,
}) => {
  const pin = { config: "default", split: "train", commit: oid };
  let scans = 0,
    reads = 0;
  await page.route("**/api/repos/team/project/datasets/*?*", (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    const rows = 10002;
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          card: null,
          splits: [{ ...pin, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (pathname.endsWith("/profile") || pathname.endsWith("/index"))
      return route.fulfill({
        json: {
          ...pin,
          rows,
          state: "ready",
          truncated: false,
          class_names: { label: ["cat", "dog"] },
          columns: [
            {
              name: "label",
              absent: 0,
              nulls: 0,
              types: { number: rows },
              categories: [],
              numeric: null,
            },
            {
              name: "sample",
              absent: 0,
              nulls: 0,
              types: { array: rows },
              categories: [],
              numeric: null,
            },
          ],
        },
      });
    if (pathname.endsWith("/review")) {
      expect(searchParams.get("detailed")).toBe("true");
      expect(searchParams.get("rev")).toBe(oid);
      expect(searchParams.get("keys")).toBe("[]");
      scans++;
      return route.fulfill({
        json: {
          ...pin,
          base: null,
          keys: [],
          rows,
          result: {
            counts: { label: [5001, scans === 1 ? 5000 : 5001] },
            shapes: [["sample", null, "text"]],
          },
        },
      });
    }
    reads++;
    return route.abort();
  });
  await page.goto("/team/project/datasets/" + oid + "?panel=profile");
  await page.getByRole("button", { name: "Quality report" }).click();
  const report = page.getByRole("region", { name: "Dataset quality report" });
  await report.getByText("Require a quality check").click();
  await expect(report.getByText(/Crab Server scans up to/)).toBeVisible();
  expect(scans).toBe(0);
  await report.getByText("Scan for detailed checks").click();
  await expect(report.getByRole("alert")).toContainText(
    "Incomplete detailed checks",
  );
  await expect(report.getByText("Download workflow")).toHaveCount(0);
  await report.getByText("Clear detailed checks").click();
  await report.getByText("Scan for detailed checks").click();
  await expect(report.getByText("Detailed checks included")).toBeVisible();
  const saving = page.waitForEvent("download");
  await report.getByText("Download workflow").click();
  const yaml = await readFile(await (await saving).path(), "utf8");
  const policy = JSON.parse(
    Buffer.from(
      yaml.split("python3 -I - '")[1].split("'")[0],
      "base64",
    ).toString(),
  );
  expect(policy).toMatchObject({
    ...pin,
    rows: 10002,
    evidence: {
      counts: { label: [5001, 5001] },
      shapes: [["sample", null, "text"]],
      shift: 5,
    },
  });
  expect(yaml).toContain("30 5 * * *");
  expect({ scans, reads }).toEqual({ scans: 2, reads: 0 });
});

test("Data Studio saves sparse JSONL parts in source order and aborts incomplete downloads", async ({
  page,
}) => {
  // Use a real browser filesystem stream in place of the OS picker.
  await page.addInitScript(() => {
    Object.defineProperty(window, "showSaveFilePicker", {
      value: async () => {
        const root = await navigator.storage.getDirectory();
        return root.getFileHandle("matches.jsonl", { create: true });
      },
    });
  });
  const source = { commit: oid, config: "default", split: "train" };
  const parts = [1, 10, 18].map((number) => {
    const offset = (number - 1) * 50000;
    const matched = number === 1 ? 1 : 50000;
    const body = Array.from(
      { length: matched },
      (_, i) => '{"id":' + (9007199254740993n + BigInt(offset + i)) + "}\n",
    ).join("");
    return {
      number,
      offset,
      count: 50000,
      matched,
      body,
      bytes: body.length,
      blake3: "a".repeat(64),
    };
  });
  const calls: number[] = [];
  let mode = "short";
  let release: () => void;
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/repos/team/project/datasets/**", async (route) => {
    const { pathname, searchParams } = new URL(route.request().url());
    if (pathname.endsWith("/splits"))
      return route.fulfill({
        json: {
          commit: oid,
          splits: [{ ...source, viewer: true, files: ["train.jsonl"] }],
        },
      });
    if (pathname.endsWith("/index") || pathname.endsWith("/profile"))
      return route.fulfill({
        json: { ...source, state: "ready", rows: 900000, columns: [] },
      });
    if (pathname.endsWith("/exports"))
      return route.fulfill({
        json: {
          items: [
            {
              id: "sparse",
              source,
              format: "jsonl",
              selection: true,
              state: "ready",
              matched: 100001,
              part_count: 18,
              completed: 18,
              count: 900000,
              view: { partitioned: true },
              parts: parts.map(({ body, ...part }) => part),
              bytes: null,
              created: 0,
              expires: 90000,
              attempts: 18,
              releases: 0,
            },
          ],
        },
      });
    if (pathname.endsWith("/exports/sparse")) {
      const number = Number(searchParams.get("part"));
      calls.push(number);
      expect(route.request().method()).toBe("POST");
      const body = parts.find((p) => p.number === number)!.body;
      if (mode === "revoke" && number === 10)
        return route.fulfill({ status: 404 });
      if (mode === "hold" && number === 10) {
        await held;
        return route.abort();
      }
      return route.fulfill({
        contentType: "application/x-ndjson",
        body: mode === "short" && number === 18 ? body.slice(0, -1) : body,
      });
    }
    return route.fulfill({
      json: {
        ...source,
        rows: [{ row_idx: 0, row: { id: 1 } }],
        next_offset: null,
      },
    });
  });
  await page.goto("/team/project/datasets/main");
  await page.getByText("Analyze & export").click();
  const dialog = page.getByRole("dialog", { name: "Analyze & export" });
  await dialog.getByText("Background export · All matches").click();
  const save = dialog.getByRole("button", { name: /Save one JSONL file/ });
  const contents = () =>
    page.evaluate(async () => {
      const file = await (
        await navigator.storage.getDirectory()
      ).getFileHandle("matches.jsonl");
      return (await file.getFile()).text();
    });
  await page.evaluate(async () => {
    const file = await (
      await navigator.storage.getDirectory()
    ).getFileHandle("matches.jsonl", { create: true });
    const writer = await file.createWritable();
    await writer.write("original");
    await writer.close();
  });
  for (const failure of ["short", "revoke", "hold"]) {
    mode = failure;
    calls.length = 0;
    await save.click();
    if (mode === "hold") {
      await expect.poll(() => calls.length).toBe(2);
      await dialog.getByRole("button", { name: "Cancel save" }).click();
      release!();
      await expect(save).toBeEnabled();
    } else
      await expect(
        dialog.getByText(/Could not save the complete file/),
      ).toBeVisible();
    expect(calls).toEqual(mode === "short" ? [1, 10, 18] : [1, 10]);
    expect(await contents()).toBe("original");
  }
  calls.length = 0;
  mode = "success";
  await save.click();
  await expect(dialog.getByText("Saved all 100,001 rows")).toBeVisible();
  expect(calls).toEqual([1, 10, 18]);
  expect(await contents()).toBe(parts.map((p) => p.body).join(""));
});
