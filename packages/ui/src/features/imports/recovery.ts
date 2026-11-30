import {
  type GitImportInput,
  type Repository,
  startRepositoryFork,
} from "@/lib/api";
import { parseGitRepository } from "./source";

type ForkInput = Parameters<typeof startRepositoryFork>[1];
export type ImportIntent = {
  format: 1;
  account: string;
  organization?: string;
} & (
  | { kind: "git"; body: Omit<GitImportInput, "token"> }
  | {
      kind: "fork";
      source: Pick<Repository, "id" | "owner" | "name">;
      body: ForkInput;
    }
);
function object(value: unknown): value is { [key: string]: unknown } {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
export function readImportIntent(
  key: string,
  account: string,
  sourceId?: string,
): ImportIntent | null {
  const raw = sessionStorage.getItem(key);
  if (raw === null) return null;
  const value: unknown = JSON.parse(raw);
  if (
    !object(value) ||
    value.format !== 1 ||
    value.account !== account ||
    (value.organization !== undefined &&
      typeof value.organization !== "string") ||
    !object(value.body) ||
    typeof value.body.request_id !== "string" ||
    !/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(
      value.body.request_id,
    ) ||
    typeof value.body.name !== "string" ||
    "token" in value.body ||
    (value.kind === "git"
      ? sourceId !== undefined ||
        typeof value.body.source !== "string" ||
        !parseGitRepository(value.body.source) ||
        !["public", "private"].includes(String(value.body.visibility))
      : value.kind !== "fork" ||
        !object(value.source) ||
        value.source.id !== sourceId ||
        typeof value.source.owner !== "string" ||
        typeof value.source.name !== "string" ||
        !["personal", "organization"].includes(
          String(value.body.destination),
        ) ||
        typeof value.body.default_branch_only !== "boolean")
  )
    throw new Error(
      "The saved import submission could not be read. Its recovery record has been retained; export it before starting another import.",
    );
  return value as ImportIntent;
}
export function saveImportIntent(key: string, intent: ImportIntent) {
  const previous = readImportIntent(
    key,
    intent.account,
    intent.kind === "fork" ? intent.source.id : undefined,
  );
  if (previous && JSON.stringify(previous) !== JSON.stringify(intent))
    throw new Error(
      "The original import submission still needs recovery. Retry it before starting another import.",
    );
  sessionStorage.setItem(key, JSON.stringify(intent));
}
