import type { Repository } from "@/lib/api";
import { submissionJournal } from "@/lib/submission-journal";

export interface ForkUpdate {
  branch: string;
  upstream_repository_id: string;
  upstream_oid: string;
  fork_oid: string | null;
  request_id: string;
}
export interface ForkIntent {
  account: string;
  repo: Pick<Repository, "id" | "owner" | "name">;
  body: ForkUpdate;
}
function object(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function uuid(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(value) &&
    !/^0{8}-0{4}-0{4}-0{4}-0{12}$/.test(value)
  );
}
function oid(value: unknown): value is string {
  return (
    typeof value === "string" &&
    /^[0-9a-f]{40}$/i.test(value) &&
    !/^0{40}$/.test(value)
  );
}
export const forkJournal = submissionJournal<ForkIntent>(
  "fork",
  (value, account) => {
    const body = value.body;
    const repo = value.repo;
    if (
      value.account !== account ||
      !object(repo) ||
      !uuid(repo.id) ||
      typeof repo.owner !== "string" ||
      !repo.owner ||
      typeof repo.name !== "string" ||
      !repo.name ||
      !object(body) ||
      !uuid(body.upstream_repository_id) ||
      !oid(body.upstream_oid) ||
      typeof body.branch !== "string" ||
      !body.branch.startsWith("refs/heads/") ||
      body.branch.length <= 11 ||
      !uuid(body.request_id) ||
      !(body.fork_oid === null || oid(body.fork_oid)) ||
      Object.keys(body).some(
        (key) =>
          ![
            "branch",
            "upstream_repository_id",
            "upstream_oid",
            "fork_oid",
            "request_id",
          ].includes(key),
      )
    )
      throw new Error(
        "The saved fork submission could not be read for this account. Its original record has been retained for export.",
      );
    // The original destination UUID and upstream UUID form the native receipt
    // identity. Neither current route names nor a fresh preview can replace them.
    return value as unknown as ForkIntent;
  },
);
